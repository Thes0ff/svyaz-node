//! Stage 10: password recovery and privacy modes, driven through a real client.
//!
//! * Default mode: the server keeps an encrypted copy of the first device's
//!   identity, so an administrator-issued reset code restores the whole history
//!   even on a brand-new installation.
//! * “Maximum privacy” (strict) mode: that copy is deleted. An administrator
//!   reset then only restores the account, while the personal recovery key (or an
//!   already signed-in device) is required to read old messages.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::RecoveryMode;
use std::path::Path;

const PASSWORD: &str = "password-123";
const NEW_PASSWORD: &str = "password-reset-1";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    Engine,
    Engine,
    String,
) {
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
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");

    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");
    let secret = "сообщение до сброса пароля".to_string();
    let old = bob.send_text(&chat.id, &secret, None).await.expect("send");
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        alice
            .message(&old.id)
            .unwrap()
            .and_then(|m| m.body)
            .as_deref(),
        Some(secret.as_str())
    );

    // Keep the profile tempdirs alive for the duration of the test.
    (server_dir, alice_dir, bob_dir, url, alice, bob, old.id)
}

#[tokio::test]
async fn admin_reset_in_default_mode_restores_history_on_a_clean_device() {
    let (_server, _alice_dir, _bob_dir, url, alice, _bob, message_id) = setup().await;
    let original_device = alice.device_id();
    let original_key = alice.identity_public_key();
    let alice_id = alice.current_user().expect("alice user").id;

    // The first device escrowed its identity during registration.
    let status = alice.security_status().await.expect("status");
    assert_eq!(status.backup_mode, RecoveryMode::Server);

    let code = alice
        .admin_issue_recovery_code(&alice_id)
        .await
        .expect("issue recovery code");
    assert_eq!(code.code.len(), 19);

    // A completely fresh installation ("clean device") recovers.
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_recovered", url);
    let outcome = fresh
        .recover_with_admin_code("alice", &code.code, NEW_PASSWORD)
        .await
        .expect("recover");
    assert!(
        outcome.restored_identity,
        "the escrow must restore identity"
    );
    assert!(!outcome.strict);
    assert_eq!(fresh.device_id(), original_device);
    assert_eq!(fresh.identity_public_key(), original_key);

    fresh.sync_all().await.expect("fresh sync");
    let restored = fresh
        .message(&message_id)
        .expect("message lookup")
        .expect("old message present");
    assert_eq!(
        restored.body.as_deref(),
        Some("сообщение до сброса пароля"),
        "normal-mode admin reset keeps the whole history readable"
    );
}

#[tokio::test]
async fn strict_mode_admin_reset_needs_the_personal_recovery_key() {
    let (_server, _alice_dir, _bob_dir, url, alice, _bob, message_id) = setup().await;
    let alice_id = alice.current_user().expect("alice user").id;

    let recovery_key = alice
        .create_recovery_key(PASSWORD)
        .await
        .expect("create recovery key");
    assert_eq!(recovery_key.split('-').count(), 8);
    let status = alice
        .set_recovery_mode(true, PASSWORD)
        .await
        .expect("strict mode");
    assert_eq!(status.backup_mode, RecoveryMode::Strict);

    // An administrator reset still restores the account…
    let code = alice
        .admin_issue_recovery_code(&alice_id)
        .await
        .expect("issue code");
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_strict_admin", url.clone());
    let outcome = fresh
        .recover_with_admin_code("alice", &code.code, NEW_PASSWORD)
        .await
        .expect("admin recovery");
    assert!(outcome.strict);
    assert!(
        !outcome.restored_identity,
        "strict mode has no server-side identity copy"
    );
    fresh.sync_all().await.expect("fresh sync");
    let undecryptable = fresh
        .message(&message_id)
        .expect("lookup")
        .expect("message row arrives without the key");
    assert!(
        undecryptable.body.is_none(),
        "without the identity the old body stays encrypted"
    );

    // …but only the personal recovery key opens the old history.
    let keyed_dir = tempfile::tempdir().expect("keyed dir");
    let keyed = engine(keyed_dir.path(), "alice_strict_key", url);
    let recovered = keyed
        .recover_with_key("alice", &recovery_key, "password-third-1")
        .await
        .expect("key recovery");
    assert!(recovered.restored_identity);
    assert!(recovered.strict);
    assert!(
        recovered.new_recovery_key.is_some(),
        "a spent key is replaced immediately"
    );

    keyed.sync_all().await.expect("keyed sync");
    let decrypted = keyed
        .message(&message_id)
        .expect("lookup")
        .expect("message present");
    assert_eq!(
        decrypted.body.as_deref(),
        Some("сообщение до сброса пароля"),
        "the personal recovery key restores the old history"
    );
}
