//! Regression: a device row without a published E2E key (an interrupted login,
//! an old build) and a service/CLI session (`no_device: true`) must never block
//! sending. Only a recipient that has no keyed device at all is a real error.
//!
//! Before this fix Alice's stale keyless phone made Bob's send fail with
//! “устройство … не опубликовало ключ”, and “Избранное” required two devices.

use messeger_client_core::{Engine, EngineConfig, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{ChatMemberKey, LoginRequest, LoginResponse};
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

/// Raw login used to simulate installations the current client never creates:
/// an old device that published no key and a CLI/service session.
async fn raw_login(
    base: &str,
    username: &str,
    device_id: &str,
    device_name: &str,
    public_key: Option<&str>,
    no_device: bool,
) -> LoginResponse {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: "password-123".to_string(),
            public_key: public_key.map(str::to_string),
            device_name: Some(device_name.to_string()),
            device_id: Some(device_id.to_string()),
            no_device,
        })
        .send()
        .await
        .expect("raw login request");
    assert!(resp.status().is_success(), "raw login: {}", resp.status());
    resp.json().await.expect("raw login json")
}

#[tokio::test]
async fn restore_republishes_a_lost_device_key() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice_pc", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");

    let device = alice.device_id();
    let published = alice.my_devices().await.expect("devices");
    let mine = published
        .iter()
        .find(|row| row.device_id == device)
        .expect("current device is listed");
    assert_eq!(
        mine.public_key.as_deref(),
        Some(alice.identity_public_key().as_str())
    );

    // Simulate a publication lost with the response (server restart, interrupted
    // login): the row exists but carries no key.
    {
        let conn = rusqlite::Connection::open(server_dir.path().join("server.db"))
            .expect("open server db");
        conn.execute(
            "UPDATE user_devices SET public_key = NULL WHERE device_id = ?1",
            rusqlite::params![device],
        )
        .expect("clear key");
    }
    let lost = alice.my_devices().await.expect("devices after clear");
    assert!(lost
        .iter()
        .find(|row| row.device_id == device)
        .expect("device row survived")
        .public_key
        .is_none());

    // Every start/restore repairs it, and the repair is idempotent.
    assert!(alice
        .ensure_device_key_published()
        .await
        .expect("repair key"));
    assert!(!alice
        .ensure_device_key_published()
        .await
        .expect("second repair"));
    let repaired = alice.my_devices().await.expect("devices after repair");
    assert_eq!(
        repaired
            .iter()
            .find(|row| row.device_id == device)
            .expect("device is still listed")
            .public_key
            .as_deref(),
        Some(alice.identity_public_key().as_str())
    );
}

#[tokio::test]
async fn keyless_device_and_service_session_do_not_block_sending() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());

    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");

    // An installation from an older build: a device row appears but no key is
    // ever published, which used to poison every send to this account.
    raw_login(
        &url,
        "alice",
        "alice-stale-phone",
        "Старый телефон",
        None,
        false,
    )
    .await;
    // A service login (release uploads/scripts): a session without any device.
    let service = raw_login(&url, "alice", "", "release script", None, true).await;
    assert!(!service.token.is_empty(), "service session has a token");

    let devices = alice.my_devices().await.expect("alice devices");
    let stale = devices
        .iter()
        .find(|device| device.device_id == "alice-stale-phone")
        .expect("Settings still lists the old keyless device");
    assert!(stale.public_key.is_none(), "the old device has no key");
    assert!(
        !devices
            .iter()
            .any(|device| device.device_id == service.device_id),
        "a CLI/service login must not publish a device row"
    );

    let chat = alice.create_chat("bob").await.expect("direct chat");
    bob.sync_all().await.expect("bob sync");
    alice.stop_ws();
    bob.stop_ws();

    // The server filters keyless devices out of chat member keys, so the web
    // and native clients never even see the broken device as a recipient.
    let members: Vec<ChatMemberKey> = reqwest::Client::new()
        .get(format!("{url}/api/chats/{}/members", chat.id))
        .bearer_auth(&service.token)
        .send()
        .await
        .expect("members request")
        .json()
        .await
        .expect("members json");
    assert!(
        members
            .iter()
            .flat_map(|member| member.devices.iter())
            .all(|device| device
                .public_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())),
        "member keys contain a device without a published key"
    );

    let sent = bob
        .send_text(&chat.id, "ключ есть только у рабочего ПК", None)
        .await
        .expect("sending must ignore the keyless device");
    alice.sync_all().await.expect("alice sync");
    let view =
        find(alice.messages(&chat.id, 100).unwrap(), &sent.id).expect("alice received the message");
    assert_eq!(view.body.as_deref(), Some("ключ есть только у рабочего ПК"));

    // “Избранное” belongs to one account; a single device must be enough.
    let saved = alice.create_saved_chat().await.expect("saved chat");
    let note = alice
        .send_text(&saved.id, "заметка самому себе", None)
        .await
        .expect("a single device can write to Saved messages");
    alice.sync_all().await.expect("saved sync");
    let note_view =
        find(alice.messages(&saved.id, 100).unwrap(), &note.id).expect("saved note is stored");
    assert_eq!(note_view.body.as_deref(), Some("заметка самому себе"));
}
