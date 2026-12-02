//! Certificate-verified TLS for origin and HTTPS proxy connections.

use std::time::Duration;

use boring::ssl::{SslConnector, SslMethod, SslOptions, SslVerifyMode, SslVersion};
use boring::x509::X509;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

use crate::{BrowserError, Result, TlsConfig};

pub(crate) trait Transport: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Transport for T {}
pub(crate) type Stream = Box<dyn Transport>;

pub(crate) struct TlsConnector {
    connector: SslConnector,
    handshake_timeout: Duration,
    allow_http1: bool,
}

impl TlsConnector {
    pub(crate) fn new(config: &TlsConfig, proxy: bool) -> Result<Self> {
        let mut builder = SslConnector::builder(SslMethod::tls()).map_err(tls_error)?;
        builder
            .set_min_proto_version(Some(SslVersion::TLS1_2))
            .map_err(tls_error)?;
        if !config.verify_certificates {
            builder.set_verify(SslVerifyMode::NONE);
        }
        #[cfg(windows)]
        if config.verify_certificates {
            let native = rustls_native_certs::load_native_certs();
            for error in native.errors {
                tracing::debug!(%error, "could not load a native root certificate");
            }
            for certificate in native.certs {
                builder
                    .cert_store_mut()
                    .add_cert(X509::from_der(certificate.as_ref()).map_err(tls_error)?)
                    .map_err(tls_error)?;
            }
        }
        if let Some(pem) = &config.custom_root_ca_pem {
            let roots = X509::stack_from_pem(pem).map_err(tls_error)?;
            if roots.is_empty() {
                return Err(BrowserError::config(
                    "custom root CA PEM contains no certificates",
                ));
            }
            for root in roots {
                builder.cert_store_mut().add_cert(root).map_err(tls_error)?;
            }
        }
        if !config.session_tickets {
            builder.set_options(SslOptions::NO_TICKET);
        }
        let allow_http1 = proxy || config.allow_http1_fallback;
        let protocols: &[u8] = if proxy {
            b"\x08http/1.1"
        } else if allow_http1 {
            b"\x02h2\x08http/1.1"
        } else {
            b"\x02h2"
        };
        builder.set_alpn_protos(protocols).map_err(tls_error)?;
        Ok(Self {
            connector: builder.build(),
            handshake_timeout: config.handshake_timeout,
            allow_http1,
        })
    }

    pub(crate) async fn connect(&self, host: &str, stream: Stream) -> Result<(Stream, bool)> {
        let config = self.connector.configure().map_err(tls_error)?;
        let tls = timeout(
            self.handshake_timeout,
            tokio_boring::connect(config, host, stream),
        )
        .await
        .map_err(|_| BrowserError::tls("TLS handshake timed out", false))?
        .map_err(tls_error)?;
        let h2 = match tls.ssl().selected_alpn_protocol() {
            Some(b"h2") => true,
            None | Some(b"http/1.1") if self.allow_http1 => false,
            _ => return Err(BrowserError::tls("no supported ALPN negotiated", false)),
        };
        Ok((Box::new(tls), h2))
    }
}

fn tls_error(error: impl std::fmt::Display) -> BrowserError {
    BrowserError::tls(error.to_string(), false)
}
