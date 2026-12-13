//! Anti-DPI transport.
//!
//! The relay stays reachable when plain HTTPS/WSS to port 443 is throttled or
//! blocked. Two independent layers are stacked:
//!
//! 1. [`obfs::ObfuscatedUdpSocket`] — every QUIC datagram is wrapped into an
//!    AEAD-encrypted, randomly padded UDP packet. On the wire there is no QUIC
//!    magic, version or SNI: only uniform-looking random bytes.
//! 2. [`quic`] — a QUIC endpoint with a self-signed certificate that clients
//!    pin by BLAKE3 fingerprint. No system CA store is involved, so a MITM proxy
//!    with a trusted root cannot transparently intercept it.
//!
//! [`stream::QuicBiStream`] adapts a QUIC bidirectional stream to
//! [`tokio::io::AsyncRead`] + [`tokio::io::AsyncWrite`], which lets `hyper`
//! speak ordinary HTTP/1.1 (REST, media uploads/downloads) and
//! `tokio-tungstenite` speak WebSocket over the same connection.

pub mod http;
pub mod obfs;
pub mod quic;
pub mod stream;

pub use http::{HttpError, QuicHttpClient};
pub use obfs::{
    decode_packet, encode_packet, ObfuscatedUdpSocket, MAX_PACKET, MAX_PADDING, MAX_WIRE_PAYLOAD,
    MIN_PADDING, PACKET_OVERHEAD, SALT_LEN,
};
pub use quic::{
    client_config, client_endpoint, connect, generate_identity, parse_fingerprint_hex,
    parse_key_hex, server_endpoint, ServerIdentity, TransportError, ALPN,
};
pub use stream::QuicBiStream;
