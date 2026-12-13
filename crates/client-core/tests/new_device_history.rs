//! Audit 0.1.3: a new device signed in with an ordinary password login.
//!
//! * History written before the device existed is readable right away: in the
//!   default privacy mode the login fetches the account escrow and uses it as a
//!   decryption fallback (messages were wrapped only for the first device).
//! * Messages sent after the new device appeared reach it live, without a
//!   restart (`DeviceKeysUpdated` → the sender wraps for the new key).
//! * Messages sent while the socket was down arrive on reconnect via catch-up.

use messeger_client_core::{Engine, EngineConfig, LoginOutcome};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use std::path::Path;
use std::time::Duration;

const PASSWORD: &str = "password-123";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn wait_body(engine: &Engine, message_id: &str) -> Option<String> {
    for _ in 0..100 {
        if let Some(body) = engine
            .message(message_id)
            .ok()
            .flatten()
            .and_then(|m| m.body)
        {
            return Some(body);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

#[tokio::test]
async fn new_device_reads_old_history_and_catches_up_after_reconnect() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let pc_dir = tempfile::tempdir().expect("pc dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let pc = engine(pc_dir.path(), "alice_pc", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    pc.register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");

    let chat = pc.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");
    let old_text = "сообщение до входа нового устройства";
    let old = bob
        .send_text(&chat.id, old_text, None)
        .await
        .expect("send old");
    let mine = pc
        .send_text(&chat.id, "моё старое сообщение", None)
        .await
        .expect("send mine");

    // The PC goes offline so the silent device-to-device history sync cannot
    // help: the old history must open through the account escrow alone.
    pc.stop_ws();

    // A brand-new installation, ordinary password login (not recovery).
    let phone_dir = tempfile::tempdir().expect("phone dir");
    let phone = engine(phone_dir.path(), "alice_phone", url.clone());
    match phone.login("alice", PASSWORD).await.expect("phone login") {
        LoginOutcome::Done(_) => {}
        LoginOutcome::TwoFactor { .. } => panic!("no 2fa expected"),
    }
    assert_ne!(phone.device_id(), pc.device_id(), "own device id");
    phone.sync_all().await.expect("phone sync");

    let restored = phone
        .message(&old.id)
        .expect("lookup")
        .expect("old message present");
    assert_eq!(restored.body.as_deref(), Some(old_text));
    assert!(
        restored.decrypt_error.is_none(),
        "escrow fallback clears the error"
    );
    assert_eq!(
        wait_body(&phone, &mine.id).await.as_deref(),
        Some("моё старое сообщение")
    );

    // Live delivery to the new device without restarting anybody.
    let live = bob
        .send_text(&chat.id, "после входа", None)
        .await
        .expect("send live");
    assert_eq!(
        wait_body(&phone, &live.id).await.as_deref(),
        Some("после входа"),
        "bob wraps for the new device key without a restart"
    );

    // Socket down: messages sent meanwhile come back via reconnect catch-up.
    phone.stop_ws();
    let mut missed = Vec::new();
    for i in 0..3 {
        missed.push(
            bob.send_text(&chat.id, &format!("пока телефон спал {i}"), None)
                .await
                .expect("send missed")
                .id,
        );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        phone.message(&missed[0]).ok().flatten().is_none(),
        "nothing arrives while the socket is down"
    );
    phone.start_ws();
    for (i, id) in missed.iter().enumerate() {
        assert_eq!(
            wait_body(&phone, id).await,
            Some(format!("пока телефон спал {i}")),
            "catch-up after reconnect"
        );
    }
}
