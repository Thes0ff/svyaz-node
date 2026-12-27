//! Blind APNs delivery for iOS devices.
//!
//! The relay never knows what a notification is about: the payload only says
//! “messager has something for you” plus the chat id and kind. It carries no
//! message text, filename, sender name or any other metadata.
//!
//! Configured through environment variables. When any of them is missing the
//! module stays silently disabled, so development and tests keep working
//! without an Apple developer account.

use crate::db::PushToken;
use base64::Engine as _;
use p256::ecdsa::{
    signature::{Signer, Verifier},
    Signature, SigningKey, VerifyingKey,
};
use p256::pkcs8::DecodePrivateKey;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Tokens are valid for one hour; Apple recommends refreshing well before
/// that. Forty-five minutes keeps the cache effective without ever expiring.
const JWT_TTL: Duration = Duration::from_secs(45 * 60);

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key).as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes") | Ok("on")
    )
}

/// APNs credentials read once at startup.
#[derive(Debug, Clone)]
pub struct ApnsConfig {
    pub key_path: PathBuf,
    pub key_id: String,
    pub team_id: String,
    pub bundle_id: String,
    pub sandbox: bool,
}

impl ApnsConfig {
    /// `None` unless every credential variable is present.
    pub fn from_env() -> Option<Self> {
        let key_path = env_nonempty("MESSEGER_APNS_KEY_PATH");
        let key_id = env_nonempty("MESSEGER_APNS_KEY_ID");
        let team_id = env_nonempty("MESSEGER_APNS_TEAM_ID");
        let bundle_id = env_nonempty("MESSEGER_APNS_BUNDLE_ID");
        let sandbox = env_flag("MESSEGER_APNS_SANDBOX");
        let any =
            key_path.is_some() || key_id.is_some() || team_id.is_some() || bundle_id.is_some();
        match (key_path, key_id, team_id, bundle_id) {
            (Some(key_path), Some(key_id), Some(team_id), Some(bundle_id)) => Some(Self {
                key_path: PathBuf::from(key_path),
                key_id,
                team_id,
                bundle_id,
                sandbox,
            }),
            _ if any => {
                warn!("[apns] incomplete configuration — push delivery stays disabled");
                None
            }
            _ => None,
        }
    }
}

/// What the blind payload announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushKind {
    Message,
    Call,
}

impl PushKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PushKind::Message => "message",
            PushKind::Call => "call",
        }
    }
}

/// The exact JSON sent to Apple. Deliberately boring: no text, no names.
pub fn blind_payload(kind: PushKind, chat_id: &str) -> Value {
    localized_payload(kind, chat_id, crate::setup::language_is_russian())
}

fn localized_payload(kind: PushKind, chat_id: &str, ru: bool) -> Value {
    let (title, body) = if ru {
        (
            "Связь",
            if kind == PushKind::Call {
                "Входящий звонок"
            } else {
                "Новое сообщение"
            },
        )
    } else {
        (
            "Svyaz",
            if kind == PushKind::Call {
                "Incoming call"
            } else {
                "New message"
            },
        )
    };
    json!({
        "aps": {
            "alert": {
                "title": title,
                "body": body
            },
            "sound": "default",
            "mutable-content": 1
        },
        "kind": kind.as_str(),
        "chat_id": chat_id
    })
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// Build and sign an APNs provider JWT (ES256, raw `r || s` signature).
pub fn sign_jwt(
    key: &SigningKey,
    key_id: &str,
    team_id: &str,
    issued_at: u64,
) -> Result<String, String> {
    let header = json!({ "alg": "ES256", "kid": key_id });
    let claims = json!({ "iss": team_id, "iat": issued_at });
    let header = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
    let claims = serde_json::to_vec(&claims).map_err(|e| e.to_string())?;
    let signing_input = format!("{}.{}", b64url(&header), b64url(&claims));
    let signature: Signature = key.sign(signing_input.as_bytes());
    let raw = signature.to_bytes();
    Ok(format!("{signing_input}.{}", b64url(&raw)))
}

/// Verify an ES256 JWT produced by [`sign_jwt`] (also used by tests).
pub fn verify_jwt_with_key(
    jwt: &str,
    key: &SigningKey,
    key_id: &str,
    team_id: &str,
) -> Result<(), String> {
    let mut parts = jwt.split('.');
    let (Some(header), Some(claims), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("jwt must have three segments".into());
    };
    let header_json: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(header)
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if header_json["alg"] != "ES256" || header_json["kid"] != key_id {
        return Err("unexpected jwt header".into());
    }
    let claims_json: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(claims)
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if claims_json["iss"] != team_id {
        return Err("unexpected jwt issuer".into());
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|e| e.to_string())?;
    let signature = Signature::from_slice(&raw).map_err(|e| e.to_string())?;
    let verifying = VerifyingKey::from(key);
    verifying
        .verify(format!("{header}.{claims}").as_bytes(), &signature)
        .map_err(|e| e.to_string())
}

struct Inner {
    http: reqwest::Client,
    key: SigningKey,
    key_id: String,
    team_id: String,
    bundle_id: String,
    sandbox: bool,
    jwt: Mutex<Option<(String, Instant)>>,
}

/// Delivery handle shared by every request. Cheap to clone; disabled instances
/// do no work at all.
#[derive(Clone, Default)]
pub struct Apns {
    inner: Option<Arc<Inner>>,
}

impl Apns {
    pub fn from_config(config: Option<&ApnsConfig>) -> Self {
        let Some(config) = config else {
            return Self::default();
        };
        match Self::build(config) {
            Ok(inner) => {
                info!(
                    "[apns] enabled key_id={} team={} bundle={} sandbox={}",
                    config.key_id, config.team_id, config.bundle_id, config.sandbox
                );
                Self {
                    inner: Some(Arc::new(inner)),
                }
            }
            Err(e) => {
                warn!("[apns] disabled: {e}");
                Self::default()
            }
        }
    }

    fn build(config: &ApnsConfig) -> Result<Inner, String> {
        let pem = std::fs::read_to_string(&config.key_path)
            .map_err(|e| format!("read APNs key {}: {e}", config.key_path.display()))?;
        let key = SigningKey::from_pkcs8_pem(&pem).map_err(|e| format!("parse APNs key: {e}"))?;
        let http = reqwest::Client::builder()
            .http2_prior_knowledge()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("build APNs client: {e}"))?;
        Ok(Inner {
            http,
            key,
            key_id: config.key_id.clone(),
            team_id: config.team_id.clone(),
            bundle_id: config.bundle_id.clone(),
            sandbox: config.sandbox,
            jwt: Mutex::new(None),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    fn cached_jwt(&self, inner: &Inner) -> Result<String, String> {
        let now = Instant::now();
        {
            let cache = inner.jwt.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((token, issued)) = cache.as_ref() {
                if now.duration_since(*issued) < JWT_TTL {
                    return Ok(token.clone());
                }
            }
        }
        let iat = (messeger_shared::now_ms() / 1000) as u64;
        let token = sign_jwt(&inner.key, &inner.key_id, &inner.team_id, iat)?;
        let mut cache = inner.jwt.lock().unwrap_or_else(|p| p.into_inner());
        *cache = Some((token.clone(), now));
        Ok(token)
    }

    /// Fire one blind alert per token. Failures are logged, never propagated:
    /// a push is best effort and must not break message delivery.
    pub async fn notify(&self, tokens: &[PushToken], kind: PushKind, chat_id: &str) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let jwt = match self.cached_jwt(inner) {
            Ok(jwt) => jwt,
            Err(e) => {
                warn!("[apns] jwt: {e}");
                return;
            }
        };
        for device in tokens.iter().filter(|token| token.platform == "ios") {
            let ru = device
                .language
                .as_deref()
                .map_or_else(crate::setup::language_is_russian, |s| s == "ru");
            let body = localized_payload(kind, chat_id, ru).to_string();
            if device.token.trim().is_empty() {
                continue;
            }
            let host = if device.sandbox || inner.sandbox {
                "https://api.sandbox.push.apple.com"
            } else {
                "https://api.push.apple.com"
            };
            let url = format!("{host}/3/device/{}", device.token.trim());
            let response = inner
                .http
                .post(&url)
                .header("authorization", format!("Bearer {jwt}"))
                .header("apns-topic", &inner.bundle_id)
                .header("apns-push-type", "alert")
                .header("apns-priority", "10")
                .body(body)
                .send()
                .await;
            match response {
                Ok(resp) if resp.status().is_success() => {}
                Ok(resp) => warn!(
                    "[apns] device={} status={}",
                    device.device_id,
                    resp.status().as_u16()
                ),
                Err(e) => warn!("[apns] device={} failed: {e}", device.device_id),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::elliptic_curve::Generate;
    use p256::pkcs8::{EncodePrivateKey, LineEnding};

    fn test_key() -> SigningKey {
        SigningKey::generate()
    }

    #[test]
    fn jwt_has_expected_shape_and_verifies() {
        let key = test_key();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        let parsed = SigningKey::from_pkcs8_pem(&pem).unwrap();
        let jwt = sign_jwt(&parsed, "KEY123", "TEAM123", 1_700_000_000).unwrap();
        assert_eq!(jwt.split('.').count(), 3);
        verify_jwt_with_key(&jwt, &key, "KEY123", "TEAM123").unwrap();

        let tampered = format!("{}x", jwt);
        assert!(verify_jwt_with_key(&tampered, &key, "KEY123", "TEAM123").is_err());
        assert!(verify_jwt_with_key(&jwt, &key, "OTHER", "TEAM123").is_err());
    }

    #[test]
    fn jwt_signature_is_raw_es256() {
        let key = test_key();
        let jwt = sign_jwt(&key, "K", "T", 1_700_000_000).unwrap();
        let signature = jwt.split('.').nth(2).unwrap();
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .unwrap();
        assert_eq!(raw.len(), 64, "ES256 signatures are raw r||s");
    }

    #[test]
    fn blind_payload_contains_no_message_content() {
        let payload = blind_payload(PushKind::Message, "chat-42");
        let text = payload.to_string();
        assert_eq!(payload["kind"], "message");
        assert_eq!(payload["chat_id"], "chat-42");
        let (title, body) = if crate::setup::language_is_russian() {
            ("Связь", "Новое сообщение")
        } else {
            ("Svyaz", "New message")
        };
        assert_eq!(payload["aps"]["alert"]["title"], title);
        assert_eq!(payload["aps"]["alert"]["body"], body);
        assert_eq!(payload["aps"]["mutable-content"], 1);
        assert_eq!(payload["aps"]["sound"], "default");
        assert!(!text.contains("filename"));
        assert!(!text.contains("sender"));
        assert!(!text.contains("text"));
    }

    #[test]
    fn call_payload_is_also_blind() {
        let payload = blind_payload(PushKind::Call, "chat-7");
        assert_eq!(payload["kind"], "call");
        assert_eq!(payload["chat_id"], "chat-7");
        assert_eq!(
            payload["aps"]["alert"]["body"],
            if crate::setup::language_is_russian() {
                "Входящий звонок"
            } else {
                "Incoming call"
            }
        );
    }
}
