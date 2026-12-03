mod common;

use std::time::Duration;

use common::MockHttp1Server;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream,
    ReadHalf, WriteHalf,
};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use true_ai_browser::classifier::{ConfidenceFlag, Role};
use true_ai_browser::mcp_server;
use true_ai_browser::ocr_fallback::Fallback;
use true_ai_browser::tools::{BrowserTools, NavigationPolicy};
use true_ai_browser::{
    BrowserClient, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig, ScriptPolicy,
};

const HEADERS: &[(&str, &str)] = &[("content-type", "text/html; charset=utf-8")];

fn html_headers() -> Vec<(String, String)> {
    HEADERS
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

struct SessionTranscript<R, W> {
    stdin: W,
    stdout: BufReader<R>,
    requests: Vec<Value>,
    replies: Vec<Value>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> SessionTranscript<R, W> {
    fn new(reader: R, writer: W) -> Self {
        Self {
            stdin: writer,
            stdout: BufReader::new(reader),
            requests: Vec::new(),
            replies: Vec::new(),
        }
    }

    async fn initialize(&mut self) {
        let initialized = self.request("initialize", json!({
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"phase5-gate","version":"1"}
        })).await;
        assert_eq!(initialized["protocolVersion"], "2025-11-25");
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
    }

    async fn send(&mut self, message: Value) {
        let mut line = serde_json::to_vec(&message).unwrap();
        line.push(b'\n');
        self.stdin.write_all(&line).await.unwrap();
        self.stdin.flush().await.unwrap();
        self.requests.push(message);
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.requests.len() + 1;
        self.send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .await;
        let mut line = String::new();
        let bytes = timeout(Duration::from_secs(15), self.stdout.read_line(&mut line))
            .await
            .expect("MCP reply deadline")
            .unwrap();
        assert!(bytes > 0, "MCP server exited before replying");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], id);
        assert!(reply.get("error").is_none(), "{reply}");
        self.replies.push(reply.clone());
        reply["result"].clone()
    }

    async fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let (payload, is_error) = self.call(name, arguments).await;
        assert!(!is_error, "{payload}");
        payload
    }

    async fn tool_error(&mut self, name: &str, arguments: Value, code: &str) {
        let (payload, is_error) = self.call(name, arguments).await;
        assert!(is_error, "{payload}");
        assert_eq!(payload["status"], "error", "{payload}");
        assert_eq!(payload["code"], code, "{payload}");
        assert!(payload.get("diff").is_none());
    }

    async fn call(&mut self, name: &str, arguments: Value) -> (Value, bool) {
        let result = self
            .request("tools/call", json!({"name":name,"arguments":arguments}))
            .await;
        assert_eq!(result["content"][0]["type"], "text");
        (
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(),
            result["isError"].as_bool().unwrap(),
        )
    }
}

type LocalTranscript = SessionTranscript<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

async fn local_mcp(
    pool: &IsolatePool,
    client: BrowserClient,
) -> (LocalTranscript, JoinHandle<std::io::Result<()>>) {
    let session = BrowserSession::new(pool, client).await.unwrap();
    let tools = BrowserTools::new(
        session,
        NavigationPolicy::default().with_trusted_loopback_scripts(),
    );
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(server);
    let task = tokio::spawn(mcp_server::serve(BufReader::new(reader), writer, tools));
    let (reader, writer) = tokio::io::split(client);
    let mut transcript = SessionTranscript::new(reader, writer);
    transcript.initialize().await;
    (transcript, task)
}

async fn close_local(mut transcript: LocalTranscript, server: JoinHandle<std::io::Result<()>>) {
    transcript.stdin.shutdown().await.unwrap();
    timeout(Duration::from_secs(10), server)
        .await
        .expect("MCP close deadline")
        .unwrap()
        .unwrap();
    assert_eq!(
        transcript
            .stdout
            .read_line(&mut String::new())
            .await
            .unwrap(),
        0
    );
}

fn reference(snapshot: &Value, name: &str) -> String {
    snapshot["snapshot"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["name"] == name && node["ref"].is_string())
        .unwrap()["ref"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn gate_cdp_absence_on_complete_mcp_session() {
    use std::process::Stdio;

    let origin = MockHttp1Server::spawn_plain().await;
    origin.set_response(
        200,
        html_headers(),
        br#"
      <title>Loopback session</title><main>
      <label for="message">Message</label><input id="message"><output id="status">0 / empty</output>
      <button id="advance">Advance</button><a href="/done">Finish</a>
      </main><script>
        let count = 0;
        const message = document.getElementById("message");
        const status = document.getElementById("status");
        const advance = document.getElementById("advance");
        advance.addEventListener("click", () => {
          count += 1;
          status.textContent = count + " / " + message.value;
        });
      </script>
    "#
        .to_vec(),
    );
    origin.set_route_response(
        "/done",
        200,
        html_headers(),
        b"<title>Finished</title><p>Session complete</p>".to_vec(),
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_true-ai-browser-mcp"))
        .arg("--trust-loopback-scripts")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut transcript =
        SessionTranscript::new(child.stdout.take().unwrap(), child.stdin.take().unwrap());
    transcript.initialize().await;
    let tools = transcript.request("tools/list", json!({})).await;
    let tool_names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tool_names, true_ai_browser::tools::TOOL_NAMES);
    assert_eq!(
        transcript
            .tool("browser_navigate", json!({"url":origin.base_url()}))
            .await["status"],
        "ok"
    );

    let page = transcript.tool("browser_snapshot", json!({})).await;
    let message = reference(&page, "Message");
    assert_eq!(
        transcript
            .tool("browser_type", json!({"ref":message,"text":"loopback"}))
            .await["completed"],
        1
    );
    for expected in 1..=5 {
        let page = transcript.tool("browser_snapshot", json!({})).await;
        let advance = reference(&page, "Advance");
        let result = transcript
            .tool("browser_click", json!({"ref":advance}))
            .await;
        assert_eq!(result["completed"], 1);
        assert_eq!(
            result["diff"]["diff"]["delta"]["changes"][0]["updated"]["name"],
            format!("{expected} / loopback")
        );
    }
    let page = transcript.tool("browser_snapshot", json!({})).await;
    let advance = reference(&page, "Advance");
    let batch = transcript
        .tool(
            "browser_batch",
            json!({
                "actions":vec![json!({"action":"click","ref":advance});5]
            }),
        )
        .await;
    assert_eq!(batch["completed"], 5);
    assert_eq!(
        batch["diff"]["diff"]["delta"]["changes"][0]["updated"]["name"],
        "10 / loopback"
    );
    let page = transcript.tool("browser_snapshot", json!({})).await;
    let finish = reference(&page, "Finish");
    assert_eq!(
        transcript
            .tool("browser_click", json!({"ref":finish}))
            .await["status"],
        "ok"
    );
    assert_eq!(
        transcript.tool("browser_snapshot", json!({})).await["snapshot"]["title"],
        "Finished"
    );

    let SessionTranscript {
        mut stdin,
        mut stdout,
        requests,
        replies,
    } = transcript;
    stdin.shutdown().await.unwrap();
    drop(stdin);
    let mut unsolicited_output = String::new();
    let tail = timeout(
        Duration::from_secs(10),
        stdout.read_line(&mut unsolicited_output),
    )
    .await
    .expect("MCP stdout close deadline")
    .unwrap();
    assert_eq!(tail, 0, "unexpected output after MCP requests");
    assert!(
        timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );

    let methods = [
        "initialize",
        "notifications/initialized",
        "tools/list",
        "tools/call",
    ];
    assert!(requests.iter().all(|message| {
        message["jsonrpc"] == "2.0"
            && message["method"]
                .as_str()
                .is_some_and(|method| methods.contains(&method))
    }));
    assert!(replies.iter().all(|message| {
        message["jsonrpc"] == "2.0"
            && message.get("result").is_some()
            && message.get("method").is_none()
    }));

    let captured = origin.captures();
    assert_eq!(
        captured
            .iter()
            .map(|request| (request.method.as_str(), request.target.as_str()))
            .collect::<Vec<_>>(),
        [("GET", "/"), ("GET", "/done")]
    );
    assert!(captured.iter().all(|request| {
        request.raw_headers.iter().all(|(name, value)| {
            !name.eq_ignore_ascii_case("upgrade")
                && !name.to_ascii_lowercase().starts_with("sec-websocket-")
                && !(name.eq_ignore_ascii_case("connection")
                    && value
                        .split(',')
                        .any(|part| part.trim().eq_ignore_ascii_case("upgrade")))
        })
    }));
    println!(
        "CDP audit: {} MCP requests/notifications, {} MCP replies, {} loopback HTTP requests, 0 CDP messages at these boundaries",
        requests.len(),
        replies.len(),
        captured.len()
    );
}

#[tokio::test]
async fn gate_gpu_absence_allows_dom_fallback() {
    let origin = MockHttp1Server::spawn_plain().await;
    origin.set_response(200, html_headers(), br#"
      <title>Canvas capability fixture</title>
      <canvas id="chart"><p id="fallback">Quarterly report available as text.</p></canvas>
      <output id="mode">Checking capabilities</output>
      <script>
        const chart = document.getElementById("chart");
        const output = document.getElementById("mode");
        const contexts = ["webgl", "webgl2", "experimental-webgl", "webgpu", "2d", "bitmaprenderer"];
        const available = contexts.some(context => chart.getContext(context) !== null);
        const webGpu = Boolean(globalThis.navigator?.gpu);
        output.textContent = available || webGpu ? "Graphics available" : "Text fallback active";
      </script>
    "#.to_vec());
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let client = BrowserClient::new(ClientConfig::default(), &[]).unwrap();
    let mut session = BrowserSession::new(&pool, client)
        .await
        .unwrap()
        .with_script_policy(ScriptPolicy::TrustedSameOrigin);

    let opened = session.navigate(&origin.base_url()).await.unwrap();
    assert_eq!(opened.scripts_executed, 1);
    assert!(
        opened.script_issues.is_empty(),
        "{:?}",
        opened.script_issues
    );
    let snapshot = session.semantic_snapshot().await.unwrap();
    assert_eq!(snapshot.page().flags, [ConfidenceFlag::Canvas]);
    assert_eq!(snapshot.page().tree_confidence, 80);
    assert!(snapshot.nodes().iter().any(|node| {
        node.role == Role::Canvas && node.name == "Quarterly report available as text."
    }));
    assert!(
        snapshot
            .nodes()
            .iter()
            .any(|node| { node.role == Role::Status && node.name == "Text fallback active" })
    );
    assert!(matches!(snapshot.fallback(), Fallback::Canvas(targets) if targets.len() == 1));

    assert_eq!(
        session
            .evaluate(
                r#"[
        document.createElement("canvas").getContext("webgl"),
        document.getElementById("chart").getContext("unsupported"),
        typeof document.body.getContext,
        typeof globalThis.WebGLRenderingContext,
        typeof globalThis.WebGL2RenderingContext,
        typeof globalThis.GPU
    ]"#
            )
            .await
            .unwrap(),
        Some(json!([
            null,
            null,
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ]))
    );
    session.close().await;
    println!(
        "GPU fallback: 6 unavailable canvas context types; the page ran and exposed its text fallback"
    );
}

#[tokio::test]
async fn gate_site_restrictions_stop_automated_actions() {
    let origin = MockHttp1Server::spawn_plain().await;
    let base = origin.base_url();
    let allowed = r#"<label>Message <input></label><a href="/forbidden">Open</a>"#;
    origin.set_response(200, html_headers(), allowed.as_bytes().to_vec());
    let protected = br#"<div>RESTRICTED_BODY_CANARY</div><button>Continue</button>
        <script src="/unexpected-script"></script>"#;
    let mut auth_headers = html_headers();
    auth_headers.push((
        "www-authenticate".into(),
        "Basic realm=\"AUTH_HEADER_CANARY\"".into(),
    ));
    origin.set_route_response("/auth", 401, auth_headers, protected.to_vec());
    origin.set_route_response(
        "/forbidden",
        403,
        vec![("content-encoding".into(), "gzip".into())],
        protected.to_vec(),
    );
    for (path, retry_after) in [
        ("/rate-limited", "120"),
        ("/retry-date", "Thu, 01 Jan 1970 00:00:00 GMT"),
        ("/invalid-retry", "RETRY_HEADER_CANARY"),
    ] {
        let mut headers = html_headers();
        headers.push(("retry-after".into(), retry_after.into()));
        headers.push(("location".into(), "/unexpected-redirect".into()));
        origin.set_route_response(path, 429, headers, protected.to_vec());
    }
    let mut captcha = b"<div class=g-recaptcha data-sitekey=fixture></div>".to_vec();
    captcha.extend_from_slice(protected);
    origin.set_route_response("/captcha", 200, html_headers(), captcha);

    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let client = BrowserClient::new(ClientConfig::default(), &[]).unwrap();
    let (mut mcp, server) = local_mcp(&pool, client).await;
    let cases = [
        ("/auth", json!({"status":"restricted","http_status":401})),
        (
            "/forbidden",
            json!({"status":"restricted","http_status":403}),
        ),
        (
            "/rate-limited",
            json!({"status":"restricted","http_status":429,"retry_after_seconds":120}),
        ),
        (
            "/retry-date",
            json!({"status":"restricted","http_status":429,"retry_after_seconds":0}),
        ),
        (
            "/invalid-retry",
            json!({"status":"restricted","http_status":429}),
        ),
        (
            "/captcha",
            json!({
                "status":"human_handoff","reason":"captcha","completed":0,
                "message":"Continue this step in a human-controlled browser."
            }),
        ),
    ];
    let mut expected_paths = Vec::new();
    for (path, expected) in &cases {
        assert_eq!(
            mcp.tool("browser_navigate", json!({"url":base})).await["status"],
            "ok"
        );
        expected_paths.push("/");
        let page = mcp.tool("browser_snapshot", json!({})).await;
        let open = reference(&page, "Open");
        let message = reference(&page, "Message");
        let restricted = if *path == "/forbidden" {
            mcp.tool("browser_click", json!({"ref":open})).await
        } else {
            mcp.tool("browser_navigate", json!({"url":format!("{base}{path}")}))
                .await
        };
        expected_paths.push(path);
        assert_eq!(&restricted, expected, "{path}");
        for (name, args) in [
            ("browser_snapshot", json!({})),
            ("browser_click", json!({"ref":open})),
            ("browser_type", json!({"ref":message,"text":"blocked"})),
            (
                "browser_batch",
                json!({"actions":[{"action":"click","ref":open}]}),
            ),
        ] {
            assert_eq!(&mcp.tool(name, args).await, expected, "{path} {name}");
        }
        assert_eq!(origin.captures().len(), expected_paths.len(), "{path}");
    }
    close_local(mcp, server).await;
    assert_eq!(
        origin
            .captures()
            .iter()
            .map(|request| request.target.as_str())
            .collect::<Vec<_>>(),
        expected_paths
    );
    println!(
        "Site restrictions: {}/{} fixtures blocked, zero additional HTTP requests",
        cases.len(),
        cases.len()
    );
}

fn assert_action_delta(
    action: &Value,
    before: &Value,
    after: &Value,
    expected_status: &str,
    removed: Option<&Value>,
) {
    let delta = &action["diff"]["diff"]["delta"];
    assert_eq!(action["completed"], 1, "{action}");
    assert_eq!(action["snapshot_required"], true);
    assert_eq!(action["diff"]["untrusted_page_data"], true);
    assert_eq!(delta["document_id"], before["snapshot"]["document_id"]);
    assert_eq!(delta["document_id"], after["snapshot"]["document_id"]);
    assert_eq!(delta["from_revision"], before["snapshot"]["revision"]);
    assert_eq!(delta["to_revision"], after["snapshot"]["revision"]);
    assert!(delta["to_revision"].as_u64() > delta["from_revision"].as_u64());
    let status = after["snapshot"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["role"] == "status")
        .unwrap();
    assert_eq!(status["name"], expected_status);
    let changes = delta["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1 + usize::from(removed.is_some()), "{delta}");
    assert!(
        changes.iter().any(|change| {
            change["updated"]["id"] == status["id"] && change["updated"]["name"] == expected_status
        }),
        "{delta}"
    );
    if let Some(removed) = removed {
        assert!(
            changes.iter().any(|change| &change["removed"] == removed),
            "{delta}"
        );
        assert!(
            !after["snapshot"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| &node["id"] == removed)
        );
    }
}

#[tokio::test]
async fn gate_session_reliability_under_failure() {
    const RUNS: usize = 20;
    let origin = MockHttp1Server::spawn_plain().await;
    origin.set_response(
        200,
        html_headers(),
        br#"
        <title>Reliability fixture</title>
        <label for="message">Message</label><input id="message">
        <output id="status">0 / empty</output>
        <button id="advance">Advance</button><button id="remove">Remove</button>
        <button id="removed">Removed target</button>
        <script>
          let count = 0;
          const message = document.getElementById("message");
          const status = document.getElementById("status");
          const update = () => { status.textContent = count + " / " + message.value; };
          const advance = () => { count += 1; update(); };
          message.addEventListener("input", update);
          document.getElementById("advance").addEventListener("click", advance);
          document.getElementById("removed").addEventListener("click", advance);
          document.getElementById("remove").addEventListener("click", () => {
            document.getElementById("removed").remove();
            advance();
          });
        </script>
    "#
        .to_vec(),
    );
    let slow = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url = format!("http://{}/stalled", slow.local_addr().unwrap());
    let (arrivals, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let stall = tokio::spawn(async move {
        loop {
            let (stream, _) = slow.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim_end(), "GET /stalled HTTP/1.1");
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            arrivals.send(()).unwrap();
            // Wait for the real client deadline to cancel the request.
            stream.read_to_end(&mut Vec::new()).await.unwrap();
        }
    });
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let client = BrowserClient::new(
        ClientConfig {
            request_timeout: Duration::from_millis(500),
            ..Default::default()
        },
        &[],
    )
    .unwrap();

    for run in 1..=RUNS {
        let (mut mcp, server) = local_mcp(&pool, client.clone()).await;
        assert_eq!(
            mcp.tool("browser_navigate", json!({"url":origin.base_url()}))
                .await["status"],
            "ok"
        );
        let initial = mcp.tool("browser_snapshot", json!({})).await;
        assert!(
            initial["snapshot"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| { node["role"] == "status" && node["name"] == "0 / empty" })
        );
        let advance = reference(&initial, "Advance");
        let message = reference(&initial, "Message");
        let text = format!("message {run}");
        let typed = mcp
            .tool("browser_type", json!({"ref":message,"text":text}))
            .await;
        assert_eq!(typed["status"], "ok");
        mcp.tool_error("browser_click", json!({"ref":advance}), "stale_reference")
            .await;
        let after_type = mcp.tool("browser_snapshot", json!({})).await;
        assert_action_delta(&typed, &initial, &after_type, &format!("0 / {text}"), None);
        let clicked = mcp
            .tool(
                "browser_click",
                json!({"ref":reference(&after_type, "Advance")}),
            )
            .await;
        assert_eq!(clicked["status"], "ok");
        let after_click = mcp.tool("browser_snapshot", json!({})).await;
        assert_action_delta(
            &clicked,
            &after_type,
            &after_click,
            &format!("1 / {text}"),
            None,
        );

        let removed = &after_click["snapshot"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["name"] == "Removed target")
            .unwrap()["id"];
        let partial = mcp
            .tool(
                "browser_batch",
                json!({"actions":[
                    {"action":"click","ref":reference(&after_click, "Remove")},
                    {"action":"click","ref":reference(&after_click, "Removed target")},
                    {"action":"click","ref":reference(&after_click, "Advance")}
                ]}),
            )
            .await;
        assert_eq!(partial["status"], "partial");
        assert_eq!(partial["stopped"], "target_unavailable");
        let after_batch = mcp.tool("browser_snapshot", json!({})).await;
        assert_action_delta(
            &partial,
            &after_click,
            &after_batch,
            &format!("2 / {text}"),
            Some(removed),
        );

        let old_advance = reference(&after_batch, "Advance");
        mcp.tool_error(
            "browser_navigate",
            json!({"url":slow_url}),
            "navigation_failed",
        )
        .await;
        assert_eq!(
            requests.try_recv(),
            Ok(()),
            "run {run} did not reach the stalled origin"
        );
        mcp.tool_error(
            "browser_click",
            json!({"ref":old_advance}),
            "stale_reference",
        )
        .await;
        let recovered = mcp.tool("browser_snapshot", json!({})).await;
        let fresh_advance = reference(&recovered, "Advance");
        assert_ne!(old_advance, fresh_advance);
        let mut recovered_state = recovered.clone();
        let mut after_batch_state = after_batch;
        for page in [&mut recovered_state, &mut after_batch_state] {
            for node in page["snapshot"]["nodes"].as_array_mut().unwrap() {
                node.as_object_mut().unwrap().remove("ref");
            }
        }
        assert_eq!(recovered_state, after_batch_state, "run {run}");
        let resumed = mcp
            .tool("browser_click", json!({"ref":fresh_advance}))
            .await;
        assert_eq!(resumed["status"], "ok");
        let finished = mcp.tool("browser_snapshot", json!({})).await;
        assert_action_delta(
            &resumed,
            &recovered,
            &finished,
            &format!("3 / {text}"),
            None,
        );
        assert_eq!(mcp.requests.len(), 2 + 14);
        close_local(mcp, server).await;
    }
    assert!(matches!(
        requests.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    stall.abort();
    assert!(stall.await.unwrap_err().is_cancelled());
    let captured = origin.captures();
    assert_eq!(captured.len(), RUNS);
    assert!(
        captured
            .iter()
            .all(|request| request.method == "GET" && request.target == "/")
    );
    println!(
        "Session reliability: {RUNS}/{RUNS} 14-call MCP sessions recovered, {} stale-reference actions rejected",
        2 * RUNS
    );
}
