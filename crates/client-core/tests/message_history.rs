//! Regression tests for the native (Windows/Android) history window.
//!
//! 0.1.6 read the *head* of the chat (`ORDER BY created_at ASC ... LIMIT 500`),
//! so once a chat held more than 500 rows every freshly sent message fell outside
//! the window: the bubble vanished for its author right after `reloadChat`, while
//! the peer still received it. The web engine always sliced the tail, which is why
//! only the Tauri builds were affected.
//!
//! These tests cross the pagination limit, send a fast concurrent burst, then a
//! slow exchange, and finally re-open the profile from SQLite.

use messeger_client_core::{Engine, EngineConfig, EngineEvent, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use std::collections::HashSet;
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

/// A locally stored “old history” row. `insert_synced_message` writes it with a
/// confirmed status, exactly like a row pulled from the relay.
fn fixture(chat_id: &str, sender_id: &str, seq: i64, body: &str, created_at: i64) -> MessageView {
    MessageView {
        id: format!("fixture-{seq}"),
        chat_id: chat_id.to_string(),
        sender_id: sender_id.to_string(),
        is_mine: false,
        kind: "text".to_string(),
        media_kind: None,
        body: Some(body.to_string()),
        media_id: None,
        created_at,
        seq,
        status: "sent".to_string(),
        media_state: "none".to_string(),
        media_mime: None,
        media_size: None,
        media_duration_ms: None,
        encrypted: false,
        decrypt_error: None,
        reply_to_message_id: None,
        edited_at: None,
        deleted: false,
        reactions: Vec::new(),
        media_name: None,
        media_protected: false,
        forwarded_from: None,
        requires_update: false,
        thread_root_id: None,
        comments_count: 0,
        views_count: 0,
        file_downloaded: false,
        file_saved_name: None,
        album_id: None,
        media_width: None,
        media_height: None,
    }
}

/// Wait until the local store holds a row with this body (live WS delivery).
async fn wait_for_body(engine: &Engine, chat_id: &str, body: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let found = engine
            .messages(chat_id, 500)
            .expect("local history")
            .iter()
            .any(|m| m.body.as_deref() == Some(body));
        if found {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "message {body:?} never reached the peer"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn long_chat_window_keeps_fresh_outgoing_messages_visible() {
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
    let mut bob_events = bob.subscribe();
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let online = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(event) = bob_events.recv().await {
            if let EngineEvent::Connection { online: true } = event {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(online, "bob's websocket connects");

    let chat = alice.create_chat("bob").await.expect("direct chat");
    bob.sync_all().await.expect("bob sync");
    let alice_id = alice.current_user().expect("alice me").id;
    let bob_id = bob.current_user().expect("bob me").id;

    // Both profiles already hold more rows than the 500-message UI window.
    let base = messeger_shared::now_ms() - 1_000_000;
    for store in [alice.db(), bob.db()] {
        for n in 0..600i64 {
            let sender = if n % 2 == 0 { &alice_id } else { &bob_id };
            store
                .insert_synced_message(&fixture(
                    &chat.id,
                    sender,
                    n + 1,
                    &format!("old {n}"),
                    base + n,
                ))
                .expect("fixture row");
        }
    }

    // The tail, not the head, must be selected once the chat is that long.
    let tail = alice.messages(&chat.id, 40).expect("tail window");
    assert_eq!(tail.len(), 40, "the window is capped by `limit`");
    assert!(
        tail.iter().any(|m| m.body.as_deref() == Some("old 599")),
        "the newest stored rows are inside the window"
    );
    assert!(
        !tail.iter().any(|m| m.body.as_deref() == Some("old 0")),
        "the oldest rows must not push fresh ones out of the window"
    );

    // A new outgoing message must be the last row of the opened chat.
    let fresh = alice
        .send_text(&chat.id, "свежее после серии", None)
        .await
        .expect("fresh send");
    let open = alice.open_chat(&chat.id).expect("open chat");
    assert_eq!(open.len(), 500, "the UI window stays capped");
    assert_eq!(
        open.last().map(|m| m.id.as_str()),
        Some(fresh.id.as_str()),
        "the just-sent message must be the newest bubble"
    );

    // The peer receives it live and keeps it after its own reload.
    wait_for_body(&bob, &chat.id, "свежее после серии").await;
    let bob_open = bob.open_chat(&chat.id).expect("bob open chat");
    assert!(
        bob_open.iter().any(|m| m.id == fresh.id),
        "the receiving side keeps the message in its window too"
    );

    // A full restart re-reads the same rows from SQLite (the auto-heal path).
    alice.shutdown();
    drop(alice);
    let reloaded = engine(alice_dir.path(), "alice", url);
    reloaded
        .restore_session()
        .await
        .expect("restore session")
        .expect("session present");
    let after_reload = reloaded.open_chat(&chat.id).expect("open after reload");
    assert!(
        after_reload.iter().any(|m| m.id == fresh.id),
        "the message survives a full history reload from SQLite"
    );
}

#[tokio::test]
async fn fast_burst_then_slow_exchange_keeps_every_message() {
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
    let mut bob_events = bob.subscribe();
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let online = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(event) = bob_events.recv().await {
            if let EngineEvent::Connection { online: true } = event {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(online, "bob's websocket connects before the burst");

    let chat = alice.create_chat("bob").await.expect("direct chat");
    bob.sync_all().await.expect("bob sync");

    // A fast burst: all sends race against each other on the same engine.
    let mut expected: Vec<String> = Vec::new();
    let alice_ref = &alice;
    let chat_id = chat.id.as_str();
    let burst = futures_util::future::join_all((0..120).map(|i| {
        let body = format!("burst {i}");
        async move {
            let sent = alice_ref
                .send_text(chat_id, &body, None)
                .await
                .expect("burst send");
            (sent.id, body)
        }
    }))
    .await;
    for (id, body) in burst {
        expected.push(id);
        wait_for_body(&bob, &chat.id, &body).await;
    }

    // Then a slow, alternating exchange in both directions.
    for i in 0..10 {
        let from_alice = format!("slow a{i}");
        let sent = alice
            .send_text(&chat.id, &from_alice, None)
            .await
            .expect("alice slow send");
        expected.push(sent.id);
        wait_for_body(&bob, &chat.id, &from_alice).await;

        let from_bob = format!("slow b{i}");
        let sent = bob
            .send_text(&chat.id, &from_bob, None)
            .await
            .expect("bob slow send");
        expected.push(sent.id);
        wait_for_body(&alice, &chat.id, &from_bob).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let expected: HashSet<String> = expected.into_iter().collect();
    for (who, who_engine) in [("alice", &alice), ("bob", &bob)] {
        let open = who_engine.open_chat(&chat.id).expect("open chat");
        let ids: HashSet<String> = open.iter().map(|m| m.id.clone()).collect();
        assert_eq!(
            ids.len(),
            open.len(),
            "{who}: an optimistic row was merged twice"
        );
        let missing: Vec<_> = expected.difference(&ids).cloned().collect();
        assert!(
            missing.is_empty(),
            "{who}: {} messages missing from the feed: {missing:?}",
            missing.len()
        );
    }

    // Reload both profiles from SQLite, as the app would after a restart.
    alice.shutdown();
    bob.shutdown();
    drop(alice);
    drop(bob);
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url);
    for engine in [&alice, &bob] {
        engine
            .restore_session()
            .await
            .expect("restore session")
            .expect("session present");
        let open = engine.open_chat(&chat.id).expect("open after reload");
        let ids: HashSet<String> = open.iter().map(|m| m.id.clone()).collect();
        let missing: Vec<_> = expected.difference(&ids).cloned().collect();
        assert!(
            missing.is_empty(),
            "after a restart {} messages are gone: {missing:?}",
            missing.len()
        );
    }
}
