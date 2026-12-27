//! Account-scoped, opt-in BLE mesh. Only opaque capsules cross the radio boundary.
use super::*;
use messeger_crypto::ble::BlePair;
use messeger_shared::ble::{BleCapsule, ReassemblyBuffer};
use rusqlite::params;
use std::collections::VecDeque;
use uuid::Uuid;

const TTL: u64 = 3600;
const MAX_PACKETS: usize = 500;
const PIN_AGE: i64 = 86_400_000;

pub trait BleTransport {
    /// Drain incoming ATT values and return the current outgoing capsule snapshot.
    /// None means the user stopped the radio or changed accounts.
    fn ble_exchange(&self, frames: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>>;
}

#[derive(Default)]
pub struct BleMeshEngine {
    generation: u64,
    buffer: ReassemblyBuffer,
    seen: VecDeque<[u8; 16]>,
    packets: VecDeque<(u64, Vec<u8>)>,
}

impl BleMeshEngine {
    fn purge_expired(&mut self, now: u64) {
        self.packets.retain(|(expiry, _)| *expiry > now);
    }

    fn enqueue(&mut self, p: BleCapsule) {
        if let Some(raw) = p.encode() {
            if self.packets.len() >= MAX_PACKETS {
                self.packets.pop_front();
            }
            self.packets.push_back((p.expires_at_unix, raw));
        }
    }
    fn remember(&mut self, id: [u8; 16]) -> bool {
        if self.seen.contains(&id) {
            return false;
        }
        if self.seen.len() >= 2048 {
            self.seen.pop_front();
        }
        self.seen.push_back(id);
        true
    }
    fn receive(&mut self, raw: &[u8], now: u64, local: impl FnOnce(&BleCapsule) -> bool) {
        let Some(mut p) = BleCapsule::decode(raw) else {
            return;
        };
        if !(121..=3920).contains(&p.payload.len())
            || p.expires_at_unix <= now
            || p.expires_at_unix > now + TTL + 120
            || !self.remember(p.packet_id)
        {
            return;
        }
        if !local(&p) && p.hop_limit > 0 {
            p.hop_limit -= 1;
            self.enqueue(p);
        }
    }
}

struct Pin {
    chat: String,
    peer: String,
    signer: String,
    devices: Vec<String>,
}

fn pins(db: &ClientDb, chat: Option<&str>) -> Result<Vec<Pin>, ClientDbError> {
    let conn = db.conn();
    let mut query=conn.prepare("SELECT p.chat_id,p.peer,p.signer,p.devices FROM ble_pins p JOIN chats c ON c.id=p.chat_id AND c.peer_id=p.peer WHERE (?1 IS NULL OR p.chat_id=?1) AND p.fetched BETWEEN ?2 AND ?3 ORDER BY p.fetched DESC LIMIT 64")?;
    let rows = query.query_map(params![chat, now_ms() - PIN_AGE, now_ms()], |r| {
        Ok(Pin {
            chat: r.get(0)?,
            peer: r.get(1)?,
            signer: r.get(2)?,
            devices: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn contact(db: &ClientDb, chat: &str) -> Option<String> {
    let c = db.chat(chat).ok()??;
    let peer = c.peer_id?;
    (c.kind == "direct"
        && c.request_state == "none"
        && c.peer_node_id.is_none()
        && !c.is_channel
        && !c.is_official
        && !db.is_user_blocked(&peer).ok()?)
    .then_some(peer)
}

fn devices(member: &ChatMemberKey) -> Vec<String> {
    let mut result: Vec<_> = member
        .devices
        .iter()
        .filter_map(|d| d.public_key.clone())
        .collect();
    result.sort();
    result.dedup();
    result
}

fn unavailable() -> EngineError {
    EngineError::Other(crate::i18n::text("Bluetooth: откройте сведения E2E личного чата на обоих устройствах при подключении к узлу (ключи действуют сутки)", "Bluetooth: open the private chat's E2E details on both devices while connected to the node (keys are valid for one day)").into())
}

impl Engine {
    pub fn ble_start(&self) -> Result<(), EngineError> {
        let mut mesh = self.ble.lock().unwrap_or_else(|p| p.into_inner());
        self.require_me()?;
        *mesh = Some(BleMeshEngine {
            generation: self.generation.load(Ordering::SeqCst),
            ..Default::default()
        });
        Ok(())
    }
    pub fn ble_stop(&self) {
        *self.ble.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
    pub fn ble_enabled(&self) -> bool {
        self.ble
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|m| self.check_generation(m.generation).is_ok())
    }
    pub(super) async fn prepare_ble(&self, db: &Arc<ClientDb>, chat: &str, keys: &[ChatMemberKey]) {
        if !self.ble_enabled() || keys.len() != 2 {
            return;
        }
        let Some(peer) = contact(db, chat) else {
            return;
        };
        let Some(member) = keys.iter().find(|k| k.user_id == peer) else {
            return;
        };
        let list = devices(member);
        if list.is_empty() || list.len() > 8 || member.username.contains('@') {
            return;
        }
        let Ok(info) = self.resolve_federated_user(&member.username).await else {
            return;
        };
        let Some(signer) = info.identity_pubkey else {
            return;
        };
        if !info.local
            || info.user.id != peer
            || messeger_crypto::decode_identity_pubkey(&signer).is_err()
            || !Arc::ptr_eq(db, &self.db())
        {
            return;
        }
        let Ok(raw) = serde_json::to_string(&list) else {
            return;
        };
        // Never silently replace a TOFU pin. A changed set disables this route.
        let _ = db.conn().execute(
            "INSERT INTO ble_pins(chat_id,peer,signer,devices,fetched) VALUES(?,?,?,?,?)
             ON CONFLICT(chat_id) DO UPDATE SET fetched=CASE
               WHEN peer=excluded.peer AND signer=excluded.signer AND devices=excluded.devices
               THEN excluded.fetched ELSE 0 END",
            params![chat, peer, signer, raw, now_ms()],
        );
    }
    pub(super) fn send_ble(
        &self,
        chat: &str,
        body: &str,
        generation: u64,
    ) -> Result<MessageView, EngineError> {
        self.db().ensure_legacy(chat)?;
        if body.len() > 3800 {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "Bluetooth: максимум 3800 байт текста",
                    "Bluetooth: text is limited to 3800 bytes",
                )
                .into(),
            ));
        }
        let _account = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let mut guard = self.ble.lock().unwrap_or_else(|p| p.into_inner());
        let mesh = guard
            .as_mut()
            .filter(|m| m.generation == generation)
            .ok_or_else(unavailable)?;
        let db = self.db();
        let me = self.require_me()?.id;
        let pin = pins(&db, Some(chat))?.pop().ok_or_else(unavailable)?;
        if contact(&db, chat).as_ref() != Some(&pin.peer) || pin.devices.is_empty() {
            return Err(unavailable());
        }
        let raw: String = db
            .conn()
            .query_row(
                "SELECT members FROM lan_members WHERE chat_id=? AND fetched BETWEEN ? AND ?",
                params![chat, now_ms() - PIN_AGE, now_ms()],
                |r| r.get(0),
            )
            .map_err(|_| unavailable())?;
        let keys: Vec<ChatMemberKey> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
        if keys.len() != 2
            || !keys.iter().any(|k| k.user_id == me)
            || !keys
                .iter()
                .any(|k| k.user_id == pin.peer && devices(k) == pin.devices)
        {
            return Err(unavailable());
        }
        let recipients = self.recipient_keys(chat, &me, keys)?;
        let uuid = Uuid::new_v4();
        let id = uuid.to_string();
        let root = self.identity_root();
        let mut packets = Vec::new();
        for device in &pin.devices {
            let pair =
                BlePair::new(&self.identity(), device, chat, true).ok_or_else(unavailable)?;
            let mut p = BleCapsule {
                packet_id: *Uuid::new_v4().as_bytes(),
                hop_limit: 2,
                expires_at_unix: now_ms() as u64 / 1000 + TTL,
                routing_hint: [0; 8],
                payload: vec![],
            };
            pair.seal(&mut p, &root, *uuid.as_bytes(), body)
                .ok_or_else(unavailable)?;
            packets.push(p);
        }
        let req = SendTextRequest {
            client_id: Some(id.clone()),
            chat_id: chat.into(),
            body: String::new(),
            kind: Some(MessageKind::Text),
            thread_root_id: None,
            reply_to_message_id: None,
            envelope: Some(encrypt_message(
                &MessagePayload::text(body),
                chat,
                &recipients,
            )?),
        };
        self.check_generation(generation)?;
        if !db.stage_offline(
            &id,
            chat,
            &me,
            body,
            None,
            Some((&root.public_b64(), &req)),
            "ble_pending",
        )? {
            return Err(unavailable());
        }
        for p in packets {
            mesh.remember(p.packet_id);
            mesh.enqueue(p);
        }
        drop(guard);
        self.emit_message(&id);
        self.emit_chats();
        self.message(&id)?.ok_or_else(unavailable)
    }
}

impl BleTransport for Engine {
    fn ble_exchange(&self, frames: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>> {
        let _account = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let mut guard = self.ble.lock().unwrap_or_else(|p| p.into_inner());
        let mesh = guard.as_mut()?;
        let db = self.db();
        let identity = self.identity();
        self.check_generation(mesh.generation).ok()?;
        let now = now_ms() as u64 / 1000;
        mesh.purge_expired(now);
        let mut contacts = None;
        let mut budget = 16;
        for frame in frames.into_iter().take(512) {
            let Ok(Some(raw)) = mesh.buffer.push(&frame, now) else {
                continue;
            };
            mesh.receive(&raw, now, |packet| {
                budget -= 1;
                let pairs = contacts.get_or_insert_with(|| {
                    let mut pairs = Vec::new();
                    for pin in pins(&db, None).unwrap_or_default() {
                        for device in &pin.devices {
                            if let Some(pair) = BlePair::new(&identity, device, &pin.chat, false) {
                                pairs.push((
                                    pin.chat.clone(),
                                    pin.peer.clone(),
                                    pin.signer.clone(),
                                    pair,
                                ));
                            }
                        }
                    }
                    pairs
                });
                for (chat, peer, signer, pair) in pairs.iter() {
                    let Some((id, body)) = pair.open(packet, signer) else {
                        continue;
                    };
                    let uuid = Uuid::from_bytes(id);
                    if uuid.get_version_num() != 4 || contact(&db, chat).as_ref() != Some(peer) {
                        return true;
                    }
                    let id = uuid.to_string();
                    if db
                        .stage_offline(&id, chat, peer, &body, None, None, "ble_pending")
                        .unwrap_or(false)
                    {
                        self.emit_message(&id);
                        self.emit_chats();
                    }
                    return true;
                }
                false
            });
            if budget == 0 {
                break;
            }
        }
        self.check_generation(mesh.generation).ok()?;
        Some(mesh.packets.iter().map(|(_, raw)| raw.clone()).collect())
    }
}

#[test]
fn ble_three_links_store_forward_and_expire() {
    use messeger_crypto::{IdentityKeys, IdentityRootKey};
    use messeger_shared::ble::fragment_capsule;
    let a = IdentityKeys::generate();
    let d = IdentityKeys::generate();
    let signer = IdentityRootKey::generate();
    let tx = BlePair::new(&a, &d.public_b64(), "test", true).unwrap();
    let rx = BlePair::new(&d, &a.public_b64(), "test", false).unwrap();
    let id = *Uuid::new_v4().as_bytes();
    let body = "mesh".repeat(120);
    let mut packet = BleCapsule {
        packet_id: *Uuid::new_v4().as_bytes(),
        hop_limit: 2,
        expires_at_unix: 100,
        routing_hint: [0; 8],
        payload: vec![],
    };
    tx.seal(&mut packet, &signer, id, &body).unwrap();
    // A -> B -> C -> D, with delayed reads from each relay's queue.
    for (time, remaining) in [(10, 2), (40, 1), (80, 0)] {
        let mut node = BleMeshEngine::default();
        let raw = packet.encode().unwrap();
        let frames = fragment_capsule(&raw, 80).unwrap();
        let mut delivered = 0;
        for frame in frames.iter().rev().cycle().take(frames.len() * 2) {
            if let Some(bytes) = node.buffer.push(frame, time).unwrap() {
                node.receive(&bytes, time, |p| {
                    assert_eq!(p, &packet);
                    assert_eq!(p.hop_limit, remaining);
                    delivered += 1;
                    false
                });
            }
        }
        assert_eq!(delivered, 1);
        node.purge_expired(time + 10);
        if remaining == 0 {
            assert!(node.packets.is_empty());
            assert!(rx.open(&packet, &signer.public_b64()) == Some((id, body.clone())));
        } else {
            assert_eq!(node.packets.len(), 1);
            packet.hop_limit -= 1;
            assert_eq!(node.packets[0].1, packet.encode().unwrap());
            node.purge_expired(100);
            assert!(node.packets.is_empty());
        }
    }
}

#[test]
fn ble_expiry_hops_dedup_and_fifo() {
    let mut mesh = BleMeshEngine::default();
    let mut p = BleCapsule {
        packet_id: *Uuid::new_v4().as_bytes(),
        hop_limit: 2,
        expires_at_unix: 10,
        routing_hint: [0; 8],
        payload: vec![0; 121],
    };
    mesh.receive(&p.encode().unwrap(), 10, |_| panic!());
    p.hop_limit = 0;
    mesh.receive(&p.encode().unwrap(), 9, |_| false);
    assert!(mesh.packets.is_empty());
    p.hop_limit = 1;
    for _ in 0..501 {
        p.packet_id = *Uuid::new_v4().as_bytes();
        let raw = p.encode().unwrap();
        mesh.receive(&raw, 9, |_| false);
        mesh.receive(&raw, 9, |_| panic!());
    }
    assert_eq!(mesh.packets.len(), 500);
    assert_eq!(BleCapsule::decode(&mesh.packets[0].1).unwrap().hop_limit, 0);
}
