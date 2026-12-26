//! Native v3 state. Never share the vault password with login, escrow or snapshot export.
use crate::db::ClientDb as Db;
use anyhow::Result;
use anyhow::{ensure, Context};
use messeger_crypto::{
    ratchet::{open_pickle, seal_pickle, PickleContext},
    SecretBytes,
};
use messeger_shared::ratchet::DeviceAddress;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use uuid::Uuid;
mod delivery;
pub mod directory;
#[cfg(test)]
mod integration;
mod portable;
mod transition;
use messeger_crypto::ratchet::Account;
use messeger_shared::ratchet::{DeviceCertificate, KeyBundle};
pub use transition::{Approval, Proposal};

fn now() -> u64 {
    messeger_shared::now_ms().max(0) as u64
}

impl State<'_> {
    fn account(&self) -> Result<Account> {
        Ok(Account::from_pickle(
            self.get("account", "self")?
                .context("Сначала опубликуйте ключи устройства")?,
        ))
    }
}

pub struct Vault {
    scope: String,
    address: DeviceAddress,
    key: SecretBytes<32>,
    fence: String,
}

struct State<'a> {
    tx: &'a Connection,
    address: &'a DeviceAddress,
    scope: &'a str,
    key: &'a [u8; 32],
}

/// A write callback cannot await or retain a reference to the transaction.
/// Web Locks / IDB must also check the fence at commit in the browser implementation.
trait ExclusiveStore {
    fn exclusive<T>(&self, op: impl FnOnce(&Connection) -> Result<T>) -> Result<T>;
}
impl ExclusiveStore for Db {
    fn exclusive<T>(&self, op: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.conn();
        conn.pragma_update(None, "synchronous", "FULL")?;
        let result = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let out = op(&tx)?;
            tx.commit()?;
            Ok(out)
        })();
        // A failed restore only leaves durability stronger. Never report a committed write as failed.
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        result
    }
}

impl Vault {
    /// Opt in after login/unlock. The worker holds neither the password nor a
    /// strong reference to the engine between syncs. Dropping the vault locks it.
    pub async fn activate(
        self: &std::sync::Arc<Self>,
        engine: &std::sync::Arc<super::Engine>,
    ) -> Result<DeviceCertificate> {
        use std::{
            sync::{atomic::Ordering, Arc},
            time::Duration,
        };
        let generation = engine.generation.load(Ordering::SeqCst);
        let db = engine.db();
        let cert = self.publish(engine).await?;
        engine.check_generation(generation)?;
        let vault = Arc::downgrade(self);
        {
            let mut active = db.ratchet.lock().unwrap_or_else(|p| p.into_inner());
            if active.ptr_eq(&vault) {
                return Ok(cert);
            }
            *active = vault.clone();
        }
        let engine = Arc::downgrade(engine);
        tokio::spawn(async move {
            let mut next_pool = tokio::time::Instant::now() + Duration::from_secs(120);
            loop {
                {
                    let (Some(v), Some(client)) = (vault.upgrade(), engine.upgrade()) else {
                        break;
                    };
                    if client.check_generation(generation).is_err()
                        || !db
                            .ratchet
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .ptr_eq(&vault)
                    {
                        break;
                    }
                    let result: Result<()> = async {
                        if tokio::time::Instant::now() >= next_pool {
                            next_pool = tokio::time::Instant::now() + Duration::from_secs(120);
                            v.publish(&client).await?;
                            let peers=v.write(&db,|s|{
                                let mut stmt=s.tx.prepare("SELECT id FROM crypto_state WHERE scope=? AND kind='caps' AND id<>?")?;
                                let ids=stmt.query_map(params![s.scope,s.address.node_id],|r|r.get::<_,String>(0))?;
                                let mut peers=Vec::new();
                                for id in ids {
                                    let id=id?;
                                    let (key,_)=s.get::<(String,messeger_shared::ratchet::E2eeCapabilities)>("caps",&id)?.context("missing peer pin")?;
                                    peers.push((id,key));
                                }
                                Ok(peers)
                            })?;
                            for (node,key) in peers {
                                client.check_generation(generation)?;
                                v.refresh_peer(&client,&node,&key).await?;
                            }
                        }
                        let chats = v.write(&db, |s| {
                            let mut stmt = s.tx.prepare(
                                "SELECT id FROM crypto_state WHERE scope=? AND kind='commit'",
                            )?;
                            let ids = stmt.query_map([s.scope], |r| r.get::<_, String>(0))?;
                            Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
                        })?;
                        let mut failed = false;
                        for chat in chats {
                            client.check_generation(generation)?;
                            failed |= v.sync(&client, &chat).await.is_err();
                            failed |= v.flush(&client, &chat).await.is_err();
                        }
                        ensure!(!failed, "E2EE sync paused");
                        Ok(())
                    }
                    .await;
                    if result.is_err() && client.check_generation(generation).is_ok() {
                        client.emit(super::EngineEvent::Warning{message:"Синхронизация E2EE v3 приостановлена. Проверьте сеть, ключи и состав чата.".into()});
                    }
                }
                tokio::select! {_=db.ratchet_sync.notified()=>{},_=tokio::time::sleep_until(next_pool)=>{}}
            }
        });
        Ok(cert)
    }
    /// Run on a blocking worker. Each successful unlock fences earlier writers.
    pub fn unlock(db: &Db, profile: &str, address: DeviceAddress, password: &[u8]) -> Result<Self> {
        ensure!(
            address.valid() && !profile.is_empty() && !password.is_empty(),
            "Требуется локальная разблокировка E2EE"
        );
        let scope = serde_json::to_string(&(profile, &address))?;
        let stored = db
            .conn()
            .query_row(
                "SELECT salt,wrapped FROM crypto_vault WHERE scope=?",
                [&scope],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        let mut salt = [0u8; 16];
        if let Some((s, _)) = &stored {
            salt = s.as_slice().try_into()?;
        } else {
            OsRng.fill_bytes(&mut salt);
        }
        let mut kek = SecretBytes::<32>::zeroed();
        argon2::Argon2::default()
            .hash_password_into(password, &salt, kek.as_mut_bytes())
            .map_err(|_| anyhow::anyhow!("Argon2id failed"))?;
        let ctx = PickleContext {
            profile: scope.clone(),
            device: address.device_id.clone(),
            generation: address.generation,
            kind: "vault".into(),
            id: "key".into(),
            revision: 1,
        };
        let mut key = SecretBytes::<32>::zeroed();
        let fence = Uuid::new_v4().to_string();
        if let Some((_, wrapped)) = stored {
            let bytes =
                zeroize::Zeroizing::new(open_pickle::<[u8; 32]>(kek.as_bytes(), &ctx, &wrapped)?);
            key.as_mut_bytes().copy_from_slice(&*bytes);
            db.exclusive(|tx| {
                portable::claim_generation(tx, &address, &scope)?;
                ensure!(
                    tx.execute(
                        "UPDATE crypto_vault SET fence=? WHERE scope=? AND wrapped=?",
                        params![fence, scope, wrapped]
                    )? == 1,
                    "vault changed"
                );
                Ok(())
            })?;
        } else {
            OsRng.fill_bytes(key.as_mut_bytes());
            let wrapped = seal_pickle(kek.as_bytes(), &ctx, key.as_bytes())?;
            db.exclusive(|tx| {
                portable::claim_generation(tx, &address, &scope)?;
                tx.execute(
                    "INSERT INTO crypto_vault(scope,salt,wrapped,fence) VALUES(?,?,?,?)",
                    params![scope, salt, wrapped, fence],
                )?;
                Ok(())
            })?;
        }
        Ok(Self {
            scope,
            address,
            key,
            fence,
        })
    }
    pub fn address(&self) -> &DeviceAddress {
        &self.address
    }
    fn write<T>(&self, db: &Db, op: impl FnOnce(&State<'_>) -> Result<T>) -> Result<T> {
        db.exclusive(|tx| {
            tx.query_row(
                "SELECT 1 FROM crypto_vault WHERE scope=? AND fence=?",
                params![self.scope, self.fence],
                |_| Ok(()),
            )
            .context("Сессия E2EE устарела")?;
            op(&State {
                tx,
                address: &self.address,
                scope: &self.scope,
                key: self.key.as_bytes(),
            })
        })
    }
}

impl State<'_> {
    fn context(&self, kind: &str, id: &str, revision: u64) -> PickleContext {
        PickleContext {
            profile: self.scope.into(),
            device: self.address.device_id.clone(),
            generation: self.address.generation,
            kind: kind.into(),
            id: id.into(),
            revision,
        }
    }
    fn load(&self, kind: &str, id: &str) -> Result<Option<(PickleContext, Vec<u8>)>> {
        Ok(self
            .tx
            .query_row(
                "SELECT revision,sealed FROM crypto_state WHERE scope=? AND kind=? AND id=?",
                params![self.scope, kind, id],
                |r| {
                    Ok((
                        self.context(kind, id, r.get::<_, i64>(0)? as u64),
                        r.get(1)?,
                    ))
                },
            )
            .optional()?)
    }
    fn get<T: DeserializeOwned>(&self, kind: &str, id: &str) -> Result<Option<T>> {
        self.load(kind, id)?
            .map(|(ctx, raw)| Ok(open_pickle(self.key, &ctx, &raw)?))
            .transpose()
    }
    fn save(
        &self,
        kind: &str,
        id: &str,
        seal: impl FnOnce(&PickleContext) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let rev:i64=self.tx.query_row("SELECT COALESCE(MAX(revision),0)+1 FROM crypto_state WHERE scope=? AND kind=? AND id=?",params![self.scope,kind,id],|r|r.get(0))?;
        let sealed = seal(&self.context(kind, id, rev.try_into()?))?;
        self.tx.execute("INSERT INTO crypto_state(scope,kind,id,revision,sealed) VALUES(?,?,?,?,?) ON CONFLICT(scope,kind,id) DO UPDATE SET revision=excluded.revision,sealed=excluded.sealed",params![self.scope,kind,id,rev,sealed])?;
        Ok(())
    }
    fn put<T: Serialize>(&self, kind: &str, id: &str, value: &T) -> Result<()> {
        self.save(kind, id, |ctx| Ok(seal_pickle(self.key, ctx, value)?))
    }
    fn remove(&self, kind: &str, id: &str) -> Result<()> {
        self.tx.execute(
            "DELETE FROM crypto_state WHERE scope=? AND kind=? AND id=?",
            params![self.scope, kind, id],
        )?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ratchet_refuses_incomplete_commit_and_capability_loss() -> Result<()> {
        let db = Db::profile(std::path::Path::new(":memory:"))?;
        let address = DeviceAddress {
            node_id: "node".into(),
            identity_id: "identity".into(),
            device_id: "device".into(),
            generation: 1,
        };
        let vault = Vault::unlock(&db, "profile", address, b"local secret")?;
        let proposal = Proposal::new("chat", 1, 0, None, vec![]);
        assert!(vault.approve(&db, &proposal).is_err());
        assert!(!vault.supported(&db, "chat", &[])?);
        db.conn()
            .execute("INSERT INTO crypto_floor VALUES('chat',1,'commit',0)", [])?;
        assert!(vault.supported(&db, "chat", &[]).is_err());
        Ok(())
    }
    #[test]
    fn ratchet_floor_blocks_ble_and_lan_even_after_chat_eviction() -> Result<()> {
        let db = Db::profile(std::path::Path::new(":memory:"))?;
        db.conn()
            .execute("INSERT INTO chats(id,title) VALUES('dm','DM')", [])?;
        db.ensure_legacy("dm")?;
        db.conn().execute(
            "INSERT INTO crypto_floor(chat,epoch,hash,cutover) VALUES('dm',1,'signed',0)",
            [],
        )?;
        db.conn().execute("DELETE FROM chats WHERE id='dm'", [])?;
        assert!(db.ensure_legacy("dm").is_err());
        assert!(db
            .stage_offline("id", "dm", "u", "text", None, None, "ble_pending")
            .is_err());
        Ok(())
    }
    #[test]
    fn sealed_state_survives_reopen_and_rollback() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.sqlite");
        let db = Db::open(&path)?;
        let addr = DeviceAddress {
            node_id: "n".into(),
            identity_id: "u".into(),
            device_id: "d".into(),
            generation: 1,
        };
        let vault = Vault::unlock(&db, "profile", addr.clone(), b"local passphrase")?;
        vault.write(&db, |s| s.put("test", "id", &123u64))?;
        assert!(vault
            .write(&db, |s| -> Result<()> {
                s.put("test", "id", &456u64)?;
                anyhow::bail!("interrupted")
            })
            .is_err());
        drop(db);
        let db = Db::open(&path)?;
        assert!(Vault::unlock(&db, "profile", addr.clone(), b"wrong").is_err());
        let reopened = Vault::unlock(&db, "profile", addr, b"local passphrase")?;
        assert!(vault.write(&db, |_| Ok(())).is_err());
        assert_eq!(
            reopened.write(&db, |s| s.get::<u64>("test", "id"))?,
            Some(123)
        );
        Ok(())
    }
}
