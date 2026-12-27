use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use messeger_shared::ratchet::{commit, E2eeCapabilities};
use serde::Deserialize;
use std::collections::HashSet;
use vodozemac::{Ed25519PublicKey, Ed25519Signature};

#[derive(Clone, Serialize, Deserialize)]
pub struct Proposal {
    pub chat_id: String,
    pub epoch: u64,
    pub cutover: u64,
    pub previous_commit_hash: Option<String>,
    pub roster: Vec<(DeviceCertificate, String)>,
}

#[derive(Serialize, Deserialize)]
pub struct Approval {
    #[serde(flatten)]
    address: DeviceAddress,
    signature: String,
}

impl Proposal {
    pub fn new(
        chat: &str,
        epoch: u64,
        cutover: u64,
        previous_commit_hash: Option<String>,
        roster: Vec<(DeviceCertificate, String)>,
    ) -> Self {
        Self {
            chat_id: chat.into(),
            epoch,
            cutover,
            previous_commit_hash,
            roster,
        }
    }
    pub fn hash(&self) -> String {
        commit::roster_hash(&self.roster)
    }
    fn bytes(&self) -> Vec<u8> {
        commit::signing_payload(
            &self.chat_id,
            &self.hash(),
            self.previous_commit_hash.as_deref().unwrap_or(""),
            self.epoch,
            self.cutover,
        )
    }
    fn verify(&self, approvals: &[Approval]) -> Result<String> {
        let mut seen = HashSet::new();
        let bytes = self.bytes();
        ensure!(
            approvals.len() == self.roster.len(),
            crate::i18n::text(
                "Не все устройства подтвердили переход",
                "Not all devices confirmed the transition"
            )
        );
        for a in approvals {
            ensure!(seen.insert(&a.address), "duplicate approval");
            let (cert, _) = self
                .roster
                .iter()
                .find(|(c, _)| c.address == a.address)
                .context("unexpected approval")?;
            Ed25519PublicKey::from_base64(&cert.ed25519)?
                .verify(&bytes, &Ed25519Signature::from_base64(&a.signature)?)?;
        }
        Ok(serde_json::to_string(
            &serde_json::json!({"v":1,"chat_id":self.chat_id,"epoch":self.epoch,"cutover":self.cutover,"roster_hash":self.hash(),"previous_commit_hash":self.previous_commit_hash,"approvals":approvals}),
        )?)
    }
}

impl State<'_> {
    pub(super) fn pins(&self) -> Result<directory::DirectoryPins> {
        Ok(self.get("directory", "tofu")?.unwrap_or_default())
    }
    fn supports(&self, roster: &[(DeviceCertificate, String)]) -> Result<bool> {
        let mut nodes = HashSet::new();
        let pins = self.pins()?;
        for (c, _) in roster {
            if c.expires_at <= now()
                || !["prekeys1", "ratchet3"]
                    .iter()
                    .all(|flag| c.capabilities.iter().any(|x| x == flag))
            {
                return Ok(false);
            }
            ensure!(
                pins.devices.values().any(|d| d.certificate == *c)
                    && !pins.revoked.contains(&c.address),
                crate::i18n::text(
                    "Устройство не подтверждено или отозвано",
                    "Device is unverified or revoked"
                )
            );
            ensure!(
                c.expires_at > now(),
                "{}",
                crate::i18n::text(
                    "Сертификат устройства истёк",
                    "Device certificate has expired"
                )
            );
            nodes.insert(&c.address.node_id);
        }
        let federated = nodes.len() > 1;
        for node in nodes {
            let (key, caps): (String, E2eeCapabilities) =
                self.get("caps", node)?.context(crate::i18n::text(
                    "Нет подписанных возможностей узла",
                    "Signed node capabilities are missing",
                ))?;
            directory::verify_capabilities(&key, node, &caps, now())?;
            if !caps.supports_ratchet(federated) {
                return Ok(false);
            }
        }
        Ok(!roster.is_empty())
    }
    fn check(&self, p: &Proposal) -> Result<()> {
        ensure!(
            (2..=256).contains(&p.roster.len())
                && p.epoch > 0
                && p.epoch <= i64::MAX as u64
                && p.cutover <= i64::MAX as u64,
            "invalid transition"
        );
        let mut devices = HashSet::new();
        ensure!(
            p.roster
                .iter()
                .all(|(c, _)| devices.insert(&c.address.device_id)),
            "ambiguous device"
        );
        let account = self.account()?;
        ensure!(
            p.roster.iter().any(|(c, _)| c.address == *self.address
                && c.ed25519 == account.ed25519_key().to_base64()
                && c.curve25519 == account.curve25519_key().to_base64()),
            "missing own device"
        );
        ensure!(
            self.supports(&p.roster)?,
            crate::i18n::text(
                "Нужна поддержка E2EE v3 всеми устройствами и узлами",
                "All devices and nodes must support E2EE v3"
            )
        );
        let prior: Option<(i64, String, i64)> = self
            .tx
            .query_row(
                "SELECT epoch,hash,cutover FROM crypto_floor WHERE chat=?",
                [&p.chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        ensure!(
            prior.as_ref().map(|x| &x.1) == p.previous_commit_hash.as_ref()
                && prior
                    .is_none_or(|(e, _, cursor)| p.epoch > e as u64 && p.cutover >= cursor as u64),
            crate::i18n::text(
                "Цепочка переходов E2EE изменилась",
                "E2EE transition chain has changed"
            )
        );
        let pending:bool=self.tx.query_row("SELECT EXISTS(SELECT 1 FROM messages m WHERE m.chat_id=?1 AND (EXISTS (SELECT 1 FROM lan_outbox l WHERE l.message_id=m.id) OR EXISTS(SELECT 1 FROM outbox o WHERE o.id=m.id)) UNION ALL SELECT 1 FROM pending_uploads WHERE chat_id=?1)",[&p.chat_id],|r|r.get(0))?;
        ensure!(
            !pending,
            "{}",
            crate::i18n::text(
                "Дождитесь отправки старой очереди",
                "Wait for the old queue to be sent"
            )
        );
        Ok(())
    }
    pub(super) fn current(&self, chat: &str) -> Result<Proposal> {
        let (p, hash): (Proposal, String) =
            self.get("commit", chat)?.context(crate::i18n::text(
                "Нет подтверждённого перехода E2EE v3",
                "No confirmed E2EE v3 transition",
            ))?;
        let valid: bool = self.tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM crypto_floor WHERE chat=? AND epoch=? AND hash=?)",
            params![chat, p.epoch as i64, hash],
            |r| r.get(0),
        )?;
        ensure!(
            valid && self.supports(&p.roster)?,
            crate::i18n::text(
                "Отправка остановлена: требуется повторная проверка E2EE v3",
                "Sending stopped: E2EE v3 verification is required again"
            )
        );
        Ok(p)
    }
}

impl Vault {
    pub async fn discover(&self, engine: &super::super::Engine) -> Result<Vec<String>> {
        let (base, token, h) = engine.session_parts()?;
        let res = engine
            .http
            .get(format!("{base}/api/e2ee/heads"))
            .bearer_auth(token)
            .send()
            .await?;
        let heads: std::collections::BTreeMap<String, String> =
            directory::require_success(res).await?;
        self.write(&h.db, |s| {
            for chat in heads.keys() {
                s.tx.execute("UPDATE chats SET crypto_mode='ratchet3' WHERE id=?", [chat])?;
            }
            let mut chats: HashSet<_> = heads.into_keys().collect();
            let mut stmt = s.tx.prepare("SELECT chat FROM crypto_floor")?;
            for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
                chats.insert(id?);
            }
            Ok(chats.into_iter().collect())
        })
    }

    pub async fn refresh_chain(&self, engine: &super::super::Engine, chat: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct Page {
            head: String,
            links: Vec<Link>,
        }
        #[derive(Deserialize)]
        struct Link {
            blob: String,
            roster: Option<String>,
        }
        let (base, token, h) = engine.session_parts()?;
        let (mut after, mut hash) = self.write(&h.db, |s| {
            let floor: Option<(i64, String)> =
                s.tx.query_row(
                    "SELECT epoch,hash FROM crypto_floor WHERE chat=?",
                    [chat],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let installed = s.get::<(Proposal, String)>("commit", chat)?;
            if s.load("pending-commit", chat)?.is_some() {
                return Ok((floor.context("missing floor")?.0 - 1, None));
            }
            Ok(match floor {
                Some((epoch, key)) => (epoch, installed.filter(|(_, k)| k == &key).map(|(_, k)| k)),
                None => (0, None),
            })
        })?;
        let mut pages = Vec::new();
        let mut expected = None;
        for _ in 0..64 {
            let res = engine
                .http
                .get(format!(
                    "{base}/api/chats/{chat}/crypto-commit?after={after}"
                ))
                .bearer_auth(&token)
                .send()
                .await?;
            let page: Page = directory::require_success(res).await?;
            ensure!(
                expected.get_or_insert(page.head.clone()) == &page.head && page.links.len() <= 16,
                "inconsistent head"
            );
            let full = page.links.len() == 16;
            for link in page.links {
                let roster: Vec<(DeviceCertificate, String)> =
                    serde_json::from_str(&link.roster.context("missing roster")?)?;
                let (t, key) =
                    messeger_crypto::ratchet::verify_transition(chat, &link.blob, &roster)
                        .context("invalid signatures")?;
                ensure!(t.epoch as i64 > after, "unordered chain");
                after = t.epoch as i64;
                hash = Some(key.clone());
                pages.push((
                    Proposal::new(chat, t.epoch, t.cutover, t.previous_commit_hash, roster),
                    key,
                    link.blob,
                ));
            }
            if hash.as_ref() == Some(&page.head) {
                break;
            }
            ensure!(full, "incomplete chain");
        }
        ensure!(hash.is_some() && hash == expected, "missing head");
        self.write(&h.db,|s|{
            for (p,key,blob) in pages {
                if let Some(pending)=s.get::<String>("pending-commit",chat)? {
                    ensure!(pending==blob && s.supports(&p.roster)?,"pending commit mismatch");
                    s.remove("pending-commit",chat)?;
                }else {
                    s.check(&p)?;
                    s.tx.execute("INSERT OR REPLACE INTO crypto_floor VALUES(?,?,?,?)",params![chat,p.epoch as i64,key,p.cutover as i64])?;
                }
                s.tx.execute("UPDATE chats SET crypto_mode='ratchet3',crypto_commit_hash=?,crypto_cutover=? WHERE id=?",params![key,p.cutover as i64,chat])?;
                s.tx.execute("UPDATE crypto_outbox SET status='quarantined' WHERE chat=? AND epoch<>? AND status='pending'",params![chat,p.epoch as i64])?;
                s.put("epoch",&serde_json::to_string(&(chat,p.epoch))?,&p)?;
                s.put("commit",chat,&(p,key))?;
            }
            let (_,key):(Proposal,String)=s.get("commit",chat)?.context("missing commit")?;
            ensure!(Some(key)==hash,"stale head");
            s.current(chat)?;
            Ok(())
        })
    }
    /// Fetch the original peer document through the authenticated home relay.
    /// `key` must come from the trusted peer registry or an explicit TOFU decision.
    pub async fn refresh_peer(
        &self,
        engine: &super::super::Engine,
        node: &str,
        key: &str,
    ) -> Result<()> {
        let (base, token, h) = engine.session_parts()?;
        ensure!(
            node.bytes().all(|b| b.is_ascii_alphanumeric()),
            "invalid node"
        );
        let response = engine
            .http
            .get(format!("{base}/api/e2ee/capabilities/{node}"))
            .bearer_auth(token)
            .send()
            .await?;
        let caps: E2eeCapabilities = directory::require_success(response).await?;
        ensure!(caps.node_id == node, "peer mismatch");
        self.remember_node(&h.db, key, &caps)
    }
    /// Explicit out-of-band checkpoint for a newly invited device. The owner
    /// supplies this hash over a previously verified channel. No historic keys.
    pub fn trust_join_checkpoint(
        &self,
        db: &Db,
        chat: &str,
        epoch: u64,
        hash: &str,
        cutover: u64,
    ) -> Result<()> {
        ensure!(
            epoch > 0
                && epoch <= i64::MAX as u64
                && cutover <= i64::MAX as u64
                && URL_SAFE_NO_PAD.decode(hash)?.len() == 32,
            "invalid checkpoint"
        );
        self.write(db, |s| {
            s.tx.execute(
                "INSERT INTO crypto_floor(chat,epoch,hash,cutover) VALUES(?,?,?,?)",
                params![chat, epoch as i64, hash, cutover as i64],
            )?;
            s.put("downloaded", chat, &cutover)
        })
    }
    pub fn remember_node(&self, db: &Db, pinned_key: &str, caps: &E2eeCapabilities) -> Result<()> {
        directory::verify_capabilities(pinned_key, &caps.node_id, caps, now())?;
        self.write(db, |s| {
            if let Some((old, seen)) = s.get::<(String, E2eeCapabilities)>("caps", &caps.node_id)? {
                ensure!(
                    old == pinned_key && caps.issued_at >= seen.issued_at,
                    crate::i18n::text(
                        "Смена ключа или откат возможностей узла",
                        "Node key changed or capabilities were downgraded"
                    )
                );
            }
            s.put("caps", &caps.node_id, &(pinned_key, caps))
        })
    }
    pub fn supported(
        &self,
        db: &Db,
        chat: &str,
        roster: &[(DeviceCertificate, String)],
    ) -> Result<bool> {
        let ok = self.write(db, |s| s.supports(roster))?;
        if !ok {
            db.ensure_legacy(chat)?;
        }
        Ok(ok)
    }
    pub fn approve(&self, db: &Db, p: &Proposal) -> Result<Approval> {
        self.write(db, |s| {
            s.check(p)?;
            let id = serde_json::to_string(&(&p.chat_id, p.epoch))?;
            let bytes = p.bytes();
            if let Some(prior) = s.get::<Vec<u8>>("approval", &id)? {
                ensure!(prior == bytes, "conflicting transition");
            }
            s.put("approval", &id, &bytes)?;
            Ok(Approval {
                address: self.address.clone(),
                signature: s.account()?.sign(bytes).to_base64(),
            })
        })
    }
    /// Verify all signatures before posting. Pin the floor before HTTP so a lost
    /// response cannot accidentally re-enable legacy delivery on this device.
    pub async fn commit(
        &self,
        engine: &super::super::Engine,
        p: &Proposal,
        approvals: &[Approval],
    ) -> Result<String> {
        let (base, token, h) = engine.session_parts()?;
        let blob = p.verify(approvals)?;
        let hash = URL_SAFE_NO_PAD.encode(blake3::hash(blob.as_bytes()).as_bytes());
        let chat = &p.chat_id;
        self.write(&h.db,|s|{
            let same:bool=s.tx.query_row("SELECT EXISTS(SELECT 1 FROM crypto_floor WHERE chat=? AND hash=?)",params![chat,hash],|r|r.get(0))?;
            if !same {
                s.check(p)?;
                s.tx.execute("INSERT OR REPLACE INTO crypto_floor VALUES(?,?,?,?)",params![chat,p.epoch as i64,hash,p.cutover as i64])?;
                s.tx.execute("UPDATE chats SET crypto_mode='ratchet3',crypto_commit_hash=?,crypto_cutover=? WHERE id=?",params![hash,p.cutover as i64,chat])?;
                s.tx.execute("UPDATE crypto_outbox SET status='quarantined' WHERE chat=? AND epoch<>? AND status='pending'",params![chat,p.epoch as i64])?;
            }
            s.put("pending-commit",chat,&blob)
        })?;
        let response = engine
            .http
            .post(format!("{base}/api/chats/{chat}/crypto-commit"))
            .bearer_auth(token)
            .json(&serde_json::json!({"epoch":p.epoch,"cutover":p.cutover,"commit_blob":blob}))
            .send()
            .await?;
        let ack: serde_json::Value = directory::require_success(response).await?;
        ensure!(
            ack["commit_hash"] == hash && ack["mode"] == "ratchet3" && ack["epoch"] == p.epoch,
            "commit not confirmed"
        );
        self.write(&h.db, |s| {
            ensure!(
                s.get::<String>("pending-commit", chat)?.as_ref() == Some(&blob),
                "superseded commit"
            );
            s.put("commit", chat, &(p, &hash))?;
            s.put("epoch", &serde_json::to_string(&(chat, p.epoch))?, p)?;
            s.remove("pending-commit", chat)
        })?;
        Ok(hash)
    }
}
