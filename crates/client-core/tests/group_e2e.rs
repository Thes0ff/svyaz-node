//! Group E2E: a single encrypted message + media file is decrypted by every
//! legitimate member (alice, bob, charlie), while an outsider (eve) who is not
//! a chat member cannot read either the text or the media key.

use base64::Engine as _;
use messeger_client_core::crypto::load_or_create_identity;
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

fn find(list: Vec<MessageView>, id: &str) -> Option<MessageView> {
    list.into_iter().find(|m| m.id == id)
}

#[tokio::test]
async fn mixed_case_contact_lookup_and_group_invite() {
    let server = tempfile::tempdir().unwrap();
    let (addr, _handle) = spawn_test_server(default_test_config(server.path()))
        .await
        .unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let alice = engine(a.path(), "alice", format!("http://{addr}"));
    let peer = engine(b.path(), "peer", format!("http://{addr}"));
    alice
        .register("alice", "password-123", None, None)
        .await
        .unwrap();
    let user = peer
        .register("3Pex", "password-123", None, None)
        .await
        .unwrap();
    peer.set_profile(Some("Александр"), None).await.unwrap();
    for query in ["3PEX", " @3pex ", "pE", "александр"] {
        let hits = alice.search_users(query, None).await.unwrap();
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].user_id, user.id);
    }
    let dm = alice.create_chat("3pex").await.unwrap();
    assert_eq!(dm.peer_username.as_deref(), Some("3Pex"));
    assert_eq!(dm.title, "Александр");
    let group = alice
        .create_group_chat("Рабочий Чат", None, &[])
        .await
        .unwrap();
    alice.add_member(&group.id, " @3PEX ").await.unwrap();
    let invites = peer.group_invites().await.unwrap();
    assert_eq!(invites[0].chat_id, group.id);
    assert_eq!(invites[0].chat_title, "Рабочий Чат");
}

#[tokio::test]
async fn group_message_and_media_are_readable_only_by_members() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let charlie_dir = tempfile::tempdir().expect("charlie dir");
    let eve_dir = tempfile::tempdir().expect("eve dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    let charlie = engine(charlie_dir.path(), "charlie", url.clone());
    let eve = engine(eve_dir.path(), "eve", url.clone());

    let alice_user = alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    let bob_user = bob
        .register("bob", "password-123", None, None)
        .await
        .expect("bob login");
    let charlie_user = charlie
        .register("charlie", "password-123", None, None)
        .await
        .expect("charlie login");
    let eve_user = eve
        .register("eve", "password-123", None, None)
        .await
        .expect("eve login");

    // Create a real group chat directly in the relay DB: alice, bob, charlie.
    let chat_id = "group-e2e-1";
    {
        let conn = rusqlite::Connection::open(server_dir.path().join("server.db"))
            .expect("open server db");
        let now = messeger_shared::now_ms();
        conn.execute(
            "INSERT INTO chats (id, kind, title, created_at, last_message_at)
             VALUES (?1, 'group', 'team', ?2, ?2)",
            rusqlite::params![chat_id, now],
        )
        .expect("insert group chat");
        for uid in [&alice_user.id, &bob_user.id, &charlie_user.id] {
            conn.execute(
                "INSERT INTO chat_members (chat_id, user_id, joined_at) VALUES (?1, ?2, ?3)",
                rusqlite::params![chat_id, uid, now],
            )
            .expect("insert member");
        }
    }

    // Every engine learns the chat; eve is not a member so she never sees it.
    alice.sync_all().await.expect("alice sync");
    bob.sync_all().await.expect("bob sync");
    charlie.sync_all().await.expect("charlie sync");
    eve.sync_all().await.expect("eve sync");
    assert!(
        !eve.list_chats().unwrap().iter().any(|c| c.id == chat_id),
        "outsider must not receive the group chat"
    );

    bob.stop_ws();
    charlie.stop_ws();
    eve.stop_ws();

    // -- text -------------------------------------------------------------
    // One keyed peer must not hide another participant with no usable key.
    let conn = rusqlite::Connection::open(server_dir.path().join("server.db")).unwrap();
    conn.execute(
        "UPDATE user_devices SET public_key=NULL WHERE user_id=?1",
        [&charlie_user.id],
    )
    .unwrap();
    conn.execute(
        "UPDATE users SET public_key=NULL WHERE id=?1",
        [&charlie_user.id],
    )
    .unwrap();
    let err = alice
        .send_text(chat_id, "не отправлять", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ключом E2E"));
    let count: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages WHERE chat_id=?1",
            [chat_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    let direct = alice.create_chat("charlie").await.unwrap();
    let err = alice
        .send_text(&direct.id, "не отправлять", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ключом E2E"));
    charlie.ensure_device_key_published().await.unwrap();
    let secret = "групповой секрет: только для троих";
    let sent = alice
        .send_text(chat_id, secret, None)
        .await
        .expect("send text");
    bob.sync_all().await.expect("bob sync text");
    charlie.sync_all().await.expect("charlie sync text");

    for (who, eng) in [("bob", &bob), ("charlie", &charlie)] {
        let msg = find(eng.messages(chat_id, 100).unwrap(), &sent.id)
            .unwrap_or_else(|| panic!("{who} did not receive the message"));
        assert_eq!(msg.body.as_deref(), Some(secret), "{who} decrypts the text");
        assert!(msg.encrypted, "{who} marks the message as E2E");
    }

    // -- media ------------------------------------------------------------
    let payload = (0..4096u32).map(|i| (i % 253) as u8).collect::<Vec<u8>>();
    let media = alice
        .send_media(
            chat_id,
            MediaKind::File,
            "group.bin".into(),
            "application/octet-stream".into(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");

    // The relay blob is ciphertext, not the original bytes.
    {
        let relay_dir = server_dir.path().join("blobs");
        let blob_path = std::fs::read_dir(&relay_dir)
            .expect("relay dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_file())
            .expect("relay blob present");
        let stored = std::fs::read(blob_path).expect("read blob");
        assert_ne!(stored, payload, "relay must not hold the plaintext");
        assert!(
            !stored.windows(payload.len()).any(|w| w == payload),
            "plaintext bytes must not appear in the relay blob"
        );
    }

    bob.sync_all().await.expect("bob sync media");
    charlie.sync_all().await.expect("charlie sync media");

    for (who, eng) in [("bob", &bob), ("charlie", &charlie)] {
        let got = eng.media_payload(&media.id).expect("media payload");
        assert_eq!(got.status, "local", "{who} has a local copy");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(got.data_b64.expect("base64 data"))
            .expect("decode media");
        assert_eq!(raw, payload, "{who} recovers the original bytes");
    }

    // -- outsider eve -----------------------------------------------------
    // Eve is not a member: no chat, no message, no cached media.
    assert!(eve.messages(chat_id, 100).unwrap().is_empty());
    assert_eq!(
        eve.media_payload(&media.id).expect("payload").status,
        "missing"
    );

    // Even holding the opaque envelope, eve cannot unwrap the message key.
    let envelope: E2eEnvelope = {
        let conn = rusqlite::Connection::open(server_dir.path().join("server.db"))
            .expect("open server db");
        let raw: String = conn
            .query_row(
                "SELECT e2e_envelope FROM messages WHERE id = ?1",
                [&sent.id],
                |r| r.get(0),
            )
            .expect("envelope row");
        serde_json::from_str(&raw).expect("envelope json")
    };
    assert!(
        !envelope
            .wrapped_keys
            .iter()
            .any(|k| k.user_id == eve_user.id),
        "no wrapped key may be addressed to the outsider"
    );

    // Load each persisted key from the account DB selected at login.
    let eve_identity = load_or_create_identity(&eve.db()).expect("eve identity");
    assert_eq!(eve_identity.public_b64(), eve.identity_public_key());
    assert!(
        eve_identity
            .decrypt(&envelope, chat_id, &eve_user.id, &eve.device_id())
            .is_err(),
        "eve must not decrypt the group message"
    );

    // Sanity: a legitimate member can read the same envelope directly.
    let bob_identity = load_or_create_identity(&bob.db()).expect("bob identity");
    assert_eq!(bob_identity.public_b64(), bob.identity_public_key());
    let plain = bob_identity
        .decrypt(&envelope, chat_id, &bob_user.id, &bob.device_id())
        .expect("bob decrypts the envelope");
    let parsed: messeger_client_core::MessagePayload =
        serde_json::from_slice(&plain).expect("payload json");
    assert_eq!(parsed.body, secret);

    // The header panel reports three encrypted members for alice.
    let info = alice.chat_e2e_info(chat_id).await.expect("e2e info");
    assert!(info.encrypted);
    assert_eq!(info.members.len(), 3);
    assert!(info
        .members
        .iter()
        .all(|m| m.fingerprint.as_deref().is_some_and(|f| f.len() == 19)));

    // Let pending acks settle before the server handle is dropped.
    tokio::time::sleep(Duration::from_millis(50)).await;
}
