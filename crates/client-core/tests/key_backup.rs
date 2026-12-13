//! Stage 7.1: password-protected Key Backup.
//!
//! A backup holds `device_id` + the X25519 secret. Importing it into a clean
//! installation must restore access to messages that were encrypted before the
//! backup was taken, while a wrong password must be rejected.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use std::path::Path;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

#[tokio::test]
async fn key_backup_restores_old_messages_on_a_clean_client() {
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

    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");

    let secret = "сообщение до резервной копии";
    let old = bob
        .send_text(&chat.id, secret, None)
        .await
        .expect("bob sends");
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        alice
            .message(&old.id)
            .unwrap()
            .and_then(|m| m.body)
            .as_deref(),
        Some(secret)
    );

    let password = "backup-pass-123";
    let backup = alice
        .export_identity_backup(password)
        .expect("export backup");
    assert!(!backup.contains(secret));

    // -- clean installation ------------------------------------------------
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_restored", url.clone());

    assert!(
        fresh
            .import_identity_backup(&backup, "wrong-pass-123")
            .is_err(),
        "a wrong password must be rejected"
    );
    let restored_device = fresh
        .import_identity_backup(&backup, password)
        .expect("import backup");
    assert_eq!(restored_device, alice.device_id());
    assert_eq!(
        fresh.identity_public_key(),
        alice.identity_public_key(),
        "the restored key is byte-identical"
    );

    fresh
        .login("alice", "password-123")
        .await
        .expect("login after restore");
    fresh.sync_all().await.expect("fresh sync");
    let restored = fresh
        .message(&old.id)
        .expect("message lookup")
        .expect("old message present");
    assert_eq!(
        restored.body.as_deref(),
        Some(secret),
        "the restored client decrypts the pre-backup message"
    );
}
