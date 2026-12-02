mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{
    ConnectProxyConfig, ConnectProxyFault, MockConnectProxy, MockHttp1Server, MockTlsH2Reflector,
    ProxyAuthMode, TestPki,
};
use http::header::{AUTHORIZATION, CONTENT_ENCODING, COOKIE, LOCATION};
use http::{HeaderValue, Method, StatusCode, Version};
use true_ai_browser::human_behavior::{self, InputEvent, Point};
use true_ai_browser::{BrowserClient, BrowserError, ClientConfig, ProxyRotationStrategy, Request};
use url::Url;

fn trusted_config(pki: &TestPki) -> ClientConfig {
    ClientConfig {
        tls: pki.tls_config_trusting_test_ca(),
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn gate_throughput() {
    let pki = TestPki::generate().unwrap();
    let server = MockTlsH2Reflector::start_default(&pki).await.unwrap();
    let client = BrowserClient::new(trusted_config(&pki), &[]).unwrap();
    let url = server.base_url();
    let started = Instant::now();
    for _ in 0..1_000 {
        let response = client.get(&url).await.unwrap();
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.version, Version::HTTP_2);
    }
    let elapsed = started.elapsed();
    let captures = server.captures();
    assert_eq!(
        captures.len(),
        1,
        "all requests should reuse one TLS connection"
    );
    assert_eq!(captures[0].h2_requests.len(), 1_000);
    println!("throughput: 1,000 HTTPS/HTTP2 requests in {elapsed:.3?}, one TLS connection");
    assert!(elapsed < Duration::from_secs(10));
}

#[tokio::test]
async fn gate_proxy_resilience() {
    let pki = TestPki::generate().unwrap();
    let origin = MockHttp1Server::spawn_tls(&pki).await;
    let broken = MockConnectProxy::spawn_with_config(
        ConnectProxyConfig {
            fault: ConnectProxyFault::Force502,
            ..ConnectProxyConfig::default()
        },
        None,
    )
    .await;
    let plain = MockConnectProxy::spawn_plain(ProxyAuthMode::None).await;
    let encrypted = MockConnectProxy::spawn_tls(&pki, ProxyAuthMode::None).await;
    let routes = [&broken, &plain, &encrypted].map(|proxy| Url::parse(&proxy.proxy_url()).unwrap());
    let mut config = trusted_config(&pki);
    config.proxy.rotation_strategy = ProxyRotationStrategy::RoundRobin;
    config.proxy.max_failures_before_quarantine = 1;
    let client = BrowserClient::new(config, &routes).unwrap();
    let url = origin.base_url();
    let mut request_failures = 0;
    for _ in 0..500 {
        match client.get(&url).await {
            Ok(response) => assert_eq!(response.status, StatusCode::OK),
            Err(error) => {
                request_failures += 1;
                eprintln!("request failed: {error}");
            }
        }
    }
    assert_eq!(origin.captures().len(), 500 - request_failures);
    assert_eq!(plain.stats().tunnels_established, 1);
    assert_eq!(encrypted.stats().tunnels_established, 1);
    let rejected_tunnels = broken.stats().connections_accepted;
    assert_eq!(rejected_tunnels, 1);
    println!(
        "proxy: {request_failures}/500 failed requests, {rejected_tunnels} rejected tunnel attempt, two reused healthy tunnels"
    );
    assert!(request_failures < 10);
    assert!(rejected_tunnels < 10);
}

#[tokio::test]
async fn default_verifies_certificates() {
    let pki = TestPki::generate().unwrap();
    let server = MockHttp1Server::spawn_tls(&pki).await;
    let client = BrowserClient::new(ClientConfig::default(), &[]).unwrap();
    assert!(matches!(
        client.get(&server.base_url()).await,
        Err(BrowserError::Tls { .. })
    ));
    assert!(server.captures().is_empty());
}

#[tokio::test]
async fn request_hooks_redirects_and_bounded_decoding() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    let source = MockHttp1Server::spawn_plain().await;
    let target = MockHttp1Server::spawn_plain().await;
    let target_url = format!("{}/destination?ok=1", target.base_url());
    source.set_response(303, vec![(LOCATION.to_string(), target_url)], vec![]);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(b"decoded response").unwrap();
    target.set_response(
        200,
        vec![(CONTENT_ENCODING.to_string(), "gzip".to_owned())],
        encoder.finish().unwrap(),
    );
    let mut config = ClientConfig::default();
    config.decompression.max_decompressed_bytes = 1024;
    let client = BrowserClient::new(config, &[]).unwrap().with_hooks(
        Some(Arc::new(|request| {
            if request.url().path() == "/blocked" {
                return Err(BrowserError::Cancelled);
            }
            request
                .headers
                .insert("x-test-hook", HeaderValue::from_static("present"));
            Ok(())
        })),
        Some(Arc::new(|response| {
            response
                .headers
                .insert("x-test-response", HeaderValue::from_static("present"));
            Ok(())
        })),
    );
    let mut request = Request::new(Method::POST, Url::parse(&source.base_url()).unwrap()).unwrap();
    request.body = "request".into();
    request
        .headers
        .insert(AUTHORIZATION, HeaderValue::from_static("Bearer test"));
    request
        .headers
        .insert(COOKIE, HeaderValue::from_static("fixture=yes"));
    let response = client.execute(request).await.unwrap();
    assert_eq!(response.body, "decoded response");
    assert_eq!(response.headers["x-test-response"], "present");
    assert!(!response.headers.contains_key(CONTENT_ENCODING));
    let captures = target.captures();
    let redirected = &captures[0];
    assert_eq!(redirected.method, "GET");
    assert_eq!(redirected.target, "/destination?ok=1");
    assert!(redirected.body.is_empty());
    let header = |name: &str| {
        redirected
            .raw_headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(header("x-test-hook"), Some("present"));
    assert_eq!(header("authorization"), None);
    assert_eq!(header("cookie"), None);
    assert!(matches!(
        client.get(&format!("{}/blocked", source.base_url())).await,
        Err(BrowserError::Cancelled)
    ));
    assert_eq!(source.captures().len(), 1);

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&[0; 2048]).unwrap();
    target.set_response(
        200,
        vec![(CONTENT_ENCODING.to_string(), "gzip".to_owned())],
        encoder.finish().unwrap(),
    );
    assert!(matches!(
        client.get(&target.base_url()).await,
        Err(BrowserError::DecompressionLimitExceeded { limit: 1024 })
    ));
}

#[test]
fn deterministic_input_fixtures() {
    let interval = Duration::from_millis(20);
    let from = Point { x: i32::MIN, y: 10 };
    let to = Point {
        x: i32::MAX,
        y: -10,
    };
    let pointer = human_behavior::pointer_path(from, to, 4, interval).unwrap();
    assert_eq!(
        pointer,
        human_behavior::pointer_path(from, to, 4, interval).unwrap()
    );
    assert_eq!(pointer[0].event, InputEvent::PointerMove(from));
    assert_eq!(pointer[4].event, InputEvent::PointerMove(to));
    let touch = human_behavior::touch_drag(from, to, 4, interval).unwrap();
    assert_eq!(touch[0].event, InputEvent::TouchStart(from));
    assert_eq!(touch[4].event, InputEvent::TouchEnd(to));
    assert_eq!(touch[4].offset, interval * 4);
    let keys = human_behavior::keyboard("ąB", interval, interval / 2).unwrap();
    assert_eq!(keys[0].event, InputEvent::KeyDown('ą'));
    assert_eq!(keys[3].event, InputEvent::KeyUp('B'));
    assert!(keys.windows(2).all(|pair| pair[0].offset < pair[1].offset));
    let scroll = human_behavior::scroll(to, 4, interval).unwrap();
    let total = scroll.iter().fold((0, 0), |(x, y), entry| {
        let InputEvent::Scroll { dx, dy } = entry.event else {
            unreachable!()
        };
        (x + dx, y + dy)
    });
    assert_eq!(total, (to.x, to.y));
    assert!(human_behavior::pointer_path(from, to, 0, interval).is_err());
    assert!(human_behavior::touch_drag(from, to, 2, Duration::MAX).is_err());
    assert!(human_behavior::keyboard("a", interval, interval).is_err());
    assert!(human_behavior::scroll(to, 2, Duration::ZERO).is_err());
}

#[tokio::test]
async fn timed_out_response_releases_the_pool_slot() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    async fn read_request(tcp: TcpStream, target: &str) -> BufReader<TcpStream> {
        let mut tcp = BufReader::new(tcp);
        let mut line = String::new();
        tcp.read_line(&mut line).await.unwrap();
        assert_eq!(line, format!("GET {target} HTTP/1.1\r\n"));
        loop {
            line.clear();
            assert_ne!(tcp.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                return tcp;
            }
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (partial_tx, partial_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stalled = read_request(tcp, "/stall").await;
        stalled
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\no")
            .await
            .unwrap();
        partial_tx.send(()).unwrap();
        assert_eq!(stalled.read(&mut [0]).await.unwrap(), 0);

        let (tcp, _) = listener.accept().await.unwrap();
        let mut next = read_request(tcp, "/next").await;
        next.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .await
            .unwrap();
    });

    let config = ClientConfig {
        request_timeout: Duration::from_secs(1),
        pool: true_ai_browser::PoolConfig {
            max_connections_per_origin: 1,
            max_total_connections: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let client = BrowserClient::new(config, &[]).unwrap();
    let stall_url = format!("{origin}/stall");
    let (result, partial) = tokio::join!(
        client.get(&stall_url),
        tokio::time::timeout(Duration::from_secs(2), partial_rx),
    );
    partial.unwrap().unwrap();
    assert!(
        matches!(result, Err(BrowserError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
    );
    assert_eq!(
        client.get(&format!("{origin}/next")).await.unwrap().body,
        "ok"
    );
    server.await.unwrap();
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_memory() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::{Barrier, mpsc};
    use tokio::task::JoinSet;
    use tokio::time::timeout;
    use true_ai_browser::net_audit::process_working_set;

    const CONNECTIONS: usize = 50;
    const LIMIT: usize = 500_000_000;
    let baseline = process_working_set().unwrap();
    let pki = TestPki::generate().unwrap();
    let acceptor = Arc::new(pki.boring_ssl_acceptor_builder().unwrap().build());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/", listener.local_addr().unwrap());
    let release = Arc::new(Barrier::new(CONNECTIONS + 1));
    let (ready_tx, mut ready_rx) = mpsc::channel(CONNECTIONS);
    let server_release = release.clone();
    let server = tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        for _ in 0..CONNECTIONS {
            let (tcp, _) = listener.accept().await.unwrap();
            let (acceptor, ready, release) =
                (acceptor.clone(), ready_tx.clone(), server_release.clone());
            tasks.spawn(async move {
                let tls = tokio_boring::accept(&acceptor, tcp).await.unwrap();
                let mut tls = BufReader::new(tls);
                let mut line = String::new();
                loop {
                    line.clear();
                    assert_ne!(tls.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                ready.send(()).await.unwrap();
                release.wait().await;
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await
                    .unwrap();
                tls.flush().await.unwrap();
                tls.shutdown().await.unwrap();
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
    });
    let mut config = trusted_config(&pki);
    config.pool.max_connections_per_origin = CONNECTIONS;
    config.pool.max_total_connections = CONNECTIONS;
    let client = BrowserClient::new(config, &[]).unwrap();
    let mut requests = JoinSet::new();
    for _ in 0..CONNECTIONS {
        let (client, url) = (client.clone(), url.clone());
        requests.spawn(async move { client.get(&url).await.unwrap() });
    }
    for _ in 0..CONNECTIONS {
        assert_eq!(
            timeout(Duration::from_secs(5), ready_rx.recv())
                .await
                .unwrap(),
            Some(())
        );
    }
    let saturated = process_working_set().unwrap();
    release.wait().await;
    while let Some(result) = requests.join_next().await {
        assert_eq!(result.unwrap().body, "ok");
    }
    server.await.unwrap();
    let end = process_working_set().unwrap();
    println!(
        "memory: baseline {} bytes, 50 simultaneous HTTPS connections {} bytes, process peak {} bytes",
        baseline.current_bytes, saturated.current_bytes, end.peak_bytes
    );
    assert!(saturated.current_bytes < LIMIT);
    assert!(end.peak_bytes < LIMIT);
}

#[tokio::test]
async fn connect_policy_rejection_stops_failover() {
    let origin = MockHttp1Server::spawn_plain().await;
    let restricted = MockConnectProxy::spawn_with_config(
        ConnectProxyConfig {
            fault: ConnectProxyFault::Force407,
            ..ConnectProxyConfig::default()
        },
        None,
    )
    .await;
    let other = MockConnectProxy::spawn_plain(ProxyAuthMode::None).await;
    let routes = [&restricted, &other].map(|proxy| Url::parse(&proxy.proxy_url()).unwrap());
    let mut config = ClientConfig::default();
    config.proxy.rotation_strategy = ProxyRotationStrategy::RoundRobin;
    let client = BrowserClient::new(config, &routes).unwrap();
    assert!(matches!(
        client.get(&origin.base_url()).await,
        Err(BrowserError::Proxy {
            status: Some(407),
            ..
        })
    ));
    assert_eq!(other.stats().connections_accepted, 0);
    assert!(origin.captures().is_empty());
}
