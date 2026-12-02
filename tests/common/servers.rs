use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use boring::ssl::{AlpnError, SslAcceptor};
use brotli::CompressorWriter as BrotliEncoder;
use flate2::Compression;
use flate2::write::{DeflateEncoder, GzEncoder};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_boring::SslStream;
use tokio_util::sync::CancellationToken;

use super::pki::TestPki;

// ---------------------------------------------------------------------------
// Shared HTTP/1.1 Wire Capture, Parser & TLS Acceptor Helper
// ---------------------------------------------------------------------------

/// Captured HTTP/1.1 request preserving exact request line, header order, and original casing.
#[derive(Debug, Clone)]
pub struct CapturedHttp1Request {
    pub raw_request_line: String,
    pub method: String,
    pub target: String,
    pub version: String,
    pub raw_headers: Vec<(String, String)>,
    pub cookies: Vec<(String, String)>,
    pub body: Vec<u8>,
}

trait ZeroLinger {
    fn trigger_rst(&self);
}

impl ZeroLinger for TcpStream {
    fn trigger_rst(&self) {
        let _ = self.set_zero_linger();
    }
}

impl ZeroLinger for SslStream<TcpStream> {
    fn trigger_rst(&self) {
        let _ = self.get_ref().set_zero_linger();
    }
}

fn build_h1_tls_acceptor(pki: &TestPki) -> Arc<SslAcceptor> {
    let mut builder = pki
        .boring_ssl_acceptor_builder()
        .expect("failed to build HTTP/1.1 SslAcceptor");
    let alpn_wire: &'static [u8] = b"\x08http/1.1";
    builder.set_alpn_select_callback(move |_, client| {
        boring::ssl::select_next_proto(alpn_wire, client).ok_or(AlpnError::NOACK)
    });
    Arc::new(builder.build())
}

async fn read_http1_request<S>(
    stream: &mut S,
    cancel: &CancellationToken,
) -> Result<Option<CapturedHttp1Request>, String>
where
    S: AsyncRead + Unpin,
{
    let mut header_buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        let n = tokio::select! {
            _ = cancel.cancelled() => return Ok(None),
            res = stream.read(&mut byte) => res.map_err(|e| format!("H1 read error: {e}"))?,
        };
        if n == 0 {
            if header_buf.is_empty() {
                return Ok(None);
            }
            return Err("unexpected EOF in HTTP/1.1 headers".to_string());
        }
        header_buf.push(byte[0]);
        if header_buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if header_buf.len() > 64 * 1024 {
            return Err("HTTP/1.1 header block exceeds 64 KiB".to_string());
        }
    }

    let header_str = String::from_utf8_lossy(&header_buf[..header_buf.len() - 4]).into_owned();
    let mut lines = header_str.split("\r\n");
    let raw_request_line = lines
        .next()
        .ok_or_else(|| "missing HTTP/1.1 request line".to_string())?
        .to_string();
    let mut parts = raw_request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP/1.1 method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "missing HTTP/1.1 target".to_string())?
        .to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut raw_headers = Vec::new();
    let mut cookies = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_val = val.trim().to_string();
            if name.eq_ignore_ascii_case("content-length")
                && let Ok(n) = trimmed_val.parse::<usize>()
            {
                content_length = Some(n);
            }
            if name.eq_ignore_ascii_case("transfer-encoding")
                && trimmed_val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
            if name.eq_ignore_ascii_case("cookie") {
                for pair in trimmed_val.split(';') {
                    let pair = pair.trim();
                    if let Some((ck, cv)) = pair.split_once('=') {
                        cookies.push((ck.trim().to_string(), cv.trim().to_string()));
                    }
                }
            }
            raw_headers.push((name.to_string(), trimmed_val));
        }
    }

    let body = if chunked {
        read_chunked_body(stream, cancel).await?
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        if len > 0 {
            tokio::select! {
                _ = cancel.cancelled() => return Ok(None),
                res = stream.read_exact(&mut buf) => res.map_err(|e| format!("H1 body read error: {e}"))?,
            };
        }
        buf
    } else {
        Vec::new()
    };

    Ok(Some(CapturedHttp1Request {
        raw_request_line,
        method,
        target,
        version,
        raw_headers,
        cookies,
        body,
    }))
}

async fn read_chunked_body<S>(
    stream: &mut S,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
{
    let mut body = Vec::new();
    loop {
        let size_line = read_crlf_line(stream, cancel).await?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|e| format!("invalid chunked size '{hex_part}': {e}"))?;
        if chunk_len == 0 {
            loop {
                let trailer = read_crlf_line(stream, cancel).await?;
                if trailer.is_empty() {
                    break;
                }
            }
            break;
        }
        let mut chunk = vec![0u8; chunk_len];
        tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
            res = stream.read_exact(&mut chunk) => res.map_err(|e| format!("chunk read error: {e}"))?,
        };
        body.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
            res = stream.read_exact(&mut crlf) => res.map_err(|e| format!("chunk CRLF read error: {e}"))?,
        };
    }
    Ok(body)
}

async fn read_crlf_line<S>(stream: &mut S, cancel: &CancellationToken) -> Result<String, String>
where
    S: AsyncRead + Unpin,
{
    let mut line = Vec::with_capacity(64);
    let mut b = [0u8; 1];
    loop {
        let n = tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
            res = stream.read(&mut b) => res.map_err(|e| format!("line read error: {e}"))?,
        };
        if n == 0 {
            return Err("unexpected EOF reading line".to_string());
        }
        line.push(b[0]);
        if line.ends_with(b"\r\n") {
            line.truncate(line.len() - 2);
            return Ok(String::from_utf8_lossy(&line).into_owned());
        }
        if line.len() > 8192 {
            return Err("line too long".to_string());
        }
    }
}

fn should_close(req: &CapturedHttp1Request) -> bool {
    req.raw_headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"))
}

async fn write_http1_response<S>(
    stream: &mut S,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
    close: bool,
) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let conn_val = if close { "close" } else { "keep-alive" };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: {}\r\n",
        status,
        reason_phrase(status),
        body.len(),
        conn_val
    );
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("content-length") && !k.eq_ignore_ascii_case("connection") {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn path_without_query(target: &str) -> &str {
    target.split('?').next().unwrap_or(target)
}

// ---------------------------------------------------------------------------
// 1. MockHttp1Server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Http1RespSpec {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct Http1ServerState {
    default_resp: Http1RespSpec,
    routes: HashMap<String, Http1RespSpec>,
    captures: Vec<CapturedHttp1Request>,
}

/// Local HTTP/1.1 server (plain or TLS with ALPN `http/1.1`) recording exact raw header order and casing.
pub struct MockHttp1Server {
    addr: SocketAddr,
    use_tls: bool,
    state: Arc<Mutex<Http1ServerState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockHttp1Server {
    pub async fn spawn_plain() -> Self {
        Self::spawn_inner(None).await
    }

    pub async fn spawn_tls(pki: &TestPki) -> Self {
        Self::spawn_inner(Some(build_h1_tls_acceptor(pki))).await
    }

    async fn spawn_inner(acceptor: Option<Arc<SslAcceptor>>) -> Self {
        let use_tls = acceptor.is_some();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockHttp1Server");
        let addr = listener.local_addr().expect("http1 local_addr");
        let state = Arc::new(Mutex::new(Http1ServerState {
            default_resp: Http1RespSpec {
                status: 200,
                headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
                body: b"ok".to_vec(),
            },
            routes: HashMap::new(),
            captures: Vec::new(),
        }));
        let cancel = CancellationToken::new();

        let task_state = Arc::clone(&state);
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((tcp, _)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_acc = acceptor.clone();
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    if let Some(acc) = conn_acc {
                                        if let Ok(mut tls) = tokio_boring::accept(&acc, tcp).await {
                                            handle_h1_server_conn(&mut tls, conn_state, conn_cancel).await;
                                        }
                                    } else {
                                        let mut tcp = tcp;
                                        handle_h1_server_conn(&mut tcp, conn_state, conn_cancel).await;
                                    }
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Self {
            addr,
            use_tls,
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        let scheme = if self.use_tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_response(&self, status: u16, headers: Vec<(String, String)>, body: Vec<u8>) {
        self.state
            .lock()
            .expect("http1 state poisoned")
            .default_resp = Http1RespSpec {
            status,
            headers,
            body,
        };
    }

    pub fn set_route_response(
        &self,
        path: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) {
        self.state
            .lock()
            .expect("http1 state poisoned")
            .routes
            .insert(
                path.to_string(),
                Http1RespSpec {
                    status,
                    headers,
                    body,
                },
            );
    }

    pub fn captures(&self) -> Vec<CapturedHttp1Request> {
        self.state
            .lock()
            .expect("http1 state poisoned")
            .captures
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockHttp1Server {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_h1_server_conn<S>(
    stream: &mut S,
    state: Arc<Mutex<Http1ServerState>>,
    cancel: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_http1_request(stream, &cancel).await {
            Ok(Some(r)) => r,
            Ok(None) | Err(_) => return,
        };
        let close = should_close(&req);
        let path = path_without_query(&req.target).to_string();
        let spec = {
            let mut guard = state.lock().expect("http1 state poisoned");
            guard.captures.push(req);
            guard
                .routes
                .get(&path)
                .cloned()
                .unwrap_or_else(|| guard.default_resp.clone())
        };
        if write_http1_response(stream, spec.status, &spec.headers, &spec.body, close)
            .await
            .is_err()
        {
            return;
        }
        if close {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// 2. MockRedirectServer
// ---------------------------------------------------------------------------

struct RedirectServerState {
    cross_origin_target: Option<String>,
    custom_routes: HashMap<String, (u16, String)>,
    captures: Vec<CapturedHttp1Request>,
}

/// Local HTTP/1.1 server exercising `301`/`302`/`303`/`307`/`308`, relative paths, chains, loops, and cross-origin redirects.
pub struct MockRedirectServer {
    addr: SocketAddr,
    use_tls: bool,
    state: Arc<Mutex<RedirectServerState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockRedirectServer {
    pub async fn spawn_plain() -> Self {
        Self::spawn_inner(None).await
    }

    pub async fn spawn_tls(pki: &TestPki) -> Self {
        Self::spawn_inner(Some(build_h1_tls_acceptor(pki))).await
    }

    async fn spawn_inner(acceptor: Option<Arc<SslAcceptor>>) -> Self {
        let use_tls = acceptor.is_some();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockRedirectServer");
        let addr = listener.local_addr().expect("redirect local_addr");
        let state = Arc::new(Mutex::new(RedirectServerState {
            cross_origin_target: None,
            custom_routes: HashMap::new(),
            captures: Vec::new(),
        }));
        let cancel = CancellationToken::new();

        let task_state = Arc::clone(&state);
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((tcp, _)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_acc = acceptor.clone();
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    if let Some(acc) = conn_acc {
                                        if let Ok(mut tls) = tokio_boring::accept(&acc, tcp).await {
                                            handle_redirect_conn(&mut tls, conn_state, conn_cancel).await;
                                        }
                                    } else {
                                        let mut tcp = tcp;
                                        handle_redirect_conn(&mut tcp, conn_state, conn_cancel).await;
                                    }
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Self {
            addr,
            use_tls,
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        let scheme = if self.use_tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_cross_origin_target(&self, url: impl Into<String>) {
        self.state
            .lock()
            .expect("redirect state poisoned")
            .cross_origin_target = Some(url.into());
    }

    pub fn add_route(&self, path: impl Into<String>, status: u16, location: impl Into<String>) {
        self.state
            .lock()
            .expect("redirect state poisoned")
            .custom_routes
            .insert(path.into(), (status, location.into()));
    }

    pub fn captures(&self) -> Vec<CapturedHttp1Request> {
        self.state
            .lock()
            .expect("redirect state poisoned")
            .captures
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockRedirectServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_redirect_conn<S>(
    stream: &mut S,
    state: Arc<Mutex<RedirectServerState>>,
    cancel: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_http1_request(stream, &cancel).await {
            Ok(Some(r)) => r,
            Ok(None) | Err(_) => return,
        };
        let close = should_close(&req);
        let target = req.target.clone();
        let path = path_without_query(&target).to_string();

        let (custom, cross_target) = {
            let mut guard = state.lock().expect("redirect state poisoned");
            guard.captures.push(req.clone());
            (
                guard.custom_routes.get(&path).cloned(),
                guard.cross_origin_target.clone(),
            )
        };

        let (status, headers, body) = if let Some((st, loc)) = custom {
            (st, vec![("Location".to_string(), loc)], Vec::new())
        } else {
            match path.as_str() {
                "/301" => (301, vec![("Location".to_string(), "/echo".to_string())], Vec::new()),
                "/302" => (302, vec![("Location".to_string(), "/echo".to_string())], Vec::new()),
                "/303" => (303, vec![("Location".to_string(), "/echo".to_string())], Vec::new()),
                "/307" => (307, vec![("Location".to_string(), "/echo".to_string())], Vec::new()),
                "/308" => (308, vec![("Location".to_string(), "/echo".to_string())], Vec::new()),
                "/rel" | "/rel/step1" => (
                    302,
                    vec![("Location".to_string(), "../target/step2?from=rel".to_string())],
                    Vec::new(),
                ),
                "/loop" => (302, vec![("Location".to_string(), "/loop-b".to_string())], Vec::new()),
                "/loop-b" => (302, vec![("Location".to_string(), "/loop".to_string())], Vec::new()),
                "/cross-origin" => {
                    let loc = extract_query_param(&target, "target")
                        .or(cross_target)
                        .unwrap_or_else(|| "/echo".to_string());
                    (302, vec![("Location".to_string(), loc)], Vec::new())
                }
                _ if path.starts_with("/chain/") => {
                    let n_str = path.trim_start_matches("/chain/");
                    let n = n_str.parse::<usize>().unwrap_or(1);
                    let next = if n > 1 {
                        format!("/chain/{}", n - 1)
                    } else {
                        "/echo".to_string()
                    };
                    (302, vec![("Location".to_string(), next)], Vec::new())
                }
                "/echo" | "/target/step2" => {
                    let echo_json = serde_json::json!({
                        "method": req.method,
                        "target": req.target,
                        "headers": req.raw_headers,
                        "cookies": req.cookies,
                        "body_utf8": String::from_utf8_lossy(&req.body),
                    });
                    let body = serde_json::to_vec(&echo_json).unwrap_or_else(|_| b"{}".to_vec());
                    (
                        200,
                        vec![("Content-Type".to_string(), "application/json".to_string())],
                        body,
                    )
                }
                _ => (404, vec![], b"not found".to_vec()),
            }
        };

        if write_http1_response(stream, status, &headers, &body, close)
            .await
            .is_err()
        {
            return;
        }
        if close {
            return;
        }
    }
}

fn extract_query_param(target: &str, key: &str) -> Option<String> {
    let (_, query) = target.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && percent_decode(k) == key
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 3. MockCompressionServer
// ---------------------------------------------------------------------------

/// Supported HTTP `Content-Encoding` modes for [`MockCompressionServer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionEncoding {
    Brotli,
    Zstd,
    Gzip,
    Deflate,
    Identity,
}

impl CompressionEncoding {
    fn as_header_value(self) -> Option<&'static str> {
        match self {
            Self::Brotli => Some("br"),
            Self::Zstd => Some("zstd"),
            Self::Gzip => Some("gzip"),
            Self::Deflate => Some("deflate"),
            Self::Identity => None,
        }
    }

    fn from_segment(seg: &str) -> Option<Self> {
        match seg {
            "br" => Some(Self::Brotli),
            "zstd" => Some(Self::Zstd),
            "gzip" => Some(Self::Gzip),
            "deflate" => Some(Self::Deflate),
            "identity" => Some(Self::Identity),
            _ => None,
        }
    }
}

struct CompressionServerState {
    payload: Vec<u8>,
    bomb_bytes: usize,
}

/// Local HTTP/1.1 server serving `br`/`zstd`/`gzip`/`deflate`/`identity`, corrupt streams,
/// and lazy chunked streaming decompression bombs (`> 64 MiB`) without OOMing.
pub struct MockCompressionServer {
    addr: SocketAddr,
    use_tls: bool,
    state: Arc<Mutex<CompressionServerState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockCompressionServer {
    pub async fn spawn_plain() -> Self {
        Self::spawn_inner(None).await
    }

    pub async fn spawn_tls(pki: &TestPki) -> Self {
        Self::spawn_inner(Some(build_h1_tls_acceptor(pki))).await
    }

    async fn spawn_inner(acceptor: Option<Arc<SslAcceptor>>) -> Self {
        let use_tls = acceptor.is_some();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockCompressionServer");
        let addr = listener.local_addr().expect("compression local_addr");
        let default_payload = b"True AI Browser compression test payload line 0123456789ABCDEF.\n"
            .repeat(64);
        let state = Arc::new(Mutex::new(CompressionServerState {
            payload: default_payload,
            bomb_bytes: 72 * 1024 * 1024,
        }));
        let cancel = CancellationToken::new();

        let task_state = Arc::clone(&state);
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((tcp, _)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_acc = acceptor.clone();
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    if let Some(acc) = conn_acc {
                                        if let Ok(mut tls) = tokio_boring::accept(&acc, tcp).await {
                                            handle_compression_conn(&mut tls, conn_state, conn_cancel).await;
                                        }
                                    } else {
                                        let mut tcp = tcp;
                                        handle_compression_conn(&mut tcp, conn_state, conn_cancel).await;
                                    }
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Self {
            addr,
            use_tls,
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        let scheme = if self.use_tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_payload(&self, bytes: Vec<u8>) {
        self.state
            .lock()
            .expect("compression state poisoned")
            .payload = bytes;
    }

    pub fn set_bomb_bytes(&self, uncompressed_bytes: usize) {
        self.state
            .lock()
            .expect("compression state poisoned")
            .bomb_bytes = uncompressed_bytes;
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockCompressionServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_compression_conn<S>(
    stream: &mut S,
    state: Arc<Mutex<CompressionServerState>>,
    cancel: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_http1_request(stream, &cancel).await {
            Ok(Some(r)) => r,
            Ok(None) | Err(_) => return,
        };
        let close = should_close(&req);
        let path = path_without_query(&req.target).to_string();
        let (payload, bomb_bytes) = {
            let guard = state.lock().expect("compression state poisoned");
            (guard.payload.clone(), guard.bomb_bytes)
        };

        if let Some(enc_name) = path.strip_prefix("/bomb/")
            && let Some(enc) = CompressionEncoding::from_segment(enc_name)
        {
            let _ = stream_compression_bomb(stream, enc, bomb_bytes).await;
            return;
        }

        if let Some(enc_name) = path.strip_prefix("/corrupt/")
            && let Some(enc) = CompressionEncoding::from_segment(enc_name)
        {
            let mut hdrs = vec![("Content-Type".to_string(), "text/plain".to_string())];
            if let Some(val) = enc.as_header_value() {
                hdrs.push(("Content-Encoding".to_string(), val.to_string()));
            }
            let corrupt = match enc {
                CompressionEncoding::Gzip => b"\x1f\x8b\x08\x00CORRUPT_GZIP_STREAM".to_vec(),
                CompressionEncoding::Zstd => b"\x28\xb5\x2f\xfdCORRUPT_ZSTD_FRAME".to_vec(),
                CompressionEncoding::Deflate => b"\x78\x9cCORRUPT_DEFLATE".to_vec(),
                CompressionEncoding::Brotli => b"\xff\xfe\xfd\xfcCORRUPT_BROTLI_INVALID".to_vec(),
                CompressionEncoding::Identity => b"identity".to_vec(),
            };
            let _ = write_http1_response(stream, 200, &hdrs, &corrupt, close).await;
            if close {
                return;
            }
            continue;
        }

        let trimmed = path.trim_start_matches('/');
        if let Some(enc) = CompressionEncoding::from_segment(trimmed) {
            let mut hdrs = vec![("Content-Type".to_string(), "text/plain".to_string())];
            if let Some(val) = enc.as_header_value() {
                hdrs.push(("Content-Encoding".to_string(), val.to_string()));
            }
            let compressed = compress_bytes(&payload, enc);
            if write_http1_response(stream, 200, &hdrs, &compressed, close)
                .await
                .is_err()
            {
                return;
            }
        } else if write_http1_response(stream, 404, &[], b"not found", close)
            .await
            .is_err()
        {
            return;
        }

        if close {
            return;
        }
    }
}

fn compress_bytes(input: &[u8], enc: CompressionEncoding) -> Vec<u8> {
    match enc {
        CompressionEncoding::Identity => input.to_vec(),
        CompressionEncoding::Brotli => {
            let mut w = BrotliEncoder::new(Vec::new(), 4096, 4, 20);
            w.write_all(input).expect("brotli write");
            w.into_inner()
        }
        CompressionEncoding::Zstd => {
            let mut w = zstd::stream::write::Encoder::new(Vec::new(), 3).expect("zstd init");
            w.write_all(input).expect("zstd write");
            w.finish().expect("zstd finish")
        }
        CompressionEncoding::Gzip => {
            let mut w = GzEncoder::new(Vec::new(), Compression::default());
            w.write_all(input).expect("gzip write");
            w.finish().expect("gzip finish")
        }
        CompressionEncoding::Deflate => {
            let mut w = DeflateEncoder::new(Vec::new(), Compression::default());
            w.write_all(input).expect("deflate write");
            w.finish().expect("deflate finish")
        }
    }
}

enum BombEncoder {
    Brotli(Box<BrotliEncoder<Vec<u8>>>),
    Zstd(zstd::stream::write::Encoder<'static, Vec<u8>>),
    Gzip(GzEncoder<Vec<u8>>),
    Deflate(DeflateEncoder<Vec<u8>>),
    Identity,
}

impl BombEncoder {
    fn new(enc: CompressionEncoding) -> io::Result<Self> {
        match enc {
            CompressionEncoding::Brotli => {
                Ok(Self::Brotli(Box::new(BrotliEncoder::new(Vec::new(), 4096, 1, 20))))
            }
            CompressionEncoding::Zstd => Ok(Self::Zstd(zstd::stream::write::Encoder::new(Vec::new(), 1)?)),
            CompressionEncoding::Gzip => Ok(Self::Gzip(GzEncoder::new(Vec::new(), Compression::fast()))),
            CompressionEncoding::Deflate => {
                Ok(Self::Deflate(DeflateEncoder::new(Vec::new(), Compression::fast())))
            }
            CompressionEncoding::Identity => Ok(Self::Identity),
        }
    }

    fn write_and_drain(&mut self, block: &[u8]) -> io::Result<Vec<u8>> {
        match self {
            Self::Brotli(w) => {
                w.write_all(block)?;
                w.flush()?;
                Ok(std::mem::take(w.get_mut()))
            }
            Self::Zstd(w) => {
                w.write_all(block)?;
                w.flush()?;
                Ok(std::mem::take(w.get_mut()))
            }
            Self::Gzip(w) => {
                w.write_all(block)?;
                w.flush()?;
                Ok(std::mem::take(w.get_mut()))
            }
            Self::Deflate(w) => {
                w.write_all(block)?;
                w.flush()?;
                Ok(std::mem::take(w.get_mut()))
            }
            Self::Identity => Ok(block.to_vec()),
        }
    }

    fn finish_remaining(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Brotli(w) => Ok((*w).into_inner()),
            Self::Zstd(w) => w.finish(),
            Self::Gzip(w) => w.finish(),
            Self::Deflate(w) => w.finish(),
            Self::Identity => Ok(Vec::new()),
        }
    }
}

async fn write_http_chunk<S>(stream: &mut S, bytes: &[u8]) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    if bytes.is_empty() {
        return Ok(());
    }
    let prefix = format!("{:x}\r\n", bytes.len());
    stream.write_all(prefix.as_bytes()).await?;
    stream.write_all(bytes).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

async fn stream_compression_bomb<S>(
    stream: &mut S,
    enc: CompressionEncoding,
    target_uncompressed_bytes: usize,
) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let enc_hdr = enc
        .as_header_value()
        .map(|v| format!("Content-Encoding: {v}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 200 OK\r\n{enc_hdr}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    stream.flush().await?;

    let block = [b'A'; 65536];
    let mut encoder = BombEncoder::new(enc)?;
    let mut written = 0usize;

    while written < target_uncompressed_bytes {
        let chunk_len = (target_uncompressed_bytes - written).min(block.len());
        let compressed_chunk = encoder.write_and_drain(&block[..chunk_len])?;
        if !compressed_chunk.is_empty() {
            write_http_chunk(stream, &compressed_chunk).await?;
        }
        written += chunk_len;
    }

    let tail = encoder.finish_remaining()?;
    if !tail.is_empty() {
        write_http_chunk(stream, &tail).await?;
    }
    stream.write_all(b"0\r\n\r\n").await?;
    stream.flush().await
}

// ---------------------------------------------------------------------------
// 4. MockChallengeServer
// ---------------------------------------------------------------------------

/// Scripted or route-matched ban/challenge/fault response rule for [`MockChallengeServer`].
#[derive(Debug, Clone)]
pub enum ChallengeRule {
    Ok(Vec<u8>),
    Cloudflare403,
    DataDome403,
    Akamai403,
    RateLimit429 { retry_after_secs: u64 },
    ServiceUnavailable503 { retry_after_secs: Option<u64> },
    TcpResetBeforeTls,
    TcpResetAfterRequest,
}

struct ChallengeServerState {
    default_rule: ChallengeRule,
    routes: HashMap<String, ChallengeRule>,
    queue: VecDeque<ChallengeRule>,
    captures: Vec<CapturedHttp1Request>,
}

/// Local HTTP/1.1 server simulating Cloudflare/DataDome/Akamai 403 challenges, 429/503 backoffs,
/// FIFO scripted failure sequences, and Windows `SO_LINGER(0)` TCP resets.
pub struct MockChallengeServer {
    addr: SocketAddr,
    use_tls: bool,
    state: Arc<Mutex<ChallengeServerState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockChallengeServer {
    pub async fn spawn_plain() -> Self {
        Self::spawn_inner(None).await
    }

    pub async fn spawn_tls(pki: &TestPki) -> Self {
        Self::spawn_inner(Some(build_h1_tls_acceptor(pki))).await
    }

    async fn spawn_inner(acceptor: Option<Arc<SslAcceptor>>) -> Self {
        let use_tls = acceptor.is_some();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockChallengeServer");
        let addr = listener.local_addr().expect("challenge local_addr");
        let state = Arc::new(Mutex::new(ChallengeServerState {
            default_rule: ChallengeRule::Ok(b"clean ok".to_vec()),
            routes: HashMap::new(),
            queue: VecDeque::new(),
            captures: Vec::new(),
        }));
        let cancel = CancellationToken::new();

        let task_state = Arc::clone(&state);
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((tcp, _)) => {
                                let pre_tls_reset = {
                                    let mut guard = task_state.lock().expect("challenge state poisoned");
                                    if matches!(guard.queue.front(), Some(ChallengeRule::TcpResetBeforeTls)) {
                                        guard.queue.pop_front();
                                        true
                                    } else {
                                        matches!(guard.default_rule, ChallengeRule::TcpResetBeforeTls)
                                    }
                                };
                                if pre_tls_reset {
                                    tcp.trigger_rst();
                                    drop(tcp);
                                    continue;
                                }

                                let conn_state = Arc::clone(&task_state);
                                let conn_acc = acceptor.clone();
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    if let Some(acc) = conn_acc {
                                        if let Ok(mut tls) = tokio_boring::accept(&acc, tcp).await {
                                            handle_challenge_conn(&mut tls, conn_state, conn_cancel).await;
                                        }
                                    } else {
                                        let mut tcp = tcp;
                                        handle_challenge_conn(&mut tcp, conn_state, conn_cancel).await;
                                    }
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Self {
            addr,
            use_tls,
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        let scheme = if self.use_tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_default_rule(&self, rule: ChallengeRule) {
        self.state
            .lock()
            .expect("challenge state poisoned")
            .default_rule = rule;
    }

    pub fn set_route_rule(&self, path: impl Into<String>, rule: ChallengeRule) {
        self.state
            .lock()
            .expect("challenge state poisoned")
            .routes
            .insert(path.into(), rule);
    }

    pub fn enqueue_rules(&self, rules: impl IntoIterator<Item = ChallengeRule>) {
        let mut guard = self.state.lock().expect("challenge state poisoned");
        guard.queue.extend(rules);
    }

    pub fn captures(&self) -> Vec<CapturedHttp1Request> {
        self.state
            .lock()
            .expect("challenge state poisoned")
            .captures
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockChallengeServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_challenge_conn<S>(
    stream: &mut S,
    state: Arc<Mutex<ChallengeServerState>>,
    cancel: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + ZeroLinger,
{
    loop {
        let req = match read_http1_request(stream, &cancel).await {
            Ok(Some(r)) => r,
            Ok(None) | Err(_) => return,
        };
        let close = should_close(&req);
        let path = path_without_query(&req.target).to_string();

        let rule = {
            let mut guard = state.lock().expect("challenge state poisoned");
            guard.captures.push(req);
            if let Some(queued) = guard.queue.pop_front() {
                queued
            } else if let Some(route_rule) = guard.routes.get(&path) {
                route_rule.clone()
            } else {
                match path.as_str() {
                    "/cf" => ChallengeRule::Cloudflare403,
                    "/datadome" => ChallengeRule::DataDome403,
                    "/akamai" => ChallengeRule::Akamai403,
                    "/429" => ChallengeRule::RateLimit429 {
                        retry_after_secs: 5,
                    },
                    "/503" => ChallengeRule::ServiceUnavailable503 {
                        retry_after_secs: Some(2),
                    },
                    "/reset" => ChallengeRule::TcpResetAfterRequest,
                    _ => guard.default_rule.clone(),
                }
            }
        };

        let (status, headers, body) = match rule {
            ChallengeRule::Ok(body) => (
                200,
                vec![("Content-Type".to_string(), "text/plain".to_string())],
                body,
            ),
            ChallengeRule::Cloudflare403 => (
                403,
                vec![
                    ("cf-mitigated".to_string(), "challenge".to_string()),
                    ("server".to_string(), "cloudflare".to_string()),
                    ("Content-Type".to_string(), "text/html".to_string()),
                ],
                b"<html><title>Just a moment...</title></html>".to_vec(),
            ),
            ChallengeRule::DataDome403 => (
                403,
                vec![
                    ("x-datadome".to_string(), "protected".to_string()),
                    (
                        "set-cookie".to_string(),
                        "datadome=mock_dd_cookie; Path=/".to_string(),
                    ),
                    ("Content-Type".to_string(), "text/html".to_string()),
                ],
                b"<html>DataDome CAPTCHA challenge</html>".to_vec(),
            ),
            ChallengeRule::Akamai403 => (
                403,
                vec![
                    (
                        "set-cookie".to_string(),
                        "_abck=mock_abck~-1~token; Path=/".to_string(),
                    ),
                    (
                        "set-cookie".to_string(),
                        "bm_sz=mock_bmsz_token; Path=/".to_string(),
                    ),
                    ("Content-Type".to_string(), "text/html".to_string()),
                ],
                b"<html>Access Denied - Akamai Bot Manager</html>".to_vec(),
            ),
            ChallengeRule::RateLimit429 { retry_after_secs } => (
                429,
                vec![
                    ("retry-after".to_string(), retry_after_secs.to_string()),
                    ("Content-Type".to_string(), "text/plain".to_string()),
                ],
                b"rate limited".to_vec(),
            ),
            ChallengeRule::ServiceUnavailable503 { retry_after_secs } => {
                let mut hdrs = vec![("Content-Type".to_string(), "text/plain".to_string())];
                if let Some(sec) = retry_after_secs {
                    hdrs.push(("retry-after".to_string(), sec.to_string()));
                }
                (503, hdrs, b"service unavailable".to_vec())
            }
            ChallengeRule::TcpResetBeforeTls | ChallengeRule::TcpResetAfterRequest => {
                stream.trigger_rst();
                return;
            }
        };

        if write_http1_response(stream, status, &headers, &body, close)
            .await
            .is_err()
        {
            return;
        }
        if close {
            return;
        }
    }
}
