mod common;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use true_ai_browser::token_counter::count_tokens;
use true_ai_browser::tools::{BrowserTools, NavigationPolicy, TOOL_NAMES};
use true_ai_browser::{
    BrowserClient, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig,
};

use common::MockHttp1Server;

const COUNTER: &[u8] = br#"<!doctype html><title>Counter</title>
<main><button id="counter">Increment</button><output id="total">0</output>
<label for="note">Note</label><input id="note"><output id="echo">Empty</output>
<a href="/next">Next page</a></main>
<script>
    let count = 0;
    const button = document.getElementById('counter');
    const total = document.getElementById('total');
    const note = document.getElementById('note');
    const echo = document.getElementById('echo');
    button.addEventListener('click', () => { total.textContent = String(++count); });
    note.addEventListener('input', () => { echo.textContent = note.value; });
</script>"#;

fn content_type() -> Vec<(String, String)> {
    vec![(
        "content-type".to_owned(),
        "text/html; charset=utf-8".to_owned(),
    )]
}

async fn fixture() -> MockHttp1Server {
    let server = MockHttp1Server::spawn_plain().await;
    server.set_response(200, content_type(), COUNTER.to_vec());
    server.set_route_response(
        "/next",
        200,
        content_type(),
        b"<title>Next page</title><button>Next</button>".to_vec(),
    );
    server
}

async fn create_tools() -> BrowserTools {
    let client = BrowserClient::new(ClientConfig::default(), &[]).unwrap();
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let session = BrowserSession::new(&pool, client).await.unwrap();
    BrowserTools::new(
        session,
        NavigationPolicy::default().with_trusted_loopback_scripts(),
    )
}

async fn invoke(tools: &mut BrowserTools, name: &str, args: Value) -> Value {
    let result = tools.call(name, args).await;
    let value: Value = serde_json::from_str(&result.content[0].text).unwrap();
    assert_eq!(result.is_error, value["status"] == "error");
    value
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

fn has_name(snapshot: &Value, name: &str) -> bool {
    snapshot["snapshot"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| node["name"] == name)
}

async fn navigate(tools: &mut BrowserTools, url: &str) -> Value {
    invoke(tools, "browser_navigate", json!({"url":url})).await
}

async fn snapshot(tools: &mut BrowserTools) -> Value {
    invoke(tools, "browser_snapshot", json!({})).await
}

#[tokio::test]
async fn gate_real_mcp_client_cycle() {
    use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};

    let fixture = fixture().await;
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_true-ai-browser-mcp"));
    command.arg("--trust-loopback-scripts");
    let client = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        ().serve(TokioChildProcess::new(command).unwrap()),
    )
    .await
    .expect("MCP initialize deadline")
    .unwrap();
    let listed = client.list_tools(None).await.unwrap();
    let actual: BTreeSet<_> = listed.tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(actual, TOOL_NAMES.iter().copied().collect());
    assert!(
        listed
            .tools
            .iter()
            .all(|tool| tool.input_schema.get("properties").is_some())
    );
    let call = |name: &'static str, args: Value| {
        let params =
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        let client = &client;
        async move {
            let result = client.call_tool(params).await.unwrap();
            assert_ne!(result.is_error, Some(true));
            let text = result.content[0].as_text().expect("MCP text content");
            serde_json::from_str::<Value>(&text.text).unwrap()
        }
    };
    assert_eq!(
        call("browser_navigate", json!({"url":fixture.base_url()})).await["status"],
        "ok"
    );
    let page = call("browser_snapshot", json!({})).await;
    let button = reference(&page, "Increment");
    let reply = call("browser_click", json!({"ref":button})).await;
    assert_eq!(reply["completed"], 1);
    assert_eq!(reply["diff"]["untrusted_page_data"], true);
    let fresh = call("browser_snapshot", json!({})).await;
    assert!(has_name(&fresh, "1"));
    let input = reference(&fresh, "Note");
    let text = "Ready, with a quote: \" and a backslash \\";
    assert_eq!(
        call("browser_type", json!({"ref":input,"text":text})).await["completed"],
        1
    );
    assert!(has_name(&call("browser_snapshot", json!({})).await, text));
    client.cancel().await.unwrap();
    println!(
        "Official Rust MCP client completed initialize, tools/list, navigate, snapshot, click, and type over stdio"
    );
}

#[tokio::test]
async fn gate_ref_validity_snapshot_budget_and_link() {
    let fixture = fixture().await;
    let mut tools = create_tools().await;
    assert_eq!(
        navigate(&mut tools, &fixture.base_url()).await["status"],
        "ok"
    );
    let first = reference(&snapshot(&mut tools).await, "Increment");
    let low = invoke(
        &mut tools,
        "browser_snapshot",
        json!({"remaining_context_tokens":600}),
    )
    .await;
    assert!(count_tokens(&serde_json::to_string(&low["snapshot"]).unwrap()) <= 200);
    let fresh = reference(&low, "Increment");
    assert_ne!(first, fresh);
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":first})).await["code"],
        "stale_reference"
    );
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":fresh})).await["completed"],
        1
    );
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":fresh})).await["code"],
        "stale_reference"
    );
    let current = snapshot(&mut tools).await;
    let next = reference(&current, "Next page");
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":next})).await["status"],
        "ok"
    );
    assert_eq!(snapshot(&mut tools).await["snapshot"]["title"], "Next page");
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":next})).await["code"],
        "stale_reference"
    );
    tools.close().await;
}

#[tokio::test]
async fn gate_batch_efficiency_and_preflight() {
    let fixture = fixture().await;
    let mut tools = create_tools().await;
    navigate(&mut tools, &fixture.base_url()).await;
    let mut individual_tokens = 0;
    for _ in 0..5 {
        let target = reference(&snapshot(&mut tools).await, "Increment");
        let result = tools.call("browser_click", json!({"ref":target})).await;
        assert!(!result.is_error);
        individual_tokens += count_tokens(&result.content[0].text);
    }
    assert!(has_name(&snapshot(&mut tools).await, "5"));

    navigate(&mut tools, &fixture.base_url()).await;
    let target = reference(&snapshot(&mut tools).await, "Increment");
    let invalid = invoke(
        &mut tools,
        "browser_batch",
        json!({"actions":[
            {"action":"click","ref":target},{"action":"click","ref":"wrong"},
        ]}),
    )
    .await;
    assert_eq!(invalid["code"], "stale_reference");
    let result = tools
        .call(
            "browser_batch",
            json!({"actions":vec![json!({"action":"click","ref":target});5]}),
        )
        .await;
    assert!(!result.is_error);
    let batch_tokens = count_tokens(&result.content[0].text);
    let payload: Value = serde_json::from_str(&result.content[0].text).unwrap();
    assert_eq!(payload["completed"], 5);
    assert_eq!(
        payload["diff"]["diff"]["delta"]["changes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        payload["diff"]["diff"]["delta"]["changes"][0]["updated"]["name"],
        "5"
    );
    assert!(payload.get("diffs").is_none());
    assert_eq!(
        invoke(&mut tools, "browser_click", json!({"ref":target})).await["code"],
        "stale_reference"
    );
    assert!(has_name(&snapshot(&mut tools).await, "5"));
    println!(
        "Five actions: batch {batch_tokens} tokens, five individual diffs {individual_tokens} tokens"
    );
    assert!(batch_tokens < individual_tokens);
    tools.close().await;
}

#[tokio::test]
async fn gate_mandatory_handoff() {
    let fixture = fixture().await;
    let cases = [
        ("password", "<input type=password value=CANARY>"),
        ("password", "<input type=PASSWORD hidden value=CANARY>"),
        (
            "password",
            "<input type=text autocomplete='section-login current-password' value=CANARY>",
        ),
        (
            "password",
            "<input type=password id=p><script>document.getElementById('p').setAttribute('type','text')</script>",
        ),
        (
            "password",
            "<main><template shadowrootmode=closed><input type=password></template></main>",
        ),
        (
            "password",
            "<main></main><script>const root=document.querySelector('main').attachShadow({mode:'closed'});const input=document.createElement('input');input.setAttribute('type','password');root.appendChild(input);</script>",
        ),
        (
            "captcha",
            "<div class=g-recaptcha data-sitekey=fixture></div>",
        ),
        (
            "captcha",
            "<iframe src='https://www.google.com/recaptcha/api2/anchor'></iframe>",
        ),
        ("captcha", "<canvas aria-label='CAPTCHA'></canvas>"),
        (
            "captcha",
            "<section data-captcha hidden><p>CANARY</p></section>",
        ),
    ];
    let mut tools = create_tools().await;
    for (index, (reason, body)) in cases.iter().enumerate() {
        let path = format!("/protected-{index}");
        fixture.set_route_response(&path, 200, content_type(), body.as_bytes().to_vec());
        let nav = navigate(&mut tools, &format!("{}{path}", fixture.base_url())).await;
        let snap = snapshot(&mut tools).await;
        let click = invoke(&mut tools, "browser_click", json!({"ref":"old"})).await;
        let typed = invoke(
            &mut tools,
            "browser_type",
            json!({"ref":"old","text":"CANARY"}),
        )
        .await;
        for reply in [nav, snap, click, typed] {
            assert_eq!(reply["status"], "human_handoff", "{path}");
            assert_eq!(reply["reason"], *reason, "{path}");
            assert_eq!(reply["completed"], 0);
            assert!(reply.get("snapshot").is_none() && reply.get("diff").is_none());
            assert!(!reply.to_string().contains("CANARY"));
        }
    }
    println!(
        "Mandatory handoff triggered for all {} protected fixture pages",
        cases.len()
    );
    tools.close().await;
}

#[tokio::test]
async fn batch_stops_on_new_handoff_and_lost_target() {
    let server = fixture().await;
    let protected = br#"<button id="first">Protect page</button><button id="second">Second</button>
      <script>document.getElementById('first').addEventListener('click', () => {
        const input = document.createElement('input');
        input.setAttribute('type','password');
        input.value = 'CANARY';
        document.body.appendChild(input);
      });</script>"#;
    let removed = br#"<button id="first">Remove second</button><button id="second">Second</button>
      <script>document.getElementById('first').addEventListener('click', () => {
        document.getElementById('second').remove();
      });</script>"#;
    server.set_route_response("/protect", 200, content_type(), protected.to_vec());
    server.set_route_response("/remove", 200, content_type(), removed.to_vec());
    let mut tools = create_tools().await;
    for (path, label, status) in [
        ("/protect", "Protect page", "human_handoff"),
        ("/remove", "Remove second", "partial"),
    ] {
        navigate(&mut tools, &format!("{}{path}", server.base_url())).await;
        let page = snapshot(&mut tools).await;
        let first = reference(&page, label);
        let second = reference(&page, "Second");
        let outcome = invoke(
            &mut tools,
            "browser_batch",
            json!({"actions":[
                {"action":"click","ref":first}, {"action":"click","ref":second}
            ]}),
        )
        .await;
        assert_eq!(outcome["completed"], 1);
        assert_eq!(outcome["status"], status);
        if status == "human_handoff" {
            assert_eq!(outcome["reason"], "password");
            assert!(outcome.get("diff").is_none());
            assert!(!outcome.to_string().contains("CANARY"));
        } else {
            assert_eq!(outcome["stopped"], "target_unavailable");
            assert!(outcome.get("diff").is_some());
        }
    }
    tools.close().await;
}

#[tokio::test]
async fn origin_policy_blocks_implicit_network_hops() {
    let source = fixture().await;
    let target = fixture().await;
    source.set_route_response(
        "/redirect",
        302,
        vec![("location".to_owned(), target.base_url())],
        vec![],
    );
    let mut tools = create_tools().await;
    assert_eq!(
        navigate(&mut tools, "https://example.org/").await["code"],
        "origin_not_allowed"
    );
    assert_eq!(
        navigate(&mut tools, &format!("{}/redirect", source.base_url())).await["code"],
        "navigation_failed"
    );
    assert!(target.captures().is_empty());
    assert_eq!(
        navigate(&mut tools, &source.base_url()).await["status"],
        "ok"
    );
    tools.close().await;
}

#[tokio::test]
async fn stdio_recovers_from_malformed_and_oversized_messages() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let tools = create_tools().await;
    let (client, server) = tokio::io::duplex(128 * 1024);
    let (server_read, server_write) = tokio::io::split(server);
    let runner = tokio::spawn(true_ai_browser::mcp_server::serve(
        BufReader::new(server_read),
        server_write,
        tools,
    ));
    let (client_read, mut client_write) = tokio::io::split(client);
    let mut reader = BufReader::new(client_read);
    let messages = [
        (b"{malformed\n".as_slice(), -32700),
        (
            br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.as_slice(),
            -32002,
        ),
    ];
    let mut line = String::new();
    for (message, error) in messages {
        client_write.write_all(message).await.unwrap();
        if !message.ends_with(b"\n") {
            client_write.write_all(b"\n").await.unwrap();
        }
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["error"]["code"],
            error
        );
    }
    client_write.write_all(&vec![b'a'; 65_537]).await.unwrap();
    client_write.write_all(b"\n").await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["error"]["code"],
        -32600
    );
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"recovered\",\"method\":\"ping\"}\n")
        .await
        .unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"jsonrpc":"2.0","id":"recovered","result":{}})
    );
    client_write.shutdown().await.unwrap();
    runner.await.unwrap().unwrap();
}

#[test]
fn gate_binary_transport_efficiency() {
    use std::fmt::Write;
    use std::hint::black_box;
    use std::time::{Duration, Instant};
    use true_ai_browser::{diff_engine::BinaryDiff, dom::Dom, snapshot::SemanticSnapshot};

    let mut html = String::from("<title>Transport fixture</title><main>");
    for index in 0..256 {
        write!(html, "<button id=b{index}>Initial control {index}</button>").unwrap();
    }
    let mut dom = Dom::parse(&html).unwrap();
    let before = SemanticSnapshot::capture(&dom);
    for index in 0..256 {
        let id = dom.element_by_id(&format!("b{index}")).unwrap();
        dom.set_text(id, format!("Updated control {index}"))
            .unwrap();
    }
    let after = SemanticSnapshot::capture(&dom);
    let diff = BinaryDiff::between(&before, &after).unwrap();
    let stored_json = diff.to_json().unwrap();
    let binary = || black_box(diff.to_json().unwrap());
    let naive = || {
        let value: Value = serde_json::from_str(black_box(&stored_json)).unwrap();
        black_box(serde_json::to_string(&value).unwrap())
    };
    assert_eq!(
        serde_json::from_str::<Value>(&binary()).unwrap(),
        serde_json::from_str::<Value>(&naive()).unwrap()
    );

    fn time(operation: impl Fn() -> String) -> Duration {
        let start = Instant::now();
        for _ in 0..50 {
            black_box(operation());
        }
        start.elapsed()
    }

    black_box(binary());
    black_box(naive());
    let mut binary_times = Vec::new();
    let mut naive_times = Vec::new();
    for round in 0..7 {
        if round % 2 == 0 {
            binary_times.push(time(binary));
            naive_times.push(time(naive));
        } else {
            naive_times.push(time(naive));
            binary_times.push(time(binary));
        }
    }
    binary_times.sort_unstable();
    naive_times.sort_unstable();
    let binary = binary_times[3];
    let json = naive_times[3];
    println!(
        "50 transport encodes, median: binary-to-JSON {binary:?}; generic JSON parse and re-encode {json:?}; {:.2}x",
        json.as_secs_f64() / binary.as_secs_f64()
    );
    assert!(binary < json);
}
