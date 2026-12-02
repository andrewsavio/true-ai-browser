mod common;

use std::collections::HashMap;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use boring::ssl::SslVersion;
use boring::x509::X509;
use flate2::read::{DeflateDecoder, GzDecoder};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use true_ai_browser::config::DecompressionConfig;
use true_ai_browser::persona::{OperatingSystem, Persona};

use common::{
    ChallengeRule, ConnectProxyConfig, ConnectProxyFault, FaultInjectionConfig, HpackDecoder,
    HpackEncoder, MockChallengeServer, MockCompressionServer, MockConnectProxy, MockHttp1Server,
    MockRedirectServer, MockReflectorConfig, MockReflectorRule, MockRuleAction, MockRuleMatcher,
    MockSocks5Proxy, MockTlsH2Reflector, ProxyAuthMode, Socks5AuthMode, TEST_PKI_SANS, TempDir,
    TestPki, gate_e_reference, hpack_huffman_decode, hpack_huffman_encode, ja4t_captures,
    win11_chrome_159_golden,
};

// ---------------------------------------------------------------------------
// Test Helpers (Raw H2 & HTTP/1.1 Wire Clients)
// ---------------------------------------------------------------------------

const H2_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

async fn send_h2_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    ftype: u8,
    flags: u8,
    stream_id: u32,
    payload: &[u8],
) -> io::Result<()> {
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

async fn read_h2_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> io::Result<(u8, u8, u32, Vec<u8>)> {
    let mut hdr = [0u8; 9];
    stream.read_exact(&mut hdr).await?;
    let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
    let ftype = hdr[3];
    let flags = hdr[4];
    let stream_id = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload).await?;
    }
    Ok((ftype, flags, stream_id, payload))
}

fn b64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let t = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((t >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((t >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((t >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(t & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

struct Http1RawResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn send_connect_request<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    raw_req: &[u8],
) -> io::Result<u16> {
    stream.write_all(raw_req).await?;
    stream.flush().await?;

    let mut head_buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = stream.read(&mut b).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before CONNECT response headers",
            ));
        }
        head_buf.push(b[0]);
        if head_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head_buf[..head_buf.len() - 4]);
    let status_line = head_str.lines().next().unwrap_or("");
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad CONNECT status line"))
}

async fn send_http1_request<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    raw_req: &[u8],
) -> io::Result<Http1RawResponse> {
    stream.write_all(raw_req).await?;
    stream.flush().await?;

    let mut head_buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = stream.read(&mut b).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before HTTP/1.1 response headers",
            ));
        }
        head_buf.push(b[0]);
        if head_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let head_str = String::from_utf8_lossy(&head_buf[..head_buf.len() - 4]).into_owned();
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad status line"))?;

    let mut headers = Vec::new();
    let mut content_len: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let trimmed = v.trim().to_string();
            if k.eq_ignore_ascii_case("content-length") {
                content_len = trimmed.parse::<usize>().ok();
            }
            if k.eq_ignore_ascii_case("transfer-encoding")
                && trimmed.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
            headers.push((k.trim().to_string(), trimmed));
        }
    }

    let body = if chunked {
        read_chunked_http1_body(stream).await?
    } else if let Some(len) = content_len {
        let mut buf = vec![0u8; len];
        if len > 0 {
            stream.read_exact(&mut buf).await?;
        }
        buf
    } else {
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await?;
        buf
    };

    Ok(Http1RawResponse {
        status,
        headers,
        body,
    })
}

async fn read_chunked_http1_body<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = read_line_crlf(stream).await?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(hex, 16)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if len == 0 {
            let _ = read_line_crlf(stream).await?;
            break;
        }
        let mut chunk = vec![0u8; len];
        stream.read_exact(&mut chunk).await?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        stream.read_exact(&mut crlf).await?;
    }
    Ok(out)
}

async fn read_line_crlf<S: AsyncRead + Unpin>(stream: &mut S) -> io::Result<String> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = stream.read(&mut b).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF reading line",
            ));
        }
        buf.push(b[0]);
        if buf.ends_with(b"\r\n") {
            buf.truncate(buf.len() - 2);
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
    }
}

// ---------------------------------------------------------------------------
// PKI & MockTlsH2Reflector Smoke Tests (Explorer 1 Blueprint)
// ---------------------------------------------------------------------------

#[test]
fn smoke_test_pki_generates_required_sans_and_tls_config() {
    let temp_path;
    {
        let pki = TestPki::new();
        temp_path = pki.temp_dir_path().to_path_buf();
        assert!(!pki.ca_cert_pem().is_empty());
        assert!(!pki.ca_cert_der().is_empty());
        assert!(!pki.leaf_cert_pem().is_empty());
        assert!(!pki.leaf_key_pem().is_empty());
        assert!(pki.ca_cert_path().exists());
        assert!(pki.leaf_cert_path().exists());
        assert!(pki.leaf_key_path().exists());

        let leaf = X509::from_pem(pki.leaf_cert_pem()).expect("parse leaf X509");
        let san_stack = leaf.subject_alt_names().expect("leaf SANs present");
        let mut dns_names = Vec::new();
        let mut has_127_0_0_1 = false;
        for name in &san_stack {
            if let Some(dns) = name.dnsname() {
                dns_names.push(dns.to_string());
            }
            if let Some(ip) = name.ipaddress()
                && ip == [127, 0, 0, 1]
            {
                has_127_0_0_1 = true;
            }
        }

        for expected in TEST_PKI_SANS {
            if expected == "127.0.0.1" {
                assert!(has_127_0_0_1, "missing IP SAN 127.0.0.1");
                assert!(leaf.check_ip_asc("127.0.0.1").unwrap());
            } else {
                assert!(
                    dns_names.iter().any(|d| d == expected),
                    "missing DNS SAN {expected} in {dns_names:?}"
                );
                assert!(leaf.check_host(expected).unwrap());
            }
        }

        let tls_cfg = pki.tls_config_trusting_test_ca();
        assert!(tls_cfg.verify_certificates);
        assert_eq!(
            tls_cfg.custom_root_ca_pem.as_deref(),
            Some(pki.ca_cert_pem())
        );
    }

    assert!(
        !temp_path.exists(),
        "TestPki RAII TempDir should be removed on Drop: {temp_path:?}"
    );
}

#[tokio::test]
async fn smoke_reflector_tls13_x25519mlkem768_h2_akamai_and_hpack_huffman() {
    // Verify RFC 7541 Appendix C Huffman vectors + strict EOS / padding errors
    let encoded_host = hpack_huffman_encode(b"www.example.com");
    assert_eq!(
        encoded_host,
        vec![0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff]
    );
    assert_eq!(
        hpack_huffman_decode(&encoded_host).unwrap(),
        b"www.example.com"
    );
    assert_eq!(
        hpack_huffman_decode(&[0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf]).unwrap(),
        b"no-cache"
    );
    assert!(
        hpack_huffman_decode(&[0xff, 0xff, 0xff, 0xff]).is_err(),
        "EOS symbol in Huffman string must be rejected"
    );
    assert!(
        hpack_huffman_decode(&[0xf1, 0xe3, 0x00]).is_err(),
        "non-EOS padding must be rejected"
    );

    let pki = TestPki::new();
    let cfg = MockReflectorConfig {
        fault: FaultInjectionConfig {
            chunked_read_size: Some(64), // force multi-segment >1460B ClientHello reassembly
            ..FaultInjectionConfig::default()
        },
        ..MockReflectorConfig::default()
    };
    let reflector = MockTlsH2Reflector::start(&pki, cfg)
        .await
        .expect("start reflector");

    let mut conn_builder = pki.boring_client_connector_builder().unwrap();
    conn_builder
        .set_curves_list("X25519MLKEM768:X25519:P-256")
        .unwrap();
    conn_builder.set_alpn_protos(b"\x02h2\x08http/1.1").unwrap();
    let connector = conn_builder.build();
    let conf = connector.configure().unwrap();

    let tcp = TcpStream::connect(reflector.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "origin-a.test", tcp)
        .await
        .expect("TLS 1.3 handshake with PQ group");

    assert_eq!(tls.ssl().selected_alpn_protocol(), Some(b"h2".as_slice()));
    assert_eq!(tls.ssl().curve(), Some(0x11ec));
    assert_eq!(tls.ssl().curve_name(), Some("X25519MLKEM768"));

    // Send 24-byte H2 preface + Chrome SETTINGS + stream-0 WINDOW_UPDATE
    tls.write_all(H2_PREFACE).await.unwrap();

    let mut settings_payload = Vec::new();
    for (id, val) in [(1u16, 65536u32), (2, 0), (4, 6291456), (6, 262144)] {
        settings_payload.extend_from_slice(&id.to_be_bytes());
        settings_payload.extend_from_slice(&val.to_be_bytes());
    }
    send_h2_frame(&mut tls, 0x04, 0x00, 0, &settings_payload)
        .await
        .unwrap();

    let wu = 15_663_105u32.to_be_bytes();
    send_h2_frame(&mut tls, 0x08, 0x00, 0, &wu).await.unwrap();

    // Build HPACK block using:
    // - Static indexed (:scheme https = index 7)
    // - Literal with incremental indexing + Huffman (:method POST, :authority origin-a.test, :path /reflect)
    // - Dynamic indexed reference on a second header or custom header
    let mut hdr_block = Vec::new();
    // :method = POST (static index 3)
    HpackEncoder::encode_int(&mut hdr_block, 7, 0x80, 3);
    // :authority = origin-a.test (literal incremental index, name idx 1, Huffman value)
    HpackEncoder::encode_int(&mut hdr_block, 6, 0x40, 1);
    HpackEncoder::encode_string(&mut hdr_block, b"origin-a.test", true);
    // :scheme = https (static index 7)
    HpackEncoder::encode_int(&mut hdr_block, 7, 0x80, 7);
    // :path = /reflect (literal incremental index, name idx 4, Huffman value)
    HpackEncoder::encode_int(&mut hdr_block, 6, 0x40, 4);
    HpackEncoder::encode_string(&mut hdr_block, b"/reflect", true);
    // sec-ch-ua (literal incremental index, new Huffman name + Huffman value)
    hdr_block.push(0x40);
    HpackEncoder::encode_string(&mut hdr_block, b"sec-ch-ua", true);
    HpackEncoder::encode_string(
        &mut hdr_block,
        b"\"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\"",
        true,
    );
    // user-agent (static name index 58, Huffman value)
    HpackEncoder::encode_int(&mut hdr_block, 4, 0x00, 58);
    HpackEncoder::encode_string(&mut hdr_block, b"Mozilla/5.0 Chrome/159", true);
    // x-custom-repeat (incremental index then indexed back-reference!)
    hdr_block.push(0x40);
    HpackEncoder::encode_string(&mut hdr_block, b"x-custom", true);
    HpackEncoder::encode_string(&mut hdr_block, b"alpha", true);

    send_h2_frame(&mut tls, 0x01, 0x04, 1, &hdr_block)
        .await
        .unwrap(); // END_HEADERS, not END_STREAM
    send_h2_frame(&mut tls, 0x00, 0x01, 1, b"hello-h2")
        .await
        .unwrap(); // DATA + END_STREAM
    tls.flush().await.unwrap();

    // Read server SETTINGS, SETTINGS ACK, and response HEADERS + DATA
    let mut resp_decoder = HpackDecoder::new(4096);
    let mut resp_status = String::new();
    let mut resp_body = Vec::new();
    loop {
        let (ftype, flags, sid, payload) = read_h2_frame(&mut tls).await.unwrap();
        match ftype {
            0x04 => {
                if flags & 0x01 == 0 {
                    send_h2_frame(&mut tls, 0x04, 0x01, 0, &[]).await.unwrap();
                    tls.flush().await.unwrap();
                }
            }
            0x01 if sid == 1 => {
                let decoded = resp_decoder.decode(&payload).unwrap();
                for (k, v) in decoded {
                    if k == ":status" {
                        resp_status = v;
                    }
                }
                if flags & 0x01 != 0 {
                    break;
                }
            }
            0x00 if sid == 1 => {
                resp_body.extend_from_slice(&payload);
                if flags & 0x01 != 0 {
                    break;
                }
            }
            _ => {}
        }
    }

    assert_eq!(resp_status, "200");
    let json: serde_json::Value = serde_json::from_slice(&resp_body).unwrap();
    assert_eq!(
        json["akamai_h2"],
        "1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p"
    );
    assert_eq!(json["body_len"], 8);

    let captures = reflector.captures();
    assert_eq!(captures.len(), 1);
    let cap = &captures[0];
    assert!(
        cap.tcp_read_chunks.len() > 1,
        "expected multi-segment reassembly with chunked_read_size=64, got {:?}",
        cap.tcp_read_chunks
    );
    let ch = cap.client_hello.as_ref().expect("captured ClientHello");
    assert!(ch.raw_bytes.len() > 1460, "PQ ClientHello should exceed 1460B");
    assert!(ch.supported_groups.contains(&0x11ec));
    assert!(ch.key_shares.iter().any(|(g, len)| *g == 0x11ec && *len == 1216));
    assert_eq!(ch.sni.as_deref(), Some("origin-a.test"));
    assert_eq!(ch.alpn_list, vec!["h2".to_string(), "http/1.1".to_string()]);
    assert_eq!(cap.negotiated_group_id, Some(0x11ec));
    assert_eq!(cap.negotiated_alpn.as_deref(), Some("h2"));
    assert!(cap.h2_preface_valid);
    assert_eq!(
        cap.h2_settings,
        vec![(1, 65536), (2, 0), (4, 6291456), (6, 262144)]
    );
    assert_eq!(cap.h2_window_update, Some(15_663_105));
    assert_eq!(cap.h2_priority_frames, 0);
    assert_eq!(cap.h2_requests.len(), 1);
    let req = &cap.h2_requests[0];
    assert_eq!(
        req.akamai_h2,
        "1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p"
    );
    assert_eq!(req.body, b"hello-h2");
    assert_eq!(
        req.pseudo_headers_order
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>(),
        vec![":method", ":authority", ":scheme", ":path"]
    );
    assert_eq!(req.regular_headers_order[0].0, "sec-ch-ua");
    assert_eq!(req.regular_headers_order[1].0, "user-agent");
    assert_eq!(
        req.regular_headers_order[2],
        ("x-custom".to_string(), "alpha".to_string())
    );
}

#[tokio::test]
async fn smoke_reflector_hrr_fallback_and_tls11_cap() {
    let pki = TestPki::new();

    // 1. HRR fallback: server supports only P-256 while client sends X25519MLKEM768:X25519:P-256
    let hrr_cfg = MockReflectorConfig {
        supported_groups: "P-256".to_string(),
        ..MockReflectorConfig::default()
    };
    let hrr_reflector = MockTlsH2Reflector::start(&pki, hrr_cfg).await.unwrap();

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_curves_list("X25519MLKEM768:X25519:P-256").unwrap();
    cb.set_alpn_protos(b"\x02h2").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(hrr_reflector.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "origin-a.test", tcp)
        .await
        .expect("HRR fallback to P-256 succeeds");
    assert_eq!(tls.ssl().curve_name(), Some("P-256"));
    let _ = tls.shutdown().await;
    drop(tls);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let caps = hrr_reflector.captures();
    assert_eq!(caps.len(), 1);
    assert!(caps[0].used_hello_retry_request);
    assert_eq!(caps[0].negotiated_group_name.as_deref(), Some("P-256"));

    // 2. TLS 1.1 cap: server forces max TLS 1.1, TLS 1.3-only client must fail cleanly
    let tls11_cfg = MockReflectorConfig {
        max_proto_version: Some(SslVersion::TLS1_1),
        ..MockReflectorConfig::default()
    };
    let tls11_reflector = MockTlsH2Reflector::start(&pki, tls11_cfg).await.unwrap();

    let mut cb2 = pki.boring_client_connector_builder().unwrap();
    cb2.set_min_proto_version(Some(SslVersion::TLS1_3))
        .unwrap();
    let conf2 = cb2.build().configure().unwrap();
    let tcp2 = TcpStream::connect(tls11_reflector.addr()).await.unwrap();
    let res = tokio_boring::connect(conf2, "origin-a.test", tcp2).await;
    assert!(res.is_err(), "TLS 1.3 client must reject TLS 1.1 server");
    tokio::time::sleep(Duration::from_millis(20)).await;

    let caps2 = tls11_reflector.captures();
    assert_eq!(caps2.len(), 1);
    assert!(caps2[0].error.is_some());
}

#[tokio::test]
async fn smoke_reflector_fault_injection_rst_stall_and_non_tls_garbage() {
    let pki = TestPki::new();

    // 1. RST on large ClientHello (>1460 bytes)
    let rst_cfg = MockReflectorConfig {
        fault: FaultInjectionConfig {
            drop_on_large_client_hello_bytes: Some(1460),
            ..FaultInjectionConfig::default()
        },
        ..MockReflectorConfig::default()
    };
    let rst_reflector = MockTlsH2Reflector::start(&pki, rst_cfg).await.unwrap();

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_curves_list("X25519MLKEM768:X25519").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(rst_reflector.addr()).await.unwrap();
    let res = tokio_boring::connect(conf, "origin-a.test", tcp).await;
    assert!(res.is_err(), "RST on large ClientHello must fail handshake");
    tokio::time::sleep(Duration::from_millis(30)).await;
    let caps = rst_reflector.captures();
    assert_eq!(caps.len(), 1);
    assert_eq!(
        caps[0].fault_triggered.as_deref(),
        Some("drop_on_large_client_hello_rst")
    );

    // 2. Stall after 100 bytes
    let stall_cfg = MockReflectorConfig {
        fault: FaultInjectionConfig {
            stall_after_bytes: Some(100),
            stall_duration: Duration::from_secs(2),
            ..FaultInjectionConfig::default()
        },
        ..MockReflectorConfig::default()
    };
    let stall_reflector = MockTlsH2Reflector::start(&pki, stall_cfg).await.unwrap();
    let mut cb2 = pki.boring_client_connector_builder().unwrap();
    cb2.set_curves_list("X25519MLKEM768:X25519").unwrap();
    let conf2 = cb2.build().configure().unwrap();
    let tcp2 = TcpStream::connect(stall_reflector.addr()).await.unwrap();
    let timed = tokio::time::timeout(
        Duration::from_millis(150),
        tokio_boring::connect(conf2, "origin-a.test", tcp2),
    )
    .await;
    assert!(timed.is_err(), "stalled handshake must time out");
    let stall_caps = stall_reflector.captures();
    assert_eq!(stall_caps.len(), 1);
    assert_eq!(
        stall_caps[0].fault_triggered.as_deref(),
        Some("stall_after_bytes")
    );

    // 3. Non-TLS garbage bytes handled cleanly without crashing accept loop
    let normal_reflector = MockTlsH2Reflector::start_default(&pki).await.unwrap();
    let mut garbage_sock = TcpStream::connect(normal_reflector.addr()).await.unwrap();
    garbage_sock
        .write_all(b"GET / HTTP/1.1\r\nHost: bad\r\n\r\n")
        .await
        .unwrap();
    garbage_sock.flush().await.unwrap();
    drop(garbage_sock);
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Subsequent valid TLS connection still succeeds
    let cb3 = pki.boring_client_connector_builder().unwrap();
    let conf3 = cb3.build().configure().unwrap();
    let tcp3 = TcpStream::connect(normal_reflector.addr()).await.unwrap();
    let mut tls3 = tokio_boring::connect(conf3, "localhost", tcp3)
        .await
        .expect("reflector stays healthy after non-TLS garbage");
    let _ = tls3.shutdown().await;
    drop(tls3);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let norm_caps = normal_reflector.captures();
    assert_eq!(norm_caps.len(), 2);
    assert!(norm_caps[0].error.is_some());
    assert!(
        norm_caps[0]
            .raw_preface_bytes
            .starts_with(b"GET / HTTP/1.1")
    );
    assert!(norm_caps[1].client_hello.is_some());
    assert!(norm_caps[1].error.is_none());
}

#[tokio::test]
async fn smoke_reflector_scripted_rules_ping_rst_stream_goaway() {
    let pki = TestPki::new();
    let cfg = MockReflectorConfig {
        rules: vec![
            MockReflectorRule {
                matcher: MockRuleMatcher {
                    path_exact: Some("/ping".to_string()),
                    ..MockRuleMatcher::default()
                },
                action: MockRuleAction::SendPingThenRespond {
                    opaque_data: *b"PINGTEST",
                    status: 200,
                    headers: vec![("x-ping".to_string(), "yes".to_string())],
                    body: b"pong".to_vec(),
                },
            },
            MockReflectorRule {
                matcher: MockRuleMatcher {
                    path_exact: Some("/cancel".to_string()),
                    ..MockRuleMatcher::default()
                },
                action: MockRuleAction::RstStream { error_code: 0x8 },
            },
            MockReflectorRule {
                matcher: MockRuleMatcher {
                    path_exact: Some("/drain".to_string()),
                    ..MockRuleMatcher::default()
                },
                action: MockRuleAction::GoAway {
                    last_stream_id: 3,
                    error_code: 0x0,
                    debug_data: b"draining".to_vec(),
                },
            },
        ],
        ..MockReflectorConfig::default()
    };

    let reflector = MockTlsH2Reflector::start(&pki, cfg).await.unwrap();
    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_alpn_protos(b"\x02h2").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(reflector.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "localhost", tcp).await.unwrap();

    tls.write_all(H2_PREFACE).await.unwrap();
    send_h2_frame(&mut tls, 0x04, 0x00, 0, &[]).await.unwrap();

    let encode_req = |path: &str| {
        HpackEncoder::encode_literal_no_index(&[
            (":method".to_string(), "GET".to_string()),
            (":authority".to_string(), "localhost".to_string()),
            (":scheme".to_string(), "https".to_string()),
            (":path".to_string(), path.to_string()),
        ])
    };

    // Stream 1: /ping -> server sends PING + 200 "pong"
    send_h2_frame(&mut tls, 0x01, 0x05, 1, &encode_req("/ping"))
        .await
        .unwrap();
    tls.flush().await.unwrap();

    let mut saw_ping = false;
    let mut saw_pong_body = Vec::new();
    loop {
        let (ftype, flags, sid, payload) = read_h2_frame(&mut tls).await.unwrap();
        match ftype {
            0x06 if flags & 0x01 == 0 => {
                assert_eq!(&payload, b"PINGTEST");
                saw_ping = true;
                send_h2_frame(&mut tls, 0x06, 0x01, 0, &payload)
                    .await
                    .unwrap();
                tls.flush().await.unwrap();
            }
            0x00 if sid == 1 => {
                saw_pong_body.extend_from_slice(&payload);
                if flags & 0x01 != 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(saw_ping);
    assert_eq!(saw_pong_body, b"pong");

    // Stream 3: /cancel -> server sends RST_STREAM(0x8)
    send_h2_frame(&mut tls, 0x01, 0x05, 3, &encode_req("/cancel"))
        .await
        .unwrap();
    tls.flush().await.unwrap();
    loop {
        let (ftype, _flags, sid, payload) = read_h2_frame(&mut tls).await.unwrap();
        if ftype == 0x03 && sid == 3 {
            assert_eq!(u32::from_be_bytes(payload.try_into().unwrap()), 0x8);
            break;
        }
    }

    // Stream 5: /drain -> server sends GOAWAY(last_stream_id=3, error=0, "draining")
    send_h2_frame(&mut tls, 0x01, 0x05, 5, &encode_req("/drain"))
        .await
        .unwrap();
    tls.flush().await.unwrap();
    loop {
        let (ftype, _flags, sid, payload) = read_h2_frame(&mut tls).await.unwrap();
        if ftype == 0x07 && sid == 0 {
            let last_sid = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
            let err_code = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            assert_eq!(last_sid, 3);
            assert_eq!(err_code, 0);
            assert_eq!(&payload[8..], b"draining");
            break;
        }
    }

    tokio::time::sleep(Duration::from_millis(30)).await;
    let caps = reflector.captures();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0].h2_ping_acks_received, 1);
    assert_eq!(caps[0].h2_requests.len(), 3);
}

// ---------------------------------------------------------------------------
// Proxy, Origin Server & Fixture Smoke Tests (Explorer 2 Blueprint)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn smoke_connect_proxy_plain_and_tls_transparent_forwarding() {
    let pki = TestPki::new();
    let origin = MockHttp1Server::spawn_tls(&pki).await;

    // 1. Plain CONNECT proxy with Basic auth + domain override
    let mut overrides = HashMap::new();
    overrides.insert("app.mock".to_string(), origin.addr());
    let proxy = MockConnectProxy::spawn_with_config(
        ConnectProxyConfig {
            use_tls: false,
            auth: ProxyAuthMode::Basic {
                username: "alice".to_string(),
                password: "secret".to_string(),
            },
            fault: ConnectProxyFault::None,
            domain_overrides: overrides,
        },
        None,
    )
    .await;

    // Missing auth -> 407
    let mut tcp_bad = TcpStream::connect(proxy.addr()).await.unwrap();
    let status_407 = send_connect_request(
        &mut tcp_bad,
        format!("CONNECT app.mock:{} HTTP/1.1\r\nHost: app.mock\r\n\r\n", origin.addr().port())
            .as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(status_407, 407);

    // Valid auth -> 200 -> inner TLS handshake directly with origin
    let mut tcp_ok = TcpStream::connect(proxy.addr()).await.unwrap();
    let creds = b64_encode(b"alice:secret");
    let connect_req = format!(
        "CONNECT app.mock:{} HTTP/1.1\r\nHost: app.mock\r\nProxy-Authorization: Basic {creds}\r\n\r\n",
        origin.addr().port()
    );
    let status_200 = send_connect_request(&mut tcp_ok, connect_req.as_bytes())
        .await
        .unwrap();
    assert_eq!(status_200, 200);

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_alpn_protos(b"\x08http/1.1").unwrap();
    let conf = cb.build().configure().unwrap();
    let mut inner_tls = tokio_boring::connect(conf, "app.mock", tcp_ok)
        .await
        .expect("inner TLS over plain CONNECT tunnel");
    let http_resp = send_http1_request(
        &mut inner_tls,
        b"GET /hello HTTP/1.1\r\nHost: app.mock\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(http_resp.status, 200);
    assert_eq!(http_resp.body, b"ok");
    drop(inner_tls);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let stats = proxy.stats();
    assert_eq!(stats.auth_challenges_407, 1);
    assert_eq!(stats.tunnels_established, 1);
    assert!(stats.bytes_client_to_upstream > 0);
    assert!(stats.bytes_upstream_to_client > 0);

    // 2. TLS CONNECT proxy (https:// proxy)
    let tls_proxy = MockConnectProxy::spawn_tls(&pki, ProxyAuthMode::None).await;
    assert!(tls_proxy.proxy_url().starts_with("https://"));
    let p_tcp = TcpStream::connect(tls_proxy.addr()).await.unwrap();
    let p_conf = pki
        .boring_client_connector_builder()
        .unwrap()
        .build()
        .configure()
        .unwrap();
    let mut p_tls = tokio_boring::connect(p_conf, "proxy.test", p_tcp)
        .await
        .expect("outer TLS to MockConnectProxy");
    let c2_req = format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", origin.addr().port());
    let c2_status = send_connect_request(&mut p_tls, c2_req.as_bytes())
        .await
        .unwrap();
    assert_eq!(c2_status, 200);

    let inner_conf = pki
        .boring_client_connector_builder()
        .unwrap()
        .build()
        .configure()
        .unwrap();
    let mut inner_tls2 = tokio_boring::connect(inner_conf, "origin-a.test", p_tls)
        .await
        .expect("nested inner TLS inside TLS CONNECT proxy");
    let r2 = send_http1_request(
        &mut inner_tls2,
        b"GET /nested HTTP/1.1\r\nHost: origin-a.test\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(r2.status, 200);
    assert_eq!(tls_proxy.stats().tunnels_established, 1);
}

#[tokio::test]
async fn smoke_connect_proxy_fault_injection() {
    let origin = MockHttp1Server::spawn_plain().await;
    let proxy = MockConnectProxy::spawn_plain(ProxyAuthMode::None).await;
    let connect_line = format!("CONNECT 127.0.0.1:{} HTTP/1.1\r\n\r\n", origin.addr().port());

    proxy.set_fault(ConnectProxyFault::Force407);
    let mut s1 = TcpStream::connect(proxy.addr()).await.unwrap();
    assert_eq!(
        send_connect_request(&mut s1, connect_line.as_bytes())
            .await
            .unwrap(),
        407
    );

    proxy.set_fault(ConnectProxyFault::Force502);
    let mut s2 = TcpStream::connect(proxy.addr()).await.unwrap();
    assert_eq!(
        send_connect_request(&mut s2, connect_line.as_bytes())
            .await
            .unwrap(),
        502
    );

    proxy.set_fault(ConnectProxyFault::StallBefore200(Duration::from_secs(2)));
    let mut s3 = TcpStream::connect(proxy.addr()).await.unwrap();
    let timed = tokio::time::timeout(
        Duration::from_millis(120),
        send_connect_request(&mut s3, connect_line.as_bytes()),
    )
    .await;
    assert!(timed.is_err(), "StallBefore200 must trigger timeout");

    proxy.set_fault(ConnectProxyFault::DropAfterConnect);
    let mut s4 = TcpStream::connect(proxy.addr()).await.unwrap();
    let s4_status = send_connect_request(&mut s4, connect_line.as_bytes())
        .await
        .unwrap();
    assert_eq!(s4_status, 200);
    let mut buf = [0u8; 16];
    let eof_read = s4.read(&mut buf).await;
    assert!(matches!(eof_read, Ok(0) | Err(_)));
}

#[tokio::test]
async fn smoke_socks5_proxy_auth_and_atyp_variants() {
    let pki = TestPki::new();
    let origin = MockHttp1Server::spawn_tls(&pki).await;

    // 1. NoAuth + ATYP 0x03 domain override
    let s5_noauth = MockSocks5Proxy::spawn(Socks5AuthMode::NoAuth).await;
    s5_noauth.add_domain_override("origin-b.test", origin.addr());
    {
        let mut s = TcpStream::connect(s5_noauth.addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut choice = [0u8; 2];
        s.read_exact(&mut choice).await.unwrap();
        assert_eq!(choice, [0x05, 0x00]);

        let dom = b"origin-b.test";
        let mut req = vec![0x05, 0x01, 0x00, 0x03, dom.len() as u8];
        req.extend_from_slice(dom);
        req.extend_from_slice(&origin.addr().port().to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0x00);

        let conf = pki
            .boring_client_connector_builder()
            .unwrap()
            .build()
            .configure()
            .unwrap();
        let mut tls = tokio_boring::connect(conf, "origin-b.test", s)
            .await
            .expect("TLS over SOCKS5 ATYP 0x03");
        let resp = send_http1_request(
            &mut tls,
            b"GET /s5 HTTP/1.1\r\nHost: origin-b.test\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 200);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    let st_noauth = s5_noauth.stats();
    assert_eq!(st_noauth.auth_methods_negotiated, vec![0x00]);
    assert_eq!(st_noauth.atyp_seen, vec![0x03]);
    assert_eq!(st_noauth.domains_seen, vec!["origin-b.test".to_string()]);
    assert_eq!(st_noauth.tunnels_established, 1);

    // 2. UserPass RFC 1929 (bad password + valid password) + ATYP 0x01 IPv4
    let plain_origin = MockHttp1Server::spawn_plain().await;
    let s5_auth = MockSocks5Proxy::spawn(Socks5AuthMode::UserPass {
        username: "u1".to_string(),
        password: "p1".to_string(),
    })
    .await;

    // Bad password -> [0x01, 0x01]
    {
        let mut s = TcpStream::connect(s5_auth.addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
        let mut c = [0u8; 2];
        s.read_exact(&mut c).await.unwrap();
        assert_eq!(c, [0x05, 0x02]);
        s.write_all(&[0x01, 2, b'u', b'1', 3, b'b', b'a', b'd'])
            .await
            .unwrap();
        let mut auth_rep = [0u8; 2];
        s.read_exact(&mut auth_rep).await.unwrap();
        assert_eq!(auth_rep, [0x01, 0x01]);
    }

    // Valid password + ATYP 0x01 IPv4
    {
        let mut s = TcpStream::connect(s5_auth.addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x02]).await.unwrap();
        let mut c = [0u8; 2];
        s.read_exact(&mut c).await.unwrap();
        assert_eq!(c, [0x05, 0x02]);
        s.write_all(&[0x01, 2, b'u', b'1', 2, b'p', b'1'])
            .await
            .unwrap();
        let mut auth_rep = [0u8; 2];
        s.read_exact(&mut auth_rep).await.unwrap();
        assert_eq!(auth_rep, [0x01, 0x00]);

        let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        req.extend_from_slice(&plain_origin.addr().port().to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0x00);

        let resp = send_http1_request(
            &mut s,
            b"GET /v4 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 200);
    }

    // 3. RejectAll -> 0x05 0xff
    let s5_rej = MockSocks5Proxy::spawn(Socks5AuthMode::RejectAll).await;
    {
        let mut s = TcpStream::connect(s5_rej.addr()).await.unwrap();
        s.write_all(&[0x05, 0x02, 0x00, 0x02]).await.unwrap();
        let mut c = [0u8; 2];
        s.read_exact(&mut c).await.unwrap();
        assert_eq!(c, [0x05, 0xff]);
    }

    // 4. ATYP 0x04 IPv6 ([::1])
    if let Ok(v6_listener) = TcpListener::bind("[::1]:0").await {
        let v6_addr: SocketAddr = v6_listener.local_addr().unwrap();
        let accept_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = v6_listener.accept().await {
                let mut buf = [0u8; 64];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nv6")
                    .await;
            }
        });
        let mut s = TcpStream::connect(s5_noauth.addr()).await.unwrap();
        s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut c = [0u8; 2];
        s.read_exact(&mut c).await.unwrap();
        let mut req = vec![0x05, 0x01, 0x00, 0x04];
        req.extend_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        req.extend_from_slice(&v6_addr.port().to_be_bytes());
        s.write_all(&req).await.unwrap();
        let mut rep_hdr = [0u8; 4];
        s.read_exact(&mut rep_hdr).await.unwrap();
        assert_eq!(rep_hdr[0], 0x05);
        assert_eq!(rep_hdr[1], 0x00);
        assert_eq!(rep_hdr[3], 0x04);
        let mut rep_addr = [0u8; 18];
        s.read_exact(&mut rep_addr).await.unwrap();
        let resp = send_http1_request(&mut s, b"GET / HTTP/1.1\r\nHost: [::1]\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(resp.body, b"v6");
        let _ = accept_task.await;
        assert!(s5_noauth.stats().atyp_seen.contains(&0x04));
    }
}

#[tokio::test]
async fn smoke_http1_server_exact_header_casing_order_and_tls_alpn() {
    let pki = TestPki::new();
    let srv = MockHttp1Server::spawn_tls(&pki).await;
    srv.set_route_response(
        "/custom",
        201,
        vec![("X-Srv".to_string(), "mock".to_string())],
        b"created".to_vec(),
    );

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_alpn_protos(b"\x08http/1.1").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(srv.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "localhost", tcp).await.unwrap();
    assert_eq!(
        tls.ssl().selected_alpn_protocol(),
        Some(b"http/1.1".as_slice())
    );

    let raw = b"POST /custom?a=1 HTTP/1.1\r\n\
        X-First-Header: FirstVal\r\n\
        User-Agent: CustomAgent/1.0\r\n\
        Accept: application/json\r\n\
        Cookie: sid=1; mode=test\r\n\
        Content-Length: 4\r\n\
        Connection: close\r\n\r\nbody";
    let resp = send_http1_request(&mut tls, raw).await.unwrap();
    assert_eq!(resp.status, 201);
    assert_eq!(resp.body, b"created");

    let caps = srv.captures();
    assert_eq!(caps.len(), 1);
    let c = &caps[0];
    assert_eq!(c.raw_request_line, "POST /custom?a=1 HTTP/1.1");
    assert_eq!(
        c.raw_headers,
        vec![
            ("X-First-Header".to_string(), "FirstVal".to_string()),
            ("User-Agent".to_string(), "CustomAgent/1.0".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
            ("Cookie".to_string(), "sid=1; mode=test".to_string()),
            ("Content-Length".to_string(), "4".to_string()),
            ("Connection".to_string(), "close".to_string()),
        ]
    );
    assert_eq!(
        c.cookies,
        vec![
            ("sid".to_string(), "1".to_string()),
            ("mode".to_string(), "test".to_string()),
        ]
    );
    assert_eq!(c.body, b"body");
}

#[tokio::test]
async fn smoke_redirect_server_all_statuses_and_chains() {
    let pki = TestPki::new();
    let srv = MockRedirectServer::spawn_tls(&pki).await;
    srv.set_cross_origin_target("https://origin-b.test/final");

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_alpn_protos(b"\x08http/1.1").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(srv.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "localhost", tcp).await.unwrap();

    for (path, expected_status, expected_loc) in [
        ("/301", 301u16, "/echo"),
        ("/302", 302, "/echo"),
        ("/303", 303, "/echo"),
        ("/307", 307, "/echo"),
        ("/308", 308, "/echo"),
        ("/rel", 302, "../target/step2?from=rel"),
        ("/chain/3", 302, "/chain/2"),
        ("/chain/1", 302, "/echo"),
        ("/loop", 302, "/loop-b"),
        ("/loop-b", 302, "/loop"),
        ("/cross-origin", 302, "https://origin-b.test/final"),
        (
            "/cross-origin?target=https%3A%2F%2Forigin-b.test%2Fstep%3Fa%3D1%26b%3Dhello+world",
            302,
            "https://origin-b.test/step?a=1&b=hello world",
        ),
    ] {
        let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let resp = send_http1_request(&mut tls, req.as_bytes()).await.unwrap();
        assert_eq!(resp.status, expected_status, "path {path}");
        let loc = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.as_str());
        assert_eq!(loc, Some(expected_loc), "location for {path}");
    }

    let echo = send_http1_request(
        &mut tls,
        b"GET /echo HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(echo.status, 200);
    let parsed: serde_json::Value = serde_json::from_slice(&echo.body).unwrap();
    assert_eq!(parsed["target"], "/echo");
}

#[tokio::test]
async fn smoke_compression_server_encodings_corrupt_and_streaming_bomb() {
    let srv = MockCompressionServer::spawn_plain().await;
    let payload = b"True AI Browser decompression smoke test vector 1234567890.\n".repeat(32);
    srv.set_payload(payload.clone());

    for (path, enc) in [
        ("/br", "br"),
        ("/zstd", "zstd"),
        ("/gzip", "gzip"),
        ("/deflate", "deflate"),
        ("/identity", "identity"),
    ] {
        let mut s = TcpStream::connect(srv.addr()).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let resp = send_http1_request(&mut s, req.as_bytes()).await.unwrap();
        assert_eq!(resp.status, 200);

        let decoded = match enc {
            "br" => {
                let mut d = brotli::Decompressor::new(resp.body.as_slice(), 4096);
                let mut out = Vec::new();
                d.read_to_end(&mut out).unwrap();
                out
            }
            "zstd" => {
                let mut d = zstd::stream::read::Decoder::new(resp.body.as_slice()).unwrap();
                let mut out = Vec::new();
                d.read_to_end(&mut out).unwrap();
                out
            }
            "gzip" => {
                let mut d = GzDecoder::new(resp.body.as_slice());
                let mut out = Vec::new();
                d.read_to_end(&mut out).unwrap();
                out
            }
            "deflate" => {
                let mut d = DeflateDecoder::new(resp.body.as_slice());
                let mut out = Vec::new();
                d.read_to_end(&mut out).unwrap();
                out
            }
            _ => resp.body,
        };
        assert_eq!(decoded, payload, "roundtrip mismatch for {enc}");
    }

    // Corrupt gzip & br must fail decompression
    {
        let mut s = TcpStream::connect(srv.addr()).await.unwrap();
        let resp = send_http1_request(
            &mut s,
            b"GET /corrupt/gzip HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        let mut d = GzDecoder::new(resp.body.as_slice());
        assert!(d.read_to_end(&mut out).is_err());
    }
    {
        let mut s = TcpStream::connect(srv.addr()).await.unwrap();
        let resp = send_http1_request(
            &mut s,
            b"GET /corrupt/br HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        let mut d = brotli::Decompressor::new(resp.body.as_slice(), 4096);
        assert!(d.read_to_end(&mut out).is_err());
    }

    // Streaming gzip bomb (> 64 MiB) must trigger bounded abort cleanly
    let limit = DecompressionConfig::default().max_decompressed_bytes;
    assert_eq!(limit, 64 * 1024 * 1024);
    let mut s = TcpStream::connect(srv.addr()).await.unwrap();
    let resp = send_http1_request(
        &mut s,
        b"GET /bomb/gzip HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(resp.status, 200);
    let mut d = GzDecoder::new(resp.body.as_slice());
    let mut total_decompressed = 0usize;
    let mut scratch = [0u8; 65536];
    let mut hit_limit = false;
    loop {
        let n = d.read(&mut scratch).unwrap();
        if n == 0 {
            break;
        }
        total_decompressed += n;
        if total_decompressed > limit {
            hit_limit = true;
            break;
        }
    }
    assert!(
        hit_limit,
        "bomb stream should exceed 64 MiB limit (saw {total_decompressed})"
    );
}

#[tokio::test]
async fn smoke_challenge_server_headers_and_tcp_reset() {
    let srv = MockChallengeServer::spawn_plain().await;

    for (path, expected_status, expected_hdr_key, expected_hdr_substr) in [
        ("/cf", 403u16, "cf-mitigated", "challenge"),
        ("/datadome", 403, "x-datadome", "protected"),
        ("/akamai", 403, "set-cookie", "_abck="),
        ("/429", 429, "retry-after", "5"),
        ("/503", 503, "retry-after", "2"),
    ] {
        let mut s = TcpStream::connect(srv.addr()).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let resp = send_http1_request(&mut s, req.as_bytes()).await.unwrap();
        assert_eq!(resp.status, expected_status, "path {path}");
        assert!(
            resp.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case(expected_hdr_key) && v.contains(expected_hdr_substr)
            }),
            "missing expected header {expected_hdr_key} containing {expected_hdr_substr} on {path}: {:?}",
            resp.headers
        );
    }

    // /reset triggers Windows SO_LINGER(0) TCP RST
    let mut s_rst = TcpStream::connect(srv.addr()).await.unwrap();
    let res = send_http1_request(
        &mut s_rst,
        b"GET /reset HTTP/1.1\r\nHost: localhost\r\n\r\n",
    )
    .await;
    assert!(res.is_err(), "/reset must cause client read error (RST/EOF)");

    // FIFO enqueue_rules
    srv.enqueue_rules([
        ChallengeRule::RateLimit429 {
            retry_after_secs: 9,
        },
        ChallengeRule::Ok(b"recovered".to_vec()),
    ]);
    let mut s_q1 = TcpStream::connect(srv.addr()).await.unwrap();
    let r_q1 = send_http1_request(
        &mut s_q1,
        b"GET /any HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(r_q1.status, 429);

    let mut s_q2 = TcpStream::connect(srv.addr()).await.unwrap();
    let r_q2 = send_http1_request(
        &mut s_q2,
        b"GET /any HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    assert_eq!(r_q2.status, 200);
    assert_eq!(r_q2.body, b"recovered");
}

#[test]
fn smoke_fixtures_and_tempdir_raii_no_write_to_repo_fixtures() {
    let dir_path;
    {
        let dir = TempDir::new("smoke_raii").expect("create TempDir");
        dir_path = dir.path().to_path_buf();
        let file = dir.child("probe.txt");
        std::fs::write(&file, b"ok").unwrap();
        assert!(file.exists());
    }
    assert!(!dir_path.exists(), "TempDir must clean up on Drop");

    let golden = win11_chrome_159_golden();
    let persona = Persona::win11_chrome_159();
    assert_eq!(golden.persona_id, persona.id());
    assert_eq!(golden.major_version, persona.major_version());
    assert_eq!(golden.full_version, persona.full_version());
    assert_eq!(golden.user_agent, persona.user_agent());
    assert_eq!(golden.sec_ch_ua, persona.client_hints().sec_ch_ua);
    assert_eq!(golden.akamai_h2_string, persona.http2().akamai_string());
    assert_eq!(golden.expected_ja4_prefix, "t13d1516h2");
    assert_eq!(golden.expected_ja4_b.len(), 12);

    let gate_e = gate_e_reference();
    assert_eq!(gate_e.iki_samples_ms.len(), 500);
    assert_eq!(gate_e.dwell_samples_ms.len(), 500);
    assert_eq!(gate_e.fitts_mt_samples_ms.len(), 200);
    assert_eq!(gate_e.supported_poll_rates_hz, vec![125, 250, 1000]);

    let ja4t = ja4t_captures();
    assert!(ja4t.captures.len() >= 5);
    assert!(
        ja4t.captures
            .iter()
            .any(|c| c.expected_os == OperatingSystem::Windows && !c.has_tcp_timestamps_opt8)
    );
    assert!(
        ja4t.captures
            .iter()
            .any(|c| c.expected_os == OperatingSystem::Android && c.has_tcp_timestamps_opt8)
    );

    // Ensure E2E-2 never created tests/fixtures/
    let repo_fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    assert!(
        !repo_fixtures.exists(),
        "E2E-2 must not create or write into tests/fixtures/"
    );
}

#[tokio::test]
async fn smoke_socks5_invalid_atyp_returns_0x08_without_connection_reset() {
    let s5 = MockSocks5Proxy::spawn(Socks5AuthMode::NoAuth).await;
    let mut s = TcpStream::connect(s5.addr()).await.unwrap();
    s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut choice = [0u8; 2];
    s.read_exact(&mut choice).await.unwrap();
    assert_eq!(choice, [0x05, 0x00]);

    // Unsupported ATYP = 0x09 with trailing 6 bytes left unread by server header parser.
    s.write_all(&[0x05, 0x01, 0x00, 0x09, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep)
        .await
        .expect("Windows Winsock must deliver 0x08 reply cleanly without ConnectionReset");
    assert_eq!(rep[0], 0x05);
    assert_eq!(rep[1], 0x08);

    // Also verify BIND (cmd = 0x02) returns 0x07 cleanly without ConnectionReset.
    let mut s_cmd = TcpStream::connect(s5.addr()).await.unwrap();
    s_cmd.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut choice2 = [0u8; 2];
    s_cmd.read_exact(&mut choice2).await.unwrap();
    assert_eq!(choice2, [0x05, 0x00]);
    s_cmd
        .write_all(&[0x05, 0x02, 0x00, 0x01, 127, 0, 0, 1, 0, 80])
        .await
        .unwrap();
    let mut rep_cmd = [0u8; 10];
    s_cmd
        .read_exact(&mut rep_cmd)
        .await
        .expect("SOCKS5 cmd != 0x01 must deliver 0x07 reply cleanly");
    assert_eq!(rep_cmd[0], 0x05);
    assert_eq!(rep_cmd[1], 0x07);
}

#[test]
fn smoke_hpack_rejects_mid_block_dynamic_table_size_update() {
    // Leading dynamic table size update (256) followed by :method GET (0x82) is valid.
    let mut dec_valid = HpackDecoder::new(4096);
    let ok = dec_valid
        .decode(&[0x3f, 0xe1, 0x01, 0x82])
        .expect("leading dynamic table size update must succeed");
    assert_eq!(ok, vec![(":method".to_string(), "GET".to_string())]);

    // Mid-block dynamic table size update after :method GET violates RFC 7541 §4.2.
    let mut dec_invalid = HpackDecoder::new(4096);
    let err = dec_invalid
        .decode(&[0x82, 0x3f, 0xe1, 0x01])
        .expect_err("mid-block dynamic table size update must be rejected per RFC 7541 §4.2");
    assert!(
        err.contains("after header field"),
        "unexpected HPACK error: {err}"
    );
}

#[tokio::test]
async fn smoke_reflector_rejects_interleaved_frame_between_headers_and_continuation() {
    let pki = TestPki::new();
    let reflector = MockTlsH2Reflector::start_default(&pki).await.unwrap();

    let mut cb = pki.boring_client_connector_builder().unwrap();
    cb.set_alpn_protos(b"\x02h2").unwrap();
    let conf = cb.build().configure().unwrap();
    let tcp = TcpStream::connect(reflector.addr()).await.unwrap();
    let mut tls = tokio_boring::connect(conf, "localhost", tcp).await.unwrap();

    tls.write_all(H2_PREFACE).await.unwrap();
    // Client SETTINGS + WINDOW_UPDATE
    send_h2_frame(&mut tls, 0x04, 0x00, 0, &[])
        .await
        .unwrap();
    send_h2_frame(&mut tls, 0x08, 0x00, 0, &15_663_105u32.to_be_bytes())
        .await
        .unwrap();

    // Read server SETTINGS + send SETTINGS ACK
    let (ft, fl, _, _) = read_h2_frame(&mut tls).await.unwrap();
    assert_eq!(ft, 0x04);
    assert_eq!(fl, 0x00);
    send_h2_frame(&mut tls, 0x04, 0x01, 0, &[])
        .await
        .unwrap();

    // Send HEADERS on stream 1 with END_STREAM (0x01) but WITHOUT END_HEADERS (0x04)
    let part1 = HpackEncoder::encode_literal_no_index(&[
        (":method".to_string(), "GET".to_string()),
        (":authority".to_string(), "localhost".to_string()),
    ]);
    let part2 = HpackEncoder::encode_literal_no_index(&[
        (":scheme".to_string(), "https".to_string()),
        (":path".to_string(), "/interleaved".to_string()),
    ]);
    send_h2_frame(&mut tls, 0x01, 0x01, 1, &part1)
        .await
        .unwrap();
    // Violate RFC 9113 §4.3 / §6.10 by interleaving a PING (0x06) before CONTINUATION
    send_h2_frame(&mut tls, 0x06, 0x00, 0, &[1, 2, 3, 4, 5, 6, 7, 8])
        .await
        .unwrap();
    send_h2_frame(&mut tls, 0x09, 0x04, 1, &part2)
        .await
        .unwrap();
    tls.flush().await.unwrap();

    // Expect GOAWAY (0x07) with error_code = PROTOCOL_ERROR (0x01)
    let mut saw_protocol_error_goaway = false;
    while let Ok((ft, _fl, sid, payload)) = read_h2_frame(&mut tls).await {
        if ft == 0x07 && sid == 0 && payload.len() >= 8 {
            let err_code = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            if err_code == 0x01 {
                saw_protocol_error_goaway = true;
                break;
            }
        }
    }
    assert!(
        saw_protocol_error_goaway,
        "reflector must send PROTOCOL_ERROR GOAWAY when non-CONTINUATION frame interleaves header block"
    );

    tokio::time::sleep(Duration::from_millis(30)).await;
    let caps = reflector.captures();
    assert_eq!(caps.len(), 1);
    assert!(
        caps[0].error.is_some(),
        "capture must record error on interleaved frame"
    );
    assert!(
        caps[0].h2_requests.is_empty(),
        "interleaved frame must abort before dispatching request"
    );
}
