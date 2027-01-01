use super::*;

// Cover legacy writers too (password reset, escrow upload, rebind, key deletion).
// The durable checkpoint ticket survives process interruption and concurrent
// migrations. A completed worker can only acknowledge its own generation.
pub(super) const MIGRATION: &str = "
CREATE TRIGGER IF NOT EXISTS recovery_revision_update
AFTER UPDATE OF identity_backup, backup_mode, recovery_auth_hash, recovery_wrapped, recovery_session_id, totp_enabled, totp_secret ON user_security
BEGIN
  UPDATE user_security SET recovery_revision = recovery_revision + 1 WHERE user_id = NEW.user_id;
END;
CREATE TRIGGER IF NOT EXISTS recovery_password_update AFTER UPDATE OF password_hash ON users
BEGIN
  UPDATE user_security SET recovery_revision = recovery_revision + 1 WHERE user_id = NEW.id;
END;
CREATE TABLE IF NOT EXISTS recovery_checkpoint (id INTEGER PRIMARY KEY CHECK(id=1), ticket TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS recovery_checkpoint_needed AFTER UPDATE OF identity_backup ON user_security
WHEN OLD.identity_backup IS NOT NULL AND NEW.identity_backup IS NULL
BEGIN
  INSERT INTO recovery_checkpoint VALUES(1,hex(randomblob(16)))
  ON CONFLICT(id) DO UPDATE SET ticket=excluded.ticket;
END;";

pub(crate) enum Action<'a> {
    Server,
    Delete,
    Strict,
    Rotate,
    Exchange {
        previous: &'a str,
        password: &'a str,
        device: SessionDevice<'a>,
    },
}

pub(crate) struct Reset {
    pub closed: Vec<(String, String)>,
    pub session: TwoFactorSession,
}

pub(crate) enum Commit {
    Changed,
    Reset(Reset),
}

impl Db {
    fn replace_sessions(
        tx: &rusqlite::Transaction<'_>,
        user: &str,
        device: SessionDevice<'_>,
    ) -> DbResult<Reset> {
        let closed = tx
            .prepare("SELECT id, device_id FROM sessions WHERE user_id=?1")?
            .query_map([user], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        tx.execute("DELETE FROM sessions WHERE user_id=?1", [user])?;
        let session = Self::insert_session(
            tx,
            user,
            SessionDevice {
                no_device: true,
                ..device
            },
        )?;
        Ok(Reset { closed, session })
    }

    fn reset_password(
        tx: &rusqlite::Transaction<'_>,
        user: &str,
        password: &str,
        device: SessionDevice<'_>,
    ) -> DbResult<Reset> {
        tx.execute(
            "UPDATE users SET password_hash=?2 WHERE id=?1",
            params![user, password],
        )?;
        tx.execute("DELETE FROM auth_challenges WHERE user_id=?1", [user])?;
        tx.execute(
            "UPDATE account_recovery_codes SET revoked=1 WHERE user_id=?1",
            [user],
        )?;
        Self::replace_sessions(tx, user, device)
    }

    pub(crate) fn admin_recovery(
        &self,
        user: &str,
        hash: &str,
        password: &str,
        device: SessionDevice<'_>,
    ) -> DbResult<Option<(Reset, SecurityRow)>> {
        self.immediate(|tx| {
            let banned: Option<bool> = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM admin_user_bans WHERE user_id=?1)
                FROM users WHERE id=?1",
                    [user],
                    |r| r.get(0),
                )
                .optional()?;
            match banned {
                None => return Ok(None),
                Some(true) => return Err(DbError::Invalid("account_banned".into())),
                Some(false) => {}
            }
            if tx.execute(
                "UPDATE account_recovery_codes SET used_at=?3 WHERE user_id=?1 AND code_hash=?2
                AND used_at IS NULL AND revoked=0 AND expires_at>?3",
                params![user, hash, now_ms()],
            )? != 1
            {
                return Ok(None);
            }
            let reset = Self::reset_password(tx, user, password, device)?;
            Ok(Some((reset, Self::read_security(tx, user)?)))
        })
    }

    pub(crate) fn legacy_recovery(
        &self,
        user: &str,
        auth_hash: &str,
        previous: Option<&str>,
        password: &str,
        device: SessionDevice<'_>,
    ) -> DbResult<(Reset, SecurityRow)> {
        self.immediate(|tx| {
            // Only disclose a ban for the key just verified by the API.
            let banned: Option<bool> = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM admin_user_bans WHERE user_id=?1)
                 FROM user_security WHERE user_id=?1 AND recovery_auth_hash=?2
                 AND recovery_session_id IS ?3
                 AND (?3 IS NULL OR EXISTS (SELECT 1 FROM users WHERE id=?1 AND password_hash=?4))",
                    params![user, auth_hash, previous, password],
                    |r| r.get(0),
                )
                .optional()?;
            match banned {
                None => return Err(DbError::Invalid("recovery changed".into())),
                Some(true) => return Err(DbError::Invalid("account_banned".into())),
                Some(false) => {}
            }
            let reset = Self::replace_sessions(tx, user, device)?;
            if tx.execute(
                "UPDATE user_security SET recovery_session_id=?2, updated_at=?3 WHERE user_id=?1",
                params![user, reset.session.session_id, now_ms()],
            )? != 1
            {
                return Err(DbError::Invalid("recovery changed".into()));
            }
            if previous.is_none() {
                tx.execute(
                    "UPDATE users SET password_hash=?2 WHERE id=?1",
                    params![user, password],
                )?;
            }
            Ok((reset, Self::read_security(tx, user)?))
        })
    }

    pub(crate) fn commit_recovery(
        &self,
        user: &str,
        revision: i64,
        session: Option<&str>,
        action: Action<'_>,
        package: Option<(String, String)>,
    ) -> DbResult<Option<Commit>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::ensure_security_row(&tx, user)?;
        if let Some(id) = session {
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE user_id=?1 AND id=?2 AND (expires_at IS NULL OR expires_at>?3))",
                params![user, id, now_ms()], |r| r.get::<_,bool>(0))? { return Ok(None); }
        } else if !matches!(action, Action::Exchange { .. }) {
            return Ok(None);
        }
        let now = now_ms();
        let changed = match action {
            Action::Delete => tx.execute(
                "UPDATE user_security SET recovery_auth_hash=NULL, recovery_wrapped=NULL,
                 recovery_created_at=NULL, recovery_session_id=NULL, updated_at=?3
                 WHERE user_id=?1 AND recovery_revision=?2 AND backup_mode='server'",
                params![user, revision, now],
            )?,
            Action::Server => tx.execute(
                "UPDATE user_security SET backup_mode='server',updated_at=?3
                WHERE user_id=?1 AND recovery_revision=?2 AND backup_mode='strict'",
                params![user, revision, now],
            )?,
            _ => {
                let Some((hash, wrapped)) = package else {
                    return Ok(None);
                };
                let strict = matches!(action, Action::Strict);
                let previous = match action {
                    Action::Exchange { previous, .. } => Some(previous),
                    _ => None,
                };
                tx.execute("UPDATE user_security SET recovery_version=2, recovery_auth_hash=?3,
                    recovery_wrapped=?4, recovery_created_at=?5, recovery_session_id=NULL, updated_at=?5,
                    backup_mode=CASE WHEN ?6 THEN 'strict' ELSE backup_mode END,
                    identity_backup=CASE WHEN ?6 THEN NULL ELSE identity_backup END
                    WHERE user_id=?1 AND recovery_revision=?2 AND (NOT ?6 OR backup_mode='server')
                    AND (?7 IS NULL OR recovery_auth_hash=?7)",params![user,revision,hash,wrapped,now,strict,previous])?
            }
        };
        if changed != 1 {
            return Ok(None);
        }
        let commit = match action {
            Action::Exchange {
                password, device, ..
            } => Commit::Reset(Self::reset_password(&tx, user, password, device)?),
            _ => Commit::Changed,
        };
        tx.commit()?;
        Ok(Some(commit))
    }

    /// Dedicated non-waiting connection: no request mutex while SQLite copies pages.
    pub(crate) fn checkpoint_recovery(&self) -> DbResult<bool> {
        let ticket: Option<String> = self
            .conn()
            .query_row(
                "SELECT ticket FROM recovery_checkpoint WHERE id=1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(ticket) = ticket else {
            return Ok(true);
        };
        let db =
            Connection::open_with_flags(self.path(), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.pragma_update(None, "secure_delete", "ON")?;
        db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        let (busy, log, copied) =
            db.query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
        if (busy, log, copied) != (0, 0, 0) {
            return Ok(false);
        }
        Ok(db.execute(
            "DELETE FROM recovery_checkpoint WHERE id=1 AND ticket=?1",
            [ticket],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_recovery_rechecks_ban_under_write_lock() -> DbResult<()> {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("server.db"))?;
        let user = db.get_or_create_user("alice")?.id;
        db.set_password_hash(&user, "original")?;
        db.create_recovery_code(&user, "hash", &user, 60000)?;
        assert!(db.recovery_code_valid(&user, "hash", now_ms())?);
        db.admin_ban_user(&user, &user, now_ms())?;
        // A ban itself revokes sessions. Verify that recovery leaves even a
        // session created by a concurrent in-flight login untouched.
        let (token, _) = db.create_session(&user, "old", "old")?;
        assert!(matches!(
            db.admin_recovery(&user, "hash", "replacement", SessionDevice::default()),
            Err(DbError::Invalid(code)) if code == "account_banned"
        ));
        assert!(db.recovery_code_valid(&user, "hash", now_ms())?);
        assert!(db.find_account_by_username("alice")?.unwrap().1.as_deref() == Some("original"));
        assert!(db.session_identity(&token)?.is_some());
        assert_eq!(db.list_sessions(&user, "")?.len(), 1);
        Ok(())
    }

    #[test]
    fn secure_delete_checkpoint_busy_retry_preserves_snapshot() -> DbResult<()> {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("server.db"))?;
        let id = db.get_or_create_user("synthetic")?.id;
        let marker = uuid::Uuid::new_v4().to_string().repeat(5);
        let contains = |data: &[u8]| data.windows(marker.len()).any(|w| w == marker.as_bytes());
        assert_eq!(
            db.conn()
                .query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert!(db.set_identity_backup(&id, &marker)?);
        db.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        let backup = dir.path().join("synthetic-copy");
        std::fs::copy(db.path(), &backup).unwrap();
        let original = std::fs::read(&backup).unwrap();
        assert!(contains(&original));
        db.conn()
            .execute("UPDATE user_security SET updated_at=updated_at+1", [])?;
        let wal = dir.path().join("server.db-wal");
        assert!(contains(&std::fs::read(&wal).unwrap()));
        let reader = Connection::open(db.path())?;
        reader.execute_batch("BEGIN; SELECT * FROM user_security;")?;
        let revision = db.security_row(&id)?.recovery_revision;
        let (_, sid) = db.create_session(&id, "test-device", "test")?;
        let migrate = |rev| {
            db.commit_recovery(
                &id,
                rev,
                Some(&sid),
                Action::Strict,
                Some(("hash".into(), "wrapped".into())),
            )
        };
        assert!(migrate(revision - 1)?.is_none());
        assert!(db.identity_backup(&id)?.is_some());
        assert!(migrate(revision)?.is_some());
        assert!(!db.checkpoint_recovery()?);
        assert!(db.identity_backup(&id)?.is_none());
        reader.execute_batch("ROLLBACK")?;
        assert!(db.checkpoint_recovery()?);
        assert!(!contains(&std::fs::read(db.path()).unwrap()));
        assert!(!contains(&std::fs::read(wal).unwrap()));
        assert_eq!(std::fs::read(backup).unwrap(), original);
        Ok(())
    }
}
