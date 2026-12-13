//! Tamper resistance: a single flipped byte in transit must make the client
//! reject the payload (AEAD failure), store nothing and withhold MEDIA_DELIVERED.

use base64::Engine as _;
use messeger_client_core::{Engine, EngineConfig, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{E2eEnvelope, MediaKind};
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

fn first_blob(relay_dir: &Path) -> std::path::PathBuf {
    std::fs::read_dir(relay_dir)
        .expect("relay dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.is_file())
        .expect("relay blob present")
}

fn tamper_envelope(server_db: &Path, message_id: &str) {
    let conn = rusqlite::Connection::open(server_db).expect("open server db");
    let raw: String = conn
        .query_row(
            "SELECT e2e_envelope FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get(0),
        )
        .expect("envelope row");
    let mut env: E2eEnvelope = serde_json::from_str(&raw).expect("envelope json");
    let mut cipher = base64::engine::general_purpose::STANDARD
        .decode(env.ciphertext.clone())
        .expect("decode ciphertext");
    cipher[0] ^= 0x01;
    env.ciphertext = base64::engine::general_purpose::STANDARD.encode(cipher);
    conn.execute(
        "UPDATE messages SET e2e_envelope = ?2 WHERE id = ?1",
        rusqlite::params![message_id, serde_json::to_string(&env).unwrap()],
    )
    .expect("update envelope");
}

fn find(list: Vec<MessageView>, id: &str) -> MessageView {
    list.into_iter().find(|m| m.id == id).expect("message")
}

#[tokio::test]
async fn tampered_message_ciphertext_is_rejected() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", format!("http://{addr}"));
    let bob = engine(bob_dir.path(), "bob", format!("http://{addr}"));
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");
    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");
    // Suppress the live socket so the tamper happens before Bob reads.
    bob.stop_ws();

    let sent = alice
        .send_text(&chat.id, "очень секретно", None)
        .await
        .expect("send");
    tamper_envelope(&server_dir.path().join("server.db"), &sent.id);

    bob.sync_all().await.expect("bob sync after tamper");
    let view = find(bob.messages(&chat.id, 100).unwrap(), &sent.id);
    assert!(
        view.body.is_none(),
        "tampered plaintext must not be stored, got {:?}",
        view.body
    );
    assert!(
        view.decrypt_error.is_some(),
        "client must report the AEAD failure"
    );
    assert!(view.encrypted);
}

#[tokio::test]
async fn tampered_relay_blob_is_rejected_and_not_acked() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", format!("http://{addr}"));
    let bob = engine(bob_dir.path(), "bob", format!("http://{addr}"));
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");
    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");
    bob.stop_ws();

    let payload = (0..2048u32).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let sent = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "secret.bin".into(),
            "application/octet-stream".into(),
            payload,
            None,
            None,
        )
        .await
        .expect("send media");

    let relay_dir = server_dir.path().join("tmp_relay");
    let blob = first_blob(&relay_dir);
    let mut bytes = std::fs::read(&blob).expect("read blob");
    bytes[7] ^= 0x01; // 1-byte tamper
    std::fs::write(&blob, bytes).expect("write tampered blob");

    bob.sync_all().await.expect("bob sync after tamper");
    // Give a hypothetical (buggy) ack a moment to land.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let got = bob.media_payload(&sent.id).expect("payload");
    assert_eq!(got.status, "missing", "no local copy after AEAD failure");
    assert_eq!(
        bob.storage_stats().expect("stats").total_bytes,
        0,
        "nothing cached for the tampered blob"
    );
    assert!(
        blob.exists(),
        "no MEDIA_DELIVERED must be sent, so the relay blob survives"
    );
}
