//! Stage 8.6: silent device-to-device history sync.
//!
//! An account already online on one device notices when the same account signs
//! in on another device, seals the recent plain-text history directly to that
//! device's X25519 key and parks it on the relay. The new device picks it up
//! within seconds — no passphrase, no “sync” button, no plaintext on the server.

use messeger_client_core::{Engine, EngineConfig, EngineEvent};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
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

#[tokio::test]
async fn new_device_receives_history_automatically() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let pc_dir = tempfile::tempdir().expect("pc dir");
    let phone_dir = tempfile::tempdir().expect("phone dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");

    let pc = engine(pc_dir.path(), "alice_pc", url.clone());
    let phone = engine(phone_dir.path(), "alice_phone", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());

    // Subscribe *before* registering so the very first online event is observed.
    let mut pc_events = pc.subscribe();
    pc.register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");

    // The PC must be connected to the hub to hear “a new own device appeared”.
    let online = tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(event) = pc_events.recv().await {
            if let EngineEvent::Connection { online: true } = event {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(online, "the PC websocket connects");

    let chat = pc.create_chat("bob").await.expect("direct chat");
    let sent = pc
        .send_text(&chat.id, "секретная история для телефона", None)
        .await
        .expect("pc sends");
    assert_eq!(sent.body.as_deref(), Some("секретная история для телефона"));

    // Signing in on a fresh installation publishes a new device key, which the
    // relay broadcasts to the shared chat. The PC reacts by sealing its history.
    let mut phone_events = phone.subscribe();
    phone
        .login("alice", "password-123")
        .await
        .expect("phone login");

    let mut synced = None;
    for _ in 0..60 {
        if let Ok(messages) = phone.messages(&chat.id, 500) {
            if let Some(found) = messages.into_iter().find(|m| {
                m.id == sent.id && m.body.as_deref() == Some("секретная история для телефона")
            }) {
                synced = Some(found);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let merged = synced.expect("the new device received the history automatically");
    assert_eq!(merged.sender_id, sent.sender_id);
    assert!(
        merged.decrypt_error.is_none(),
        "restored plaintext clears the earlier “cannot decrypt” marker"
    );

    // The chat itself was restored too, so the new device shows it in the list.
    let chats = phone.messages(&chat.id, 1).expect("chat is readable");
    assert_eq!(chats.len(), 1, "the chat is present on the new device");

    // Reading the pre-existing relay row without a wrapped key for this brand-new
    // device is expected, not tampering: no red integrity banner on first login.
    let mut banner = None;
    while let Ok(event) = phone_events.try_recv() {
        if let EngineEvent::IntegrityError {
            message_id,
            message,
        } = event
        {
            if message_id == sent.id {
                banner = Some(message);
            }
        }
    }
    assert!(
        banner.is_none(),
        "a new device must not report an integrity failure for history it has not received yet: {banner:?}"
    );
}
