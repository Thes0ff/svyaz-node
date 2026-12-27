//! A small `reqwest`-shaped HTTP client with two interchangeable backends.
//!
//! The engine talks to the relay through this module instead of `reqwest`
//! directly, so every existing call site (`client.get(...).bearer_auth(...)`)
//! works unchanged whichever front door is used:
//!
//! * [`Response`] wraps either a `reqwest::Response` (HTTPS 443) or a
//!   `hyper::body::Incoming` read from an obfuscated QUIC stream;
//! * [`Body`] covers bytes, streams (media upload progress) and multipart, and
//!   implements `http_body::Body` so hyper can send it.
//!
//! Streaming is preserved in both directions: a 200 MB installer download and a
//! chunked media upload never sit in memory as one buffer.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use hyper::body::Body as _;
use hyper::body::Frame;

use crate::transport::{ActiveTransport, Transport, TransportMode};

pub use reqwest::header;
pub use reqwest::StatusCode;

pub use hyper::Method;

/// Failure of a request, whichever backend produced it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{prefix}: {0}", prefix = crate::i18n::text("сеть", "Network"))]
    Reqwest(#[from] reqwest::Error),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("сеть", "Network"))]
    Hyper(String),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("сеть", "Network"))]
    Io(#[from] std::io::Error),
    #[error(
        "{prefix}: {0}",
        prefix = crate::i18n::text("нет доступного транспорта", "No available transport")
    )]
    Unavailable(String),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("ответ сервера", "Server response"))]
    Json(#[from] serde_json::Error),
}

/// Byte stream used for streaming request bodies.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// Request body: nothing, one buffer, or a stream (progress/media/multipart).
pub struct Body {
    inner: BodyInner,
}

enum BodyInner {
    Empty,
    Bytes(Option<Bytes>),
    Stream(ByteStream),
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            BodyInner::Empty => f.write_str("Body::Empty"),
            BodyInner::Bytes(bytes) => f
                .debug_struct("Body::Bytes")
                .field("len", &bytes.as_ref().map(|b| b.len()))
                .finish(),
            BodyInner::Stream(_) => f.write_str("Body::Stream"),
        }
    }
}

impl Default for Body {
    fn default() -> Self {
        Self::empty()
    }
}

impl Body {
    pub fn empty() -> Self {
        Self {
            inner: BodyInner::Empty,
        }
    }

    /// Wrap a stream of byte chunks (upload progress, multipart encoding).
    pub fn wrap_stream<S, E>(stream: S) -> Self
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Into<std::io::Error> + 'static,
    {
        Self {
            inner: BodyInner::Stream(stream.map(|item| item.map_err(Into::into)).boxed()),
        }
    }

    fn into_stream(self) -> ByteStream {
        match self.inner {
            BodyInner::Empty => futures_util::stream::empty().boxed(),
            BodyInner::Bytes(bytes) => {
                let bytes = bytes.unwrap_or_default();
                futures_util::stream::once(async move { Ok(bytes) }).boxed()
            }
            BodyInner::Stream(stream) => stream,
        }
    }

    /// Convert to the `reqwest` representation for the HTTPS path. Streaming is
    /// preserved (`wrap_stream`), never collected.
    fn into_reqwest(self) -> Option<reqwest::Body> {
        match self.inner {
            BodyInner::Empty => None,
            BodyInner::Bytes(bytes) => {
                Some(reqwest::Body::from(bytes.unwrap_or_default().to_vec()))
            }
            BodyInner::Stream(stream) => Some(reqwest::Body::wrap_stream(
                stream.map(|item| item.map(|bytes| bytes.to_vec())),
            )),
        }
    }
}

impl From<Vec<u8>> for Body {
    fn from(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self {
                inner: BodyInner::Bytes(Some(Bytes::from(bytes))),
            }
        }
    }
}

impl From<Bytes> for Body {
    fn from(bytes: Bytes) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self {
                inner: BodyInner::Bytes(Some(bytes)),
            }
        }
    }
}

impl From<String> for Body {
    fn from(value: String) -> Self {
        Self::from(value.into_bytes())
    }
}

impl From<&str> for Body {
    fn from(value: &str) -> Self {
        Self::from(value.as_bytes().to_vec())
    }
}

impl hyper::body::Body for Body {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match &mut self.get_mut().inner {
            BodyInner::Empty => Poll::Ready(None),
            BodyInner::Bytes(slot) => match slot.take() {
                Some(bytes) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
                None => Poll::Ready(None),
            },
            BodyInner::Stream(stream) => stream
                .as_mut()
                .poll_next(cx)
                .map(|item| item.map(|result| result.map(Frame::data))),
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(&self.inner, BodyInner::Empty | BodyInner::Bytes(None))
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        let mut hint = hyper::body::SizeHint::default();
        match &self.inner {
            BodyInner::Empty => hint.set_exact(0),
            BodyInner::Bytes(Some(bytes)) => hint.set_exact(bytes.len() as u64),
            BodyInner::Bytes(None) => hint.set_exact(0),
            BodyInner::Stream(_) => {}
        }
        hint
    }
}

/// One multipart field.
enum FormField {
    Text {
        name: String,
        value: String,
    },
    Stream {
        name: String,
        filename: String,
        content_type: String,
        body: Body,
    },
}

/// `multipart/form-data` body built lazily so file parts stay streamed.
pub struct Form {
    boundary: String,
    fields: Vec<FormField>,
}

impl Form {
    pub fn new() -> Self {
        let mut nonce = [0u8; 12];
        use rand::RngCore;
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        Self {
            boundary: format!("svyaz{}", hex::encode(nonce)),
            fields: Vec::new(),
        }
    }

    pub fn text(mut self, name: &str, value: impl Into<String>) -> Self {
        self.fields.push(FormField::Text {
            name: name.to_string(),
            value: value.into(),
        });
        self
    }

    pub fn part(mut self, name: &str, part: Part) -> Self {
        self.fields.push(FormField::Stream {
            name: name.to_string(),
            filename: part.filename,
            content_type: part.content_type,
            body: part.body,
        });
        self
    }

    fn content_type(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    fn into_body(self) -> Body {
        let boundary = self.boundary.clone();
        let mut segments: Vec<ByteStream> = Vec::new();
        for field in self.fields {
            match field {
                FormField::Text { name, value } => {
                    let head = format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                    );
                    segments.push(
                        futures_util::stream::once(async move { Ok(Bytes::from(head)) }).boxed(),
                    );
                }
                FormField::Stream {
                    name,
                    filename,
                    content_type,
                    body,
                } => {
                    let head = format!(
                        "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                    );
                    segments.push(
                        futures_util::stream::once(async move { Ok(Bytes::from(head)) }).boxed(),
                    );
                    segments.push(body.into_stream());
                    segments.push(
                        futures_util::stream::once(async move { Ok(Bytes::from_static(b"\r\n")) })
                            .boxed(),
                    );
                }
            }
        }
        segments.push(
            futures_util::stream::once(
                async move { Ok(Bytes::from(format!("--{boundary}--\r\n"))) },
            )
            .boxed(),
        );
        Body {
            inner: BodyInner::Stream(futures_util::stream::iter(segments).flatten().boxed()),
        }
    }
}

impl Default for Form {
    fn default() -> Self {
        Self::new()
    }
}

/// A streamed multipart part.
pub struct Part {
    body: Body,
    filename: String,
    content_type: String,
}

impl Part {
    pub fn stream_with_length(body: Body, _length: u64) -> Self {
        Self {
            body,
            filename: "blob".to_string(),
            content_type: "application/octet-stream".to_string(),
        }
    }

    pub fn mime_str(mut self, mime: &str) -> Result<Self, Error> {
        self.content_type = mime.to_string();
        Ok(self)
    }
}

/// Response from either backend.
pub enum Response {
    Https(reqwest::Response),
    Quic {
        parts: hyper::http::response::Parts,
        body: Pin<Box<hyper::body::Incoming>>,
    },
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Response {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Https(response) => response.status(),
            Self::Quic { parts, .. } => parts.status,
        }
    }

    pub fn headers(&self) -> &header::HeaderMap {
        match self {
            Self::Https(response) => response.headers(),
            Self::Quic { parts, .. } => &parts.headers,
        }
    }

    /// Declared body length from `Content-Length`, when the peer sent one.
    /// Streaming downloads use it for an honest progress bar on both fronts.
    pub fn content_length(&self) -> Option<u64> {
        self.headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
    }

    /// Next piece of the body, or `None` at the end. Streaming downloads
    /// (installer, media blobs) use this instead of buffering everything.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, Error> {
        match self {
            Self::Https(response) => Ok(response.chunk().await?),
            Self::Quic { body, .. } => loop {
                let frame = futures_util::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await;
                match frame {
                    Some(Ok(frame)) => match frame.into_data() {
                        Ok(data) => return Ok(Some(data)),
                        // Trailers are not part of the payload.
                        Err(_) => continue,
                    },
                    Some(Err(error)) => return Err(Error::Hyper(error.to_string())),
                    None => return Ok(None),
                }
            },
        }
    }

    pub async fn bytes(mut self) -> Result<Bytes, Error> {
        let mut collected = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            collected.extend_from_slice(&chunk);
        }
        Ok(Bytes::from(collected))
    }

    pub async fn text(self) -> Result<String, Error> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    pub async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T, Error> {
        let bytes = self.bytes().await?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// Header name accepted by [`RequestBuilder::header`].
pub trait IntoHeaderName {
    fn into_header_name(self) -> Option<header::HeaderName>;
}

impl IntoHeaderName for header::HeaderName {
    fn into_header_name(self) -> Option<header::HeaderName> {
        Some(self)
    }
}

impl IntoHeaderName for &str {
    fn into_header_name(self) -> Option<header::HeaderName> {
        header::HeaderName::from_bytes(self.as_bytes()).ok()
    }
}

impl IntoHeaderName for String {
    fn into_header_name(self) -> Option<header::HeaderName> {
        header::HeaderName::from_bytes(self.as_bytes()).ok()
    }
}

/// Header value accepted by [`RequestBuilder::header`].
pub trait IntoHeaderValue {
    fn into_header_value(self) -> Option<header::HeaderValue>;
}

impl IntoHeaderValue for header::HeaderValue {
    fn into_header_value(self) -> Option<header::HeaderValue> {
        Some(self)
    }
}

impl IntoHeaderValue for &str {
    fn into_header_value(self) -> Option<header::HeaderValue> {
        header::HeaderValue::from_str(self).ok()
    }
}

impl IntoHeaderValue for String {
    fn into_header_value(self) -> Option<header::HeaderValue> {
        header::HeaderValue::from_str(&self).ok()
    }
}

impl IntoHeaderValue for &String {
    fn into_header_value(self) -> Option<header::HeaderValue> {
        header::HeaderValue::from_str(self).ok()
    }
}

/// Lazily-built request.
pub struct RequestBuilder {
    client: Client,
    method: Method,
    url: String,
    headers: header::HeaderMap,
    body: Body,
    timeout: Option<Duration>,
    error: Option<Error>,
}

impl RequestBuilder {
    pub(crate) fn targets_api(&self, base: &str) -> bool {
        self.url
            .strip_prefix(base)
            .is_some_and(|path| path.starts_with("/api/"))
    }

    pub fn header<K: IntoHeaderName, V: IntoHeaderValue>(mut self, key: K, value: V) -> Self {
        match (key.into_header_name(), value.into_header_value()) {
            (Some(name), Some(value)) => {
                self.headers.insert(name, value);
            }
            _ => {
                self.error.get_or_insert_with(|| {
                    Error::Unavailable(
                        crate::i18n::text("некорректный заголовок", "Invalid header").into(),
                    )
                });
            }
        }
        self
    }

    pub fn bearer_auth(mut self, token: impl std::fmt::Display) -> Self {
        self.headers.insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(&format!("Bearer {token}"))
                .unwrap_or_else(|_| header::HeaderValue::from_static("Bearer")),
        );
        self
    }

    pub fn basic_auth(self, username: impl std::fmt::Display, password: Option<&str>) -> Self {
        use base64::Engine as _;
        let raw = format!("{username}:{}", password.unwrap_or(""));
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        self.header(header::AUTHORIZATION, format!("Basic {encoded}"))
    }

    pub fn json<T: serde::Serialize + ?Sized>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => {
                self.headers.insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/json"),
                );
                self.body = Body::from(bytes);
            }
            Err(error) => {
                self.error = Some(Error::Json(error));
            }
        }
        self
    }

    pub fn query<T: serde::Serialize + ?Sized>(mut self, query: &T) -> Self {
        match serde_json::to_value(query) {
            Ok(value) => {
                let pairs = query_pairs(&value);
                if !pairs.is_empty() {
                    let separator = if self.url.contains('?') { '&' } else { '?' };
                    self.url.push(separator);
                    self.url.push_str(&pairs);
                }
            }
            Err(error) => self.error = Some(Error::Json(error)),
        }
        self
    }

    pub fn body<B: Into<Body>>(mut self, body: B) -> Self {
        self.body = body.into();
        self
    }

    pub fn multipart(mut self, form: Form) -> Self {
        let content_type = form.content_type();
        self.headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_str(&content_type).expect("multipart type is ASCII"),
        );
        self.body = form.into_body();
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub async fn send(mut self) -> Result<Response, Error> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if !self.headers.contains_key(header::ACCEPT_LANGUAGE) {
            self.headers.insert(
                header::ACCEPT_LANGUAGE,
                header::HeaderValue::from_static(crate::i18n::accept_language()),
            );
        }
        crate::node_url::transport_url(&self.url, false)
            .map_err(|e| Error::Hyper(e.to_string()))?;
        // A bridge terminates HTTPS/WSS, not the home node's UDP transport.
        if self.url.contains("/bridge/") {
            return self.send_https().await;
        }
        let transport = self.client.transport.clone();
        let mode = transport.mode();
        let config = transport.config();
        match mode {
            TransportMode::Https => self.send_https().await,
            TransportMode::DpiQuic => {
                let config = config.ok_or_else(|| {
                    Error::Unavailable(
                        crate::i18n::text(
                            "UDP-транспорт включён, но сервер его не публикует",
                            "UDP transport is enabled but not published by the server",
                        )
                        .into(),
                    )
                })?;
                let connection = transport
                    .connection(&config)
                    .await
                    .map_err(|error| Error::Unavailable(error.to_string()))?;
                let response = self.send_quic(connection).await?;
                transport.mark_active(ActiveTransport::DpiQuic);
                Ok(response)
            }
            TransportMode::Auto => {
                let Some(config) = config else {
                    return self.send_https().await;
                };
                if transport.backing_off() {
                    return self.send_https().await;
                }
                // Only the connection setup falls back: once a request is on
                // the wire a retry over HTTPS could duplicate a POST.
                let connection = match transport.connection(&config).await {
                    Ok(connection) => connection,
                    Err(_) => {
                        transport.note_quic_failure();
                        return self.send_https().await;
                    }
                };
                let response = self.send_quic(connection).await?;
                transport.note_quic_success();
                transport.mark_active(ActiveTransport::DpiQuic);
                Ok(response)
            }
        }
    }

    async fn send_https(self) -> Result<Response, Error> {
        let mut builder = match self.method.as_str() {
            "GET" => self.client.https.get(&self.url),
            "POST" => self.client.https.post(&self.url),
            "PUT" => self.client.https.put(&self.url),
            "PATCH" => self.client.https.patch(&self.url),
            "DELETE" => self.client.https.delete(&self.url),
            "HEAD" => self.client.https.head(&self.url),
            other => self.client.https.request(
                Method::from_bytes(other.as_bytes()).map_err(|e| {
                    Error::Hyper(format!("{}: {e}", crate::i18n::text("метод", "Method")))
                })?,
                &self.url,
            ),
        };
        for (name, value) in self.headers.iter() {
            builder = builder.header(name, value);
        }
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(body) = self.body.into_reqwest() {
            builder = builder.body(body);
        }
        let response = builder.send().await?;
        self.client.transport.mark_active(ActiveTransport::Https);
        Ok(Response::Https(response))
    }

    async fn send_quic(self, connection: quinn::Connection) -> Result<Response, Error> {
        let url = reqwest::Url::parse(&self.url).map_err(|e| {
            Error::Hyper(format!(
                "{}: {e}",
                crate::i18n::text("адрес запроса", "Request URL")
            ))
        })?;
        let mut path = url.path().to_string();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        let mut builder = hyper::Request::builder()
            .method(self.method.clone())
            .uri(path);
        if let Some(host) = url.host_str() {
            let authority = match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            };
            builder = builder.header(header::HOST, authority);
        }
        for (name, value) in self.headers.iter() {
            builder = builder.header(name, value);
        }
        let request = builder.body(self.body).map_err(|e| {
            Error::Hyper(format!("{}: {e}", crate::i18n::text("запрос", "Request")))
        })?;
        let client = messeger_transport::QuicHttpClient::new(connection);
        let response = client
            .request(request)
            .await
            .map_err(|e| Error::Hyper(e.to_string()))?;
        let (parts, body) = response.into_parts();
        Ok(Response::Quic {
            parts,
            body: Box::pin(body),
        })
    }
}

/// Percent-encode one query component (RFC 3986 unreserved set kept).
fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn scalar(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Flatten `&[("k", v)]` / maps into `k=v&k2=v2`.
fn query_pairs(value: &serde_json::Value) -> String {
    let mut pairs = Vec::new();
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                match item {
                    serde_json::Value::Array(pair) if pair.len() == 2 => {
                        if let (Some(key), Some(value)) = (scalar(&pair[0]), scalar(&pair[1])) {
                            pairs.push(format!(
                                "{}={}",
                                encode_component(&key),
                                encode_component(&value)
                            ));
                        }
                    }
                    other => {
                        if let Some(value) = scalar(other) {
                            pairs.push(encode_component(&value));
                        }
                    }
                }
            }
        }
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if let Some(value) = scalar(value) {
                    pairs.push(format!(
                        "{}={}",
                        encode_component(key),
                        encode_component(&value)
                    ));
                }
            }
        }
        _ => {}
    }
    pairs.join("&")
}

/// HTTP client shared by the engine and the WebSocket worker.
#[derive(Clone)]
pub struct Client {
    https: reqwest::Client,
    transport: Arc<Transport>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Wire a client to an existing transport (created by `Engine::new`).
    pub fn with_transport(https: reqwest::Client, transport: Arc<Transport>) -> Self {
        Self { https, transport }
    }

    pub fn transport(&self) -> &Arc<Transport> {
        &self.transport
    }

    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub fn get(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn post(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn put(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::PUT, url)
    }

    pub fn patch(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::PATCH, url)
    }

    pub fn delete(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }

    pub fn head(&self, url: impl Into<String>) -> RequestBuilder {
        self.request(Method::HEAD, url)
    }

    /// Dispatch `method` explicitly.
    pub fn request(&self, method: Method, url: impl Into<String>) -> RequestBuilder {
        RequestBuilder {
            client: self.clone(),
            method,
            url: url.into(),
            headers: header::HeaderMap::new(),
            body: Body::empty(),
            timeout: None,
            error: None,
        }
    }
}

/// Minimal builder: only the knobs the engine needs.
#[derive(Default)]
pub struct ClientBuilder {
    timeout: Option<Duration>,
}

impl ClientBuilder {
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn build(self) -> Result<Client, Error> {
        let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        let https = builder.build()?;
        // A standalone client has no SQLite profile: it is HTTPS-only (used for
        // the pre-login `/api/server-info` probe). The engine wires its client
        // to a real transport through `with_transport`.
        let transport = Transport::https_only(https.clone());
        Ok(Client { https, transport })
    }
}

/// Keep the QUIC stream type visibly usable as a socket for hyper/tungstenite.
#[allow(dead_code)]
fn _assert_quic_stream() {
    fn accepts<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>() {}
    accepts::<messeger_transport::QuicBiStream>();
}
