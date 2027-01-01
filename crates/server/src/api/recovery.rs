//! A prepare never consumes a key. Commit swaps the verifier, encrypted package
//! and password together; the saved replacement proves an ambiguous outcome.
use super::*;
use crate::db::{recovery::Action, SecurityRow};
use base64::engine::general_purpose::STANDARD;
use zeroize::{Zeroize, Zeroizing};

#[derive(Deserialize)]
pub(super) struct ConfirmedKey {
    version: i64,
    confirmed: bool,
    auth_verifier: String,
    wrapped_backup: String,
}

impl ConfirmedKey {
    pub(super) async fn validate(self, state: &AppState) -> Result<(String, String), ApiError> {
        if self.version != 2
            || !self.confirmed
            || self.auth_verifier.len() != 44
            || !STANDARD
                .decode(&self.auth_verifier)
                .is_ok_and(|v| v.len() == 32)
            || self.wrapped_backup.len() > 1024 * 1024
            || !STANDARD
                .decode(&self.wrapped_backup)
                .is_ok_and(|v| v.len() >= 64)
        {
            return Err(ApiError::bad_request("некорректный пакет восстановления"));
        }
        let hash = state
            .argon
            .hash(self.auth_verifier)
            .await
            .map_err(ApiError::internal)?;
        Ok((hash, self.wrapped_backup))
    }
}

fn changed() -> ApiError {
    ApiError::conflict("Параметры восстановления изменились. Повторите операцию")
}

/// Only a usable server-mode escrow may be returned by GET or admin recovery.
pub(super) fn identity_backup(state: &AppState, row: &SecurityRow) -> Option<IdentityBackupDto> {
    if row.backup_mode != RecoveryMode::Server {
        return None;
    }
    let bytes = Zeroizing::new(state.secrets.open(row.identity_backup.as_deref()?)?);
    let mut data: IdentityBackupDto = serde_json::from_slice(&bytes).ok()?;
    if data.device_id.is_empty()
        || data.device_id.trim() != data.device_id
        || data.device_id.len() > 128
        || !STANDARD
            .decode(&data.identity_secret)
            .is_ok_and(|v| Zeroizing::new(v).len() == 32)
    {
        data.identity_secret.zeroize();
        return None;
    }
    Some(data)
}

pub(super) fn server_backup_available(state: &AppState, row: &SecurityRow) -> bool {
    let Some(mut data) = identity_backup(state, row) else {
        return false;
    };
    data.identity_secret.zeroize();
    true
}

pub(super) async fn snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let me = require_user(&state, &headers)?;
    let row = state.db.security_row(&me.id)?;
    let backup = identity_backup(&state, &row);
    // Migration must never silently discard a corrupt or unexpected escrow.
    if row.identity_backup.is_some() && backup.is_none() {
        return Err(changed());
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "revision":row.recovery_revision,"backup_mode":row.backup_mode,"identity_backup":backup
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct Change {
    current_password: String,
    revision: i64,
    consent: bool,
    action: String,
    recovery: Option<ConfirmedKey>,
}

pub(super) async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<Change>,
) -> Result<Json<SecurityStatus>, ApiError> {
    let (me, session) = require_auth(&state, &headers)?;
    let action = match (req.consent, req.action.as_str(), req.recovery.is_some()) {
        (true, "server", false) => Action::Server,
        (true, "delete", false) => Action::Delete,
        (true, "strict", true) => Action::Strict,
        (true, "rotate", true) => Action::Rotate,
        _ => {
            return Err(ApiError::bad_request(
                "Подтвердите смену режима или ключа восстановления",
            ))
        }
    };
    let row = state.db.security_row(&me.id)?;
    if row.recovery_revision != req.revision {
        return Err(changed());
    }
    verify_current_password(&state, &me, req.current_password).await?;
    let package = match req.recovery {
        Some(pkg) => Some(pkg.validate(&state).await?),
        None => None,
    };
    let db = state.db.clone();
    let cleanup = matches!(action, Action::Strict);
    blocking(move || db.commit_recovery(&me.id, req.revision, Some(&session), action, package))
        .await?
        .ok_or_else(changed)?;
    if cleanup {
        let db = state.db.clone();
        // The ticket remains durable even if this task dies. GC retries on busy.
        tokio::task::spawn_blocking(move || {
            if !matches!(db.checkpoint_recovery(), Ok(true)) {
                tracing::warn!("[recovery] WAL cleanup deferred");
            }
        });
    }
    security_status(State(state), headers).await
}

#[derive(Deserialize)]
pub(super) struct Proof {
    username: String,
    recovery_key_verifier: String,
}

async fn verify(
    state: &AppState,
    ip: &str,
    proof: &Proof,
) -> Result<(UserDto, SecurityRow), ApiError> {
    let now = now_ms();
    if let Some(retry) = state.rate.hit(&format!("ip:recover-key:{ip}"), now) {
        return Err(ApiError::rate_limited(retry));
    }
    let username = valid_account_username(&proof.username)
        .ok_or_else(|| ApiError::bad_request("неверный никнейм"))?;
    let key = format!("recover-key:{}", username.to_ascii_lowercase());
    if let Some(retry) = state.attempts.blocked(&key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let failure = || match state.attempts.failure(&key, now, AttemptKind::Code) {
        Some(retry) => ApiError::rate_limited(retry),
        None => ApiError::unauthorized("Ключ восстановления не подходит"),
    };
    let user = state
        .db
        .find_user_by_username(&username)?
        .ok_or_else(failure)?;
    let row = state.db.security_row(&user.id)?;
    let hash = row.recovery_auth_hash.clone().ok_or_else(failure)?;
    if state.db.is_admin_banned(&user.id)?
        || proof.recovery_key_verifier.len() > 512
        || !state
            .argon
            .verify(proof.recovery_key_verifier.clone(), hash)
            .await
            .map_err(ApiError::internal)?
    {
        return Err(failure());
    }
    if !matches!(row.recovery_version, 1 | 2) || row.recovery_wrapped.is_none() {
        return Err(changed());
    }
    state.attempts.success(&key);
    Ok((user, row))
}

pub(super) async fn prepare(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<Proof>,
) -> Result<Response, ApiError> {
    let (user, row) = verify(&state, &ip, &req).await?;
    Ok(([(header::CACHE_CONTROL,"no-store")],Json(serde_json::json!({
        "user_id":user.id,"version":row.recovery_version,"revision":row.recovery_revision,"wrapped_backup":row.recovery_wrapped
    }))).into_response())
}

#[derive(Deserialize)]
pub(super) struct Exchange {
    #[serde(flatten)]
    proof: Proof,
    revision: i64,
    new_password: String,
    device_name: Option<String>,
    device_id: Option<String>,
    second_factor: Option<String>,
    recovery: ConfirmedKey,
}

pub(super) async fn exchange(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<Exchange>,
) -> Result<Json<RecoveryResult>, ApiError> {
    validate_password(&req.new_password)
        .ok_or_else(|| ApiError::bad_request("пароль должен содержать минимум 8 символов"))?;
    if req.device_id.as_deref().is_some_and(|id| id.len() > 128) {
        return Err(ApiError::bad_request(
            "некорректный идентификатор устройства",
        ));
    }
    let (user, row) = verify(&state, &ip, &req.proof).await?;
    if req.revision != row.recovery_revision
        || req.recovery.auth_verifier == req.proof.recovery_key_verifier
        || row.recovery_wrapped.as_deref() == Some(&req.recovery.wrapped_backup)
    {
        return Err(changed());
    }
    // A v1 operation interrupted after password reset may only resume with
    // that same password, just as on the original endpoint.
    if row.recovery_session_id.is_some() {
        verify_current_password(&state, &user, req.new_password.clone()).await?;
    }
    let package = req.recovery.validate(&state).await?;
    if row.totp_enabled {
        let key = format!("2fa:{}", user.id);
        let now = now_ms();
        if let Some(retry) = state.attempts.blocked(&key, now) {
            return Err(ApiError::rate_limited(retry));
        }
        let code = req
            .second_factor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::unauthorized("Введите код 2FA или резервный код"))?;
        if let Err(message) = check_second_factor(&state, &user.id, code, now) {
            if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
                return Err(ApiError::rate_limited(retry));
            }
            return Err(ApiError::unauthorized(message));
        }
        state.attempts.success(&key);
    }
    let password = state
        .argon
        .hash(req.new_password)
        .await
        .map_err(ApiError::internal)?;
    let server_backup_available = server_backup_available(&state, &row);
    let previous = row.recovery_auth_hash.ok_or_else(changed)?;
    let db = state.db.clone();
    let id = user.id.clone();
    let cleanup = state.clone();
    // Keep socket revocation in the worker even if the HTTP future is dropped.
    let session = blocking(move || {
        let Some(crate::db::recovery::Commit::Reset(reset)) = db.commit_recovery(
            &id,
            req.revision,
            None,
            Action::Exchange {
                previous: &previous,
                password: &password,
                device: SessionDevice {
                    id: req.device_id.as_deref().unwrap_or_default(),
                    name: req.device_name.as_deref().unwrap_or_default(),
                    ..Default::default()
                },
            },
            Some(package),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(finish_reset(&cleanup, user, reset, None)))
    })
    .await?
    .ok_or_else(changed)?;
    Ok(Json(RecoveryResult {
        session,
        wrapped_backup: None,
        identity_backup: None,
        server_backup_available,
        strict: row.backup_mode == RecoveryMode::Strict,
    }))
}
