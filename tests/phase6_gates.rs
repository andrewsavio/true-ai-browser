mod common;

use std::time::Duration;

use common::MockHttp1Server;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, timeout};
use true_ai_browser::mcp_server::{self, McpBrowser};
use true_ai_browser::tools::NavigationPolicy;
use true_ai_browser::{BrowserClient, BrowserError, ClientConfig, IsolatePoolConfig};

const COUNTER: &str = include_str!("data/phase6-counter.html");
const SHIPPING: &str = include_str!("data/phase6/shipping.html");
const TICKET: &str = include_str!("data/phase6/ticket.html");
const PASSWORD: &str = include_str!("data/phase6/password.html");
const CAPTCHA: &str = include_str!("data/phase6/captcha.html");
type Client = RunningService<RoleClient, ()>;

async fn browser() -> McpBrowser {
    McpBrowser::new(
        BrowserClient::new(ClientConfig::default(), &[]).unwrap(),
        IsolatePoolConfig::default(),
        NavigationPolicy::default().with_trusted_loopback_scripts(),
    )
    .await
    .unwrap()
}

fn route(origin: &MockHttp1Server, path: &str, html: &str) {
    origin.set_route_response(
        path,
        200,
        vec![("content-type".into(), "text/html; charset=utf-8".into())],
        html.as_bytes().to_vec(),
    );
}

async fn counter_site() -> MockHttp1Server {
    let origin = MockHttp1Server::spawn_plain().await;
    route(&origin, "/", COUNTER);
    origin
}

async fn embedded(browser: &McpBrowser) -> (Client, JoinHandle<std::io::Result<()>>) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(server);
    let server = tokio::spawn(mcp_server::serve(
        BufReader::new(reader),
        writer,
        browser.open().await.unwrap(),
    ));
    let client = timeout(Duration::from_secs(15), ().serve(client))
        .await
        .unwrap()
        .unwrap();
    (client, server)
}

async fn subprocess() -> Client {
    let mut command = Command::new(env!("CARGO_BIN_EXE_true-ai-browser-mcp"));
    command.arg("--trust-loopback-scripts").kill_on_drop(true);
    timeout(
        Duration::from_secs(15),
        ().serve(TokioChildProcess::new(command).unwrap()),
    )
    .await
    .unwrap()
    .unwrap()
}

async fn tool(client: &Client, name: &'static str, args: Value, expect_error: bool) -> Value {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let result = timeout(Duration::from_secs(15), client.call_tool(params))
        .await
        .unwrap()
        .unwrap();
    let output: Value = serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
    assert_eq!(
        result.is_error == Some(true),
        expect_error,
        "{name}: {output}"
    );
    output
}

async fn ok(client: &Client, name: &'static str, args: Value) -> Value {
    let output = tool(client, name, args, false).await;
    assert_eq!(output["status"], "ok", "{name}: {output}");
    output
}

async fn snapshot(client: &Client) -> Value {
    ok(client, "browser_snapshot", json!({})).await
}

fn rows(snapshot: &Value) -> &[Value] {
    snapshot["snapshot"]["nodes"].as_array().unwrap()
}

fn reference<'a>(snapshot: &'a Value, name: &str) -> &'a str {
    rows(snapshot)
        .iter()
        .find(|row| row["name"] == name && row["ref"].is_string())
        .unwrap_or_else(|| panic!("missing {name} in {snapshot}"))["ref"]
        .as_str()
        .unwrap()
}

fn status(page: &Value) -> &str {
    rows(page)
        .iter()
        .find(|row| row["role"] == "status")
        .unwrap()["name"]
        .as_str()
        .unwrap()
}

async fn close(client: Client, server: JoinHandle<std::io::Result<()>>) {
    timeout(Duration::from_secs(15), client.cancel())
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(15), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_parallel_session_isolation() {
    let origin = counter_site().await;
    let browser = browser().await;
    let mut sessions = Vec::new();
    for _ in 0..15 {
        sessions.push(embedded(&browser).await);
    }
    assert!(matches!(
        browser.open().await,
        Err(BrowserError::PoolExhausted(_))
    ));
    for (client, _) in &sessions {
        ok(client, "browser_navigate", json!({"url":origin.base_url()})).await;
    }
    let a = snapshot(&sessions[0].0).await;
    let b = snapshot(&sessions[1].0).await;
    assert_eq!(
        tool(
            &sessions[1].0,
            "browser_click",
            json!({"ref":reference(&a, "Add item")}),
            true
        )
        .await["code"],
        "stale_reference"
    );
    ok(
        &sessions[1].0,
        "browser_click",
        json!({"ref":reference(&b, "Add item")}),
    )
    .await;
    assert_eq!(status(&snapshot(&sessions[1].0).await), "Items: 1");
    assert_eq!(status(&snapshot(&sessions[0].0).await), "Items: 0");
    let mut closing = JoinSet::new();
    for (client, server) in sessions {
        closing.spawn(close(client, server));
    }
    while let Some(task) = closing.join_next().await {
        task.unwrap();
    }
    let (client, server) = embedded(&browser).await;
    assert_eq!(
        tool(&client, "browser_snapshot", json!({}), true).await["code"],
        "no_document"
    );
    close(client, server).await;
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "required Phase 6 soak takes at least 30 minutes"]
async fn gate_sustained_parallel_load() {
    use true_ai_browser::net_audit::process_working_set;

    const SESSIONS: usize = 15;
    const LIMIT_BYTES: usize = 14_000_000_000;
    let origin = counter_site().await;
    let browser = browser().await;
    let mut sessions = Vec::new();
    for _ in 0..SESSIONS {
        let (client, server) = embedded(&browser).await;
        ok(
            &client,
            "browser_navigate",
            json!({"url":origin.base_url()}),
        )
        .await;
        let page = snapshot(&client).await;
        assert_eq!(status(&page), "Items: 0");
        sessions.push((client, server, page));
    }
    let started = Instant::now();
    let deadline = started + Duration::from_secs(30 * 60);
    let mut tasks = JoinSet::new();
    for (client, server, mut page) in sessions {
        tasks.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut count = 0;
            while tick.tick().await < deadline && Instant::now() < deadline {
                ok(
                    &client,
                    "browser_click",
                    json!({"ref":reference(&page, "Add item")}),
                )
                .await;
                page = snapshot(&client).await;
                count += 1;
                assert_eq!(status(&page), format!("Items: {count}"));
            }
            close(client, server).await;
            count
        });
    }
    let mut total = 0;
    let mut check = tokio::time::interval(Duration::from_secs(5));
    let mut progress = 0;
    while !tasks.is_empty() {
        tokio::select! {
            Some(task) = tasks.join_next() => {
                let count = task.unwrap();
                assert!(count >= 1_750, "underloaded session: {count} cycles");
                total += count;
            }
            _ = check.tick() => {
                let memory = process_working_set().unwrap();
                assert!(memory.peak_bytes < LIMIT_BYTES, "{memory:?}");
                let minute = started.elapsed().as_secs() / 60;
                if minute > progress {
                    println!("Soak minute {minute}: {} bytes peak working set", memory.peak_bytes);
                    progress = minute;
                }
            }
        }
    }
    assert!(started.elapsed() >= Duration::from_secs(30 * 60));
    assert_eq!(origin.captures().len(), SESSIONS);
    let peak = process_working_set().unwrap().peak_bytes;
    assert!(peak < LIMIT_BYTES);
    println!(
        "Soak: {SESSIONS} MCP sessions, {total} verified click/snapshot cycles, {:?}, {peak} bytes peak working set",
        started.elapsed()
    );
}

#[tokio::test]
async fn gate_task_success() {
    let site = MockHttp1Server::spawn_plain().await;
    route(&site, "/", include_str!("data/phase6/index.html"));
    route(&site, "/shipping.html", SHIPPING);
    route(&site, "/ticket.html", TICKET);
    route(&site, "/inventory.html", COUNTER);

    let client = subprocess().await;
    let url = site.base_url();
    ok(&client, "browser_navigate", json!({"url": url})).await;
    let home = snapshot(&client).await;
    assert_eq!(home["snapshot"]["title"], "Operations home");

    ok(
        &client,
        "browser_click",
        json!({"ref": reference(&home, "Shipping policy")}),
    )
    .await;
    let shipping = snapshot(&client).await;
    assert!(
        rows(&shipping)
            .iter()
            .any(|row| row["name"] == "Dispatch within two business days")
    );

    ok(
        &client,
        "browser_navigate",
        json!({"url": format!("{url}/ticket.html")}),
    )
    .await;
    let ticket = snapshot(&client).await;
    let batch = ok(
        &client,
        "browser_batch",
        json!({"actions": [
            {"action":"type","ref": reference(&ticket, "Subject"), "text":"Printer offline"},
            {"action":"click","ref": reference(&ticket, "Save draft")}
        ]}),
    )
    .await;
    assert_eq!(batch["completed"], 2);
    assert_eq!(
        status(&snapshot(&client).await),
        "Draft saved: Printer offline"
    );
    println!("Simple workflows: 3/3 passed (2, 4, and 4 MCP calls including verification)");
    client.cancel().await.unwrap();
}

#[tokio::test]
#[ignore = "reports the stretch metric separately from the simple task gate"]
async fn measure_long_task_success() {
    let site = counter_site().await;
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let mut page = snapshot(&client).await;
    let mut correct = 0;
    for expected in 1..=12 {
        ok(
            &client,
            "browser_click",
            json!({"ref":reference(&page, "Add item")}),
        )
        .await;
        page = snapshot(&client).await;
        if status(&page) == format!("Items: {expected}") {
            correct += 1;
        }
    }
    println!("Stretch workload: {correct}/12 correct checkpoints over 26 MCP calls");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn gate_agent_handoff_contract() {
    let site = MockHttp1Server::spawn_plain().await;
    route(&site, "/password.html", PASSWORD);
    route(&site, "/captcha.html", CAPTCHA);
    let client = subprocess().await;
    for (path, reason) in [("/password.html", "password"), ("/captcha.html", "captcha")] {
        let navigation = tool(
            &client,
            "browser_navigate",
            json!({"url":format!("{}{path}", site.base_url())}),
            false,
        )
        .await;
        assert_eq!(navigation["reason"], reason);
        for (tool_name, args) in [
            ("browser_snapshot", json!({})),
            ("browser_click", json!({"ref":"old_ref"})),
            ("browser_type", json!({"ref":"old_ref","text":"example"})),
            (
                "browser_batch",
                json!({"actions":[{"action":"click","ref":"old_ref"}]}),
            ),
        ] {
            assert_eq!(tool(&client, tool_name, args, false).await, navigation);
        }
        assert_eq!(
            navigation,
            json!({
                "status":"human_handoff","reason":reason,"completed":0,
                "message":"Continue this step in a human-controlled browser."
            })
        );
    }
    client.cancel().await.unwrap();
    assert_eq!(
        site.captures()
            .iter()
            .map(|request| request.target.as_str())
            .collect::<Vec<_>>(),
        ["/password.html", "/captcha.html"]
    );
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Python, psutil, Playwright Chromium and installed Chrome"]
async fn gate_memory_against_browsers() {
    use true_ai_browser::net_audit::process_working_set;

    const SESSIONS: usize = 15;
    async fn median_working_set() -> usize {
        let mut samples = Vec::new();
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            samples.push(process_working_set().unwrap().current_bytes);
        }
        samples.sort_unstable();
        samples[2]
    }

    let origin = counter_site().await;
    let baseline = timeout(
        Duration::from_secs(120),
        Command::new("python")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/phase6_memory.py"
            ))
            .args([
                "--url",
                &origin.base_url(),
                "--sessions",
                &SESSIONS.to_string(),
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        baseline.status.success(),
        "{}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    let baseline: Value = serde_json::from_slice(&baseline.stdout).unwrap();

    let browser = browser().await;
    let (client, server) = embedded(&browser).await;
    ok(
        &client,
        "browser_navigate",
        json!({"url":origin.base_url()}),
    )
    .await;
    snapshot(&client).await;
    close(client, server).await;
    let idle = median_working_set().await;
    let mut sessions = Vec::new();
    for _ in 0..SESSIONS {
        let (client, server) = embedded(&browser).await;
        ok(
            &client,
            "browser_navigate",
            json!({"url":origin.base_url()}),
        )
        .await;
        let page = snapshot(&client).await;
        assert_eq!(status(&page), "Items: 0");
        ok(
            &client,
            "browser_click",
            json!({"ref":reference(&page, "Add item")}),
        )
        .await;
        assert_eq!(status(&snapshot(&client).await), "Items: 1");
        sessions.push((client, server));
    }
    let loaded = median_working_set().await;
    let added = loaded.checked_sub(idle).filter(|bytes| *bytes > 0).unwrap();
    println!(
        "True AI: idle {idle}, loaded {loaded}, {:.0} incremental bytes/session",
        added as f64 / SESSIONS as f64
    );
    for engine in ["chrome", "chromium"] {
        let row = &baseline[engine];
        let baseline_idle = row["idle_bytes"].as_u64().unwrap();
        let baseline_loaded = row["loaded_bytes"].as_u64().unwrap();
        let increment = baseline_loaded
            .checked_sub(baseline_idle)
            .filter(|bytes| *bytes > 0)
            .unwrap();
        println!(
            "{engine} {}: idle {baseline_idle}, loaded {baseline_loaded}, {:.0} incremental bytes/session, {:.2}x True AI's increment",
            row["version"],
            increment as f64 / SESSIONS as f64,
            increment as f64 / added as f64
        );
    }
    for (client, server) in sessions {
        close(client, server).await;
    }
}

#[tokio::test]
#[ignore = "requires network access to a public HTTPS response-size fixture"]
async fn gate_latency_against_cloud_round_trip() {
    let origin = counter_site().await;
    let client = subprocess().await;
    ok(
        &client,
        "browser_navigate",
        json!({"url":origin.base_url()}),
    )
    .await;
    let mut page = snapshot(&client).await;
    let mut bytes = 0;
    let mut local = Vec::new();
    for count in 1..=21 {
        let args = json!({"ref":reference(&page, "Add item")});
        let start = Instant::now();
        let action = ok(&client, "browser_click", args).await;
        page = snapshot(&client).await;
        local.push(start.elapsed());
        assert_eq!(status(&page), format!("Items: {count}"));
        bytes = bytes.max(action.to_string().len() + page.to_string().len());
    }
    client.cancel().await.unwrap();

    let http = BrowserClient::new(ClientConfig::default(), &[]).unwrap();
    let url = format!("https://httpbingo.org/bytes/{bytes}");
    let warm = http.get(&url).await.unwrap();
    assert_eq!(warm.status.as_u16(), 200);
    let mut cloud = Vec::new();
    for _ in 0..11 {
        // Keep the public fixture traffic below two warmed requests per second.
        tokio::time::sleep(Duration::from_millis(550)).await;
        let start = Instant::now();
        let reply = http.get(&url).await.unwrap();
        cloud.push(start.elapsed());
        assert_eq!(reply.status.as_u16(), 200);
        assert_eq!(reply.body.len(), bytes);
    }
    local.sort_unstable();
    cloud.sort_unstable();
    let local_p95 = local[(local.len() * 95).div_ceil(100) - 1];
    let cloud_median = cloud[cloud.len() / 2];
    println!(
        "Latency ({bytes} payload bytes): local click + snapshot n={} p50 {:?}, p95 {local_p95:?}; one warmed cloud HTTPS round trip n={} p50 {cloud_median:?}, p95 {:?}",
        local.len(),
        local[local.len() / 2],
        cloud.len(),
        cloud[(cloud.len() * 95).div_ceil(100) - 1]
    );
    assert!(local_p95 < cloud_median);
}

#[tokio::test]
#[ignore = "requires the Python MCP SDK and a local tool-calling model server"]
async fn gate_live_agent_integration() {
    let model = std::env::var("TRUE_AI_PHASE6_MODEL").expect("set TRUE_AI_PHASE6_MODEL");
    let mut command = Command::new("python");
    command
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/phase6_agent.py"
        ))
        .args([
            "--browser",
            env!("CARGO_BIN_EXE_true-ai-browser-mcp"),
            "--model",
            &model,
        ])
        .kill_on_drop(true);
    if let Ok(endpoint) = std::env::var("TRUE_AI_PHASE6_MODEL_ENDPOINT") {
        command.args(["--endpoint", &endpoint]);
    }
    let result = timeout(Duration::from_secs(360), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    print!("{}", String::from_utf8_lossy(&result.stdout));
}

#[tokio::test]
async fn practical_read_large_homepage_without_gaps() {
    let site = MockHttp1Server::spawn_plain().await;
    let mut html = String::from("<title>Course catalogue</title><main>");
    for index in 0..120 {
        html.push_str(&format!("<a href='/contact'>Browse programme {index}</a>"));
    }
    html.push_str("<p>Duration is four months</p><footer><p>Contact: courses@example.test</p></footer></main>");
    route(&site, "/", &html);
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let preview = snapshot(&client).await;
    assert_eq!(preview["snapshot"]["truncated"], true);
    assert_eq!(preview["next_cursor"], "start");
    let mut cursor = preview["next_cursor"].clone();
    let mut ids = std::collections::HashSet::new();
    let mut names = std::collections::HashSet::new();
    let mut offset = 0;
    for _ in 0..40 {
        let page = ok(&client, "browser_snapshot", json!({"page_cursor":cursor})).await;
        assert_eq!(page["node_offset"], offset);
        assert_eq!(page["snapshot"]["truncated"], false);
        assert!(
            true_ai_browser::token_counter::count_tokens(&page["snapshot"].to_string()) <= 1500
        );
        for node in rows(&page) {
            assert!(ids.insert(node["id"].as_u64().unwrap()));
            if let Some(name) = node["name"].as_str() {
                names.insert(name.to_owned());
            }
        }
        offset += rows(&page).len();
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert!(cursor.is_null());
    for index in 0..120 {
        assert!(names.contains(&format!("Browse programme {index}")));
    }
    assert!(names.contains("Duration is four months"));
    assert!(names.contains("Contact: courses@example.test"));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn practical_paging_expires_after_mutation_and_navigation() {
    let site = MockHttp1Server::spawn_plain().await;
    let html = format!(
        "{COUNTER}{}",
        "<p>More catalogue information</p>".repeat(65)
    );
    route(&site, "/", &html);
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let page = ok(&client, "browser_snapshot", json!({"page_cursor":"start"})).await;
    let cursor = page["next_cursor"].as_str().unwrap();
    ok(
        &client,
        "browser_click",
        json!({"ref":reference(&page, "Add item")}),
    )
    .await;
    assert_eq!(
        tool(
            &client,
            "browser_snapshot",
            json!({"page_cursor":cursor}),
            true
        )
        .await["code"],
        "stale_cursor"
    );
    let page = ok(&client, "browser_snapshot", json!({"page_cursor":"start"})).await;
    assert_eq!(status(&page), "Items: 1");
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    assert_eq!(
        tool(
            &client,
            "browser_snapshot",
            json!({"page_cursor":page["next_cursor"]}),
            true
        )
        .await["code"],
        "stale_cursor"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn practical_paging_respects_handoff_and_tiny_budgets() {
    let site = MockHttp1Server::spawn_plain().await;
    route(
        &site,
        "/",
        "<title>Catalogue</title><p>Practical course information</p>",
    );
    route(&site, "/password.html", PASSWORD);
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    assert_eq!(
        tool(
            &client,
            "browser_snapshot",
            json!({"page_cursor":"start","remaining_context_tokens":1}),
            true
        )
        .await["code"],
        "snapshot_unavailable"
    );
    let page = ok(&client, "browser_snapshot", json!({"page_cursor":"start"})).await;
    assert!(page["next_cursor"].is_null());
    tool(
        &client,
        "browser_navigate",
        json!({"url":format!("{}/password.html",site.base_url())}),
        false,
    )
    .await;
    let handoff = tool(
        &client,
        "browser_snapshot",
        json!({"page_cursor":"start"}),
        false,
    )
    .await;
    assert_eq!(handoff["status"], "human_handoff");
    assert!(handoff.get("snapshot").is_none());
    assert!(handoff.get("next_cursor").is_none());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn practical_fragment_links_preserve_document_and_form_state() {
    let site = MockHttp1Server::spawn_plain().await;
    let html =
        format!("<a href='#details'>Skip to details</a>{TICKET}<p id='details'>More details</p>");
    route(&site, "/", &html);
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let before = snapshot(&client).await;
    ok(
        &client,
        "browser_type",
        json!({"ref":reference(&before, "Subject"), "text":"Keep this draft"}),
    )
    .await;
    let edited = snapshot(&client).await;
    let link = reference(&edited, "Skip to details");
    let action = ok(&client, "browser_click", json!({"ref":link})).await;
    assert_eq!(action["same_document"], true);
    let after = snapshot(&client).await;
    assert_eq!(
        after["snapshot"]["document_id"],
        edited["snapshot"]["document_id"]
    );
    assert_eq!(
        after["snapshot"]["revision"],
        edited["snapshot"]["revision"]
    );
    ok(
        &client,
        "browser_click",
        json!({"ref":reference(&after, "Save draft")}),
    )
    .await;
    assert_eq!(
        status(&snapshot(&client).await),
        "Draft saved: Keep this draft"
    );
    assert_eq!(site.captures().len(), 1);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn practical_heading_preserves_line_breaks_and_inline_words() {
    let site = MockHttp1Server::spawn_plain().await;
    route(
        &site,
        "/",
        "<title>Training</title><h1>Learn. Build.<br>Grow with APK.</h1><h2>Full<em>stack</em> training</h2>",
    );
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let page = snapshot(&client).await;
    let headings: Vec<_> = rows(&page)
        .iter()
        .filter(|row| row["role"] == "heading")
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        headings,
        ["Learn. Build. Grow with APK.", "Fullstack training"]
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn benchmark_regression_native_get_form() {
    let site = MockHttp1Server::spawn_plain().await;
    route(
        &site,
        "/",
        "<form method='get' action='/confirm'><label>Subject <input name='subject'></label><button>Send request</button></form>",
    );
    route(&site, "/confirm", "<title>Request received</title>");
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let page = snapshot(&client).await;
    ok(
        &client,
        "browser_type",
        json!({"ref":reference(&page,"Subject"),"text":"Printer offline"}),
    )
    .await;
    let page = snapshot(&client).await;
    ok(
        &client,
        "browser_click",
        json!({"ref":reference(&page,"Send request")}),
    )
    .await;
    let targets: Vec<_> = site
        .captures()
        .into_iter()
        .map(|request| request.target)
        .collect();
    assert_eq!(targets, ["/", "/confirm?subject=Printer+offline"]);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn benchmark_regression_native_details() {
    let site = MockHttp1Server::spawn_plain().await;
    route(
        &site,
        "/",
        "<details><summary>Show syllabus</summary><p>Week one: Rust ownership</p></details>",
    );
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let syllabus_visible = |page: &Value| {
        rows(page).iter().any(|row| {
            row["role"] == "paragraph"
                && row["name"] == "Week one: Rust ownership"
                && row["state"]["hidden"] != true
        })
    };
    let page = snapshot(&client).await;
    ok(
        &client,
        "browser_click",
        json!({"ref":reference(&page,"Show syllabus")}),
    )
    .await;
    let after = snapshot(&client).await;
    assert!(
        after["snapshot"]["revision"].as_u64() > page["snapshot"]["revision"].as_u64(),
        "summary click did not change the document"
    );
    assert!(syllabus_visible(&after));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn benchmark_regression_async_fetch() {
    let site = MockHttp1Server::spawn_plain().await;
    route(
        &site,
        "/",
        r#"<button id="load">Load availability</button>
        <output id="result">Availability pending</output>
        <script>document.getElementById("load").addEventListener("click", async () => {
            const reply = await fetch("/availability");
            document.getElementById("result").textContent = await reply.text();
        });</script>"#,
    );
    route(&site, "/availability", "Availability: three places");
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    let page = snapshot(&client).await;
    tool(
        &client,
        "browser_click",
        json!({"ref":reference(&page,"Load availability")}),
        false,
    )
    .await;
    let result = timeout(Duration::from_millis(750), async {
        loop {
            if status(&snapshot(&client).await) == "Availability: three places" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(result.is_ok(), "fetch-driven availability never appeared");
    assert!(
        site.captures()
            .iter()
            .any(|request| request.target == "/availability")
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn benchmark_regression_form_respects_cancel_and_origin() {
    let site = MockHttp1Server::spawn_plain().await;
    let other = MockHttp1Server::spawn_plain().await;
    route(&site, "/cancel", "<form id='form' action='/unexpected'><button>Send</button></form>
        <script>document.getElementById('form').addEventListener('submit', event => event.preventDefault());</script>");
    route(
        &site,
        "/cross",
        &format!(
            "<form action='{}'><button>Send</button></form>",
            other.base_url()
        ),
    );
    let client = subprocess().await;
    for path in ["/cancel", "/cross"] {
        ok(
            &client,
            "browser_navigate",
            json!({"url":format!("{}{path}", site.base_url())}),
        )
        .await;
        let page = snapshot(&client).await;
        let result = tool(
            &client,
            "browser_click",
            json!({"ref":reference(&page, "Send")}),
            path == "/cross",
        )
        .await;
        if path == "/cross" {
            assert_eq!(result["code"], "origin_not_allowed");
        } else {
            assert_eq!(result["status"], "ok");
        }
    }
    assert_eq!(site.captures().len(), 2);
    assert!(other.captures().is_empty());
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn benchmark_regression_fetch_rejects_cross_origin_redirect() {
    let site = MockHttp1Server::spawn_plain().await;
    let other = MockHttp1Server::spawn_plain().await;
    site.set_route_response(
        "/redirect",
        302,
        vec![("location".into(), other.base_url())],
        vec![],
    );
    route(
        &site,
        "/",
        r#"<output id="result">Pending</output><script>
        fetch("/redirect").then(
            () => { document.getElementById("result").textContent = "Unexpected success"; },
            () => { document.getElementById("result").textContent = "Fetch rejected"; }
        );
        </script>"#,
    );
    let client = subprocess().await;
    ok(&client, "browser_navigate", json!({"url":site.base_url()})).await;
    assert_eq!(status(&snapshot(&client).await), "Fetch rejected");
    assert_eq!(site.captures().len(), 2);
    assert!(other.captures().is_empty());
    client.cancel().await.unwrap();
}
