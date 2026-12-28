//! Submission is independent of the desktop inbox and its session-bound key.
use super::Engine;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use messeger_crypto::developer_feedback::{seal_developer_feedback, DeveloperFeedbackError};
use messeger_shared::{DeveloperFeedbackPayload, DEVELOPER_FEEDBACK_MAX_KID};
use std::time::Duration;

const NETWORK: &str = "feedback_network";
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(serde::Serialize)]
pub struct FeedbackStatus {
    configured: bool,
    enabled: bool,
}

struct Recipient {
    endpoint: reqwest::Url,
    kid: String,
    public_key: [u8; 32],
}

fn recipient(url: &str, kid: &str, key: &str, enabled: Option<&str>) -> Option<Recipient> {
    if enabled == Some("false")
        || !(1..=DEVELOPER_FEEDBACK_MAX_KID).contains(&kid.len())
        || !kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    let (_, authority) = url.split_once("://")?;
    if authority
        .strip_suffix('/')
        .unwrap_or(authority)
        .contains(['/', '@', '?', '#', '\\'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let mut endpoint = reqwest::Url::parse(url).ok()?;
    let host = endpoint.host_str()?;
    let local = host == "localhost"
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    if endpoint.scheme() != "https" && !(endpoint.scheme() == "http" && local) {
        return None;
    }
    endpoint.set_path("/api/developer-feedback");
    let public_key: [u8; 32] = STANDARD.decode(key).ok()?.try_into().ok()?;
    (public_key != [0; 32]).then(|| Recipient {
        endpoint,
        kid: kid.to_owned(),
        public_key,
    })
}

fn build_recipient() -> Option<Recipient> {
    recipient(
        option_env!("SVYAZ_DEV_FEEDBACK_URL")?,
        option_env!("SVYAZ_DEV_FEEDBACK_KEY_ID")?,
        option_env!("SVYAZ_DEV_FEEDBACK_PUBLIC_KEY_B64")?,
        option_env!("SVYAZ_DEV_FEEDBACK_ENABLED"),
    )
}

fn policy_enabled(info: &serde_json::Value) -> Result<bool, &'static str> {
    let policies = info
        .get("policies")
        .and_then(|v| v.as_object())
        .ok_or(NETWORK)?;
    match policies.get("developer_feedback_enabled") {
        None => Ok(true),
        Some(value) => value.as_bool().ok_or(NETWORK),
    }
}

impl Engine {
    async fn feedback_allowed(&self) -> Result<bool, &'static str> {
        let node = self.server_url();
        let response = self
            .http
            .get(super::endpoint(&node, "/api/node/info"))
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|_| NETWORK)?;
        if !response.status().is_success() {
            return Err(NETWORK);
        }
        let info = response.json().await.map_err(|_| NETWORK)?;
        if self.server_url() != node {
            return Err(NETWORK);
        }
        policy_enabled(&info)
    }

    pub async fn developer_feedback_config_status(&self) -> Result<FeedbackStatus, &'static str> {
        let configured = build_recipient().is_some();
        Ok(FeedbackStatus {
            configured,
            enabled: configured && self.feedback_allowed().await?,
        })
    }

    pub async fn submit_developer_feedback(
        &self,
        payload: DeveloperFeedbackPayload,
    ) -> Result<(), &'static str> {
        let config = build_recipient().ok_or("feedback_disabled")?;
        if !self.feedback_allowed().await? {
            return Err("feedback_disabled");
        }
        send_sealed(&config, &payload).await
    }
}

async fn send_sealed(
    config: &Recipient,
    payload: &DeveloperFeedbackPayload,
) -> Result<(), &'static str> {
    // The shared crypto implementation enforces all payload and envelope limits.
    let envelope =
        seal_developer_feedback(&config.public_key, &config.kid, payload).map_err(|error| {
            match error {
                DeveloperFeedbackError::Invalid(_) => "feedback_too_large",
                _ => "feedback_unavailable",
            }
        })?;
    // Do not share the node's token, cookie jar, transport or redirect handling.
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .map_err(|_| NETWORK)?
        .post(config.endpoint.clone())
        .json(&envelope)
        .send()
        .await
        .map_err(|_| NETWORK)?;
    match response.status().as_u16() {
        201 => Ok(()),
        429 => Err("feedback_rate_limited"),
        413 => Err("feedback_too_large"),
        404 | 503 => Err("feedback_unavailable"),
        _ => Err(NETWORK),
    }
}

#[cfg(test)]
mod tests;
