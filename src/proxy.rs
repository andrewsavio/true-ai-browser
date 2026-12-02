//! Explicitly configured forward proxies with load balancing and connection failover.

use std::sync::Mutex;
use std::time::Instant;

use http::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use crate::tls::{Stream, TlsConnector};
use crate::{BrowserError, ProxyConfig, ProxyRotationStrategy, Result};

#[derive(Clone)]
struct Endpoint {
    url: Url,
    selections: u64,
    failures: u32,
    retry_at: Option<Instant>,
}

pub(crate) struct ProxyManager {
    config: ProxyConfig,
    state: Mutex<State>,
}

struct State {
    endpoints: Vec<Endpoint>,
    next: usize,
}

impl ProxyManager {
    pub(crate) fn new(config: ProxyConfig, urls: &[Url]) -> Result<Self> {
        let mut endpoints = Vec::new();
        for url in urls {
            if !matches!(url.scheme(), "http" | "https")
                || !url.has_host()
                || url.port() == Some(0)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(BrowserError::config(
                    "expected an HTTP(S) CONNECT proxy origin without credentials",
                ));
            }
            if !endpoints
                .iter()
                .any(|endpoint: &Endpoint| endpoint.url == *url)
            {
                endpoints.push(Endpoint {
                    url: url.clone(),
                    selections: 0,
                    failures: 0,
                    retry_at: None,
                });
            }
        }
        if endpoints.is_empty() && !config.allow_direct_when_empty {
            return Err(BrowserError::config(
                "direct connections are disabled and no proxies are configured",
            ));
        }
        Ok(Self {
            config,
            state: Mutex::new(State { endpoints, next: 0 }),
        })
    }

    pub(crate) fn route(&self, tried: &[usize]) -> Result<Option<(usize, Url)>> {
        let mut state = self.state.lock().expect("proxy state poisoned");
        let count = state.endpoints.len();
        if count == 0 {
            return Ok(None);
        }
        let now = Instant::now();
        let first = match self.config.rotation_strategy {
            ProxyRotationStrategy::RoundRobin => state.next,
            _ => 0,
        };
        let candidates = (0..count)
            .map(|offset| (first + offset) % count)
            .filter(|&id| {
                !tried.contains(&id)
                    && state.endpoints[id]
                        .retry_at
                        .is_none_or(|until| now >= until)
            });
        let id = candidates
            .min_by_key(|&id| {
                let endpoint = &state.endpoints[id];
                match self.config.rotation_strategy {
                    ProxyRotationStrategy::LeastUsed => (0, endpoint.selections),
                    ProxyRotationStrategy::HealthWeighted => {
                        (endpoint.failures, endpoint.selections)
                    }
                    _ => (0, 0),
                }
            })
            .ok_or_else(|| {
                BrowserError::PoolExhausted("no healthy proxy routes available".into())
            })?;
        state.next = (id + 1) % count;
        let endpoint = &mut state.endpoints[id];
        endpoint.selections = endpoint.selections.saturating_add(1);
        Ok(Some((id, endpoint.url.clone())))
    }

    pub(crate) fn record_connect(&self, id: usize, success: bool) {
        let mut state = self.state.lock().expect("proxy state poisoned");
        let endpoint = &mut state.endpoints[id];
        if success {
            endpoint.failures = 0;
            endpoint.retry_at = None;
            return;
        }
        endpoint.failures = endpoint.failures.saturating_add(1);
        if endpoint.failures >= self.config.max_failures_before_quarantine {
            let exponent = (endpoint.failures - self.config.max_failures_before_quarantine).min(31);
            let delay = self
                .config
                .quarantine_base_cooldown
                .saturating_mul(1 << exponent)
                .min(self.config.quarantine_max_cooldown);
            endpoint.retry_at = Instant::now().checked_add(delay);
        }
    }

    pub(crate) async fn tunnel(
        &self,
        proxy: &Url,
        target: &Url,
        tls: &TlsConnector,
        tcp_nodelay: bool,
    ) -> Result<Stream> {
        timeout(self.config.connect_timeout, async {
            let (host, port) = host_port(proxy);
            let tcp = TcpStream::connect((host, port)).await?;
            tcp.set_nodelay(tcp_nodelay)?;
            let mut stream: Stream = Box::new(tcp);
            if proxy.scheme() == "https" {
                (stream, _) = tls.connect(host, stream).await?;
            }
            let authority = authority(target, true);
            let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
            stream.write_all(request.as_bytes()).await?;
            stream.flush().await?;
            read_connect_response(&mut stream).await?;
            Ok(stream)
        })
        .await
        .map_err(|_| BrowserError::proxy("CONNECT timed out", None))?
    }
}

async fn read_connect_response(stream: &mut Stream) -> Result<()> {
    let mut head = Vec::new();
    for _ in 0..16 * 1024 {
        // Keep bytes after the CONNECT response available to the origin protocol.
        head.push(stream.read_u8().await?);
        if head.ends_with(b"\r\n\r\n") {
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut response = httparse::Response::new(&mut headers);
            let parsed = response.parse(&head).map_err(|error| {
                BrowserError::proxy(format!("invalid CONNECT response: {error}"), None)
            })?;
            if parsed != httparse::Status::Complete(head.len()) {
                return Err(BrowserError::proxy(
                    "invalid CONNECT response framing",
                    None,
                ));
            }
            let status = response
                .code
                .and_then(|code| StatusCode::from_u16(code).ok())
                .ok_or_else(|| BrowserError::proxy("invalid CONNECT status code", None))?;
            if status.is_informational() && status != StatusCode::SWITCHING_PROTOCOLS {
                head.clear();
                continue;
            }
            return if status.is_success() {
                Ok(())
            } else {
                Err(BrowserError::proxy(
                    "CONNECT rejected",
                    Some(status.as_u16()),
                ))
            };
        }
    }
    Err(BrowserError::proxy(
        "CONNECT response headers exceed 16 KiB",
        None,
    ))
}

pub(crate) fn host_port(url: &Url) -> (&str, u16) {
    let host = url.host_str().expect("validated HTTP(S) URL");
    (
        host.trim_start_matches('[').trim_end_matches(']'),
        url.port_or_known_default().expect("HTTP(S) port"),
    )
}

pub(crate) fn authority(url: &Url, include_default_port: bool) -> String {
    let host = url.host_str().expect("validated HTTP(S) URL");
    let port = if include_default_port {
        url.port_or_known_default()
    } else {
        url.port()
    };
    match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}
