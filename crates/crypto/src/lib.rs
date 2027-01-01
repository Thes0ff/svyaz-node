//! End-to-end encryption primitives for messages and media.
//!
//! Pure RustCrypto stack:
//! * X25519 (`x25519-dalek`) for identity and per-message ephemeral keys,
//! * HKDF-SHA256 to derive a wrapping key from an ECDH shared secret,
//! * XChaCha20Poly1305 for the payload, media blobs and wrapped message keys.
//!
//! The server only ever sees base64 blobs and the opaque envelope.
//!
//! This crate is deliberately free of `std::fs`, SQLite and networking so the
//! exact same primitives compile to `wasm32-unknown-unknown` for the PWA
//! (`crates/crypto-wasm`). Profile persistence lives in `client-core`.

use argon2::Argon2;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use messeger_shared::{
    identity_bind_payload, AccountSnapshotData, E2eEnvelope, MigrationCert, WrappedKey,
    E2E_HKDF_INFO_PREFIX, E2E_VERSION, E2E_VERSION_LEGACY,
};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

pub mod ble;
mod chunked;
pub mod developer_feedback;
pub mod ratchet;
mod secret;
pub use chunked::{
    chunk_frame_ranges, decode_chunked, decode_media, decrypt_chunk, encode_chunked, encrypt_chunk,
    encrypt_media_chunked, is_chunked, read_chunked_header, read_decrypted_frame, split_fastcdc,
    ChunkedHeader, CHUNK_AVG, CHUNK_HEADER_LEN, CHUNK_MAGIC, CHUNK_MAX, CHUNK_MIN, CHUNK_TAG_LEN,
    CHUNK_VERSION,
};
pub use secret::{SecretBytes, SecretVec};

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("повреждённый ключ: {0}")]
    BadKey(String),
    #[error("не удалось расшифровать: {0}")]
    Decrypt(String),
    #[error("нет ключа для текущего пользователя")]
    NoWrappedKey,
    #[error("неподдерживаемая версия E2E: {0}")]
    Version(u32),
    #[error("ошибка формата: {0}")]
    Format(String),
    #[error("нарушена целостность: {0}")]
    Integrity(String),
}

pub type CryptoResult<T> = Result<T, CryptoError>;

pub fn valid_album_id(id: &str) -> bool {
    id.chars().take(65).count() <= 64 && !id.trim().is_empty()
}

fn read_album_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    // Unknown metadata types must not make an otherwise readable message fail.
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(id) if valid_album_id(&id) => Some(id),
        _ => None,
    })
}

/// Plaintext that travels inside the encrypted message envelope.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MessagePayload {
    #[serde(default)]
    pub body: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_album_id"
    )]
    pub album_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_nonce_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_plaintext_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_plaintext_size: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_duration_ms: Option<i64>,
    /// Original file name for arbitrary files; stays inside the ciphertext so the
    /// relay never learns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_file_name: Option<String>,
    /// Stage 2D: encrypted thumbnail of a photo/video. It is a separate blob so
    /// a client that lost the original can still render a lightweight preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_media_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_nonce_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_plaintext_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_height: Option<i64>,
    /// Display name of the original author when this message was forwarded.
    /// Kept only inside the ciphertext.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwarded_from: Option<String>,
    /// Minimum client protocol that can render this message. Older clients show
    /// an “update required” card instead of guessing at unknown content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_protocol_version: Option<u32>,
}

impl MessagePayload {
    pub fn text(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            ..Default::default()
        }
    }
}

/// A recipient device's long-term identity public key.
#[derive(Debug, Clone)]
pub struct RecipientKey {
    pub user_id: String,
    pub device_id: String,
    pub public_key: PublicKey,
}

/// The persistent X25519 identity of one local profile.
///
/// The raw secret lives in a [`SecretBytes`] buffer: page-locked where the OS
/// allows it and always zeroized on drop. Short-lived `StaticSecret` values are
/// derived on demand and wiped by x25519-dalek's own `Zeroize` implementation.
pub struct IdentityKeys {
    secret: SecretBytes<32>,
    public: PublicKey,
}

impl Clone for IdentityKeys {
    fn clone(&self) -> Self {
        let mut raw = *self.secret.as_bytes();
        let secret = SecretBytes::new(raw);
        raw.zeroize();
        Self {
            secret,
            public: self.public,
        }
    }
}

impl std::fmt::Debug for IdentityKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityKeys")
            .field("public", &self.public_b64())
            .finish_non_exhaustive()
    }
}

fn random_seed() -> Zeroizing<[u8; 32]> {
    let mut seed = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *seed);
    seed
}

impl IdentityKeys {
    pub fn generate() -> Self {
        Self::from_secret_bytes(*random_seed())
    }

    pub fn from_secret_bytes(mut bytes: [u8; 32]) -> Self {
        let secret = SecretBytes::new(bytes);
        let public = PublicKey::from(&StaticSecret::from(bytes));
        // The caller's stack copy is not the one we keep.
        bytes.zeroize();
        Self { secret, public }
    }

    /// Rebuild an identity from its base64 secret (identity escrow / recovery).
    pub fn from_secret_b64(raw: &str) -> CryptoResult<Self> {
        let mut decoded = B64
            .decode(raw.trim())
            .map_err(|e| CryptoError::BadKey(format!("identity_secret: {e}")))?;
        let secret: [u8; 32] = match decoded.as_slice().try_into() {
            Ok(secret) => secret,
            Err(_) => {
                decoded.zeroize();
                return Err(CryptoError::BadKey(
                    "identity_secret должен быть 32 байта".into(),
                ));
            }
        };
        decoded.zeroize();
        let mut secret = secret;
        let identity = Self::from_secret_bytes(secret);
        secret.zeroize();
        Ok(identity)
    }

    /// Build a short-lived `StaticSecret` for a Diffie-Hellman operation. It is
    /// zeroized as soon as the caller drops it.
    fn static_secret(&self) -> StaticSecret {
        let mut raw = *self.secret.as_bytes();
        let secret = StaticSecret::from(raw);
        // `StaticSecret::from` copies the bytes; wipe our own stack copy too.
        raw.zeroize();
        secret
    }

    pub fn public_b64(&self) -> String {
        B64.encode(self.public.as_bytes())
    }

    pub fn public_key(&self) -> PublicKey {
        self.public
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public_b64())
    }

    /// Copy of the raw secret. The caller owns the copy and must wipe it.
    pub fn secret_bytes(&self) -> [u8; 32] {
        *self.secret.as_bytes()
    }

    /// Base64 form of the secret, used by the identity escrow. The caller owns
    /// the returned `String` and must wipe it after handing it to storage.
    pub fn secret_b64(&self) -> String {
        B64.encode(self.secret.as_bytes())
    }

    /// Decrypt an envelope addressed to `me_id`/`device_id` in `chat_id`.
    pub fn decrypt(
        &self,
        envelope: &E2eEnvelope,
        chat_id: &str,
        me_id: &str,
        device_id: &str,
    ) -> CryptoResult<Vec<u8>> {
        decrypt_envelope(self, envelope, chat_id, me_id, device_id)
    }
}

/// Short human-comparable fingerprint: first 16 hex chars grouped by 4.
pub fn fingerprint(public_key_b64: &str) -> String {
    match B64.decode(public_key_b64.trim()) {
        Ok(bytes) => hex::encode(bytes),
        Err(_) => public_key_b64.to_string(),
    }
    .chars()
    .take(16)
    .collect::<String>()
    .as_bytes()
    .chunks(4)
    .map(|c| std::str::from_utf8(c).unwrap_or_default())
    .collect::<Vec<_>>()
    .join(" ")
}

// ---------------------------------------------------------------------------
// Stage 4A — portable Ed25519 identity root key, migration certs and snapshots
// ---------------------------------------------------------------------------

/// Permanent Ed25519 identity root key of one person, independent of any node.
/// The raw 32-byte seed is kept in page-locked/zeroized memory and never leaves
/// the device in plaintext: servers only ever see `public_b64()` and signatures.
pub struct IdentityRootKey {
    seed: SecretBytes<32>,
    verifying: VerifyingKey,
}

impl Clone for IdentityRootKey {
    fn clone(&self) -> Self {
        let mut raw = *self.seed.as_bytes();
        let key = Self::from_secret_bytes(raw);
        raw.zeroize();
        key
    }
}

impl std::fmt::Debug for IdentityRootKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityRootKey")
            .field("public", &self.public_b64())
            .field("identity_id", &self.identity_id())
            .finish_non_exhaustive()
    }
}

impl IdentityRootKey {
    pub fn generate() -> Self {
        Self::from_secret_bytes(*random_seed())
    }

    pub fn from_secret_bytes(mut seed: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let verifying = signing.verifying_key();
        let secret = SecretBytes::new(seed);
        // `signing` owns its own copy and is dropped here; x25519/dalek key
        // types wipe on drop where supported. Wipe the caller stack copy.
        seed.zeroize();
        Self {
            seed: secret,
            verifying,
        }
    }

    pub fn from_secret_b64(raw: &str) -> CryptoResult<Self> {
        let mut decoded = B64
            .decode(raw.trim())
            .map_err(|e| CryptoError::BadKey(format!("identity_root_secret: {e}")))?;
        let seed: [u8; 32] = match decoded.as_slice().try_into() {
            Ok(seed) => seed,
            Err(_) => {
                decoded.zeroize();
                return Err(CryptoError::BadKey(
                    "identity_root_secret должен быть 32 байта".into(),
                ));
            }
        };
        decoded.zeroize();
        let mut seed = seed;
        let key = Self::from_secret_bytes(seed);
        seed.zeroize();
        Ok(key)
    }

    pub fn secret_bytes(&self) -> [u8; 32] {
        *self.seed.as_bytes()
    }

    pub fn secret_b64(&self) -> String {
        B64.encode(self.seed.as_bytes())
    }

    pub fn public_b64(&self) -> String {
        B64.encode(self.verifying.as_bytes())
    }

    /// Deterministic identifier derived from the public key.
    pub fn identity_id(&self) -> String {
        identity_id_for_public(&self.public_b64()).unwrap_or_default()
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public_b64())
    }

    fn signing_key(&self) -> SigningKey {
        SigningKey::from_bytes(self.seed.as_bytes())
    }

    /// Standard base64 Ed25519 signature over arbitrary bytes.
    pub fn sign_bytes(&self, message: &[u8]) -> String {
        let signing = self.signing_key();
        let signature: Signature = signing.sign(message);
        B64.encode(signature.to_bytes())
    }

    pub fn sign_identity_bind(&self, username: &str, node_id: &str, timestamp: i64) -> String {
        self.sign_bytes(identity_bind_payload(username, node_id, timestamp).as_bytes())
    }

    /// Sign a migration certificate in place. The public key inside the
    /// certificate must match this root key.
    pub fn sign_migration_cert(&self, cert: &mut MigrationCert) -> CryptoResult<()> {
        if cert.identity_pubkey.trim() != self.public_b64() {
            return Err(CryptoError::BadKey(
                "identity_pubkey сертификата не совпадает с корневым ключом".into(),
            ));
        }
        cert.signature = self.sign_bytes(cert.signing_payload().as_bytes());
        Ok(())
    }
}

/// Standard base64 Ed25519 public key -> verifying key.
pub fn decode_identity_pubkey(public_b64: &str) -> CryptoResult<VerifyingKey> {
    let raw = B64
        .decode(public_b64.trim())
        .map_err(|e| CryptoError::BadKey(format!("identity_pubkey: {e}")))?;
    let bytes: [u8; 32] = raw
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::BadKey("identity_pubkey должен быть 32 байта".into()))?;
    VerifyingKey::from_bytes(&bytes)
        .map_err(|e| CryptoError::BadKey(format!("identity_pubkey: {e}")))
}

/// Verify a standard base64 Ed25519 signature over arbitrary bytes.
pub fn verify_identity_signature(
    identity_pubkey_b64: &str,
    message: &[u8],
    signature_b64: &str,
) -> CryptoResult<()> {
    let key = decode_identity_pubkey(identity_pubkey_b64)?;
    let raw = B64
        .decode(signature_b64.trim())
        .map_err(|e| CryptoError::BadKey(format!("identity_signature: {e}")))?;
    let sig = Signature::from_slice(&raw)
        .map_err(|e| CryptoError::BadKey(format!("identity_signature: {e}")))?;
    key.verify(message, &sig)
        .map_err(|_| CryptoError::BadKey("недействительная подпись identity-ключа".into()))
}

/// Verify the proof-of-possession sent on register/login/identity bind.
pub fn verify_identity_bind(
    identity_pubkey_b64: &str,
    username: &str,
    node_id: &str,
    timestamp: i64,
    signature_b64: &str,
) -> CryptoResult<()> {
    let payload = identity_bind_payload(username, node_id, timestamp);
    verify_identity_signature(identity_pubkey_b64, payload.as_bytes(), signature_b64)
}

/// Verify every field of a migration certificate against its embedded identity
/// key. Servers only check this public signature; they never hold the private key.
pub fn verify_migration_cert(cert: &MigrationCert) -> CryptoResult<()> {
    if cert.version != 1 {
        return Err(CryptoError::Version(cert.version));
    }
    if cert.identity_pubkey.trim().is_empty()
        || cert.old_username.trim().is_empty()
        || cert.old_node_id.trim().is_empty()
        || cert.new_username.trim().is_empty()
        || cert.new_node_id.trim().is_empty()
    {
        return Err(CryptoError::Format(
            "в сертификате миграции не хватает обязательных полей".into(),
        ));
    }
    if cert.migration_seq == 0 {
        return Err(CryptoError::Format(
            "migration_seq должен быть не меньше 1".into(),
        ));
    }
    if cert.old_node_id == cert.new_node_id
        || cert.canonical_old_handle() == cert.canonical_new_handle()
    {
        return Err(CryptoError::Format(
            "старый и новый адрес миграции совпадают".into(),
        ));
    }
    verify_identity_signature(
        &cert.identity_pubkey,
        cert.signing_payload().as_bytes(),
        &cert.signature,
    )
}

/// Deterministic short identifier of an identity public key.
pub fn identity_id_for_public(identity_pubkey_b64: &str) -> Option<String> {
    let raw = B64.decode(identity_pubkey_b64.trim()).ok()?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"svyaz-identity-id-v1");
    hasher.update(&raw);
    Some(format!("id-{}", &hasher.finalize().to_hex()[..16]))
}

const SNAPSHOT_VERSION: u32 = 1;
const SNAPSHOT_KDF: &str = "argon2id";
const SNAPSHOT_RECOVERY_KDF: &str = "recovery-hkdf";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnapshotFile {
    version: u32,
    kdf: String,
    salt: String,
    nonce: String,
    ciphertext: String,
}

fn encrypt_snapshot_with_key(
    key: &SecretBytes<32>,
    kdf: &str,
    salt: &[u8],
    snapshot: &AccountSnapshotData,
) -> CryptoResult<String> {
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let plaintext = Zeroizing::new(
        serde_json::to_vec(snapshot)
            .map_err(|e| CryptoError::Format(format!("snapshot payload: {e}")))?,
    );
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("snapshot key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("snapshot encrypt: {e}")))?;
    let file = SnapshotFile {
        version: SNAPSHOT_VERSION,
        kdf: kdf.to_string(),
        salt: B64.encode(salt),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    serde_json::to_string_pretty(&file)
        .map_err(|e| CryptoError::Format(format!("snapshot file: {e}")))
}

fn decrypt_snapshot_with_key(
    file: &SnapshotFile,
    key: &SecretBytes<32>,
) -> CryptoResult<AccountSnapshotData> {
    let nonce = decode_nonce(&file.nonce)?;
    let ciphertext = B64
        .decode(file.ciphertext.trim())
        .map_err(|e| CryptoError::BadKey(format!("snapshot ciphertext: {e}")))?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("snapshot key: {e}")))?;
    let mut plaintext = cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| CryptoError::Decrypt("неверный пароль или файл снимка повреждён".into()))?;
    let parsed: Result<AccountSnapshotData, _> = serde_json::from_slice(&plaintext);
    plaintext.zeroize();
    let mut snapshot = parsed.map_err(|e| CryptoError::Format(format!("snapshot payload: {e}")))?;
    if snapshot.version == 0 {
        snapshot.version = SNAPSHOT_VERSION;
    }
    Ok(snapshot)
}

/// Argon2id key derivation for account snapshots. Unlike the legacy backup
/// helper this does not pre-check password length: a wrong short password on
/// decrypt must fail the AEAD tag with [`CryptoError::Decrypt`], not a format
/// error that would distinguish it from a wrong long one.
fn derive_snapshot_key(password: &str, salt: &[u8]) -> CryptoResult<SecretBytes<32>> {
    let mut key = SecretBytes::<32>::zeroed();
    Argon2::default()
        .hash_password_into(password.as_bytes(), salt, key.as_mut_bytes())
        .map_err(|e| CryptoError::Format(format!("argon2: {e}")))?;
    Ok(key)
}

/// Encrypt a portable account snapshot under a password (Argon2id + XChaCha20).
/// A wrong password fails the AEAD tag check with [`CryptoError::Decrypt`].
pub fn encrypt_account_snapshot(
    password: &str,
    snapshot: &AccountSnapshotData,
) -> CryptoResult<String> {
    if password.chars().count() < BACKUP_MIN_PASSWORD {
        return Err(CryptoError::Format(format!(
            "парольная фраза должна быть не короче {BACKUP_MIN_PASSWORD} символов"
        )));
    }
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let key = derive_snapshot_key(password, &salt)?;
    encrypt_snapshot_with_key(&key, SNAPSHOT_KDF, &salt, snapshot)
}

/// Decrypt a snapshot produced by [`encrypt_account_snapshot`].
pub fn decrypt_account_snapshot(file: &str, password: &str) -> CryptoResult<AccountSnapshotData> {
    let parsed: SnapshotFile = serde_json::from_str(file)
        .map_err(|e| CryptoError::Format(format!("snapshot file: {e}")))?;
    if parsed.version != SNAPSHOT_VERSION || parsed.kdf != SNAPSHOT_KDF {
        return Err(CryptoError::Format(
            "неподдерживаемый формат снимка аккаунта".into(),
        ));
    }
    let salt = B64
        .decode(parsed.salt.trim())
        .map_err(|e| CryptoError::BadKey(format!("salt: {e}")))?;
    let key = derive_snapshot_key(password, &salt)?;
    decrypt_snapshot_with_key(&parsed, &key)
}

/// Encrypt a portable snapshot under the personal recovery key (no password
/// prompt: the recovery phrase itself is the master secret).
pub fn encrypt_account_snapshot_with_recovery_key(
    recovery_key: &str,
    snapshot: &AccountSnapshotData,
) -> CryptoResult<String> {
    let key = recovery_derive(recovery_key, b"svyaz-snapshot-v1")?;
    encrypt_snapshot_with_key(&key, SNAPSHOT_RECOVERY_KDF, b"", snapshot)
}

pub fn decrypt_account_snapshot_with_recovery_key(
    file: &str,
    recovery_key: &str,
) -> CryptoResult<AccountSnapshotData> {
    let parsed: SnapshotFile = serde_json::from_str(file)
        .map_err(|e| CryptoError::Format(format!("snapshot file: {e}")))?;
    if parsed.version != SNAPSHOT_VERSION || parsed.kdf != SNAPSHOT_RECOVERY_KDF {
        return Err(CryptoError::Format(
            "снимок зашифрован не ключом восстановления".into(),
        ));
    }
    let key = recovery_derive(recovery_key, b"svyaz-snapshot-v1")?;
    decrypt_snapshot_with_key(&parsed, &key)
}

/// Password-protected export of the identity key. `device_id` travels with it so
/// a fresh install can adopt the same device identity and read old messages.
const BACKUP_VERSION: u32 = 1;
const BACKUP_KDF: &str = "argon2id";
const BACKUP_MIN_PASSWORD: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupPayload {
    device_id: String,
    identity_secret: String,
    /// Stage 4A: permanent Ed25519 identity root seed. Optional so older backup
    /// files keep importing; new exports embed it when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_root_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupFile {
    version: u32,
    kdf: String,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Result of decrypting a backup file.
#[derive(Debug, Clone)]
pub struct ImportedBackup {
    pub device_id: String,
    pub secret_bytes: [u8; 32],
    /// Stage 4A: optional permanent portable identity root seed.
    pub identity_root_secret: Option<[u8; 32]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryV2Metadata {
    version: u32,
    device_id: String,
    #[serde(default)]
    history: Vec<String>,
}

fn decode_backup_payload(mut payload: BackupPayload) -> CryptoResult<ImportedBackup> {
    let mut secret = B64
        .decode(payload.identity_secret.trim())
        .map_err(|e| CryptoError::BadKey(format!("identity_secret: {e}")))?;
    let secret_bytes: [u8; 32] = match secret.as_slice().try_into() {
        Ok(secret) => secret,
        Err(_) => {
            secret.zeroize();
            payload.identity_secret.zeroize();
            return Err(CryptoError::BadKey(
                "identity_secret должен быть 32 байта".into(),
            ));
        }
    };
    secret.zeroize();
    payload.identity_secret.zeroize();
    let root = match payload.identity_root_secret.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            let mut decoded = B64
                .decode(raw.trim())
                .map_err(|e| CryptoError::BadKey(format!("identity_root_secret: {e}")))?;
            let bytes: [u8; 32] = match decoded.as_slice().try_into() {
                Ok(bytes) => bytes,
                Err(_) => {
                    decoded.zeroize();
                    return Err(CryptoError::BadKey(
                        "identity_root_secret должен быть 32 байта".into(),
                    ));
                }
            };
            decoded.zeroize();
            Some(bytes)
        }
        _ => None,
    };
    if payload.device_id.trim().is_empty() {
        return Err(CryptoError::Format(
            "в резервной копии нет device_id".into(),
        ));
    }
    Ok(ImportedBackup {
        device_id: payload.device_id,
        secret_bytes,
        identity_root_secret: root,
    })
}

fn derive_backup_key(password: &str, salt: &[u8]) -> CryptoResult<SecretBytes<32>> {
    if password.chars().count() < BACKUP_MIN_PASSWORD {
        return Err(CryptoError::Format(format!(
            "парольная фраза должна быть не короче {BACKUP_MIN_PASSWORD} символов"
        )));
    }
    let mut key = SecretBytes::<32>::zeroed();
    Argon2::default()
        .hash_password_into(password.as_bytes(), salt, key.as_mut_bytes())
        .map_err(|e| CryptoError::Format(format!("argon2: {e}")))?;
    Ok(key)
}

/// Encrypt `device_id` + the X25519 secret into a portable JSON string.
pub fn export_backup(
    password: &str,
    device_id: &str,
    secret_bytes: &[u8; 32],
) -> CryptoResult<String> {
    export_backup_with_root(password, device_id, secret_bytes, None)
}

/// Same as [`export_backup`] but also embeds the portable Ed25519 identity root
/// seed so one backup file restores both device and portable identity.
pub fn export_backup_with_root(
    password: &str,
    device_id: &str,
    secret_bytes: &[u8; 32],
    identity_root_secret: Option<&[u8; 32]>,
) -> CryptoResult<String> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = derive_backup_key(password, &salt)?;

    let mut payload = BackupPayload {
        device_id: device_id.to_string(),
        identity_secret: B64.encode(secret_bytes),
        identity_root_secret: identity_root_secret.map(|root| B64.encode(root)),
    };
    let mut plaintext = serde_json::to_vec(&payload)
        .map_err(|e| CryptoError::Format(format!("backup payload: {e}")))?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("backup key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("backup encrypt: {e}")))?;
    plaintext.zeroize();
    payload.identity_secret.zeroize();

    let file = BackupFile {
        version: BACKUP_VERSION,
        kdf: BACKUP_KDF.to_string(),
        salt: B64.encode(salt),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    serde_json::to_string_pretty(&file)
        .map_err(|e| CryptoError::Format(format!("backup file: {e}")))
}

/// Decrypt a backup created by [`export_backup`]. A wrong password fails the
/// AEAD tag check, so it is rejected rather than silently producing garbage.
pub fn import_backup(backup: &str, password: &str) -> CryptoResult<ImportedBackup> {
    let file: BackupFile = serde_json::from_str(backup)
        .map_err(|e| CryptoError::Format(format!("backup file: {e}")))?;
    if file.version != BACKUP_VERSION || file.kdf != BACKUP_KDF {
        return Err(CryptoError::Format(
            "неподдерживаемый формат резервной копии".into(),
        ));
    }
    let salt = B64
        .decode(file.salt.trim())
        .map_err(|e| CryptoError::BadKey(format!("salt: {e}")))?;
    let nonce = decode_nonce(&file.nonce)?;
    let ciphertext = B64
        .decode(file.ciphertext.trim())
        .map_err(|e| CryptoError::BadKey(format!("backup ciphertext: {e}")))?;
    let key = derive_backup_key(password, &salt)?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("backup key: {e}")))?;
    let mut plaintext = cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| CryptoError::Decrypt("неверная парольная фраза или файл повреждён".into()))?;
    let parsed: Result<BackupPayload, _> = serde_json::from_slice(&plaintext);
    plaintext.zeroize();
    let payload = parsed.map_err(|e| CryptoError::Format(format!("backup payload: {e}")))?;
    decode_backup_payload(payload)
}

// ---------------------------------------------------------------------------
// Personal recovery key (available in both strict and server modes)
// ---------------------------------------------------------------------------

/// Distinguishes the HKDF derivations of the recovery-key material.
const RECOVERY_SALT: &[u8] = b"svyaz-recovery-key-v1";
const RECOVERY_AUTH_INFO: &[u8] = b"svyaz-recovery-auth";
const RECOVERY_WRAP_INFO: &[u8] = b"svyaz-recovery-wrap";
const RECOVERY_MIN_CHARS: usize = 26;

/// Verify the same commitment and strict Ed25519 signature as the node's
/// federation verifier. Policy (clock skew, allowed pins) belongs to the caller.
pub fn valid_node_info(info: &messeger_shared::NodeInfoResponse) -> bool {
    let Ok(key) = decode_identity_pubkey(&info.public_key) else {
        return false;
    };
    let mut hash = blake3::Hasher::new();
    hash.update(b"svyaz-node-id-v1");
    hash.update(key.as_bytes());
    let digest = hash.finalize();
    let id = base32_encode(&digest.as_bytes()[..16]).to_ascii_lowercase();
    let hex = hex::encode_upper(&digest.as_bytes()[..4]);
    info.node_id == format!("svyaz1{id}")
        && info.fingerprint == format!("{}-{}", &hex[..4], &hex[4..])
        && valid_node_frame(&info.public_key, &info.signing_payload(), &info.signature)
}

pub fn valid_node_frame(public: &str, payload: &str, signature: &str) -> bool {
    let Ok(key) = decode_identity_pubkey(public) else {
        return false;
    };
    let Ok(bytes) = B64.decode(signature) else {
        return false;
    };
    Signature::from_slice(&bytes)
        .is_ok_and(|sig| key.verify_strict(payload.as_bytes(), &sig).is_ok())
}

fn base32_encode(raw: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in raw {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

fn base32_decode(raw: &str) -> CryptoResult<Vec<u8>> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for ch in raw.chars() {
        if ch == '=' || ch == '-' || ch.is_whitespace() {
            continue;
        }
        let up = ch.to_ascii_uppercase();
        let value = ALPHABET
            .iter()
            .position(|c| *c as char == up)
            .ok_or_else(|| {
                CryptoError::Format("в ключе восстановления недопустимый символ".into())
            })?;
        buffer = (buffer << 5) | value as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Ok(out)
}

/// 160-bit key rendered as `XXXX-XXXX-…` (8 groups), easy to write down.
pub fn generate_recovery_key() -> String {
    let mut raw = [0u8; 20];
    OsRng.fill_bytes(&mut raw);
    let mut encoded = base32_encode(&raw);
    let formatted = format_recovery_key(&encoded);
    encoded.zeroize();
    raw.zeroize();
    formatted
}

pub fn format_recovery_key(base32: &str) -> String {
    let mut clean: String = base32
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let formatted = clean
        .as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).to_string())
        .collect::<Vec<_>>()
        .join("-");
    clean.zeroize();
    formatted
}

fn recovery_key_bytes(key: &str) -> CryptoResult<SecretVec> {
    let mut clean: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if clean.len() < RECOVERY_MIN_CHARS {
        clean.zeroize();
        return Err(CryptoError::Format(
            "ключ восстановления слишком короткий".into(),
        ));
    }
    let decoded = match base32_decode(&clean) {
        Ok(decoded) => decoded,
        Err(error) => {
            clean.zeroize();
            return Err(error);
        }
    };
    clean.zeroize();
    Ok(SecretVec::new(decoded))
}

fn recovery_derive(key: &str, info: &[u8]) -> CryptoResult<SecretBytes<32>> {
    let raw = recovery_key_bytes(key)?;
    let hk = Hkdf::<Sha256>::new(Some(RECOVERY_SALT), raw.as_slice());
    let mut out = SecretBytes::<32>::zeroed();
    hk.expand(info, out.as_mut_bytes())
        .map_err(|_| CryptoError::Format("derive recovery key".into()))?;
    Ok(out)
}

/// Verifier the server stores (Argon2-hashed) so the raw recovery key never
/// leaves the device. It reveals nothing about the wrapping key.
pub fn recovery_auth_verifier(key: &str) -> CryptoResult<String> {
    let derived = recovery_derive(key, RECOVERY_AUTH_INFO)?;
    Ok(B64.encode(derived.as_bytes()))
}

/// Encrypt the device identity under the personal recovery key.
pub fn wrap_identity_for_recovery(
    recovery_key: &str,
    device_id: &str,
    secret_bytes: &[u8; 32],
) -> CryptoResult<String> {
    wrap_identity_for_recovery_with_root(recovery_key, device_id, secret_bytes, None)
}

/// Same as [`wrap_identity_for_recovery`] but also binds the portable Ed25519
/// identity root seed into the same recovery-phrase envelope.
pub fn wrap_identity_for_recovery_with_root(
    recovery_key: &str,
    device_id: &str,
    secret_bytes: &[u8; 32],
    identity_root_secret: Option<&[u8; 32]>,
) -> CryptoResult<String> {
    let key = recovery_derive(recovery_key, RECOVERY_WRAP_INFO)?;
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let mut payload = BackupPayload {
        device_id: device_id.to_string(),
        identity_secret: B64.encode(secret_bytes),
        identity_root_secret: identity_root_secret.map(|root| B64.encode(root)),
    };
    let mut plaintext = serde_json::to_vec(&payload)
        .map_err(|e| CryptoError::Format(format!("recovery payload: {e}")))?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("recovery key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("recovery encrypt: {e}")))?;
    plaintext.zeroize();
    payload.identity_secret.zeroize();
    let mut out = Vec::with_capacity(24 + ciphertext.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(B64.encode(out))
}

/// Decrypt the backup returned by the server after a personal-key recovery.
pub fn unwrap_identity_with_recovery(
    recovery_key: &str,
    wrapped: &str,
) -> CryptoResult<ImportedBackup> {
    let key = recovery_derive(recovery_key, RECOVERY_WRAP_INFO)?;
    let raw = B64
        .decode(wrapped.trim())
        .map_err(|e| CryptoError::BadKey(format!("recovery blob: {e}")))?;
    if raw.len() < 24 + 16 {
        return Err(CryptoError::Format(
            "повреждённый пакет восстановления".into(),
        ));
    }
    let (nonce, ciphertext) = raw.split_at(24);
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("recovery key: {e}")))?;
    let mut plaintext = cipher
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|_| CryptoError::Decrypt("неверный ключ восстановления".into()))?;
    let parsed: Result<BackupPayload, _> = serde_json::from_slice(&plaintext);
    plaintext.zeroize();
    let payload = parsed.map_err(|e| CryptoError::Format(format!("recovery payload: {e}")))?;
    // Keep v2's encrypted manifest in device_id exactly as the PWA does.
    // The caller knows the outer package version and validates/parses it.
    decode_backup_payload(payload)
}

/// Create a v2 recovery envelope. `history` contains legacy v1 wrapped
/// identities for other devices; those blobs are opaque and remain under the
/// same recovery key.
pub fn wrap_identity_for_recovery_v2(
    recovery_key: &str,
    device_id: &str,
    secret_bytes: &[u8; 32],
    identity_root_secret: Option<&[u8; 32]>,
    history: &[String],
) -> CryptoResult<String> {
    let metadata = recovery_v2_manifest(device_id, history)?;
    wrap_identity_for_recovery_with_root(
        recovery_key,
        &metadata,
        secret_bytes,
        identity_root_secret,
    )
}

/// Serialize the exact encrypted v2 manifest used by the PWA's
/// `recovery.ts::packRecovery` implementation.
pub fn recovery_v2_manifest(device_id: &str, history: &[String]) -> CryptoResult<String> {
    if device_id.trim().is_empty() || history.len() > 64 {
        return Err(CryptoError::Format("неверный recovery v2 manifest".into()));
    }
    serde_json::to_string(&RecoveryV2Metadata {
        version: 2,
        device_id: device_id.to_string(),
        history: history.to_vec(),
    })
    .map_err(|e| CryptoError::Format(format!("recovery metadata: {e}")))
}

/// Base64 encode a raw X25519 secret (identity escrow transport form).
pub fn secret_b64(secret_bytes: &[u8; 32]) -> String {
    B64.encode(secret_bytes)
}

/// Hash a 4–8 digit PIN for the local app lock. Returns `(salt_b64, hash_b64)`;
/// the plaintext PIN is never persisted.
pub fn hash_pin(pin: &str) -> CryptoResult<(String, String)> {
    let digits = pin.chars().count();
    if !(4..=8).contains(&digits) || !pin.chars().all(|c| c.is_ascii_digit()) {
        return Err(CryptoError::Format(
            "ПИН-код должен состоять из 4–8 цифр".into(),
        ));
    }
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let mut key = SecretBytes::<32>::zeroed();
    Argon2::default()
        .hash_password_into(pin.as_bytes(), &salt, key.as_mut_bytes())
        .map_err(|e| CryptoError::Format(format!("argon2: {e}")))?;
    Ok((B64.encode(salt), B64.encode(key.as_bytes())))
}

/// Constant-time-ish check of a PIN against a stored `(salt, hash)` pair.
pub fn verify_pin(pin: &str, salt_b64: &str, hash_b64: &str) -> bool {
    let Ok(salt) = B64.decode(salt_b64.trim()) else {
        return false;
    };
    let Ok(expected) = B64.decode(hash_b64.trim()) else {
        return false;
    };
    if expected.len() != 32 {
        return false;
    }
    let mut key = SecretBytes::<32>::zeroed();
    let hashed = Argon2::default().hash_password_into(pin.as_bytes(), &salt, key.as_mut_bytes());
    if hashed.is_err() {
        return false;
    }
    key.as_bytes()
        .iter()
        .zip(expected.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

const SYNC_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncFile {
    version: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Encrypt an already-serialized history JSON for another device. The server
/// only ever stores this opaque string.
pub fn export_sync_bundle(passphrase: &str, plaintext: &str) -> CryptoResult<String> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = derive_backup_key(passphrase, &salt)?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("sync key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext.as_bytes())
        .map_err(|e| CryptoError::Decrypt(format!("sync encrypt: {e}")))?;
    let file = SyncFile {
        version: SYNC_VERSION,
        salt: B64.encode(salt),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    serde_json::to_string(&file).map_err(|e| CryptoError::Format(format!("sync file: {e}")))
}

/// Decrypt a bundle produced by [`export_sync_bundle`].
pub fn import_sync_bundle(bundle: &str, passphrase: &str) -> CryptoResult<String> {
    let file: SyncFile = serde_json::from_str(bundle)
        .map_err(|e| CryptoError::Format(format!("sync bundle: {e}")))?;
    if file.version != SYNC_VERSION {
        return Err(CryptoError::Format(
            "неподдерживаемый формат пакета синхронизации".into(),
        ));
    }
    let salt = B64
        .decode(file.salt.trim())
        .map_err(|e| CryptoError::BadKey(format!("sync salt: {e}")))?;
    let nonce = decode_nonce(&file.nonce)?;
    let ciphertext = B64
        .decode(file.ciphertext.trim())
        .map_err(|e| CryptoError::BadKey(format!("sync ciphertext: {e}")))?;
    let key = derive_backup_key(passphrase, &salt)?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("sync key: {e}")))?;
    let plaintext = cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| CryptoError::Decrypt("неверная парольная фраза или пакет повреждён".into()))?;
    String::from_utf8(plaintext).map_err(|e| CryptoError::Format(format!("sync plaintext: {e}")))
}

const HISTORY_SYNC_INFO: &str = "messeger-history-sync-v1";
const DEVICE_SEALED_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DeviceSealedFile {
    version: u32,
    ephemeral_public: String,
    nonce: String,
    ciphertext: String,
}

fn history_key(shared: &[u8; 32]) -> CryptoResult<SecretBytes<32>> {
    let hk = Hkdf::<Sha256>::new(None, shared);
    let mut okm = SecretBytes::<32>::zeroed();
    hk.expand(HISTORY_SYNC_INFO.as_bytes(), okm.as_mut_bytes())
        .map_err(|e| CryptoError::Format(format!("hkdf: {e}")))?;
    Ok(okm)
}

/// Seal a history snapshot directly to another device's X25519 public key.
/// The relay stores only the returned opaque JSON string.
pub fn seal_for_device(public_key_b64: &str, plaintext: &str) -> CryptoResult<String> {
    let bytes = B64
        .decode(public_key_b64.trim())
        .map_err(|e| CryptoError::BadKey(format!("device key: {e}")))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| CryptoError::BadKey("ключ устройства должен быть 32 байта".into()))?;
    let recipient = PublicKey::from(arr);
    let ephemeral = StaticSecret::from(*random_seed());
    let ephemeral_public = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&recipient);
    let key = history_key(shared.as_bytes())?;
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("history key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext.as_bytes())
        .map_err(|e| CryptoError::Decrypt(format!("history encrypt: {e}")))?;
    let file = DeviceSealedFile {
        version: DEVICE_SEALED_VERSION,
        ephemeral_public: B64.encode(ephemeral_public.as_bytes()),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    serde_json::to_string(&file).map_err(|e| CryptoError::Format(format!("sealed file: {e}")))
}

/// Open a snapshot produced by [`seal_for_device`] with the local identity.
pub fn open_sealed_for_device(identity: &IdentityKeys, sealed: &str) -> CryptoResult<String> {
    let file: DeviceSealedFile = serde_json::from_str(sealed)
        .map_err(|e| CryptoError::Format(format!("sealed file: {e}")))?;
    if file.version != DEVICE_SEALED_VERSION {
        return Err(CryptoError::Version(file.version));
    }
    let ephemeral_bytes = B64
        .decode(file.ephemeral_public.trim())
        .map_err(|e| CryptoError::BadKey(format!("ephemeral: {e}")))?;
    let ephemeral_arr: [u8; 32] = ephemeral_bytes
        .try_into()
        .map_err(|_| CryptoError::BadKey("ephemeral должен быть 32 байта".into()))?;
    let ephemeral_public = PublicKey::from(ephemeral_arr);
    let shared = identity.static_secret().diffie_hellman(&ephemeral_public);
    let key = history_key(shared.as_bytes())?;
    let nonce = decode_nonce(&file.nonce)?;
    let ciphertext = B64
        .decode(file.ciphertext.trim())
        .map_err(|e| CryptoError::BadKey(format!("history ciphertext: {e}")))?;
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("history key: {e}")))?;
    let plaintext = cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| CryptoError::Decrypt("пакет истории повреждён".into()))?;
    String::from_utf8(plaintext).map_err(|e| CryptoError::Format(format!("history plaintext: {e}")))
}

fn xor_key(shared: &[u8; 32], chat_id: &str) -> CryptoResult<XChaCha20Poly1305> {
    let hk = Hkdf::<Sha256>::new(None, shared);
    let mut info = E2E_HKDF_INFO_PREFIX.as_bytes().to_vec();
    info.extend_from_slice(chat_id.as_bytes());
    let mut okm = [0u8; 32];
    hk.expand(&info, &mut okm)
        .map_err(|e| CryptoError::Format(format!("hkdf: {e}")))?;
    let cipher = XChaCha20Poly1305::new_from_slice(&okm)
        .map_err(|e| CryptoError::Format(format!("key: {e}")))?;
    okm.zeroize();
    Ok(cipher)
}

fn b64_nonce(nonce: &[u8; 24]) -> String {
    B64.encode(nonce)
}

fn decode_nonce(raw: &str) -> CryptoResult<[u8; 24]> {
    let bytes = B64
        .decode(raw.trim())
        .map_err(|e| CryptoError::BadKey(format!("nonce: {e}")))?;
    bytes
        .try_into()
        .map_err(|_| CryptoError::BadKey("nonce должен быть 24 байта".into()))
}

/// Encrypt a payload and wrap the message key for every recipient.
pub fn encrypt_message(
    payload: &MessagePayload,
    chat_id: &str,
    recipients: &[RecipientKey],
) -> CryptoResult<E2eEnvelope> {
    let mut plaintext =
        serde_json::to_vec(payload).map_err(|e| CryptoError::Format(format!("payload: {e}")))?;

    let mut msg_key = SecretBytes::<32>::zeroed();
    let mut msg_nonce = [0u8; 24];
    OsRng.fill_bytes(msg_key.as_mut_bytes());
    OsRng.fill_bytes(&mut msg_nonce);

    let cipher = XChaCha20Poly1305::new_from_slice(msg_key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("key: {e}")))?;
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&msg_nonce), plaintext.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("payload encrypt: {e}")))?;
    plaintext.zeroize();

    let ephemeral = StaticSecret::from(*random_seed());
    let ephemeral_public = PublicKey::from(&ephemeral);

    let mut wrapped_keys = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let shared = ephemeral.diffie_hellman(&recipient.public_key);
        let wrap_cipher = xor_key(shared.as_bytes(), chat_id)?;
        let mut key_nonce = [0u8; 24];
        OsRng.fill_bytes(&mut key_nonce);
        let wrapped = wrap_cipher
            .encrypt(
                XNonce::from_slice(&key_nonce),
                msg_key.as_bytes().as_slice(),
            )
            .map_err(|e| CryptoError::Decrypt(format!("wrap key: {e}")))?;
        wrapped_keys.push(WrappedKey {
            user_id: recipient.user_id.clone(),
            device_id: Some(recipient.device_id.clone()),
            wrapped_key: B64.encode(wrapped),
            key_nonce: b64_nonce(&key_nonce),
        });
    }

    Ok(E2eEnvelope {
        e2e_version: E2E_VERSION,
        ephemeral_public: B64.encode(ephemeral_public.as_bytes()),
        ciphertext: B64.encode(ciphertext),
        nonce: b64_nonce(&msg_nonce),
        wrapped_keys,
    })
}

fn decrypt_envelope(
    identity: &IdentityKeys,
    envelope: &E2eEnvelope,
    chat_id: &str,
    me_id: &str,
    device_id: &str,
) -> CryptoResult<Vec<u8>> {
    if envelope.e2e_version != E2E_VERSION && envelope.e2e_version != E2E_VERSION_LEGACY {
        return Err(CryptoError::Version(envelope.e2e_version));
    }
    // v2 addresses devices; v1 only had one copy per user.
    let wrapped = envelope
        .wrapped_keys
        .iter()
        .find(|w| w.device_id.as_deref() == Some(device_id))
        .or_else(|| {
            envelope
                .wrapped_keys
                .iter()
                .find(|w| w.device_id.is_none() && w.user_id == me_id)
        })
        .ok_or(CryptoError::NoWrappedKey)?;

    let ephemeral_bytes = B64
        .decode(envelope.ephemeral_public.trim())
        .map_err(|e| CryptoError::BadKey(format!("ephemeral: {e}")))?;
    let ephemeral_arr: [u8; 32] = ephemeral_bytes
        .try_into()
        .map_err(|_| CryptoError::BadKey("ephemeral должен быть 32 байта".into()))?;
    let ephemeral_public = PublicKey::from(ephemeral_arr);

    let shared = identity.static_secret().diffie_hellman(&ephemeral_public);
    let wrap_cipher = xor_key(shared.as_bytes(), chat_id)?;
    let key_nonce = decode_nonce(&wrapped.key_nonce)?;
    let wrapped_bytes = B64
        .decode(wrapped.wrapped_key.trim())
        .map_err(|e| CryptoError::BadKey(format!("wrapped_key: {e}")))?;
    let mut msg_key = wrap_cipher
        .decrypt(XNonce::from_slice(&key_nonce), wrapped_bytes.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("unwrap key: {e}")))?;
    let mut msg_key_arr: [u8; 32] = match msg_key.as_slice().try_into() {
        Ok(key) => key,
        Err(_) => {
            msg_key.zeroize();
            return Err(CryptoError::BadKey("msg_key должен быть 32 байта".into()));
        }
    };
    msg_key.zeroize();
    let msg_key = SecretBytes::new(msg_key_arr);
    msg_key_arr.zeroize();

    let cipher = XChaCha20Poly1305::new_from_slice(msg_key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("key: {e}")))?;
    let nonce = decode_nonce(&envelope.nonce)?;
    let ciphertext = B64
        .decode(envelope.ciphertext.trim())
        .map_err(|e| CryptoError::BadKey(format!("ciphertext: {e}")))?;
    cipher
        .decrypt(XNonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|e| CryptoError::Decrypt(format!("payload: {e}")))
}

/// Encrypt a media blob. The key/nonce travel inside the encrypted message.
pub fn encrypt_media(plaintext: &[u8]) -> (Vec<u8>, SecretBytes<32>, [u8; 24]) {
    let mut key = SecretBytes::<32>::zeroed();
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(key.as_mut_bytes());
    OsRng.fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes()).expect("32-byte key");
    let ciphertext = cipher
        .encrypt(XNonce::from_slice(&nonce), plaintext)
        .unwrap_or_default();
    (ciphertext, key, nonce)
}

pub fn decrypt_media(
    ciphertext: &[u8],
    media_key_b64: &str,
    media_nonce_b64: &str,
) -> CryptoResult<Vec<u8>> {
    let (key, nonce) = decode_media_key(media_key_b64, media_nonce_b64)?;
    // Chunked containers (`SVYZCH01`) and legacy single blobs share the same
    // envelope fields, so old and new messages decode through one entry point.
    chunked::decode_media(ciphertext, &key, &nonce)
}

/// Decode the base64 media key and nonce of an E2E payload into raw key material.
///
/// Streaming saves need the key bytes without loading the whole ciphertext, so
/// the decrypt helpers above and the downloader share this parser.
pub fn decode_media_key(
    media_key_b64: &str,
    media_nonce_b64: &str,
) -> CryptoResult<(SecretBytes<32>, [u8; 24])> {
    let mut key_bytes = B64
        .decode(media_key_b64.trim())
        .map_err(|e| CryptoError::BadKey(format!("media_key: {e}")))?;
    let mut key_arr: [u8; 32] = match key_bytes.as_slice().try_into() {
        Ok(key) => key,
        Err(_) => {
            key_bytes.zeroize();
            return Err(CryptoError::BadKey("media_key должен быть 32 байта".into()));
        }
    };
    key_bytes.zeroize();
    let key = SecretBytes::new(key_arr);
    key_arr.zeroize();
    let nonce = decode_nonce(media_nonce_b64)?;
    Ok((key, nonce))
}

/// Decrypt a legacy single-blob media frame with already-decoded key material.
/// Kept crate-public for the chunked decoder and tests.
pub(crate) fn decrypt_media_with_key(
    ciphertext: &[u8],
    key: &SecretBytes<32>,
    nonce: &[u8; 24],
) -> CryptoResult<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_bytes())
        .map_err(|e| CryptoError::Format(format!("key: {e}")))?;
    cipher
        .decrypt(XNonce::from_slice(nonce), ciphertext)
        .map_err(|e| CryptoError::Decrypt(format!("media: {e}")))
}

pub fn b64_encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

/// Parse a base64 X25519 public key received from the server.
pub fn parse_public_key(public_key_b64: &str) -> CryptoResult<PublicKey> {
    let bytes = B64
        .decode(public_key_b64.trim())
        .map_err(|e| CryptoError::BadKey(format!("public_key: {e}")))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| CryptoError::BadKey("public_key должен быть 32 байта".into()))?;
    Ok(PublicKey::from(arr))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// BLAKE3 hex digest, used for chunk integrity on both the client and relay.
pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qa063_file_payload() {
        let old: MessagePayload = serde_json::from_str("{}").unwrap();
        assert!(serde_json::to_value(old)
            .unwrap()
            .get("media_plaintext_size")
            .is_none());
        let file: MessagePayload = serde_json::from_str(r#"{"media_plaintext_size":6}"#).unwrap();
        assert_eq!(
            serde_json::to_value(file).unwrap()["media_plaintext_size"],
            6
        );
    }

    #[test]
    fn x25519_identity_matches_rfc7748_section_6_1() {
        let alice = hex::decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .unwrap();
        let bob = hex::decode("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
            .unwrap();
        let identity = IdentityKeys::from_secret_b64(&B64.encode(&alice)).unwrap();
        assert_eq!(identity.secret_bytes().as_slice(), alice);
        assert_eq!(
            hex::encode(identity.public_key().as_bytes()),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        let peer = PublicKey::from(<[u8; 32]>::try_from(bob).unwrap());
        let shared = identity.static_secret().diffie_hellman(&peer);
        assert_eq!(
            hex::encode(shared.as_bytes()),
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
        );
    }

    fn identity() -> (IdentityKeys, String) {
        let id = IdentityKeys::generate();
        let user = "u1".to_string();
        (id, user)
    }

    fn recipient(id: &IdentityKeys, user_id: &str) -> RecipientKey {
        RecipientKey {
            user_id: user_id.to_string(),
            device_id: format!("{user_id}-dev"),
            public_key: id.public_key(),
        }
    }

    #[test]
    fn roundtrip_message_between_two_identities() {
        let (alice, _) = identity();
        let (bob, _) = identity();
        let payload = MessagePayload::text("привет");
        let env = encrypt_message(
            &payload,
            "chat-1",
            &[recipient(&alice, "alice"), recipient(&bob, "bob")],
        )
        .unwrap();

        let plain = bob.decrypt(&env, "chat-1", "bob", "bob-dev").unwrap();
        let decoded: MessagePayload = serde_json::from_slice(&plain).unwrap();
        assert_eq!(decoded.body, "привет");

        let mine = alice.decrypt(&env, "chat-1", "alice", "alice-dev").unwrap();
        let decoded: MessagePayload = serde_json::from_slice(&mine).unwrap();
        assert_eq!(decoded.body, "привет");
    }

    #[test]
    fn outsider_cannot_decrypt() {
        let (alice, _) = identity();
        let (bob, _) = identity();
        let (eve, _) = identity();
        let env = encrypt_message(
            &MessagePayload::text("secret"),
            "chat-1",
            &[recipient(&alice, "alice"), recipient(&bob, "bob")],
        )
        .unwrap();
        assert!(eve.decrypt(&env, "chat-1", "eve", "eve-dev").is_err());
    }

    #[test]
    fn tampering_breaks_the_tag() {
        let (alice, _) = identity();
        let (bob, _) = identity();
        let mut env = encrypt_message(
            &MessagePayload::text("secret"),
            "chat-1",
            &[recipient(&alice, "alice"), recipient(&bob, "bob")],
        )
        .unwrap();
        let mut raw = B64.decode(env.ciphertext.clone()).unwrap();
        raw[0] ^= 0x01;
        env.ciphertext = B64.encode(raw);
        assert!(bob.decrypt(&env, "chat-1", "bob", "bob-dev").is_err());
    }

    #[test]
    fn media_roundtrip_and_tamper() {
        let plain = b"fake-media-bytes";
        let (cipher, key, nonce) = encrypt_media(plain);
        assert_ne!(cipher, plain);
        let key_b64 = B64.encode(key.as_bytes());
        let nonce_b64 = B64.encode(nonce);
        let back = decrypt_media(&cipher, &key_b64, &nonce_b64).unwrap();
        assert_eq!(back, plain);

        let mut broken = cipher;
        broken[0] ^= 0xff;
        assert!(decrypt_media(&broken, &key_b64, &nonce_b64).is_err());
    }

    #[test]
    fn fingerprint_is_grouped_16_hex() {
        let id = IdentityKeys::generate();
        let fp = id.fingerprint();
        assert_eq!(fp.len(), 16 + 3);
        assert_eq!(fp.split(' ').count(), 4);
    }

    #[test]
    fn backup_export_import_roundtrip() {
        let id = IdentityKeys::generate();
        let backup = export_backup("correct horse", "device-1", &id.secret_bytes()).unwrap();
        let imported = import_backup(&backup, "correct horse").unwrap();
        assert_eq!(imported.device_id, "device-1");
        let restored = IdentityKeys::from_secret_bytes(imported.secret_bytes);
        assert_eq!(restored.public_b64(), id.public_b64());
    }

    #[test]
    fn backup_rejects_wrong_password_and_short_phrase() {
        let id = IdentityKeys::generate();
        let backup = export_backup("correct horse", "device-1", &id.secret_bytes()).unwrap();
        assert!(import_backup(&backup, "wrong horse").is_err());
        assert!(export_backup("short", "device-1", &id.secret_bytes()).is_err());
    }

    #[test]
    fn legacy_v1_envelope_still_decrypts() {
        let alice = IdentityKeys::generate();
        let bob = IdentityKeys::generate();

        // Build a v1 envelope the way an older client would: one key per user
        // with no `device_id`.
        let mut env = encrypt_message(
            &MessagePayload::text("old"),
            "chat-1",
            &[recipient(&alice, "alice"), recipient(&bob, "bob")],
        )
        .unwrap();
        env.e2e_version = E2E_VERSION_LEGACY;
        for key in &mut env.wrapped_keys {
            key.device_id = None;
        }

        let plain = bob
            .decrypt(&env, "chat-1", "bob", "unknown-device")
            .unwrap();
        let decoded: MessagePayload = serde_json::from_slice(&plain).unwrap();
        assert_eq!(decoded.body, "old");
    }

    #[test]
    fn recovery_v2_roundtrips_history_and_reads_v1() {
        let key = generate_recovery_key();
        let mut secret = [19u8; 32];
        let history = vec![wrap_identity_for_recovery(&key, "device-b", &[21; 32]).unwrap()];
        let wrapped = wrap_identity_for_recovery_v2(&key, "device-a", &secret, None, &history)
            .expect("wrap v2");
        let restored = unwrap_identity_with_recovery(&key, &wrapped).expect("unwrap v2");
        let manifest: RecoveryV2Metadata =
            serde_json::from_str(&restored.device_id).expect("v2 manifest");
        assert_eq!(manifest.device_id, "device-a");
        assert_eq!(manifest.history, history);
        let second = unwrap_identity_with_recovery(&key, &manifest.history[0]).unwrap();
        assert_eq!(second.device_id, "device-b");
        assert_eq!(second.secret_bytes, [21; 32]);
        assert_eq!(restored.secret_bytes, secret);
        secret.zeroize();

        let legacy =
            wrap_identity_for_recovery(&key, "device-a", &[19u8; 32]).expect("wrap legacy");
        let restored = unwrap_identity_with_recovery(&key, &legacy).expect("unwrap legacy");
        assert_eq!(restored.device_id, "device-a");
    }
}
