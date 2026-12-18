//! Stage 3B: per-node state for federated group calls.
//!
//! The SFU room lives on the group's owner node. A member node never opens a
//! local SFU; it forwards its devices' signalling to the owner and mirrors the
//! owner's participant snapshot so the call banner works locally. This module
//! holds that ephemeral state:
//!
//! * `(chat_id, device_id) -> ws session` — where to deliver SFU SDP/ICE that
//!   arrived over S2S on a member node;
//! * `chat_id -> participants` — the mirrored snapshot used by
//!   `GET /api/chats/:id/call` on a member node;
//! * `chat_id -> (owner_node_id, owner_node_name)` — the SFU badge;
//! * on the owner node, `(chat_id, user_id) -> remote devices` — enough
//!   routing to evict a kicked participant back to its home node.
//!
//! Nothing here is persisted: a restart ends the call on every node, exactly
//! like the local SFU.

use std::collections::HashMap;
use std::sync::Mutex;

use messeger_shared::GroupCallParticipant;

/// One device of a remote group member, as announced by `group_call.join`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDevice {
    pub node_id: String,
    pub username: String,
    pub device_id: String,
}

#[derive(Default)]
struct Inner {
    /// `(chat_id, device_id)` → WebSocket session.
    sessions: HashMap<(String, String), String>,
    /// WebSocket session → every room it joined.
    by_session: HashMap<String, Vec<(String, String)>>,
    mirrors: HashMap<String, Vec<GroupCallParticipant>>,
    owners: HashMap<String, (String, String)>,
    /// Owner node only: `(chat_id, user_id)` → devices of a foreign member.
    remote_devices: HashMap<(String, String), Vec<RemoteDevice>>,
}

#[derive(Default)]
pub struct FederatedCallState {
    inner: Mutex<Inner>,
}

impl FederatedCallState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn active_room_count(&self) -> usize {
        self.lock()
            .sessions
            .keys()
            .map(|(chat, _)| chat)
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    /// Remember which local socket represents one device in a remote SFU room.
    pub fn register(&self, chat_id: &str, device_id: &str, session_id: &str) {
        let key = (chat_id.to_string(), device_id.to_string());
        let mut inner = self.lock();
        if let Some(previous) = inner.sessions.insert(key.clone(), session_id.to_string()) {
            if let Some(rooms) = inner.by_session.get_mut(&previous) {
                rooms.retain(|room| room != &key);
                if rooms.is_empty() {
                    inner.by_session.remove(&previous);
                }
            }
        }
        inner
            .by_session
            .entry(session_id.to_string())
            .or_default()
            .push(key);
    }

    /// Owner node: remember the home node of a member device that joined the
    /// local SFU with a synthetic `fed:` session id.
    pub fn register_remote(&self, chat_id: &str, user_id: &str, device: RemoteDevice) {
        let mut inner = self.lock();
        let entry = inner
            .remote_devices
            .entry((chat_id.to_string(), user_id.to_string()))
            .or_default();
        if !entry.contains(&device) {
            entry.push(device);
        }
    }

    /// Owner node: every device of `user_id` that lives on another node.
    pub fn remotes_for_user(&self, chat_id: &str, user_id: &str) -> Vec<RemoteDevice> {
        self.lock()
            .remote_devices
            .get(&(chat_id.to_string(), user_id.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    /// Claim a single eviction even when a kick races the SFU notification.
    pub fn take_remote(
        &self,
        chat_id: &str,
        node_id: &str,
        device_id: &str,
    ) -> Option<RemoteDevice> {
        let mut inner = self.lock();
        let mut result = None;
        inner.remote_devices.retain(|(chat, _), devices| {
            if chat == chat_id {
                if let Some(i) = devices
                    .iter()
                    .position(|d| d.node_id == node_id && d.device_id == device_id)
                {
                    result = Some(devices.swap_remove(i));
                }
            }
            !devices.is_empty()
        });
        result
    }

    /// Owner node: drop one remote device (it left or was evicted).
    pub fn remove_remote(&self, chat_id: &str, device_id: &str) {
        let mut inner = self.lock();
        inner.remote_devices.retain(|(chat, _), devices| {
            if chat == chat_id {
                devices.retain(|device| device.device_id != device_id);
            }
            !devices.is_empty()
        });
    }

    pub fn session_for(&self, chat_id: &str, device_id: &str) -> Option<String> {
        self.lock()
            .sessions
            .get(&(chat_id.to_string(), device_id.to_string()))
            .cloned()
    }

    pub fn sessions_for_chat(&self, chat_id: &str) -> Vec<String> {
        self.lock()
            .sessions
            .iter()
            .filter(|((chat, _), _)| chat == chat_id)
            .map(|(_, session)| session.clone())
            .collect()
    }

    /// Drop one device from one room and return its socket (if it was there).
    pub fn remove(&self, chat_id: &str, device_id: &str) -> Option<String> {
        let key = (chat_id.to_string(), device_id.to_string());
        let mut inner = self.lock();
        let session = inner.sessions.remove(&key)?;
        if let Some(rooms) = inner.by_session.get_mut(&session) {
            rooms.retain(|room| room != &key);
            if rooms.is_empty() {
                inner.by_session.remove(&session);
            }
        }
        Some(session)
    }

    /// Rooms a socket joined, used when the socket closes.
    pub fn take_session(&self, session_id: &str) -> Vec<(String, String)> {
        let mut inner = self.lock();
        let rooms = inner.by_session.remove(session_id).unwrap_or_default();
        for room in &rooms {
            if inner.sessions.get(room) == Some(&session_id.to_string()) {
                inner.sessions.remove(room);
            }
        }
        rooms
    }

    pub fn set_participants(&self, chat_id: &str, participants: Vec<GroupCallParticipant>) {
        let mut inner = self.lock();
        if participants.is_empty() {
            inner.mirrors.remove(chat_id);
        } else {
            inner.mirrors.insert(chat_id.to_string(), participants);
        }
    }

    pub fn participants(&self, chat_id: &str) -> Vec<GroupCallParticipant> {
        self.lock()
            .mirrors
            .get(chat_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_owner(&self, chat_id: &str, node_id: &str, node_name: &str) {
        self.lock().owners.insert(
            chat_id.to_string(),
            (node_id.to_string(), node_name.to_string()),
        );
    }

    pub fn owner(&self, chat_id: &str) -> Option<(String, String)> {
        self.lock().owners.get(chat_id).cloned()
    }

    pub fn clear(&self, chat_id: &str) {
        let mut inner = self.lock();
        inner.mirrors.remove(chat_id);
        inner.owners.remove(chat_id);
        inner.remote_devices.retain(|(chat, _), _| chat != chat_id);
        let removed: Vec<(String, String)> = inner
            .sessions
            .keys()
            .filter(|(chat, _)| chat == chat_id)
            .cloned()
            .collect();
        for key in removed {
            if let Some(session) = inner.sessions.remove(&key) {
                if let Some(rooms) = inner.by_session.get_mut(&session) {
                    rooms.retain(|room| room != &key);
                    if rooms.is_empty() {
                        inner.by_session.remove(&session);
                    }
                }
            }
        }
    }
}
