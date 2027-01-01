//! Local recovery handoff after a confirmed exchange whose reply was lost.
use super::*;
use zeroize::Zeroizing;

pub(super) fn pending_key(base: &str, username: &str) -> String {
    let scope = format!("{}\0{}", base, username.trim().to_ascii_lowercase());
    format!("pending_recovery_v1:{}", hex::encode(Sha256::digest(scope)))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    scope: String,
    user_id: Option<String>,
    device_id: String,
    secret: String,
    root: Option<String>,
    history: Vec<RecoveryHistoryDevice>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.root.zeroize();
        for item in &mut self.history {
            item.identity_secret.zeroize();
        }
    }
}

fn invalid() -> EngineError {
    EngineError::Other("invalid recovery identity or history".into())
}

fn validate_id(id: &str) -> Result<(), EngineError> {
    if id.is_empty() || id.trim() != id || id.len() > 128 {
        return Err(invalid());
    }
    Ok(())
}

impl Engine {
    pub(super) fn save_pending(
        &self,
        scope: String,
        user_id: Option<String>,
        device: &RecoveredDevice,
        history: &[RecoveryHistoryDevice],
    ) -> Result<(), EngineError> {
        let pending = Pending {
            scope,
            user_id,
            device_id: device.id.clone(),
            secret: device.identity.secret_b64(),
            root: device.root.as_ref().map(|root| root.secret_b64()),
            history: history.to_vec(),
        };
        let raw = Zeroizing::new(serde_json::to_string(&pending).map_err(|_| invalid())?);
        self.profile.set_setting(&pending.scope, &raw)?;
        Ok(())
    }

    fn read_pending(
        raw: &str,
        scope: &str,
        user: &str,
    ) -> Result<Option<(RecoveredDevice, Vec<RecoveryHistoryDevice>)>, EngineError> {
        if raw.len() > 65536 {
            return Err(invalid());
        }
        let mut pending: Pending = serde_json::from_str(raw).map_err(|_| invalid())?;
        if pending.scope != scope || pending.history.len() > 64 {
            return Err(invalid());
        }
        if pending.user_id.as_deref().is_some_and(|id| id != user) {
            return Ok(None);
        }
        validate_id(&pending.device_id)?;
        let identity = crate::crypto::IdentityKeys::from_secret_b64(&pending.secret)?;
        let root = pending
            .root
            .as_deref()
            .map(crate::crypto::IdentityRootKey::from_secret_b64)
            .transpose()?;
        let count = pending.history.len();
        let history = Self::validate_recovery_history(
            &pending.device_id,
            std::mem::take(&mut pending.history),
        )?;
        if history.len() != count {
            return Err(invalid());
        }
        Ok(Some((
            RecoveredDevice {
                id: pending.device_id.clone(),
                identity,
                root,
            },
            history,
        )))
    }

    pub(super) async fn finish_login(
        &self,
        data: LoginResponse,
        generation: u64,
    ) -> Result<UserDto, EngineError> {
        self.check_generation(generation)?;
        let scope = pending_key(&self.server_url(), &data.user.username);
        if let Some(raw) = self.profile.get_setting(&scope)? {
            let raw = Zeroizing::new(raw);
            match Self::read_pending(&raw, &scope, &data.user.id) {
                Ok(Some((current, history))) => {
                    let result = self
                        .finish_auth_with_device(data, generation, Some(current), history)
                        .await;
                    // Invalid local merges must not trap the user in a login loop.
                    // Keep the handoff for transient storage, rebind or sync errors.
                    if matches!(result, Err(EngineError::Db(ClientDbError::Invalid(_))))
                        || matches!(&result, Err(EngineError::Api{code,..}) if code=="conflict")
                    {
                        warn!("discarding conflicting pending recovery");
                        self.profile.delete_setting(&scope)?;
                    }
                    return result;
                }
                Ok(None) => {}
                Err(_) => {
                    warn!("discarding invalid pending recovery");
                    self.profile.delete_setting(&scope)?;
                }
            }
        }
        self.finish_auth(data, generation).await
    }
}

// Device material and history are one account transaction. The root lives in
// the profile database. Compensate both writes on failure while this generation
// still owns the session. No SQLite transaction spans a network request.
pub(super) struct RecoveryRollback {
    db: Arc<ClientDb>,
    device_id: Option<String>,
    secret: Zeroizing<Option<String>>,
    public: Option<String>,
    history: Zeroizing<Option<String>>,
    root: Option<crate::crypto::IdentityRootKey>,
}

impl RecoveryRollback {
    pub(super) fn install(
        engine: &Engine,
        db: &Arc<ClientDb>,
        device: &RecoveredDevice,
        history: Vec<RecoveryHistoryDevice>,
    ) -> Result<Self, EngineError> {
        validate_id(&device.id)?;
        let rollback = Self {
            db: db.clone(),
            device_id: db.get_setting("device_id")?,
            secret: Zeroizing::new(db.get_setting("identity_secret")?),
            public: db.get_setting("identity_public")?,
            history: Zeroizing::new(db.get_setting(SETTING_RECOVERY_HISTORY)?),
            root: device.root.as_ref().map(|_| engine.identity_root()),
        };
        let secret = Zeroizing::new(device.identity.secret_b64());
        let conflict = || ClientDbError::Invalid("conflicting local recovery keys".into());
        if rollback.device_id.as_deref() == Some(&device.id)
            && rollback.secret.as_deref().is_some_and(|s| s != *secret)
        {
            return Err(conflict().into());
        }
        let mut merged: Vec<RecoveryHistoryDevice> =
            serde_json::from_str(rollback.history.as_deref().unwrap_or("[]"))
                .map_err(|_| conflict())?;
        merged.extend(history);
        if merged
            .iter()
            .any(|d| d.device_id == device.id && d.identity_secret != *secret)
        {
            return Err(conflict().into());
        }
        let merged =
            Engine::validate_recovery_history(&device.id, merged).map_err(|_| conflict())?;
        let serialized = Zeroizing::new(serde_json::to_string(&merged).map_err(|_| invalid())?);
        db.write_settings(&[
            ("device_id", Some(&device.id)),
            ("identity_secret", Some(&secret)),
            ("identity_public", Some(&device.identity.public_b64())),
            (SETTING_RECOVERY_HISTORY, Some(&serialized)),
        ])?;
        if let Some(root) = &device.root {
            if let Err(error) = engine.install_identity_root(root.clone()) {
                rollback.restore(engine)?;
                return Err(error);
            }
        }
        Ok(rollback)
    }

    pub(super) fn restore(self, engine: &Engine) -> Result<(), EngineError> {
        let restored = self.db.write_settings(&[
            ("device_id", self.device_id.as_deref()),
            ("identity_secret", self.secret.as_deref()),
            ("identity_public", self.public.as_deref()),
            (SETTING_RECOVERY_HISTORY, self.history.as_deref()),
        ]);
        if let Some(root) = self.root {
            engine.install_identity_root(root)?;
        }
        restored?;
        Ok(())
    }
}
