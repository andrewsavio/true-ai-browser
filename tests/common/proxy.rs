use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use boring::ssl::{AlpnError, SslAcceptor};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::pki::TestPki;

// ---------------------------------------------------------------------------
// Internal RFC 4648 Base64 Codec (zero external dependency)
// ---------------------------------------------------------------------------

const B64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(B64_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.trim().as_bytes();
    let (chunks, rem) = bytes.as_chunks::<4>();
    if bytes.is_empty() || !rem.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len() * 3);
    for chunk in chunks {
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        for (i, &c) in chunk.iter().enumerate() {
            if c == b'=' {
                if i < 2 || (i == 2 && chunk[3] != b'=') {
                    return None;
                }
                pad += 1;
                vals[i] = 0;
            } else {
                vals[i] = match c {
                    b'A'..=b'Z' => (c - b'A') as u32,
                    b'a'..=b'z' => (c - b'a' + 26) as u32,
                    b'0'..=b'9' => (c - b'0' + 52) as u32,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return None,
                };
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(((triple >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if pad == 0 {
            out.push((triple & 0xff) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Mock HTTP/HTTPS CONNECT Proxy
// ---------------------------------------------------------------------------

/// Authentication policy for [`MockConnectProxy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyAuthMode {
    None,
    Basic { username: String, password: String },
}

/// Fault injection mode for [`MockConnectProxy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectProxyFault {
    #[default]
    None,
    Force407,
    Force502,
    StallBefore200(Duration),
    DropBefore200,
    DropAfterConnect,
}

/// Configuration for [`MockConnectProxy`].
#[derive(Debug, Clone)]
pub struct ConnectProxyConfig {
    pub use_tls: bool,
    pub auth: ProxyAuthMode,
    pub fault: ConnectProxyFault,
    pub domain_overrides: HashMap<String, SocketAddr>,
}

impl Default for ConnectProxyConfig {
    fn default() -> Self {
        Self {
            use_tls: false,
            auth: ProxyAuthMode::None,
            fault: ConnectProxyFault::None,
            domain_overrides: HashMap::new(),
        }
    }
}

/// Telemetry counters recorded by [`MockConnectProxy`].
#[derive(Debug, Clone, Default)]
pub struct ConnectProxyStats {
    pub connections_accepted: usize,
    pub connect_requests: Vec<String>,
    pub auth_challenges_407: usize,
    pub upstream_errors_502: usize,
    pub tunnels_established: usize,
    pub bytes_client_to_upstream: u64,
    pub bytes_upstream_to_client: u64,
}

struct ConnectProxyState {
    auth: ProxyAuthMode,
    fault: ConnectProxyFault,
    domain_overrides: HashMap<String, SocketAddr>,
    stats: ConnectProxyStats,
}

/// Self-contained local HTTP/HTTPS `CONNECT` tunnel proxy preserving inner TLS unchanged.
pub struct MockConnectProxy {
    addr: SocketAddr,
    use_tls: bool,
    state: Arc<Mutex<ConnectProxyState>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockConnectProxy {
    pub async fn spawn_plain(auth: ProxyAuthMode) -> Self {
        let cfg = ConnectProxyConfig {
            use_tls: false,
            auth,
            ..ConnectProxyConfig::default()
        };
        Self::spawn_with_config(cfg, None).await
    }

    pub async fn spawn_tls(pki: &TestPki, auth: ProxyAuthMode) -> Self {
        let cfg = ConnectProxyConfig {
            use_tls: true,
            auth,
            ..ConnectProxyConfig::default()
        };
        Self::spawn_with_config(cfg, Some(pki)).await
    }

    pub async fn spawn_with_config(config: ConnectProxyConfig, pki: Option<&TestPki>) -> Self {
        let acceptor: Option<Arc<SslAcceptor>> = if config.use_tls {
            let pki = pki.expect("TestPki required when use_tls is true");
            let mut builder = pki
                .boring_ssl_acceptor_builder()
                .expect("failed to build CONNECT proxy SslAcceptor");
            let alpn_wire: &'static [u8] = b"\x08http/1.1";
            builder.set_alpn_select_callback(move |_, client| {
                boring::ssl::select_next_proto(alpn_wire, client).ok_or(AlpnError::NOACK)
            });
            Some(Arc::new(builder.build()))
        } else {
            None
        };

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockConnectProxy");
        let addr = listener.local_addr().expect("proxy local_addr");

        let state = Arc::new(Mutex::new(ConnectProxyState {
            auth: config.auth,
            fault: config.fault,
            domain_overrides: config.domain_overrides,
            stats: ConnectProxyStats::default(),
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
                            Ok((tcp, _peer)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_acceptor = acceptor.clone();
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    if let Some(acc) = conn_acceptor {
                                        if let Ok(tls_stream) =
                                            tokio_boring::accept(&acc, tcp).await
                                        {
                                            handle_connect_client(
                                                tls_stream,
                                                conn_state,
                                                conn_cancel,
                                            )
                                            .await;
                                        }
                                    } else {
                                        handle_connect_client(tcp, conn_state, conn_cancel).await;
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
            use_tls: config.use_tls,
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn proxy_url(&self) -> String {
        let scheme = if self.use_tls { "https" } else { "http" };
        format!("{scheme}://127.0.0.1:{}", self.addr.port())
    }

    pub fn set_fault(&self, fault: ConnectProxyFault) {
        self.state
            .lock()
            .expect("connect proxy state poisoned")
            .fault = fault;
    }

    pub fn add_domain_override(&self, host: impl Into<String>, target: SocketAddr) {
        self.state
            .lock()
            .expect("connect proxy state poisoned")
            .domain_overrides
            .insert(host.into(), target);
    }

    pub fn stats(&self) -> ConnectProxyStats {
        self.state
            .lock()
            .expect("connect proxy state poisoned")
            .stats
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockConnectProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_connect_client<S>(
    mut client: S,
    state: Arc<Mutex<ConnectProxyState>>,
    cancel: CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut header_buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        let n = tokio::select! {
            _ = cancel.cancelled() => return,
            res = client.read(&mut byte) => match res {
                Ok(n) => n,
                Err(_) => return,
            }
        };
        if n == 0 {
            return;
        }
        header_buf.push(byte[0]);
        if header_buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if header_buf.len() > 16 * 1024 {
            let _ = client
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            close_async_with_drain(&mut client).await;
            return;
        }
    }

    let raw_headers_str = String::from_utf8_lossy(&header_buf[..header_buf.len() - 4]);
    let mut lines = raw_headers_str.split("\r\n");
    let req_line = match lines.next() {
        Some(l) => l,
        None => return,
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let authority = parts.next().unwrap_or("").to_string();
    let version = parts.next().unwrap_or("");

    let mut proxy_auth_header: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("proxy-authorization")
        {
            proxy_auth_header = Some(v.trim().to_string());
        }
    }

    let (auth_mode, fault, override_target) = {
        let mut guard = state.lock().expect("connect proxy state poisoned");
        guard.stats.connections_accepted += 1;
        if method.eq_ignore_ascii_case("CONNECT") && !authority.is_empty() {
            guard.stats.connect_requests.push(authority.clone());
        }
        let host_only = split_authority_host(&authority);
        let override_target = guard
            .domain_overrides
            .get(&authority)
            .copied()
            .or_else(|| guard.domain_overrides.get(host_only).copied());
        (guard.auth.clone(), guard.fault, override_target)
    };

    if !method.eq_ignore_ascii_case("CONNECT")
        || authority.is_empty()
        || !version.starts_with("HTTP/1.")
    {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        close_async_with_drain(&mut client).await;
        return;
    }

    if fault == ConnectProxyFault::Force407 {
        state
            .lock()
            .expect("connect proxy state poisoned")
            .stats
            .auth_challenges_407 += 1;
        let _ = client
            .write_all(
                b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"mock-proxy\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
        close_async_with_drain(&mut client).await;
        return;
    }

    if let ProxyAuthMode::Basic { username, password } = auth_mode {
        let expected = format!("{username}:{password}");
        let authorized = proxy_auth_header
            .as_deref()
            .and_then(|hdr| {
                let mut split = hdr.splitn(2, ' ');
                let scheme = split.next()?.trim();
                let token = split.next()?.trim();
                if !scheme.eq_ignore_ascii_case("basic") {
                    return None;
                }
                let decoded = base64_decode(token)?;
                String::from_utf8(decoded).ok()
            })
            .is_some_and(|creds| creds == expected);

        if !authorized {
            state
                .lock()
                .expect("connect proxy state poisoned")
                .stats
                .auth_challenges_407 += 1;
            let _ = client
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"mock-proxy\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            close_async_with_drain(&mut client).await;
            return;
        }
    }

    match fault {
        ConnectProxyFault::Force502 => {
            state
                .lock()
                .expect("connect proxy state poisoned")
                .stats
                .upstream_errors_502 += 1;
            let _ = client
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            close_async_with_drain(&mut client).await;
            return;
        }
        ConnectProxyFault::StallBefore200(dur) => {
            tokio::select! {
                _ = tokio::time::sleep(dur) => {},
                _ = cancel.cancelled() => return,
            }
        }
        ConnectProxyFault::DropBefore200 => {
            return;
        }
        ConnectProxyFault::None | ConnectProxyFault::Force407 | ConnectProxyFault::DropAfterConnect => {}
    }

    let upstream_res = if let Some(target_addr) = override_target {
        TcpStream::connect(target_addr).await
    } else {
        TcpStream::connect(&authority).await
    };

    let mut upstream = match upstream_res {
        Ok(s) => s,
        Err(_) => {
            state
                .lock()
                .expect("connect proxy state poisoned")
                .stats
                .upstream_errors_502 += 1;
            let _ = client
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            close_async_with_drain(&mut client).await;
            return;
        }
    };

    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
        || client.flush().await.is_err()
    {
        return;
    }

    if fault == ConnectProxyFault::DropAfterConnect {
        return;
    }

    state
        .lock()
        .expect("connect proxy state poisoned")
        .stats
        .tunnels_established += 1;

    if let Ok((c2u, u2c)) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await {
        let mut guard = state.lock().expect("connect proxy state poisoned");
        guard.stats.bytes_client_to_upstream += c2u;
        guard.stats.bytes_upstream_to_client += u2c;
    }
}

async fn close_async_with_drain<S>(client: &mut S)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let _ = client.flush().await;
    let _ = client.shutdown().await;
    let mut drain = [0u8; 512];
    let mut total = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(15);
    while total < 4096 {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, client.read(&mut drain)).await {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => total += n,
        }
    }
}

async fn close_socks5_with_drain(client: &mut TcpStream) {
    let _ = client.flush().await;
    let mut drain = [0u8; 512];
    let mut total = 0usize;
    while total < 4096 {
        match client.try_read(&mut drain) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
    let _ = client.shutdown().await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(15);
    while total < 4096 {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, client.read(&mut drain)).await {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => total += n,
        }
    }
}

fn split_authority_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return &rest[..end];
    }
    match authority.rsplit_once(':') {
        Some((h, _port)) => h,
        None => authority,
    }
}

// ---------------------------------------------------------------------------
// Mock SOCKS5 Proxy (RFC 1928 + RFC 1929)
// ---------------------------------------------------------------------------

/// Authentication policy for [`MockSocks5Proxy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Socks5AuthMode {
    NoAuth,
    UserPass { username: String, password: String },
    Both { username: String, password: String },
    RejectAll,
}

/// Target address parsed from a SOCKS5 `CONNECT` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Socks5Address {
    Ipv4(Ipv4Addr, u16),
    Domain(String, u16),
    Ipv6(Ipv6Addr, u16),
}

/// Telemetry counters recorded by [`MockSocks5Proxy`].
#[derive(Debug, Clone, Default)]
pub struct Socks5Stats {
    pub connections_accepted: usize,
    pub auth_methods_negotiated: Vec<u8>,
    pub atyp_seen: Vec<u8>,
    pub domains_seen: Vec<String>,
    pub targets_seen: Vec<Socks5Address>,
    pub tunnels_established: usize,
    pub bytes_client_to_upstream: u64,
    pub bytes_upstream_to_client: u64,
}

struct Socks5State {
    auth: Socks5AuthMode,
    domain_overrides: HashMap<String, SocketAddr>,
    stats: Socks5Stats,
}

/// Self-contained RFC 1928 + RFC 1929 SOCKS5 tunnel proxy preserving inner TLS unchanged.
pub struct MockSocks5Proxy {
    addr: SocketAddr,
    state: Arc<Mutex<Socks5State>>,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl MockSocks5Proxy {
    pub async fn spawn(auth: Socks5AuthMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind MockSocks5Proxy");
        let addr = listener.local_addr().expect("socks5 local_addr");
        let state = Arc::new(Mutex::new(Socks5State {
            auth,
            domain_overrides: HashMap::new(),
            stats: Socks5Stats::default(),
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
                            Ok((stream, _peer)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    handle_socks5_client(stream, conn_state, conn_cancel).await;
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
            state,
            cancel,
            task: Some(task),
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn proxy_url(&self) -> String {
        format!("socks5://127.0.0.1:{}", self.addr.port())
    }

    pub fn add_domain_override(&self, domain: impl Into<String>, target: SocketAddr) {
        self.state
            .lock()
            .expect("socks5 state poisoned")
            .domain_overrides
            .insert(domain.into(), target);
    }

    pub fn stats(&self) -> Socks5Stats {
        self.state
            .lock()
            .expect("socks5 state poisoned")
            .stats
            .clone()
    }

    pub fn shutdown(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

impl Drop for MockSocks5Proxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_socks5_client(
    mut client: TcpStream,
    state: Arc<Mutex<Socks5State>>,
    cancel: CancellationToken,
) {
    let mut greeting = [0u8; 2];
    let ok = tokio::select! {
        _ = cancel.cancelled() => return,
        res = client.read_exact(&mut greeting) => res.is_ok(),
    };
    if !ok || greeting[0] != 0x05 {
        return;
    }

    let nmethods = greeting[1] as usize;
    let mut methods = vec![0u8; nmethods];
    if client.read_exact(&mut methods).await.is_err() {
        return;
    }

    let auth_mode = {
        let mut guard = state.lock().expect("socks5 state poisoned");
        guard.stats.connections_accepted += 1;
        guard.auth.clone()
    };

    let chosen: u8 = match &auth_mode {
        Socks5AuthMode::RejectAll => 0xff,
        Socks5AuthMode::NoAuth => {
            if methods.contains(&0x00) {
                0x00
            } else {
                0xff
            }
        }
        Socks5AuthMode::UserPass { .. } => {
            if methods.contains(&0x02) {
                0x02
            } else {
                0xff
            }
        }
        Socks5AuthMode::Both { .. } => {
            if methods.contains(&0x02) {
                0x02
            } else if methods.contains(&0x00) {
                0x00
            } else {
                0xff
            }
        }
    };

    state
        .lock()
        .expect("socks5 state poisoned")
        .stats
        .auth_methods_negotiated
        .push(chosen);

    if client.write_all(&[0x05, chosen]).await.is_err() || client.flush().await.is_err() {
        return;
    }
    if chosen == 0xff {
        close_socks5_with_drain(&mut client).await;
        return;
    }

    if chosen == 0x02 {
        let mut hdr = [0u8; 2];
        if client.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x01 {
            return;
        }
        let ulen = hdr[1] as usize;
        let mut uname = vec![0u8; ulen];
        if client.read_exact(&mut uname).await.is_err() {
            return;
        }
        let mut plen_buf = [0u8; 1];
        if client.read_exact(&mut plen_buf).await.is_err() {
            return;
        }
        let plen = plen_buf[0] as usize;
        let mut passwd = vec![0u8; plen];
        if client.read_exact(&mut passwd).await.is_err() {
            return;
        }

        let valid = match &auth_mode {
            Socks5AuthMode::UserPass { username, password }
            | Socks5AuthMode::Both { username, password } => {
                uname == username.as_bytes() && passwd == password.as_bytes()
            }
            _ => false,
        };

        if valid {
            if client.write_all(&[0x01, 0x00]).await.is_err() || client.flush().await.is_err() {
                return;
            }
        } else {
            let _ = client.write_all(&[0x01, 0x01]).await;
            close_socks5_with_drain(&mut client).await;
            return;
        }
    }

    let mut req_hdr = [0u8; 4];
    if client.read_exact(&mut req_hdr).await.is_err() || req_hdr[0] != 0x05 {
        return;
    }
    let cmd = req_hdr[1];
    let atyp = req_hdr[3];
    state
        .lock()
        .expect("socks5 state poisoned")
        .stats
        .atyp_seen
        .push(atyp);

    let target = match atyp {
        0x01 => {
            let mut buf = [0u8; 6];
            if client.read_exact(&mut buf).await.is_err() {
                return;
            }
            let ip = Ipv4Addr::new(buf[0], buf[1], buf[2], buf[3]);
            let port = u16::from_be_bytes([buf[4], buf[5]]);
            Socks5Address::Ipv4(ip, port)
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            if client.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let dlen = len_buf[0] as usize;
            let mut dbuf = vec![0u8; dlen];
            if client.read_exact(&mut dbuf).await.is_err() {
                return;
            }
            let mut port_buf = [0u8; 2];
            if client.read_exact(&mut port_buf).await.is_err() {
                return;
            }
            let domain = String::from_utf8_lossy(&dbuf).into_owned();
            let port = u16::from_be_bytes(port_buf);
            state
                .lock()
                .expect("socks5 state poisoned")
                .stats
                .domains_seen
                .push(domain.clone());
            Socks5Address::Domain(domain, port)
        }
        0x04 => {
            let mut buf = [0u8; 18];
            if client.read_exact(&mut buf).await.is_err() {
                return;
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[..16]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([buf[16], buf[17]]);
            Socks5Address::Ipv6(ip, port)
        }
        _ => {
            let _ = client
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            close_socks5_with_drain(&mut client).await;
            return;
        }
    };

    state
        .lock()
        .expect("socks5 state poisoned")
        .stats
        .targets_seen
        .push(target.clone());

    if cmd != 0x01 {
        let _ = client
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        close_socks5_with_drain(&mut client).await;
        return;
    }

    let upstream_res = match &target {
        Socks5Address::Ipv4(ip, port) => {
            TcpStream::connect(SocketAddr::V4(SocketAddrV4::new(*ip, *port))).await
        }
        Socks5Address::Ipv6(ip, port) => {
            TcpStream::connect(SocketAddr::V6(SocketAddrV6::new(*ip, *port, 0, 0))).await
        }
        Socks5Address::Domain(dom, port) => {
            let override_addr = {
                let guard = state.lock().expect("socks5 state poisoned");
                let key_with_port = format!("{dom}:{port}");
                guard
                    .domain_overrides
                    .get(&key_with_port)
                    .copied()
                    .or_else(|| guard.domain_overrides.get(dom).copied())
            };
            if let Some(addr) = override_addr {
                TcpStream::connect(addr).await
            } else {
                TcpStream::connect((dom.as_str(), *port)).await
            }
        }
    };

    let mut upstream = match upstream_res {
        Ok(s) => s,
        Err(_) => {
            let _ = client
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            close_socks5_with_drain(&mut client).await;
            return;
        }
    };

    let mut reply = Vec::with_capacity(22);
    reply.extend_from_slice(&[0x05, 0x00, 0x00]);
    match upstream.local_addr() {
        Ok(SocketAddr::V6(v6)) => {
            reply.push(0x04);
            reply.extend_from_slice(&v6.ip().octets());
            reply.extend_from_slice(&v6.port().to_be_bytes());
        }
        Ok(SocketAddr::V4(v4)) => {
            reply.push(0x01);
            reply.extend_from_slice(&v4.ip().octets());
            reply.extend_from_slice(&v4.port().to_be_bytes());
        }
        Err(_) => {
            reply.push(0x01);
            reply.extend_from_slice(&[127, 0, 0, 1, 0, 0]);
        }
    }

    if client.write_all(&reply).await.is_err() || client.flush().await.is_err() {
        return;
    }

    state
        .lock()
        .expect("socks5 state poisoned")
        .stats
        .tunnels_established += 1;

    if let Ok((c2u, u2c)) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await {
        let mut guard = state.lock().expect("socks5 state poisoned");
        guard.stats.bytes_client_to_upstream += c2u;
        guard.stats.bytes_upstream_to_client += u2c;
    }
}
