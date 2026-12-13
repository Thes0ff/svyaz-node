//! Obfuscated UDP socket for [`quinn`].
//!
//! # Wire format
//!
//! ```text
//! [ salt / nonce : 12 bytes ][ AEAD ciphertext (tag 16) ]
//! ciphertext = ChaCha20-Poly1305(
//!     key   = 32-byte transport PSK,
//!     nonce = salt,
//!     plain = [ pad_len : u8 ][ QUIC payload ][ padding : pad_len random bytes ]
//! )
//! ```
//!
//! * `pad_len` is uniformly random in `8..=64`, but the whole datagram is capped
//!   at [`MAX_PACKET`] bytes. Near-MTU QUIC packets therefore get the smallest
//!   legal padding that still keeps the datagram under the cap.
//! * Every datagram gets a fresh random salt, so two identical QUIC packets look
//!   different on the wire.
//! * A packet that fails authentication, has a wrong key, a bad length or a bad
//!   pad byte is **silently dropped**: no ICMP, no RST, no reply, not even an
//!   error to the caller. An active prober that sprays UDP at the port gets
//!   nothing back and learns only that the port discards traffic, exactly like
//!   a closed UDP port or an unrelated service.
//! * There is no QUIC long-header magic (`0xC0..0xCF`), version or SNI visible
//!   in plaintext: the first byte is part of the random salt.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use rand::rngs::OsRng;
use rand::RngCore;

/// Random per-packet salt / ChaCha20 nonce length.
pub const SALT_LEN: usize = 12;
/// Poly1305 authentication tag length.
const TAG_LEN: usize = 16;
/// `pad_len` byte + salt + tag.
pub const PACKET_OVERHEAD: usize = SALT_LEN + 1 + TAG_LEN;
/// Smallest random padding added to every packet.
pub const MIN_PADDING: usize = 8;
/// Largest random padding added to every packet.
pub const MAX_PADDING: usize = 64;
/// Hard cap of one UDP datagram on the wire.
pub const MAX_PACKET: usize = 1240;
/// Largest QUIC payload that still leaves room for the minimum padding.
pub const MAX_WIRE_PAYLOAD: usize = MAX_PACKET - PACKET_OVERHEAD - MIN_PADDING;

/// Largest datagram the wrapped socket may receive into (slightly above
/// [`MAX_PACKET`] so an oversized packet is decrypted-and-rejected rather than
/// truncated into a bogus success).
const RECV_BUF: usize = 2048;

fn random_below(bound: usize) -> usize {
    debug_assert!(bound > 0);
    (OsRng.next_u32() as usize) % bound
}

fn cipher_for(key: &[u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(key))
}

/// Wrap one QUIC payload into a random-looking, padded, authenticated datagram.
/// Returns `None` when the payload is empty or too large to fit the cap.
pub fn encode_packet(key: &[u8; 32], payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_WIRE_PAYLOAD {
        return None;
    }
    let budget = MAX_PACKET - PACKET_OVERHEAD - payload.len();
    // `payload <= MAX_WIRE_PAYLOAD` guarantees `budget >= MIN_PADDING`.
    let upper = budget.clamp(MIN_PADDING, MAX_PADDING);
    let pad = MIN_PADDING + random_below(upper - MIN_PADDING + 1);

    let mut plain = Vec::with_capacity(1 + payload.len() + pad);
    plain.push(pad as u8);
    plain.extend_from_slice(payload);
    let start = plain.len();
    plain.resize(start + pad, 0);
    OsRng.fill_bytes(&mut plain[start..]);

    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);

    let cipher = cipher_for(key);
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&salt), plain.as_ref())
        .ok()?;

    let mut packet = Vec::with_capacity(SALT_LEN + ciphertext.len());
    packet.extend_from_slice(&salt);
    packet.extend_from_slice(&ciphertext);
    Some(packet)
}

/// Authenticate and unwrap one datagram into `out`. Every failure mode returns
/// `None`; the caller must drop the packet without answering.
pub fn decode_packet(key: &[u8; 32], packet: &[u8], out: &mut [u8]) -> Option<usize> {
    if packet.len() < PACKET_OVERHEAD + MIN_PADDING {
        return None;
    }
    let (salt, ciphertext) = packet.split_at(SALT_LEN);
    let cipher = cipher_for(key);
    let plain = cipher.decrypt(Nonce::from_slice(salt), ciphertext).ok()?;
    let pad = *plain.first()? as usize;
    let body = plain.len().checked_sub(1 + pad)?;
    if body == 0 || body > out.len() {
        return None;
    }
    out[..body].copy_from_slice(&plain[1..1 + body]);
    Some(body)
}

/// A UDP socket that transparently encrypts, pads and authenticates every QUIC
/// datagram in both directions.
pub struct ObfuscatedUdpSocket {
    inner: tokio::net::UdpSocket,
    cipher: ChaCha20Poly1305,
    recv_buf: Mutex<Vec<u8>>,
    dropped: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
}

impl std::fmt::Debug for ObfuscatedUdpSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObfuscatedUdpSocket")
            .field("local", &self.inner.local_addr().ok())
            .field("sent", &self.sent.load(Ordering::Relaxed))
            .field("received", &self.received.load(Ordering::Relaxed))
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish()
    }
}

impl ObfuscatedUdpSocket {
    /// Bind a UDP socket and wrap it.
    pub async fn bind(addr: SocketAddr, key: [u8; 32]) -> io::Result<Arc<Self>> {
        let inner = tokio::net::UdpSocket::bind(addr).await?;
        Ok(Self::wrap(inner, key))
    }

    /// Wrap an already-bound socket (useful when the caller needs the port
    /// before handing it to quinn).
    pub fn wrap(inner: tokio::net::UdpSocket, key: [u8; 32]) -> Arc<Self> {
        Arc::new(Self {
            inner,
            cipher: cipher_for(&key),
            recv_buf: Mutex::new(vec![0u8; RECV_BUF]),
            dropped: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    /// Packets rejected by the AEAD/length checks so far. Debugging only: a
    /// prober that never guesses the key just increments this counter.
    pub fn dropped_packets(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn sent_packets(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    pub fn received_packets(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    fn seal_for(&self, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.is_empty() || payload.len() > MAX_WIRE_PAYLOAD {
            return None;
        }
        let budget = MAX_PACKET - PACKET_OVERHEAD - payload.len();
        let upper = budget.clamp(MIN_PADDING, MAX_PADDING);
        let pad = MIN_PADDING + random_below(upper - MIN_PADDING + 1);

        let mut plain = Vec::with_capacity(1 + payload.len() + pad);
        plain.push(pad as u8);
        plain.extend_from_slice(payload);
        let start = plain.len();
        plain.resize(start + pad, 0);
        OsRng.fill_bytes(&mut plain[start..]);

        let mut salt = [0u8; SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        let ciphertext = self
            .cipher
            .encrypt(Nonce::from_slice(&salt), plain.as_ref())
            .ok()?;

        let mut packet = Vec::with_capacity(SALT_LEN + ciphertext.len());
        packet.extend_from_slice(&salt);
        packet.extend_from_slice(&ciphertext);
        Some(packet)
    }

    fn open_into(&self, packet: &[u8], out: &mut [u8]) -> Option<usize> {
        if packet.len() < PACKET_OVERHEAD + MIN_PADDING {
            return None;
        }
        let (salt, ciphertext) = packet.split_at(SALT_LEN);
        let plain = self
            .cipher
            .decrypt(Nonce::from_slice(salt), ciphertext)
            .ok()?;
        let pad = *plain.first()? as usize;
        let body = plain.len().checked_sub(1 + pad)?;
        if body == 0 || body > out.len() {
            return None;
        }
        out[..body].copy_from_slice(&plain[1..1 + body]);
        Some(body)
    }
}

impl AsyncUdpSocket for ObfuscatedUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(SocketPoller { socket: self })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let Some(packet) = self.seal_for(transmit.contents) else {
            // A datagram that cannot be wrapped is dropped exactly like an
            // over-size UDP write: quinn will retry with a smaller MTU.
            return Ok(());
        };
        match self.inner.try_send_to(&packet, transmit.destination) {
            Ok(_) => {
                self.sent.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) => Err(e),
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [std::io::IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if bufs.is_empty() || meta.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut scratch = self.recv_buf.lock().unwrap_or_else(|p| p.into_inner());
        let mut count = 0usize;
        loop {
            if count == bufs.len() || count == meta.len() {
                return Poll::Ready(Ok(count));
            }
            let mut read_buf = tokio::io::ReadBuf::new(&mut scratch[..]);
            match self.inner.poll_recv_from(cx, &mut read_buf) {
                Poll::Ready(Ok(addr)) => {
                    let n = read_buf.filled().len();
                    let dst = &mut bufs[count];
                    match self.open_into(&read_buf.filled()[..n], dst) {
                        Some(len) => {
                            self.received.fetch_add(1, Ordering::Relaxed);
                            meta[count] = RecvMeta {
                                addr,
                                len,
                                stride: len,
                                dst_ip: None,
                                ecn: None,
                            };
                            count += 1;
                        }
                        None => {
                            self.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                Poll::Ready(Err(e)) => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    return Poll::Ready(Err(e));
                }
                Poll::Pending => {
                    if count > 0 {
                        return Poll::Ready(Ok(count));
                    }
                    return Poll::Pending;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

struct SocketPoller {
    socket: Arc<ObfuscatedUdpSocket>,
}

impl std::fmt::Debug for SocketPoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketPoller").finish_non_exhaustive()
    }
}

impl UdpPoller for SocketPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.socket.inner.poll_send_ready(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_payload_and_randomizes_wire_bytes() {
        let key = [7u8; 32];
        let payload = b"GET /api/health HTTP/1.1\r\nHost: svyaz\r\n\r\n";
        let first = encode_packet(&key, payload).expect("packet");
        let second = encode_packet(&key, payload).expect("packet");
        assert_ne!(first, second, "fresh salt must change the wire bytes");
        assert!(
            !first.windows(payload.len()).any(|w| w == payload),
            "plaintext must not appear on the wire"
        );

        let mut out = vec![0u8; 2048];
        let len = decode_packet(&key, &first, &mut out).expect("decode");
        assert_eq!(&out[..len], payload);
    }

    #[test]
    fn padding_varies_and_datagrams_stay_under_the_cap() {
        let key = [9u8; 32];
        let payload = vec![0x5Au8; 64];
        let mut sizes = std::collections::BTreeSet::new();
        for _ in 0..64 {
            let packet = encode_packet(&key, &payload).expect("packet");
            assert!(packet.len() <= MAX_PACKET, "wire size {}", packet.len());
            assert!(packet.len() >= PACKET_OVERHEAD + MIN_PADDING + payload.len());
            sizes.insert(packet.len());
        }
        assert!(
            sizes.len() > 1,
            "random padding must produce varying datagram sizes"
        );
    }

    #[test]
    fn near_mtu_packets_keep_the_minimum_padding_inside_the_cap() {
        let key = [1u8; 32];
        // The client Initial flight is padded to 1200 bytes by QUIC.
        let payload = vec![0u8; 1200];
        let packet = encode_packet(&key, &payload).expect("packet");
        assert!(packet.len() <= MAX_PACKET);
        assert!(packet.len() >= PACKET_OVERHEAD + MIN_PADDING + payload.len());
        let mut out = vec![0u8; 2048];
        assert_eq!(decode_packet(&key, &packet, &mut out), Some(payload.len()));
    }

    #[test]
    fn wrong_key_and_tampering_are_silently_rejected() {
        let key = [3u8; 32];
        let packet = encode_packet(&key, b"relay-frame").expect("packet");
        let mut out = vec![0u8; 2048];

        assert_eq!(decode_packet(&[4u8; 32], &packet, &mut out), None);
        for index in [0usize, 5, SALT_LEN, packet.len() - 1] {
            let mut broken = packet.clone();
            broken[index] ^= 0x40;
            assert_eq!(decode_packet(&key, &broken, &mut out), None);
        }
        assert_eq!(
            decode_packet(&key, &packet[..packet.len() - 1], &mut out),
            None
        );
        assert_eq!(decode_packet(&key, &packet[..10], &mut out), None);
    }

    #[test]
    fn first_wire_byte_does_not_look_like_a_quic_long_header() {
        // QUIC long headers use 0b1100xxxx; a random salt byte must not be
        // constrained to that pattern.
        let key = [5u8; 32];
        let mut quic_like = 0;
        for _ in 0..256 {
            let packet = encode_packet(&key, b"x").expect("packet");
            if packet[0] & 0xF0 == 0xC0 {
                quic_like += 1;
            }
        }
        // ~1/16 of uniform bytes match by chance; 256 samples scoring > 60
        // would mean the first byte is not random.
        assert!(quic_like < 60, "salt is not uniform: {quic_like}");
    }

    /// Poll the socket once so it processes (and silently drops) whatever is
    /// queued. quinn normally drives this loop; here we drive it by hand.
    async fn drain_once(socket: &ObfuscatedUdpSocket) {
        let mut storage = [0u8; 2048];
        let mut meta = [quinn::udp::RecvMeta {
            addr: "127.0.0.1:0".parse().unwrap(),
            len: 0,
            stride: 0,
            dst_ip: None,
            ecn: None,
        }];
        std::future::poll_fn(|cx| {
            let mut bufs = [std::io::IoSliceMut::new(&mut storage)];
            let _ = AsyncUdpSocket::poll_recv(socket, cx, &mut bufs, &mut meta);
            Poll::Ready(())
        })
        .await;
    }

    #[tokio::test]
    async fn socket_drops_garbage_without_answering() {
        let server = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), [8u8; 32])
            .await
            .unwrap();
        let caller = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();

        caller
            .send_to(b"GET / HTTP/1.1\r\nHost: probe\r\n\r\n", addr)
            .await
            .unwrap();
        caller.send_to(&[0u8; 1200], addr).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        drain_once(&server).await;

        let mut buf = [0u8; 64];
        let answered = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            caller.recv_from(&mut buf),
        )
        .await;
        assert!(answered.is_err(), "server must not answer a failed decrypt");
        assert!(server.dropped_packets() >= 1);
    }

    #[tokio::test]
    async fn socket_sends_wrapped_packets_only() {
        let key = [6u8; 32];
        let server = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), key)
            .await
            .unwrap();
        let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();

        // Drive `try_send` directly through the quinn trait surface.
        let payload = b"hyper-request-bytes";
        let transmit = quinn::udp::Transmit {
            destination: peer_addr,
            ecn: None,
            contents: payload,
            segment_size: None,
            src_ip: None,
        };
        AsyncUdpSocket::try_send(&*server, &transmit).unwrap_or_else(|error| {
            assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{error}");
        });
        // The first `try_send` on a fresh socket may report `WouldBlock`; retry
        // until quinn's poller would normally report writability.
        let mut attempts = 0;
        while server.sent_packets() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            let _ = AsyncUdpSocket::try_send(&*server, &transmit);
            attempts += 1;
            assert!(attempts < 500, "socket never became writable");
        }

        let mut buf = [0u8; 2048];
        let (n, _) = peer.recv_from(&mut buf).await.unwrap();
        assert!(n >= PACKET_OVERHEAD + MIN_PADDING + payload.len());
        assert!(!buf[..n].windows(payload.len()).any(|w| w == payload));
        let mut out = [0u8; 2048];
        assert_eq!(
            decode_packet(&key, &buf[..n], &mut out),
            Some(payload.len())
        );
    }
}
