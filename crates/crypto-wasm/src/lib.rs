//! Browser bindings for `messeger-crypto`.
//!
//! Every function here is a thin, JSON-in/JSON-out wrapper around the exact
//! primitives used by the native Windows/Android clients, so an envelope,
//! media blob, backup or recovery package produced by one side decrypts on the
//! other. Nothing is re-implemented in JavaScript.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use crypto_core as messeger_crypto;
use messeger_crypto::{
    b64_encode, decrypt_account_snapshot, decrypt_account_snapshot_with_recovery_key,
    decrypt_media, encrypt_account_snapshot, encrypt_account_snapshot_with_recovery_key,
    encrypt_media, encrypt_message, export_backup, export_backup_with_root, fingerprint,
    generate_recovery_key, hash_pin, identity_id_for_public, import_backup, parse_public_key,
    recovery_auth_verifier, seal_for_device, unwrap_identity_with_recovery, verify_migration_cert,
    verify_pin, wrap_identity_for_recovery, wrap_identity_for_recovery_with_root, IdentityKeys,
    IdentityRootKey, MessagePayload, RecipientKey,
};
use messeger_shared::{AccountSnapshotData, E2eEnvelope, MigrationCert};
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use zeroize::Zeroize;
mod ratchet;

/// Worker startup probe. No key material crosses the JS boundary. A false
/// result disables the new suite, never silently downgrades a protected chat.
#[wasm_bindgen]
pub fn ratchet_self_test() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let mut probe = [0; 32];
        if getrandom04::fill(&mut probe).is_err() || getrandom::getrandom(&mut probe).is_err() {
            return false;
        }
    }
    messeger_crypto::ratchet::self_test()
}

/// Verify public material against a caller-pinned root. No private state is
/// returned to JavaScript or accepted as part of this strict DTO.
#[wasm_bindgen]
pub fn ratchet_verify_bundle(root: &str, json: &str, now_ms: u64) -> bool {
    root.len() == 44
        && json.len() <= 65536
        && serde_json::from_str::<messeger_shared::ratchet::KeyBundle>(json).is_ok_and(|bundle| {
            bundle.keys.len() <= 50
                && messeger_crypto::ratchet::verify_bundle(root, &bundle, now_ms).is_ok()
        })
}

#[test]
fn independent_ed25519_bundle_vector() {
    let vector: serde_json::Value =
        serde_json::from_str(include_str!("../tests/bundle.json")).unwrap();
    let root = vector["root"].as_str().unwrap();
    let bundle = vector["bundle"].to_string();
    assert!(ratchet_verify_bundle(root, &bundle, 1));
    assert!(!ratchet_verify_bundle(root, &bundle, 2));
    assert!(ratchet_self_test());
}

fn js_err(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

/// Seal a strict developer-feedback payload for the pinned developer key.
/// `public_b64` is the raw 32-byte X25519 public key, standard base64 encoded.
#[wasm_bindgen]
pub fn seal_developer_feedback(
    public_b64: &str,
    kid: &str,
    payload_json: &str,
) -> Result<String, JsValue> {
    let public_bytes = B64.decode(public_b64.trim()).map_err(js_err)?;
    let public: [u8; 32] = public_bytes
        .try_into()
        .map_err(|_| js_err("developer feedback public key must be 32 bytes"))?;
    let payload: messeger_shared::DeveloperFeedbackPayload =
        serde_json::from_str(payload_json).map_err(js_err)?;
    let envelope =
        messeger_crypto::developer_feedback::seal_developer_feedback(&public, kid, &payload)
            .map_err(js_err)?;
    serde_json::to_string(&envelope).map_err(js_err)
}

#[derive(Deserialize)]
struct RecipientJson {
    user_id: String,
    device_id: String,
    public_key: String,
}

#[derive(serde::Serialize)]
struct IdentityJson {
    secret_b64: String,
    public_b64: String,
}

#[derive(serde::Serialize)]
struct BackupJson {
    device_id: String,
    secret_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_root_secret: Option<String>,
}

#[derive(serde::Serialize)]
struct IdentityRootJson {
    secret_b64: String,
    public_b64: String,
    fingerprint: String,
    identity_id: String,
}

fn decode_secret32(secret_b64: &str) -> Result<[u8; 32], JsValue> {
    let mut bytes = B64.decode(secret_b64.trim()).map_err(js_err)?;
    let secret: [u8; 32] = match bytes.as_slice().try_into() {
        Ok(secret) => secret,
        Err(_) => {
            bytes.zeroize();
            return Err(js_err("identity_secret должен быть 32 байта"));
        }
    };
    bytes.zeroize();
    Ok(secret)
}

/// Generate a new X25519 identity. Returns `{ secret_b64, public_b64 }`.
#[wasm_bindgen]
pub fn identity_generate() -> String {
    let identity = IdentityKeys::generate();
    serde_json::to_string(&IdentityJson {
        secret_b64: identity.secret_b64(),
        public_b64: identity.public_b64(),
    })
    .unwrap_or_default()
}

/// Derive the public key from a stored secret (used when restoring a profile).
#[wasm_bindgen]
pub fn identity_public(secret_b64: &str) -> Result<String, JsValue> {
    let identity = IdentityKeys::from_secret_b64(secret_b64).map_err(js_err)?;
    Ok(identity.public_b64())
}

/// Encrypt one message payload for every recipient device.
/// `recipients_json = [{ user_id, device_id, public_key }]`.
#[wasm_bindgen]
pub fn encrypt_message_json(
    chat_id: &str,
    payload_json: &str,
    recipients_json: &str,
) -> Result<String, JsValue> {
    let payload: MessagePayload = serde_json::from_str(payload_json).map_err(js_err)?;
    let raw: Vec<RecipientJson> = serde_json::from_str(recipients_json).map_err(js_err)?;
    let mut recipients = Vec::with_capacity(raw.len());
    for r in raw {
        recipients.push(RecipientKey {
            user_id: r.user_id,
            device_id: r.device_id,
            public_key: parse_public_key(&r.public_key).map_err(js_err)?,
        });
    }
    let envelope = encrypt_message(&payload, chat_id, &recipients).map_err(js_err)?;
    serde_json::to_string(&envelope).map_err(js_err)
}

/// Decrypt an envelope addressed to this device. Returns the payload JSON.
/// Missing device keys throw `no_wrapped_key: <message>`. Keep the original
/// message for older clients that look for the Russian hint.
#[wasm_bindgen]
pub fn decrypt_message_json(
    secret_b64: &str,
    chat_id: &str,
    me_id: &str,
    device_id: &str,
    envelope_json: &str,
) -> Result<String, JsValue> {
    let identity = IdentityKeys::from_secret_b64(secret_b64).map_err(js_err)?;
    let envelope: E2eEnvelope = serde_json::from_str(envelope_json).map_err(js_err)?;
    let bytes = identity
        .decrypt(&envelope, chat_id, me_id, device_id)
        .map_err(|error| match error {
            messeger_crypto::CryptoError::NoWrappedKey => {
                js_err(format!("no_wrapped_key: {error}"))
            }
            _ => js_err(error),
        })?;
    String::from_utf8(bytes).map_err(js_err)
}

/// Media blob + its one-time key material, as raw bytes for the JS encoder.
#[wasm_bindgen]
pub struct EncryptedMedia {
    ciphertext: Vec<u8>,
    key_b64: String,
    nonce_b64: String,
}

#[wasm_bindgen]
impl EncryptedMedia {
    #[wasm_bindgen(getter)]
    pub fn ciphertext(&self) -> Vec<u8> {
        self.ciphertext.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn key_b64(&self) -> String {
        self.key_b64.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn nonce_b64(&self) -> String {
        self.nonce_b64.clone()
    }
}

#[wasm_bindgen]
pub fn encrypt_media_bytes(plaintext: &[u8]) -> EncryptedMedia {
    let (ciphertext, key, nonce) = encrypt_media(plaintext);
    EncryptedMedia {
        ciphertext,
        key_b64: b64_encode(key.as_bytes()),
        nonce_b64: b64_encode(&nonce),
    }
}

#[wasm_bindgen]
pub fn decrypt_media_bytes(
    ciphertext: &[u8],
    key_b64: &str,
    nonce_b64: &str,
) -> Result<Vec<u8>, JsValue> {
    decrypt_media(ciphertext, key_b64, nonce_b64).map_err(js_err)
}

/// Encode a blob as a `SVYZCH01` content-defined container.
#[wasm_bindgen]
pub fn encrypt_media_chunked_bytes(plaintext: &[u8]) -> Result<EncryptedMedia, JsValue> {
    let (ciphertext, key, nonce) =
        messeger_crypto::encrypt_media_chunked(plaintext).map_err(js_err)?;
    Ok(EncryptedMedia {
        ciphertext,
        key_b64: b64_encode(key.as_bytes()),
        nonce_b64: b64_encode(&nonce),
    })
}

#[derive(serde::Serialize)]
struct ChunkRangeJson {
    start: u32,
    end: u32,
}

/// Uploadable byte ranges; the first one carries the container header.
#[wasm_bindgen]
pub fn chunk_frame_ranges_json(container: &[u8]) -> Result<String, JsValue> {
    let ranges = messeger_crypto::chunk_frame_ranges(container).map_err(js_err)?;
    let ranges: Vec<ChunkRangeJson> = ranges
        .into_iter()
        .map(|range| ChunkRangeJson {
            start: range.start as u32,
            end: range.end as u32,
        })
        .collect();
    serde_json::to_string(&ranges).map_err(js_err)
}

#[wasm_bindgen]
pub fn is_chunked_media(container: &[u8]) -> bool {
    messeger_crypto::is_chunked(container)
}

#[wasm_bindgen]
pub fn blake3_hex(bytes: &[u8]) -> String {
    messeger_crypto::blake3_hex(bytes)
}

#[wasm_bindgen]
pub fn sha256_hex(bytes: &[u8]) -> String {
    messeger_crypto::sha256_hex(bytes)
}

#[wasm_bindgen]
pub fn public_fingerprint(public_b64: &str) -> String {
    fingerprint(public_b64)
}

#[wasm_bindgen]
pub fn export_backup_json(
    password: &str,
    device_id: &str,
    secret_b64: &str,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let exported = export_backup(password, device_id, &secret);
    secret.zeroize();
    exported.map_err(js_err)
}

/// Stage 4A: backup that also embeds the permanent portable identity root.
#[wasm_bindgen]
pub fn export_backup_with_root_json(
    password: &str,
    device_id: &str,
    secret_b64: &str,
    root_secret_b64: &str,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let mut root = decode_secret32(root_secret_b64)?;
    let exported = export_backup_with_root(password, device_id, &secret, Some(&root));
    secret.zeroize();
    root.zeroize();
    exported.map_err(js_err)
}

#[wasm_bindgen]
pub fn import_backup_json(backup: &str, password: &str) -> Result<String, JsValue> {
    let imported = import_backup(backup, password).map_err(js_err)?;
    let mut secret = imported.secret_bytes;
    let mut root = imported.identity_root_secret;
    let encoded = serde_json::to_string(&BackupJson {
        device_id: imported.device_id,
        secret_b64: b64_encode(&secret),
        identity_root_secret: root.as_ref().map(|value| b64_encode(value)),
    });
    secret.zeroize();
    if let Some(value) = root.as_mut() {
        value.zeroize();
    }
    encoded.map_err(js_err)
}

// -- stage 4A: portable identity root, snapshot and migration cert ----------

#[wasm_bindgen]
pub fn identity_root_generate() -> String {
    let root = IdentityRootKey::generate();
    let mut secret = root.secret_bytes();
    let encoded = serde_json::to_string(&IdentityRootJson {
        secret_b64: b64_encode(&secret),
        public_b64: root.public_b64(),
        fingerprint: root.fingerprint(),
        identity_id: root.identity_id(),
    })
    .unwrap_or_default();
    secret.zeroize();
    encoded
}

#[wasm_bindgen]
pub fn identity_root_public(secret_b64: &str) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let root = IdentityRootKey::from_secret_bytes(secret);
    secret.zeroize();
    Ok(root.public_b64())
}

#[wasm_bindgen]
pub fn identity_root_fingerprint(public_b64: &str) -> String {
    fingerprint(public_b64)
}

#[wasm_bindgen]
pub fn identity_root_id(public_b64: &str) -> String {
    identity_id_for_public(public_b64).unwrap_or_default()
}

#[wasm_bindgen]
pub fn identity_root_signed_bind(
    secret_b64: &str,
    username: &str,
    node_id: &str,
    timestamp: f64,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let root = IdentityRootKey::from_secret_bytes(secret);
    secret.zeroize();
    Ok(root.sign_identity_bind(username, node_id, timestamp.round() as i64))
}

/// Sign a migration certificate JSON with the permanent root key. The cert
/// must name the same `identity_pubkey` as the key generated from `secret_b64`.
#[wasm_bindgen]
pub fn identity_root_sign_migration_cert(
    secret_b64: &str,
    cert_json: &str,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let root = IdentityRootKey::from_secret_bytes(secret);
    secret.zeroize();
    let mut cert: MigrationCert = serde_json::from_str(cert_json).map_err(js_err)?;
    root.sign_migration_cert(&mut cert).map_err(js_err)?;
    serde_json::to_string(&cert).map_err(js_err)
}

#[wasm_bindgen]
pub fn verify_migration_cert_json(cert_json: &str) -> Result<(), JsValue> {
    let cert: MigrationCert = serde_json::from_str(cert_json).map_err(js_err)?;
    verify_migration_cert(&cert).map_err(js_err)
}

#[wasm_bindgen]
pub fn encrypt_account_snapshot_json(
    password: &str,
    snapshot_json: &str,
) -> Result<String, JsValue> {
    let snapshot: AccountSnapshotData = serde_json::from_str(snapshot_json).map_err(js_err)?;
    encrypt_account_snapshot(password, &snapshot).map_err(js_err)
}

#[wasm_bindgen]
pub fn decrypt_account_snapshot_json(file: &str, password: &str) -> Result<String, JsValue> {
    let snapshot = decrypt_account_snapshot(file, password).map_err(js_err)?;
    serde_json::to_string(&snapshot).map_err(js_err)
}

#[wasm_bindgen]
pub fn encrypt_account_snapshot_with_recovery_json(
    recovery_key: &str,
    snapshot_json: &str,
) -> Result<String, JsValue> {
    let snapshot: AccountSnapshotData = serde_json::from_str(snapshot_json).map_err(js_err)?;
    encrypt_account_snapshot_with_recovery_key(recovery_key, &snapshot).map_err(js_err)
}

#[wasm_bindgen]
pub fn decrypt_account_snapshot_with_recovery_json(
    file: &str,
    recovery_key: &str,
) -> Result<String, JsValue> {
    let snapshot =
        decrypt_account_snapshot_with_recovery_key(file, recovery_key).map_err(js_err)?;
    serde_json::to_string(&snapshot).map_err(js_err)
}

#[wasm_bindgen]
pub fn wrap_identity_for_recovery_with_root_json(
    recovery_key: &str,
    device_id: &str,
    secret_b64: &str,
    root_secret_b64: &str,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let mut root = decode_secret32(root_secret_b64)?;
    let wrapped =
        wrap_identity_for_recovery_with_root(recovery_key, device_id, &secret, Some(&root));
    secret.zeroize();
    root.zeroize();
    wrapped.map_err(js_err)
}

// -- personal recovery key (strict privacy mode) ----------------------------

#[wasm_bindgen]
pub fn new_recovery_key() -> String {
    generate_recovery_key()
}

#[wasm_bindgen]
pub fn recovery_verifier(recovery_key: &str) -> Result<String, JsValue> {
    recovery_auth_verifier(recovery_key).map_err(js_err)
}

#[wasm_bindgen]
pub fn wrap_identity_for_recovery_json(
    recovery_key: &str,
    device_id: &str,
    secret_b64: &str,
) -> Result<String, JsValue> {
    let mut secret = decode_secret32(secret_b64)?;
    let wrapped = wrap_identity_for_recovery(recovery_key, device_id, &secret);
    secret.zeroize();
    wrapped.map_err(js_err)
}

#[wasm_bindgen]
pub fn unwrap_identity_with_recovery_json(
    recovery_key: &str,
    wrapped: &str,
) -> Result<String, JsValue> {
    let imported = unwrap_identity_with_recovery(recovery_key, wrapped).map_err(js_err)?;
    let mut secret = imported.secret_bytes;
    let mut root = imported.identity_root_secret;
    let encoded = serde_json::to_string(&BackupJson {
        device_id: imported.device_id,
        secret_b64: b64_encode(&secret),
        identity_root_secret: root.as_ref().map(|value| b64_encode(value)),
    });
    secret.zeroize();
    if let Some(value) = root.as_mut() {
        value.zeroize();
    }
    encoded.map_err(js_err)
}

// -- device-to-device history sync ------------------------------------------

#[wasm_bindgen]
pub fn seal_history_for_device(public_key_b64: &str, plaintext: &str) -> Result<String, JsValue> {
    seal_for_device(public_key_b64, plaintext).map_err(js_err)
}

#[wasm_bindgen]
pub fn open_sealed_history(secret_b64: &str, sealed: &str) -> Result<String, JsValue> {
    let identity = IdentityKeys::from_secret_b64(secret_b64).map_err(js_err)?;
    messeger_crypto::open_sealed_for_device(&identity, sealed).map_err(js_err)
}

#[wasm_bindgen]
pub fn export_sync_bundle_json(passphrase: &str, plaintext: &str) -> Result<String, JsValue> {
    messeger_crypto::export_sync_bundle(passphrase, plaintext).map_err(js_err)
}

#[wasm_bindgen]
pub fn import_sync_bundle_json(bundle: &str, passphrase: &str) -> Result<String, JsValue> {
    messeger_crypto::import_sync_bundle(bundle, passphrase).map_err(js_err)
}

// -- local PIN lock ---------------------------------------------------------

#[wasm_bindgen]
pub fn hash_pin_json(pin: &str) -> Result<String, JsValue> {
    let (salt, hash) = hash_pin(pin).map_err(js_err)?;
    Ok(serde_json::json!({ "salt_b64": salt, "hash_b64": hash }).to_string())
}

#[wasm_bindgen]
pub fn verify_pin_json(pin: &str, salt_b64: &str, hash_b64: &str) -> bool {
    verify_pin(pin, salt_b64, hash_b64)
}

// -- local photo sanitizing (EXIF/GPS removal) -----------------------------

/// Result of one sanitize run, exposed field-by-field so the browser never has
/// to base64-encode a multi-megabyte photo just to move it back into WASM.
#[wasm_bindgen]
pub struct SanitizedImageJs {
    bytes: Vec<u8>,
    mime: String,
    width: u32,
    height: u32,
    original_size: usize,
    sanitized_size: usize,
    stripped_metadata: bool,
    animated: bool,
}

#[wasm_bindgen]
impl SanitizedImageJs {
    #[wasm_bindgen(getter)]
    pub fn bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    #[wasm_bindgen(getter)]
    pub fn mime(&self) -> String {
        self.mime.clone()
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[wasm_bindgen(getter, js_name = originalSize)]
    pub fn original_size(&self) -> usize {
        self.original_size
    }

    #[wasm_bindgen(getter, js_name = sanitizedSize)]
    pub fn sanitized_size(&self) -> usize {
        self.sanitized_size
    }

    #[wasm_bindgen(getter, js_name = strippedMetadata)]
    pub fn stripped_metadata(&self) -> bool {
        self.stripped_metadata
    }

    #[wasm_bindgen(getter)]
    pub fn animated(&self) -> bool {
        self.animated
    }
}

fn to_js(value: messeger_media_sanitize::SanitizedImage) -> SanitizedImageJs {
    SanitizedImageJs {
        bytes: value.bytes,
        mime: value.mime,
        width: value.width,
        height: value.height,
        original_size: value.original_size,
        sanitized_size: value.sanitized_size,
        stripped_metadata: value.stripped_metadata,
        animated: value.animated,
    }
}

/// Strip EXIF/GPS/XMP/IPTC, apply EXIF orientation and downscale a photo.
/// Throws a JS error for unsupported or hostile input; callers fall back to
/// sending the original bytes.
#[wasm_bindgen]
pub fn sanitize_image(
    bytes: &[u8],
    max_dimension: u32,
    jpeg_quality: u8,
    force_jpeg: bool,
) -> Result<SanitizedImageJs, JsValue> {
    let opts = messeger_media_sanitize::SanitizeOptions {
        max_dimension,
        jpeg_quality,
        force_jpeg,
        ..messeger_media_sanitize::SanitizeOptions::default()
    };
    messeger_media_sanitize::sanitize_image(bytes, opts)
        .map(to_js)
        .map_err(js_err)
}

/// Sanitize an avatar: JPEG, at most 512 px, under 120 KiB.
#[wasm_bindgen]
pub fn sanitize_avatar(bytes: &[u8]) -> Result<SanitizedImageJs, JsValue> {
    messeger_media_sanitize::sanitize_avatar(bytes)
        .map(to_js)
        .map_err(js_err)
}
