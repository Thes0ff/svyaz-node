//! Volatile mailbox. The SFU worker is authoritative for device/slot membership.
use super::*;
use messeger_shared::ratchet::{Payload, RatchetEnvelope};
use std::collections::BTreeMap;

type Member = (String, u64, String, u64); // device, peer, join challenge, generation

#[derive(Default)]
pub(crate) struct Exchanges(std::sync::Mutex<BTreeMap<String, Round>>);

impl Exchanges {
    pub(crate) fn end(&self, chat: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(chat);
    }
}

#[derive(Default)]
struct Round {
    instance: String,
    epoch: u64,
    previous: String,
    hash: String,
    members: Vec<Member>,
    packets: BTreeMap<(String, String, u8), String>,
}

impl Round {
    fn update(&mut self, instance: String, members: Vec<Member>, rotate: bool) {
        if self.instance != instance {
            *self = Self {
                instance,
                ..Default::default()
            };
        }
        if self.members != members || rotate {
            self.packets.clear();
            self.members = members;
            self.epoch += 1;
            self.previous = std::mem::take(&mut self.hash);
            self.hash = security::sha256_hex(
                &serde_json::json!([
                    "svyaz-frame-1",
                    self.instance,
                    self.epoch,
                    self.previous,
                    self.members,
                    "opus/20ms,vp8/1"
                ])
                .to_string(),
            );
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    hash: String,
    #[serde(default)]
    rotate: bool,
    #[serde(default)]
    phase: u8,
    packet: Option<String>,
    #[serde(default)]
    received: Vec<String>,
}

pub(super) async fn exchange(
    State(state): State<Arc<AppState>>,
    Path(chat): Path<String>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session, device) = require_auth_device(&state, &headers)?;
    e2ee::require_ratchet_member(&state, &user.id, &chat)?;
    let denied = || ApiError::conflict("call_keys_unavailable");
    if !state.config.e2ee_ratchet_enabled
        || state.db.chat_crypto_mode(&chat)?.as_deref() != Some("ratchet3")
    {
        return Err(denied());
    }
    let sfu = state
        .media
        .as_ref()
        .and_then(|m| m.sfu())
        .ok_or_else(denied)?;
    let room =
        sfu.room(&chat)
            .filter(|r| {
                r.protected
                    && r.participants.iter().zip(&r.sessions).any(|(p, id)| {
                        p.user_id == user.id && p.device_id == device && id == &session
                    })
            })
            .ok_or_else(denied)?;
    let mut members = Vec::new();
    for (p, nonce) in room.participants.iter().zip(&room.challenges) {
        if !state.db.is_member(&chat, &p.user_id)? {
            return Err(denied());
        }
        let generation = state
            .db
            .active_ratchet_certificates(&p.user_id, now_ms() as u64)?
            .into_iter()
            .find(|c| c.0 == p.device_id)
            .ok_or_else(denied)?
            .3;
        members.push((p.device_id.clone(), p.peer_id, nonce.clone(), generation));
    }
    members.sort();
    let mut calls = state.call_keys.0.lock().map_err(|_| denied())?;
    // Never let a delayed HTTP request restore a departed device.
    if !sfu
        .room(&chat)
        .is_some_and(|r| r.instance == room.instance && r.challenges == room.challenges)
    {
        return Err(denied());
    }
    let round = calls.entry(chat.clone()).or_default();
    round.update(
        room.instance,
        members,
        req.rotate && req.hash == round.hash && !req.hash.is_empty(),
    );
    if let Some(raw) = req.packet.filter(|_| req.hash == round.hash) {
        let envelope: RatchetEnvelope = serde_json::from_str(&raw).map_err(|_| denied())?;
        if !envelope.valid() || envelope.chat_id != chat || envelope.sender_device != device {
            return Err(denied());
        }
        let Payload::Olm(parts) = envelope.payload else {
            return Err(denied());
        };
        let [part] = parts.as_slice() else {
            return Err(denied());
        };
        let to = &part.to;
        if to.device_id == device
            || !round
                .members
                .iter()
                .any(|m| m.0 == to.device_id && m.3 == to.generation)
        {
            return Err(denied());
        }
        if req.phase > 2 {
            return Err(denied());
        }
        let key = (device.clone(), to.device_id.clone(), req.phase);
        if round.packets.get(&key).is_some_and(|old| old != &raw) {
            return Err(denied());
        }
        round.packets.insert(key, raw);
    }
    let packets: Vec<_> = round
        .packets
        .iter()
        .filter(|((from, to, phase), _)| {
            to == &device
                && (req.hash != round.hash || !req.received.contains(&format!("{from}:{phase}")))
        })
        .map(|(_, raw)| raw)
        .collect();
    Ok(Json(
        serde_json::json!({"instance":round.instance,"epoch":round.epoch,"previous":round.previous,"hash":round.hash,"members":round.members,"packets":packets}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn join_leave_and_rotation_discard_mail_and_chain_epochs() {
        let mut r = Round::default();
        let a = ("a".into(), 1, "one".into(), 1);
        let b = ("b".into(), 2, "two".into(), 1);
        r.update("call".into(), vec![a.clone()], false);
        let first = r.hash.clone();
        r.update("call".into(), vec![a.clone(), b], false);
        assert_eq!(r.previous, first);
        r.packets
            .insert(("a".into(), "b".into(), 1), "opaque".into());
        r.update("call".into(), vec![a.clone()], false);
        assert!(r.packets.is_empty());
        assert_ne!(r.hash, first);
        r.update("call".into(), vec![a.clone()], true);
        assert_eq!(r.epoch, 4);
        r.update("new".into(), vec![a], false);
        assert_eq!(r.epoch, 1);
        assert!(r.previous.is_empty());
    }
}
