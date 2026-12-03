use std::io;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

pub fn proof_path(example: &str) -> io::Result<Option<PathBuf>> {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("usage: {example} [--proof-html <output.html>]"),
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

pub async fn serve_html(listener: TcpListener, page: impl AsRef<str>) -> io::Result<()> {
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
    let page = page.as_ref();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len(),
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

pub fn write_proof(path: &Path, template: &str, fields: &[String]) -> io::Result<()> {
    let mut sections = template.split("<!-- VALUE -->");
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
