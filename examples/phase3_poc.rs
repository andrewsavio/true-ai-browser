mod support;

use std::fmt::Write as _;
use std::io;
use std::time::Duration;

use serde_json::Value;
use tokio::net::TcpListener;
use true_ai_browser::classifier::{ConfidenceFlag, Role};
use true_ai_browser::diff_engine::{BinaryDiff, NodeChange, SnapshotDiff};
use true_ai_browser::ocr_fallback::Fallback;
use true_ai_browser::snapshot::SemanticSnapshot;
use true_ai_browser::token_counter::count_tokens;
use true_ai_browser::{
    BrowserClient, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig, ScriptPolicy,
};

const PROOF: &str = include_str!("phase3_poc_proof.html");
const FIXTURE: &str = include_str!("phase3_poc_fixture.html");
const CANARY: &str = "PHASE3-DEMO-CANARY";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proof_path = support::proof_path("phase3_poc")?;
    let mut paragraphs = String::new();
    for index in 1..=80 {
        write!(
            paragraphs,
            "<p>Project note {index:02}. The report combines released work, current observations, and upcoming review items.</p>"
        )?;
    }
    let fixture = FIXTURE.replace("<!-- NOTES -->", &paragraphs);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(support::serve_html(listener, fixture));

    let client = BrowserClient::new(
        ClientConfig {
            request_timeout: Duration::from_secs(5),
            ..ClientConfig::default()
        },
        &[],
    )?;
    let pool = IsolatePool::new(IsolatePoolConfig::default()).await?;
    let mut session = BrowserSession::new(&pool, client)
        .await?
        .with_script_policy(ScriptPolicy::TrustedSameOrigin);
    let page = session.navigate(&format!("http://{address}/")).await?;
    server.await??;
    if page.scripts_executed != 1 || !page.script_issues.is_empty() {
        return Err(io::Error::other("fixture script failed").into());
    }

    let before = session.semantic_snapshot().await?;
    session
        .evaluate("document.querySelector('button').click()")
        .await?;
    let after = session.semantic_snapshot().await?;
    session.close().await;

    let original_status = status(&before)?;
    let updated_status = status(&after)?;
    let full = after.encode(12_000)?;
    let reduced = after.encode(600)?;
    let reduced_json: Value = serde_json::from_str(&reduced.json)?;
    let control_retained = reduced_json["nodes"].as_array().is_some_and(|nodes| {
        nodes
            .iter()
            .any(|node| node["role"] == "button" && node["name"] == "Publish report")
    });
    if count_tokens(&full.json) != full.tokens
        || count_tokens(&reduced.json) != reduced.tokens
        || full.tokens > 1_500
        || reduced.tokens > 200
        || reduced.tokens >= full.tokens
        || !reduced.truncated
        || !control_retained
    {
        return Err(io::Error::other("snapshot budget or control retention check failed").into());
    }

    let binary = BinaryDiff::between(&before, &after)?;
    let SnapshotDiff::Delta(delta) = binary.decode()? else {
        return Err(io::Error::other("expected a same-document delta").into());
    };
    let changed_status = matches!(&delta.changes[..], [NodeChange::Updated(node)]
        if node.role == Role::Status && node.name == updated_status);
    if original_status != "Awaiting review"
        || updated_status != "Report ready"
        || !changed_status
        || binary.apply(&before)? != after
    {
        return Err(io::Error::other("binary diff failed to reconstruct the new snapshot").into());
    }
    let diff_json = binary.to_json()?;
    let reset_json = BinaryDiff::between(
        &SemanticSnapshot::capture(&true_ai_browser::dom::Dom::parse(
            "<title>Previous page</title>",
        )?),
        &after,
    )?
    .to_json()?;
    if after.page().redacted_fields != 1
        || !after.nodes().iter().any(|node| node.name == "[redacted]")
        || [&full.json, &reduced.json, &diff_json, &reset_json]
            .iter()
            .any(|json| json.contains(CANARY))
        || reduced_json["untrusted_page_data"] != true
    {
        return Err(io::Error::other("page text redaction or provenance check failed").into());
    }
    let Fallback::Canvas(canvases) = after.fallback() else {
        return Err(io::Error::other("canvas fallback was not selected").into());
    };
    if canvases.len() != 1
        || after.page().flags != [ConfidenceFlag::Canvas]
        || after.page().tree_confidence != 80
    {
        return Err(io::Error::other("canvas coverage check failed").into());
    }

    let full_budget = format!("{} / {}", full.tokens, full.budget);
    let reduced_budget = format!("{} / {}", reduced.tokens, reduced.budget);
    let binary_size = format!("{} bytes", binary.as_bytes().len());
    let confidence = format!("{} / 100", after.page().tree_confidence);
    let redactions = after.page().redacted_fields.to_string();
    println!("Snapshot tokens: {full_budget}");
    println!("With 600 context tokens remaining: {reduced_budget}");
    println!("Before click: {original_status}");
    println!("After click: {updated_status}");
    println!("Binary delta: {binary_size}, reconstructed successfully");
    println!("Tree confidence: {confidence}, one canvas requires a crop");
    println!("Redacted page fields: {redactions}");
    println!("Verified: token budgets, semantic diff, redaction, and canvas routing.");
    if let Some(path) = proof_path {
        let values = [
            full_budget,
            reduced_budget,
            confidence,
            original_status.to_owned(),
            updated_status.to_owned(),
            binary_size,
            redactions,
        ];
        support::write_proof(&path, PROOF, &values)?;
        println!("Proof report: {}", path.display());
    }
    Ok(())
}

fn status(snapshot: &SemanticSnapshot) -> io::Result<&str> {
    snapshot
        .nodes()
        .iter()
        .find(|node| node.role == Role::Status)
        .map(|node| node.name.as_str())
        .ok_or_else(|| io::Error::other("missing report status"))
}
