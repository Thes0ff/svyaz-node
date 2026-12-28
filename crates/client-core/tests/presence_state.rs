//! Presence state on the client side.
//!
//! The relay pushes presence over the WebSocket, but the same information also
//! arrives inside `list_chats` snapshots. A snapshot generated before a live
//! event could land after it and overwrite the newer state, which is exactly how
//! the header ended up saying “был(а) в сети … назад” during an active
//! conversation. This test drives two real engines against a real relay.

use messeger_client_core::{ConnectionState, Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{now_ms, ChatDto, ChatKind, ChatMemberRole, PresenceStatus};
use std::path::Path;
use std::time::Duration;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn wait_online(engine: &Engine) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if engine.connection_state() == ConnectionState::Connected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "websocket never came online"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn stale_dto(chat_id: &str, peer_id: &str, seen_at: i64) -> ChatDto {
    ChatDto {
        id: chat_id.to_string(),
        kind: ChatKind::Direct,
        title: "bob".to_string(),
        peer_id: Some(peer_id.to_string()),
        peer_username: None,
        peer_node_id: None,
        peer_node_name: None,
        owner_node_id: None,
        owner_node_name: None,
        created_at: 0,
        last_message_at: 0,
        last_message: None,
        last_message_sender_id: None,
        unread: 0,
        role: ChatMemberRole::Member,
        peer_online: false,
        peer_presence_status: None,
        peer_last_seen_at: Some(seen_at),
        pinned_message_id: None,
        avatar_id: None,
        avatar_hash: None,
        description: None,
        last_read_seq: 0,
        cleared_before_seq: 0,
        peer_read_seq: 0,
        is_channel: false,
        comments_enabled: false,
        is_official: false,
        request_state: "none".to_string(),
    }
}

async fn wait_for<F: Fn() -> bool>(what: &str, check: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if check() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn live_presence_survives_stale_snapshots_and_is_refreshed_by_activity() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());

    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    wait_online(&bob).await;

    let chat = alice.create_chat("bob").await.expect("direct chat");
    bob.sync_all().await.expect("bob sync");
    let bob_id = bob.current_user().expect("bob me").id;

    // The snapshot attached to create_chat decorates live presence: bob's
    // socket is up, so alice must already see him online.
    let current = alice.db().chat(&chat.id).expect("chat").expect("row");
    assert!(
        current.peer_online,
        "bob is online right after the chat exists"
    );
    let current_seen = current.peer_last_seen_at.expect("peer seen");

    // A `list_chats` response generated *before* bob connected still says
    // “offline, seen long ago”. Applying it must not clobber the live state.
    let stale = stale_dto(&chat.id, &bob_id, current_seen - 60_000);
    alice.db().upsert_chat(&stale).expect("stale snapshot");
    let after = alice.db().chat(&chat.id).expect("chat").expect("row");
    assert!(
        after.peer_online,
        "a stale snapshot must not mark an online peer offline"
    );
    assert!(
        after.peer_last_seen_at.unwrap_or(0) >= current_seen,
        "last_seen_at stays monotonic"
    );

    // Make the stored state deliberately stale, then let bob type: the live
    // typing frame must clear “был(а) в сети … назад”.
    alice
        .db()
        .set_chat_presence(&bob_id, false, now_ms(), Some(PresenceStatus::Offline))
        .expect("force offline");
    assert!(!alice.db().chat(&chat.id).unwrap().unwrap().peer_online);

    bob.send_typing(&chat.id, true).expect("send typing");
    wait_for("typing to mark the peer online", || {
        alice
            .db()
            .chat(&chat.id)
            .ok()
            .flatten()
            .map(|chat| chat.peer_online)
            .unwrap_or(false)
    })
    .await;

    // A fresh message is activity too: `last_seen_at` jumps to its timestamp.
    let message = bob
        .send_text(&chat.id, "живое сообщение", None)
        .await
        .expect("send text");
    wait_for("the fresh message to refresh last_seen_at", || {
        alice
            .db()
            .chat(&chat.id)
            .ok()
            .flatten()
            .and_then(|chat| chat.peer_last_seen_at)
            .map(|seen| seen >= message.created_at)
            .unwrap_or(false)
    })
    .await;

    // The `NewMessage` frame carries a fresh chat snapshot. A raw server row
    // used to say `peer_online: false`, so every delivered message silently
    // marked the sender offline for the recipient. The decorated snapshot must
    // preserve the live status.
    let after_message = alice.db().chat(&chat.id).unwrap().unwrap();
    assert!(
        after_message.peer_online,
        "a delivered message must not mark its online sender offline"
    );
    assert_eq!(
        after_message.peer_presence_status,
        Some(PresenceStatus::Online),
        "the chat snapshot keeps the aggregated status"
    );
}
