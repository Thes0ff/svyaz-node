//! Minimal HTTP/1.1 client over one live QUIC connection.
//!
//! Every request opens its own bidirectional stream, so requests are
//! independent and multiplexed by QUIC; a dropped stream never poisons the
//! others. The caller owns the connection and is responsible for reconnecting
//! when [`quinn::Connection::close_reason`] appears or a request fails.

use std::error::Error;

use http_body_util::BodyExt as _;
use hyper::body::{Body, Incoming};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;

use crate::stream::QuicBiStream;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("quic connection: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("http: {0}")]
    Hyper(#[from] hyper::Error),
}

/// An HTTP/1.1 client bound to one QUIC connection.
#[derive(Clone)]
pub struct QuicHttpClient {
    connection: quinn::Connection,
}

impl std::fmt::Debug for QuicHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicHttpClient")
            .field("remote", &self.connection.remote_address())
            .finish_non_exhaustive()
    }
}

impl QuicHttpClient {
    pub fn new(connection: quinn::Connection) -> Self {
        Self { connection }
    }

    pub fn connection(&self) -> &quinn::Connection {
        &self.connection
    }

    /// Round-trip time of the underlying QUIC connection.
    pub fn rtt(&self) -> std::time::Duration {
        self.connection.rtt()
    }

    /// True when the peer closed the connection and the client must reconnect.
    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    /// Send one request on a fresh bidirectional stream.
    ///
    /// `request.uri()` may be origin-form (`/api/health`); pass the public host
    /// in the `Host` header, exactly like a normal HTTP/1.1 client.
    pub async fn request<B>(&self, request: Request<B>) -> Result<Response<Incoming>, HttpError>
    where
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn Error + Send + Sync>> + Send + Sync,
    {
        let (send, recv) = self.connection.open_bi().await?;
        self.request_on_stream(send, recv, request).await
    }

    /// Like [`Self::request`], but the caller provides the stream (useful for
    /// tests that already opened one).
    pub async fn request_on_stream<B>(
        &self,
        send: quinn::SendStream,
        recv: quinn::RecvStream,
        request: Request<B>,
    ) -> Result<Response<Incoming>, HttpError>
    where
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn Error + Send + Sync>> + Send + Sync,
    {
        let stream = QuicBiStream::new(send, recv);
        let io = TokioIo::new(stream);
        let (mut sender, driver) = hyper::client::conn::http1::handshake(io).await?;
        // The driver must run until the request and response body finish. It
        // ends by itself, so the task is simply detached.
        tokio::spawn(driver);
        Ok(sender.send_request(request).await?)
    }

    /// Drive a request to completion and return status, headers and body.
    pub async fn request_bytes<B>(
        &self,
        request: Request<B>,
    ) -> Result<(hyper::StatusCode, hyper::HeaderMap, bytes::Bytes), HttpError>
    where
        B: Body + Send + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn Error + Send + Sync>> + Send + Sync,
    {
        let response = self.request(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await?.to_bytes();
        Ok((status, headers, body))
    }
}

/// Convenience alias for a boxed future task handle.
pub type DriverHandle = tokio::task::JoinHandle<()>;
