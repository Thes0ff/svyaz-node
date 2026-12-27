//! Which road the client takes to the relay.
//!
//! Two front doors exist on the server side and they speak the same HTTP:
//!
//! * **HTTPS/WSS 443** — ordinary `reqwest` + `tokio-tungstenite`. Always
//!   available, and the only one a browser/PWA can use.
//! * **Obfuscated QUIC (anti-DPI)** — `hyper` HTTP/1.1 and `tokio-tungstenite`
//!   tunnelled through a QUIC connection whose datagrams are AEAD-wrapped into
//!   random-looking UDP packets (see `messeger-transport`). Unusable by an
//!   active prober without the transport PSK.
//!
//! [`TransportMode::Auto`] (the default) tries the cached QUIC endpoint first
//! and silently falls back to HTTPS when UDP is blocked; the two other modes
//! pin one transport. Discovery lives in `GET /api/transport` and is cached in
//! local SQLite, so a later HTTPS/WSS block does not need a fresh bootstrap.

use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::{Sink, Stream};
use messeger_transport::{
    client_config, client_endpoint, connect, parse_fingerprint_hex, parse_key_hex,
    ObfuscatedUdpSocket, QuicBiStream,
};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::db::ClientDb;
use crate::engine::{ws_base, EngineError, EngineEvent};

/// SQLite setting holding the user's choice.
pub const SETTING_MODE: &str = "transport_mode";
/// SQLite setting holding the cached `GET /api/transport` answer.
pub const SETTING_DPI_CONFIG: &str = "transport_dpi_config";

/// A QUIC handshake that needs longer than this is treated as blocked; the
/// HTTPS front door answers in a few milliseconds on the same link.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(2700);
/// `auto` stays on HTTPS for this long after a failed UDP attempt, so a blocked
/// network does not pay the 2.7 s handshake on every single request.
const FAILURE_BACKOFF: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    /// Anti-DPI first, HTTPS/WSS 443 as the fallback.
    #[default]
    Auto,
    /// Anti-DPI only: never fall back, report an error instead.
    DpiQuic,
    /// HTTPS/WSS 443 only.
    Https,
}

impl TransportMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::DpiQuic => "dpi_quic",
            Self::Https => "https",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "auto" => Some(Self::Auto),
            "dpi_quic" => Some(Self::DpiQuic),
            "https" => Some(Self::Https),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => crate::i18n::text("Авто (QUIC → HTTPS)", "Automatic (QUIC → HTTPS)"),
            Self::DpiQuic => crate::i18n::text("Только QUIC (UDP)", "QUIC only (UDP)"),
            Self::Https => crate::i18n::text("Только HTTPS", "HTTPS only"),
        }
    }
}

/// What the last successful request actually used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveTransport {
    Disconnected,
    Https,
    DpiQuic,
}

impl ActiveTransport {
    fn as_u8(self) -> u8 {
        match self {
            Self::Disconnected => 0,
            Self::Https => 1,
            Self::DpiQuic => 2,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Https,
            2 => Self::DpiQuic,
            _ => Self::Disconnected,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => crate::i18n::text("Нет подключения", "Disconnected"),
            Self::Https => crate::i18n::text("HTTPS (резерв)", "HTTPS (fallback)"),
            Self::DpiQuic => "QUIC (UDP)",
        }
    }
}

/// Everything a client needs to dial the obfuscated UDP listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpiConfig {
    pub host: String,
    pub udp_port: u16,
    pub key_hex: String,
    pub cert_blake3: String,
}

/// Payload of `get_transport_settings` (Tauri command and web stub).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportSettings {
    pub mode: TransportMode,
    pub active_transport: ActiveTransport,
    /// The relay publishes an obfuscated UDP listener (cached discovery).
    pub server_dpi_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port: Option<u16>,
}

#[derive(Default)]
struct QuicSlot {
    endpoint: Option<quinn::Endpoint>,
    connection: Option<quinn::Connection>,
}

#[derive(Default)]
struct Failures {
    /// Consecutive failed QUIC attempts; drives the backoff window.
    count: u32,
    retry_at: Option<Instant>,
}

/// Owns the selected mode, the cached discovery answer and the live QUIC
/// connection. Shared by every clone of [`crate::http::Client`].
pub struct Transport {
    /// `None` for the standalone HTTPS-only client (login screen probe).
    db: Option<Arc<ClientDb>>,
    mode: RwLock<TransportMode>,
    config: RwLock<Option<DpiConfig>>,
    active: AtomicU8,
    events: tokio::sync::broadcast::Sender<EngineEvent>,
    slot: AsyncMutex<QuicSlot>,
    failures: Mutex<Failures>,
    /// Plain HTTPS client used for discovery and as the fallback path.
    https: reqwest::Client,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("mode", &self.mode())
            .field("active", &self.active())
            .field("dpi_configured", &self.config().is_some())
            .finish_non_exhaustive()
    }
}

impl Transport {
    pub fn new(
        db: Arc<ClientDb>,
        events: tokio::sync::broadcast::Sender<EngineEvent>,
        https: reqwest::Client,
    ) -> Arc<Self> {
        let mode = db
            .get_setting(SETTING_MODE)
            .ok()
            .flatten()
            .and_then(|raw| TransportMode::parse(&raw))
            .unwrap_or_default();
        let config = db
            .get_setting(SETTING_DPI_CONFIG)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<DpiConfig>(&raw).ok())
            .filter(|cfg| !cfg.host.is_empty() && cfg.key_hex.len() == 64);
        Arc::new(Self {
            db: Some(db),
            mode: RwLock::new(mode),
            config: RwLock::new(config),
            active: AtomicU8::new(ActiveTransport::Disconnected.as_u8()),
            events,
            slot: AsyncMutex::new(QuicSlot::default()),
            failures: Mutex::new(Failures::default()),
            https,
        })
    }

    /// Standalone HTTPS-only transport (no SQLite profile), used before login.
    pub fn https_only(https: reqwest::Client) -> Arc<Self> {
        Arc::new(Self {
            db: None,
            mode: RwLock::new(TransportMode::Https),
            config: RwLock::new(None),
            active: AtomicU8::new(ActiveTransport::Disconnected.as_u8()),
            events: tokio::sync::broadcast::channel(8).0,
            slot: AsyncMutex::new(QuicSlot::default()),
            failures: Mutex::new(Failures::default()),
            https,
        })
    }

    pub fn https_client(&self) -> &reqwest::Client {
        &self.https
    }

    pub fn mode(&self) -> TransportMode {
        *self.mode.read().unwrap_or_else(|p| p.into_inner())
    }

    pub fn config(&self) -> Option<DpiConfig> {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn active(&self) -> ActiveTransport {
        ActiveTransport::from_u8(self.active.load(Ordering::SeqCst))
    }

    pub fn settings(&self) -> TransportSettings {
        let config = self.config();
        TransportSettings {
            mode: self.mode(),
            active_transport: self.active(),
            server_dpi_available: config.is_some(),
            rtt_ms: config.as_ref().and_then(|_| self.rtt_ms()),
            udp_port: config.as_ref().map(|cfg| cfg.udp_port),
        }
    }

    fn rtt_ms(&self) -> Option<u64> {
        let slot = self.slot.try_lock().ok()?;
        slot.connection
            .as_ref()
            .map(|conn| conn.rtt().as_millis().min(u128::from(u64::MAX)) as u64)
    }

    /// Record which front door served the last request; emits an event on
    /// change so the UI indicator switches without polling.
    pub fn mark_active(&self, active: ActiveTransport) {
        let previous = self.active.swap(active.as_u8(), Ordering::SeqCst);
        if previous != active.as_u8() {
            self.emit_current();
        }
    }

    fn emit_current(&self) {
        let _ = self.events.send(EngineEvent::TransportChanged {
            active_transport: self.active(),
            mode: self.mode(),
            rtt_ms: self.rtt_ms(),
        });
    }

    /// True while `auto` deliberately stays on HTTPS after a failed attempt.
    pub fn backing_off(&self) -> bool {
        let failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        match failures.retry_at {
            Some(at) => Instant::now() < at,
            None => false,
        }
    }

    pub fn note_quic_failure(&self) {
        let mut failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        failures.count = failures.count.saturating_add(1);
        let backoff = FAILURE_BACKOFF * failures.count.min(4);
        failures.retry_at = Some(Instant::now() + backoff);
        drop(failures);
        // A dead connection must not be reused on the next attempt.
        self.clear_connection();
        if self.active() == ActiveTransport::DpiQuic {
            self.mark_active(ActiveTransport::Disconnected);
        }
    }

    pub fn note_quic_success(&self) {
        let mut failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        failures.count = 0;
        failures.retry_at = None;
    }

    /// Drop the QUIC endpoint. Best effort: if a handshake is in flight the
    /// slot is busy and the connection is closed by the caller's failure path.
    pub fn clear_connection(&self) {
        if let Ok(mut slot) = self.slot.try_lock() {
            if let Some(conn) = slot.connection.take() {
                conn.close(0u32.into(), b"svyaz");
            }
            slot.endpoint = None;
        }
    }

    /// Persist the user's choice. Switching to HTTPS drops the QUIC socket so
    /// nothing keeps sending padded UDP behind the user's back.
    pub async fn set_mode(&self, mode: TransportMode) -> Result<(), EngineError> {
        if let Some(db) = &self.db {
            db.set_setting(SETTING_MODE, mode.as_str())?;
        }
        *self.mode.write().unwrap_or_else(|p| p.into_inner()) = mode;
        {
            let mut failures = self.failures.lock().unwrap_or_else(|p| p.into_inner());
            failures.count = 0;
            failures.retry_at = None;
        }
        if mode == TransportMode::Https {
            let mut slot = self.slot.lock().await;
            if let Some(conn) = slot.connection.take() {
                conn.close(0u32.into(), b"https-only");
            }
            slot.endpoint = None;
        }
        let active = match mode {
            TransportMode::Https => ActiveTransport::Disconnected,
            _ => self.active(),
        };
        self.mark_active(active);
        self.emit_current();
        Ok(())
    }

    /// Re-read `GET /api/transport` over HTTPS and cache the answer. Returns
    /// whether the relay now advertises an obfuscated UDP listener.
    pub async fn refresh(&self, server_url: &str) -> Result<bool, EngineError> {
        crate::node_url::node_base(server_url)?;
        let url = format!("{}/api/transport", server_url.trim_end_matches('/'));
        let response = self
            .https
            .get(url)
            .timeout(Duration::from_secs(8))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(EngineError::Api {
                code: response.status().as_u16().to_string(),
                message: crate::i18n::text(
                    "не удалось получить настройки транспорта",
                    "Failed to load transport settings",
                )
                .into(),
            });
        }
        let info: messeger_shared::TransportInfo = response.json().await?;
        let config = match (
            info.enabled,
            info.host,
            info.udp_port,
            info.key_hex,
            info.cert_blake3,
        ) {
            (true, Some(host), Some(udp_port), Some(key_hex), Some(cert_blake3))
                if !host.trim().is_empty() && key_hex.len() == 64 && cert_blake3.len() == 64 =>
            {
                Some(DpiConfig {
                    host: host.trim().to_string(),
                    udp_port,
                    key_hex,
                    cert_blake3,
                })
            }
            _ => None,
        };
        let available = config.is_some();
        match config {
            Some(config) => {
                if let Some(db) = &self.db {
                    let encoded = serde_json::to_string(&config).map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("настройки транспорта", "Transport settings")
                        ))
                    })?;
                    db.set_setting(SETTING_DPI_CONFIG, &encoded)?;
                }
                let changed = self.config() != Some(config.clone());
                *self.config.write().unwrap_or_else(|p| p.into_inner()) = Some(config);
                if changed {
                    // A new certificate/port invalidates the live connection.
                    self.clear_connection();
                }
            }
            None => {
                if let Some(db) = &self.db {
                    let _ = db.delete_setting(SETTING_DPI_CONFIG);
                }
                *self.config.write().unwrap_or_else(|p| p.into_inner()) = None;
                self.clear_connection();
            }
        }
        self.emit_current();
        Ok(available)
    }

    /// Forget the cached discovery (logout: it is relay-specific but not a
    /// secret; keeping it would only add a stale dial on the next account).
    pub fn forget(&self) {
        if let Some(db) = &self.db {
            let _ = db.delete_setting(SETTING_DPI_CONFIG);
        }
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = None;
        self.clear_connection();
        self.mark_active(ActiveTransport::Disconnected);
    }

    /// Dial (or reuse) the obfuscated QUIC connection.
    pub async fn connection(&self, config: &DpiConfig) -> Result<quinn::Connection, EngineError> {
        let mut slot = self.slot.lock().await;
        if let Some(conn) = slot.connection.as_ref() {
            if conn.close_reason().is_none() {
                return Ok(conn.clone());
            }
        }
        slot.connection = None;

        let key = parse_key_hex(&config.key_hex).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("UDP-транспорт, ключ", "UDP transport key")
            ))
        })?;
        if slot.endpoint.is_none() {
            let socket =
                ObfuscatedUdpSocket::bind("0.0.0.0:0".parse().expect("valid bind addr"), key)
                    .await
                    .map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("UDP-транспорт, сокет", "UDP transport socket")
                        ))
                    })?;
            let endpoint = client_endpoint(socket).map_err(|e| {
                EngineError::Other(format!(
                    "{}: {e}",
                    crate::i18n::text("UDP-транспорт, endpoint", "UDP transport endpoint")
                ))
            })?;
            slot.endpoint = Some(endpoint);
        }
        let endpoint = slot
            .endpoint
            .as_ref()
            .expect("endpoint was just installed")
            .clone();
        let pin = parse_fingerprint_hex(&config.cert_blake3).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("UDP-транспорт, сертификат", "UDP transport certificate")
            ))
        })?;
        let tls = client_config(pin).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("UDP-транспорт, TLS", "UDP transport TLS")
            ))
        })?;
        let addr = resolve(&config.host, config.udp_port).await?;
        let attempt = tokio::time::timeout(HANDSHAKE_TIMEOUT, connect(&endpoint, &tls, addr)).await;
        let conn = match attempt {
            Ok(Ok(conn)) => conn,
            Ok(Err(error)) => {
                slot.endpoint = None;
                return Err(EngineError::Other(format!(
                    "{}: {error}",
                    crate::i18n::text("UDP-транспорт", "UDP transport")
                )));
            }
            Err(_) => {
                slot.endpoint = None;
                return Err(EngineError::Other(
                    crate::i18n::text(
                        "UDP-транспорт: UDP не отвечает (таймаут)",
                        "UDP transport: UDP did not respond (timed out)",
                    )
                    .into(),
                ));
            }
        };
        slot.connection = Some(conn.clone());
        Ok(conn)
    }

    /// WebSocket through the obfuscated QUIC transport: one extra bidirectional
    /// stream of the same connection, so REST catch-up and signalling share the
    /// handshake and migrate together when the network changes.
    pub async fn connect_ws(
        &self,
        base: &str,
    ) -> Result<WebSocketStream<QuicBiStream>, EngineError> {
        let config = self.config().ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text(
                    "UDP-транспорт: нет сохранённой конфигурации",
                    "UDP transport: saved configuration is missing",
                )
                .into(),
            )
        })?;
        let conn = self.connection(&config).await?;
        let (send, recv) = conn.open_bi().await.map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("UDP-транспорт, поток", "UDP transport stream")
            ))
        })?;
        let url = format!("{}/ws", ws_base(base));
        let (socket, _response) =
            tokio_tungstenite::client_async(url, QuicBiStream::new(send, recv))
                .await
                .map_err(|e| EngineError::Other(format!("ws connect: {e}")))?;
        Ok(socket)
    }
}

async fn resolve(host: &str, port: u16) -> Result<std::net::SocketAddr, EngineError> {
    if let Ok(ip) = host.trim().parse::<std::net::IpAddr>() {
        return Ok(std::net::SocketAddr::new(ip, port));
    }
    tokio::net::lookup_host((host.trim(), port))
        .await
        .map_err(|e| {
            EngineError::Other(format!(
                "{} {host}: {e}",
                crate::i18n::text("UDP-транспорт", "UDP transport")
            ))
        })?
        .next()
        .ok_or_else(|| {
            EngineError::Other(format!(
                "{}: {host} {}",
                crate::i18n::text("UDP-транспорт", "UDP transport"),
                crate::i18n::text("не разрешается", "cannot be resolved")
            ))
        })
}

/// WebSocket over HTTPS (TCP + TLS), the universal fallback.
pub type HttpsWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// One socket type for both transports, so [`crate::engine`] reads frames the
/// same way whichever front door is live.
pub enum TransportWs {
    /// Boxed: the tungstenite TLS socket is ~1.4 KB, the QUIC one ~340 B.
    Https(Box<HttpsWs>),
    Quic(Box<WebSocketStream<QuicBiStream>>),
}

impl TransportWs {
    pub fn is_quic(&self) -> bool {
        matches!(self, Self::Quic(_))
    }
}

impl Stream for TransportWs {
    type Item = Result<Message, tokio_tungstenite::tungstenite::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.get_mut() {
            Self::Https(socket) => Pin::new(socket.as_mut()).poll_next(cx),
            Self::Quic(socket) => Pin::new(socket.as_mut()).poll_next(cx),
        }
    }
}

impl Sink<Message> for TransportWs {
    type Error = tokio_tungstenite::tungstenite::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Https(socket) => Pin::new(socket.as_mut()).poll_ready(cx),
            Self::Quic(socket) => Pin::new(socket.as_mut()).poll_ready(cx),
        }
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        match self.get_mut() {
            Self::Https(socket) => Pin::new(socket.as_mut()).start_send(item),
            Self::Quic(socket) => Pin::new(socket.as_mut()).start_send(item),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Https(socket) => Pin::new(socket.as_mut()).poll_flush(cx),
            Self::Quic(socket) => Pin::new(socket.as_mut()).poll_flush(cx),
        }
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Https(socket) => Pin::new(socket.as_mut()).poll_close(cx),
            Self::Quic(socket) => Pin::new(socket.as_mut()).poll_close(cx),
        }
    }
}
