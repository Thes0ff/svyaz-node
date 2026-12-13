//! Pinned-certificate QUIC endpoints.
//!
//! The server uses a self-signed certificate generated on first start (or
//! restored from the data directory). Clients never consult the system CA store:
//! they accept exactly one certificate whose BLAKE3 fingerprint was published by
//! `/api/transport`. That makes a transparent MITM proxy with a trusted corporate
//! root impossible, and keeps the handshake independent of the public Web PKI.

use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, EndpointConfig, IdleTimeout, ServerConfig, TransportConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::obfs::ObfuscatedUdpSocket;

/// ALPN protocol id; also advertised in `/api/transport` as `protocol`.
pub const ALPN: &[u8] = b"svyaz-quic-v1";

/// DNS name inside the self-signed certificate. It is not used for validation
/// (the fingerprint is), only to satisfy the TLS API.
const CERT_NAME: &str = "svyaz-dpi";

/// QUIC payload budget: 1150 bytes inside the obfuscation envelope, which keeps
/// every datagram below [`crate::obfs::MAX_PACKET`] even when QUIC pads a client
/// Initial flight to 1200 bytes.
const QUIC_MTU: u16 = 1150;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls: {0}")]
    Tls(#[from] rustls::Error),
    #[error("certificate: {0}")]
    Certificate(String),
    #[error("quic connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("quic connection: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("{0}")]
    Other(String),
}

/// A self-signed server certificate and its private key, plus the fingerprint
/// clients pin.
#[derive(Clone)]
pub struct ServerIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub cert_blake3: [u8; 32],
}

impl std::fmt::Debug for ServerIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerIdentity")
            .field("cert_bytes", &self.cert_der.len())
            .field("cert_blake3", &hex::encode(self.cert_blake3))
            .finish_non_exhaustive()
    }
}

impl ServerIdentity {
    pub fn from_der(cert_der: Vec<u8>, key_der: Vec<u8>) -> Self {
        let cert_blake3 = *blake3::hash(&cert_der).as_bytes();
        Self {
            cert_der,
            key_der,
            cert_blake3,
        }
    }

    pub fn fingerprint_hex(&self) -> String {
        hex::encode(self.cert_blake3)
    }
}

/// Generate a fresh self-signed certificate. Pure Rust (`rcgen` + `ring`), so it
/// also runs on Android and on the musl VPS build.
pub fn generate_identity() -> Result<ServerIdentity, TransportError> {
    let key_pair = rcgen::KeyPair::generate()
        .map_err(|e| TransportError::Certificate(format!("keypair: {e}")))?;
    let mut params = rcgen::CertificateParams::new(vec![CERT_NAME.to_string()])
        .map_err(|e| TransportError::Certificate(format!("params: {e}")))?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, CERT_NAME);
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| TransportError::Certificate(format!("self-sign: {e}")))?;
    Ok(ServerIdentity::from_der(
        cert.der().to_vec(),
        key_pair.serialize_der(),
    ))
}

// `ring` is the only provider that cross-compiles cleanly to Windows MSVC,
// Android NDK and musl without CMake; post-quantum support is not needed here.
#[allow(deprecated)]
fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Transport tuning shared by both sides: 15 s keepalive, 45 s idle timeout,
/// datagram buffers for unreliable signalling and 256 concurrent HTTP/WS
/// streams. MTU discovery is off so a datagram never outgrows the obfuscation
/// envelope.
pub fn transport_config() -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.keep_alive_interval(Some(Duration::from_secs(15)));
    cfg.max_idle_timeout(Some(
        IdleTimeout::try_from(Duration::from_secs(45)).expect("45 s fits an idle timeout"),
    ));
    cfg.max_concurrent_bidi_streams(256u32.into());
    cfg.max_concurrent_uni_streams(16u32.into());
    cfg.datagram_send_buffer_size(64 * 1024);
    cfg.datagram_receive_buffer_size(Some(64 * 1024));
    cfg.initial_mtu(QUIC_MTU);
    cfg.min_mtu(QUIC_MTU);
    cfg.mtu_discovery_config(None);
    Arc::new(cfg)
}

/// Build a server endpoint over the obfuscated socket.
pub fn server_endpoint(
    socket: Arc<ObfuscatedUdpSocket>,
    identity: &ServerIdentity,
) -> Result<Endpoint, TransportError> {
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));

    let mut tls = rustls::ServerConfig::builder_with_provider(crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic = QuicServerConfig::try_from(tls)
        .map_err(|e| TransportError::Certificate(format!("QUIC server config: {e}")))?;
    let mut server = ServerConfig::with_crypto(Arc::new(quic));
    server.transport_config(transport_config());

    let socket: Arc<dyn quinn::AsyncUdpSocket> = socket;
    Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        Some(server),
        socket,
        Arc::new(quinn::TokioRuntime),
    )
    .map_err(TransportError::Io)
}

/// Build a client endpoint over the obfuscated socket. It carries no server
/// config: clients only ever dial out.
pub fn client_endpoint(socket: Arc<ObfuscatedUdpSocket>) -> Result<Endpoint, TransportError> {
    let socket: Arc<dyn quinn::AsyncUdpSocket> = socket;
    Endpoint::new_with_abstract_socket(
        EndpointConfig::default(),
        None,
        socket,
        Arc::new(quinn::TokioRuntime),
    )
    .map_err(TransportError::Io)
}

/// Trust exactly one certificate, identified by the BLAKE3 hash of its DER
/// bytes. The system trust store is never consulted.
#[derive(Debug)]
struct PinnedServerCert {
    expected: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = blake3::hash(end_entity.as_ref());
        if actual.as_bytes() == &self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Client configuration that only accepts the pinned certificate.
pub fn client_config(cert_blake3: [u8; 32]) -> Result<ClientConfig, TransportError> {
    let provider = crypto_provider();
    let verifier = Arc::new(PinnedServerCert {
        expected: cert_blake3,
        provider: provider.clone(),
    });
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let mut tls = tls;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic = QuicClientConfig::try_from(tls)
        .map_err(|e| TransportError::Certificate(format!("QUIC client config: {e}")))?;
    let mut cfg = ClientConfig::new(Arc::new(quic));
    cfg.transport_config(transport_config());
    Ok(cfg)
}

/// Parse a hexadecimal 32-byte transport key (64 hex characters).
pub fn parse_key_hex(raw: &str) -> Result<[u8; 32], TransportError> {
    let bytes =
        hex::decode(raw.trim()).map_err(|e| TransportError::Other(format!("key hex: {e}")))?;
    let key: [u8; 32] = bytes
        .try_into()
        .map_err(|_| TransportError::Other("transport key must be 32 bytes".into()))?;
    Ok(key)
}

/// Parse a 64-character BLAKE3 fingerprint into raw bytes.
pub fn parse_fingerprint_hex(raw: &str) -> Result<[u8; 32], TransportError> {
    parse_key_hex(raw)
}

/// Dial the relay and complete the QUIC + TLS handshake.
pub async fn connect(
    endpoint: &Endpoint,
    config: &ClientConfig,
    addr: std::net::SocketAddr,
) -> Result<quinn::Connection, TransportError> {
    Ok(endpoint
        .connect_with(config.clone(), addr, CERT_NAME)?
        .await?)
}
