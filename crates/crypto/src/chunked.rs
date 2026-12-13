//! Content-defined, authenticated chunking for media blobs.
//!
//! The relay never sees plaintext, so a chunked container must be fully
//! self-describing. The first bytes are the magic [`CHUNK_MAGIC`]; the header
//! carries the base nonce, the chunk count, the plaintext length and the BLAKE3
//! root, followed by `[u32 little-endian ciphertext length][ciphertext]` frames.
//!
//! Every frame is one independently authenticated XChaCha20-Poly1305 message:
//!
//! * nonce: the header base nonce with the last 8 bytes XORed with the
//!   big-endian chunk index, so a frame cannot be replayed at another position;
//! * AAD: magic + chunk index + final flag, so swapping, trimming or reordering
//!   frames fails authentication instead of silently truncating a file.
//!
//! [`decode_media`] accepts both this container and the legacy single-blob
//! format, which keeps every message written by 0.1.x readable.

use crate::secret::SecretBytes;
use crate::{decrypt_media_with_key, CryptoError, CryptoResult};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::rngs::OsRng;
use rand::RngCore;

/// Self-describing chunked-media format marker.
pub const CHUNK_MAGIC: [u8; 8] = *b"SVYZCH01";
/// Current container version.
pub const CHUNK_VERSION: u8 = 1;
/// FastCDC lower bound for a content-defined cut.
pub const CHUNK_MIN: u32 = 256 * 1024;
/// FastCDC expected chunk size.
pub const CHUNK_AVG: u32 = 512 * 1024;
/// FastCDC upper bound for a content-defined cut.
pub const CHUNK_MAX: u32 = 1024 * 1024;
/// AEAD tag appended to every frame.
pub const CHUNK_TAG_LEN: usize = 16;
/// Header: magic + version + base nonce + chunk count + plaintext size + root.
pub const CHUNK_HEADER_LEN: usize = 8 + 1 + 24 + 4 + 8 + 32;

fn chunk_nonce(base: &[u8; 24], index: u32) -> [u8; 24] {
    let mut nonce = *base;
    let idx = u64::from(index).to_be_bytes();
    for (i, byte) in idx.iter().enumerate() {
        nonce[16 + i] ^= byte;
    }
    nonce
}

fn chunk_aad(index: u32, is_final: bool) -> [u8; 13] {
    let mut aad = [0u8; 13];
    aad[..8].copy_from_slice(&CHUNK_MAGIC);
    aad[8..12].copy_from_slice(&index.to_le_bytes());
    aad[12] = u8::from(is_final);
    aad
}

fn cipher_for(key: &SecretBytes<32>) -> CryptoResult<XChaCha20Poly1305> {
    XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("media key: {e}")))
}

/// Split plaintext on content-defined boundaries (FastCDC).
///
/// The boundaries depend on the bytes, not on the offset in the stream, which
/// is what makes local deduplication useful across edited/re-encoded files.
pub fn split_fastcdc(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    fastcdc::v2020::FastCDC::new(data, CHUNK_MIN, CHUNK_AVG, CHUNK_MAX)
        .map(|chunk| {
            let offset = chunk.offset;
            let length = chunk.length;
            &data[offset..offset + length]
        })
        .collect()
}

/// Encrypt one chunk with a position-bound nonce and AAD.
pub fn encrypt_chunk(
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
    index: u32,
    is_final: bool,
    plaintext: &[u8],
) -> CryptoResult<Vec<u8>> {
    let cipher = cipher_for(key)?;
    let nonce = chunk_nonce(base_nonce, index);
    let aad = chunk_aad(index, is_final);
    cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|e| CryptoError::Decrypt(format!("media chunk {index}: {e}")))
}

/// Decrypt one chunk, rejecting a frame moved from another position.
pub fn decrypt_chunk(
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
    index: u32,
    is_final: bool,
    ciphertext: &[u8],
) -> CryptoResult<Vec<u8>> {
    let cipher = cipher_for(key)?;
    let nonce = chunk_nonce(base_nonce, index);
    let aad = chunk_aad(index, is_final);
    cipher
        .decrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: ciphertext,
                aad: &aad,
            },
        )
        .map_err(|e| CryptoError::Decrypt(format!("media chunk {index}: {e}")))
}

/// Build a complete `SVYZCH01` container for `plaintext`.
pub fn encode_chunked(
    plaintext: &[u8],
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
) -> CryptoResult<Vec<u8>> {
    let chunks = split_fastcdc(plaintext);
    let chunk_count = u32::try_from(chunks.len())
        .map_err(|_| CryptoError::Format("слишком много фрагментов медиа".into()))?;
    let root = blake3::hash(plaintext);

    let mut out = Vec::with_capacity(plaintext.len() + CHUNK_HEADER_LEN + chunks.len() * 4);
    out.extend_from_slice(&CHUNK_MAGIC);
    out.push(CHUNK_VERSION);
    out.extend_from_slice(base_nonce);
    out.extend_from_slice(&chunk_count.to_le_bytes());
    out.extend_from_slice(&(plaintext.len() as u64).to_le_bytes());
    out.extend_from_slice(root.as_bytes());

    for (index, chunk) in chunks.iter().enumerate() {
        let is_final = index + 1 == chunks.len();
        let ciphertext = encrypt_chunk(key, base_nonce, index as u32, is_final, chunk)?;
        let len = u32::try_from(ciphertext.len())
            .map_err(|_| CryptoError::Format("фрагмент медиа слишком большой".into()))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&ciphertext);
    }
    Ok(out)
}

/// Generate a fresh random media key + base nonce and encode the container.
pub fn encrypt_media_chunked(
    plaintext: &[u8],
) -> CryptoResult<(Vec<u8>, SecretBytes<32>, [u8; 24])> {
    let mut key = SecretBytes::<32>::zeroed();
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(key.as_mut_bytes());
    OsRng.fill_bytes(&mut nonce);
    let container = encode_chunked(plaintext, &key, &nonce)?;
    Ok((container, key, nonce))
}

/// Byte ranges of the `[len][ciphertext]` frames inside a container.
///
/// Used by the uploader to send exactly the same bytes it will later need to
/// resume: the first range also carries the container header, so concatenating
/// these slices reproduces the container byte-for-byte and the relay can
/// validate the assembled hash.
pub fn chunk_frame_ranges(container: &[u8]) -> CryptoResult<Vec<std::ops::Range<usize>>> {
    let header = parse_header(container)?;
    let mut cursor = CHUNK_HEADER_LEN;
    let mut ranges = Vec::with_capacity(header.chunk_count as usize);
    for index in 0..header.chunk_count {
        let start = if index == 0 { 0 } else { cursor };
        if container.len().saturating_sub(cursor) < 4 {
            return Err(CryptoError::Format(format!(
                "обрезанный фрагмент {index}: нет длины"
            )));
        }
        let len =
            u32::from_le_bytes(container[cursor..cursor + 4].try_into().expect("4 bytes")) as usize;
        cursor += 4;
        let max = CHUNK_MAX as usize + CHUNK_TAG_LEN;
        if len == 0 || len > max || container.len().saturating_sub(cursor) < len {
            return Err(CryptoError::Format(format!(
                "обрезанный фрагмент {index}: длина {len}"
            )));
        }
        cursor += len;
        ranges.push(start..cursor);
    }
    if cursor != container.len() {
        return Err(CryptoError::Format("лишние байты после фрагментов".into()));
    }
    Ok(ranges)
}

/// True when the blob uses the chunked container (as opposed to legacy media).
pub fn is_chunked(blob: &[u8]) -> bool {
    blob.len() >= CHUNK_HEADER_LEN && blob[..8] == CHUNK_MAGIC
}

/// Header of a chunked container, read without loading any frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkedHeader {
    pub base_nonce: [u8; 24],
    pub chunk_count: u32,
    pub plaintext_size: u64,
    pub root: [u8; 32],
}

/// Read and validate the `SVYZCH01` header from a stream.
pub fn read_chunked_header(reader: &mut impl std::io::Read) -> CryptoResult<ChunkedHeader> {
    let mut raw = [0u8; CHUNK_HEADER_LEN];
    reader
        .read_exact(&mut raw)
        .map_err(|e| CryptoError::Format(format!("контейнер медиа обрезан: {e}")))?;
    if raw[..8] != CHUNK_MAGIC {
        return Err(CryptoError::Format("неизвестный формат медиа".into()));
    }
    let version = raw[8];
    if version != CHUNK_VERSION {
        return Err(CryptoError::Version(u32::from(version)));
    }
    let mut base_nonce = [0u8; 24];
    base_nonce.copy_from_slice(&raw[9..33]);
    let chunk_count = u32::from_le_bytes(raw[33..37].try_into().expect("4 bytes"));
    let plaintext_size = u64::from_le_bytes(raw[37..45].try_into().expect("8 bytes"));
    let mut root = [0u8; 32];
    root.copy_from_slice(&raw[45..77]);
    Ok(ChunkedHeader {
        base_nonce,
        chunk_count,
        plaintext_size,
        root,
    })
}

/// Read the next frame from a stream and decrypt it in place.
///
/// `index` must be the zero-based position of the frame: the nonce and the AAD
/// bind it, so a reordered or trimmed container fails authentication.
pub fn read_decrypted_frame(
    reader: &mut impl std::io::Read,
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
    index: u32,
    chunk_count: u32,
) -> CryptoResult<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .map_err(|_| CryptoError::Format(format!("обрезанный фрагмент {index}: нет длины")))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    let max = CHUNK_MAX as usize + CHUNK_TAG_LEN;
    if len == 0 || len > max {
        return Err(CryptoError::Format(format!(
            "неверная длина фрагмента {index}: {len}"
        )));
    }
    let mut ciphertext = vec![0u8; len];
    reader
        .read_exact(&mut ciphertext)
        .map_err(|_| CryptoError::Format(format!("обрезанный фрагмент {index}")))?;
    decrypt_chunk(
        key,
        base_nonce,
        index,
        index + 1 == chunk_count,
        &ciphertext,
    )
}

struct Header {
    base_nonce: [u8; 24],
    chunk_count: u32,
    plaintext_size: u64,
    root: [u8; 32],
}

fn parse_header(blob: &[u8]) -> CryptoResult<Header> {
    if blob.len() < CHUNK_HEADER_LEN {
        return Err(CryptoError::Format("контейнер медиа обрезан".into()));
    }
    if blob[..8] != CHUNK_MAGIC {
        return Err(CryptoError::Format("неизвестный формат медиа".into()));
    }
    let version = blob[8];
    if version != CHUNK_VERSION {
        return Err(CryptoError::Version(u32::from(version)));
    }
    let mut base_nonce = [0u8; 24];
    base_nonce.copy_from_slice(&blob[9..33]);
    let chunk_count = u32::from_le_bytes(blob[33..37].try_into().expect("4 bytes"));
    let plaintext_size = u64::from_le_bytes(blob[37..45].try_into().expect("8 bytes"));
    let mut root = [0u8; 32];
    root.copy_from_slice(&blob[45..77]);
    Ok(Header {
        base_nonce,
        chunk_count,
        plaintext_size,
        root,
    })
}

/// Decrypt a `SVYZCH01` container.
pub fn decode_chunked(
    blob: &[u8],
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
) -> CryptoResult<Vec<u8>> {
    let header = parse_header(blob)?;
    if header.base_nonce != *base_nonce {
        return Err(CryptoError::Integrity(
            "nonce контейнера не совпадает с сообщением".into(),
        ));
    }
    let mut cursor = CHUNK_HEADER_LEN;
    let mut plaintext = Vec::with_capacity(header.plaintext_size.min(64 * 1024 * 1024) as usize);
    for index in 0..header.chunk_count {
        if blob.len().saturating_sub(cursor) < 4 {
            return Err(CryptoError::Format(format!(
                "обрезанный фрагмент {index}: нет длины"
            )));
        }
        let len =
            u32::from_le_bytes(blob[cursor..cursor + 4].try_into().expect("4 bytes")) as usize;
        cursor += 4;
        let max = CHUNK_MAX as usize + CHUNK_TAG_LEN;
        if len == 0 || len > max || blob.len().saturating_sub(cursor) < len {
            return Err(CryptoError::Format(format!(
                "обрезанный фрагмент {index}: длина {len}"
            )));
        }
        let ciphertext = &blob[cursor..cursor + len];
        cursor += len;
        let is_final = index + 1 == header.chunk_count;
        let part = decrypt_chunk(key, base_nonce, index, is_final, ciphertext)?;
        plaintext.extend_from_slice(&part);
    }
    if cursor != blob.len() {
        return Err(CryptoError::Format("лишние байты после фрагментов".into()));
    }
    if plaintext.len() as u64 != header.plaintext_size {
        return Err(CryptoError::Integrity(format!(
            "размер после расшифровки {} вместо {}",
            plaintext.len(),
            header.plaintext_size
        )));
    }
    let actual = blake3::hash(&plaintext);
    if actual.as_bytes() != &header.root {
        return Err(CryptoError::Integrity(
            "хеш контейнера медиа не совпадает".into(),
        ));
    }
    Ok(plaintext)
}

/// Transparent media decoder: chunked containers and legacy single blobs.
///
/// `raw` is already decoded key material because callers (native engine, WASM)
/// usually hold the key bytes rather than the base64 from the envelope.
pub fn decode_media(
    blob: &[u8],
    key: &SecretBytes<32>,
    base_nonce: &[u8; 24],
) -> CryptoResult<Vec<u8>> {
    if is_chunked(blob) {
        decode_chunked(blob, key, base_nonce)
    } else {
        decrypt_media_with_key(blob, key, base_nonce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{b64_encode, encrypt_media};

    fn key_fixture() -> (SecretBytes<32>, [u8; 24]) {
        (SecretBytes::<32>::zeroed(), [7u8; 24])
    }

    #[test]
    fn round_trip_preserves_bytes_and_is_chunked() {
        let data = vec![42u8; 3 * 1024 * 1024 + 123];
        let (container, key, nonce) = encrypt_media_chunked(&data).unwrap();
        assert!(is_chunked(&container));
        assert!(container.len() > data.len());
        let back = decode_media(&container, &key, &nonce).unwrap();
        assert_eq!(back, data);
        let ranges = chunk_frame_ranges(&container).unwrap();
        assert!(ranges.len() >= 3);
        let mut rebuilt = Vec::new();
        for range in ranges {
            rebuilt.extend_from_slice(&container[range]);
        }
        assert_eq!(rebuilt, container);
    }

    #[test]
    fn legacy_single_blob_still_decrypts() {
        let data = b"legacy media payload".to_vec();
        let (cipher, key, nonce) = encrypt_media(&data);
        assert!(!is_chunked(&cipher));
        let back = decode_media(&cipher, &key, &nonce).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn byte_flip_swap_and_truncation_are_rejected() {
        let data = vec![9u8; 2 * 1024 * 1024 + 1];
        let (container, key, nonce) = encrypt_media_chunked(&data).unwrap();
        let ranges = chunk_frame_ranges(&container).unwrap();
        assert!(ranges.len() >= 2);

        let mut flipped = container.clone();
        let body = ranges[0].end - 1;
        flipped[body] ^= 1;
        assert!(decode_media(&flipped, &key, &nonce).is_err());

        // Swap the second and third complete frames (the first range carries
        // the header, so it stays in place).
        let mut swapped = container[..ranges[1].start].to_vec();
        swapped.extend_from_slice(&container[ranges[2].clone()]);
        swapped.extend_from_slice(&container[ranges[1].clone()]);
        for range in ranges.iter().skip(3) {
            swapped.extend_from_slice(&container[range.clone()]);
        }
        assert!(decode_media(&swapped, &key, &nonce).is_err());

        let truncated = &container[..container.len() - 1];
        assert!(decode_media(truncated, &key, &nonce).is_err());
    }

    #[test]
    fn wrong_nonce_is_rejected_before_decryption() {
        let data = b"hello".to_vec();
        let (container, key, _nonce) = encrypt_media_chunked(&data).unwrap();
        let wrong = [1u8; 24];
        assert!(decode_media(&container, &key, &wrong).is_err());
    }

    #[test]
    fn empty_payload_round_trips() {
        let (key, nonce) = key_fixture();
        let container = encode_chunked(&[], &key, &nonce).unwrap();
        assert!(is_chunked(&container));
        assert_eq!(
            decode_media(&container, &key, &nonce).unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn base64_media_decoder_is_transparent() {
        let data = vec![3u8; 900 * 1024];
        let (container, key, nonce) = encrypt_media_chunked(&data).unwrap();
        let back =
            crate::decrypt_media(&container, &b64_encode(key.as_bytes()), &b64_encode(&nonce))
                .unwrap();
        assert_eq!(back, data);
    }
}
