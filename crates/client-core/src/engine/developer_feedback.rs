//! Desktop-only, session-bound inbox. Never feed response bodies to diagnostics.
use super::Engine;
use crate::http::{RequestBuilder, Response};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use messeger_crypto::developer_feedback::open_developer_feedback;
use messeger_shared::{DeveloperFeedbackPayload, DeveloperFeedbackRecord, DeveloperFeedbackStatus};
use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path, sync::Mutex};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

type Secret = Zeroizing<[u8; 32]>;
const INVALID: &str = "invalid_key";
const LOCKED: &str = "locked";
const FAILED: &str = "request_failed";
const MAX_FILE: usize = 4096;
const ENDPOINT: &str = "/api/admin/developer-feedback";

#[derive(Default)]
struct KeyState {
    epoch: u64,
    key: Option<Secret>,
}

#[derive(Default)]
pub struct Inbox(Mutex<KeyState>);

impl Inbox {
    fn state(&self) -> std::sync::MutexGuard<'_, KeyState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clear(&self) {
        let mut state = self.state();
        state.key = None;
        state.epoch = state.epoch.wrapping_add(1);
    }

    pub fn loaded(&self) -> bool {
        self.state().key.is_some()
    }

    /// Capture before opening the native picker. A late selection cannot undo a lock.
    pub fn epoch(&self) -> u64 {
        self.state().epoch
    }

    fn unlocked(&self) -> Result<u64, &'static str> {
        let state = self.state();
        state.key.as_ref().map(|_| state.epoch).ok_or(LOCKED)
    }

    fn install(&self, epoch: u64, key: Secret) -> Result<(), &'static str> {
        let mut state = self.state();
        if state.epoch != epoch {
            return Err(LOCKED);
        }
        state.key = Some(key);
        state.epoch = state.epoch.wrapping_add(1);
        Ok(())
    }

    pub fn load_file(&self, epoch: u64, path: &Path) -> Result<(), &'static str> {
        let meta = path.metadata().map_err(|_| INVALID)?;
        if !meta.is_file() || meta.len() > MAX_FILE as u64 {
            return Err(INVALID);
        }
        let file = std::fs::File::open(path).map_err(|_| INVALID)?;
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_FILE + 1));
        file.take((MAX_FILE + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| INVALID)?;
        self.install(epoch, parse_key(&bytes)?)
    }
}

fn parse_key(bytes: &[u8]) -> Result<Secret, &'static str> {
    if bytes.len() > MAX_FILE {
        return Err(INVALID);
    }
    let mut lines = std::str::from_utf8(bytes)
        .map_err(|_| INVALID)?
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("public_key_b64="));
    let line = lines.next().ok_or(INVALID)?;
    let encoded = line.strip_prefix("private_key_b64=").unwrap_or(line).trim();
    let mut key = Zeroizing::new([0; 32]);
    if lines.next().is_some()
        || STANDARD.decode_slice(encoded, &mut key[..]) != Ok(32)
        || key.iter().all(|b| *b == 0)
    {
        return Err(INVALID);
    }
    Ok(key)
}

#[derive(Serialize)]
pub struct Report {
    id: String,
    key_id: String,
    created_at: i64,
    resolved_at: Option<i64>,
    status: DeveloperFeedbackStatus,
    decrypt_error: bool,
    #[serde(flatten)]
    payload: Option<DeveloperFeedbackPayload>,
}

fn open_records(secret: &[u8; 32], records: Vec<DeveloperFeedbackRecord>) -> Vec<Report> {
    records
        .into_iter()
        .map(|record| {
            let payload = if record.key_id == record.envelope.kid {
                open_developer_feedback(secret, &record.envelope).ok()
            } else {
                None
            };
            Report {
                id: record.id,
                key_id: record.key_id,
                status: record.status,
                created_at: record.created_at,
                resolved_at: record.resolved_at,
                decrypt_error: payload.is_none(),
                payload,
            }
        })
        .collect()
}

impl Engine {
    async fn inbox_request(&self, request: RequestBuilder) -> Result<Response, &'static str> {
        let response = self
            .authed(request)
            .map_err(|_| "401")?
            .send()
            .await
            .map_err(|_| FAILED)?;
        match response.status().as_u16() {
            200..=299 => Ok(response),
            401 => Err("401"),
            403 => Err("403"),
            404 => Err("404"),
            _ => Err(FAILED),
        }
    }

    pub async fn developer_feedback_access(&self) -> Result<bool, &'static str> {
        #[derive(Deserialize)]
        struct Access {
            #[serde(default)]
            can_read_developer_feedback: bool,
        }
        let profile = self
            .inbox_request(self.http.get(self.url("/api/me")))
            .await?;
        Ok(profile
            .json::<Access>()
            .await
            .map_err(|_| FAILED)?
            .can_read_developer_feedback)
    }

    pub async fn developer_feedback_list(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Report>, &'static str> {
        let epoch = self.developer_inbox.unlocked()?;
        let request = self
            .http
            .get(self.url(ENDPOINT))
            .query(&serde_json::json!({"limit": limit.clamp(1, 200), "offset": offset}));
        let records = self
            .inbox_request(request)
            .await?
            .json()
            .await
            .map_err(|_| FAILED)?;
        let secret = {
            let state = self.developer_inbox.state();
            if epoch != state.epoch {
                return Err(LOCKED);
            }
            state.key.clone().ok_or(LOCKED)?
        };
        let reports = tokio::task::spawn_blocking(move || open_records(&secret, records))
            .await
            .map_err(|_| FAILED)?;
        if self.developer_inbox.epoch() != epoch {
            return Err(LOCKED);
        }
        Ok(reports)
    }

    pub async fn developer_feedback_update(
        &self,
        id: &str,
        status: Option<DeveloperFeedbackStatus>,
    ) -> Result<(), &'static str> {
        self.developer_inbox.unlocked()?;
        let id = uuid::Uuid::parse_str(id).map_err(|_| "404")?;
        let url = self.url(&format!("{ENDPOINT}/{id}"));
        let request = match status {
            Some(status) => self
                .http
                .patch(url)
                .json(&serde_json::json!({"status": status})),
            None => self.http.delete(url),
        };
        self.inbox_request(request).await?;
        Ok(())
    }
}
