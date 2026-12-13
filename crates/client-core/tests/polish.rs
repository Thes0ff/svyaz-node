//! Stage 7.3: forwarding, pinning, call-history cards and avatars.
//!
//! These tests assert both the user-visible behaviour and the strong invariant
//! that the relay stays blind: forwarded text, the original author and the call
//! JSON live only inside the E2E envelope.

use messeger_client_core::{Engine, EngineConfig, MessageView};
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

fn find(list: Vec<MessageView>, id: &str) -> Option<MessageView> {
    list.into_iter().find(|m| m.id == id)
}

#[tokio::test]
async fn forwarding_and_call_history_stay_inside_ciphertext() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let carol_dir = tempfile::tempdir().expect("carol dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    let carol = engine(carol_dir.path(), "carol", url.clone());

    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    carol
        .register("carol", "password-123", None, None)
        .await
        .expect("carol register");

    let origin = alice.create_chat("bob").await.expect("origin chat");
    let target = alice.create_chat("carol").await.expect("target chat");
    bob.sync_all().await.expect("bob sync");
    carol.sync_all().await.expect("carol sync");

    // -- forwarding --------------------------------------------------------
    const SECRET: &str = "ORIGINAL-SECRET-FORWARD-99";
    let original = bob
        .send_text(&origin.id, SECRET, None)
        .await
        .expect("bob sends origin");
    alice.sync_all().await.expect("alice sync");
    let stored = find(alice.messages(&origin.id, 100).unwrap(), &original.id)
        .expect("origin visible to alice");

    let forwarded = alice
        .forward_message(&stored.id, &target.id)
        .await
        .expect("forward");
    assert_eq!(
        forwarded.forwarded_from.as_deref(),
        Some("bob"),
        "forward marker is attached locally"
    );

    carol.sync_all().await.expect("carol sync");
    let received = find(carol.messages(&target.id, 100).unwrap(), &forwarded.id)
        .expect("carol receives forward");
    assert_eq!(received.body.as_deref(), Some(SECRET));
    assert_eq!(
        received.forwarded_from.as_deref(),
        Some("bob"),
        "recipient learns the original author from the ciphertext"
    );

    let conn = rusqlite::Connection::open(server_dir.path().join("server.db")).expect("open db");
    let (body, envelope): (Option<String>, String) = conn
        .query_row(
            "SELECT body, e2e_envelope FROM messages WHERE id = ?1",
            [&forwarded.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("forward row");
    assert!(body.is_none(), "forwarded text must not reach the server");
    assert!(
        !envelope.contains(SECRET),
        "plaintext leaked into the stored envelope"
    );
    assert!(
        !envelope.contains("forwarded_from") || !envelope.contains("\"bob\""),
        "forward metadata must not be stored in clear"
    );

    // -- call history ------------------------------------------------------
    let call_json = r#"{"call_kind":"video","outcome":"completed","duration_secs":42,"initiator_id":"x","participant_count":2}"#;
    let call_id = "qa-call-1";
    let call = alice
        .send_call_history(&origin.id, call_json, Some(call_id))
        .await
        .expect("call history");
    assert_eq!(call.kind, "call", "local copy is a call card");

    // A retry and a second session of the same account (bob) must collapse into
    // the same row: the client id is derived from `call_id`.
    let retry = alice
        .send_call_history(&origin.id, call_json, Some(call_id))
        .await
        .expect("call history retry");
    assert_eq!(retry.id, call.id, "retry reuses the same message id");
    let second_session = bob
        .send_call_history(&origin.id, call_json, Some(call_id))
        .await
        .expect("second session call history");
    assert_eq!(
        second_session.id, call.id,
        "another session cannot add a second card"
    );
    let call_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE chat_id = ?1 AND kind = 'call'",
            [&origin.id],
            |r| r.get(0),
        )
        .expect("count call cards");
    assert_eq!(call_rows, 1, "exactly one call card per call_id");

    let (kind, call_body): (String, Option<String>) = conn
        .query_row(
            "SELECT kind, body FROM messages WHERE id = ?1",
            [&call.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("call row");
    assert_eq!(kind, "call");
    assert!(call_body.is_none(), "call JSON must stay encrypted");

    bob.sync_all().await.expect("bob sync");
    let decrypt = find(bob.messages(&origin.id, 100).unwrap(), &call.id).expect("bob call card");
    assert_eq!(decrypt.kind, "call");
    assert_eq!(decrypt.body.as_deref(), Some(call_json));
}

#[tokio::test]
async fn pin_rights_follow_chat_kind() {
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
    let bob_user = bob
        .register("bob", "password-123", None, None)
        .await
        .expect("bob register");

    // Group: only the admin (creator) may pin.
    let group = alice
        .create_group_chat("Stage 7.3", None, std::slice::from_ref(&bob_user.id))
        .await
        .expect("group");
    let invite = bob
        .group_invites()
        .await
        .expect("bob invites")
        .into_iter()
        .find(|i| i.chat_id == group.id)
        .expect("group invite for bob");
    bob.accept_group_invite(&invite.id)
        .await
        .expect("bob accepts the group invite");
    let msg = alice
        .send_text(&group.id, "закрепи меня", None)
        .await
        .expect("group message");
    alice
        .pin_message(&group.id, &msg.id)
        .await
        .expect("admin pins");
    assert!(
        bob.pin_message(&group.id, &msg.id).await.is_err(),
        "a regular member must not pin in a group"
    );

    // Direct chats: both participants may pin.
    let direct = alice.create_chat("bob").await.expect("direct chat");
    let dm = alice
        .send_text(&direct.id, "личное", None)
        .await
        .expect("dm");
    bob.sync_all().await.expect("bob sync");
    bob.pin_message(&direct.id, &dm.id)
        .await
        .expect("either peer pins in a direct chat");
    bob.unpin_message(&direct.id).await.expect("unpin direct");
}

#[tokio::test]
async fn avatar_upload_changes_hash_and_is_fetchable() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");

    let first: Vec<u8> = (0..2048u32).map(|i| (i % 251) as u8).collect();
    let uploaded = alice
        .upload_my_avatar(first.clone())
        .await
        .expect("upload avatar");
    assert_eq!(uploaded.avatar_hash.len(), 64, "sha256 hex");
    let fetched = alice
        .avatar_bytes(&uploaded.avatar_id, &uploaded.avatar_hash)
        .await
        .expect("fetch avatar");
    assert_eq!(fetched, first, "avatar round-trips byte for byte");

    let second: Vec<u8> = (0..1024u32).map(|i| (255 - (i % 200)) as u8).collect();
    let reuploaded = alice
        .upload_my_avatar(second.clone())
        .await
        .expect("re-upload avatar");
    assert_ne!(
        reuploaded.avatar_hash, uploaded.avatar_hash,
        "content hash invalidates the old cache entry"
    );
    assert_ne!(reuploaded.avatar_id, uploaded.avatar_id);

    alice.delete_my_avatar().await.expect("delete avatar");
}
