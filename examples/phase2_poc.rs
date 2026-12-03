use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
    let proof_path = proof_path()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(serve_demo(listener));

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
        write_proof(&path, &fields)?;
        println!("Proof report: {}", path.display());
    }
    Ok(())
}

fn proof_path() -> io::Result<Option<PathBuf>> {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: phase2_poc [--proof-html <output.html>]",
        )
    };
    match args.next() {
        None => Ok(None),
        Some(flag) if flag == "--proof-html" => {
            let path = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage());
            }
            Ok(Some(path.into()))
        }
        Some(_) => Err(usage()),
    }
}

async fn serve_demo(listener: TcpListener) -> io::Result<()> {
    let (stream, _) = listener.accept().await?;
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    if line != "GET / HTTP/1.1\r\n" {
        return Err(io::Error::other("unexpected fixture request"));
    }
    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete fixture headers",
            ));
        }
        if line == "\r\n" {
            break;
        }
    }
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
        PAGE.len(),
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

fn write_proof(path: &Path, fields: &[String]) -> io::Result<()> {
    let mut sections = PROOF.split("<!-- VALUE -->");
    let invalid_template = || io::Error::other("proof template fields and values differ");
    let mut output = sections.next().unwrap_or_default().to_owned();
    for value in fields {
        output.push_str(
            &value
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        );
        output.push_str(sections.next().ok_or_else(invalid_template)?);
    }
    if sections.next().is_some() {
        return Err(invalid_template());
    }
    std::fs::write(path, output)
}
