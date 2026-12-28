//! End-to-end sealed developer feedback; the relay handles only the envelope.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use messeger_shared::{
    DeveloperFeedbackEnvelope, DeveloperFeedbackPayload, DEVELOPER_FEEDBACK_MAX_APP_VERSION_CHARS,
    DEVELOPER_FEEDBACK_MAX_BODY, DEVELOPER_FEEDBACK_MAX_CONTACT_CHARS, DEVELOPER_FEEDBACK_MAX_KID,
    DEVELOPER_FEEDBACK_MAX_LOGS_BYTES, DEVELOPER_FEEDBACK_MAX_PLATFORM_CHARS,
    DEVELOPER_FEEDBACK_MAX_TEXT_CHARS,
};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

pub const DEVELOPER_FEEDBACK_ENVELOPE_VERSION: u8 = 1;
const FEEDBACK_HKDF_INFO: &[u8] = b"svyaz-developer-feedback-v1";
const FEEDBACK_AAD_DOMAIN: &[u8] = FEEDBACK_HKDF_INFO;

#[derive(Debug, thiserror::Error)]
pub enum DeveloperFeedbackError {
    #[error("invalid developer-feedback input: {0}")]
    Invalid(&'static str),
    #[error("developer-feedback encryption failed")]
    Encrypt,
    #[error("developer-feedback decryption failed")]
    Decrypt,
}

pub fn generate_developer_feedback_keypair() -> (Zeroizing<[u8; 32]>, [u8; 32]) {
    let secret_bytes = super::random_seed();
    let secret = StaticSecret::from(*secret_bytes);
    let public = PublicKey::from(&secret);
    (secret_bytes, *public.as_bytes())
}

fn validate_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid.len() <= DEVELOPER_FEEDBACK_MAX_KID
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_payload(payload: &DeveloperFeedbackPayload) -> Result<(), DeveloperFeedbackError> {
    if payload.text.chars().count() > DEVELOPER_FEEDBACK_MAX_TEXT_CHARS {
        return Err(DeveloperFeedbackError::Invalid("text"));
    }
    if payload
        .contact
        .as_ref()
        .is_some_and(|s| s.chars().count() > DEVELOPER_FEEDBACK_MAX_CONTACT_CHARS)
    {
        return Err(DeveloperFeedbackError::Invalid("contact"));
    }
    if payload
        .logs
        .as_ref()
        .is_some_and(|s| s.len() > DEVELOPER_FEEDBACK_MAX_LOGS_BYTES)
    {
        return Err(DeveloperFeedbackError::Invalid("logs"));
    }
    if payload.platform.chars().count() > DEVELOPER_FEEDBACK_MAX_PLATFORM_CHARS {
        return Err(DeveloperFeedbackError::Invalid("platform"));
    }
    if payload.app_version.chars().count() > DEVELOPER_FEEDBACK_MAX_APP_VERSION_CHARS {
        return Err(DeveloperFeedbackError::Invalid("app_version"));
    }
    Ok(())
}

fn aad(v: u8, kid: &str, epk: &[u8; 32]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(FEEDBACK_AAD_DOMAIN.len() + 1 + 1 + kid.len() + epk.len());
    aad.extend_from_slice(FEEDBACK_AAD_DOMAIN);
    aad.push(v);
    aad.push(kid.len() as u8);
    aad.extend_from_slice(kid.as_bytes());
    aad.extend_from_slice(epk);
    aad
}

fn derive_key(shared: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DeveloperFeedbackError> {
    let hk = Hkdf::<Sha256>::new(None, shared);
    let mut key = Zeroizing::new([0u8; 32]);
    hk.expand(FEEDBACK_HKDF_INFO, &mut *key)
        .map_err(|_| DeveloperFeedbackError::Encrypt)?;
    Ok(key)
}

pub fn seal_developer_feedback(
    public: &[u8; 32],
    kid: &str,
    payload: &DeveloperFeedbackPayload,
) -> Result<DeveloperFeedbackEnvelope, DeveloperFeedbackError> {
    if !validate_kid(kid) {
        return Err(DeveloperFeedbackError::Invalid("kid"));
    }
    validate_payload(payload)?;
    let ephemeral = StaticSecret::from(*super::random_seed());
    let epk = PublicKey::from(&ephemeral);
    let epk_bytes = *epk.as_bytes();
    let shared = ephemeral.diffie_hellman(&PublicKey::from(*public));
    if !shared.was_contributory() {
        return Err(DeveloperFeedbackError::Invalid(
            "non-contributory public key",
        ));
    }
    let key = derive_key(shared.as_bytes())?;
    let cipher =
        XChaCha20Poly1305::new_from_slice(&*key).map_err(|_| DeveloperFeedbackError::Encrypt)?;
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let plaintext =
        Zeroizing::new(serde_json::to_vec(payload).map_err(|_| DeveloperFeedbackError::Encrypt)?);
    let aad = aad(DEVELOPER_FEEDBACK_ENVELOPE_VERSION, kid, &epk_bytes);
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| DeveloperFeedbackError::Encrypt)?;
    let envelope = DeveloperFeedbackEnvelope {
        v: DEVELOPER_FEEDBACK_ENVELOPE_VERSION,
        kid: kid.to_owned(),
        epk: B64.encode(epk_bytes),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ciphertext),
    };
    check_size(&envelope)?;
    Ok(envelope)
}

fn check_size(envelope: &DeveloperFeedbackEnvelope) -> Result<(), DeveloperFeedbackError> {
    if envelope.ciphertext.len() > DEVELOPER_FEEDBACK_MAX_BODY
        || serde_json::to_vec(envelope)
            .map_err(|_| DeveloperFeedbackError::Invalid("encoding"))?
            .len()
            > DEVELOPER_FEEDBACK_MAX_BODY
    {
        return Err(DeveloperFeedbackError::Invalid("envelope size"));
    }
    Ok(())
}

pub fn validate_envelope(
    envelope: &DeveloperFeedbackEnvelope,
) -> Result<(), DeveloperFeedbackError> {
    let decoded = decode(envelope)?;
    // A public, fixed scalar suffices for the receiver's low-order point check.
    if !StaticSecret::from([0x42; 32])
        .diffie_hellman(&PublicKey::from(decoded.epk))
        .was_contributory()
    {
        return Err(DeveloperFeedbackError::Invalid("non-contributory epk"));
    }
    Ok(())
}

struct Decoded {
    epk: [u8; 32],
    nonce: [u8; 24],
    ciphertext: Vec<u8>,
}

fn decode(envelope: &DeveloperFeedbackEnvelope) -> Result<Decoded, DeveloperFeedbackError> {
    if envelope.v != DEVELOPER_FEEDBACK_ENVELOPE_VERSION
        || !validate_kid(&envelope.kid)
        || envelope.epk.len() != 44
        || envelope.nonce.len() != 32
    {
        return Err(DeveloperFeedbackError::Invalid("envelope metadata"));
    }
    check_size(envelope)?;
    let epk: [u8; 32] = B64
        .decode(&envelope.epk)
        .map_err(|_| DeveloperFeedbackError::Invalid("epk"))?
        .try_into()
        .map_err(|_| DeveloperFeedbackError::Invalid("epk"))?;
    let nonce: [u8; 24] = B64
        .decode(&envelope.nonce)
        .map_err(|_| DeveloperFeedbackError::Invalid("nonce"))?
        .try_into()
        .map_err(|_| DeveloperFeedbackError::Invalid("nonce"))?;
    let ciphertext = B64
        .decode(&envelope.ciphertext)
        .map_err(|_| DeveloperFeedbackError::Invalid("ciphertext"))?;
    if ciphertext.len() < 16 {
        return Err(DeveloperFeedbackError::Invalid("missing tag"));
    }
    Ok(Decoded {
        epk,
        nonce,
        ciphertext,
    })
}

pub fn open_developer_feedback(
    secret: &[u8; 32],
    envelope: &DeveloperFeedbackEnvelope,
) -> Result<DeveloperFeedbackPayload, DeveloperFeedbackError> {
    let Decoded {
        epk,
        nonce,
        ciphertext,
    } = decode(envelope)?;
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(epk));
    if !shared.was_contributory() {
        return Err(DeveloperFeedbackError::Decrypt);
    }
    let key = derive_key(shared.as_bytes())?;
    let cipher =
        XChaCha20Poly1305::new_from_slice(&*key).map_err(|_| DeveloperFeedbackError::Decrypt)?;
    let aad = aad(envelope.v, &envelope.kid, &epk);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| DeveloperFeedbackError::Decrypt)?,
    );
    let payload: DeveloperFeedbackPayload = serde_json::from_slice(plaintext.as_slice())
        .map_err(|_| DeveloperFeedbackError::Decrypt)?;
    validate_payload(&payload).map_err(|_| DeveloperFeedbackError::Decrypt)?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use messeger_shared::DeveloperFeedbackKind;

    fn payload() -> DeveloperFeedbackPayload {
        DeveloperFeedbackPayload {
            kind: DeveloperFeedbackKind::Bug,
            text: "Reproducible issue".into(),
            contact: Some("user@example.test".into()),
            logs: Some("safe diagnostic log".into()),
            platform: "Windows".into(),
            app_version: "1.2.4".into(),
        }
    }

    #[test]
    fn roundtrip_and_ephemeral_keys_are_unique() {
        let (secret, public) = generate_developer_feedback_keypair();
        let first = seal_developer_feedback(&public, "release-1", &payload()).unwrap();
        let second = seal_developer_feedback(&public, "release-1", &payload()).unwrap();
        assert!(open_developer_feedback(&secret, &first).unwrap() == payload());
        assert_ne!(first.epk, second.epk);
        assert_ne!(first.nonce, second.nonce);
    }

    #[test]
    fn rejects_tampering_of_every_authenticated_envelope_field() {
        let (secret, public) = generate_developer_feedback_keypair();
        let original = seal_developer_feedback(&public, "release-1", &payload()).unwrap();
        for mutate in 0..9 {
            let mut changed = original.clone();
            match mutate {
                0 => changed.v = 2,
                1 => changed.kid = "release-2".into(),
                2 => changed.epk = B64.encode([7u8; 32]),
                3 => changed.nonce = B64.encode([9u8; 24]),
                4 => changed.epk = B64.encode([1; 31]),
                5 => changed.nonce = B64.encode([1; 23]),
                6 => changed.ciphertext = B64.encode([1; 15]),
                7 => changed.epk = B64.encode([0; 32]),
                _ => {
                    let mut bytes = B64.decode(&original.ciphertext).unwrap();
                    bytes[0] ^= 1;
                    changed.ciphertext = B64.encode(bytes);
                }
            }
            assert!(open_developer_feedback(&secret, &changed).is_err());
        }
    }

    #[test]
    fn rejects_wrong_key_and_all_zero_public_key() {
        let (secret, public) = generate_developer_feedback_keypair();
        let envelope = seal_developer_feedback(&public, "release-1", &payload()).unwrap();
        let (wrong_secret, _) = generate_developer_feedback_keypair();
        assert!(open_developer_feedback(&wrong_secret, &envelope).is_err());
        assert!(seal_developer_feedback(&[0; 32], "release-1", &payload()).is_err());
        assert!(open_developer_feedback(&[0; 32], &envelope).is_err());
        assert!(!secret.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn validates_kid_and_payload_limits() {
        let (_secret, public) = generate_developer_feedback_keypair();
        let too_long_kid = "x".repeat(65);
        for kid in ["", "has space", too_long_kid.as_str()] {
            assert!(seal_developer_feedback(&public, kid, &payload()).is_err());
        }
        let mut too_long = payload();
        too_long.text = "x".repeat(DEVELOPER_FEEDBACK_MAX_TEXT_CHARS + 1);
        assert!(seal_developer_feedback(&public, "k", &too_long).is_err());
        let mut too_many_logs = payload();
        too_many_logs.logs = Some("x".repeat(DEVELOPER_FEEDBACK_MAX_LOGS_BYTES + 1));
        assert!(seal_developer_feedback(&public, "k", &too_many_logs).is_err());
        too_many_logs.logs = Some("\0".repeat(DEVELOPER_FEEDBACK_MAX_LOGS_BYTES));
        assert!(seal_developer_feedback(&public, "k", &too_many_logs).is_err());
    }

    #[test]
    fn strict_payload_and_envelope_deserialization() {
        assert!(serde_json::from_str::<DeveloperFeedbackPayload>(
            r#"{"kind":"bug","text":"x","contact":null,"logs":null,"platform":"p","app_version":"v","extra":1}"#
        )
        .is_err());
        assert!(serde_json::from_str::<DeveloperFeedbackEnvelope>(
            r#"{"v":1,"kid":"k","epk":"AA==","nonce":"AA==","ciphertext":"AA==","extra":1}"#
        )
        .is_err());
    }
}
