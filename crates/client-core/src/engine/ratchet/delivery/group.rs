use super::*;
use crypto::SendingGroup;
use messeger_crypto::SecretVec;
use vodozemac::megolm::{InboundGroupSession, MegolmMessage};

pub(super) fn slot(chat: &str, typing: bool) -> String {
    format!("{typing}/{chat}")
}

impl State<'_> {
    pub(super) fn group_chat(&self, chat: &str) -> Result<bool> {
        let kind: String = self.tx.query_row(
            "SELECT kind FROM chats WHERE id=? AND is_official=0",
            [chat],
            |r| r.get(0),
        )?;
        ensure!(
            matches!(kind.as_str(), "direct" | "group"),
            "unsupported chat"
        );
        Ok(kind == "group")
    }
    fn room(&self, chat: &str) -> Result<Option<SendingGroup>> {
        self.load("sending-group", chat)?
            .map(|(ctx, raw)| Ok(SendingGroup::open(self.key, &ctx, &raw)?))
            .transpose()
    }
    fn save_room(&self, chat: &str, room: &SendingGroup) -> Result<()> {
        self.save("sending-group", chat, |ctx| Ok(room.seal(self.key, ctx)?))
    }
    pub(super) fn confirm_room(&self, chat: &str, packet: &Packet) -> Result<()> {
        for typing in [true, false] {
            let chat = &slot(chat, typing);
            if let Some((id, sid)) = self.get::<(String, String)>("distribution", chat)? {
                if id == packet.event_id {
                    let mut room = self.room(chat)?.context("missing sending group")?;
                    ensure!(
                        room.confirm_distribution(packet.epoch, &sid),
                        "stale distribution ACK"
                    );
                    self.save_room(chat, &room)?;
                    self.remove("distribution", chat)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn seal_room(
        &self,
        e: &mut RatchetEnvelope,
        body: &[u8],
        typing: bool,
    ) -> Result<()> {
        let slot = slot(&e.chat_id, typing);
        let mut room = self.room(&slot)?.context("missing sending group")?;
        e.suite = "megolm1".into();
        let plain =
            crypto::sign_contextual_plaintext(&self.account()?, context(e, None, "chat"), body)?;
        let msg = room.encrypt(e.epoch, now(), plain.as_slice())?;
        e.payload = Payload::Megolm {
            session_id: room.session_id(),
            ciphertext: msg.to_base64(),
        };
        self.save_room(&slot, &room)
    }
    pub(super) fn import_room(
        &self,
        e: &RatchetEnvelope,
        sender: &DeviceCertificate,
        key: &SecretVec,
    ) -> Result<()> {
        let (tag, bytes) = key
            .as_slice()
            .split_first()
            .context("missing room purpose")?;
        ensure!(*tag <= 1, "invalid room purpose");
        let room = crypto::import_group(&SecretVec::new(bytes.to_vec()))?;
        ensure!(room.first_known_index() == 0, "unexpected starting index");
        let id = serde_json::to_string(&(
            slot(&e.chat_id, *tag == 1),
            e.epoch,
            &sender.address,
            room.session_id(),
        ))?;
        ensure!(
            self.load("receiving-group", &id)?.is_none(),
            "duplicate group key"
        );
        self.put("receiving-group", &id, &room.pickle())
    }
    pub(super) fn open_room(
        &self,
        e: &RatchetEnvelope,
        sender: &DeviceCertificate,
        sid: &str,
        ct: &str,
        typing: bool,
    ) -> Result<SecretVec> {
        let id = serde_json::to_string(&(slot(&e.chat_id, typing), e.epoch, &sender.address, sid))?;
        let mut room =
            InboundGroupSession::from_pickle(self.get("receiving-group", &id)?.context(
                crate::i18n::text("Ожидание ключа группы", "Waiting for group key"),
            )?);
        let msg = MegolmMessage::from_base64(ct)?;
        ensure!(msg.message_index() < 100, "Megolm limit exceeded");
        let plain = crypto::megolm_decrypt(&mut room, &msg)?;
        let body = crypto::verify_contextual_plaintext(
            &sender.ed25519,
            &context(e, None, "chat"),
            plain.as_slice(),
        )?;
        let digest = blake3::hash(ct.as_bytes());
        let inserted = self.tx.execute(
            "INSERT OR IGNORE INTO crypto_seen(scope,sender,session,idx,digest) VALUES(?,?,?,?,?)",
            params![
                self.scope,
                peer_id(&sender.address)?,
                sid,
                msg.message_index(),
                digest.as_bytes()
            ],
        )?;
        ensure!(inserted == 1, "Megolm index collision");
        if msg.message_index() > 32 {
            room.advance_to(msg.message_index() - 32);
        }
        self.put("receiving-group", &id, &room.pickle())?;
        Ok(body)
    }
}

impl Vault {
    pub(super) async fn distribute(&self, engine: &Engine, chat: &str, typing: bool) -> Result<()> {
        let slot = slot(chat, typing);
        let needed = self.write(&engine.db(), |s| {
            let p = s.current(chat)?;
            Ok(match s.room(&slot)? {
                Some(mut room) => {
                    room.rotate_if_needed(p.epoch, now())?
                        || s.load("distribution", &slot)?.is_some()
                }
                None => true,
            })
        })?;
        if !needed {
            return Ok(());
        }
        let claims = self.claims(engine, chat).await?;
        self.write(&engine.db(), |s| {
            let p = s.current(chat)?;
            let room = match s.room(&slot)? {
                Some(mut room) => {
                    if !room.rotate_if_needed(p.epoch, now())? {
                        return Ok(());
                    }
                    room
                }
                None => SendingGroup::new(p.epoch, now()),
            };
            let mut e = s.envelope(&p);
            let key = room.export();
            if !typing {
                s.put(
                    "repair-key",
                    chat,
                    &(p.epoch, room.session_id(), now(), key.as_slice()),
                )?;
            }
            let mut body = Zeroizing::new(Vec::with_capacity(key.as_slice().len() + 1));
            body.push(u8::from(typing));
            body.extend_from_slice(key.as_slice());
            s.fanout(&p, &mut e, "room-key", &body, &claims)?;
            s.enqueue(&e, "room-key")?;
            s.put("distribution", &slot, &(&e.event_id, room.session_id()))?;
            s.save_room(&slot, &room)
        })?;
        self.flush(engine, chat).await
    }

    pub async fn send_typing(&self, engine: &Engine, chat: &str, active: bool) -> Result<()> {
        let packet = self.typing_packet(engine, chat, active).await?;
        engine.send_client_event(messeger_shared::ClientEvent::RatchetEphemeral { packet })?;
        Ok(())
    }
    pub(crate) async fn typing_packet(
        &self,
        engine: &Engine,
        chat: &str,
        active: bool,
    ) -> Result<String> {
        self.distribute(engine, chat, true).await?;
        let packet = self.write(&engine.db(), |s| {
            let p = s.current(chat)?;
            let mut e = s.envelope(&p);
            let event = EventV1 {
                kind: "typing".into(),
                data: active.into(),
                target: None,
                revision: None,
                expires_at: Some(now() + 5000),
            };
            s.seal_room(&mut e, &serde_json::to_vec(&event)?, true)?;
            Ok(serde_json::to_string(&e)?)
        })?;
        Ok(packet)
    }
    pub(crate) fn open_typing(&self, db: &Db, packet: &str) -> Result<(String, bool)> {
        let Ok(WireEnvelope::Ratchet(e)) = WireEnvelope::parse(packet) else {
            anyhow::bail!(
                "{}",
                crate::i18n::text("некорректный одноразовый пакет", "Invalid ephemeral packet")
            )
        };
        self.write(db, |s| {
            let p = s.current(&e.chat_id)?;
            ensure!(
                p.epoch == e.epoch && p.hash() == e.roster_hash,
                "stale ephemeral packet"
            );
            let (sender, _) = p
                .roster
                .iter()
                .find(|(c, _)| {
                    c.address.device_id == e.sender_device && c.address.generation == e.generation
                })
                .context("unknown sender")?;
            let Payload::Megolm {
                session_id,
                ciphertext,
            } = &e.payload
            else {
                anyhow::bail!(
                    "{}",
                    crate::i18n::text(
                        "ожидалась сессия индикатора набора текста",
                        "Expected typing session"
                    )
                )
            };
            let body = s.open_room(&e, sender, session_id, ciphertext, true)?;
            let event: EventV1 = serde_json::from_slice(body.as_slice())?;
            let instant = now();
            ensure!(
                event.kind == "typing"
                    && event
                        .expires_at
                        .is_some_and(|t| t > instant && t <= instant + 5000),
                "expired typing event"
            );
            Ok((e.chat_id, event.data.as_bool().context("typing state")?))
        })
    }
}
