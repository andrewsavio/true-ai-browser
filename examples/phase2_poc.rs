mod support;

use std::io;
use std::time::Duration;

use serde::Deserialize;
use tokio::net::TcpListener;
use true_ai_browser::dom::Change;
use true_ai_browser::{
    BrowserClient, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig, ScriptPolicy,
};

const PAGE: &str = include_str!("phase2_poc_fixture.html");
const PROOF: &str = include_str!("phase2_poc_proof.html");

const INTERACT: &str = r##"
    const label = document.querySelector("label");
    const field = document.getElementById(label.getAttribute("for"));
    const status = document.getElementById("status");
    const before = status.textContent;
    field.value = "Ada";
    document.querySelector("button").click();
    ({
        label: label.textContent,
        value: field.value,
        before,
        after: status.textContent,
        state: status.getAttribute("data-state")
    })
"##;

#[derive(Deserialize)]
struct Interaction {
    label: String,
    value: String,
    before: String,
    after: String,
    state: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proof_path = support::proof_path("phase2_poc")?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(support::serve_html(listener, PAGE));

    let config = ClientConfig {
        request_timeout: Duration::from_secs(5),
        ..ClientConfig::default()
    };
    let client = BrowserClient::new(config, &[])?;
    let pool = IsolatePool::new(IsolatePoolConfig::default()).await?;
    let mut session = BrowserSession::new(&pool, client)
        .await?
        .with_script_policy(ScriptPolicy::TrustedSameOrigin);
    let page = session.navigate(&format!("http://{address}/")).await?;
    server.await??;
    if page.scripts_executed != 1 || !page.script_issues.is_empty() {
        return Err(
            io::Error::other(format!("fixture script failed: {:?}", page.script_issues)).into(),
        );
    }

    let previous_revision = session.revision().await?;
    let result = session
        .evaluate(INTERACT)
        .await?
        .ok_or_else(|| io::Error::other("interaction returned no result"))?;
    let interaction: Interaction = serde_json::from_value(result)?;
    let mutations = session.mutations_since(previous_revision).await?;
    let revision = session.revision().await?;
    let recorded_completion = mutations.iter().any(|mutation| matches!(
        &mutation.change,
        Change::Attribute { name, new: Some(value), .. } if name == "data-state" && value == "complete"
    ));
    if interaction.label != "Your name"
        || interaction.value != "Ada"
        || interaction.before != "Awaiting submission"
        || interaction.after != "Thanks, Ada!"
        || interaction.state != "complete"
        || !recorded_completion
        || mutations.len() as u64 != revision - previous_revision
    {
        return Err(io::Error::other("the form or DOM mutation checks failed").into());
    }
    session.close().await;

    println!(
        "Loaded: {} ({} DOM elements)",
        page.document.title, page.document.elements
    );
    println!("Classic scripts executed: {}", page.scripts_executed);
    println!(
        "Label: {} | Input: {}",
        interaction.label, interaction.value
    );
    println!("Before click: {}", interaction.before);
    println!("After click: {}", interaction.after);
    println!(
        "DOM mutations: {} (revision {previous_revision} -> {revision})",
        mutations.len()
    );
    println!("Verified: V8 form interaction and Rust DOM mutation tracking.");
    if let Some(path) = proof_path {
        let revision = format!("{previous_revision} -> {revision}");
        let fields = [
            page.document.title,
            page.document.elements.to_string(),
            page.scripts_executed.to_string(),
            interaction.label,
            interaction.value,
            interaction.before,
            interaction.after,
            mutations.len().to_string(),
            revision,
        ];
        support::write_proof(&path, PROOF, &fields)?;
        println!("Proof report: {}", path.display());
    }
    Ok(())
}
