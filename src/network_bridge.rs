//! Top-level navigation and classic script retrieval through the Phase 1 client.

use std::time::SystemTime;

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use http::header::{CONTENT_TYPE, RETRY_AFTER};
use url::Url;

use crate::dom::{Dom, PageScript};
use crate::request::{Response, is_restriction};
use crate::{BrowserClient, BrowserError, Result};

const MAX_HTML_BYTES: usize = 8 * 1024 * 1024;
const MAX_SCRIPT_BYTES: usize = 2 * 1024 * 1024;

pub(crate) struct NetworkBridge {
    client: BrowserClient,
}

#[derive(Clone, Copy)]
pub(crate) struct SiteRestriction {
    pub http_status: u16,
    pub retry_after_seconds: Option<u64>,
}

impl SiteRestriction {
    pub(crate) fn from_response(response: &Response) -> Option<Self> {
        if !is_restriction(response.status) {
            return None;
        }
        let retry_after_seconds = response
            .headers
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                let value = value.trim();
                if value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return value.parse().ok();
                }
                let date = httpdate::parse_http_date(value).ok()?;
                let delay = date.duration_since(SystemTime::now()).unwrap_or_default();
                Some(delay.as_secs() + u64::from(delay.subsec_nanos() != 0))
            });
        Some(Self {
            http_status: response.status.as_u16(),
            retry_after_seconds,
        })
    }
}

impl NetworkBridge {
    pub(crate) fn new(client: BrowserClient) -> Self {
        Self { client }
    }

    pub(crate) async fn document(&self, url: &str) -> Result<Response> {
        self.client.get(url).await
    }

    pub(crate) async fn document_on_origin(&self, url: Url) -> Result<Response> {
        let origin = url.origin();
        self.client.get_on_origin(url, origin).await
    }

    pub(crate) async fn fetch_text(
        &self,
        document: &Url,
        reference: &str,
    ) -> Result<serde_json::Value> {
        let url = document.join(reference)?;
        let response = self.client.get_on_origin(url, document.origin()).await?;
        if response.body.len() > 128 * 1024 || is_restriction(response.status) {
            return Err(BrowserError::invalid_input(
                "fetch response is restricted or exceeds 128 KiB",
            ));
        }
        Ok(serde_json::json!({
            "status": response.status.as_u16(),
            "url": response.url.as_str(),
            "body": String::from_utf8_lossy(&response.body),
        }))
    }

    pub(crate) async fn parse(response: Response) -> Result<(Url, Dom)> {
        let content_type = response
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.body;
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let dom = tokio::task::spawn_blocking(move || {
            tracing::dispatcher::with_default(&dispatch, || {
                parse_document(&body, content_type.as_deref())
            })
        });
        let dom = dom.await.map_err(|error| {
            BrowserError::invalid_input(format!("HTML parser worker failed: {error}"))
        })??;
        Ok((response.url, dom))
    }

    pub(crate) async fn script(&self, document: &Url, script: PageScript) -> Result<String> {
        let source = match script {
            PageScript::Inline(source) => return Ok(source),
            PageScript::External(source) => source,
        };
        if source.trim().is_empty() {
            return Err(BrowserError::invalid_input("external script URL is empty"));
        }
        let url = document.join(&source)?;
        let response = self.client.get_on_origin(url, document.origin()).await?;
        if !response.status.is_success() {
            return Err(BrowserError::invalid_input(format!(
                "external script returned HTTP {}",
                response.status
            )));
        }
        if response.body.len() > MAX_SCRIPT_BYTES {
            return Err(BrowserError::invalid_input("external script exceeds 2 MiB"));
        }
        let content_type = response
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let encoding = Encoding::for_bom(&response.body)
            .map(|(encoding, _)| encoding)
            .or_else(|| content_type.and_then(charset))
            .unwrap_or(UTF_8);
        Ok(encoding.decode(&response.body).0.into_owned())
    }
}

/// Parse an HTML payload using its HTTP content type, BOM, or in-document charset.
pub fn parse_document(bytes: &[u8], content_type: Option<&str>) -> Result<Dom> {
    if bytes.len() > MAX_HTML_BYTES {
        return Err(BrowserError::invalid_input("HTML document exceeds 8 MiB"));
    }
    if let Some(content_type) = content_type {
        let mime = content_type.split(';').next().unwrap_or_default().trim();
        if !mime.eq_ignore_ascii_case("text/html")
            && !mime.eq_ignore_ascii_case("application/xhtml+xml")
        {
            return Err(BrowserError::invalid_input(
                "navigation requires an HTML document",
            ));
        }
    }
    let encoding = Encoding::for_bom(bytes)
        .map(|(encoding, _)| encoding)
        .or_else(|| content_type.and_then(charset))
        .or_else(|| meta_charset(bytes))
        .unwrap_or_else(|| {
            if std::str::from_utf8(bytes).is_ok() {
                UTF_8
            } else {
                WINDOWS_1252
            }
        });
    Dom::parse(&encoding.decode(bytes).0)
}

fn charset(content_type: &str) -> Option<&'static Encoding> {
    content_type.split(';').skip(1).find_map(|field| {
        let (name, value) = field.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| Encoding::for_label(value.trim().trim_matches(['\'', '"']).as_bytes()))
            .flatten()
    })
}

fn meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let header = Dom::parse(&prefix).ok()?;
    for id in header.select(Dom::ROOT, "meta").ok()? {
        let legacy = || {
            let equiv = header.attribute(id, "http-equiv")?;
            if !equiv.eq_ignore_ascii_case("content-type") {
                return None;
            }
            charset(header.attribute(id, "content")?)
        };
        if let Some(encoding) = header
            .attribute(id, "charset")
            .and_then(|label| Encoding::for_label(label.as_bytes()))
            .or_else(legacy)
        {
            return Some(if matches!(encoding.name(), "UTF-16LE" | "UTF-16BE") {
                UTF_8
            } else {
                encoding
            });
        }
    }
    None
}
