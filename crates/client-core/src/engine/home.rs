//! A LAN session never handles primary HTTP requests or ClientEvent frames.
use super::*;
use crate::lan::{verify_trusted_node, LanDiscovery, Multicast, SavedAddress, TrustedNode};
use messeger_crypto::valid_node_frame;
use messeger_shared::{CompatibilityStatus, LanSession};
use tokio_tungstenite::tungstenite::Message;

pub(super) fn eligible(state: ConnectionState, attempt: u32) -> bool {
    state == ConnectionState::ServerOutdated
        || (state == ConnectionState::Disconnected && attempt >= 2)
}

#[test]
fn lan_grace_and_version_gate() {
    assert!(!eligible(ConnectionState::Disconnected, 1));
    assert!(eligible(ConnectionState::Disconnected, 2));
    assert!(eligible(ConnectionState::ServerOutdated, 1));
    assert!(!eligible(ConnectionState::ClientOutdated, 100));
}

pub(super) fn unavailable() -> EngineError {
    EngineError::Other(
        crate::i18n::text(
            "Дома доступен текст личных чатов. Обновите ключи чата на основном узле.",
            "Private chat text is available at home. Update chat keys on the primary node.",
        )
        .into(),
    )
}

pub(super) fn cache_keys(db: &ClientDb, chat: &str, keys: &[ChatMemberKey]) {
    if keys.len() != 2 {
        return;
    }
    if let Ok(raw) = serde_json::to_string(keys) {
        let _ = db.conn().execute(
            "INSERT OR REPLACE INTO lan_members(chat_id,fetched,members) VALUES(?,?,?)",
            rusqlite::params![chat, now_ms(), raw],
        );
    }
}

impl Engine {
    pub fn connection_route(&self) -> &'static str {
        if !self.connection_state().is_online() {
            "offline"
        } else if self.lan_active.load(Ordering::SeqCst) {
            "lan_fallback"
        } else {
            "primary"
        }
    }

    pub(super) fn send_home(
        &self,
        chat_id: &str,
        body: &str,
        reply: Option<&str>,
        client_id: Option<&str>,
        generation: u64,
    ) -> Result<MessageView, EngineError> {
        let db = self.db();
        db.ensure_legacy(chat_id)?;
        let me = self.require_me()?.id;
        let chat = db
            .chat(chat_id)?
            .filter(|c| c.kind == "direct" && c.peer_node_id.is_none())
            .ok_or_else(unavailable)?;
        let peer = chat.peer_id.ok_or_else(unavailable)?;
        if db.is_user_blocked(&peer)? {
            return Err(unavailable());
        }
        let raw: String = db
            .conn()
            .query_row(
                "SELECT members FROM lan_members WHERE chat_id=? AND fetched BETWEEN ? AND ?",
                rusqlite::params![chat_id, now_ms() - 86_400_000, now_ms()],
                |r| r.get(0),
            )
            .map_err(|_| unavailable())?;
        let keys: Vec<ChatMemberKey> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
        if keys.len() != 2
            || !keys.iter().any(|k| k.user_id == me)
            || !keys.iter().any(|k| k.user_id == peer)
        {
            return Err(unavailable());
        }
        let recipients = self.recipient_keys(chat_id, &me, keys)?;
        let id = client_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let req = SendTextRequest {
            client_id: Some(id.clone()),
            chat_id: chat_id.into(),
            body: String::new(),
            kind: Some(MessageKind::Text),
            thread_root_id: None,
            reply_to_message_id: reply.map(str::to_owned),
            envelope: Some(encrypt_message(
                &MessagePayload::text(body),
                chat_id,
                &recipients,
            )?),
        };
        let root = self.identity_root_public_key();
        self.check_generation(generation)?;
        db.stage_lan_text(&req, &me, body, Some(&root))?;
        self.emit_message(&id);
        self.emit_chats();
        self.message(&id)?.ok_or_else(unavailable)
    }
}

struct Session {
    ws: HttpsWs,
    scope: LanSession,
    node: TrustedNode,
}

async fn pair(ws: &mut HttpsWs) -> Option<(String, String)> {
    let Message::Text(raw) = ws.next().await?.ok()? else {
        return None;
    };
    serde_json::from_str(&raw).ok()
}

impl Session {
    async fn login(
        base: &str,
        node: &TrustedNode,
        root: &crate::crypto::IdentityRootKey,
        user: &str,
    ) -> Option<Self> {
        verify_trusted_node(base, Some(node)).await.ok()?;
        let mut ws = dial_https_ws(&format!("{}/api/lan/ws", ws_base(base)))
            .await
            .ok()?;
        let nonce = uuid::Uuid::new_v4().to_string();
        ws.send(Message::Text(nonce.clone())).await.ok()?;
        let (challenge, sig) = pair(&mut ws).await?;
        if uuid::Uuid::parse_str(&challenge).ok()?.get_version_num() != 4
            || !valid_node_frame(
                &node.public_key,
                &LanSession::hello(&node.node_id, &nonce, &challenge),
                &sig,
            )
        {
            return None;
        }
        let scope = LanSession::new(&node.node_id, &nonce, &challenge, user);
        let proof = root.sign_bytes(scope.login().as_bytes());
        ws.send(Message::Text(serde_json::to_string(&(user, proof)).ok()?))
            .await
            .ok()?;
        let (ready, sig) = pair(&mut ws).await?;
        if ready != "ready"
            || !valid_node_frame(&node.public_key, &scope.from_node(0, "ready"), &sig)
        {
            return None;
        }
        Some(Self {
            ws,
            scope,
            node: node.clone(),
        })
    }
}

impl WsWorker {
    pub(super) async fn try_home(&mut self) -> bool {
        let Ok(nodes) = self.db.lan_nodes() else {
            return false;
        };
        for node in nodes.into_iter().filter(|n| n.enabled) {
            if node.root != self.root.public_b64() {
                warn!(
                    "[lan] {}",
                    crate::i18n::text("привязка личности устарела", "identity binding is outdated")
                );
                continue;
            }
            for multicast in [false, true] {
                let addresses = if multicast {
                    let pin = node.clone();
                    tokio::task::spawn_blocking(move || Multicast.candidates(&pin))
                        .await
                        .unwrap_or_default()
                } else {
                    SavedAddress.candidates(&node)
                };
                for base in addresses {
                    let login = Session::login(&base, &node, &self.root, &self.me_id);
                    let Ok(Some(session)) =
                        tokio::time::timeout(Duration::from_secs(8), login).await
                    else {
                        warn!(
                            "[lan] {}",
                            crate::i18n::text(
                                "узел недоступен, не прошёл проверку или отклонил привязку",
                                "node is unavailable, failed verification, or rejected the binding"
                            )
                        );
                        continue;
                    };
                    if !self.db.lan_nodes().is_ok_and(|list| list.contains(&node)) {
                        continue;
                    }
                    self.lan_active.store(true, Ordering::SeqCst);
                    self.set_state(ConnectionState::Connected);
                    info!(
                        "[lan] {}",
                        crate::i18n::text("подключён домашний узел", "connected to home node")
                    );
                    let _ = self.events.send(EngineEvent::Connection { online: true });
                    self.prepared = self.home_loop(session).await;
                    self.set_state(ConnectionState::Disconnected);
                    self.lan_active.store(false, Ordering::SeqCst);
                    let _ = self.events.send(EngineEvent::Connection { online: false });
                    info!(
                        "[lan] {}",
                        crate::i18n::text("возврат к основному узлу", "returned to primary node")
                    );
                    return true;
                }
            }
        }
        false
    }

    async fn primary_available(&self) -> TransportWs {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let Ok(info) = fetch_server_info(&self.base).await else {
                continue;
            };
            if info.ws_compatibility(PROTOCOL_VERSION, env!("CARGO_PKG_VERSION"))
                != CompatibilityStatus::Compatible
            {
                continue;
            }
            if let Ok(socket) = self
                .open_socket(&format!("{}/ws", ws_base(&self.base)))
                .await
            {
                return socket;
            }
        }
    }

    async fn home_loop(&self, mut session: Session) -> Option<TransportWs> {
        let primary = self.primary_available();
        tokio::pin!(primary);
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        // The relay is memory-only. Replay the queue for peers that joined late;
        // stage_lan_text suppresses duplicate ids without moving the cursor.
        let mut sent = HashSet::new();
        let mut replay = tokio::time::Instant::now();
        let mut last = tokio::time::Instant::now();
        let (mut outgoing, mut incoming) = (0u64, 0u64);
        loop {
            tokio::select! {
                socket = &mut primary => return Some(socket),
                _ = tick.tick() => {
                    if last.elapsed() > WS_SILENCE_TIMEOUT || !self.db.lan_nodes().ok()?.contains(&session.node) {
                        return None;
                    }
                    if replay.elapsed() >= Duration::from_secs(30) {
                        sent.clear();
                        replay = tokio::time::Instant::now();
                    }
                    for (id, raw) in self.db.lan_queue(&session.node.root).ok()? {
                        if sent.contains(&id) { continue; }
                        if SendTextRequest::lan_text(&raw).is_none() { continue; }
                        outgoing = outgoing.checked_add(1)?;
                        let input = session.scope.from_client(outgoing, &raw);
                        let sig = self.root.sign_bytes(input.as_bytes());
                        let frame = Message::Text(serde_json::to_string(&(raw, sig)).ok()?);
                        tokio::time::timeout(Duration::from_secs(4), session.ws.send(frame)).await.ok()?.ok()?;
                        sent.insert(id);
                    }
                }
                frame = session.ws.next() => {
                    last = tokio::time::Instant::now();
                    match frame?.ok()? {
                        Message::Text(raw) => {
                            let (payload, sig): (String, String) = serde_json::from_str(&raw).ok()?;
                            incoming = incoming.checked_add(1)?;
                            let input = session.scope.from_node(incoming, &payload);
                            if !valid_node_frame(&session.node.public_key, &input, &sig) { return None; }
                            let _ = self.receive_home(&payload);
                        }
                        Message::Ping(_) | Message::Pong(_) => continue,
                        _ => return None,
                    }
                }
            }
        }
    }

    fn receive_home(&self, payload: &str) -> Option<()> {
        let (sender, raw): (String, String) = serde_json::from_str(payload).ok()?;
        let req = SendTextRequest::lan_text(&raw)?;
        let chat = self.db.chat(&req.chat_id).ok()??;
        if chat.kind != "direct"
            || chat.peer_node_id.is_some()
            || chat.peer_id.as_ref() != Some(&sender)
            || self.db.is_user_blocked(&sender).ok()?
        {
            return None;
        }
        let plain = self
            .identity
            .decrypt(
                req.envelope.as_ref()?,
                &req.chat_id,
                &self.me_id,
                &self.device_id,
            )
            .ok()?;
        let msg: MessagePayload = serde_json::from_slice(&plain).ok()?;
        if self
            .db
            .stage_lan_text(&req, &sender, &msg.body, None)
            .ok()?
        {
            self.home_event(req.client_id.as_deref()?)?;
        }
        Some(())
    }

    fn home_event(&self, id: &str) -> Option<()> {
        let view = self.db.message(id).ok()??;
        let _ = self.events.send(EngineEvent::Message(Box::new(view)));
        let _ = self
            .events
            .send(EngineEvent::Chats(self.db.list_chats().ok()?));
        Some(())
    }

    pub(super) fn resume_home_queue(&mut self) {
        let (http, base, token, db, me, events, root) = (
            self.http.clone(),
            self.base.clone(),
            self.token.clone(),
            self.db.clone(),
            self.me_id.clone(),
            self.events.clone(),
            self.root.public_b64(),
        );
        self.catch_up.spawn(async move {
            while let Ok(queue) = db.lan_queue(&root) {
                if queue.is_empty() {
                    break;
                }
                for (id, raw) in queue {
                    let Some(req) = SendTextRequest::lan_text(&raw) else {
                        continue;
                    };
                    let Ok(resp) = http
                        .post(endpoint(&base, "/api/messages"))
                        .bearer_auth(&token)
                        .json(&req)
                        .send()
                        .await
                    else {
                        break;
                    };
                    let Ok(dto) = parse_json::<MessageDto>(resp).await else {
                        continue;
                    };
                    if dto.id != id || dto.chat_id != req.chat_id || dto.sender_id != me {
                        continue;
                    }
                    if db.upsert_message(&dto, &me, None, None, false).is_ok() {
                        let _ = db.lan_ack(&id);
                        if let Ok(Some(view)) = db.message(&id) {
                            let _ = events.send(EngineEvent::Message(Box::new(view)));
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });
    }
}
