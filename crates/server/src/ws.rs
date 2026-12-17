//! WebSocket fan-out hub.
//!
//! One user may have several live sockets (one per login session / device), so
//! the hub is keyed by connection id and tracks the session behind each socket.
//! That is what makes per-session revocation possible: the relay can send
//! `SessionRevoked` to exactly the revoked device and drop its queue, which
//! makes the socket loop exit immediately.

use messeger_shared::{PresenceStatus, ServerEvent};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

const SOCKET_QUEUE_CAPACITY: usize = 256;

struct Conn {
    user_id: String,
    session_id: String,
    tx: broadcast::Sender<Arc<ServerEvent>>,
    /// Presence reported by this socket. A fresh connection starts `online`:
    /// 0.6.0 clients never send `SetPresence` and must stay online.
    presence: PresenceStatus,
}

#[derive(Default)]
pub struct Hub {
    inner: Mutex<HashMap<String, Conn>>,
    next_id: AtomicU64,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a connection and take its outbound queue. Returns the
    /// connection id used for [`Hub::unregister`].
    pub fn register(
        &self,
        user_id: &str,
        session_id: &str,
    ) -> (String, broadcast::Receiver<Arc<ServerEvent>>) {
        // A single receiver per socket. Lagged forces reconnect and history sync.
        let (tx, rx) = broadcast::channel(SOCKET_QUEUE_CAPACITY);
        let conn_id = format!(
            "{}-{}",
            self.next_id.fetch_add(1, Ordering::Relaxed),
            user_id
        );
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(
            conn_id.clone(),
            Conn {
                user_id: user_id.to_string(),
                session_id: session_id.to_string(),
                tx,
                presence: PresenceStatus::Online,
            },
        );
        (conn_id, rx)
    }

    pub fn unregister(&self, conn_id: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(conn_id);
    }

    /// Deliver to every live socket of `user_id` (all devices of that account).
    pub fn send(&self, user_id: &str, event: &ServerEvent) {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for conn in map.values() {
            if conn.user_id == user_id {
                let _ = conn.tx.send(Arc::new(event.clone()));
            }
        }
    }

    /// Deliver to every live socket of `user_id` except `session_id` (used to
    /// mirror the sender's own message to its other devices).
    pub fn send_except_session(&self, user_id: &str, session_id: &str, event: &ServerEvent) {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for conn in map.values() {
            if conn.user_id == user_id && conn.session_id != session_id {
                let _ = conn.tx.send(Arc::new(event.clone()));
            }
        }
    }

    /// Deliver to the live sockets of exactly one login session (one device).
    /// Used for per-peer group-call signalling: an SFU room keys peers by
    /// `(chat_id, session_id)`, so a frame must reach only that device.
    pub fn send_to_session(&self, session_id: &str, event: &ServerEvent) {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for conn in map.values() {
            if conn.session_id == session_id {
                let _ = conn.tx.send(Arc::new(event.clone()));
            }
        }
    }

    /// Deliver to the other devices of a user that just handled a call invite.
    pub fn send_user_except_session(&self, user_id: &str, session_id: &str, event: &ServerEvent) {
        self.send_except_session(user_id, session_id, event);
    }

    /// Send `event` to the sockets of one session and close them by dropping
    /// their senders (the receiver drains the queue, then ends).
    pub fn revoke_session(&self, session_id: &str, event: &ServerEvent) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, conn| {
            if conn.session_id == session_id {
                let _ = conn.tx.send(Arc::new(event.clone()));
                false
            } else {
                true
            }
        });
    }

    /// Close every socket of `user_id` except `keep_session_id`.
    pub fn revoke_user_except(&self, user_id: &str, keep_session_id: &str, event: &ServerEvent) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, conn| {
            if conn.user_id == user_id && conn.session_id != keep_session_id {
                let _ = conn.tx.send(Arc::new(event.clone()));
                false
            } else {
                true
            }
        });
    }

    pub fn broadcast_except(&self, user_ids: &[String], except: Option<&str>, event: &ServerEvent) {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        for id in user_ids {
            if Some(id.as_str()) == except {
                continue;
            }
            for conn in map.values() {
                if &conn.user_id == id {
                    let _ = conn.tx.send(Arc::new(event.clone()));
                }
            }
        }
    }

    pub fn is_online(&self, user_id: &str) -> bool {
        self.presence(user_id).is_online()
    }

    /// Aggregated presence of one account across every live socket.
    ///
    /// Priority is `online` > `away` > `offline`: a PC in the tray keeps the
    /// account online even while the phone socket is hidden, and an idle PC
    /// only downgrades the account to `away` when no session is active.
    pub fn presence(&self, user_id: &str) -> PresenceStatus {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut best = PresenceStatus::Offline;
        for conn in map.values() {
            if conn.user_id != user_id {
                continue;
            }
            match conn.presence {
                PresenceStatus::Online => return PresenceStatus::Online,
                PresenceStatus::Away => best = PresenceStatus::Away,
                PresenceStatus::Offline => {}
            }
        }
        best
    }

    /// Update the presence reported by exactly one socket. The aggregated
    /// account status changes only if this was the deciding session.
    pub fn set_conn_presence(&self, conn_id: &str, status: PresenceStatus) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(conn) = map.get_mut(conn_id) {
            conn.presence = status;
        }
    }

    /// Whether a particular login session (one device) still has a live socket.
    /// Blind pushes skip devices that are already connected.
    pub fn is_session_online(&self, session_id: &str) -> bool {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.values().any(|conn| conn.session_id == session_id)
    }
}

#[tokio::test]
async fn wave2c_slow_socket() {
    let hub = Hub::new();
    let (_, mut slow) = hub.register("user", "slow");
    let (_, mut fast) = hub.register("user", "fast");
    for _ in 0..=SOCKET_QUEUE_CAPACITY {
        hub.send("user", &ServerEvent::Pong);
        assert!(matches!(*fast.recv().await.unwrap(), ServerEvent::Pong));
    }
    assert!(matches!(
        slow.recv().await,
        Err(broadcast::error::RecvError::Lagged(_))
    ));
}
