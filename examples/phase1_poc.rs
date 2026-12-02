use std::io;
use std::sync::Arc;
use std::time::Duration;

use http::header::HeaderValue;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use true_ai_browser::{BrowserClient, ClientConfig};

const PATHS: [&str; 2] = ["/first", "/second"];
const HOOK_HEADER: &str = "x-phase1-poc";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(serve_demo(listener));

    let config = ClientConfig {
        request_timeout: Duration::from_secs(3),
        ..ClientConfig::default()
    };
    let client = BrowserClient::new(config, &[])?.with_hooks(
        Some(Arc::new(|request| {
            request
                .headers
                .insert(HOOK_HEADER, HeaderValue::from_static("enabled"));
            Ok(())
        })),
        None,
    );

    for path in PATHS {
        let response = client.get(&format!("http://{address}{path}")).await?;
        if response.status != http::StatusCode::OK || response.body.as_ref() != path.as_bytes() {
            return Err(io::Error::other(format!("unexpected response for {path}")).into());
        }
        println!("GET {path} -> {}", response.status);
    }
    server.await??;
    println!("Verified: two requests, one TCP connection, request hook observed.");
    Ok(())
}

async fn serve_demo(listener: TcpListener) -> io::Result<()> {
    let (stream, _) = listener.accept().await?;
    drop(listener);
    let mut stream = BufReader::new(stream);
    for path in PATHS {
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        if line != format!("GET {path} HTTP/1.1\r\n") {
            return Err(io::Error::other("unexpected request line"));
        }
        let mut hook_observed = false;
        loop {
            line.clear();
            if stream.read_line(&mut line).await? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete headers",
                ));
            }
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case(HOOK_HEADER)
                && value.trim() == "enabled"
            {
                hook_observed = true;
            }
        }
        if !hook_observed {
            return Err(io::Error::other("request hook header missing"));
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{path}",
            path.len()
        );
        stream.write_all(response.as_bytes()).await?;
        stream.flush().await?;
    }
    Ok(())
}
