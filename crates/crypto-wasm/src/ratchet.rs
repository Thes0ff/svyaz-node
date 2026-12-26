//! Only sealed state, public directory data and application events cross the ABI.
use super::*;
use base64::engine::general_purpose::STANDARD_NO_PAD as B64N;
use crypto_core::{ratchet::*, SecretBytes, SecretVec};
use messeger_shared::ratchet::*;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use vodozemac::{
    megolm::{InboundGroupSession, InboundGroupSessionPickle, MegolmMessage},
    olm::{AccountPickle, SessionPickle},
};
use zeroize::Zeroizing;

#[wasm_bindgen]
pub struct RatchetVault {
    key: SecretBytes<32>,
    scope: String,
}

#[derive(Serialize, Deserialize)]
struct Data {
    account: AccountPickle,
    cert: DeviceCertificate,
    expiry: u64,
    chains: BTreeMap<String, SessionPickle>,
    preferred: BTreeMap<String, String>,
    rooms: BTreeMap<String, InboundGroupSessionPickle>,
    sent: BTreeMap<String, Vec<u8>>,
    seen: BTreeSet<String>,
    heads: BTreeMap<String, Head>,
    approvals: BTreeMap<String, String>,
    #[serde(default)]
    repair: BTreeMap<String, (u64, u64, String, Vec<u8>)>,
    #[serde(default)]
    timers: BTreeMap<String, u64>,
}
#[derive(Serialize, Deserialize)]
struct Head {
    epoch: u64,
    cutover: u64,
    hash: String,
    roster: Vec<(DeviceCertificate, String)>,
    roots: BTreeMap<String, String>,
}

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)?.as_str()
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

#[wasm_bindgen]
pub fn ratchet_capabilities(key: &str, node: &str, raw: &str, now: u64, federated: bool) -> bool {
    serde_json::from_str::<E2eeCapabilities>(raw)
        .is_ok_and(|c| verify_capabilities(key, node, &c, now) && c.supports_ratchet(federated))
}

#[wasm_bindgen]
impl RatchetVault {
    pub fn seal_local(&self, revision: u64, value: &str) -> Result<String, JsValue> {
        seal_pickle(self.key.as_bytes(), &self.ctx("local", revision), &value)
            .map(|v| B64.encode(v))
            .map_err(|_| js_err("locked"))
    }
    pub fn open_local(&self, revision: u64, raw: &str) -> Result<String, JsValue> {
        open_pickle(
            self.key.as_bytes(),
            &self.ctx("local", revision),
            &B64.decode(raw).map_err(|_| js_err("locked"))?,
        )
        .map_err(|_| js_err("locked"))
    }
    #[wasm_bindgen(constructor)]
    pub fn new(scope: String, password: &str, salt: &[u8]) -> Result<RatchetVault, JsValue> {
        if scope.is_empty() || password.is_empty() || salt.len() != 16 || !ratchet_self_test() {
            return Err(js_err("locked"));
        }
        let mut key = SecretBytes::<32>::zeroed();
        argon2::Argon2::default()
            .hash_password_into(password.as_bytes(), salt, key.as_mut_bytes())
            .map_err(|_| js_err("locked"))?;
        Ok(Self { scope, key })
    }
    /// The caller commits this candidate only if its revision and writer fence still match.
    pub fn step(
        &self,
        sealed: &str,
        revision: u64,
        request: &str,
        now: u64,
    ) -> Result<String, JsValue> {
        self.run(sealed, revision, request, now)
            .ok_or_else(|| js_err("ratchet rejected"))
    }
}
impl RatchetVault {
    fn ctx(&self, id: &str, revision: u64) -> PickleContext {
        PickleContext {
            profile: self.scope.clone(),
            device: self.scope.clone(),
            generation: 1,
            kind: "web-v1".into(),
            id: id.into(),
            revision,
        }
    }
    fn run(&self, sealed: &str, rev: u64, req: &str, now: u64) -> Option<String> {
        let mut q: Value = serde_json::from_str(req).ok()?;
        let mut d: Data = if rev == 0 && sealed.is_empty() && field(&q, "op") == Some("init") {
            let a = Account::new();
            let Value::String(secret) = q["root"].take() else {
                return None;
            };
            let root = IdentityRootKey::from_secret_b64(&Zeroizing::new(secret)).ok()?;
            let addr = serde_json::from_value(q["address"].take()).ok()?;
            let cert = certify(&a, &root, addr, now + 2592000000).ok()?;
            Data {
                account: a.pickle(),
                cert,
                expiry: 0,
                chains: BTreeMap::new(),
                preferred: BTreeMap::new(),
                rooms: BTreeMap::new(),
                sent: BTreeMap::new(),
                seen: BTreeSet::new(),
                heads: BTreeMap::new(),
                approvals: BTreeMap::new(),
                repair: BTreeMap::new(),
                timers: BTreeMap::new(),
            }
        } else {
            open_pickle(
                self.key.as_bytes(),
                &self.ctx("state", rev),
                &B64.decode(sealed).ok()?,
            )
            .ok()?
        };
        let mut a = Account::from_pickle(d.account);
        let me = &d.cert.address;
        let chat = field(&q, "chat").unwrap_or("").to_owned();
        let result = match field(&q, "op")? {
            "init" | "check" => json!(d.cert),
            "publish" => {
                if a.one_time_keys().is_empty() {
                    d.expiry = (now + 604800000).min(d.cert.expires_at);
                }
                if d.expiry <= now {
                    return None;
                }
                json!(
                    publication(&mut a, &d.cert, q["available"].as_u64()? as usize, d.expiry)
                        .ok()?
                )
            }
            "ack" => {
                let batch = begin_one_time_key_batch(&a)?;
                let keys: Vec<String> = serde_json::from_value(q["keys"].take()).ok()?;
                if !acknowledge_one_time_key_batch(&mut a, &batch, &keys) {
                    return None;
                }
                Value::Null
            }
            "approve" | "install" => {
                let roster: Vec<(DeviceCertificate, String)> =
                    serde_json::from_value(q["roster"].clone()).ok()?;
                let roots: BTreeMap<String, String> =
                    serde_json::from_value(q["roots"].clone()).ok()?;
                if !roster.iter().any(|(c, _)| c == &d.cert) || !(2..=256).contains(&roster.len()) {
                    return None;
                }
                for (cert, _) in &roster {
                    verify_bundle(
                        roots.get(&cert.address.identity_id)?,
                        &KeyBundle {
                            cert: cert.clone(),
                            keys: vec![],
                        },
                        now,
                    )
                    .ok()?;
                }
                let previous = d.heads.get(&chat);
                let prior = previous.map(|h| h.hash.as_str());
                let epoch = q["epoch"].as_u64()?;
                let cutover = q["cutover"].as_u64()?;
                if chat.is_empty()
                    || epoch == 0
                    || previous.is_some_and(|h| epoch <= h.epoch || cutover < h.cutover)
                    || field(&q, "previous_commit_hash") != prior
                {
                    return None;
                }
                if q["op"] == "approve" {
                    let hash = commit::roster_hash(&roster);
                    let bytes =
                        commit::signing_payload(&chat, &hash, prior.unwrap_or(""), epoch, cutover);
                    let sig = a.sign(bytes).to_base64();
                    if d.approvals
                        .insert(format!("{chat}/{epoch}"), sig.clone())
                        .is_some_and(|old| old != sig)
                    {
                        return None;
                    }
                    let mut approval = json!(me);
                    approval["signature"] = sig.into();
                    json!({"approval":approval,"roster_hash":hash})
                } else {
                    let (t, hash) = verify_transition(&chat, field(&q, "blob")?, &roster)?;
                    if t.epoch != epoch
                        || t.cutover != cutover
                        || t.previous_commit_hash.as_deref() != prior
                    {
                        return None;
                    }
                    d.sent.remove(&chat);
                    d.heads.insert(
                        chat,
                        Head {
                            epoch,
                            cutover,
                            hash: hash.clone(),
                            roster,
                            roots,
                        },
                    );
                    json!(hash)
                }
            }
            "needs_room" => {
                let h = d.heads.get(&chat)?;
                let ctx = self.ctx(&format!("room/{chat}"), h.epoch);
                json!(match d.sent.get(&chat) {
                    Some(raw) => SendingGroup::open(self.key.as_bytes(), &ctx, raw)
                        .ok()?
                        .rotate_if_needed(h.epoch, now)
                        .ok()?,
                    None => true,
                })
            }
            "missing" => json!(d
                .heads
                .get(&chat)?
                .roster
                .iter()
                .filter(|(c, _)| &c.address != me
                    && !d
                        .preferred
                        .contains_key(&serde_json::to_string(&c.address).unwrap()))
                .map(|(c, _)| &c.address)
                .collect::<Vec<_>>()),
            "call" | "send" | "distribute" | "distributed" | "request" | "answer" => {
                let h = d.heads.get(&chat)?;
                let id = field(&q, "id")?.to_string();
                let mut e = RatchetEnvelope {
                    e2e_version: 3,
                    suite: "olm1".into(),
                    event_id: id,
                    chat_id: chat.clone(),
                    sender_device: me.device_id.clone(),
                    generation: me.generation,
                    epoch: h.epoch,
                    roster_hash: commit::roster_hash(&h.roster),
                    payload: Payload::Olm(vec![]),
                };
                let group = q["group"] == true;
                let control = matches!(field(&q, "op")?, "request" | "answer");
                let call = q["op"] == "call";
                if h.roster.iter().any(|(c, _)| c.expires_at <= now)
                    || (!group && q["op"] != "send" && !control && !call)
                    || (group && (control || call))
                {
                    return None;
                }
                let mut body = Zeroizing::new(serde_json::to_vec(&q["event"]).ok()?);
                let mut domain = if call { "call-key" } else { "chat" };
                if control {
                    let target = field(&q, "target")?;
                    let (peer, _) = h
                        .roster
                        .iter()
                        .find(|(c, _)| c.address.device_id == target && &c.address != me)?;
                    let sid = field(&q, "session")?;
                    let slot = format!(
                        "{chat}/{}/{}/{sid}",
                        h.epoch,
                        serde_json::to_string(&peer.address).ok()?
                    );
                    domain = "room-key";
                    body.clear();
                    if q["op"] == "request" {
                        let WireEnvelope::Ratchet(m) =
                            WireEnvelope::parse(field(&q, "packet")?).ok()?
                        else {
                            return None;
                        };
                        let Payload::Megolm {
                            session_id,
                            ciphertext,
                        } = m.payload
                        else {
                            return None;
                        };
                        MegolmMessage::from_base64(&ciphertext).ok()?;
                        if m.chat_id != chat
                            || m.epoch != h.epoch
                            || m.roster_hash != commit::roster_hash(&h.roster)
                            || m.sender_device != target
                            || m.generation != peer.address.generation
                            || sid != session_id
                            || q["seq"].as_u64()? <= h.cutover
                        {
                            return None;
                        }
                        if d.rooms.contains_key(&slot)
                            || d.timers
                                .get(&slot)
                                .is_some_and(|t| now.saturating_sub(*t) < 60000)
                            || d.timers
                                .get(&chat)
                                .is_some_and(|t| now.saturating_sub(*t) < 10000)
                        {
                            return None;
                        }
                        d.timers.insert(slot, now);
                        d.timers.insert(chat.clone(), now);
                        body.push(2);
                        body.extend_from_slice(sid.as_bytes());
                    } else {
                        let (epoch, created, known, raw) = d.repair.get(&chat)?;
                        if *epoch != h.epoch
                            || known != sid
                            || now.saturating_sub(*created) >= 604800000
                            || d.timers.remove(&format!("allow:{slot}")).is_none()
                        {
                            return None;
                        }
                        body.push(3);
                        body.extend_from_slice(raw);
                    }
                }
                if group {
                    let ctx = self.ctx(&format!("room/{chat}"), h.epoch);
                    let mut room = match d.sent.get(&chat) {
                        Some(raw) => SendingGroup::open(self.key.as_bytes(), &ctx, raw).ok()?,
                        None => SendingGroup::new(h.epoch, now),
                    };
                    if q["op"] == "distribute" {
                        if !room.rotate_if_needed(h.epoch, now).ok()? && d.sent.contains_key(&chat)
                        {
                            return None;
                        }
                        domain = "room-key";
                        let raw = room.export();
                        d.repair.insert(
                            chat.clone(),
                            (h.epoch, now, room.session_id(), raw.as_slice().to_vec()),
                        );
                        body.clear();
                        body.reserve(raw.as_slice().len() + 1);
                        body.push(0);
                        body.extend_from_slice(raw.as_slice());
                    } else if q["op"] == "distributed" {
                        if !room.confirm_distribution(h.epoch, field(&q, "session")?) {
                            return None;
                        }
                    } else {
                        e.suite = "megolm1".into();
                        let signed =
                            sign_contextual_plaintext(&a, context(&e, None, domain), &body).ok()?;
                        e.payload = Payload::Megolm {
                            session_id: room.session_id(),
                            ciphertext: room
                                .encrypt(h.epoch, now, signed.as_slice())
                                .ok()?
                                .to_base64(),
                        };
                    }
                    d.sent
                        .insert(chat.clone(), room.seal(self.key.as_bytes(), &ctx).ok()?);
                }
                if q["op"] == "distributed" {
                    Value::Null
                } else {
                    if let Payload::Olm(_) = e.payload {
                        let mut parts = Vec::new();
                        for (c, _) in &h.roster {
                            if c.expires_at <= now {
                                return None;
                            }
                            if &c.address == me
                                || ((control || call)
                                    && field(&q, "target")? != c.address.device_id)
                            {
                                continue;
                            }
                            let peer = serde_json::to_string(&c.address).ok()?;
                            let mut session = if let Some(sid) = d.preferred.get(&peer) {
                                Session::from_pickle(d.chains.remove(&format!("{peer}/{sid}"))?)
                            } else {
                                let key =
                                    serde_json::from_value(q["keys"][&c.address.device_id].clone())
                                        .ok()?;
                                outbound(
                                    &a,
                                    h.roots.get(&c.address.identity_id)?,
                                    &KeyBundle {
                                        cert: c.clone(),
                                        keys: vec![key],
                                    },
                                    now,
                                )
                                .ok()?
                            };
                            let signed = sign_contextual_plaintext(
                                &a,
                                context(&e, Some(c.address.clone()), domain),
                                &body,
                            )
                            .ok()?;
                            let (ty, ct) = olm_encrypt(&mut session, signed.as_slice())
                                .ok()?
                                .to_parts();
                            let sid = session.session_id();
                            d.chains.insert(format!("{peer}/{sid}"), session.pickle());
                            d.preferred.insert(peer, sid.clone());
                            parts.push(OlmPart {
                                to: c.address.clone(),
                                session_id: sid,
                                message_type: ty.try_into().ok()?,
                                ciphertext: B64N.encode(ct),
                            });
                        }
                        e.payload = Payload::Olm(parts);
                    }
                    if !e.valid() {
                        return None;
                    }
                    let session = if domain == "room-key" && !control {
                        Some(
                            import_group(&SecretVec::new(body[1..].to_vec()))
                                .ok()?
                                .session_id(),
                        )
                    } else {
                        None
                    };
                    json!({"packet":serde_json::to_string(&e).ok()?,"session":session})
                }
            }
            "receive" => {
                let WireEnvelope::Ratchet(e) = WireEnvelope::parse(field(&q, "packet")?).ok()?
                else {
                    return None;
                };
                let h = d.heads.get(&chat)?;
                if e.chat_id != chat
                    || e.epoch != h.epoch
                    || e.roster_hash != commit::roster_hash(&h.roster)
                    || !d.seen.insert(e.event_id.clone())
                {
                    return None;
                }
                let (sender, _) = h.roster.iter().find(|(c, _)| {
                    c.address.device_id == e.sender_device && c.address.generation == e.generation
                })?;
                let peer = serde_json::to_string(&sender.address).ok()?;
                let room_id = |sid: &str| format!("{chat}/{}/{peer}/{sid}", h.epoch);
                let control = q["class"] == "key-control";
                let call = q["class"] == "call-key";
                let is_key = q["class"] == "room-key" || control;
                if (control || call)
                    && (!matches!(&e.payload,Payload::Olm(p) if p.len()==1)
                        || sender.expires_at <= now
                        || d.cert.expires_at <= now)
                {
                    return None;
                }
                let (plain, ctx) = match &e.payload {
                    Payload::Olm(parts) => {
                        let p = parts.iter().find(|p| &p.to == me)?;
                        let msg = OlmMessage::from_parts(
                            p.message_type.into(),
                            &B64N.decode(&p.ciphertext).ok()?,
                        )
                        .ok()?;
                        let id = format!("{peer}/{}", p.session_id);
                        let (s, plain) = if let Some(pickle) = d.chains.remove(&id) {
                            let mut s = Session::from_pickle(pickle);
                            let plain = olm_decrypt(&mut s, &msg).ok()?;
                            (s, plain)
                        } else {
                            inbound(
                                &mut a,
                                h.roots.get(&sender.address.identity_id)?,
                                &KeyBundle {
                                    cert: sender.clone(),
                                    keys: vec![],
                                },
                                &msg,
                                now,
                            )
                            .ok()?
                        };
                        if s.session_id() != p.session_id {
                            return None;
                        }
                        d.chains.insert(id, s.pickle());
                        d.preferred.insert(peer.clone(), p.session_id.clone());
                        (
                            plain,
                            context(
                                &e,
                                Some(me.clone()),
                                if call {
                                    "call-key"
                                } else if is_key {
                                    "room-key"
                                } else {
                                    "chat"
                                },
                            ),
                        )
                    }
                    Payload::Megolm {
                        session_id,
                        ciphertext,
                    } => {
                        if is_key {
                            return None;
                        }
                        let id = room_id(session_id);
                        let mut r = InboundGroupSession::from_pickle(d.rooms.remove(&id)?);
                        let msg = MegolmMessage::from_base64(ciphertext).ok()?;
                        if msg.message_index() >= 100
                            || !d.seen.insert(format!("{id}/{}", msg.message_index()))
                        {
                            return None;
                        }
                        let plain = megolm_decrypt(&mut r, &msg).ok()?;
                        r.advance_to(msg.message_index().saturating_sub(32));
                        d.rooms.insert(id, r.pickle());
                        (plain, context(&e, None, "chat"))
                    }
                };
                let body =
                    verify_contextual_plaintext(&sender.ed25519, &ctx, plain.as_slice()).ok()?;
                if is_key {
                    let (tag, bytes) = body.as_slice().split_first()?;
                    if control && *tag == 2 {
                        let sid = std::str::from_utf8(bytes).ok()?;
                        let slot = room_id(sid);
                        let rate = format!("answered:{slot}");
                        if d.repair
                            .get(&chat)
                            .is_some_and(|(epoch, created, known, _)| {
                                *epoch == h.epoch
                                    && known == sid
                                    && now.saturating_sub(*created) < 604800000
                            })
                            && !d
                                .timers
                                .get(&rate)
                                .is_some_and(|t| now.saturating_sub(*t) < 60000)
                        {
                            d.timers.insert(rate, now);
                            d.timers.insert(format!("allow:{slot}"), now);
                            json!({"answer":sid})
                        } else {
                            Value::Null
                        }
                    } else if control && *tag == 3 {
                        let r = import_group(&SecretVec::new(bytes.to_vec())).ok()?;
                        let slot = room_id(&r.session_id());
                        if r.first_known_index() == 0 && d.timers.remove(&slot).is_some() {
                            d.rooms.entry(slot).or_insert_with(|| r.pickle());
                        }
                        Value::Null
                    } else if control {
                        return None;
                    } else if *tag == 0 {
                        let r = import_group(&SecretVec::new(bytes.to_vec())).ok()?;
                        if r.first_known_index() != 0
                            || d.rooms
                                .insert(room_id(&r.session_id()), r.pickle())
                                .is_some()
                        {
                            return None;
                        }
                        Value::Null
                    } else if *tag == 1 {
                        Value::Null
                    } else {
                        return None;
                    }
                } else {
                    serde_json::from_slice::<Value>(body.as_slice()).ok()?
                }
            }
            _ => return None,
        };
        d.account = a.pickle();
        let bytes = seal_pickle(
            self.key.as_bytes(),
            &self.ctx("state", rev.checked_add(1)?),
            &d,
        )
        .ok()?;
        Some(json!({"sealed":B64.encode(bytes),"result":result}).to_string())
    }
}
