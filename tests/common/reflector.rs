use std::collections::{HashMap, VecDeque};
use std::io::{self, Cursor};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use boring::ssl::{AlpnError, SslAcceptor, SslOptions, SslVersion};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::pki::TestPki;

const H2_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// Fault injection settings for Stage 1 TCP / ClientHello handling.
#[derive(Debug, Clone, Default)]
pub struct FaultInjectionConfig {
    /// Triggers TCP RST (`set_zero_linger()` + drop) when ClientHello exceeds `n` bytes.
    pub drop_on_large_client_hello_bytes: Option<usize>,
    /// Stops reading/responding after reading `n` bytes and holds socket open for `stall_duration`.
    pub stall_after_bytes: Option<usize>,
    pub stall_duration: Duration,
    /// Caps each Stage 1 `TcpStream::read` buffer slice to simulate multi-segment TCP fragmentation.
    pub chunked_read_size: Option<usize>,
}

/// Rule matcher for scripted HTTP/2 or HTTP/1.1 fallback responses.
#[derive(Debug, Clone, Default)]
pub struct MockRuleMatcher {
    pub method: Option<String>,
    pub path_exact: Option<String>,
    pub path_prefix: Option<String>,
    /// 0-based request counter across the reflector's lifetime.
    pub hit_index: Option<usize>,
}

impl MockRuleMatcher {
    fn matches(&self, method: &str, path: &str, hit_idx: usize) -> bool {
        if let Some(m) = &self.method
            && !m.eq_ignore_ascii_case(method)
        {
            return false;
        }
        if let Some(exact) = &self.path_exact
            && path != exact
        {
            return false;
        }
        if let Some(prefix) = &self.path_prefix
            && !path.starts_with(prefix)
        {
            return false;
        }
        if let Some(idx) = self.hit_index
            && hit_idx != idx
        {
            return false;
        }
        true
    }
}

/// Scripted action executed when a [`MockRuleMatcher`] matches.
#[derive(Debug, Clone)]
pub enum MockRuleAction {
    ReflectJson {
        status: u16,
        extra_headers: Vec<(String, String)>,
    },
    Respond {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    RstStream {
        error_code: u32,
    },
    GoAway {
        last_stream_id: u32,
        error_code: u32,
        debug_data: Vec<u8>,
    },
    SendPingThenRespond {
        opaque_data: [u8; 8],
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
}

/// Scripted rule entry evaluated in order; first match wins.
#[derive(Debug, Clone)]
pub struct MockReflectorRule {
    pub matcher: MockRuleMatcher,
    pub action: MockRuleAction,
}

/// Configuration for [`MockTlsH2Reflector`].
#[derive(Debug, Clone)]
pub struct MockReflectorConfig {
    pub alpn_order: Vec<String>,
    pub supported_groups: String,
    pub min_proto_version: Option<SslVersion>,
    pub max_proto_version: Option<SslVersion>,
    pub fault: FaultInjectionConfig,
    pub rules: Vec<MockReflectorRule>,
    pub send_server_ping_before_first_response: Option<[u8; 8]>,
}

impl Default for MockReflectorConfig {
    fn default() -> Self {
        Self {
            alpn_order: vec!["h2".to_string(), "http/1.1".to_string()],
            supported_groups: "X25519MLKEM768:X25519:P-256:P-384".to_string(),
            min_proto_version: None,
            max_proto_version: None,
            fault: FaultInjectionConfig::default(),
            rules: Vec::new(),
            send_server_ping_before_first_response: None,
        }
    }
}

/// Parsed RFC 8446 ClientHello wire telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedClientHello {
    pub raw_bytes: Vec<u8>,
    pub tcp_read_chunks: Vec<usize>,
    pub legacy_record_version: u16,
    pub legacy_client_version: u16,
    pub cipher_suites: Vec<u16>,
    pub compression_methods: Vec<u8>,
    pub extensions_wire_order: Vec<u16>,
    pub sni: Option<String>,
    pub alpn_list: Vec<String>,
    pub supported_groups: Vec<u16>,
    pub key_shares: Vec<(u16, usize)>,
    pub supported_versions: Vec<u16>,
    pub sigalgs: Vec<u16>,
    pub cert_compression_algos: Vec<u16>,
    pub alps_protocols: Vec<String>,
    pub alps_codepoints: Vec<u16>,
    pub ech_grease_present: bool,
}

/// Decoded HTTP/2 request captured at the raw 9-byte frame + HPACK layer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedH2Request {
    pub stream_id: u32,
    pub pseudo_headers_order: Vec<(String, String)>,
    pub regular_headers_order: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub akamai_h2: String,
}

/// HTTP/1.1 fallback request captured when ALPN selects `http/1.1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedH1FallbackRequest {
    pub raw_request_line: String,
    pub method: String,
    pub target: String,
    pub version: String,
    pub raw_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Per-connection capture across Stage 1 (TCP/ClientHello), Stage 2 (TLS), and Stage 3 (H2/H1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedConnection {
    pub conn_id: u64,
    pub peer_addr: String,
    pub raw_preface_bytes: Vec<u8>,
    pub tcp_read_chunks: Vec<usize>,
    pub client_hello: Option<CapturedClientHello>,
    pub negotiated_alpn: Option<String>,
    pub negotiated_tls_version: Option<String>,
    pub negotiated_cipher: Option<String>,
    pub negotiated_group_id: Option<u16>,
    pub negotiated_group_name: Option<String>,
    pub used_hello_retry_request: bool,
    pub h2_preface_valid: bool,
    pub h2_settings: Vec<(u16, u32)>,
    pub h2_window_update: Option<u32>,
    pub h2_priority_frames: u32,
    pub h2_ping_acks_received: u32,
    pub h2_requests: Vec<CapturedH2Request>,
    pub h1_requests: Vec<CapturedH1FallbackRequest>,
    pub fault_triggered: Option<String>,
    pub error: Option<String>,
}

impl CapturedConnection {
    fn new(conn_id: u64, peer_addr: String) -> Self {
        Self {
            conn_id,
            peer_addr,
            raw_preface_bytes: Vec::new(),
            tcp_read_chunks: Vec::new(),
            client_hello: None,
            negotiated_alpn: None,
            negotiated_tls_version: None,
            negotiated_cipher: None,
            negotiated_group_id: None,
            negotiated_group_name: None,
            used_hello_retry_request: false,
            h2_preface_valid: false,
            h2_settings: Vec::new(),
            h2_window_update: None,
            h2_priority_frames: 0,
            h2_ping_acks_received: 0,
            h2_requests: Vec::new(),
            h1_requests: Vec::new(),
            fault_triggered: None,
            error: None,
        }
    }
}

struct ReflectorState {
    captures: Mutex<Vec<CapturedConnection>>,
    next_conn_id: AtomicU64,
    request_counter: AtomicUsize,
}

impl ReflectorState {
    fn new() -> Self {
        Self {
            captures: Mutex::new(Vec::new()),
            next_conn_id: AtomicU64::new(1),
            request_counter: AtomicUsize::new(0),
        }
    }

    fn insert_capture(&self, conn: CapturedConnection) -> usize {
        let mut guard = self.captures.lock().expect("reflector captures poisoned");
        let idx = guard.len();
        guard.push(conn);
        idx
    }

    fn update_capture(&self, conn_id: u64, f: impl FnOnce(&mut CapturedConnection)) {
        let mut guard = self.captures.lock().expect("reflector captures poisoned");
        if let Some(entry) = guard.iter_mut().find(|c| c.conn_id == conn_id) {
            f(entry);
        }
    }
}

/// Handle to a running [`MockTlsH2Reflector`] with RAII shutdown on `Drop`.
pub struct ReflectorHandle {
    addr: SocketAddr,
    state: Arc<ReflectorState>,
    cancel: CancellationToken,
    accept_task: Mutex<Option<JoinHandle<()>>>,
}

impl ReflectorHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.addr.port())
    }

    pub fn host_url(&self, host: &str) -> String {
        format!("https://{}:{}", host, self.addr.port())
    }

    pub fn captures(&self) -> Vec<CapturedConnection> {
        self.state
            .captures
            .lock()
            .expect("reflector captures poisoned")
            .clone()
    }

    pub fn clear_captures(&self) {
        self.state
            .captures
            .lock()
            .expect("reflector captures poisoned")
            .clear();
    }

    pub fn shutdown(&self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.accept_task.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
    }
}

impl Drop for ReflectorHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Self-contained local TLS 1.3 + HTTP/2 reflector capturing wire ClientHello, BoringSSL telemetry,
/// raw 9-byte H2 frames, and RFC 7541 HPACK headers.
pub struct MockTlsH2Reflector;

impl MockTlsH2Reflector {
    pub async fn start_default(pki: &TestPki) -> io::Result<ReflectorHandle> {
        Self::start(pki, MockReflectorConfig::default()).await
    }

    pub async fn start(pki: &TestPki, config: MockReflectorConfig) -> io::Result<ReflectorHandle> {
        let acceptor = Arc::new(
            build_acceptor(pki, &config)
                .map_err(|e| io::Error::other(format!("failed to build SslAcceptor: {e}")))?,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(ReflectorState::new());
        let cancel = CancellationToken::new();
        let config = Arc::new(config);

        let task_state = Arc::clone(&state);
        let task_cancel = cancel.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((stream, peer_addr)) => {
                                let conn_state = Arc::clone(&task_state);
                                let conn_acceptor = Arc::clone(&acceptor);
                                let conn_cfg = Arc::clone(&config);
                                let conn_cancel = task_cancel.clone();
                                tokio::spawn(async move {
                                    handle_connection(
                                        stream,
                                        peer_addr,
                                        conn_acceptor,
                                        conn_cfg,
                                        conn_state,
                                        conn_cancel,
                                    ).await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Ok(ReflectorHandle {
            addr,
            state,
            cancel,
            accept_task: Mutex::new(Some(accept_task)),
        })
    }
}

fn encode_alpn_wire(protos: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for proto in protos {
        let bytes = proto.as_bytes();
        if !bytes.is_empty() && bytes.len() <= 255 {
            out.push(bytes.len() as u8);
            out.extend_from_slice(bytes);
        }
    }
    out
}

fn build_acceptor(
    pki: &TestPki,
    cfg: &MockReflectorConfig,
) -> Result<SslAcceptor, boring::error::ErrorStack> {
    let mut builder = pki.boring_ssl_acceptor_builder()?;

    let needs_legacy = matches!(
        cfg.min_proto_version,
        Some(SslVersion::TLS1 | SslVersion::TLS1_1)
    ) || matches!(
        cfg.max_proto_version,
        Some(SslVersion::TLS1 | SslVersion::TLS1_1)
    );
    if needs_legacy {
        builder.clear_options(SslOptions::NO_TLSV1 | SslOptions::NO_TLSV1_1);
    }

    builder.set_min_proto_version(cfg.min_proto_version)?;
    builder.set_max_proto_version(cfg.max_proto_version)?;

    if !cfg.supported_groups.trim().is_empty() {
        builder.set_curves_list(&cfg.supported_groups)?;
    }

    let server_alpn_wire = encode_alpn_wire(&cfg.alpn_order);
    if !server_alpn_wire.is_empty() {
        builder.set_alpn_select_callback(move |_, client_wire| {
            let chosen = boring::ssl::select_next_proto(&server_alpn_wire, client_wire)
                .ok_or(AlpnError::NOACK)?;
            let mut pos = 0usize;
            while pos < client_wire.len() {
                let len = client_wire[pos] as usize;
                let end = pos + 1 + len;
                if end > client_wire.len() {
                    break;
                }
                let item = &client_wire[pos + 1..end];
                if item == chosen {
                    return Ok(item);
                }
                pos = end;
            }
            Err(AlpnError::NOACK)
        });
    }

    Ok(builder.build())
}

struct PrefixedStream {
    prefix: Cursor<Vec<u8>>,
    inner: TcpStream,
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let pos = self.prefix.position() as usize;
        let prefix_len = self.prefix.get_ref().len();
        if pos < prefix_len {
            let remaining = &self.prefix.get_ref()[pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.prefix.set_position((pos + to_copy) as u64);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn check_large_client_hello_fault(buf: &[u8], max_bytes: usize) -> bool {
    if buf.len() > max_bytes {
        return true;
    }
    if buf.len() >= 5 && buf[0] == 0x16 {
        let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
        if 5 + rec_len > max_bytes {
            return true;
        }
    }
    if buf.len() >= 9 && buf[0] == 0x16 && buf[5] == 0x01 {
        let hs_len = ((buf[6] as usize) << 16) | ((buf[7] as usize) << 8) | (buf[8] as usize);
        if 9 + hs_len > max_bytes {
            return true;
        }
    }
    false
}

enum ReassemblyOutcome {
    Complete {
        hs_msg: Vec<u8>,
        legacy_record_version: u16,
    },
    Incomplete,
    NonTls(String),
}

fn try_reassemble_client_hello(buf: &[u8], eof: bool) -> ReassemblyOutcome {
    if buf.is_empty() {
        return if eof {
            ReassemblyOutcome::NonTls("empty connection before ClientHello".to_string())
        } else {
            ReassemblyOutcome::Incomplete
        };
    }

    if buf.len() < 5 {
        return if eof {
            ReassemblyOutcome::NonTls("truncated TLS record header".to_string())
        } else {
            ReassemblyOutcome::Incomplete
        };
    }

    let first_type = buf[0];
    let first_ver = u16::from_be_bytes([buf[1], buf[2]]);
    if first_type != 0x16 || !(0x0300..=0x0304).contains(&first_ver) {
        return ReassemblyOutcome::NonTls(format!(
            "non-TLS record header: type=0x{first_type:02x}, version=0x{first_ver:04x}"
        ));
    }

    let mut offset = 0usize;
    let mut hs_buf = Vec::new();
    while offset + 5 <= buf.len() {
        let rec_type = buf[offset];
        let rec_ver = u16::from_be_bytes([buf[offset + 1], buf[offset + 2]]);
        let rec_len = u16::from_be_bytes([buf[offset + 3], buf[offset + 4]]) as usize;
        if rec_type != 0x16 || !(0x0300..=0x0304).contains(&rec_ver) {
            return ReassemblyOutcome::NonTls(format!(
                "unexpected TLS record in ClientHello stream: type=0x{rec_type:02x}"
            ));
        }
        if offset + 5 + rec_len > buf.len() {
            break;
        }
        hs_buf.extend_from_slice(&buf[offset + 5..offset + 5 + rec_len]);
        offset += 5 + rec_len;

        if hs_buf.len() >= 4 {
            let hs_type = hs_buf[0];
            let hs_len =
                ((hs_buf[1] as usize) << 16) | ((hs_buf[2] as usize) << 8) | (hs_buf[3] as usize);
            if hs_type != 0x01 {
                return ReassemblyOutcome::NonTls(format!(
                    "expected ClientHello handshake type 0x01, got 0x{hs_type:02x}"
                ));
            }
            if hs_buf.len() >= 4 + hs_len {
                hs_buf.truncate(4 + hs_len);
                return ReassemblyOutcome::Complete {
                    hs_msg: hs_buf,
                    legacy_record_version: first_ver,
                };
            }
        }
    }

    if eof {
        ReassemblyOutcome::NonTls("EOF before complete ClientHello".to_string())
    } else {
        ReassemblyOutcome::Incomplete
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    acceptor: Arc<SslAcceptor>,
    config: Arc<MockReflectorConfig>,
    state: Arc<ReflectorState>,
    cancel: CancellationToken,
) {
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.insert_capture(CapturedConnection::new(conn_id, peer_addr.to_string()));

    // Stage 1: Multi-segment TCP capture, fault injection & ClientHello reassembly
    let read_chunk = config.fault.chunked_read_size.unwrap_or(4096).max(1);
    let mut buf = Vec::with_capacity(2048);
    let mut chunks = Vec::new();
    let mut scratch = vec![0u8; read_chunk];

    let (hs_msg, legacy_record_version) = loop {
        let n = tokio::select! {
            _ = cancel.cancelled() => return,
            res = stream.read(&mut scratch) => match res {
                Ok(n) => n,
                Err(e) => {
                    state.update_capture(conn_id, |c| {
                        c.raw_preface_bytes = buf.clone();
                        c.tcp_read_chunks = chunks.clone();
                        c.error = Some(format!("Stage 1 read error: {e}"));
                    });
                    return;
                }
            }
        };

        if n > 0 {
            buf.extend_from_slice(&scratch[..n]);
            chunks.push(n);
        }

        if let Some(stall_limit) = config.fault.stall_after_bytes
            && buf.len() >= stall_limit
        {
            state.update_capture(conn_id, |c| {
                c.raw_preface_bytes = buf.clone();
                c.tcp_read_chunks = chunks.clone();
                c.fault_triggered = Some("stall_after_bytes".to_string());
            });
            tokio::select! {
                _ = cancel.cancelled() => {},
                _ = tokio::time::sleep(config.fault.stall_duration) => {},
            }
            return;
        }

        if let Some(max_ch_bytes) = config.fault.drop_on_large_client_hello_bytes
            && check_large_client_hello_fault(&buf, max_ch_bytes)
        {
            state.update_capture(conn_id, |c| {
                c.raw_preface_bytes = buf.clone();
                c.tcp_read_chunks = chunks.clone();
                c.fault_triggered = Some("drop_on_large_client_hello_rst".to_string());
            });
            let _ = stream.set_zero_linger();
            drop(stream);
            return;
        }

        match try_reassemble_client_hello(&buf, n == 0) {
            ReassemblyOutcome::Complete {
                hs_msg,
                legacy_record_version,
            } => break (hs_msg, legacy_record_version),
            ReassemblyOutcome::Incomplete => continue,
            ReassemblyOutcome::NonTls(msg) => {
                state.update_capture(conn_id, |c| {
                    c.raw_preface_bytes = buf.clone();
                    c.tcp_read_chunks = chunks.clone();
                    c.error = Some(msg);
                });
                return;
            }
        }
    };

    if let Some(max_ch_bytes) = config.fault.drop_on_large_client_hello_bytes
        && buf.len() > max_ch_bytes
    {
        state.update_capture(conn_id, |c| {
            c.raw_preface_bytes = buf.clone();
            c.tcp_read_chunks = chunks.clone();
            c.fault_triggered = Some("drop_on_large_client_hello_rst".to_string());
        });
        let _ = stream.set_zero_linger();
        drop(stream);
        return;
    }

    match parse_client_hello(&hs_msg, buf.clone(), chunks.clone(), legacy_record_version) {
        Ok(parsed) => {
            state.update_capture(conn_id, |c| {
                c.raw_preface_bytes = buf.clone();
                c.tcp_read_chunks = chunks.clone();
                c.client_hello = Some(parsed);
            });
        }
        Err(err) => {
            state.update_capture(conn_id, |c| {
                c.raw_preface_bytes = buf.clone();
                c.tcp_read_chunks = chunks.clone();
                c.error = Some(format!("ClientHello parse error: {err}"));
            });
            return;
        }
    }

    // Stage 2: BoringSSL Server TLS Termination
    let prefixed = PrefixedStream {
        prefix: Cursor::new(buf),
        inner: stream,
    };

    let mut tls_stream = match tokio_boring::accept(&acceptor, prefixed).await {
        Ok(s) => s,
        Err(e) => {
            state.update_capture(conn_id, |c| {
                c.error = Some(format!("TLS accept error: {e}"));
            });
            return;
        }
    };

    let negotiated_alpn = {
        let ssl = tls_stream.ssl();
        let alpn = ssl
            .selected_alpn_protocol()
            .map(|b| String::from_utf8_lossy(b).into_owned());
        let tls_ver = Some(ssl.version_str().to_string());
        let cipher = ssl.current_cipher().map(|c| c.name().to_string());
        let group_id = ssl.curve();
        let group_name = ssl.curve_name().map(str::to_string);
        let hrr = ssl.used_hello_retry_request();

        state.update_capture(conn_id, |c| {
            c.negotiated_alpn = alpn.clone();
            c.negotiated_tls_version = tls_ver;
            c.negotiated_cipher = cipher;
            c.negotiated_group_id = group_id;
            c.negotiated_group_name = group_name;
            c.used_hello_retry_request = hrr;
        });
        alpn
    };

    // Stage 3: Branch on ALPN (http/1.1 fallback vs raw HTTP/2)
    if negotiated_alpn.as_deref() == Some("http/1.1") {
        handle_h1_fallback(&mut tls_stream, conn_id, &config, &state, &cancel).await;
    } else {
        handle_h2_connection(&mut tls_stream, conn_id, &config, &state, &cancel).await;
    }
}

/// Independent RFC 8446 ClientHello wire parser.
fn parse_client_hello(
    hs_msg: &[u8],
    raw_bytes: Vec<u8>,
    tcp_read_chunks: Vec<usize>,
    legacy_record_version: u16,
) -> Result<CapturedClientHello, String> {
    if hs_msg.len() < 4 || hs_msg[0] != 0x01 {
        return Err("missing ClientHello handshake header".to_string());
    }
    let hs_len = ((hs_msg[1] as usize) << 16) | ((hs_msg[2] as usize) << 8) | (hs_msg[3] as usize);
    if hs_msg.len() < 4 + hs_len {
        return Err("truncated ClientHello handshake body".to_string());
    }
    let body = &hs_msg[4..4 + hs_len];
    let mut pos = 0usize;

    let legacy_client_version = read_u16(body, &mut pos)?;
    skip_bytes(body, &mut pos, 32)?; // random

    let sid_len = read_u8(body, &mut pos)? as usize;
    skip_bytes(body, &mut pos, sid_len)?;

    let cs_byte_len = read_u16(body, &mut pos)? as usize;
    if !cs_byte_len.is_multiple_of(2) {
        return Err("odd cipher_suites length".to_string());
    }
    let cs_end = pos + cs_byte_len;
    if cs_end > body.len() {
        return Err("truncated cipher_suites".to_string());
    }
    let mut cipher_suites = Vec::with_capacity(cs_byte_len / 2);
    while pos < cs_end {
        cipher_suites.push(read_u16(body, &mut pos)?);
    }

    let comp_len = read_u8(body, &mut pos)? as usize;
    let compression_methods = read_slice(body, &mut pos, comp_len)?.to_vec();

    let mut extensions_wire_order = Vec::new();
    let mut sni = None;
    let mut alpn_list = Vec::new();
    let mut supported_groups = Vec::new();
    let mut key_shares = Vec::new();
    let mut supported_versions = Vec::new();
    let mut sigalgs = Vec::new();
    let mut cert_compression_algos = Vec::new();
    let mut alps_protocols = Vec::new();
    let mut alps_codepoints = Vec::new();
    let mut ech_grease_present = false;

    if pos < body.len() {
        let ext_total_len = read_u16(body, &mut pos)? as usize;
        let ext_end = pos + ext_total_len;
        if ext_end > body.len() {
            return Err("truncated extensions block".to_string());
        }
        while pos < ext_end {
            let ext_type = read_u16(body, &mut pos)?;
            let ext_len = read_u16(body, &mut pos)? as usize;
            let ext_data = read_slice(body, &mut pos, ext_len)?;
            extensions_wire_order.push(ext_type);

            match ext_type {
                0x0000 => {
                    // server_name
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let list_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + list_len).min(ext_data.len());
                        while p + 3 <= list_end {
                            let name_type = read_u8(ext_data, &mut p)?;
                            let name_len = read_u16(ext_data, &mut p)? as usize;
                            let name_bytes = read_slice(ext_data, &mut p, name_len)?;
                            if name_type == 0x00 && sni.is_none() {
                                sni = Some(String::from_utf8_lossy(name_bytes).into_owned());
                            }
                        }
                    }
                }
                0x000a => {
                    // supported_groups
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let list_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + list_len).min(ext_data.len());
                        while p + 2 <= list_end {
                            supported_groups.push(read_u16(ext_data, &mut p)?);
                        }
                    }
                }
                0x000d => {
                    // signature_algorithms
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let list_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + list_len).min(ext_data.len());
                        while p + 2 <= list_end {
                            sigalgs.push(read_u16(ext_data, &mut p)?);
                        }
                    }
                }
                0x0010 => {
                    // ALPN
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let list_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + list_len).min(ext_data.len());
                        while p < list_end {
                            let plen = read_u8(ext_data, &mut p)? as usize;
                            let pbytes = read_slice(ext_data, &mut p, plen)?;
                            alpn_list.push(String::from_utf8_lossy(pbytes).into_owned());
                        }
                    }
                }
                0x001b => {
                    // compress_certificate
                    if !ext_data.is_empty() {
                        let mut p = 0;
                        let byte_len = read_u8(ext_data, &mut p)? as usize;
                        let list_end = (p + byte_len).min(ext_data.len());
                        while p + 2 <= list_end {
                            cert_compression_algos.push(read_u16(ext_data, &mut p)?);
                        }
                    }
                }
                0x002b => {
                    // supported_versions
                    if !ext_data.is_empty() {
                        let mut p = 0;
                        let byte_len = read_u8(ext_data, &mut p)? as usize;
                        let list_end = (p + byte_len).min(ext_data.len());
                        while p + 2 <= list_end {
                            supported_versions.push(read_u16(ext_data, &mut p)?);
                        }
                    }
                }
                0x0033 => {
                    // key_share
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let shares_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + shares_len).min(ext_data.len());
                        while p + 4 <= list_end {
                            let group = read_u16(ext_data, &mut p)?;
                            let klen = read_u16(ext_data, &mut p)? as usize;
                            skip_bytes(ext_data, &mut p, klen)?;
                            key_shares.push((group, klen));
                        }
                    }
                }
                0x44cd | 0x4469 => {
                    alps_codepoints.push(ext_type);
                    if ext_data.len() >= 2 {
                        let mut p = 0;
                        let list_len = read_u16(ext_data, &mut p)? as usize;
                        let list_end = (p + list_len).min(ext_data.len());
                        while p < list_end {
                            let plen = read_u8(ext_data, &mut p)? as usize;
                            let pbytes = read_slice(ext_data, &mut p, plen)?;
                            alps_protocols.push(String::from_utf8_lossy(pbytes).into_owned());
                        }
                    }
                }
                0xfe0d => {
                    ech_grease_present = true;
                }
                _ => {}
            }
        }
    }

    Ok(CapturedClientHello {
        raw_bytes,
        tcp_read_chunks,
        legacy_record_version,
        legacy_client_version,
        cipher_suites,
        compression_methods,
        extensions_wire_order,
        sni,
        alpn_list,
        supported_groups,
        key_shares,
        supported_versions,
        sigalgs,
        cert_compression_algos,
        alps_protocols,
        alps_codepoints,
        ech_grease_present,
    })
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8, String> {
    if *pos >= buf.len() {
        return Err("unexpected EOF reading u8".to_string());
    }
    let v = buf[*pos];
    *pos += 1;
    Ok(v)
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16, String> {
    if *pos + 2 > buf.len() {
        return Err("unexpected EOF reading u16".to_string());
    }
    let v = u16::from_be_bytes([buf[*pos], buf[*pos + 1]]);
    *pos += 2;
    Ok(v)
}

fn read_slice<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if *pos + len > buf.len() {
        return Err("unexpected EOF reading slice".to_string());
    }
    let s = &buf[*pos..*pos + len];
    *pos += len;
    Ok(s)
}

fn skip_bytes(buf: &[u8], pos: &mut usize, len: usize) -> Result<(), String> {
    if *pos + len > buf.len() {
        return Err("unexpected EOF skipping bytes".to_string());
    }
    *pos += len;
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage 3: HTTP/1.1 Fallback Handler
// ---------------------------------------------------------------------------

async fn handle_h1_fallback<S>(
    stream: &mut S,
    conn_id: u64,
    config: &MockReflectorConfig,
    state: &ReflectorState,
    cancel: &CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_http1_request(stream, cancel).await {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(e) => {
                state.update_capture(conn_id, |c| c.error = Some(e));
                return;
            }
        };

        let hit_idx = state.request_counter.fetch_add(1, Ordering::Relaxed);
        state.update_capture(conn_id, |c| {
            c.h1_requests.push(req.clone());
        });

        let matched = config
            .rules
            .iter()
            .find(|r| r.matcher.matches(&req.method, &req.target, hit_idx));

        let (status, headers, body) = match matched.map(|r| &r.action) {
            Some(MockRuleAction::Respond {
                status,
                headers,
                body,
            }) => (*status, headers.clone(), body.clone()),
            Some(MockRuleAction::SendPingThenRespond {
                status,
                headers,
                body,
                ..
            }) => (*status, headers.clone(), body.clone()),
            Some(MockRuleAction::ReflectJson {
                status,
                extra_headers,
            }) => {
                let json = build_reflection_json(state, conn_id, None, Some(&req));
                (*status, extra_headers.clone(), json)
            }
            Some(MockRuleAction::RstStream { .. }) | Some(MockRuleAction::GoAway { .. }) => {
                return;
            }
            None => {
                let json = build_reflection_json(state, conn_id, None, Some(&req));
                (
                    200,
                    vec![("content-type".to_string(), "application/json".to_string())],
                    json,
                )
            }
        };

        let mut resp = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n",
            status,
            reason_phrase(status),
            body.len()
        );
        for (k, v) in headers {
            if !k.eq_ignore_ascii_case("content-length") {
                resp.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        resp.push_str("\r\n");

        if stream.write_all(resp.as_bytes()).await.is_err() {
            return;
        }
        if !body.is_empty() && stream.write_all(&body).await.is_err() {
            return;
        }
        if stream.flush().await.is_err() {
            return;
        }

        let close_requested = req
            .raw_headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"));
        if close_requested {
            return;
        }
    }
}

async fn read_http1_request<S>(
    stream: &mut S,
    cancel: &CancellationToken,
) -> Result<Option<CapturedH1FallbackRequest>, String>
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
            return Err("unexpected EOF in H1 request headers".to_string());
        }
        header_buf.push(byte[0]);
        if header_buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if header_buf.len() > 64 * 1024 {
            return Err("H1 header block exceeds 64 KiB".to_string());
        }
    }

    let header_str = String::from_utf8_lossy(&header_buf[..header_buf.len() - 4]).into_owned();
    let mut lines = header_str.split("\r\n");
    let raw_request_line = lines
        .next()
        .ok_or_else(|| "missing H1 request line".to_string())?
        .to_string();
    let mut parts = raw_request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing H1 method".to_string())?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| "missing H1 target".to_string())?
        .to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    let mut raw_headers = Vec::new();
    let mut content_len = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_val = val.trim().to_string();
            if name.eq_ignore_ascii_case("content-length")
                && let Ok(n) = trimmed_val.parse::<usize>()
            {
                content_len = n;
            }
            raw_headers.push((name.to_string(), trimmed_val));
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        stream
            .read_exact(&mut body)
            .await
            .map_err(|e| format!("H1 body read error: {e}"))?;
    }

    Ok(Some(CapturedH1FallbackRequest {
        raw_request_line,
        method,
        target,
        version,
        raw_headers,
        body,
    }))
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

// ---------------------------------------------------------------------------
// Stage 3: Raw 9-Byte HTTP/2 Frame Loop & RFC 7541 HPACK
// ---------------------------------------------------------------------------

struct PendingH2Stream {
    header_block: Vec<u8>,
    end_headers: bool,
    end_stream: bool,
    pseudo_headers_order: Vec<(String, String)>,
    regular_headers_order: Vec<(String, String)>,
    body: Vec<u8>,
    akamai_h2: String,
}

impl PendingH2Stream {
    fn new() -> Self {
        Self {
            header_block: Vec::new(),
            end_headers: false,
            end_stream: false,
            pseudo_headers_order: Vec::new(),
            regular_headers_order: Vec::new(),
            body: Vec::new(),
            akamai_h2: String::new(),
        }
    }
}

async fn handle_h2_connection<S>(
    stream: &mut S,
    conn_id: u64,
    config: &MockReflectorConfig,
    state: &ReflectorState,
    cancel: &CancellationToken,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut preface = [0u8; 24];
    let mut preface_read = 0usize;
    while preface_read < 24 {
        let res = tokio::select! {
            _ = cancel.cancelled() => return,
            res = stream.read(&mut preface[preface_read..]) => res,
        };
        match res {
            Ok(0) => {
                if preface_read == 0 {
                    // Client closed cleanly after TLS handshake without starting HTTP/2.
                    return;
                }
                state.update_capture(conn_id, |c| {
                    c.error = Some("truncated HTTP/2 preface before EOF".to_string());
                });
                return;
            }
            Ok(n) => preface_read += n,
            Err(e) => {
                state.update_capture(conn_id, |c| {
                    c.error = Some(format!("failed reading HTTP/2 preface: {e}"));
                });
                return;
            }
        }
    }
    if &preface == H2_PREFACE {
        state.update_capture(conn_id, |c| {
            c.h2_preface_valid = true;
        });
    } else {
        state.update_capture(conn_id, |c| {
            c.error = Some("invalid HTTP/2 connection preface".to_string());
        });
        return;
    }

    // Send server initial SETTINGS (SETTINGS_MAX_CONCURRENT_STREAMS=100, INITIAL_WINDOW_SIZE=65535)
    let mut server_settings_payload = Vec::with_capacity(12);
    server_settings_payload.extend_from_slice(&3u16.to_be_bytes());
    server_settings_payload.extend_from_slice(&100u32.to_be_bytes());
    server_settings_payload.extend_from_slice(&4u16.to_be_bytes());
    server_settings_payload.extend_from_slice(&65535u32.to_be_bytes());
    if write_h2_frame(stream, 0x04, 0x00, 0, &server_settings_payload)
        .await
        .is_err()
    {
        return;
    }

    if let Some(ping_data) = config.send_server_ping_before_first_response
        && write_h2_frame(stream, 0x06, 0x00, 0, &ping_data)
            .await
            .is_err()
    {
        return;
    }
    if stream.flush().await.is_err() {
        return;
    }

    let mut hpack = HpackDecoder::new(4096);
    let mut streams: HashMap<u32, PendingH2Stream> = HashMap::new();
    let mut recorded_settings: Vec<(u16, u32)> = Vec::new();
    let mut recorded_wu: Option<u32> = None;
    let mut recorded_priority_frames: u32 = 0;
    let mut expecting_continuation_for: Option<u32> = None;

    loop {
        let mut hdr = [0u8; 9];
        let hdr_res = tokio::select! {
            _ = cancel.cancelled() => return,
            res = stream.read_exact(&mut hdr) => res,
        };
        match hdr_res {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return,
            Err(e) => {
                state.update_capture(conn_id, |c| {
                    c.error = Some(format!("H2 frame header read error: {e}"));
                });
                return;
            }
        }

        let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
        let ftype = hdr[3];
        let flags = hdr[4];
        let stream_id = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);

        if len > 16 * 1024 * 1024 {
            state.update_capture(conn_id, |c| {
                c.error = Some(format!("H2 frame too large: {len}"));
            });
            return;
        }

        let mut payload = vec![0u8; len];
        if len > 0 {
            let body_res = tokio::select! {
                _ = cancel.cancelled() => return,
                res = stream.read_exact(&mut payload) => res,
            };
            if let Err(e) = body_res {
                state.update_capture(conn_id, |c| {
                    c.error = Some(format!("H2 frame payload read error: {e}"));
                });
                return;
            }
        }

        if let Some(expected_sid) = expecting_continuation_for
            && (ftype != 0x09 || stream_id != expected_sid)
        {
            let msg = format!(
                "RFC 9113 §4.3 violation: expected CONTINUATION on stream {expected_sid}, got frame 0x{ftype:02x} on stream {stream_id}"
            );
            send_h2_protocol_error_goaway(stream, conn_id, state, msg).await;
            return;
        }

        match ftype {
            0x04 => {
                // SETTINGS
                if flags & 0x01 == 0 {
                    let (chunks, rem) = payload.as_chunks::<6>();
                    if !rem.is_empty() {
                        state.update_capture(conn_id, |c| {
                            c.error = Some("invalid H2 SETTINGS frame length".to_string());
                        });
                        return;
                    }
                    let mut parsed = Vec::with_capacity(chunks.len());
                    for chunk in chunks {
                        let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                        let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                        parsed.push((id, val));
                    }
                    if recorded_settings.is_empty() {
                        recorded_settings = parsed.clone();
                        state.update_capture(conn_id, |c| {
                            c.h2_settings = parsed;
                        });
                    }
                    if write_h2_frame(stream, 0x04, 0x01, 0, &[]).await.is_err()
                        || stream.flush().await.is_err()
                    {
                        return;
                    }
                }
            }
            0x08 => {
                // WINDOW_UPDATE
                if payload.len() != 4 {
                    state.update_capture(conn_id, |c| {
                        c.error = Some("invalid H2 WINDOW_UPDATE length".to_string());
                    });
                    return;
                }
                let inc = u32::from_be_bytes([
                    payload[0] & 0x7f,
                    payload[1],
                    payload[2],
                    payload[3],
                ]);
                if stream_id == 0 && recorded_wu.is_none() {
                    recorded_wu = Some(inc);
                    state.update_capture(conn_id, |c| {
                        c.h2_window_update = Some(inc);
                    });
                }
            }
            0x02 => {
                // PRIORITY
                recorded_priority_frames += 1;
                state.update_capture(conn_id, |c| {
                    c.h2_priority_frames = recorded_priority_frames;
                });
            }
            0x06 => {
                // PING
                if payload.len() != 8 {
                    state.update_capture(conn_id, |c| {
                        c.error = Some("invalid H2 PING length".to_string());
                    });
                    return;
                }
                if flags & 0x01 == 0 {
                    if write_h2_frame(stream, 0x06, 0x01, 0, &payload)
                        .await
                        .is_err()
                        || stream.flush().await.is_err()
                    {
                        return;
                    }
                } else {
                    state.update_capture(conn_id, |c| {
                        c.h2_ping_acks_received += 1;
                    });
                }
            }
            0x01 => {
                // HEADERS
                let mut slice = payload.as_slice();
                let mut pad_len = 0usize;
                if flags & 0x08 != 0 {
                    if slice.is_empty() {
                        state.update_capture(conn_id, |c| {
                            c.error = Some("H2 HEADERS PADDED missing pad length".to_string());
                        });
                        return;
                    }
                    pad_len = slice[0] as usize;
                    slice = &slice[1..];
                }
                if flags & 0x20 != 0 {
                    if slice.len() < 5 {
                        state.update_capture(conn_id, |c| {
                            c.error = Some("H2 HEADERS PRIORITY truncated".to_string());
                        });
                        return;
                    }
                    slice = &slice[5..];
                }
                if pad_len > slice.len() {
                    state.update_capture(conn_id, |c| {
                        c.error = Some("H2 HEADERS pad length exceeds payload".to_string());
                    });
                    return;
                }
                let fragment = &slice[..slice.len() - pad_len];

                let entry = streams
                    .entry(stream_id)
                    .or_insert_with(PendingH2Stream::new);
                entry.header_block.extend_from_slice(fragment);
                if flags & 0x01 != 0 {
                    entry.end_stream = true;
                }
                if flags & 0x04 != 0 {
                    entry.end_headers = true;
                    expecting_continuation_for = None;
                    if let Err(e) = finalize_h2_headers(
                        entry,
                        &mut hpack,
                        &recorded_settings,
                        recorded_wu,
                        recorded_priority_frames,
                    ) {
                        state.update_capture(conn_id, |c| c.error = Some(e));
                        return;
                    }
                } else {
                    expecting_continuation_for = Some(stream_id);
                }

                if entry.end_headers && entry.end_stream {
                    let completed = streams.remove(&stream_id).expect("stream present");
                    if !dispatch_h2_request(stream, stream_id, completed, conn_id, config, state)
                        .await
                    {
                        return;
                    }
                }
            }
            0x09 => {
                // CONTINUATION
                if expecting_continuation_for != Some(stream_id) {
                    let msg = format!("unexpected CONTINUATION on stream {stream_id}");
                    send_h2_protocol_error_goaway(stream, conn_id, state, msg).await;
                    return;
                }
                let Some(entry) = streams.get_mut(&stream_id) else {
                    let msg = format!("unexpected CONTINUATION on stream {stream_id}");
                    send_h2_protocol_error_goaway(stream, conn_id, state, msg).await;
                    return;
                };
                entry.header_block.extend_from_slice(&payload);
                if flags & 0x04 != 0 {
                    entry.end_headers = true;
                    expecting_continuation_for = None;
                    if let Err(e) = finalize_h2_headers(
                        entry,
                        &mut hpack,
                        &recorded_settings,
                        recorded_wu,
                        recorded_priority_frames,
                    ) {
                        state.update_capture(conn_id, |c| c.error = Some(e));
                        return;
                    }
                }
                if entry.end_headers && entry.end_stream {
                    let completed = streams.remove(&stream_id).expect("stream present");
                    if !dispatch_h2_request(stream, stream_id, completed, conn_id, config, state)
                        .await
                    {
                        return;
                    }
                }
            }
            0x00 => {
                // DATA
                let mut slice = payload.as_slice();
                if flags & 0x08 != 0 {
                    if slice.is_empty() {
                        state.update_capture(conn_id, |c| {
                            c.error = Some("H2 DATA PADDED missing pad length".to_string());
                        });
                        return;
                    }
                    let pad_len = slice[0] as usize;
                    slice = &slice[1..];
                    if pad_len > slice.len() {
                        state.update_capture(conn_id, |c| {
                            c.error = Some("H2 DATA pad length exceeds payload".to_string());
                        });
                        return;
                    }
                    slice = &slice[..slice.len() - pad_len];
                }
                if !slice.is_empty() {
                    let inc = (slice.len() as u32).to_be_bytes();
                    let _ = write_h2_frame(stream, 0x08, 0x00, 0, &inc).await;
                    if (flags & 0x01) == 0 {
                        let _ = write_h2_frame(stream, 0x08, 0x00, stream_id, &inc).await;
                    }
                    let _ = stream.flush().await;
                }
                if let Some(entry) = streams.get_mut(&stream_id) {
                    entry.body.extend_from_slice(slice);
                    if flags & 0x01 != 0 {
                        entry.end_stream = true;
                    }
                    if entry.end_headers && entry.end_stream {
                        let completed = streams.remove(&stream_id).expect("stream present");
                        if !dispatch_h2_request(stream, stream_id, completed, conn_id, config, state)
                            .await
                        {
                            return;
                        }
                    }
                }
            }
            0x03 => {
                // RST_STREAM
                streams.remove(&stream_id);
            }
            0x07 => {
                // GOAWAY
                return;
            }
            _ => {}
        }
    }
}

async fn send_h2_protocol_error_goaway<S>(
    stream: &mut S,
    conn_id: u64,
    state: &ReflectorState,
    msg: String,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    state.update_capture(conn_id, |c| {
        c.error = Some(msg.clone());
    });
    let mut payload = Vec::with_capacity(8 + msg.len());
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&0x01u32.to_be_bytes()); // PROTOCOL_ERROR (0x01)
    payload.extend_from_slice(msg.as_bytes());
    let _ = write_h2_frame(stream, 0x07, 0x00, 0, &payload).await;
    drain_and_shutdown(stream).await;
}

async fn drain_and_shutdown<S>(stream: &mut S)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
    let mut drain = [0u8; 512];
    let mut total = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(20);
    while total < 4096 {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, stream.read(&mut drain)).await {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => total += n,
        }
    }
}

fn finalize_h2_headers(
    entry: &mut PendingH2Stream,
    hpack: &mut HpackDecoder,
    settings: &[(u16, u32)],
    wu: Option<u32>,
    priority_frames: u32,
) -> Result<(), String> {
    let decoded = hpack.decode(&entry.header_block)?;
    for (name, value) in decoded {
        if name.starts_with(':') {
            entry.pseudo_headers_order.push((name, value));
        } else {
            entry.regular_headers_order.push((name, value));
        }
    }

    let settings_str = settings
        .iter()
        .map(|(id, val)| format!("{id}:{val}"))
        .collect::<Vec<_>>()
        .join(";");
    let wu_val = wu.unwrap_or(0);
    let pseudo_str = entry
        .pseudo_headers_order
        .iter()
        .filter_map(|(k, _)| match k.as_str() {
            ":method" => Some("m"),
            ":authority" => Some("a"),
            ":scheme" => Some("s"),
            ":path" => Some("p"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(",");
    entry.akamai_h2 = format!("{settings_str}|{wu_val}|{priority_frames}|{pseudo_str}");
    Ok(())
}

async fn dispatch_h2_request<S>(
    stream: &mut S,
    stream_id: u32,
    completed: PendingH2Stream,
    conn_id: u64,
    config: &MockReflectorConfig,
    state: &ReflectorState,
) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let method = completed
        .pseudo_headers_order
        .iter()
        .find(|(k, _)| k == ":method")
        .map(|(_, v)| v.as_str())
        .unwrap_or("GET")
        .to_string();
    let path = completed
        .pseudo_headers_order
        .iter()
        .find(|(k, _)| k == ":path")
        .map(|(_, v)| v.as_str())
        .unwrap_or("/")
        .to_string();

    let captured_req = CapturedH2Request {
        stream_id,
        pseudo_headers_order: completed.pseudo_headers_order,
        regular_headers_order: completed.regular_headers_order,
        body: completed.body,
        akamai_h2: completed.akamai_h2,
    };

    let hit_idx = state.request_counter.fetch_add(1, Ordering::Relaxed);
    state.update_capture(conn_id, |c| {
        c.h2_requests.push(captured_req.clone());
    });

    let matched = config
        .rules
        .iter()
        .find(|r| r.matcher.matches(&method, &path, hit_idx));

    match matched.map(|r| &r.action) {
        Some(MockRuleAction::RstStream { error_code }) => {
            let payload = error_code.to_be_bytes();
            write_h2_frame(stream, 0x03, 0x00, stream_id, &payload)
                .await
                .is_ok()
                && stream.flush().await.is_ok()
        }
        Some(MockRuleAction::GoAway {
            last_stream_id,
            error_code,
            debug_data,
        }) => {
            let mut payload = Vec::with_capacity(8 + debug_data.len());
            payload.extend_from_slice(&(last_stream_id & 0x7fff_ffff).to_be_bytes());
            payload.extend_from_slice(&error_code.to_be_bytes());
            payload.extend_from_slice(debug_data);
            let _ = write_h2_frame(stream, 0x07, 0x00, 0, &payload).await;
            drain_and_shutdown(stream).await;
            false
        }
        Some(MockRuleAction::SendPingThenRespond {
            opaque_data,
            status,
            headers,
            body,
        }) => {
            if write_h2_frame(stream, 0x06, 0x00, 0, opaque_data)
                .await
                .is_err()
            {
                return false;
            }
            send_h2_response(stream, stream_id, *status, headers, body).await
        }
        Some(MockRuleAction::Respond {
            status,
            headers,
            body,
        }) => send_h2_response(stream, stream_id, *status, headers, body).await,
        Some(MockRuleAction::ReflectJson {
            status,
            extra_headers,
        }) => {
            let json = build_reflection_json(state, conn_id, Some(&captured_req), None);
            let mut hdrs = vec![("content-type".to_string(), "application/json".to_string())];
            hdrs.extend(extra_headers.iter().cloned());
            send_h2_response(stream, stream_id, *status, &hdrs, &json).await
        }
        None => {
            let json = build_reflection_json(state, conn_id, Some(&captured_req), None);
            let hdrs = vec![("content-type".to_string(), "application/json".to_string())];
            send_h2_response(stream, stream_id, 200, &hdrs, &json).await
        }
    }
}

async fn send_h2_response<S>(
    stream: &mut S,
    stream_id: u32,
    status: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> bool
where
    S: AsyncWrite + Unpin,
{
    let mut encoder_pairs = Vec::with_capacity(headers.len() + 2);
    encoder_pairs.push((":status".to_string(), status.to_string()));
    let mut has_content_len = false;
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if lower == "content-length" {
            has_content_len = true;
        }
        encoder_pairs.push((lower, v.clone()));
    }
    if !has_content_len {
        encoder_pairs.push(("content-length".to_string(), body.len().to_string()));
    }

    let header_block = HpackEncoder::encode_literal_no_index(&encoder_pairs);
    let hdr_flags = if body.is_empty() { 0x05 } else { 0x04 }; // END_HEADERS | optional END_STREAM
    if write_h2_frame(stream, 0x01, hdr_flags, stream_id, &header_block)
        .await
        .is_err()
    {
        return false;
    }

    if !body.is_empty() {
        for (idx, chunk) in body.chunks(16384).enumerate() {
            let is_last = (idx + 1) * 16384 >= body.len();
            let flags = if is_last { 0x01 } else { 0x00 };
            if write_h2_frame(stream, 0x00, flags, stream_id, chunk)
                .await
                .is_err()
            {
                return false;
            }
        }
    }

    stream.flush().await.is_ok()
}

async fn write_h2_frame<S>(
    stream: &mut S,
    ftype: u8,
    flags: u8,
    stream_id: u32,
    payload: &[u8],
) -> io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let len = payload.len();
    let sid = stream_id & 0x7fff_ffff;
    let hdr = [
        ((len >> 16) & 0xff) as u8,
        ((len >> 8) & 0xff) as u8,
        (len & 0xff) as u8,
        ftype,
        flags,
        ((sid >> 24) & 0xff) as u8,
        ((sid >> 16) & 0xff) as u8,
        ((sid >> 8) & 0xff) as u8,
        (sid & 0xff) as u8,
    ];
    stream.write_all(&hdr).await?;
    if !payload.is_empty() {
        stream.write_all(payload).await?;
    }
    Ok(())
}

fn build_reflection_json(
    state: &ReflectorState,
    conn_id: u64,
    h2_req: Option<&CapturedH2Request>,
    h1_req: Option<&CapturedH1FallbackRequest>,
) -> Vec<u8> {
    let conn_snapshot = state
        .captures
        .lock()
        .expect("reflector captures poisoned")
        .iter()
        .find(|c| c.conn_id == conn_id)
        .cloned();

    let payload = if let Some(h2) = h2_req {
        serde_json::json!({
            "protocol": "h2",
            "client_hello": conn_snapshot.as_ref().and_then(|c| c.client_hello.as_ref()),
            "tls": {
                "alpn": conn_snapshot.as_ref().and_then(|c| c.negotiated_alpn.as_ref()),
                "version": conn_snapshot.as_ref().and_then(|c| c.negotiated_tls_version.as_ref()),
                "cipher": conn_snapshot.as_ref().and_then(|c| c.negotiated_cipher.as_ref()),
                "group_id": conn_snapshot.as_ref().and_then(|c| c.negotiated_group_id),
                "group_name": conn_snapshot.as_ref().and_then(|c| c.negotiated_group_name.as_ref()),
                "used_hello_retry_request": conn_snapshot.as_ref().map(|c| c.used_hello_retry_request).unwrap_or(false),
            },
            "akamai_h2": h2.akamai_h2,
            "pseudo_headers_order": h2.pseudo_headers_order,
            "headers": h2.regular_headers_order,
            "body_len": h2.body.len(),
        })
    } else if let Some(h1) = h1_req {
        serde_json::json!({
            "protocol": "http/1.1",
            "client_hello": conn_snapshot.as_ref().and_then(|c| c.client_hello.as_ref()),
            "tls": {
                "alpn": conn_snapshot.as_ref().and_then(|c| c.negotiated_alpn.as_ref()),
                "version": conn_snapshot.as_ref().and_then(|c| c.negotiated_tls_version.as_ref()),
                "cipher": conn_snapshot.as_ref().and_then(|c| c.negotiated_cipher.as_ref()),
                "group_id": conn_snapshot.as_ref().and_then(|c| c.negotiated_group_id),
                "group_name": conn_snapshot.as_ref().and_then(|c| c.negotiated_group_name.as_ref()),
            },
            "request_line": h1.raw_request_line,
            "method": h1.method,
            "target": h1.target,
            "headers": h1.raw_headers,
            "body_len": h1.body.len(),
        })
    } else {
        serde_json::json!({})
    };

    serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec())
}

// ---------------------------------------------------------------------------
// Self-Contained RFC 7541 HPACK Decoder & Encoder + Appendix B Huffman
// ---------------------------------------------------------------------------

const HPACK_STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Complete RFC 7541 Appendix B canonical Huffman code table (256 byte symbols + symbol 256 EOS).
const HUFFMAN_TABLE: [(u32, u8); 257] = [
    (0x1ff8, 13),     // 0
    (0x7fffd8, 23),   // 1
    (0xfffffe2, 28),  // 2
    (0xfffffe3, 28),  // 3
    (0xfffffe4, 28),  // 4
    (0xfffffe5, 28),  // 5
    (0xfffffe6, 28),  // 6
    (0xfffffe7, 28),  // 7
    (0xfffffe8, 28),  // 8
    (0xffffea, 24),   // 9
    (0x3ffffffc, 30), // 10
    (0xfffffe9, 28),  // 11
    (0xfffffea, 28),  // 12
    (0x3ffffffd, 30), // 13
    (0xfffffeb, 28),  // 14
    (0xfffffec, 28),  // 15
    (0xfffffed, 28),  // 16
    (0xfffffee, 28),  // 17
    (0xfffffef, 28),  // 18
    (0xffffff0, 28),  // 19
    (0xffffff1, 28),  // 20
    (0xffffff2, 28),  // 21
    (0x3ffffffe, 30), // 22
    (0xffffff3, 28),  // 23
    (0xffffff4, 28),  // 24
    (0xffffff5, 28),  // 25
    (0xffffff6, 28),  // 26
    (0xffffff7, 28),  // 27
    (0xffffff8, 28),  // 28
    (0xffffff9, 28),  // 29
    (0xffffffa, 28),  // 30
    (0xffffffb, 28),  // 31
    (0x14, 6),        // 32
    (0x3f8, 10),      // 33
    (0x3f9, 10),      // 34
    (0xffa, 12),      // 35
    (0x1ff9, 13),     // 36
    (0x15, 6),        // 37
    (0xf8, 8),        // 38
    (0x7fa, 11),      // 39
    (0x3fa, 10),      // 40
    (0x3fb, 10),      // 41
    (0xf9, 8),        // 42
    (0x7fb, 11),      // 43
    (0xfa, 8),        // 44
    (0x16, 6),        // 45
    (0x17, 6),        // 46
    (0x18, 6),        // 47
    (0x0, 5),         // 48
    (0x1, 5),         // 49
    (0x2, 5),         // 50
    (0x19, 6),        // 51
    (0x1a, 6),        // 52
    (0x1b, 6),        // 53
    (0x1c, 6),        // 54
    (0x1d, 6),        // 55
    (0x1e, 6),        // 56
    (0x1f, 6),        // 57
    (0x5c, 7),        // 58
    (0xfb, 8),        // 59
    (0x7ffc, 15),     // 60
    (0x20, 6),        // 61
    (0xffb, 12),      // 62
    (0x3fc, 10),      // 63
    (0x1ffa, 13),     // 64
    (0x21, 6),        // 65
    (0x5d, 7),        // 66
    (0x5e, 7),        // 67
    (0x5f, 7),        // 68
    (0x60, 7),        // 69
    (0x61, 7),        // 70
    (0x62, 7),        // 71
    (0x63, 7),        // 72
    (0x64, 7),        // 73
    (0x65, 7),        // 74
    (0x66, 7),        // 75
    (0x67, 7),        // 76
    (0x68, 7),        // 77
    (0x69, 7),        // 78
    (0x6a, 7),        // 79
    (0x6b, 7),        // 80
    (0x6c, 7),        // 81
    (0x6d, 7),        // 82
    (0x6e, 7),        // 83
    (0x6f, 7),        // 84
    (0x70, 7),        // 85
    (0x71, 7),        // 86
    (0x72, 7),        // 87
    (0xfc, 8),        // 88
    (0x73, 7),        // 89
    (0xfd, 8),        // 90
    (0x1ffb, 13),     // 91
    (0x7fff0, 19),    // 92
    (0x1ffc, 13),     // 93
    (0x3ffc, 14),     // 94
    (0x22, 6),        // 95
    (0x7ffd, 15),     // 96
    (0x3, 5),         // 97
    (0x23, 6),        // 98
    (0x4, 5),         // 99
    (0x24, 6),        // 100
    (0x5, 5),         // 101
    (0x25, 6),        // 102
    (0x26, 6),        // 103
    (0x27, 6),        // 104
    (0x6, 5),         // 105
    (0x74, 7),        // 106
    (0x75, 7),        // 107
    (0x28, 6),        // 108
    (0x29, 6),        // 109
    (0x2a, 6),        // 110
    (0x7, 5),         // 111
    (0x2b, 6),        // 112
    (0x76, 7),        // 113
    (0x2c, 6),        // 114
    (0x8, 5),         // 115
    (0x9, 5),         // 116
    (0x2d, 6),        // 117
    (0x77, 7),        // 118
    (0x78, 7),        // 119
    (0x79, 7),        // 120
    (0x7a, 7),        // 121
    (0x7b, 7),        // 122
    (0x7ffe, 15),     // 123
    (0x7fc, 11),      // 124
    (0x3ffd, 14),     // 125
    (0x1ffd, 13),     // 126
    (0xffffffc, 28),  // 127
    (0xfffe6, 20),    // 128
    (0x3fffd2, 22),   // 129
    (0xfffe7, 20),    // 130
    (0xfffe8, 20),    // 131
    (0x3fffd3, 22),   // 132
    (0x3fffd4, 22),   // 133
    (0x3fffd5, 22),   // 134
    (0x7fffd9, 23),   // 135
    (0x3fffd6, 22),   // 136
    (0x7fffda, 23),   // 137
    (0x7fffdb, 23),   // 138
    (0x7fffdc, 23),   // 139
    (0x7fffdd, 23),   // 140
    (0x7fffde, 23),   // 141
    (0xffffeb, 24),   // 142
    (0x7fffdf, 23),   // 143
    (0xffffec, 24),   // 144
    (0xffffed, 24),   // 145
    (0x3fffd7, 22),   // 146
    (0x7fffe0, 23),   // 147
    (0xffffee, 24),   // 148
    (0x7fffe1, 23),   // 149
    (0x7fffe2, 23),   // 150
    (0x7fffe3, 23),   // 151
    (0x7fffe4, 23),   // 152
    (0x1fffdc, 21),   // 153
    (0x3fffd8, 22),   // 154
    (0x7fffe5, 23),   // 155
    (0x3fffd9, 22),   // 156
    (0x7fffe6, 23),   // 157
    (0x7fffe7, 23),   // 158
    (0xffffef, 24),   // 159
    (0x3fffda, 22),   // 160
    (0x1fffdd, 21),   // 161
    (0xfffe9, 20),    // 162
    (0x3fffdb, 22),   // 163
    (0x3fffdc, 22),   // 164
    (0x7fffe8, 23),   // 165
    (0x7fffe9, 23),   // 166
    (0x1fffde, 21),   // 167
    (0x7fffea, 23),   // 168
    (0x3fffdd, 22),   // 169
    (0x3fffde, 22),   // 170
    (0xfffff0, 24),   // 171
    (0x1fffdf, 21),   // 172
    (0x3fffdf, 22),   // 173
    (0x7fffeb, 23),   // 174
    (0x7fffec, 23),   // 175
    (0x1fffe0, 21),   // 176
    (0x1fffe1, 21),   // 177
    (0x3fffe0, 22),   // 178
    (0x1fffe2, 21),   // 179
    (0x7fffed, 23),   // 180
    (0x3fffe1, 22),   // 181
    (0x7fffee, 23),   // 182
    (0x7fffef, 23),   // 183
    (0xfffea, 20),    // 184
    (0x3fffe2, 22),   // 185
    (0x3fffe3, 22),   // 186
    (0x3fffe4, 22),   // 187
    (0x7ffff0, 23),   // 188
    (0x3fffe5, 22),   // 189
    (0x3fffe6, 22),   // 190
    (0x7ffff1, 23),   // 191
    (0x3ffffe0, 26),  // 192
    (0x3ffffe1, 26),  // 193
    (0xfffeb, 20),    // 194
    (0x7fff1, 19),    // 195
    (0x3fffe7, 22),   // 196
    (0x7ffff2, 23),   // 197
    (0x3fffe8, 22),   // 198
    (0x1ffffec, 25),  // 199
    (0x3ffffe2, 26),  // 200
    (0x3ffffe3, 26),  // 201
    (0x3ffffe4, 26),  // 202
    (0x7ffffde, 27),  // 203
    (0x7ffffdf, 27),  // 204
    (0x3ffffe5, 26),  // 205
    (0xfffff1, 24),   // 206
    (0x1ffffed, 25),  // 207
    (0x7fff2, 19),    // 208
    (0x1fffe3, 21),   // 209
    (0x3ffffe6, 26),  // 210
    (0x7ffffe0, 27),  // 211
    (0x7ffffe1, 27),  // 212
    (0x3ffffe7, 26),  // 213
    (0x7ffffe2, 27),  // 214
    (0xfffff2, 24),   // 215
    (0x1fffe4, 21),   // 216
    (0x1fffe5, 21),   // 217
    (0x3ffffe8, 26),  // 218
    (0x3ffffe9, 26),  // 219
    (0xffffffd, 28),  // 220
    (0x7ffffe3, 27),  // 221
    (0x7ffffe4, 27),  // 222
    (0x7ffffe5, 27),  // 223
    (0xfffec, 20),    // 224
    (0xfffff3, 24),   // 225
    (0xfffed, 20),    // 226
    (0x1fffe6, 21),   // 227
    (0x3fffe9, 22),   // 228
    (0x1fffe7, 21),   // 229
    (0x1fffe8, 21),   // 230
    (0x7ffff3, 23),   // 231
    (0x3fffea, 22),   // 232
    (0x3fffeb, 22),   // 233
    (0x1ffffee, 25),  // 234
    (0x1ffffef, 25),  // 235
    (0xfffff4, 24),   // 236
    (0xfffff5, 24),   // 237
    (0x3ffffea, 26),  // 238
    (0x7ffff4, 23),   // 239
    (0x3ffffeb, 26),  // 240
    (0x7ffffe6, 27),  // 241
    (0x3ffffec, 26),  // 242
    (0x3ffffed, 26),  // 243
    (0x7ffffe7, 27),  // 244
    (0x7ffffe8, 27),  // 245
    (0x7ffffe9, 27),  // 246
    (0x7ffffea, 27),  // 247
    (0x7ffffeb, 27),  // 248
    (0xffffffe, 28),  // 249
    (0x7ffffec, 27),  // 250
    (0x7ffffed, 27),  // 251
    (0x7ffffee, 27),  // 252
    (0x7ffffef, 27),  // 253
    (0x7fffff0, 27),  // 254
    (0x3ffffee, 26),  // 255
    (0x3fffffff, 30), // 256 (EOS)
];

#[derive(Clone, Copy)]
struct HuffNode {
    children: [usize; 2],
    symbol: Option<u16>,
}

fn huffman_trie() -> &'static [HuffNode] {
    static TRIE: OnceLock<Vec<HuffNode>> = OnceLock::new();
    TRIE.get_or_init(|| {
        let mut nodes = vec![HuffNode {
            children: [0, 0],
            symbol: None,
        }];
        for (sym, &(code, bit_len)) in HUFFMAN_TABLE.iter().enumerate() {
            let mut cur = 0usize;
            for shift in (0..bit_len).rev() {
                let bit = ((code >> shift) & 1) as usize;
                let next = nodes[cur].children[bit];
                if next == 0 {
                    let new_idx = nodes.len();
                    nodes.push(HuffNode {
                        children: [0, 0],
                        symbol: None,
                    });
                    nodes[cur].children[bit] = new_idx;
                    cur = new_idx;
                } else {
                    cur = next;
                }
            }
            debug_assert!(nodes[cur].symbol.is_none());
            nodes[cur].symbol = Some(sym as u16);
        }
        nodes
    })
}

/// Decodes an RFC 7541 Appendix B Huffman-encoded byte slice.
pub fn hpack_huffman_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let trie = huffman_trie();
    let mut out = Vec::with_capacity(data.len() * 2);
    let mut node_idx = 0usize;
    let mut pending_bits = 0u8;
    let mut all_ones = true;

    for &byte in data {
        for bit_pos in (0..8).rev() {
            let bit = ((byte >> bit_pos) & 1) as usize;
            if bit == 0 {
                all_ones = false;
            }
            pending_bits += 1;
            let next = trie[node_idx].children[bit];
            if next == 0 {
                return Err("invalid HPACK Huffman code sequence".to_string());
            }
            node_idx = next;
            if let Some(sym) = trie[node_idx].symbol {
                if sym == 256 {
                    return Err("EOS symbol encountered inside HPACK Huffman string".to_string());
                }
                out.push(sym as u8);
                node_idx = 0;
                pending_bits = 0;
                all_ones = true;
            }
        }
    }

    if node_idx != 0 && (pending_bits > 7 || !all_ones) {
        return Err("invalid HPACK Huffman trailing padding".to_string());
    }

    Ok(out)
}

/// Encodes bytes using RFC 7541 Appendix B Huffman codes with EOS MSB padding.
pub fn hpack_huffman_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut acc: u64 = 0;
    let mut bits: u8 = 0;
    for &b in input {
        let (code, len) = HUFFMAN_TABLE[b as usize];
        acc = (acc << len) | (code as u64);
        bits += len;
        while bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits > 0 {
        let pad_bits = 8 - bits;
        let padded = ((acc << pad_bits) | ((1u64 << pad_bits) - 1)) & 0xff;
        out.push(padded as u8);
    }
    out
}

/// Self-contained RFC 7541 HPACK decoder (static table + dynamic table + Huffman).
pub struct HpackDecoder {
    dynamic_table: VecDeque<(String, String)>,
    max_table_size_limit: usize,
    max_size: usize,
    current_size: usize,
}

impl HpackDecoder {
    pub fn new(max_table_size_limit: usize) -> Self {
        Self {
            dynamic_table: VecDeque::new(),
            max_table_size_limit,
            max_size: max_table_size_limit,
            current_size: 0,
        }
    }

    fn lookup(&self, index: usize) -> Result<(&str, &str), String> {
        if index == 0 {
            return Err("HPACK index 0 is invalid".to_string());
        }
        if index <= HPACK_STATIC_TABLE.len() {
            Ok(HPACK_STATIC_TABLE[index - 1])
        } else {
            let dyn_idx = index - HPACK_STATIC_TABLE.len() - 1;
            self.dynamic_table
                .get(dyn_idx)
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .ok_or_else(|| format!("HPACK index out of bounds: {index}"))
        }
    }

    fn insert(&mut self, name: String, value: String) {
        let entry_size = name.len() + value.len() + 32;
        while self.current_size + entry_size > self.max_size {
            if let Some((old_n, old_v)) = self.dynamic_table.pop_back() {
                self.current_size -= old_n.len() + old_v.len() + 32;
            } else {
                break;
            }
        }
        if entry_size <= self.max_size {
            self.dynamic_table.push_front((name, value));
            self.current_size += entry_size;
        }
    }

    fn update_max_size(&mut self, new_size: usize) -> Result<(), String> {
        if new_size > self.max_table_size_limit {
            return Err(format!(
                "HPACK dynamic table size {new_size} exceeds limit {}",
                self.max_table_size_limit
            ));
        }
        self.max_size = new_size;
        while self.current_size > self.max_size {
            if let Some((old_n, old_v)) = self.dynamic_table.pop_back() {
                self.current_size -= old_n.len() + old_v.len() + 32;
            } else {
                break;
            }
        }
        Ok(())
    }

    pub fn decode(&mut self, block: &[u8]) -> Result<Vec<(String, String)>, String> {
        let mut pos = 0usize;
        let mut headers = Vec::new();
        let mut seen_header_field = false;

        while pos < block.len() {
            let first = block[pos];
            if first & 0x80 != 0 {
                // Indexed Header Field
                seen_header_field = true;
                let idx = decode_hpack_int(block, &mut pos, 7)?;
                let (name, value) = self.lookup(idx)?;
                headers.push((name.to_string(), value.to_string()));
            } else if first & 0xc0 == 0x40 {
                // Literal Header Field with Incremental Indexing
                seen_header_field = true;
                let idx = decode_hpack_int(block, &mut pos, 6)?;
                let name = if idx == 0 {
                    decode_hpack_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0.to_string()
                };
                let value = decode_hpack_string(block, &mut pos)?;
                self.insert(name.clone(), value.clone());
                headers.push((name, value));
            } else if first & 0xe0 == 0x20 {
                // Dynamic Table Size Update (RFC 7541 §4.2: must precede header fields)
                if seen_header_field {
                    return Err("dynamic table size update after header field".to_string());
                }
                let new_size = decode_hpack_int(block, &mut pos, 5)?;
                self.update_max_size(new_size)?;
            } else {
                // Literal Header Field without Indexing (0000xxxx) or Never Indexed (0001xxxx)
                seen_header_field = true;
                let idx = decode_hpack_int(block, &mut pos, 4)?;
                let name = if idx == 0 {
                    decode_hpack_string(block, &mut pos)?
                } else {
                    self.lookup(idx)?.0.to_string()
                };
                let value = decode_hpack_string(block, &mut pos)?;
                headers.push((name, value));
            }
        }

        Ok(headers)
    }
}

fn decode_hpack_int(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> Result<usize, String> {
    if *pos >= buf.len() {
        return Err("unexpected EOF in HPACK integer".to_string());
    }
    let mask = ((1u16 << prefix_bits) - 1) as u8;
    let first = buf[*pos] & mask;
    *pos += 1;
    if first < mask {
        return Ok(first as usize);
    }
    let mut val = mask as u64;
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() {
            return Err("unexpected EOF in HPACK multi-byte integer".to_string());
        }
        let b = buf[*pos];
        *pos += 1;
        if shift >= 56 {
            return Err("HPACK integer overflow".to_string());
        }
        val = val
            .checked_add(((b & 0x7f) as u64) << shift)
            .ok_or_else(|| "HPACK integer overflow".to_string())?;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    usize::try_from(val).map_err(|_| "HPACK integer exceeds usize".to_string())
}

fn decode_hpack_string(buf: &[u8], pos: &mut usize) -> Result<String, String> {
    if *pos >= buf.len() {
        return Err("unexpected EOF in HPACK string".to_string());
    }
    let is_huffman = (buf[*pos] & 0x80) != 0;
    let len = decode_hpack_int(buf, pos, 7)?;
    if *pos + len > buf.len() {
        return Err("HPACK string exceeds buffer".to_string());
    }
    let raw = &buf[*pos..*pos + len];
    *pos += len;
    let bytes = if is_huffman {
        hpack_huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    String::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 in HPACK header: {e}"))
}

/// Minimal HPACK encoder for reflector responses (and smoke tests).
pub struct HpackEncoder;

impl HpackEncoder {
    pub fn encode_literal_no_index(headers: &[(String, String)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, value) in headers {
            out.push(0x00); // Literal without indexing, new name
            encode_hpack_string(&mut out, name.as_bytes(), false);
            encode_hpack_string(&mut out, value.as_bytes(), false);
        }
        out
    }

    pub fn encode_int(out: &mut Vec<u8>, prefix_bits: u8, prefix_mask: u8, mut value: usize) {
        let max_prefix = (1usize << prefix_bits) - 1;
        if value < max_prefix {
            out.push(prefix_mask | (value as u8));
        } else {
            out.push(prefix_mask | (max_prefix as u8));
            value -= max_prefix;
            while value >= 128 {
                out.push(((value & 0x7f) as u8) | 0x80);
                value >>= 7;
            }
            out.push(value as u8);
        }
    }

    pub fn encode_string(out: &mut Vec<u8>, bytes: &[u8], huffman: bool) {
        encode_hpack_string(out, bytes, huffman);
    }
}

fn encode_hpack_string(out: &mut Vec<u8>, bytes: &[u8], huffman: bool) {
    if huffman {
        let encoded = hpack_huffman_encode(bytes);
        HpackEncoder::encode_int(out, 7, 0x80, encoded.len());
        out.extend_from_slice(&encoded);
    } else {
        HpackEncoder::encode_int(out, 7, 0x00, bytes.len());
        out.extend_from_slice(bytes);
    }
}
