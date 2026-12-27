//! Only the original sender may re-distribute its current epoch's key.
//! The retained initial key is sealed and overwritten on rotation.
use super::*;

fn pair(p: &Proposal, from: &DeviceAddress, to: &DeviceAddress) -> Proposal {
    let mut pair = p.clone();
    pair.roster
        .retain(|(c, _)| &c.address == from || &c.address == to);
    pair
}
fn slot(e: &RatchetEnvelope, sender: &DeviceAddress, sid: &str) -> Result<String> {
    Ok(serde_json::to_string(&(
        group::slot(&e.chat_id, false),
        e.epoch,
        sender,
        sid,
    ))?)
}
impl State<'_> {
    pub(super) fn control(
        &self,
        p: &Proposal,
        e: &RatchetEnvelope,
        parts: &[OlmPart],
        sender: &DeviceCertificate,
    ) -> Result<()> {
        ensure!(parts.len() == 1, "invalid key control");
        if &parts[0].to != self.address {
            return Ok(());
        }
        let current = self.current(&p.chat_id)?;
        if current.epoch != p.epoch || current.hash() != p.hash() {
            return Ok(());
        }
        let pair = pair(p, self.address, &sender.address);
        let plain = self.open_olm(&pair, e, parts, sender, "room-key")?;
        let (tag, bytes) = plain.as_slice().split_first().context("empty control")?;
        match tag {
            2 => {
                let sid = std::str::from_utf8(bytes)?;
                let Some((epoch, known, created, raw)) =
                    self.get::<(u64, String, u64, Vec<u8>)>("repair-key", &p.chat_id)?
                else {
                    return Ok(());
                };
                let raw = Zeroizing::new(raw);
                if epoch != p.epoch || known != sid || now().saturating_sub(created) >= 604800000 {
                    return Ok(());
                }
                let id = slot(e, &sender.address, sid)?;
                if self
                    .get::<u64>("answered", &id)?
                    .is_some_and(|t| now().saturating_sub(t) < 60000)
                {
                    return Ok(());
                }
                let mut body = Zeroizing::new(Vec::with_capacity(raw.len() + 1));
                body.push(3);
                body.extend_from_slice(&raw);
                let mut reply = self.envelope(p);
                self.fanout(&pair, &mut reply, "room-key", &body, &HashMap::new())?;
                self.enqueue(&reply, "key-control")?;
                self.put("answered", &id, &now())
            }
            3 => {
                let room = crypto::import_group(&messeger_crypto::SecretVec::new(bytes.to_vec()))?;
                let id = slot(e, &sender.address, &room.session_id())?;
                if self.load("requested", &id)?.is_some()
                    && self.load("receiving-group", &id)?.is_none()
                    && room.first_known_index() == 0
                {
                    self.put("receiving-group", &id, &room.pickle())?;
                    self.remove("requested", &id)?;
                }
                Ok(())
            }
            _ => anyhow::bail!(
                "{}",
                crate::i18n::text("некорректное управление ключом", "Invalid key control")
            ),
        }
    }
}
impl Vault {
    pub(super) async fn request_missing(&self, engine: &Engine, chat: &str) -> Result<()> {
        let db = engine.db();
        let missing=self.write(&db,|s|{
            let p=s.current(chat)?;
            if !s.group_chat(chat)? || s.get::<u64>("repair-rate",chat)?.is_some_and(|t|now().saturating_sub(t)<10000){return Ok(None);}
            let mut stmt=s.tx.prepare("SELECT seq,packet FROM crypto_inbox WHERE scope=? AND chat=? AND status='pending' ORDER BY seq LIMIT 64")?;
            let mut rows=stmt.query(params![s.scope,chat])?;
            while let Some(row)=rows.next()?{
                let packet:Packet=serde_json::from_slice(&row.get::<_,Vec<u8>>(1)?)?;
                let Ok(WireEnvelope::Ratchet(e))=WireEnvelope::parse(&packet.packet) else{continue};
                let Payload::Megolm{session_id,ciphertext}=&e.payload else{continue};
                if e.chat_id!=chat || e.event_id!=packet.event_id || packet.epoch!=p.epoch || e.epoch!=p.epoch || p.hash()!=e.roster_hash || row.get::<_,i64>(0)?<=p.cutover as i64 || vodozemac::megolm::MegolmMessage::from_base64(ciphertext).is_err(){continue;}
                let Some((sender,_))=p.roster.iter().find(|(c,_)|c.address.device_id==e.sender_device && c.address.generation==e.generation && &c.address!=s.address) else{continue};
                let id=slot(&e,&sender.address,session_id)?;
                if s.load("receiving-group",&id)?.is_none() && !s.get::<u64>("requested",&id)?.is_some_and(|t|now().saturating_sub(t)<60000){return Ok(Some((sender.address.clone(),session_id.clone(),id,p.epoch)));}
            }
            Ok(None)
        })?;
        let Some((to, sid, id, epoch)) = missing else {
            return Ok(());
        };
        let claims = self.claim_for(engine, chat, Some(&to)).await?;
        self.write(&db, |s| {
            let p = s.current(chat)?;
            if p.epoch != epoch
                || s.load("receiving-group", &id)?.is_some()
                || s.get::<u64>("repair-rate", chat)?
                    .is_some_and(|t| now().saturating_sub(t) < 10000)
            {
                return Ok(());
            }
            let mut e = s.envelope(&p);
            let mut body = vec![2];
            body.extend_from_slice(sid.as_bytes());
            s.fanout(
                &pair(&p, s.address, &to),
                &mut e,
                "room-key",
                &body,
                &claims,
            )?;
            s.enqueue(&e, "key-control")?;
            s.put("repair-rate", chat, &now())?;
            s.put("requested", &id, &now())
        })
    }
}
