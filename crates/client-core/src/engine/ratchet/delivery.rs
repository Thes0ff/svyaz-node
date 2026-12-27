use super::super::Engine;
use super::*;
use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine as _};
use messeger_crypto::ratchet::{self as crypto, OlmMessage, Session, SignedContext};
use messeger_shared::ratchet::{EventV1, OlmPart, Payload, RatchetEnvelope, WireEnvelope};
use serde::Deserialize;
use std::collections::HashMap;
use zeroize::Zeroizing;
mod events;
mod group;
mod repair;

#[derive(Serialize, Deserialize)]
pub(super) struct Packet {
    event_id: String,
    epoch: u64,
    class: String,
    packet: String,
}

#[derive(Deserialize)]
struct Page {
    events: Vec<Row>,
    has_more: bool,
}
#[derive(Deserialize)]
struct Row {
    seq: i64,
    #[serde(flatten)]
    packet: Packet,
}

fn context(e: &RatchetEnvelope, to: Option<DeviceAddress>, domain: &str) -> SignedContext {
    SignedContext {
        e2e_version: 3,
        roster_hash: e.roster_hash.clone(),
        to,
        event_id: e.event_id.clone(),
        chat_id: e.chat_id.clone(),
        sender_device: e.sender_device.clone(),
        generation: e.generation,
        epoch: e.epoch,
        suite: e.suite.clone(),
        domain: domain.into(),
        body_sha256: String::new(),
        signature: String::new(),
    }
}

fn peer_id(addr: &DeviceAddress) -> Result<String> {
    Ok(serde_json::to_string(addr)?)
}

#[derive(Serialize, Deserialize)]
struct Chain {
    id: String,
    confirmed: bool,
    created: u64,
}

impl State<'_> {
    fn preferred(&self, peer: &str) -> Result<Option<String>> {
        let chains: Vec<Chain> = self.get("chains", peer)?.unwrap_or_default();
        Ok(chains
            .into_iter()
            .filter(|c| c.confirmed || now().saturating_sub(c.created) < 86_400_000)
            .min_by_key(|c| (!c.confirmed, c.id.clone()))
            .map(|c| c.id))
    }
    fn remember(&self, peer: &str, session: &Session, confirmed: bool) -> Result<()> {
        let mut chains: Vec<Chain> = self.get("chains", peer)?.unwrap_or_default();
        let id = session.session_id();
        if let Some(c) = chains.iter_mut().find(|c| c.id == id) {
            c.confirmed |= confirmed;
        } else {
            ensure!(
                chains.len() < 16,
                crate::i18n::text(
                    "Слишком много сессий: требуется повторная проверка устройства",
                    "Too many sessions: verify the device again"
                )
            );
            chains.push(Chain {
                id: id.clone(),
                confirmed,
                created: now(),
            });
        }
        self.put("chains", peer, &chains)?;
        self.put("olm", &format!("{peer}/{id}"), &session.pickle())
    }
    fn fanout(
        &self,
        p: &Proposal,
        e: &mut RatchetEnvelope,
        domain: &str,
        body: &[u8],
        claims: &HashMap<DeviceAddress, KeyBundle>,
    ) -> Result<()> {
        self.fanout_target(p, e, domain, body, claims, None)
    }
    fn fanout_target(
        &self,
        p: &Proposal,
        e: &mut RatchetEnvelope,
        domain: &str,
        body: &[u8],
        claims: &HashMap<DeviceAddress, KeyBundle>,
        target: Option<&DeviceAddress>,
    ) -> Result<()> {
        let account = self.account()?;
        let pins = self.pins()?;
        let mut parts = Vec::new();
        for (c, _) in &p.roster {
            let to = &c.address;
            if to == self.address || target.is_some_and(|target| target != to) {
                continue;
            }
            let peer = peer_id(to)?;
            let mut session = if let Some(id) = self.preferred(&peer)? {
                Session::from_pickle(self.get("olm", &format!("{peer}/{id}"))?.context(
                    crate::i18n::text(
                        "Сессия утрачена, требуется повторная проверка",
                        "Session lost; verification is required again",
                    ),
                )?)
            } else {
                let bundle = claims.get(to).context(crate::i18n::text(
                    "Нет одноразового ключа, отправка приостановлена",
                    "No one-time key; sending is paused",
                ))?;
                ensure!(bundle.cert == *c, "device changed during claim");
                let root = pins.roots.get(&to.identity_id).context("unpinned device")?;
                self.remove("claim", &peer)?;
                crypto::outbound(&account, root, bundle, now())?
            };
            let signed = crypto::sign_contextual_plaintext(
                &account,
                context(e, Some(to.clone()), domain),
                body,
            )?;
            let (ty, ct) = crypto::olm_encrypt(&mut session, signed.as_slice())?.to_parts();
            parts.push(OlmPart {
                to: to.clone(),
                session_id: session.session_id(),
                message_type: ty.try_into()?,
                ciphertext: B64.encode(ct),
            });
            self.remember(&peer, &session, false)?;
        }
        e.payload = Payload::Olm(parts);
        Ok(())
    }
    fn open_olm(
        &self,
        p: &Proposal,
        e: &RatchetEnvelope,
        parts: &[OlmPart],
        sender: &DeviceCertificate,
        domain: &str,
    ) -> Result<messeger_crypto::SecretVec> {
        self.open_olm_target(p, e, parts, sender, domain, false)
    }
    fn open_olm_target(
        &self,
        p: &Proposal,
        e: &RatchetEnvelope,
        parts: &[OlmPart],
        sender: &DeviceCertificate,
        domain: &str,
        single_target: bool,
    ) -> Result<messeger_crypto::SecretVec> {
        ensure!(
            (if single_target {
                parts.len() == 1
            } else {
                parts.len() + 1 == p.roster.len()
            }) && parts.iter().all(|part| part.to != sender.address
                && p.roster.iter().any(|(c, _)| c.address == part.to)),
            "partial fanout"
        );
        let part = parts
            .iter()
            .find(|part| part.to == *self.address)
            .context("not addressed to this device")?;
        let peer = peer_id(&sender.address)?;
        let msg = OlmMessage::from_parts(part.message_type.into(), &B64.decode(&part.ciphertext)?)?;
        let (session, plain) =
            if let Some(pickle) = self.get("olm", &format!("{peer}/{}", part.session_id))? {
                let mut session = Session::from_pickle(pickle);
                let body = crypto::olm_decrypt(&mut session, &msg)?;
                (session, body)
            } else {
                let mut account = self.account()?;
                let pins = self.pins()?;
                let root = pins
                    .roots
                    .get(&sender.address.identity_id)
                    .context("unknown sender")?;
                let bundle = KeyBundle {
                    cert: sender.clone(),
                    keys: vec![],
                };
                let result = crypto::inbound(&mut account, root, &bundle, &msg, now())?;
                self.put("account", "self", &account.pickle())?;
                result
            };
        ensure!(session.session_id() == part.session_id, "wrong session");
        let body = crypto::verify_contextual_plaintext(
            &sender.ed25519,
            &context(e, Some(self.address.clone()), domain),
            plain.as_slice(),
        )?;
        self.remember(&peer, &session, true)?;
        Ok(body)
    }
    fn enqueue(&self, e: &RatchetEnvelope, class: &str) -> Result<()> {
        let packet = serde_json::to_string(e)?;
        ensure!(
            e.valid() && packet.len() <= messeger_shared::ratchet::MAX_PACKET,
            "invalid or oversized packet"
        );
        let bytes = serde_json::to_vec(&Packet {
            event_id: e.event_id.clone(),
            epoch: e.epoch,
            class: class.into(),
            packet,
        })?;
        self.tx.execute(
            "INSERT INTO crypto_outbox(scope,chat,event_id,epoch,packet) VALUES(?,?,?,?,?)",
            params![self.scope, e.chat_id, e.event_id, e.epoch as i64, bytes],
        )?;
        Ok(())
    }
    fn envelope(&self, p: &Proposal) -> RatchetEnvelope {
        RatchetEnvelope {
            e2e_version: 3,
            suite: "olm1".into(),
            event_id: Uuid::new_v4().to_string(),
            chat_id: p.chat_id.clone(),
            sender_device: self.address.device_id.clone(),
            generation: self.address.generation,
            epoch: p.epoch,
            roster_hash: p.hash(),
            payload: Payload::Olm(vec![]),
        }
    }
    pub(super) fn receive(&self, chat: &str, seq: i64, packet: &Packet) -> Result<()> {
        let Ok(WireEnvelope::Ratchet(e)) = WireEnvelope::parse(&packet.packet) else {
            anyhow::bail!(
                "{}",
                crate::i18n::text("некорректный пакет", "Invalid packet")
            )
        };
        ensure!(
            e.chat_id == chat && e.event_id == packet.event_id && e.epoch == packet.epoch,
            "outer event mismatch"
        );
        let p: Proposal = self
            .get("epoch", &serde_json::to_string(&(chat, e.epoch))?)?
            .context("missing commit")?;
        ensure!(
            p.hash() == e.roster_hash && seq > p.cutover as i64,
            "invalid event epoch"
        );
        if let Some(next) =
            self.get::<Proposal>("epoch", &serde_json::to_string(&(chat, e.epoch + 1))?)?
        {
            ensure!(seq <= next.cutover as i64, "event beyond epoch boundary");
        }
        let (sender, _) = p
            .roster
            .iter()
            .find(|(c, _)| {
                c.address.device_id == e.sender_device && c.address.generation == e.generation
            })
            .context("untrusted sender")?;
        if &sender.address == self.address {
            let local: Vec<u8> = self.tx.query_row(
                "SELECT packet FROM crypto_outbox WHERE scope=? AND event_id=?",
                params![self.scope, e.event_id],
                |r| r.get(0),
            )?;
            ensure!(local == serde_json::to_vec(packet)?, "own echo mismatch");
        } else {
            let body = match (&e.payload, packet.class.as_str()) {
                (Payload::Olm(parts), "key-control") => {
                    self.control(&p, &e, parts, sender)?;
                    None
                }
                (Payload::Olm(parts), "room-key") => {
                    let key = self.open_olm(&p, &e, parts, sender, "room-key")?;
                    self.import_room(&e, sender, &key)?;
                    None
                }
                (Payload::Olm(parts), _) => {
                    ensure!(!self.group_chat(chat)?, "unexpected Olm event");
                    Some(self.open_olm(&p, &e, parts, sender, "chat")?)
                }
                (
                    Payload::Megolm {
                        session_id,
                        ciphertext,
                    },
                    _,
                ) => {
                    ensure!(self.group_chat(chat)?, "unexpected group event");
                    Some(self.open_room(&e, sender, session_id, ciphertext, false)?)
                }
            };
            if let Some(body) = body {
                let event: EventV1 = serde_json::from_slice(body.as_slice())?;
                ensure!(
                    self.event_class(chat, &event)? == packet.class,
                    "event class mismatch"
                );
                self.apply(&e, &sender.address, &event)?;
            }
        }
        self.tx.execute(
            "UPDATE crypto_inbox SET status='done' WHERE scope=? AND event_id=?",
            params![self.scope, e.event_id],
        )?;
        let last = self.get::<i64>("processed", chat)?.unwrap_or_default();
        self.put("processed", chat, &seq.max(last))
    }
}

impl Vault {
    /// Return the confirmed call roster and commit head without exposing vault state.
    pub fn call_init(&self, engine: &Engine, chat: &str) -> Result<serde_json::Value> {
        let db = engine.db();
        self.write(&db, |s| {
            let p = s.current(chat)?;
            let head = s.get::<(Proposal, String)>("commit", chat)?.context("missing commit")?.1;
            let members: Vec<_> = p.roster.iter().map(|(cert, _)| {
                serde_json::json!({"device": cert.address.device_id, "generation": cert.address.generation})
            }).collect();
            Ok(serde_json::json!({"device": self.address.device_id, "head": head, "members": members}))
        })
    }

    fn call_current(&self, engine: &Engine, chat: &str, head: &str) -> Result<Proposal> {
        let db = engine.db();
        self.write(&db, |s| {
            let p = s.current(chat)?;
            let current = s
                .get::<(Proposal, String)>("commit", chat)?
                .context("missing commit")?
                .1;
            ensure!(current == head, "call roster changed");
            Ok(p)
        })
    }

    pub async fn call_exchange(
        &self,
        engine: &Engine,
        chat: &str,
        head: &str,
        request: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.call_current(engine, chat, head)?;
        let req = engine
            .http
            .post(engine.url(&format!("/api/chats/{chat}/crypto-call")))
            .json(&request);
        let response = engine.authed(req)?.send().await?;
        let reply = directory::require_success::<serde_json::Value>(response).await?;
        self.call_current(engine, chat, head)?;
        Ok(reply)
    }

    pub async fn call_seal(
        &self,
        engine: &Engine,
        chat: &str,
        head: &str,
        target: &str,
        event: serde_json::Value,
    ) -> Result<String> {
        let p = self.call_current(engine, chat, head)?;
        let address = p
            .roster
            .iter()
            .find(|(cert, _)| cert.address.device_id == target)
            .map(|(cert, _)| cert.address.clone())
            .context("untrusted call target")?;
        ensure!(address != self.address, "cannot seal call event to self");
        let claims = self.claim_for(engine, chat, Some(&address)).await?;
        let body = Zeroizing::new(serde_json::to_vec(&event)?);
        self.write(&engine.db(), |s| {
            let current = s.current(chat)?;
            ensure!(current.epoch == p.epoch && current.hash() == p.hash(), "call roster changed");
            let mut envelope = s.envelope(&current);
            s.fanout_target(&current, &mut envelope, "call-key", &body, &claims, Some(&address))?;
            ensure!(matches!(&envelope.payload, Payload::Olm(parts) if parts.len() == 1 && parts[0].to == address), "invalid call fanout");
            ensure!(envelope.valid(), "{}", crate::i18n::text("некорректный пакет звонка", "Invalid call packet"));
            Ok(serde_json::to_string(&envelope)?)
        })
    }

    pub fn call_open(
        &self,
        engine: &Engine,
        chat: &str,
        head: &str,
        packet: &str,
    ) -> Result<serde_json::Value> {
        let db = engine.db();
        self.write(&db, |s| {
            let p = s.current(chat)?;
            let current = s
                .get::<(Proposal, String)>("commit", chat)?
                .context("missing commit")?
                .1;
            ensure!(current == head, "call roster changed");
            let envelope: RatchetEnvelope = serde_json::from_str(packet)?;
            ensure!(
                envelope.valid()
                    && envelope.chat_id == chat
                    && envelope.epoch == p.epoch
                    && envelope.roster_hash == p.hash(),
                crate::i18n::text("некорректный пакет звонка", "Invalid call packet")
            );
            let sender = p
                .roster
                .iter()
                .find(|(cert, _)| {
                    cert.address.device_id == envelope.sender_device
                        && cert.address.generation == envelope.generation
                })
                .map(|(cert, _)| cert)
                .context("untrusted call sender")?;
            let Payload::Olm(parts) = &envelope.payload else {
                anyhow::bail!(
                    "{}",
                    crate::i18n::text("некорректный пакет звонка", "Invalid call packet")
                )
            };
            let plain = s.open_olm_target(&p, &envelope, parts, sender, "call-key", true)?;
            Ok(serde_json::from_slice(plain.as_slice())?)
        })
    }

    pub async fn publish(&self, engine: &Engine) -> Result<DeviceCertificate> {
        let (base, token, h) = engine.session_parts()?;
        let key = engine.verified_key().await?;
        let caps =
            directory::fetch_capabilities(&engine.http, &base, &self.address.node_id, &key).await?;
        self.remember_node(&h.db, &key, &caps)?;
        ensure!(
            caps.supports_ratchet(false),
            "{}",
            crate::i18n::text(
                "Узел не поддерживает E2EE v3",
                "Node does not support E2EE v3"
            )
        );
        let root = engine.identity_root();
        ensure!(
            engine.device_id() == self.address.device_id
                && root.identity_id() == self.address.identity_id,
            "wrong device"
        );
        directory::publish_account(self, &h.db, &engine.http, &base, &token, &root, now()).await?;
        self.write(&h.db, |s| {
            s.get("directory", "local-certificate")?
                .context("missing certificate")
        })
    }
    async fn claims(
        &self,
        engine: &Engine,
        chat: &str,
    ) -> Result<HashMap<DeviceAddress, KeyBundle>> {
        self.claim_for(engine, chat, None).await
    }
    async fn claim_for(
        &self,
        engine: &Engine,
        chat: &str,
        target: Option<&DeviceAddress>,
    ) -> Result<HashMap<DeviceAddress, KeyBundle>> {
        let (base, token, h) = engine.session_parts()?;
        let missing = self.write(&h.db, |s| {
            let p = s.current(chat)?;
            let pins = s.pins()?;
            let mut missing = Vec::new();
            for (c, _) in p.roster {
                let addr = &c.address;
                if addr == s.address || target.is_some_and(|t| t != addr) {
                    continue;
                }
                let peer = peer_id(addr)?;
                if s.preferred(&peer)?.is_none() {
                    let request: String = s
                        .get("claim", &peer)?
                        .unwrap_or_else(|| Uuid::new_v4().to_string());
                    s.put("claim", &peer, &request)?;
                    let root = pins
                        .roots
                        .get(&addr.identity_id)
                        .context("missing pin")?
                        .clone();
                    missing.push((root, c, request));
                }
            }
            Ok(missing)
        })?;
        let mut claims = HashMap::new();
        for (root, cert, request) in missing {
            let key = directory::claim_one_time_key(
                &engine.http,
                &base,
                &token,
                &root,
                cert.clone(),
                &request,
                chat,
            )
            .await?;
            claims.insert(
                cert.address.clone(),
                KeyBundle {
                    cert,
                    keys: vec![key],
                },
            );
        }
        Ok(claims)
    }
    pub async fn queue(&self, engine: &Engine, chat: &str, event: &EventV1) -> Result<String> {
        self.refresh_chain(engine, chat).await?;
        if event.kind == "read" {
            ensure!(
                engine.require_me()?.read_receipts_enabled,
                crate::i18n::text("Отчёты о прочтении отключены", "Read receipts are disabled")
            );
        }
        let group = self.write(&engine.db(), |s| s.group_chat(chat))?;
        let claims = if group {
            self.distribute(engine, chat, false).await?;
            HashMap::new()
        } else {
            self.claims(engine, chat).await?
        };
        let body = Zeroizing::new(serde_json::to_vec(event)?);
        self.write(&engine.db(), |s| {
            let p = s.current(chat)?;
            let mut e = s.envelope(&p);
            ensure!(group == s.group_chat(chat)?, "chat changed");
            let class = s.event_class(chat, event)?;
            if group {
                s.seal_room(&mut e, &body, false)?;
            } else {
                s.fanout(&p, &mut e, "chat", &body, &claims)?;
            }
            s.enqueue(&e, class)?;
            s.apply(&e, s.address, event)?;
            Ok(e.event_id)
        })
    }
    pub fn event(&self, db: &Db, id: &str) -> Result<Option<EventV1>> {
        self.write(db, |s| s.get("event", id))
    }
    pub fn pending(&self, db: &Db, chat: &str) -> Result<Vec<Vec<u8>>> {
        self.write(db,|s|{
            let p=s.current(chat)?;
            let mut stmt=s.tx.prepare("SELECT packet FROM crypto_outbox WHERE scope=? AND chat=? AND epoch=? AND status='pending' ORDER BY rowid LIMIT 100")?;
            let rows=stmt.query_map(params![s.scope,chat,p.epoch as i64],|r|r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
    pub async fn flush(&self, engine: &Engine, chat: &str) -> Result<()> {
        self.refresh_chain(engine, chat).await?;
        let (base, token, h) = engine.session_parts()?;
        loop {
            let batch = self.pending(&h.db, chat)?;
            let full = batch.len() == 100;
            for bytes in batch {
                let packet: Packet = serde_json::from_slice(&bytes)?;
                let response = engine
                    .http
                    .post(format!("{base}/api/chats/{chat}/crypto-events"))
                    .bearer_auth(&token)
                    .header("content-type", "application/json")
                    .body(bytes)
                    .send()
                    .await?;
                let ack: serde_json::Value = directory::require_success(response).await?;
                ensure!(
                    ack["event_id"] == packet.event_id
                        && ack["seq"].as_i64().is_some_and(|x| x > 0),
                    "invalid ACK"
                );
                self.write(&h.db,|s|{
                s.tx.execute("UPDATE crypto_outbox SET status='sent' WHERE scope=? AND event_id=? AND status='pending'",params![s.scope,packet.event_id])?;
                if packet.class=="room-key" {s.confirm_room(chat,&packet)?;}
                Ok(())
            })?;
            }
            if !full {
                return Ok(());
            }
        }
    }
    pub async fn sync(&self, engine: &Engine, chat: &str) -> Result<()> {
        self.refresh_chain(engine, chat).await?;
        let (base, token, h) = engine.session_parts()?;
        loop {
            let after = self.write(&h.db, |s| {
                Ok(s.get::<i64>("downloaded", chat)?.unwrap_or_default())
            })?;
            let resp = engine
                .http
                .get(format!(
                    "{base}/api/chats/{chat}/crypto-events?after_seq={after}&limit=32"
                ))
                .bearer_auth(&token)
                .send()
                .await?;
            let page: Page = directory::require_success(resp).await?;
            ensure!(!page.has_more || !page.events.is_empty(), "empty page");
            self.write(&h.db,|s|{
                let mut last=after;
                for row in &page.events {
                    ensure!(row.seq>last,"invalid cursor");
                    last=row.seq;
                    let bytes=serde_json::to_vec(&row.packet)?;
                    let updated=s.tx.execute("INSERT INTO crypto_inbox(scope,chat,event_id,seq,packet) VALUES(?,?,?,?,?) ON CONFLICT(scope,event_id) DO UPDATE SET packet=excluded.packet WHERE packet=excluded.packet AND seq=excluded.seq AND chat=excluded.chat",params![s.scope,chat,row.packet.event_id,row.seq,bytes])?;
                    ensure!(updated==1,"event ID collision");
                }
                let cursor=s.get::<i64>("downloaded",chat)?.unwrap_or_default();
                s.put("downloaded",chat,&last.max(cursor))
            })?;
            if !page.has_more {
                break;
            }
        }
        let mut result = self.retry_inbox(&h.db, chat);
        if result.is_err() {
            result = self.retry_inbox(&h.db, chat);
        }
        if result.is_err() {
            self.request_missing(engine, chat).await?;
        }
        if self.write(&h.db,|s|Ok(s.tx.query_row("SELECT EXISTS(SELECT 1 FROM crypto_outbox WHERE scope=? AND chat=? AND status='pending' AND json_extract(CAST(packet AS TEXT),'$.class')='key-control')",params![s.scope,chat],|r|r.get::<_,bool>(0))?))? { self.flush(engine,chat).await?; }
        result
    }
    pub(super) fn retry_inbox(&self, db: &Db, chat: &str) -> Result<()> {
        let mut error = None;
        let mut after = 0;
        loop {
            let rows=self.write(db,|s|{
            let mut stmt=s.tx.prepare("SELECT seq,packet FROM crypto_inbox WHERE scope=? AND chat=? AND status='pending' AND seq>? ORDER BY seq LIMIT 32")?;
            let rows=stmt.query_map(params![s.scope,chat,after],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
            if rows.is_empty() {
                break;
            }
            for (seq, bytes) in rows {
                after = seq;
                if let Err(e) = self.write(db, |s| {
                    let pending: bool = s.tx.query_row(
                    "SELECT status='pending' FROM crypto_inbox WHERE scope=? AND chat=? AND seq=?",
                    params![s.scope, chat, seq],
                    |r| r.get(0),
                )?;
                    if pending {
                        s.receive(chat, seq, &serde_json::from_slice(&bytes)?)?;
                    }
                    Ok(())
                }) {
                    error = Some(e);
                }
            }
        }
        if let Some(e) = error {
            return Err(e.context(crate::i18n::text(
                "Не удалось открыть пакет E2EE, сохранён для повтора",
                "Could not open E2EE packet; saved for retry",
            )));
        }
        Ok(())
    }
}
