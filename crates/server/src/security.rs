//! Stage 10 security primitives.
//!
//! * [`SecretsKey`] — the server master key (AEAD) used to protect TOTP secrets
//!   and the optional normal-mode identity backup. It comes from
//!   `MESSEGER_SECRETS_KEY` or a generated `<data_dir>/.secrets_key` (0600).
//! * TOTP (RFC 6238, SHA-1, 6 digits, 30 s step) with ±1 step tolerance and an
//!   anti-replay step counter.
//! * One-time backup codes and administrator recovery codes.
//! * Personal recovery-key helpers (hashing + wrapped-key derivation).
//!
//! Nothing in this module ever logs a secret.

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha1::Sha1;
use std::path::Path;

/// TOTP time step in seconds.
pub const TOTP_STEP_SECS: i64 = 30;
/// How long a pending 2FA login challenge stays valid.
pub const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
/// Administrator-issued one-time password-reset codes.
pub const RECOVERY_CODE_TTL_MS: i64 = 15 * 60 * 1000;
/// Number of one-time 2FA backup codes issued per enrollment.
pub const BACKUP_CODE_COUNT: usize = 8;

const B32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Keep key generation on the workspace's rand 0.8 entropy source.
pub fn generate_signing_key() -> ed25519_dalek::SigningKey {
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(&mut *seed);
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

/// RFC 4648 base32 without padding (uppercase). Used for TOTP secrets and the
/// human-facing recovery key.
pub fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32_ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32_ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub fn base32_decode(raw: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in raw.chars() {
        if ch == '=' || ch == '-' || ch.is_whitespace() {
            continue;
        }
        let value = B32_ALPHABET
            .iter()
            .position(|c| *c as char == ch.to_ascii_uppercase())?;
        buffer = (buffer << 5) | value as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// Constant-time byte comparison (length-independent for equal lengths).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// The server master key. Rotating it invalidates TOTP enrollments and the
/// normal-mode identity backup (users re-enroll), which is acceptable.
pub struct SecretsKey {
    key: [u8; 32],
}

impl SecretsKey {
    pub fn load_or_create(data_dir: &Path) -> std::io::Result<Self> {
        if let Ok(raw) = std::env::var("MESSEGER_SECRETS_KEY") {
            let raw = raw.trim();
            if !raw.is_empty() {
                if let Some(key) = decode_key_material(raw) {
                    return Ok(Self { key });
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "MESSEGER_SECRETS_KEY must be 32 bytes encoded as base64 or hex",
                ));
            }
        }
        let path = data_dir.join(".secrets_key");
        Self::from_file_read(&path, std::fs::read(&path))
    }

    fn from_file_read(path: &Path, read: std::io::Result<Vec<u8>>) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind, Write};
        match read {
            Ok(bytes) => {
                let key = bytes.try_into().map_err(|_| {
                    Error::new(
                        ErrorKind::InvalidData,
                        "existing .secrets_key is not 32 bytes",
                    )
                })?;
                return Ok(Self { key });
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut key);
        options.open(path)?.write_all(&key)?;
        Ok(Self { key })
    }

    /// Encrypt with XChaCha20-Poly1305; output is `base64(nonce || ciphertext)`.
    pub fn seal(&self, plaintext: &[u8]) -> String {
        use base64::Engine as _;
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let mut nonce = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut nonce);
        let sealed = cipher
            .encrypt(XNonce::from_slice(&nonce), plaintext)
            .unwrap_or_default();
        let mut out = Vec::with_capacity(24 + sealed.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        base64::engine::general_purpose::STANDARD.encode(out)
    }

    pub fn open(&self, sealed_b64: &str) -> Option<Vec<u8>> {
        use base64::Engine as _;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(sealed_b64.trim())
            .ok()?;
        if raw.len() < 24 + 16 {
            return None;
        }
        let (nonce, ciphertext) = raw.split_at(24);
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        cipher.decrypt(XNonce::from_slice(nonce), ciphertext).ok()
    }
}

fn decode_key_material(raw: &str) -> Option<[u8; 32]> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .ok()
        .or_else(|| hex::decode(raw).ok())?;
    bytes.try_into().ok()
}

/// Derive the wrapping key for a personal recovery key. The recovery key has
/// full entropy, so HKDF is enough; the scalar Argon2 hash is only used by the
/// server to authenticate the recovery attempt.
pub fn recovery_wrap_key(recovery_key: &str, salt: &[u8]) -> Option<[u8; 32]> {
    let raw = parse_recovery_key(recovery_key)?;
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), &raw);
    let mut out = [0u8; 32];
    hk.expand(b"svyaz-recovery-key-wrap", &mut out).ok()?;
    Some(out)
}

/// 20 random bytes → 160-bit key, grouped as `XXXX-XXXX-…` (8 groups).
pub fn generate_recovery_key() -> String {
    let mut raw = [0u8; 20];
    rand::thread_rng().fill_bytes(&mut raw);
    format_recovery_key(&base32_encode(&raw))
}

pub fn format_recovery_key(base32: &str) -> String {
    let clean: String = base32
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    clean
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).to_string())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn parse_recovery_key(raw: &str) -> Option<Vec<u8>> {
    let clean: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if clean.len() < 26 {
        return None; // at least 128 bits of base32
    }
    base32_decode(&clean)
}

/// Canonical form used for hashing: uppercase groups of four with dashes.
pub fn canonical_recovery_key(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    format_recovery_key(&clean)
}

/// One-time 2FA backup code, `XXXX-XXXX`.
pub fn generate_backup_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut raw = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut raw);
    let code: String = raw
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect();
    format!("{}-{}", &code[..4], &code[4..])
}

pub fn normalize_backup_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Administrator reset codes share the backup-code alphabet.
pub fn normalize_recovery_code(raw: &str) -> String {
    normalize_backup_code(raw)
}

/// Fast one-way hash for high-entropy one-time codes (backup codes).
/// The inputs carry ≥40 bits of entropy and every attempt is rate-limited.
pub fn sha256_hex(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw.as_bytes()))
}

pub fn current_totp_step(now_ms: i64) -> i64 {
    now_ms / 1000 / TOTP_STEP_SECS
}

fn totp_at(secret: &[u8], step: i64) -> String {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(&(step as u64).to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    format!("{:06}", binary % 1_000_000)
}

/// The code an authenticator app would show at `now_ms`. Exposed for tests and
/// for the local “verify by code” helpers.
pub fn totp_code(secret: &[u8], now_ms: i64) -> String {
    totp_at(secret, current_totp_step(now_ms))
}

/// Verify a 6-digit code with ±1 step tolerance. Returns the matched step so
/// the caller can persist it and reject replays.
pub fn verify_totp(secret: &[u8], code: &str, now_ms: i64) -> Option<i64> {
    let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if code.len() != 6 {
        return None;
    }
    let current = current_totp_step(now_ms);
    for delta in [-1i64, 0, 1] {
        let step = current + delta;
        if step < 0 {
            continue;
        }
        if constant_time_eq(totp_at(secret, step).as_bytes(), code.as_bytes()) {
            return Some(step);
        }
    }
    None
}

/// `otpauth://` URL for authenticator apps. Local only: the secret never leaves
/// the device except in this scan/entry form.
pub fn otpauth_url(secret_base32: &str, username: &str) -> String {
    let issuer = url_encode("Связь");
    let label = url_encode(&format!("Связь:{username}"));
    format!(
        "otpauth://totp/{label}?secret={secret_base32}&issuer={issuer}&algorithm=SHA1&digits=6&period={TOTP_STEP_SECS}"
    )
}

fn url_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn random_token(bytes: usize) -> String {
    use base64::Engine as _;
    let mut raw = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut raw);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_round_trip() {
        let raw = b"hello, world";
        let encoded = base32_encode(raw);
        assert_eq!(base32_decode(&encoded).unwrap(), raw);
        assert_eq!(base32_decode("JBSWY3DP").unwrap(), b"Hello");
    }

    #[test]
    fn totp_matches_rfc_vector_and_tolerates_one_step() {
        // RFC 6238 test secret "12345678901234567890" (ASCII).
        let secret = b"12345678901234567890";
        // At T=59 s the RFC vector is 94287082 (8 digits); the 6-digit tail is 287082.
        assert_eq!(totp_at(secret, 59 / TOTP_STEP_SECS), "287082");
        let now = 59_000;
        assert_eq!(verify_totp(secret, "287082", now), Some(1));
        // One step ahead is accepted.
        assert!(verify_totp(secret, &totp_at(secret, 2), now).is_some());
        // Two steps ahead is not.
        assert!(verify_totp(secret, &totp_at(secret, 3), now).is_none());
    }

    #[test]
    fn wave2a_key_read_error_preserves_file() {
        use std::io::ErrorKind;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".secrets_key");
        std::fs::write(&path, [7; 32]).unwrap();
        for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound] {
            let result = SecretsKey::from_file_read(&path, Err(kind.into()));
            let expected = if kind == ErrorKind::NotFound {
                ErrorKind::AlreadyExists
            } else {
                kind
            };
            assert_eq!(result.err().unwrap().kind(), expected);
            assert_eq!(std::fs::read(&path).unwrap(), [7; 32]);
        }
        std::fs::write(&path, b"short").unwrap();
        let result = SecretsKey::from_file_read(&path, std::fs::read(&path));
        assert_eq!(result.err().unwrap().kind(), ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&path).unwrap(), b"short");
    }

    #[test]
    fn master_key_seals_and_opens() {
        let dir = tempfile::tempdir().unwrap();
        let key = SecretsKey::load_or_create(dir.path()).unwrap();
        let sealed = key.seal(b"totp-secret");
        assert!(!sealed.contains("totp-secret"));
        assert_eq!(key.open(&sealed).unwrap(), b"totp-secret");
        // The key is persisted, so a restart can still open old rows.
        let again = SecretsKey::load_or_create(dir.path()).unwrap();
        assert_eq!(again.open(&sealed).unwrap(), b"totp-secret");
    }

    #[test]
    fn recovery_key_is_160_bits_and_canonical() {
        let key = generate_recovery_key();
        assert_eq!(key.split('-').count(), 8);
        let raw = parse_recovery_key(&key).unwrap();
        assert_eq!(raw.len(), 20);
        assert_eq!(canonical_recovery_key(&key.to_lowercase()), key);
        let wrap = recovery_wrap_key(&key, b"salt").unwrap();
        assert_eq!(
            wrap,
            recovery_wrap_key(&canonical_recovery_key(&key), b"salt").unwrap()
        );
    }

    #[test]
    fn backup_code_shape() {
        let code = generate_backup_code();
        assert_eq!(code.len(), 9);
        assert_eq!(normalize_backup_code(&code).len(), 8);
    }
}
