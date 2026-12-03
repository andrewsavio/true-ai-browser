mod support;

use std::collections::BTreeSet;
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use rmcp::{ServiceExt, model::CallToolRequestParams, transport::TokioChildProcess};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use true_ai_browser::tools::TOOL_NAMES;

const PAGE: &str = include_str!("phase4_poc_fixture.html");
const PROTECTED: &str =
    "<title>Protected fixture</title><input type=password value=PHASE4-PROOF-CANARY>";
const PROOF: &str = include_str!("phase4_poc_proof.html");

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let proof_path = support::proof_path("phase4_poc")?;
    let page = TcpListener::bind("127.0.0.1:0").await?;
    let protected = TcpListener::bind("127.0.0.1:0").await?;
    let page_url = format!("http://{}/", page.local_addr()?);
    let protected_url = format!("http://{}/", protected.local_addr()?);
    let page_server = tokio::spawn(support::serve_html(page, PAGE));
    let protected_server = tokio::spawn(support::serve_html(protected, PROTECTED));

    let mut command = Command::new(server_executable()?);
    command.arg("--trust-loopback-scripts");
    let client = tokio::time::timeout(
        Duration::from_secs(15),
        ().serve(TokioChildProcess::new(command)?),
    )
    .await??;
    let listed = client.list_tools(None).await?;
    let tools: BTreeSet<_> = listed.tools.iter().map(|tool| tool.name.as_ref()).collect();
    require(
        tools == TOOL_NAMES.iter().copied().collect(),
        "the server returned unexpected tools",
    )?;

    let call = |name: &'static str, arguments: Value| {
        let client = &client;
        async move {
            let arguments = arguments
                .as_object()
                .cloned()
                .ok_or_else(|| io::Error::other("tool arguments must be an object"))?;
            let params = CallToolRequestParams::new(name).with_arguments(arguments);
            let result = client.call_tool(params).await?;
            let text = result
                .content
                .first()
                .and_then(|content| content.as_text())
                .ok_or_else(|| io::Error::other("missing MCP text response"))?;
            let payload = serde_json::from_str::<Value>(&text.text)?;
            Ok::<_, Box<dyn Error>>((payload, result.is_error == Some(true)))
        }
    };

    let (loaded, load_error) = call("browser_navigate", json!({"url": page_url})).await?;
    require(
        !load_error && loaded["status"] == "ok",
        "the report page did not load",
    )?;
    let (before, before_error) = call("browser_snapshot", json!({})).await?;
    require(!before_error, "the original snapshot failed")?;
    let original = semantic_name(&before, "status")?;
    let reference = snapshot_rows(&before)?
        .iter()
        .find(|row| row["name"] == "Advance check")
        .and_then(|row| row["ref"].as_str())
        .ok_or_else(|| io::Error::other("the action reference is missing"))?;

    let actions = vec![json!({"action": "click", "ref": reference}); 5];
    let (batch, batch_error) = call("browser_batch", json!({"actions": actions})).await?;
    let completed = batch["completed"].as_u64().unwrap_or_default();
    let net_diffs = usize::from(batch["diff"].is_object());
    let changed = batch["diff"]["diff"]["delta"]["changes"].as_array();
    require(
        !batch_error
            && batch["status"] == "ok"
            && original == "0"
            && completed == 5
            && net_diffs == 1
            && changed
                .is_some_and(|changes| changes.len() == 1 && changes[0]["updated"]["name"] == "5"),
        "the batch did not return the expected net diff",
    )?;

    let (stale, stale_error) = call("browser_click", json!({"ref": reference})).await?;
    require(
        stale_error && stale["code"] == "stale_reference",
        "a stale reference was not rejected",
    )?;
    let (after, after_error) = call("browser_snapshot", json!({})).await?;
    let updated = semantic_name(&after, "status")?;
    require(
        !after_error && updated == "5",
        "the fresh snapshot did not confirm the update",
    )?;

    let (handoff, handoff_error) = call("browser_navigate", json!({"url": protected_url})).await?;
    require(
        !handoff_error
            && handoff["status"] == "human_handoff"
            && handoff["reason"] == "password"
            && handoff["completed"] == 0
            && handoff.get("refs").is_none()
            && handoff.get("snapshot").is_none()
            && handoff.get("diff").is_none()
            && !handoff.to_string().contains("PHASE4-PROOF-CANARY"),
        "password handoff did not suppress protected page data",
    )?;
    client.cancel().await?;
    page_server.await??;
    protected_server.await??;

    println!(
        "Official MCP client connected over stdio; {} tools discovered",
        tools.len()
    );
    println!("Counter before batch: {original}");
    println!("Counter after batch: {updated}");
    println!("Batch: {completed} actions, {net_diffs} net diff");
    println!("Previous action reference: rejected as stale");
    println!("Protected page: password handoff");
    println!("Verified: MCP lifecycle, batched actions, reference expiry, and handoff.");
    if let Some(path) = proof_path {
        let fields = [
            tools.len().to_string(),
            completed.to_string(),
            net_diffs.to_string(),
            original.to_owned(),
            updated.to_owned(),
            stale["code"].as_str().unwrap_or_default().replace('_', " "),
            handoff["reason"].as_str().unwrap_or_default().to_owned(),
        ];
        support::write_proof(&path, PROOF, &fields)?;
        println!("Proof report: {}", path.display());
    }
    Ok(())
}

fn server_executable() -> io::Result<PathBuf> {
    let demo = std::env::current_exe()?;
    let profile = demo
        .parent()
        .and_then(|examples| examples.parent())
        .ok_or_else(|| io::Error::other("could not find the Cargo profile directory"))?;
    let binary = profile.join(format!(
        "true-ai-browser-mcp{}",
        std::env::consts::EXE_SUFFIX
    ));
    if !binary.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "build the server first with cargo build --locked --bin true-ai-browser-mcp",
        ));
    }
    Ok(binary)
}

fn snapshot_rows(payload: &Value) -> io::Result<&[Value]> {
    payload["snapshot"]["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other("missing semantic snapshot"))
}

fn semantic_name<'a>(payload: &'a Value, role: &str) -> io::Result<&'a str> {
    snapshot_rows(payload)?
        .iter()
        .find(|row| row["role"] == role)
        .and_then(|row| row["name"].as_str())
        .ok_or_else(|| io::Error::other("missing semantic node name"))
}

fn require(condition: bool, message: &'static str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
