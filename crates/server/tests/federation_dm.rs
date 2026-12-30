//! Stage 2B — federated end-to-end direct messages between two nodes.
//!
//! The transport of stage 2A is already pinned in `federation_s2s.rs`. These
//! tests cover what 2B adds on top of it:
//!
//! * `name@node` resolution follows the federation policy (`off`, `allowlist`,
//!   `open`, `blocked`) and a local handle never leaves the home node;
//! * a real X25519/XChaCha20 envelope crosses the node boundary untouched: both
//!   DBs only ever see ciphertext and each side decrypts with its own device
//!   identity;
//! * a valid signature is not enough — a payload that claims another origin is
//!   refused as a spoofed sender;
//! * the outbox delivers a queued message after the peer node restarts;
//! * media bytes are proxied over S2S, verified by BLAKE3, cached locally and
//!   acknowledged; the sender's permanent store keeps its copy under the node's
//!   retention policy (stage 2D replaced the hard delete-on-ack).

include!("common/federated_pair.rs");
const EVENTS_PATH: &str = "/api/federation/v1/events";
const PING_PATH: &str = "/api/federation/v1/ping";
use messeger_server::federation::EVENT_DM_MESSAGE;

fn trust_state(target: &AppState, node_id: &str, state: &str) {
    let mut peer = target
        .db
        .federation_peer_by_node_id(node_id)
        .expect("query peer")
        .expect("peer exists");
    peer.trust_state = state.to_string();
    peer.updated_at = now_ms();
    target
        .db
        .upsert_federation_peer(&peer)
        .expect("update peer");
}

fn db_contains(dir: &Path, needle: &[u8]) -> bool {
    for name in ["server.db", "server.db-wal"] {
        let path = dir.join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.windows(needle.len()).any(|window| window == needle) {
            return true;
        }
    }
    false
}

fn decrypt_text(
    identity: &IdentityKeys,
    envelope: &E2eEnvelope,
    chat_id: &str,
    me: &str,
    device: &str,
) -> String {
    let plain = identity
        .decrypt(envelope, chat_id, me, device)
        .expect("decrypt envelope");
    serde_json::from_slice::<MessagePayload>(&plain)
        .expect("payload json")
        .body
}

#[tokio::test]
async fn resolve_follows_policy_and_returns_remote_keys() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let port_a = free_port();
    let port_b = free_port();
    // The peer node is `open` so the allowlist node can reach it before the
    // administrator approves anything: only the sender's policy is under test.
    let a = spawn(dir_a.path(), FederationMode::Allowlist, port_a).await;
    let b = spawn(dir_b.path(), FederationMode::Open, port_b).await;
    let client = reqwest::Client::new();
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;

    // 1. Unknown peer in `allowlist`: refused before any network call.
    let response = resolve_response(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_not_allowed");

    // 2. Approve the peer, then the same handle resolves with its device keys.
    allow_peer(&a.state, &b);
    let info = resolve_ok(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    assert!(!info.local);
    assert_eq!(info.node_id, b.node_id());
    assert_eq!(info.node_name, b.state.config.node_name);
    assert_eq!(info.canonical_handle, format!("bob@{}", b.node_id()));
    assert_eq!(info.user.username, format!("bob@{}", b.node_id()));
    assert_eq!(info.user.display_name, "bob display");
    let device = info
        .devices
        .iter()
        .find(|device| device.device_id == bob.device_id)
        .expect("bob device is published");
    assert_eq!(
        device.public_key.as_deref(),
        Some(bob.identity.public_b64().as_str())
    );

    // The same identity is reachable by URL: `name@http://host:port`.
    let by_url = resolve_ok(&client, &a, &alice.login.token, &format!("bob@{}", b.base)).await;
    assert_eq!(by_url.canonical_handle, format!("bob@{}", b.node_id()));

    // 3. An unknown account on a reachable node is a clear 404.
    let response = resolve_response(
        &client,
        &a,
        &alice.login.token,
        &format!("ghost@{}", b.node_id()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(error_code(response).await, "federation_user_not_found");

    // 4. Local handles resolve locally, including the explicit own-node form.
    let local = resolve_ok(&client, &a, &alice.login.token, "alice").await;
    assert!(local.local);
    assert_eq!(local.canonical_handle, format!("alice@{}", a.node_id()));
    let local = resolve_ok(
        &client,
        &a,
        &alice.login.token,
        &format!("alice@{}", a.node_id()),
    )
    .await;
    assert!(local.local);

    // 5. A blocked peer is final, even though it is in the allowlist.
    trust_state(&a.state, &b.node_id(), federation::TRUST_BLOCKED);
    let response = resolve_response(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_peer_blocked");

    // 6. `off` never resolves a remote handle.
    let dir_off = tempfile::tempdir().expect("dir off");
    let off = spawn(dir_off.path(), FederationMode::Off, free_port()).await;
    let carol = register(&client, &off, "carol").await;
    let response = resolve_response(
        &client,
        &off,
        &carol.login.token,
        &format!("bob@{}", b.base),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_disabled");

    // 7. `open` discovers and pins an unknown node as `tofu` on first use.
    let dir_open = tempfile::tempdir().expect("dir open");
    let open = spawn(dir_open.path(), FederationMode::Open, free_port()).await;
    let dave = register(&client, &open, "dave").await;
    let info = resolve_ok(
        &client,
        &open,
        &dave.login.token,
        &format!("bob@{}", b.base),
    )
    .await;
    assert_eq!(info.canonical_handle, format!("bob@{}", b.node_id()));
    let peer = open
        .state
        .db
        .federation_peer_by_node_id(&b.node_id())
        .expect("query peer")
        .expect("discovered peer is pinned");
    assert_eq!(peer.trust_state, federation::TRUST_TOFU);
    assert_eq!(peer.base_url, b.base);
}

#[tokio::test]
async fn bidirectional_e2e_messages_are_ciphertext_only() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;

    // Alice opens the chat through a canonical `name@node` handle.
    let chat = create_remote_chat(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    assert!(
        chat.id.starts_with("fed-"),
        "deterministic chat id: {}",
        chat.id
    );
    assert_eq!(chat.peer_node_id.as_deref(), Some(b.node_id().as_str()));
    assert!(chat.peer_node_name.is_some());
    assert_eq!(chat.request_state, "outgoing_request");

    let keys = member_keys(&client, &a, &alice.login.token, &chat.id).await;
    assert_eq!(keys.len(), 2, "alice + shadow bob");
    let text = "привет через два узла";
    let envelope = encrypt(&chat.id, text, &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, envelope.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent: MessageDto = response.json().await.expect("sent json");
    assert!(
        sent.body.is_none(),
        "a federated message is never plaintext"
    );

    // Node B receives the opaque envelope; the chat id and message id are kept.
    let delivered = wait_until(15, || async {
        let list = messages(&client, &b, &bob.login.token, &chat.id).await;
        list.len() == 1
    })
    .await;
    assert!(delivered, "the outbox must deliver dm.message");
    let received = messages(&client, &b, &bob.login.token, &chat.id).await;
    let received = &received[0];
    assert_eq!(received.id, sent.id);
    assert!(received.body.is_none());
    assert_ne!(received.sender_id, bob.login.user.id);
    assert_eq!(
        received.e2e.as_ref().expect("envelope stored").ciphertext,
        envelope.ciphertext
    );

    // The receiving node lists the same deterministic chat with the A badge.
    let b_chats = chats(&client, &b, &bob.login.token).await;
    let b_chat = b_chats
        .iter()
        .find(|chat_row| chat_row.id == chat.id)
        .expect("bob sees the chat");
    assert_eq!(b_chat.peer_node_id.as_deref(), Some(a.node_id().as_str()));
    assert_eq!(
        b_chat.request_state, "incoming_request",
        "a stranger lands in the quiet «Запросы» folder"
    );

    // Bob decrypts with his own device identity.
    assert_eq!(
        decrypt_text(
            &bob.identity,
            received.e2e.as_ref().expect("envelope"),
            &chat.id,
            &bob.login.user.id,
            &bob.device_id
        ),
        text
    );

    // The introduction is not a conversation yet: Bob must accept before he
    // can answer.
    let accepted = accept_request(&client, &b, &bob.login.token, &chat.id).await;
    assert_eq!(accepted.request_state, "none");
    let unlocked = wait_until(15, || async {
        chats(&client, &a, &alice.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "the accept decision must unlock the initiator");

    // Reply: Bob encrypts for Alice's device, the same chat id travels back.
    let b_keys = member_keys(&client, &b, &bob.login.token, &chat.id).await;
    let reply_text = "ответ с другого узла";
    let reply = encrypt(&chat.id, reply_text, &recipients(&b_keys, &alice.device_id));
    let response = send_envelope(&client, &b, &bob.login.token, &chat.id, reply).await;
    assert_eq!(response.status(), StatusCode::OK);

    let delivered = wait_until(15, || async {
        let list = messages(&client, &a, &alice.login.token, &chat.id).await;
        list.len() == 2
    })
    .await;
    assert!(delivered, "the reply must reach node A");
    let a_messages = messages(&client, &a, &alice.login.token, &chat.id).await;
    let reply_on_a = a_messages
        .iter()
        .find(|message| message.id != sent.id)
        .expect("reply is stored on A");
    assert!(reply_on_a.body.is_none());
    assert_eq!(
        decrypt_text(
            &alice.identity,
            reply_on_a.e2e.as_ref().expect("envelope"),
            &chat.id,
            &alice.login.user.id,
            &alice.device_id
        ),
        reply_text
    );

    // Neither side ever wrote the plaintext into its database.
    for text in [text, reply_text] {
        assert!(
            !db_contains(&a.dir, text.as_bytes()),
            "node A stored plaintext `{text}`"
        );
        assert!(
            !db_contains(&b.dir, text.as_bytes()),
            "node B stored plaintext `{text}`"
        );
    }
}

#[tokio::test]
async fn dm_message_from_a_third_node_cannot_claim_another_sender() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Open, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Open, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Open, free_port()).await;
    let client = reqwest::Client::new();
    let bob = register(&client, &b, "bob").await;

    // Node C has a perfectly valid key and is trusted by the open policy, but
    // the payload claims to originate from node A. The signature must not be
    // enough: the event is rejected as a spoofed sender.
    let chat_id = federation::federated_chat_id(
        &format!("alice@{}", a.node_id()),
        &format!("bob@{}", b.node_id()),
    );
    let e2e = encrypt(&chat_id, "я не алиса", &[]);
    let payload = serde_json::json!({
        "sender_node_id": a.node_id(),
        "sender_username": "alice",
        "sender_display_name": "alice display",
        "recipient_username": "bob",
        "chat_id": chat_id,
        "message_id": uuid::Uuid::new_v4().to_string(),
        "kind": "text",
        "created_at": now_ms(),
        "e2e": e2e,
    });
    let envelope = serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "event_type": EVENT_DM_MESSAGE,
        "created_at": now_ms(),
        "payload": payload,
    });
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers = federation::sign_s2s_at(
        &c.state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &c.base,
        now_ms() / 1000,
    );
    let response = headers
        .apply(client.post(format!("{}{EVENTS_PATH}", b.base)))
        .body(body)
        .send()
        .await
        .expect("spoof request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_spoofed_sender");

    // Nothing was consumed and no chat was created for the forged identity.
    assert_eq!(
        b.state.db.federation_inbox_count().expect("inbox"),
        0,
        "a rejected spoof must not touch the inbox"
    );
    let b_chats = chats(&client, &b, &bob.login.token).await;
    assert!(b_chats.is_empty(), "no chat from a spoofed sender");
}

#[tokio::test]
async fn queued_dm_delivers_after_peer_restart() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let port_b = free_port();
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, port_b).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;

    let chat = create_remote_chat(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    let keys = member_keys(&client, &a, &alice.login.token, &chat.id).await;
    let b_id = b.node_id();

    // The peer goes down before the message exists.
    b.abort();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let text = "сообщение, пока узел лежал";
    let envelope = encrypt(&chat.id, text, &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, envelope).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the sending node stores and queues without the peer"
    );

    let queued = wait_until(10, || async {
        a.state
            .db
            .federation_outbox_stats()
            .map(|stats| stats.pending >= 1)
            .unwrap_or(false)
    })
    .await;
    assert!(queued, "the message must wait in the outbox");
    let sent = messages(&client, &a, &alice.login.token, &chat.id).await;
    let id = &sent[0].id;
    let delivery = |token: &str| {
        client
            .post(format!("{}/api/federation/delivery", a.base))
            .bearer_auth(token)
            .json(&serde_json::json!({"chat_id": chat.id, "message_ids": [id]}))
    };
    let status = || async {
        delivery(&alice.login.token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    assert!(matches!(
        status().await["states"][id].as_str(),
        Some("pending" | "retry")
    ));
    let other = register(&client, &a, "other").await;
    assert_eq!(
        delivery(&other.login.token).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Restart on the same port and data dir: the identity and the DB persist.
    let b = spawn(dir_b.path(), FederationMode::Allowlist, port_b).await;
    assert_eq!(b.node_id(), b_id);

    let delivered = wait_until(20, || async {
        let list = messages(&client, &b, &bob.login.token, &chat.id).await;
        list.len() == 1
    })
    .await;
    assert!(delivered, "the outbox must deliver after the peer returns");
    assert!(wait_until(5, || async { status().await["states"][id] == "delivered" }).await);
    let list = messages(&client, &b, &bob.login.token, &chat.id).await;
    assert!(list[0].body.is_none());
    assert_eq!(
        decrypt_text(
            &bob.identity,
            list[0].e2e.as_ref().expect("envelope"),
            &chat.id,
            &bob.login.user.id,
            &bob.device_id
        ),
        text
    );
    assert_eq!(b.state.db.federation_inbox_count().expect("inbox"), 1);
}

#[tokio::test]
async fn federated_blob_is_proxied_verified_and_acknowledged() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    exchange_media(client, &a, &b, &alice, &bob).await;
}

#[tokio::test]
async fn policy_toggle_preserves_only_approved_peers_and_respects_revocation() {
    let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
    let a = spawn(dirs[0].path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dirs[1].path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dirs[2].path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    let admin = claim_admin(&client, &a).await;
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    allow_peer(&a.state, &c);
    trust_state(&a.state, &c.node_id(), "blocked");
    let mode = |value: &str| {
        client
            .patch(format!("{}/api/admin/policies", a.base))
            .bearer_auth(&admin)
            .json(&serde_json::json!({"federation_policy":value}))
    };
    let peer = |id: &str| a.state.db.federation_peer_by_node_id(id).unwrap().unwrap();
    let permitted = |id: &str| federation::enforce_outbound_policy(&a.state, &peer(id)).is_ok();
    mode("disabled")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(!permitted(&b.node_id()));
    a.state
        .db
        .enqueue_federation_event(
            "queued-off",
            &b.node_id(),
            "federation.echo",
            "{}",
            now_ms(),
            now_ms(),
        )
        .unwrap();
    mode("allowlist")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(permitted(&b.node_id()));
    assert!(!permitted(&c.node_id()));
    assert!(
        wait_until(5, || async {
            b.state
                .db
                .federation_event_seen(&a.node_id(), "queued-off")
                .unwrap()
        })
        .await
    );
    client
        .delete(format!("{}/api/admin/federation/rules", a.base))
        .bearer_auth(&admin)
        .json(&serde_json::json!({"target":b.node_id()}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    for policy in ["disabled", "allowlist"] {
        mode(policy)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(!permitted(&b.node_id()));
    }

    // A broad host rule does not override a pinned block. Simulate an old
    // address on record, then resolve the same identity at its current URL.
    let mut blocked = peer(&c.node_id());
    blocked.base_url = format!("http://127.0.0.1:{}", free_port());
    a.state.db.upsert_federation_peer(&blocked).unwrap();
    client
        .post(format!("{}/api/admin/federation/rules", a.base))
        .bearer_auth(&admin)
        .json(&serde_json::json!({"target":"127.0.0.1", "rule_type":"allow"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let response = resolve_response(&client, &a, &admin, &format!("user@{}", c.base)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(peer(&c.node_id()).trust_state, federation::TRUST_BLOCKED);
    assert_eq!(peer(&c.node_id()).base_url, blocked.base_url);
}

#[tokio::test]
async fn ping_still_works_beside_the_dm_routes() {
    // Cheap guard against a route collision: the stage 2A handshake must survive
    // the 2B routes on the same router.
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    allow_peer(&b.state, &a);
    let client = reqwest::Client::new();
    let headers = federation::sign_s2s_at(
        &a.state.node,
        "POST",
        PING_PATH,
        b"{}",
        &a.base,
        now_ms() / 1000,
    );
    let response = headers
        .apply(client.post(format!("{}{PING_PATH}", b.base)))
        .body("{}")
        .send()
        .await
        .expect("ping request");
    assert_eq!(response.status(), StatusCode::OK);
}
