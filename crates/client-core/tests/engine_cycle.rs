//! End-to-end test of the headless client engine against a real relay server:
//! login, chat creation, history sync, text routing, relay upload, recipient
//! download into the local cache and the delivery ack that deletes the blob.

use base64::Engine as _;
use messeger_client_core::{Engine, EngineConfig, EngineEvent};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::MediaKind;
use std::time::Duration;

fn engine(dir: &std::path::Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn wait_message<F>(rx: &mut tokio::sync::broadcast::Receiver<EngineEvent>, pred: F) -> String
where
    F: Fn(&messeger_client_core::MessageView) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for message event");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(EngineEvent::Message(view))) if pred(&view) => return view.id.clone(),
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => panic!("event channel: {e}"),
            Err(_) => panic!("timed out waiting for message event"),
        }
    }
}

async fn wait_media_stored(rx: &mut tokio::sync::broadcast::Receiver<EngineEvent>) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for media_stored");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(EngineEvent::MediaStored { message_id })) => return message_id,
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => panic!("event channel: {e}"),
            Err(_) => panic!("timed out waiting for media_stored"),
        }
    }
}

#[tokio::test]
async fn two_engines_text_and_media_cycle() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(server_dir.path());
    config.port = 0;
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn server");
    let server_url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", server_url.clone());
    let bob = engine(bob_dir.path(), "bob", server_url);

    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");

    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");
    assert!(
        bob.list_chats()
            .expect("chats")
            .iter()
            .any(|c| c.id == chat.id),
        "bob must see the new chat after sync"
    );

    // -- text -------------------------------------------------------------
    let mut rx = bob.subscribe();
    alice
        .send_text(&chat.id, "привет, bob", None)
        .await
        .expect("send text");
    let text_id = wait_message(&mut rx, |m| {
        m.body.as_deref() == Some("привет, bob") && !m.is_mine
    })
    .await;
    assert!(!text_id.is_empty());

    // -- media ------------------------------------------------------------
    let mut rx = bob.subscribe();
    let payload = b"relay-file-payload".to_vec();
    let sent = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "note.txt".to_string(),
            "text/plain".to_string(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");

    let stored_for = wait_media_stored(&mut rx).await;
    assert_eq!(stored_for, sent.id, "bob stored media for Alice's message");

    let received = bob.media_payload(&sent.id).expect("bob payload");
    assert_eq!(received.status, "local", "bob downloaded the blob");
    let raw = base64::engine::general_purpose::STANDARD
        .decode(received.data_b64.expect("base64 data"))
        .expect("decode");
    assert_eq!(raw, payload, "downloaded bytes must match");

    // Desktop IPC path: metadata and raw bytes are separate commands, so the
    // header never drags a base64 copy of the file through JSON.
    let meta = bob.media_payload_meta(&sent.id).expect("bob meta");
    assert_eq!(meta.status, "local");
    assert!(
        meta.data_b64.is_none(),
        "metadata must not carry the payload"
    );
    assert_eq!(meta.size_bytes, payload.len() as i64);
    let bytes = bob
        .media_bytes(&sent.id)
        .expect("bob bytes")
        .expect("cached bytes");
    assert_eq!(bytes, payload, "raw bytes must match the original");

    let unknown = bob
        .media_payload_meta("no-such-message")
        .expect("unknown meta");
    assert_eq!(unknown.status, "missing");
    assert!(bob
        .media_bytes("no-such-message")
        .expect("unknown bytes")
        .is_none());

    // Sender keeps its own copy (Zero-Server: the server blob is gone now).
    let own = alice.media_payload(&sent.id).expect("alice payload");
    assert_eq!(
        own.status, "local",
        "sender copy must survive the relay delete"
    );

    let bob_stats = bob.storage_stats().expect("bob stats");
    assert!(bob_stats.total_bytes >= payload.len() as u64);

    // The text message is in Bob's local history too.
    let history = bob.messages(&chat.id, 100).expect("history");
    assert!(history
        .iter()
        .any(|m| m.body.as_deref() == Some("привет, bob")));
    assert!(history.iter().any(|m| m.id == sent.id));
}
