use super::*;
use crypto::SendingGroup;
use messeger_crypto::SecretVec;
use vodozemac::megolm::{InboundGroupSession, MegolmMessage};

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
        Ok(())
    }
    pub(super) fn seal_room(&self, e: &mut RatchetEnvelope, body: &[u8]) -> Result<()> {
        let mut room = self.room(&e.chat_id)?.context("missing sending group")?;
        e.suite = "megolm1".into();
        let plain =
            crypto::sign_contextual_plaintext(&self.account()?, context(e, None, "chat"), body)?;
        let msg = room.encrypt(e.epoch, now(), plain.as_slice())?;
        e.payload = Payload::Megolm {
            session_id: room.session_id(),
            ciphertext: msg.to_base64(),
        };
        self.save_room(&e.chat_id, &room)
    }
    pub(super) fn import_room(
        &self,
        e: &RatchetEnvelope,
        sender: &DeviceCertificate,
        key: &SecretVec,
    ) -> Result<()> {
        let room = crypto::import_group(key)?;
        ensure!(room.first_known_index() == 0, "unexpected starting index");
        let id = serde_json::to_string(&(&e.chat_id, e.epoch, &sender.address, room.session_id()))?;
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
    ) -> Result<SecretVec> {
        let id = serde_json::to_string(&(&e.chat_id, e.epoch, &sender.address, sid))?;
        let mut room = InboundGroupSession::from_pickle(
            self.get("receiving-group", &id)?
                .context("Ожидание ключа группы")?,
        );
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
    pub(super) async fn distribute(&self, engine: &Engine, chat: &str) -> Result<()> {
        let needed = self.write(&engine.db(), |s| {
            let p = s.current(chat)?;
            Ok(match s.room(chat)? {
                Some(mut room) => {
                    room.rotate_if_needed(p.epoch, now())?
                        || s.load("distribution", chat)?.is_some()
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
            let room = match s.room(chat)? {
                Some(mut room) => {
                    if !room.rotate_if_needed(p.epoch, now())? {
                        return Ok(());
                    }
                    room
                }
                None => SendingGroup::new(p.epoch, now()),
            };
            let mut e = s.envelope(&p);
            s.fanout(&p, &mut e, "room-key", room.export().as_slice(), &claims)?;
            s.enqueue(&e, "room-key")?;
            s.put("distribution", chat, &(&e.event_id, room.session_id()))?;
            s.save_room(chat, &room)
        })?;
        self.flush(engine, chat).await
    }
}
