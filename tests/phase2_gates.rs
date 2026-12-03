mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::MockHttp1Server;
use serde::Deserialize;
use serde_json::json;
use tracing_subscriber::prelude::*;
use true_ai_browser::dom::{Change, Dom, NodeKind};
use true_ai_browser::network_bridge::parse_document;
use true_ai_browser::{
    BrowserClient, BrowserError, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig,
    ScriptPolicy,
};

const HTML: &[u8] = br#"<!doctype html><title>Session fixture</title>
<main><button id="increment">Add</button><output id="count">0</output></main>
<script>
const button = document.querySelector("button#increment");
const output = document.getElementById("count");
button.addEventListener("click", () => {
    output.textContent = String(Number(output.textContent) + 1);
    output.setAttribute("data-changed", "yes");
});
globalThis.sessionMarker = 1;
</script>"#;

fn client() -> BrowserClient {
    BrowserClient::new(ClientConfig::default(), &[]).unwrap()
}

fn headers(mime: &str) -> Vec<(String, String)> {
    vec![("content-type".into(), mime.into())]
}

async fn fixture() -> MockHttp1Server {
    let server = MockHttp1Server::spawn_plain().await;
    server.set_response(200, headers("text/html"), HTML.to_vec());
    server
}

#[test]
fn html5_tree_and_encoding() {
    let dom = Dom::parse("<!doctype html><table>Foster<tr><td>Cell</table><template><p id=hidden>Hidden</template><svg><title>SVG</title></svg><p id=visible>Visible").unwrap();
    let body = dom.html_element("body").unwrap();
    let table = dom.select(body, "table").unwrap()[0];
    assert!(
        matches!(dom.node(dom.node(body).unwrap().children[0]).unwrap().kind, NodeKind::Text(ref value) if value == "Foster")
    );
    assert_eq!(dom.select(table, "tbody").unwrap().len(), 1);
    let template = dom.html_element("template").unwrap();
    let fragment = dom.node(template).unwrap().template_content.unwrap();
    assert!(matches!(
        dom.node(fragment).unwrap().kind,
        NodeKind::Fragment
    ));
    assert!(dom.element_by_id("hidden").is_none());
    assert_eq!(dom.select(fragment, "#hidden").unwrap().len(), 1);
    let svg = dom.select(body, "svg").unwrap()[0];
    assert!(
        matches!(&dom.node(svg).unwrap().kind, NodeKind::Element { namespace, .. } if namespace == "http://www.w3.org/2000/svg")
    );
    assert!(dom.element_by_id("visible").is_some());
    let meta = parse_document(
        b"<meta charset=windows-1252><title>caf\xe9",
        Some("text/html"),
    )
    .unwrap();
    assert_eq!(meta.title(), "café");
    let bom = parse_document(
        b"\xef\xbb\xbf<title>caf\xc3\xa9",
        Some("text/html; charset=windows-1252"),
    )
    .unwrap();
    assert_eq!(bom.title(), "café");
}

#[tokio::test]
async fn navigate_scripts_mutations_and_origin_policy() {
    let server = fixture().await;
    let other = fixture().await;
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let mut session = BrowserSession::new(&pool, client())
        .await
        .unwrap()
        .with_script_policy(ScriptPolicy::TrustedSameOrigin);
    let mut page = HTML.to_vec();
    page.extend(format!(r#"<script src="/title.js"></script><script type="module">throw 'skip';</script><script src="/cross.js"></script><script src="{}/private.js"></script>"#, other.base_url()).into_bytes());
    server.set_route_response("/start", 200, headers("text/html; charset=utf-8"), page);
    server.set_route_response(
        "/title.js",
        200,
        headers("text/javascript"),
        b"document.title = 'Fetched script';".to_vec(),
    );
    server.set_route_response(
        "/cross.js",
        302,
        vec![(
            "location".into(),
            format!("{}/private.js", other.base_url()),
        )],
        vec![],
    );
    let navigation = session
        .navigate(&format!("{}/start", server.base_url()))
        .await
        .unwrap();
    assert_eq!(navigation.document.title, "Fetched script");
    assert_eq!(navigation.scripts_executed, 2);
    assert_eq!(navigation.script_issues.len(), 2);
    assert!(other.captures().is_empty());

    let before = session.revision().await.unwrap();
    let script = r##"
        document.querySelector("#increment").click();
        const inserted = document.createElement("p");
        inserted.id = "inserted";
        inserted.appendChild(document.createTextNode("dynamic"));
        document.body.appendChild(inserted);
        [document.querySelector("#count").textContent, document.querySelector("#count").getAttribute("data-changed")]
    "##;
    assert_eq!(
        session.evaluate(script).await.unwrap(),
        Some(json!(["1", "yes"]))
    );
    let record = session.mutations_since(before).await.unwrap();
    assert!(record.iter().any(
        |item| matches!(&item.change, Change::Attribute { name, .. } if name == "data-changed")
    ));
    assert!(
        record
            .iter()
            .any(|item| matches!(item.change, Change::Inserted { .. }))
    );
    assert!(
        record
            .iter()
            .any(|item| matches!(item.change, Change::Removed { .. }))
    );
    let found = session.query_selector_all("p#inserted").await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(session.node(found[0]).await.unwrap().is_some());

    server.set_route_response(
        "/plain",
        200,
        headers("text/html"),
        b"<title>Second document".to_vec(),
    );
    session
        .navigate(&format!("{}/plain", server.base_url()))
        .await
        .unwrap();
    assert_eq!(session.revision().await.unwrap(), 0);
    assert_eq!(
        session.evaluate("typeof sessionMarker").await.unwrap(),
        Some(json!("undefined"))
    );
    session.close().await;
    assert!(matches!(
        session.document().await,
        Err(BrowserError::SessionClosed)
    ));
}

#[tokio::test]
async fn script_deadline_and_fresh_isolate() {
    let server = fixture().await;
    let pool = IsolatePool::new(IsolatePoolConfig {
        prewarm: 1,
        max_sessions: 1,
        script_timeout: Duration::from_millis(200),
    })
    .await
    .unwrap();
    let mut session = BrowserSession::new(&pool, client()).await.unwrap();
    assert!(matches!(
        BrowserSession::new(&pool, client()).await,
        Err(BrowserError::PoolExhausted(_))
    ));
    assert_eq!(
        session
            .navigate(&server.base_url())
            .await
            .unwrap()
            .scripts_executed,
        0
    );
    assert_eq!(
        session.evaluate("typeof sessionMarker").await.unwrap(),
        Some(json!("undefined"))
    );
    assert!(matches!(
        session
            .evaluate("Promise.resolve().then(() => { while(true) {} });")
            .await,
        Err(BrowserError::JavaScriptTimeout)
    ));
    assert_eq!(session.document().await.unwrap().title, "Session fixture");
    session.navigate(&server.base_url()).await.unwrap();
    assert_eq!(session.evaluate("6 * 7").await.unwrap(), Some(json!(42)));
    session.close().await;
    let mut replacement = BrowserSession::new(&pool, client()).await.unwrap();
    assert!(replacement.document().await.is_err());
    replacement.close().await;
}

struct Trace(Arc<Mutex<Vec<&'static str>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Trace {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0.lock().unwrap().push(attrs.metadata().name());
    }
}

const CLICK: &str =
    r#"document.querySelector("button").click(); document.querySelector("output").textContent"#;

#[tokio::test]
async fn gate_no_render_profile() {
    let server = fixture().await;
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let mut session = BrowserSession::new(&pool, client())
        .await
        .unwrap()
        .with_script_policy(ScriptPolicy::TrustedSameOrigin);
    let profile = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Trace(profile.clone()));
    let _active = tracing::subscriber::set_default(subscriber);
    session.navigate(&server.base_url()).await.unwrap();
    assert_eq!(session.evaluate(CLICK).await.unwrap(), Some(json!("1")));
    assert_eq!(
        session
            .evaluate(
                r#"[
        typeof document.body.getBoundingClientRect, typeof document.body.getContext,
        typeof globalThis.getComputedStyle, typeof globalThis.WebGLRenderingContext
    ]"#
            )
            .await
            .unwrap(),
        Some(json!(["undefined", "undefined", "undefined", "undefined"]))
    );
    session.close().await;
    let mut profile = profile.lock().unwrap().clone();
    profile.sort_unstable();
    profile.dedup();
    assert_eq!(
        profile,
        [
            "browser.create_context",
            "browser.evaluate",
            "browser.execute_javascript",
            "browser.navigate",
            "browser.parse_html"
        ]
    );
    println!(
        "instrumented navigate and interact profile: {}",
        profile.join(", ")
    );
}

#[tokio::test]
async fn gate_isolate_pool_speedup() {
    const SAMPLES: usize = 12;
    let client = client();
    let cold = IsolatePool::new(IsolatePoolConfig {
        prewarm: 0,
        max_sessions: SAMPLES,
        ..Default::default()
    })
    .await
    .unwrap();
    let warm = IsolatePool::new(IsolatePoolConfig {
        prewarm: SAMPLES,
        max_sessions: SAMPLES,
        ..Default::default()
    })
    .await
    .unwrap();
    async fn median(pool: &IsolatePool, client: &BrowserClient) -> Duration {
        let mut timings = Vec::new();
        let mut sessions = Vec::new();
        for _ in 0..SAMPLES {
            let started = Instant::now();
            sessions.push(BrowserSession::new(pool, client.clone()).await.unwrap());
            timings.push(started.elapsed());
        }
        for session in &mut sessions {
            session.close().await;
        }
        timings.sort_unstable();
        (timings[SAMPLES / 2 - 1] + timings[SAMPLES / 2]) / 2
    }
    let cold = median(&cold, &client).await;
    let warm = median(&warm, &client).await;
    let multiplier = cold.as_secs_f64() / warm.as_secs_f64();
    println!(
        "isolate checkout median: cold {cold:?}, warm {warm:?}, {multiplier:.2}x speedup over {SAMPLES} samples"
    );
    assert!(cold > warm);
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_idle_memory_and_parallel_capacity() {
    use tokio::task::JoinSet;
    use true_ai_browser::net_audit::process_working_set;

    let server = fixture().await;
    let baseline = process_working_set().unwrap().current_bytes;
    let pool = IsolatePool::new(IsolatePoolConfig::default())
        .await
        .unwrap();
    let client = client();
    let mut sessions = Vec::new();
    for batch in [10, 5] {
        let mut pending = JoinSet::new();
        for _ in 0..batch {
            let (pool, client, url) = (pool.clone(), client.clone(), server.base_url());
            pending.spawn(async move {
                let mut session = BrowserSession::new(&pool, client)
                    .await
                    .unwrap()
                    .with_script_policy(ScriptPolicy::TrustedSameOrigin);
                let page = session.navigate(&url).await.unwrap();
                assert!(page.script_issues.is_empty());
                assert_eq!(session.evaluate(CLICK).await.unwrap(), Some(json!("1")));
                session
            });
        }
        while let Some(task) = pending.join_next().await {
            sessions.push(task.unwrap());
        }
        let memory = process_working_set().unwrap();
        match sessions.len() {
            10 => {
                let incremental = memory.current_bytes.saturating_sub(baseline);
                println!(
                    "idle memory: baseline {baseline}, total working set {}, incremental {incremental}, mean increment {} bytes/session",
                    memory.current_bytes,
                    incremental / 10
                );
                assert!(memory.current_bytes <= 50_000_000 * 10);
            }
            15 => {
                println!(
                    "parallel capacity: 15 loaded and interactive sessions; process working set {}, peak {} bytes",
                    memory.current_bytes, memory.peak_bytes
                );
                assert!(memory.peak_bytes < 14_000_000_000);
            }
            _ => unreachable!(),
        }
    }
    assert!(matches!(
        BrowserSession::new(&pool, client).await,
        Err(BrowserError::PoolExhausted(_))
    ));
    for session in &mut sessions {
        session.close().await;
    }
}

#[derive(Deserialize)]
struct Sample {
    url: String,
    body: Option<String>,
    content_type: Option<String>,
    error: Option<String>,
}

#[test]
#[ignore = "collect public HTML with scripts/collect_phase2_corpus.py before running"]
fn gate_dom_corpus() {
    let folder = std::path::PathBuf::from(
        std::env::var_os("TRUE_AI_PHASE2_CORPUS").unwrap_or_else(|| "target/phase2-corpus".into()),
    );
    let samples: Vec<Sample> =
        serde_json::from_slice(&std::fs::read(folder.join("manifest.json")).unwrap()).unwrap();
    let expected = include_str!("data/phase2-sites.txt").lines();
    assert_eq!(samples.len(), 100);
    assert!(
        samples
            .iter()
            .map(|sample| sample.url.as_str())
            .eq(expected)
    );
    let mut passed = 0;
    for sample in samples {
        let outcome = match sample.body {
            Some(body) => std::fs::read(folder.join(body))
                .map_err(|err| err.to_string())
                .and_then(|html| {
                    if html.is_empty() {
                        return Err("empty HTML response".into());
                    }
                    let dom = parse_document(&html, sample.content_type.as_deref())
                        .map_err(|err| err.to_string())?;
                    verify_tree(&dom)
                }),
            None => Err(format!(
                "capture: {}",
                sample.error.as_deref().unwrap_or("unknown failure")
            )),
        };
        match outcome {
            Ok(()) => passed += 1,
            Err(error) => println!("{}: {error}", sample.url),
        }
    }
    println!("DOM corpus: {passed}/100 passed (capture failures included)");
    assert!(passed >= 95);
}

fn verify_tree(dom: &Dom) -> Result<(), String> {
    let invalid = || "invalid HTML tree".to_owned();
    let html = dom.html_element("html").ok_or_else(invalid)?;
    let head = dom.html_element("head").ok_or_else(invalid)?;
    let body = dom
        .html_element("body")
        .or_else(|| dom.html_element("frameset"))
        .ok_or_else(invalid)?;
    if dom.node(html).and_then(|node| node.parent) != Some(Dom::ROOT)
        || dom.node(head).and_then(|node| node.parent) != Some(html)
        || dom.node(body).and_then(|node| node.parent) != Some(html)
    {
        return Err(invalid());
    }
    let mut visited = std::collections::HashSet::new();
    let mut pending = vec![(Dom::ROOT, None)];
    while let Some((id, parent)) = pending.pop() {
        let node = dom.node(id).ok_or_else(invalid)?;
        if !visited.insert(id) || node.parent != parent {
            return Err(invalid());
        }
        pending.extend(node.children.iter().map(|&child| (child, Some(id))));
        if let Some(template) = node.template_content {
            pending.push((template, None));
        }
    }
    Ok(())
}
