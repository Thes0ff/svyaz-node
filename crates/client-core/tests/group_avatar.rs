//! A group photo reaches every member's local database.
//!
//! The relay only stores `(avatar_id, avatar_hash)` on the chat row and
//! broadcasts `ChatUpdated`. These tests pin the client half:
//!
//! * an online member stores the new pointer from the live WebSocket frame;
//! * a member that was offline gets it from `sync_all` (reconnect/restart path);
//! * deleting the photo clears both halves on the other device.

use messeger_client_core::{Engine, EngineConfig};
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

fn avatar_of(engine: &Engine, chat_id: &str) -> (Option<String>, Option<String>) {
    let chat = engine
        .list_chats()
        .expect("list chats")
        .into_iter()
        .find(|chat| chat.id == chat_id)
        .expect("the group is in the local list");
    (chat.avatar_id, chat.avatar_hash)
}

async fn wait_avatar(
    engine: &Engine,
    chat_id: &str,
    expected: Option<&str>,
) -> (Option<String>, Option<String>) {
    for _ in 0..60 {
        let current = avatar_of(engine, chat_id);
        if current.0.as_deref() == expected {
            return current;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let current = avatar_of(engine, chat_id);
    panic!("avatar did not become {expected:?}; local row is {current:?}");
}

#[tokio::test]
async fn group_photo_syncs_live_and_after_reconnect() {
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
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let bob = engine(bob_dir.path(), "bob", url.clone());
    let bob_id = bob
        .register("bob", "password-123", None, None)
        .await
        .expect("bob register")
        .id;

    let group = alice
        .create_group_chat("Команда", None, &[bob_id])
        .await
        .expect("create group");
    let invite = bob
        .group_invites()
        .await
        .expect("invites")
        .into_iter()
        .next()
        .expect("bob is invited");
    bob.accept_group_invite(&invite.id)
        .await
        .expect("accept invite");

    let first_bytes: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let first = alice
        .upload_chat_avatar(&group.id, first_bytes.clone())
        .await
        .expect("alice uploads the photo");
    assert_eq!(first.avatar_hash.len(), 64);

    // The admin's own row is updated from the HTTP response, not only from WS.
    let (admin_id, admin_hash) = avatar_of(&alice, &group.id);
    assert_eq!(admin_id.as_deref(), Some(first.avatar_id.as_str()));
    assert_eq!(admin_hash.as_deref(), Some(first.avatar_hash.as_str()));

    // A live `ChatUpdated` reaches the other member.
    let (live_id, live_hash) = wait_avatar(&bob, &group.id, Some(&first.avatar_id)).await;
    assert_eq!(live_id.as_deref(), Some(first.avatar_id.as_str()));
    assert_eq!(live_hash.as_deref(), Some(first.avatar_hash.as_str()));

    // The member can download exactly the same bytes.
    let fetched = bob
        .avatar_bytes(&first.avatar_id, &first.avatar_hash)
        .await
        .expect("member fetches the photo");
    assert_eq!(fetched, first_bytes);

    // Offline: the frame is not replayed, so the pointer only arrives with the
    // catch-up performed on reconnect/restart.
    bob.stop_ws();
    let second_bytes: Vec<u8> = (0..2048u32).map(|i| (255 - (i % 200)) as u8).collect();
    let second = alice
        .upload_chat_avatar(&group.id, second_bytes)
        .await
        .expect("alice replaces the photo");
    assert_ne!(second.avatar_id, first.avatar_id);

    tokio::time::sleep(Duration::from_millis(300)).await;
    let (stale_id, _) = avatar_of(&bob, &group.id);
    assert_eq!(
        stale_id.as_deref(),
        Some(first.avatar_id.as_str()),
        "an offline device keeps the pointer it already had"
    );

    bob.sync_all().await.expect("bob reconnects and syncs");
    let (synced_id, synced_hash) = wait_avatar(&bob, &group.id, Some(&second.avatar_id)).await;
    assert_eq!(synced_id.as_deref(), Some(second.avatar_id.as_str()));
    assert_eq!(synced_hash.as_deref(), Some(second.avatar_hash.as_str()));

    // Deletion clears both halves on the member's device (again offline: the
    // tombstone-of-the-photo arrives with the next chat sync).
    alice
        .delete_chat_avatar(&group.id)
        .await
        .expect("alice deletes the photo");
    bob.sync_all().await.expect("bob syncs the deletion");
    let (gone_id, gone_hash) = wait_avatar(&bob, &group.id, None).await;
    assert_eq!(gone_id, None);
    assert_eq!(gone_hash, None);
}
