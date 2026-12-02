//! Shared HTTP/1.1 and HTTP/2 connection dispatch using Hyper's protocol driver.

use std::time::Instant;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::{Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::task::JoinHandle;

use crate::tls::Stream;
use crate::{BrowserError, Result};

pub(crate) enum Sender {
    Http1(http1::SendRequest<Full<Bytes>>),
    Http2(http2::SendRequest<Full<Bytes>>),
}

pub(crate) struct Connection {
    sender: Sender,
    driver: JoinHandle<()>,
    pub(crate) created_at: Instant,
}

impl Connection {
    pub(crate) async fn new(stream: Stream, h2: bool) -> Result<Self> {
        let io = TokioIo::new(stream);
        let (sender, driver) = if h2 {
            let (sender, connection) = http2::Builder::new(TokioExecutor::new())
                .initial_stream_window_size(65_535)
                .handshake(io)
                .await
                .map_err(h2_error)?;
            (
                Sender::Http2(sender),
                tokio::spawn(async move {
                    if let Err(error) = connection.await {
                        tracing::debug!(%error, "HTTP/2 connection closed");
                    }
                }),
            )
        } else {
            let (sender, connection) = http1::handshake(io).await.map_err(h1_error)?;
            (
                Sender::Http1(sender),
                tokio::spawn(async move {
                    if let Err(error) = connection.await {
                        tracing::debug!(%error, "HTTP/1.1 connection closed");
                    }
                }),
            )
        };
        Ok(Self {
            sender,
            driver,
            created_at: Instant::now(),
        })
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.driver.is_finished()
            && match &self.sender {
                Sender::Http1(sender) => !sender.is_closed(),
                Sender::Http2(sender) => !sender.is_closed(),
            }
    }

    pub(crate) fn is_h2(&self) -> bool {
        matches!(self.sender, Sender::Http2(_))
    }

    pub(crate) async fn ready(&mut self) -> Result<()> {
        match &mut self.sender {
            Sender::Http1(sender) => sender.ready().await.map_err(h1_error),
            Sender::Http2(sender) => sender.ready().await.map_err(h2_error),
        }
    }

    pub(crate) async fn send(
        &mut self,
        request: Request<Full<Bytes>>,
    ) -> Result<Response<Incoming>> {
        match &mut self.sender {
            Sender::Http1(sender) => sender.send_request(request).await.map_err(h1_error),
            Sender::Http2(sender) => sender.send_request(request).await.map_err(h2_error),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

fn h1_error(error: hyper::Error) -> BrowserError {
    BrowserError::Http1(error.to_string())
}

fn h2_error(error: hyper::Error) -> BrowserError {
    BrowserError::Http2(error.to_string())
}
