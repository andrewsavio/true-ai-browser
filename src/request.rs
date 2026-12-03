//! Outbound requests, interception, redirect policy, and bounded response handling.

use std::io::Read;
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use http::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, LOCATION, USER_AGENT,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Version};
use http_body_util::{BodyExt, Full};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::{Origin, Url};

use crate::headers;
use crate::http2::Connection;
use crate::pool::{ConnectionPool, Route};
use crate::proxy::{ProxyManager, authority, host_port};
use crate::tls::{Stream, TlsConnector};
use crate::{BrowserError, ClientConfig, Result};

const CLIENT_USER_AGENT: &str = concat!("true-ai-browser/", env!("CARGO_PKG_VERSION"));

pub(crate) fn is_restriction(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    )
}

#[derive(Debug, Clone)]
pub struct Request {
    url: Url,
    pub method: Method,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Request {
    pub fn new(method: Method, url: Url) -> Result<Self> {
        validate_url(&url)?;
        Ok(Self {
            url,
            method,
            headers: HeaderMap::new(),
            body: Bytes::new(),
        })
    }

    pub fn url(&self) -> &Url {
        &self.url
    }
}

#[derive(Debug)]
pub struct Response {
    pub url: Url,
    pub status: StatusCode,
    pub version: Version,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// Runs before each request is sent, including redirect follow-ups.
/// A hook can edit the method, headers and body, or return an error to block the request.
pub type RequestHook = Arc<dyn Fn(&mut Request) -> Result<()> + Send + Sync>;

/// Runs on the final response after body collection and decoding.
pub type ResponseHook = Arc<dyn Fn(&mut Response) -> Result<()> + Send + Sync>;

/// A cloneable client with shared connections and explicitly configured routes.
#[derive(Clone)]
pub struct BrowserClient {
    inner: Arc<Client>,
    before: Option<RequestHook>,
    after: Option<ResponseHook>,
}

struct Client {
    config: ClientConfig,
    origin_tls: TlsConnector,
    proxy_tls: TlsConnector,
    pool: ConnectionPool,
    proxies: ProxyManager,
}

impl BrowserClient {
    pub fn new(config: ClientConfig, proxies: &[Url]) -> Result<Self> {
        config.validate()?;
        let origin_tls = TlsConnector::new(&config.tls, false)?;
        let proxy_tls = TlsConnector::new(&config.tls, true)?;
        let pool = ConnectionPool::new(config.pool.clone());
        let proxies = ProxyManager::new(config.proxy.clone(), proxies)?;
        Ok(Self {
            inner: Arc::new(Client {
                config,
                origin_tls,
                proxy_tls,
                pool,
                proxies,
            }),
            before: None,
            after: None,
        })
    }

    pub fn with_hooks(mut self, before: Option<RequestHook>, after: Option<ResponseHook>) -> Self {
        self.before = before;
        self.after = after;
        self
    }

    pub async fn get(&self, url: &str) -> Result<Response> {
        self.execute(Request::new(Method::GET, Url::parse(url)?)?)
            .await
    }

    pub async fn execute(&self, request: Request) -> Result<Response> {
        self.execute_with_origin(request, None).await
    }

    pub(crate) async fn get_on_origin(&self, url: Url, origin: Origin) -> Result<Response> {
        self.execute_with_origin(Request::new(Method::GET, url)?, Some(origin))
            .await
    }

    async fn execute_with_origin(
        &self,
        request: Request,
        origin: Option<Origin>,
    ) -> Result<Response> {
        timeout(
            self.inner.config.request_timeout,
            self.execute_inner(request, origin),
        )
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "request timed out"))?
    }

    async fn execute_inner(
        &self,
        mut request: Request,
        origin: Option<Origin>,
    ) -> Result<Response> {
        let redirect = &self.inner.config.redirect;
        for hop in 0..=redirect.max_redirects {
            if let Some(before) = &self.before {
                before(&mut request)?;
            }
            validate_request(&request)?;
            if origin
                .as_ref()
                .is_some_and(|origin| request.url.origin() != *origin)
            {
                return Err(BrowserError::Redirect(
                    "subresource URL leaves the document origin".into(),
                ));
            }
            let (method, url) = (request.method.clone(), request.url.clone());
            let mut response = self.inner.send(&request, origin.is_some()).await?;
            let location = response.headers.get(LOCATION);
            let redirect_status = matches!(response.status.as_u16(), 301 | 302 | 303 | 307 | 308);
            if !redirect.follow_redirects || !redirect_status || location.is_none() {
                if let Some(after) = &self.after {
                    after(&mut response)?;
                }
                return Ok(response);
            }
            if hop == redirect.max_redirects {
                return Err(BrowserError::Redirect("redirect limit reached".into()));
            }
            let location = location
                .unwrap()
                .to_str()
                .map_err(|_| BrowserError::Redirect("invalid Location header".into()))?;
            let next = url.join(location)?;
            validate_url(&next)?;
            if url.scheme() == "https"
                && next.scheme() == "http"
                && !redirect.allow_https_to_http_downgrade
            {
                return Err(BrowserError::Redirect("HTTPS downgrade blocked".into()));
            }
            if url.origin() != next.origin() && redirect.strip_sensitive_headers_cross_origin {
                headers::strip_cross_origin(&mut request.headers);
            }
            if (response.status == StatusCode::SEE_OTHER && method != Method::HEAD)
                || (matches!(response.status.as_u16(), 301 | 302) && method == Method::POST)
            {
                request.method = Method::GET;
                request.body = Bytes::new();
                request.headers.remove(CONTENT_TYPE);
                request.headers.remove(CONTENT_ENCODING);
            }
            request.url = next;
        }
        unreachable!("redirect loop returns on its final allowed hop")
    }
}

impl Client {
    async fn send(&self, request: &Request, stop_on_restriction: bool) -> Result<Response> {
        let mut tried = Vec::new();
        let mut last_proxy_error = None;
        loop {
            let proxy = self
                .proxies
                .route(&tried)
                .map_err(|error| last_proxy_error.take().unwrap_or(error))?;
            let route = Route {
                origin: request.url.origin().ascii_serialization(),
                proxy: proxy.as_ref().map(|(id, _)| *id),
            };
            let mut lease = self.pool.acquire(route).await?;
            if let Some(connection) = &mut lease.connection
                && connection.ready().await.is_err()
            {
                lease.connection = None;
            }
            if lease.connection.is_none() {
                let stream = if let Some((id, proxy)) = proxy {
                    let result = self
                        .proxies
                        .tunnel(
                            &proxy,
                            &request.url,
                            &self.proxy_tls,
                            self.config.tls.tcp_nodelay,
                        )
                        .await;
                    match result {
                        Ok(stream) => {
                            self.proxies.record_connect(id, true);
                            stream
                        }
                        Err(
                            error @ BrowserError::Proxy {
                                status: Some(400..=499),
                                ..
                            },
                        ) => {
                            return Err(error);
                        }
                        Err(error) => {
                            self.proxies.record_connect(id, false);
                            tried.push(id);
                            last_proxy_error = Some(error);
                            continue;
                        }
                    }
                } else {
                    self.connect_direct(&request.url).await?
                };
                let (stream, h2) = if request.url.scheme() == "https" {
                    self.origin_tls
                        .connect(host_port(&request.url).0, stream)
                        .await?
                } else {
                    (stream, false)
                };
                let mut connection = Connection::new(stream, h2).await?;
                connection.ready().await?;
                lease.connection = Some(connection);
            }
            let connection = lease.connection.as_mut().expect("checked-out connection");
            let wire_request = self.wire_request(request, connection.is_h2())?;
            // At this point request bytes may reach the origin, so failures are returned to the caller.
            let response = connection.send(wire_request).await?;
            let (parts, mut incoming) = response.into_parts();
            if stop_on_restriction && is_restriction(parts.status) {
                // Unread bodies are discarded with the connection lease.
                return Ok(Response {
                    url: request.url.clone(),
                    status: parts.status,
                    version: parts.version,
                    headers: parts.headers,
                    body: Bytes::new(),
                });
            }
            let limit = self.config.decompression.max_decompressed_bytes;
            let mut body = BytesMut::new();
            while let Some(frame) = incoming.frame().await {
                let frame = frame.map_err(|error| match parts.version {
                    Version::HTTP_2 => BrowserError::Http2(error.to_string()),
                    _ => BrowserError::Http1(error.to_string()),
                })?;
                if let Ok(data) = frame.into_data() {
                    if data.len() > limit.saturating_sub(body.len()) {
                        return Err(BrowserError::DecompressionLimitExceeded { limit });
                    }
                    body.extend_from_slice(&data);
                }
            }
            lease.reusable = parts.status != StatusCode::SWITCHING_PROTOCOLS;
            drop(lease);
            let mut response = Response {
                url: request.url.clone(),
                status: parts.status,
                version: parts.version,
                headers: parts.headers,
                body: body.freeze(),
            };
            if self.config.decompression.auto_decompress
                && request.method != Method::HEAD
                && !response.status.is_informational()
                && !matches!(
                    response.status,
                    StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
                )
            {
                decode_body(&mut response, limit).await?;
            }
            return Ok(response);
        }
    }

    async fn connect_direct(&self, url: &Url) -> Result<Stream> {
        let tcp = timeout(
            self.config.tls.connect_timeout,
            TcpStream::connect(host_port(url)),
        )
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "TCP connection timed out")
        })??;
        tcp.set_nodelay(self.config.tls.tcp_nodelay)?;
        Ok(Box::new(tcp))
    }

    fn wire_request(&self, request: &Request, h2: bool) -> Result<http::Request<Full<Bytes>>> {
        let url = &request.url;
        let mut target = if h2 {
            format!("{}://{}{}", url.scheme(), authority(url, false), url.path())
        } else {
            url.path().to_owned()
        };
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        let version = if h2 {
            Version::HTTP_2
        } else {
            Version::HTTP_11
        };
        let mut wire = http::Request::builder()
            .method(request.method.clone())
            .uri(target)
            .version(version)
            .body(Full::new(request.body.clone()))
            .map_err(|error| BrowserError::invalid_input(error.to_string()))?;
        let headers = wire.headers_mut();
        *headers = request.headers.clone();
        if !h2 {
            let host = HeaderValue::from_str(&authority(url, false))
                .map_err(|error| BrowserError::invalid_input(error.to_string()))?;
            headers.insert(HOST, host);
        }
        headers
            .entry(USER_AGENT)
            .or_insert(HeaderValue::from_static(CLIENT_USER_AGENT));
        if self.config.decompression.auto_decompress {
            headers
                .entry(ACCEPT_ENCODING)
                .or_insert(HeaderValue::from_static("gzip, deflate, br, zstd"));
        }
        Ok(wire)
    }
}

fn validate_url(url: &Url) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(BrowserError::invalid_input(
            "expected an HTTP(S) URL without credentials and with a valid port",
        ));
    }
    Ok(())
}

fn validate_request(request: &Request) -> Result<()> {
    if request.method == Method::CONNECT {
        return Err(BrowserError::invalid_input(
            "CONNECT is reserved for proxy handshakes",
        ));
    }
    if request.method == Method::HEAD && !request.body.is_empty() {
        return Err(BrowserError::invalid_input(
            "HEAD request must have an empty body",
        ));
    }
    headers::validate(&request.headers)
}

async fn decode_body(response: &mut Response, limit: usize) -> Result<()> {
    let mut codings = Vec::new();
    for value in response.headers.get_all(CONTENT_ENCODING) {
        let value = value
            .to_str()
            .map_err(|error| BrowserError::Decompression(error.to_string()))?;
        for coding in value.split(',') {
            let coding = coding.trim().to_ascii_lowercase();
            match coding.as_str() {
                "identity" => {}
                "gzip" | "deflate" | "br" | "zstd" => codings.push(coding),
                _ => return Ok(()),
            }
        }
    }
    if codings.is_empty() {
        return Ok(());
    }
    if codings.len() > 4 {
        return Err(BrowserError::Decompression(
            "too many stacked content codings".into(),
        ));
    }
    let body = std::mem::take(&mut response.body);
    response.body = tokio::task::spawn_blocking(move || {
        let mut body = body;
        for coding in codings.iter().rev() {
            let input = body.as_ref();
            body = match coding.as_str() {
                "gzip" => read_decoded(flate2::read::MultiGzDecoder::new(input), limit),
                "deflate" => read_decoded(flate2::read::ZlibDecoder::new(input), limit),
                "br" => read_decoded(brotli::Decompressor::new(input, 4096), limit),
                "zstd" => {
                    let mut decoder =
                        zstd::stream::read::Decoder::new(input).map_err(decompression_error)?;
                    decoder.window_log_max(26).map_err(decompression_error)?;
                    read_decoded(decoder, limit)
                }
                _ => unreachable!("validated coding"),
            }?;
        }
        Ok::<_, BrowserError>(body)
    })
    .await
    .map_err(decompression_error)??;
    response.headers.remove(CONTENT_ENCODING);
    response.headers.remove(CONTENT_LENGTH);
    Ok(())
}

fn read_decoded(reader: impl Read, limit: usize) -> Result<Bytes> {
    let mut body = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut body)
        .map_err(decompression_error)?;
    if body.len() > limit {
        return Err(BrowserError::DecompressionLimitExceeded { limit });
    }
    Ok(Bytes::from(body))
}

fn decompression_error(error: impl std::fmt::Display) -> BrowserError {
    BrowserError::Decompression(error.to_string())
}
