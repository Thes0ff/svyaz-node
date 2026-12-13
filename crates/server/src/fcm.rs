//! Firebase Cloud Messaging (HTTP v1) delivery for Android devices.
//!
//! Configured with `SVYAZ_FCM_SERVICE_ACCOUNT_PATH` (path to the Firebase
//! service-account JSON, which never lives in the repository). When the
//! variable is missing the module stays disabled and the server starts as
//! usual; every call is then a no-op.
//!
//! Messages are *data-only* with `android.priority = HIGH`, so the app's
//! `FirebaseMessagingService` always runs and builds the notification (and the
//! full-screen incoming-call UI) itself. Message pushes carry no text.
//!
//! The OAuth2 access token is minted from the service account with an RS256
//! JWT (signed by `ring`, already part of the rustls stack) and cached for
//! ~55 minutes. No heavy SDK is involved.

use crate::db::PushToken;
use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, warn};

const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const TOKEN_CACHE: Duration = Duration::from_secs(55 * 60);
const FCM_BASE: &str = "https://fcm.googleapis.com";
/// Data-message lifetime for a ringing call.
pub const CALL_TTL_SECS: u32 = 45;
/// Data-message lifetime for an ordinary message notification.
pub const MESSAGE_TTL_SECS: u32 = 3600;

/// What happened to one FCM delivery attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FcmOutcome {
    Delivered,
    /// The registration token is dead (`UNREGISTERED`/404) and must be dropped.
    Unregistered,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct FcmConfig {
    /// Firebase service-account JSON (kept outside the repository).
    pub service_account_path: Option<PathBuf>,
    /// Test hook: send to this base URL with a static token instead of Google.
    #[doc(hidden)]
    pub test_endpoint: Option<String>,
}

impl FcmConfig {
    /// `None` when `SVYAZ_FCM_SERVICE_ACCOUNT_PATH` is not set.
    pub fn from_env() -> Option<Self> {
        let path = std::env::var("SVYAZ_FCM_SERVICE_ACCOUNT_PATH")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())?;
        Some(Self {
            service_account_path: Some(PathBuf::from(path)),
            test_endpoint: None,
        })
    }
}

enum Mode {
    Google {
        client_email: String,
        token_uri: String,
        key: Box<RsaKeyPair>,
        token: tokio::sync::Mutex<Option<(String, Instant)>>,
    },
    Test {
        endpoint: String,
    },
}

struct Inner {
    http: reqwest::Client,
    project_id: String,
    mode: Mode,
}

/// Cheap-to-clone delivery handle; disabled instances do nothing.
#[derive(Clone, Default)]
pub struct Fcm {
    inner: Option<Arc<Inner>>,
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// Decode a PEM `PRIVATE KEY` block into DER bytes.
pub fn pem_to_der(pem: &str) -> Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|e| format!("private_key is not valid PEM/base64: {e}"))
}

/// Build the OAuth2 assertion `header.claims.signature`; `sign` produces the
/// raw RS256 signature over the signing input.
pub fn build_assertion(
    client_email: &str,
    token_uri: &str,
    issued_at: u64,
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let header = json!({ "alg": "RS256", "typ": "JWT" });
    let claims = json!({
        "iss": client_email,
        "scope": SCOPE,
        "aud": token_uri,
        "iat": issued_at,
        "exp": issued_at + 3600,
    });
    let signing_input = format!(
        "{}.{}",
        b64url(&serde_json::to_vec(&header).map_err(|e| e.to_string())?),
        b64url(&serde_json::to_vec(&claims).map_err(|e| e.to_string())?)
    );
    let signature = sign(signing_input.as_bytes())?;
    Ok(format!("{signing_input}.{}", b64url(&signature)))
}

/// Incoming call: everything the lock-screen UI needs.
pub fn call_incoming_data(
    call_id: &str,
    chat_id: &str,
    caller_name: &str,
    has_video: bool,
    ts_ms: i64,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("type".to_string(), "call_incoming".to_string()),
        ("call_id".to_string(), call_id.to_string()),
        ("chat_id".to_string(), chat_id.to_string()),
        ("caller_name".to_string(), caller_name.to_string()),
        ("has_video".to_string(), has_video.to_string()),
        ("ts".to_string(), ts_ms.to_string()),
    ])
}

/// The call is over (cancelled, timed out, declined or taken elsewhere).
pub fn call_ended_data(call_id: &str, ts_ms: i64) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("type".to_string(), "call_ended".to_string()),
        ("call_id".to_string(), call_id.to_string()),
        ("ts".to_string(), ts_ms.to_string()),
    ])
}

/// Blind message notification: no text, only who wrote and where.
pub fn message_new_data(chat_id: &str, sender_name: &str, ts_ms: i64) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("type".to_string(), "message_new".to_string()),
        ("chat_id".to_string(), chat_id.to_string()),
        ("sender_name".to_string(), sender_name.to_string()),
        ("ts".to_string(), ts_ms.to_string()),
    ])
}

/// FCM HTTP v1 request body for one data-only, high-priority message.
pub fn build_message(token: &str, data: &BTreeMap<String, String>, ttl_secs: u32) -> Value {
    json!({
        "message": {
            "token": token,
            "data": data,
            "android": {
                "priority": "HIGH",
                "ttl": format!("{ttl_secs}s"),
            }
        }
    })
}

fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

impl Fcm {
    pub fn from_config(config: Option<&FcmConfig>) -> Self {
        let Some(config) = config else {
            info!(
                "[fcm] SVYAZ_FCM_SERVICE_ACCOUNT_PATH is not set — Android push (FCM) is disabled"
            );
            return Self::default();
        };
        match Self::build(config) {
            Ok(inner) => {
                info!("[fcm] enabled project={}", inner.project_id);
                Self {
                    inner: Some(Arc::new(inner)),
                }
            }
            Err(e) => {
                warn!("[fcm] disabled: {e}");
                Self::default()
            }
        }
    }

    fn build(config: &FcmConfig) -> Result<Inner, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("build FCM client: {e}"))?;
        if let Some(endpoint) = &config.test_endpoint {
            return Ok(Inner {
                http,
                project_id: "test-project".to_string(),
                mode: Mode::Test {
                    endpoint: endpoint.trim_end_matches('/').to_string(),
                },
            });
        }
        let path = config
            .service_account_path
            .as_ref()
            .ok_or_else(|| "service account path is empty".to_string())?;
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("read service account {}: {e}", path.display()))?;
        let json: Value =
            serde_json::from_str(&raw).map_err(|e| format!("service account JSON: {e}"))?;
        let field = |name: &str| -> Result<String, String> {
            json[name]
                .as_str()
                .map(str::to_string)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("service account has no `{name}`"))
        };
        let project_id = field("project_id")?;
        let client_email = field("client_email")?;
        let der = pem_to_der(&field("private_key")?)?;
        let key = RsaKeyPair::from_pkcs8(&der)
            .map_err(|e| format!("service account private key rejected: {e}"))?;
        let token_uri = json["token_uri"]
            .as_str()
            .filter(|v| v.starts_with("https://"))
            .unwrap_or("https://oauth2.googleapis.com/token")
            .to_string();
        Ok(Inner {
            http,
            project_id,
            mode: Mode::Google {
                client_email,
                token_uri,
                key: Box::new(key),
                token: tokio::sync::Mutex::new(None),
            },
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    async fn access_token(inner: &Inner, force_refresh: bool) -> Result<String, String> {
        let Mode::Google {
            client_email,
            token_uri,
            key,
            token,
        } = &inner.mode
        else {
            return Ok("test-token".to_string());
        };
        let mut cache = token.lock().await;
        if !force_refresh {
            if let Some((value, at)) = cache.as_ref() {
                if at.elapsed() < TOKEN_CACHE {
                    return Ok(value.clone());
                }
            }
        }
        let iat = (messeger_shared::now_ms() / 1000) as u64;
        let rng = SystemRandom::new();
        let assertion = build_assertion(client_email, token_uri, iat, |input| {
            let mut sig = vec![0u8; key.public().modulus_len()];
            key.sign(&RSA_PKCS1_SHA256, &rng, input, &mut sig)
                .map_err(|e| format!("RS256 sign: {e}"))?;
            Ok(sig)
        })?;
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
        );
        let resp = inner
            .http
            .post(token_uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("oauth request: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "oauth status={} body={}",
                status.as_u16(),
                clip(&text, 300)
            ));
        }
        let parsed: Value = serde_json::from_str(&text).map_err(|e| format!("oauth json: {e}"))?;
        let access = parsed["access_token"]
            .as_str()
            .ok_or_else(|| "oauth response without access_token".to_string())?
            .to_string();
        *cache = Some((access.clone(), Instant::now()));
        Ok(access)
    }

    fn send_url(inner: &Inner) -> String {
        let base = match &inner.mode {
            Mode::Test { endpoint } => endpoint.as_str(),
            Mode::Google { .. } => FCM_BASE,
        };
        format!("{base}/v1/projects/{}/messages:send", inner.project_id)
    }

    /// Deliver one data message. Failures are logged (status + Google's reason),
    /// never propagated: push is best effort.
    pub async fn send(
        &self,
        token: &str,
        data: &BTreeMap<String, String>,
        ttl_secs: u32,
    ) -> FcmOutcome {
        let Some(inner) = self.inner.as_ref() else {
            return FcmOutcome::Failed;
        };
        let body = build_message(token, data, ttl_secs);
        let kind = data.get("type").map(String::as_str).unwrap_or("?");
        for attempt in 0..2 {
            let access = match Self::access_token(inner, attempt > 0).await {
                Ok(access) => access,
                Err(e) => {
                    warn!("[fcm] oauth failed: {e}");
                    return FcmOutcome::Failed;
                }
            };
            let resp = inner
                .http
                .post(Self::send_url(inner))
                .bearer_auth(access)
                .json(&body)
                .send()
                .await;
            let resp = match resp {
                Ok(resp) => resp,
                Err(e) => {
                    warn!("[fcm] send type={kind} failed: {e}");
                    return FcmOutcome::Failed;
                }
            };
            let status = resp.status();
            if status.is_success() {
                return FcmOutcome::Delivered;
            }
            let text = resp.text().await.unwrap_or_default();
            if status.as_u16() == 401 && attempt == 0 {
                continue;
            }
            if status.as_u16() == 404 || text.contains("UNREGISTERED") {
                info!("[fcm] token is unregistered (type={kind}) — dropping it");
                return FcmOutcome::Unregistered;
            }
            warn!(
                "[fcm] send type={kind} status={} body={}",
                status.as_u16(),
                clip(&text, 300)
            );
            return FcmOutcome::Failed;
        }
        FcmOutcome::Failed
    }

    /// Send to every Android token; returns the device ids whose token is dead.
    pub async fn notify_devices(
        &self,
        tokens: &[PushToken],
        data: &BTreeMap<String, String>,
        ttl_secs: u32,
    ) -> Vec<(String, String)> {
        let mut dead = Vec::new();
        if !self.is_enabled() {
            return dead;
        }
        for device in tokens.iter().filter(|t| t.platform == "android") {
            if device.token.trim().is_empty() {
                continue;
            }
            if self.send(device.token.trim(), data, ttl_secs).await == FcmOutcome::Unregistered {
                dead.push((device.device_id.clone(), device.token.clone()));
            }
        }
        dead
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_incoming_payload_has_every_lock_screen_field() {
        let data = call_incoming_data("call-1", "chat-1", "Алиса", true, 1_700_000_000_000);
        assert_eq!(data["type"], "call_incoming");
        assert_eq!(data["call_id"], "call-1");
        assert_eq!(data["chat_id"], "chat-1");
        assert_eq!(data["caller_name"], "Алиса");
        assert_eq!(data["has_video"], "true");
        assert_eq!(data["ts"], "1700000000000");
        let audio = call_incoming_data("c", "x", "Боб", false, 1);
        assert_eq!(audio["has_video"], "false");
    }

    #[test]
    fn call_ended_and_message_payloads_are_minimal() {
        let ended = call_ended_data("call-1", 5);
        assert_eq!(ended["type"], "call_ended");
        assert_eq!(ended["call_id"], "call-1");
        assert_eq!(ended.len(), 3);

        let message = message_new_data("chat-9", "Алиса", 5);
        assert_eq!(message["type"], "message_new");
        assert_eq!(message["chat_id"], "chat-9");
        assert_eq!(message["sender_name"], "Алиса");
        assert!(!message.contains_key("body") && !message.contains_key("text"));
    }

    #[test]
    fn envelope_is_data_only_high_priority_with_ttl() {
        let data = call_incoming_data("c", "x", "A", false, 1);
        let body = build_message("tok", &data, CALL_TTL_SECS);
        assert_eq!(body["message"]["token"], "tok");
        assert_eq!(body["message"]["android"]["priority"], "HIGH");
        assert_eq!(body["message"]["android"]["ttl"], "45s");
        assert!(body["message"].get("notification").is_none());
        assert_eq!(body["message"]["data"]["type"], "call_incoming");
    }

    #[test]
    fn assertion_has_rs256_header_scope_and_expiry() {
        let jwt = build_assertion(
            "svc@proj.iam.gserviceaccount.com",
            "https://oauth2.googleapis.com/token",
            1_700_000_000,
            |input| {
                assert!(!input.is_empty());
                Ok(vec![1, 2, 3])
            },
        )
        .unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let decode = |s: &str| -> Value {
            serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(s)
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(decode(parts[0])["alg"], "RS256");
        let claims = decode(parts[1]);
        assert_eq!(claims["scope"], SCOPE);
        assert_eq!(claims["iss"], "svc@proj.iam.gserviceaccount.com");
        assert_eq!(claims["exp"], 1_700_003_600u64);
    }

    #[test]
    fn pem_is_decoded_and_garbage_is_rejected() {
        let pem = "-----BEGIN PRIVATE KEY-----\nAQID\nBA==\n-----END PRIVATE KEY-----\n";
        assert_eq!(pem_to_der(pem).unwrap(), vec![1, 2, 3, 4]);
        assert!(pem_to_der("-----BEGIN PRIVATE KEY-----\n!!!\n-----END PRIVATE KEY-----").is_err());
    }

    #[test]
    fn missing_configuration_keeps_the_module_disabled() {
        let fcm = Fcm::from_config(None);
        assert!(!fcm.is_enabled());
        let broken = FcmConfig {
            service_account_path: Some(PathBuf::from("Z:/definitely/missing.json")),
            test_endpoint: None,
        };
        assert!(!Fcm::from_config(Some(&broken)).is_enabled());
    }
}
