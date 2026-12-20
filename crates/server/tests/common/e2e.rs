//! Helpers for integration tests that need a genuine, decryptable E2E envelope.

use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
use messeger_shared::E2eEnvelope;

/// Deterministic identity keys for tests that register the matching public key.
pub fn identity(seed: u8) -> IdentityKeys {
    IdentityKeys::from_secret_bytes([seed; 32])
}

/// Encrypt a text payload for the listed recipient devices using the same
/// production crypto path as clients. Tuples are `(user_id, device_id, keys)`.
pub fn encrypt_text(
    chat_id: &str,
    body: impl Into<String>,
    recipients: &[(&str, &str, &IdentityKeys)],
) -> E2eEnvelope {
    let recipient_keys = recipients
        .iter()
        .map(|(user_id, device_id, identity)| RecipientKey {
            user_id: (*user_id).to_string(),
            device_id: (*device_id).to_string(),
            public_key: identity.public_key(),
        })
        .collect::<Vec<_>>();
    encrypt_message(&MessagePayload::text(body), chat_id, &recipient_keys)
        .expect("encrypt integration-test E2E payload")
}

/// Encrypt fixture text for opaque test recipients when a test only exercises
/// relay behavior and does not need to decrypt on a registered device.
pub fn encrypt_text_for_fixture(chat_id: &str, body: impl Into<String>) -> E2eEnvelope {
    encrypt_text(chat_id, body, &[("fixture", "test-device", &identity(1))])
}

#[allow(dead_code)] // Integration tests compile this module separately.
pub fn media_envelope(chat_id: &str) -> String {
    serde_json::to_string(&encrypt_text_for_fixture(chat_id, "media")).unwrap()
}
