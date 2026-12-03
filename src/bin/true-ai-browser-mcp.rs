use std::env;

use true_ai_browser::mcp_server::serve_stdio;
use true_ai_browser::tools::{BrowserTools, NavigationPolicy};
use true_ai_browser::{
    BrowserClient, BrowserError, BrowserSession, ClientConfig, IsolatePool, IsolatePoolConfig,
};

#[tokio::main]
async fn main() -> Result<(), BrowserError> {
    let mut policy = NavigationPolicy::default();
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--allow-origin" => {
                let origin = args
                    .next()
                    .ok_or_else(|| BrowserError::config("--allow-origin requires a URL"))?;
                policy = policy.with_origin(&origin)?;
            }
            "--trust-loopback-scripts" => policy = policy.with_trusted_loopback_scripts(),
            "--help" => {
                eprintln!(
                    "Usage: true-ai-browser-mcp [--allow-origin URL] [--trust-loopback-scripts]"
                );
                return Ok(());
            }
            _ => return Err(BrowserError::config("unrecognized MCP server argument")),
        }
    }
    let pool = IsolatePool::new(IsolatePoolConfig::default()).await?;
    let client = BrowserClient::new(ClientConfig::default(), &[])?;
    let session = BrowserSession::new(&pool, client).await?;
    serve_stdio(BrowserTools::new(session, policy)).await?;
    Ok(())
}
