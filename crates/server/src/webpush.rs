//! Blind Web Push (RFC 8291 `aes128gcm` + RFC 8292 VAPID).
//!
//! Android wake-only subscriptions receive a versioned marker even for calls.
//! Browser subscriptions retain their existing message and call formats.

use crate::db::Db;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use hkdf::Hkdf;
use p256::ecdh::EphemeralSecret;
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use p256::elliptic_curve::{sec1::ToSec1Point, Generate};
use p256::{PublicKey, SecretKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

/// One stored subscription of a web device.
#[derive(Debug, Clone)]
pub struct WebPushSubscription {
    pub id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// Push payload. Ordinary messages stay blind (`kind` + `chat_id` only); the
/// optional fields are filled for incoming calls, where the notification must
/// say who is calling and has to be ready to render without a round trip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlindPushPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u8>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chat_id: String,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_video: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl BlindPushPayload {
    pub fn wake() -> Self {
        Self {
            v: Some(1),
            ..Self::blind("wake", "")
        }
    }

    /// Blind payload for an ordinary event.
    pub fn blind(kind: &str, chat_id: &str) -> Self {
        Self {
            v: None,
            kind: kind.to_string(),
            ts: None,
            chat_id: chat_id.to_string(),
            event_type: None,
            call_id: None,
            caller_name: None,
            has_video: None,
            title: None,
            body: None,
            tag: None,
        }
    }

    /// Urgent incoming-call payload; `attempt` (1-based) makes the tag unique so
    /// every repeat re-alerts the user.
    pub fn call_incoming(
        call_id: &str,
        chat_id: &str,
        caller_name: &str,
        has_video: bool,
        attempt: u32,
    ) -> Self {
        // Legacy workers use this fallback. Current workers render the device language.
        let ru = crate::setup::language_is_russian();
        let title = match (ru, has_video) {
            (true, true) => "📞 Входящий видеозвонок",
            (true, false) => "📞 Входящий звонок",
            (false, true) => "📞 Incoming video call",
            (false, false) => "📞 Incoming call",
        };
        let body = if ru {
            format!("От {caller_name} — нажмите, чтобы ответить")
        } else {
            format!("From {caller_name} — tap to answer")
        };
        Self {
            v: None,
            kind: "call".to_string(),
            ts: None,
            chat_id: chat_id.to_string(),
            event_type: Some("call_incoming".to_string()),
            call_id: Some(call_id.to_string()),
            caller_name: Some(caller_name.to_string()),
            has_video: Some(has_video),
            title: Some(title.to_string()),
            body: Some(body),
            tag: Some(format!("call-{call_id}-{attempt}")),
        }
    }
}

pub enum WakeKind {
    Message,
    Call,
    Probe,
}

impl WakeKind {
    fn delivery(self, ts: i64) -> (BlindPushPayload, SendOptions) {
        let (kind, options) = match self {
            Self::Message => ("message", SendOptions::MESSAGE),
            Self::Call => ("call", SendOptions::CALL),
            Self::Probe => return (BlindPushPayload::wake(), SendOptions::MESSAGE),
        };
        (
            BlindPushPayload {
                kind: kind.into(),
                ts: Some(ts),
                ..BlindPushPayload::wake()
            },
            options,
        )
    }
}

/// Delivery hints sent in the `TTL` / `Urgency` headers.
#[derive(Debug, Clone, Copy)]
pub struct SendOptions {
    pub ttl_secs: u32,
    pub urgency: &'static str,
}

impl SendOptions {
    pub const MESSAGE: SendOptions = SendOptions {
        ttl_secs: 3600,
        urgency: "high",
    };
    pub const CALL: SendOptions = SendOptions {
        ttl_secs: 45,
        urgency: "high",
    };
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Delivered,
    /// `404`/`410` — the subscription is dead and must be deleted.
    Gone,
    Failed,
}

pub struct VapidKeys {
    secret: SecretKey,
    public_uncompressed: Vec<u8>,
}

impl std::fmt::Debug for VapidKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidKeys")
            .field("public", &self.public_b64url())
            .finish_non_exhaustive()
    }
}

impl VapidKeys {
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self> {
        let secret = SecretKey::from_slice(bytes).context("invalid VAPID private key")?;
        let public = secret.public_key();
        let public_uncompressed = public.to_uncompressed_point().to_vec();
        Ok(Self {
            secret,
            public_uncompressed,
        })
    }

    /// Uncompressed P-256 point, base64url — what `PushManager.subscribe`
    /// expects in `applicationServerKey`.
    pub fn public_b64url(&self) -> String {
        B64URL.encode(&self.public_uncompressed)
    }

    fn signing_key(&self) -> Result<SigningKey> {
        SigningKey::from_slice(&self.secret.to_bytes()).context("VAPID signing key")
    }

    /// Build the `Authorization: vapid t=<jwt>, k=<key>` header value.
    pub fn authorization(&self, endpoint: &str, subject: &str) -> Result<String> {
        let audience = endpoint_origin(endpoint)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let header = serde_json::json!({ "typ": "JWT", "alg": "ES256" });
        let claims = serde_json::json!({
            "aud": audience,
            "exp": now + 12 * 60 * 60,
            "sub": subject,
        });
        let signing_input = format!(
            "{}.{}",
            B64URL.encode(serde_json::to_vec(&header)?),
            B64URL.encode(serde_json::to_vec(&claims)?)
        );
        let signature: Signature = self.signing_key()?.sign(signing_input.as_bytes());
        // JWS wants the raw `r || s` form, which is exactly `Signature::to_bytes`.
        let token = format!("{}.{}", signing_input, B64URL.encode(signature.to_bytes()));
        Ok(format!("vapid t={token}, k={}", self.public_b64url()))
    }
}

/// `sub` claim used when `MESSEGER_VAPID_SUBJECT` is unset or invalid. Apple's
/// push service is the strictest about it and accepts `mailto:` reliably, so
/// every operator should set a real address; the placeholder never leaves the
/// node's own logs.
pub const DEFAULT_VAPID_SUBJECT: &str = "mailto:admin@localhost";

/// An explicit `mailto:` or `https://` value is kept as is (backwards
/// compatible with servers configured earlier); anything else falls back.
pub fn resolve_vapid_subject(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|s| {
            (s.starts_with("mailto:") && s.len() > "mailto:".len())
                || (s.starts_with("https://") && s.len() > "https://".len())
        })
        .unwrap_or(DEFAULT_VAPID_SUBJECT)
        .to_string()
}

fn endpoint_origin(endpoint: &str) -> Result<String> {
    let url = reqwest::Url::parse(endpoint).context("invalid push endpoint")?;
    // Only web push transports make sense; anything else would be turned into a
    // signed beacon by the VAPID header.
    anyhow::ensure!(
        matches!(url.scheme(), "https" | "http"),
        "push endpoint must be http(s)"
    );
    let host = url.host_str().context("push endpoint without host")?;
    Ok(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// Web Push dispatcher. Disabled only when the operator explicitly disables it.
pub struct WebPush {
    keys: Option<VapidKeys>,
    subject: String,
    allow_insecure: bool,
    key_path: PathBuf,
}

impl WebPush {
    /// Load `MESSEGER_VAPID_PRIVATE_KEY` or `<data_dir>/.vapid_key`, generating
    /// a fresh key pair on first start. `MESSEGER_VAPID_DISABLE=1` turns the
    /// whole subsystem off (useful for constrained test setups).
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(".vapid_key");
        let disabled = std::env::var("MESSEGER_VAPID_DISABLE")
            .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
        if disabled {
            return Ok(Self {
                keys: None,
                subject: String::new(),
                allow_insecure: false,
                key_path: path,
            });
        }

        let bytes = match std::env::var("MESSEGER_VAPID_PRIVATE_KEY") {
            Ok(raw) if !raw.trim().is_empty() => decode_private_key(raw.trim())?,
            _ => match std::fs::read_to_string(&path) {
                Ok(raw) if !raw.trim().is_empty() => decode_private_key(raw.trim())?,
                _ => {
                    let secret = SecretKey::generate();
                    let encoded = B64URL.encode(secret.to_bytes());
                    write_secret_file(&path, &encoded)?;
                    secret.to_bytes().to_vec()
                }
            },
        };
        let keys = VapidKeys::from_secret_bytes(&bytes)?;
        let subject =
            resolve_vapid_subject(std::env::var("MESSEGER_VAPID_SUBJECT").ok().as_deref());
        let allow_insecure = std::env::var("MESSEGER_VAPID_ALLOW_HTTP")
            .map(|v| matches!(v.trim(), "1" | "true" | "yes"))
            .unwrap_or(false);
        Ok(Self {
            keys: Some(keys),
            subject,
            allow_insecure,
            key_path: path,
        })
    }

    pub fn enabled(&self) -> bool {
        self.keys.is_some()
    }

    pub fn public_key(&self) -> Option<String> {
        self.keys.as_ref().map(VapidKeys::public_b64url)
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    fn checked_url(&self, endpoint: &str) -> Option<reqwest::Url> {
        // Check the raw authority too: URL normalization strips empty userinfo.
        let (_, rest) = endpoint.split_once("://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty()
            || authority.contains('@')
            || endpoint.contains('\\')
            || endpoint
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return None;
        }
        let url = reqwest::Url::parse(endpoint).ok()?;
        if !(url.scheme() == "https" || (self.allow_insecure && url.scheme() == "http"))
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
        {
            return None;
        }
        let host = url.host_str()?.trim_matches(['[', ']']);
        let name = host.trim_end_matches('.');
        if name.is_empty()
            || name == "localhost"
            || name.ends_with(".localhost")
            || name.ends_with(".local")
        {
            return None;
        }
        if let Ok(ip) = host.parse() {
            let mock = cfg!(debug_assertions)
                && self.allow_insecure
                && host == "127.0.0.1"
                && std::env::var("MESSEGER_VAPID_TEST_LOOPBACK").as_deref() == Ok("1");
            if !mock && !public_ip(ip) {
                return None;
            }
        }
        Some(url)
    }

    /// Validate the complete answer set. A fresh client pins it for exactly one POST.
    async fn resolve(&self, endpoint: &str) -> Option<(reqwest::Url, Vec<SocketAddr>)> {
        let url = self.checked_url(endpoint)?;
        let port = url.port_or_known_default()?;
        let host = url.host_str()?.trim_matches(['[', ']']);
        let addresses = if let Ok(ip) = host.parse() {
            vec![SocketAddr::new(ip, port)]
        } else {
            let answers = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .ok()?
            .ok()?;
            let addresses: Vec<_> = answers.collect();
            if addresses.is_empty() || addresses.iter().any(|a| !public_ip(a.ip())) {
                return None;
            }
            addresses
        };
        Some((url, addresses))
    }

    pub async fn endpoint_dns_allowed(&self, endpoint: &str) -> bool {
        self.resolve(endpoint).await.is_some()
    }

    pub async fn send_wake(
        &self,
        db: &Db,
        sub: &WebPushSubscription,
        kind: WakeKind,
    ) -> PushOutcome {
        let (payload, options) = kind.delivery(messeger_shared::now_ms() / 1000);
        self.send_with(db, sub, &payload, options).await
    }

    pub async fn send_with(
        &self,
        db: &Db,
        sub: &WebPushSubscription,
        payload: &BlindPushPayload,
        options: SendOptions,
    ) -> PushOutcome {
        let Some(keys) = &self.keys else {
            warn!("[webpush] skipped: VAPID is disabled");
            return PushOutcome::Failed;
        };
        if !db.web_push_ready(&sub.id).unwrap_or(false) {
            return PushOutcome::Failed;
        }
        let Some((url, addresses)) = self.resolve(&sub.endpoint).await else {
            warn!("[webpush] sub={} endpoint rejected", sub.id);
            return PushOutcome::Failed;
        };
        let Ok(mut plaintext) = serde_json::to_vec(payload) else {
            return PushOutcome::Failed;
        };
        if payload.v == Some(1) && plaintext.len() < 64 {
            plaintext.resize(64, b' ');
        }
        let Ok(body) = encrypt_payload(&sub.p256dh, &sub.auth, &plaintext) else {
            warn!("[webpush] sub={} corrupt key material, dropping", sub.id);
            return PushOutcome::Gone;
        };
        let auth = match keys.authorization(&sub.endpoint, &self.subject) {
            Ok(auth) => auth,
            Err(_) => {
                warn!("[webpush] sub={} VAPID header failed", sub.id);
                return PushOutcome::Failed;
            }
        };
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8));
        if let Some(domain) = url.domain() {
            builder = builder.resolve_to_addrs(domain, &addresses);
        }
        let client = match builder.build() {
            Ok(client) => client,
            Err(_) => return PushOutcome::Failed,
        };
        let request = client
            .post(url)
            .header(reqwest::header::AUTHORIZATION, auth)
            .header(reqwest::header::CONTENT_ENCODING, "aes128gcm")
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .header("TTL", options.ttl_secs.to_string())
            .header("Urgency", options.urgency)
            .body(body)
            .send()
            .await;
        match request {
            Ok(resp) => {
                let status = resp.status();
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    let delay = retry_delay(resp.headers());
                    if db
                        .update_web_push_retry(&sub.id, Some(delay.as_secs()))
                        .is_err()
                    {
                        warn!("[webpush] sub={} cannot persist cooldown", sub.id);
                    }
                    warn!(
                        "[webpush] sub={} status=429 retry_after={}s",
                        sub.id,
                        delay.as_secs()
                    );
                    return PushOutcome::Failed;
                }
                if status.is_success() {
                    if db.update_web_push_retry(&sub.id, None).is_err() {
                        warn!("[webpush] sub={} cannot clear cooldown", sub.id);
                    }
                    info!(
                        "[webpush] sub={} kind={} status={}",
                        sub.id,
                        payload.kind,
                        status.as_u16()
                    );
                    return PushOutcome::Delivered;
                }
                if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
                    info!(
                        "[webpush] sub={} status={} — subscription is gone, removing",
                        sub.id,
                        status.as_u16()
                    );
                    PushOutcome::Gone
                } else {
                    warn!("[webpush] sub={} status={}", sub.id, status.as_u16());
                    PushOutcome::Failed
                }
            }
            Err(_) => {
                warn!("[webpush] sub={} request failed", sub.id);
                PushOutcome::Failed
            }
        }
    }
}

fn retry_delay(headers: &reqwest::header::HeaderMap) -> Duration {
    let seconds = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.parse::<u64>().ok().or_else(|| {
                let at = httpdate::parse_http_date(v).ok()?;
                Some(
                    at.duration_since(SystemTime::now())
                        .ok()?
                        .as_secs()
                        .saturating_add(1),
                )
            })
        })
        .unwrap_or(60);
    Duration::from_secs(seconds.clamp(1, 86400))
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
                || matches!((a, b, c), (192, 0, 0) | (192, 88, 99))
                || (a == 198 && (b == 18 || b == 19))
                || a >= 224)
        }
        IpAddr::V6(ip) => {
            // Currently allocated global unicast only. Exclude special-purpose,
            // documentation and 6to4 prefixes, including IPv4 transition routes.
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

/// Parse the two base64url blobs a browser hands us. Rejecting malformed key
/// material at subscribe time keeps the sender from failing on every push.
pub fn valid_subscription_keys(p256dh: &str, auth: &str) -> bool {
    let decode = |value: &str| {
        B64URL
            .decode(value.trim())
            .or_else(|_| base64::engine::general_purpose::STANDARD.decode(value.trim()))
    };
    let Ok(point) = decode(p256dh) else {
        return false;
    };
    let Ok(auth_bytes) = decode(auth) else {
        return false;
    };
    auth_bytes.len() == 16
        && point.len() == 65
        && point[0] == 0x04
        && PublicKey::from_sec1_bytes(&point).is_ok()
}

/// Deterministic, structurally valid subscription key material for tests and
/// local tooling. Never called from a production path.
#[doc(hidden)]
pub fn sample_subscription_keys(seed: u8) -> (String, String) {
    let mut scalar = Sha256::digest([seed]).to_vec();
    scalar[0] |= 1;
    let secret = SecretKey::from_slice(&scalar).expect("sample P-256 scalar");
    let point = secret.public_key().to_uncompressed_point();
    let auth = Sha256::digest([seed.wrapping_add(77)])[..16].to_vec();
    (B64URL.encode(point), B64URL.encode(auth))
}

fn decode_private_key(raw: &str) -> Result<Vec<u8>> {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(bytes) = B64URL.decode(cleaned.as_bytes()) {
        if bytes.len() == 32 {
            return Ok(bytes);
        }
    }
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(cleaned.as_bytes()) {
        if bytes.len() == 32 {
            return Ok(bytes);
        }
    }
    if let Ok(bytes) = hex::decode(&cleaned) {
        if bytes.len() == 32 {
            return Ok(bytes);
        }
    }
    anyhow::bail!("VAPID private key must be 32 bytes (base64/hex)")
}

fn write_secret_file(path: &Path, encoded: &str) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    file.write_all(encoded.as_bytes())?;
    file.write_all(b"\n")?;
    Ok(())
}

/// RFC 8291 `aes128gcm` body: `salt(16) || rs(4) || idlen(1) || keyid(65) ||
/// ciphertext`. `rs` is the record size and `keyid` the ephemeral public key.
pub fn encrypt_payload(p256dh_b64: &str, auth_b64: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let ua_public_bytes = B64URL
        .decode(p256dh_b64.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(p256dh_b64.trim()))
        .context("p256dh is not valid base64")?;
    let ua_public = PublicKey::from_sec1_bytes(&ua_public_bytes).context("p256dh point")?;
    let auth = B64URL
        .decode(auth_b64.trim())
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(auth_b64.trim()))
        .context("auth secret is not valid base64")?;
    if auth.len() != 16 {
        anyhow::bail!("push auth secret must be 16 bytes");
    }

    let ephemeral = EphemeralSecret::generate();
    let as_public_bytes = ephemeral.public_key().to_uncompressed_point();
    let shared = ephemeral.diffie_hellman(&ua_public);
    let ecdh_secret = shared.raw_secret_bytes();

    // IKM = HKDF(salt=auth_secret, ikm=ecdh, info="WebPush: info\0" || ua || as)
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(&ua_public_bytes);
    key_info.extend_from_slice(&as_public_bytes);
    let prk_key = Hkdf::<Sha256>::new(Some(&auth), ecdh_secret.as_slice());
    let mut ikm = [0u8; 32];
    prk_key
        .expand(&key_info, &mut ikm)
        .map_err(|_| anyhow::anyhow!("hkdf ikm"))?;

    let mut salt = [0u8; 16];
    rand::RngCore::fill_bytes(&mut OsRng, &mut salt);
    let prk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|_| anyhow::anyhow!("hkdf cek"))?;
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|_| anyhow::anyhow!("hkdf nonce"))?;

    // RFC 8188: the last (only) record is terminated by 0x02.
    let mut record = plaintext.to_vec();
    record.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|_| anyhow::anyhow!("aes key"))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), record.as_ref())
        .map_err(|_| anyhow::anyhow!("aes encrypt"))?;

    let record_size: u32 = 4096;
    let mut body = Vec::with_capacity(16 + 4 + 1 + as_public_bytes.len() + ciphertext.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&record_size.to_be_bytes());
    body.push(as_public_bytes.len() as u8);
    body.extend_from_slice(&as_public_bytes);
    body.extend_from_slice(&ciphertext);
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{signature::Verifier, VerifyingKey};

    #[test]
    fn plain_http_endpoints_are_rejected_unless_explicitly_allowed() {
        let make = |allow_insecure: bool| WebPush {
            keys: None,
            subject: String::new(),
            allow_insecure,
            key_path: PathBuf::new(),
        };
        let strict = make(false);
        assert!(strict.checked_url("http://push.example.test/x").is_none());
        assert!(strict.checked_url("https://push.example.test/x").is_some());
        assert!(strict.checked_url("not a url").is_none());
        for endpoint in [
            "https://name:pw@example.org/path",
            "https://@example.org/path",
            "https://localhost./push",
            "https://example.org/#x",
            "https://example.org:0/path",
            "https://[::ffff:127.0.0.1]/x",
            "https://127.1/push",
        ] {
            assert!(strict.checked_url(endpoint).is_none(), "{endpoint}");
        }
        let dev = make(true);
        assert!(dev
            .checked_url("http://push.example.test:9000/push")
            .is_some());
        assert!(dev.checked_url("http://127.0.0.1:9000/push").is_none());
    }

    #[test]
    fn subscription_requires_uncompressed_sec1() {
        let (point, auth) = sample_subscription_keys(1);
        assert!(valid_subscription_keys(&point, &auth));
        let public = PublicKey::from_sec1_bytes(&B64URL.decode(point).unwrap()).unwrap();
        let compressed = B64URL.encode(public.to_compressed_point());
        assert!(!valid_subscription_keys(&compressed, &auth));
    }

    #[test]
    fn wake_events_have_only_kind_version_and_unix_seconds_with_matching_headers() {
        for (event, kind, ttl) in [
            (WakeKind::Message, "message", 3600),
            (WakeKind::Call, "call", 45),
        ] {
            let (payload, options) = event.delivery(1_800_000_000);
            assert_eq!(
                serde_json::to_value(payload).unwrap(),
                serde_json::json!({"v":1,"kind":kind,"ts":1_800_000_000})
            );
            assert_eq!(options.ttl_secs, ttl);
            assert_eq!(options.urgency, "high");
        }
    }

    #[test]
    fn wake_payload_has_only_version_and_kind() {
        let value = serde_json::to_value(BlindPushPayload::wake()).unwrap();
        assert_eq!(value, serde_json::json!({"v": 1, "kind": "wake"}));
    }

    #[test]
    fn public_ip_filter_rejects_ssrf_ranges() {
        for value in [
            "127.0.0.1",
            "10.1.2.3",
            "172.20.1.2",
            "192.168.1.2",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:1.1.1.1",
            "ff02::1",
            "224.0.0.1",
            "2001:db8::1",
            "203.0.113.1",
            "198.51.100.1",
            "2002:7f00:1::1",
            "64:ff9b::1",
        ] {
            assert!(!public_ip(value.parse().unwrap()), "{value}");
        }
        assert!(public_ip("1.1.1.1".parse().unwrap()));
        assert!(public_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn vapid_key_roundtrip_and_jwt_signature() {
        let secret = SecretKey::generate();
        let keys = VapidKeys::from_secret_bytes(&secret.to_bytes()).unwrap();
        assert!(!keys.public_b64url().is_empty());
        let header = keys
            .authorization("https://push.example.com/send/abc", "mailto:a@b.c")
            .unwrap();
        assert!(header.starts_with("vapid t="));
        let token = header
            .trim_start_matches("vapid t=")
            .split(", k=")
            .next()
            .unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig_bytes = B64URL.decode(parts[2]).unwrap();
        let signature = Signature::from_slice(&sig_bytes).unwrap();
        let verifying = VerifyingKey::from(&keys.signing_key().unwrap());
        verifying
            .verify(signing_input.as_bytes(), &signature)
            .expect("JWT signature must verify");
        let claims: serde_json::Value =
            serde_json::from_slice(&B64URL.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://push.example.com");
        assert_eq!(claims["sub"], "mailto:a@b.c");
    }

    #[test]
    fn aes128gcm_body_decrypts_with_the_ua_private_key() {
        // Simulate a browser subscription.
        let ua_secret = SecretKey::generate();
        let ua_public = ua_secret.public_key().to_uncompressed_point();
        let auth = [7u8; 16];
        let plaintext = br#"{"kind":"message","chat_id":"c1"}"#;
        let body =
            encrypt_payload(&B64URL.encode(ua_public), &B64URL.encode(auth), plaintext).unwrap();
        assert_eq!(body[20], 65);

        // Browser side: parse header, ECDH, HKDF, AES-GCM open.
        let salt = &body[..16];
        let idlen = body[20] as usize;
        let as_public = PublicKey::from_sec1_bytes(&body[21..21 + idlen]).unwrap();
        let ciphertext = &body[21 + idlen..];
        let shared =
            p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_public.as_affine());
        let mut key_info = b"WebPush: info\0".to_vec();
        key_info.extend_from_slice(&ua_public);
        key_info.extend_from_slice(&as_public.to_uncompressed_point());
        let prk_key = Hkdf::<Sha256>::new(Some(&auth), shared.raw_secret_bytes().as_slice());
        let mut ikm = [0u8; 32];
        prk_key.expand(&key_info, &mut ikm).unwrap();
        let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let mut cek = [0u8; 16];
        prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
            .unwrap();
        let mut nonce = [0u8; 12];
        prk.expand(b"Content-Encoding: nonce\0", &mut nonce)
            .unwrap();
        let cipher = Aes128Gcm::new_from_slice(&cek).unwrap();
        let mut opened = cipher
            .decrypt(Nonce::from_slice(&nonce), ciphertext)
            .unwrap();
        assert_eq!(opened.pop(), Some(0x02));
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn rejects_invalid_key_material_and_http_endpoints() {
        assert!(encrypt_payload("not-base64", "AAAA", b"x").is_err());
        let secret = SecretKey::generate();
        let keys = VapidKeys::from_secret_bytes(&secret.to_bytes()).unwrap();
        assert!(keys
            .authorization("ftp://example.com/x", "mailto:a@b.c")
            .is_err());
    }

    #[test]
    fn vapid_subject_defaults_to_mailto_and_keeps_explicit_values() {
        assert_eq!(resolve_vapid_subject(None), "mailto:admin@localhost");
        assert_eq!(resolve_vapid_subject(Some("  ")), DEFAULT_VAPID_SUBJECT);
        assert_eq!(
            resolve_vapid_subject(Some("mailto:")),
            DEFAULT_VAPID_SUBJECT
        );
        assert_eq!(
            resolve_vapid_subject(Some("ftp://x")),
            DEFAULT_VAPID_SUBJECT
        );
        // Explicit values from earlier deployments keep working.
        assert_eq!(
            resolve_vapid_subject(Some(" https://chat.example.org ")),
            "https://chat.example.org"
        );
        assert_eq!(
            resolve_vapid_subject(Some("mailto:ops@example.org")),
            "mailto:ops@example.org"
        );
    }
}
