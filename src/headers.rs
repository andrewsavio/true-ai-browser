//! Request header validation and redirect credential handling.

use http::HeaderMap;
use http::header::{AUTHORIZATION, COOKIE, HOST, PROXY_AUTHORIZATION};

use crate::{BrowserError, Result};

pub(crate) fn validate(headers: &HeaderMap) -> Result<()> {
    // Framing, authority and hop-by-hop fields belong to the connection driver.
    for name in [
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "proxy-connection",
        "proxy-authorization",
        "proxy-authenticate",
        "upgrade",
        "keep-alive",
        "te",
        "trailer",
    ] {
        if headers.contains_key(name) {
            return Err(BrowserError::HeaderCoherence(format!(
                "{name} is managed by the transport"
            )));
        }
    }
    Ok(())
}

pub(crate) fn strip_cross_origin(headers: &mut HeaderMap) {
    for name in [AUTHORIZATION, COOKIE, PROXY_AUTHORIZATION, HOST] {
        headers.remove(name);
    }
}
