//! Relay-side UDP transport for adaptive QUIC.
//!
//! The HTTP router is served **twice**: over TCP (plain HTTPS/WSS, the
//! fallback) and, when [`ServerConfig::dpi_udp_listen`] is set, over QUIC
//! tunneled through [`messeger_transport::ObfuscatedUdpSocket`]. Both front
//! doors reach the exact same [`axum::Router`], so REST, media `Range` uploads
//! and the `/ws` upgrade behave identically; nothing in the handlers knows
//! which transport delivered the request.
//!
//! The listener is opt-in: without `DPI_UDP_LISTEN` no UDP port is opened and
//! `/api/transport` reports `enabled: false`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::Router;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use messeger_shared::TransportInfo;
use messeger_transport::{server_endpoint, ObfuscatedUdpSocket, QuicBiStream, ServerIdentity};
use quinn::Endpoint;
use tokio::io::{AsyncRead, AsyncWrite};
use tower::ServiceExt;
use tracing::{debug, info};

use crate::{AppState, ServerConfig};

const KEY_FILE: &str = "dpi_transport.key";
const CERT_FILE: &str = "dpi_cert.der";
const CERT_KEY_FILE: &str = "dpi_cert.key";

/// Everything needed to advertise and serve the obfuscated QUIC transport.
pub struct DpiServer {
    /// Address the UDP socket was bound to (before the endpoint takes it over).
    pub listen_addr: SocketAddr,
    /// Actual bound UDP port (resolves `:0` in tests).
    pub udp_port: u16,
    pub public_host: String,
    pub public_port: u16,
    pub key: [u8; 32],
    pub identity: ServerIdentity,
    /// Handed to [`spawn`] once; keeping it here lets `build_state` bind
    /// synchronously (and therefore know the real port) without a runtime.
    socket: Mutex<Option<std::net::UdpSocket>>,
}

impl std::fmt::Debug for DpiServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DpiServer")
            .field("listen_addr", &self.listen_addr)
            .field("udp_port", &self.udp_port)
            .field("public_host", &self.public_host)
            .field("public_port", &self.public_port)
            // Never print `key`.
            .field("cert_blake3", &self.identity.fingerprint_hex())
            .finish_non_exhaustive()
    }
}

impl DpiServer {
    /// Public description served by `GET /api/transport`.
    pub fn info(&self) -> TransportInfo {
        TransportInfo {
            enabled: true,
            protocol: Some("svyaz-quic-v1".to_string()),
            host: Some(self.public_host.clone()),
            udp_port: Some(self.public_port),
            key_hex: Some(hex::encode(self.key)),
            cert_blake3: Some(self.identity.fingerprint_hex()),
        }
    }
}

/// Bind the UDP port (when configured) and load or create the PSK and
/// certificate. Called from `build_state`, before any async task starts.
pub fn prepare(config: &ServerConfig) -> Result<Option<Arc<DpiServer>>> {
    let Some(raw) = config.dpi_udp_listen.as_deref() else {
        return Ok(None);
    };
    let listen_addr = parse_listen(raw)?;
    let key = load_or_create_key(&config.data_dir, config.dpi_transport_key.as_deref())?;
    let identity = load_or_create_identity(&config.data_dir)?;

    let socket = std::net::UdpSocket::bind(listen_addr)
        .with_context(|| format!("bind adaptive QUIC UDP listener {listen_addr}"))?;
    socket
        .set_nonblocking(true)
        .context("make adaptive QUIC UDP listener non-blocking")?;
    let udp_port = socket.local_addr()?.port();
    let public_host = config
        .dpi_public_host
        .clone()
        .unwrap_or_else(|| host_from_url(&config.public_url));
    let public_port = config.dpi_public_port.unwrap_or(udp_port);

    info!(
        "[dpi] obfuscated QUIC listener on udp://{listen_addr} \
         (advertised {public_host}:{public_port}, cert blake3 {})",
        identity.fingerprint_hex()
    );

    Ok(Some(Arc::new(DpiServer {
        listen_addr,
        udp_port,
        public_host,
        public_port,
        key,
        identity,
        socket: Mutex::new(Some(socket)),
    })))
}

/// Convert the prepared socket into a quinn endpoint and run the accept loop.
/// No-op when the transport is disabled.
pub fn spawn(state: &Arc<AppState>, app: Router) -> Result<()> {
    let Some(dpi) = state.dpi.clone() else {
        return Ok(());
    };
    let std_socket = dpi
        .socket
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .context("adaptive QUIC UDP socket was already handed to the endpoint")?;
    let socket = tokio::net::UdpSocket::from_std(std_socket)
        .context("attach adaptive QUIC UDP socket to the tokio runtime")?;
    let socket = ObfuscatedUdpSocket::wrap(socket, dpi.key);
    let endpoint = server_endpoint(socket, &dpi.identity).map_err(|e| anyhow::anyhow!("{e}"))?;
    info!("[dpi] QUIC endpoint ready on udp://{}", dpi.listen_addr);
    tokio::spawn(accept_loop(endpoint, app));
    Ok(())
}

async fn accept_loop(endpoint: Endpoint, app: Router) {
    while let Some(incoming) = endpoint.accept().await {
        let app = app.clone();
        tokio::spawn(async move {
            match incoming.await {
                Ok(connection) => serve_connection(connection, app).await,
                Err(error) => debug!("[dpi] handshake failed: {error}"),
            }
        });
    }
}

async fn serve_connection(connection: quinn::Connection, app: Router) {
    let peer = connection.remote_address();
    // A QUIC connection multiplexes many HTTP requests; each bidirectional
    // stream is one independent HTTP/1.1 connection (and one WebSocket after
    // the upgrade).
    loop {
        let (send, recv) = match connection.accept_bi().await {
            Ok(stream) => stream,
            Err(_) => break,
        };
        let app = app.clone();
        tokio::spawn(async move {
            let stream = QuicBiStream::new(send, recv);
            if let Err(error) = serve_stream(stream, app, peer).await {
                debug!("[dpi] HTTP stream from {peer} ended: {error}");
            }
        });
    }
}

async fn serve_stream<S>(stream: S, app: Router, peer: SocketAddr) -> Result<(), hyper::Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
        let app = app.clone();
        async move {
            let (parts, body) = request.into_parts();
            let mut request = hyper::Request::from_parts(parts, axum::body::Body::new(body));
            // The rate limiter and `ClientIp` middleware expect the same
            // `ConnectInfo` axum::serve provides over TCP.
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
            let response = app
                .oneshot(request)
                .await
                .unwrap_or_else(|never| match never {});
            Ok::<_, std::convert::Infallible>(response)
        }
    });

    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        // Required for the `/ws` upgrade: without it hyper never hands the
        // byte stream to `WebSocketUpgrade::on_upgrade`.
        .with_upgrades()
        .await
}

fn parse_listen(raw: &str) -> Result<SocketAddr> {
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(port) = raw.parse::<u16>() {
        return Ok(SocketAddr::from(([0, 0, 0, 0], port)));
    }
    anyhow::bail!("DPI_UDP_LISTEN must be `host:port` or a port, got `{raw}`")
}

fn host_from_url(url: &str) -> String {
    let authority = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url);
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, _)) = rest.split_once(']') {
            return host.to_string();
        }
    }
    authority.split(':').next().unwrap_or(authority).to_string()
}

fn load_or_create_key(data_dir: &Path, env_key: Option<&str>) -> Result<[u8; 32]> {
    if let Some(raw) = env_key {
        return messeger_transport::quic::parse_key_hex(raw)
            .map_err(|e| anyhow::anyhow!("DPI_TRANSPORT_KEY: {e}"));
    }
    let path = data_dir.join(KEY_FILE);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(key) = messeger_transport::quic::parse_key_hex(raw.trim()) {
            return Ok(key);
        }
    }
    let mut key = [0u8; 32];
    use rand::RngCore;
    rand::rngs::OsRng.fill_bytes(&mut key);
    write_secret(&path, hex::encode(key).as_bytes())?;
    Ok(key)
}

fn load_or_create_identity(data_dir: &Path) -> Result<ServerIdentity> {
    let cert_path = data_dir.join(CERT_FILE);
    let key_path = data_dir.join(CERT_KEY_FILE);
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        if !cert.is_empty() && !key.is_empty() {
            return Ok(ServerIdentity::from_der(cert, key));
        }
    }
    let identity = messeger_transport::generate_identity()
        .map_err(|e| anyhow::anyhow!("generate adaptive QUIC certificate: {e}"))?;
    write_secret(&cert_path, &identity.cert_der)?;
    write_secret(&key_path, &identity.key_der)?;
    Ok(identity)
}

fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Default file path of the persisted transport key (diagnostics only; the key
/// itself is never logged or served).
pub fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join(KEY_FILE)
}
