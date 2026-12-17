//! Delete for everyone and its client-side aftermath.
//!
//! The bubble survived on a peer that was offline (the socket only ever replays
//! live rows) and on the author's second device (the relay skipped the whole
//! account). Pinned here with real engines against a real relay:
//!
//! * a live tombstone purges the row, the cached media and the unread badge on
//!   every other device, including the author's phone;
//! * a device that was offline вЂ” even across a full app restart вЂ” learns about
//!   the deletion from the per-chat tombstone cursor;
//! * the chat preview rewinds and a pin of the removed message disappears;
//! * вЂњdelete for meвЂќ stays local and never removes the peer's copy.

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

async fn wait_gone(engine: &Engine, message_id: &str) -> bool {
    for _ in 0..100 {
        let present = engine.message(message_id).ok().flatten().is_some();
        if !present {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn chat_view(engine: &Engine, chat_id: &str) -> messeger_client_core::ChatView {
    engine
        .list_chats()
        .expect("chats")
        .into_iter()
        .find(|chat| chat.id == chat_id)
        .expect("chat present")
}

/// Live fan-out: the peer and the author's second device both lose the bubble,
/// and the peer's unread badge drops with it. The second device never issues a
/// request вЂ” only the relay fan-out reaches it.
#[tokio::test]
async fn live_tombstone_purges_the_peer_and_the_authors_other_device() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let phone_dir = tempfile::tempdir().expect("phone dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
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

    // The second device of the same account joins with a password login.
    let phone = engine(phone_dir.path(), "alice_phone", url.clone());
    match phone.login("alice", PASSWORD).await.expect("phone login") {
        LoginOutcome::Done(_) => {}
        LoginOutcome::TwoFactor { .. } => panic!("no 2fa expected"),
    }
    assert_ne!(phone.device_id(), alice.device_id());
    phone.sync_all().await.expect("phone sync");

    let message = bob
        .send_text(&chat.id, "СѓРґР°Р»РёС‚СЊ РІРµР·РґРµ", None)
        .await
        .expect("send");
    assert_eq!(
        wait_body(&alice, &message.id).await.as_deref(),
        Some("СѓРґР°Р»РёС‚СЊ РІРµР·РґРµ")
    );
    assert_eq!(
        wait_body(&phone, &message.id).await.as_deref(),
        Some("СѓРґР°Р»РёС‚СЊ РІРµР·РґРµ")
    );
    let unread_before = chat_view(&alice, &chat.id).await.unread;
    assert!(unread_before >= 1, "an incoming message raises the badge");

    bob.delete_message(&message.id, true)
        .await
        .expect("delete for everyone");

    assert!(
        wait_gone(&alice, &message.id).await,
        "peer keeps the bubble"
    );
    assert!(
        wait_gone(&phone, &message.id).await,
        "the author's second device keeps the bubble"
    );
    assert!(
        wait_gone(&bob, &message.id).await,
        "the author's own row is gone too"
    );

    let after = chat_view(&alice, &chat.id).await;
    assert_eq!(after.unread, 0, "the badge drops with the message");
    assert_eq!(after.last_message_at, 0, "no surviving feed message");
    assert_eq!(after.last_message, None);
}

/// Cold start after an offline deletion: the row is still in SQLite, the
/// deleted-for-everyone cursor is `0`, and the very next sync must purge it
/// (plus the pin that pointed at it) without touching the surviving message.
#[tokio::test]
async fn reopened_engine_applies_the_tombstone_it_missed() {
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
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");
    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");

    let doomed = bob
        .send_text(
            &chat.id,
            "СЌС‚Рѕ СѓРґР°Р»СЏС‚, РїРѕРєР° С‚РµР»РµС„РѕРЅ СЃРїРёС‚",
            None,
        )
        .await
        .expect("send doomed");
    let survivor = bob
        .send_text(&chat.id, "СЌС‚Рѕ РѕСЃС‚Р°РЅРµС‚СЃСЏ", None)
        .await
        .expect("send survivor");
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        wait_body(&alice, &doomed.id).await.as_deref(),
        Some("СЌС‚Рѕ СѓРґР°Р»СЏС‚, РїРѕРєР° С‚РµР»РµС„РѕРЅ СЃРїРёС‚")
    );
    alice
        .pin_message(&chat.id, &doomed.id)
        .await
        .expect("pin doomed");
    assert_eq!(
        chat_view(&alice, &chat.id)
            .await
            .pinned_message_id
            .as_deref(),
        Some(doomed.id.as_str())
    );

    // The phone sleeps: no socket, so no live frame will ever arrive.
    alice.stop_ws();
    tokio::time::sleep(Duration::from_millis(150)).await;
    bob.delete_message(&doomed.id, true)
        .await
        .expect("delete for everyone");

    assert!(
        alice.message(&doomed.id).ok().flatten().is_some(),
        "the stale row is still on disk before the first sync"
    );
    // A cold profile exposes no rows until the account is verified.
    drop(alice);
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
    assert!(alice.message(&doomed.id).unwrap().is_none());
    alice.restore_session().await.expect("restore").expect("me");
    alice.sync_all().await.expect("alice resync");

    assert!(
        alice.message(&doomed.id).ok().flatten().is_none(),
        "the tombstone cursor must deliver the missed deletion"
    );
    assert_eq!(
        wait_body(&alice, &survivor.id).await.as_deref(),
        Some("СЌС‚Рѕ РѕСЃС‚Р°РЅРµС‚СЃСЏ"),
        "neighbouring messages are untouched"
    );
    let after = chat_view(&alice, &chat.id).await;
    assert_eq!(after.pinned_message_id, None, "the pin must disappear");
    assert_eq!(
        after.last_message_at,
        alice
            .message(&survivor.id)
            .ok()
            .flatten()
            .expect("survivor")
            .created_at,
        "the preview rewinds to the surviving message"
    );
}

/// вЂњDelete for meвЂќ is local only: the row disappears here and stays on the peer.
#[tokio::test]
async fn delete_for_me_never_touches_the_peer() {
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
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");
    let chat = alice.create_chat("bob").await.expect("chat");
    alice.sync_all().await.expect("alice sync");
    bob.sync_all().await.expect("bob sync");

    let hidden = alice
        .send_text(&chat.id, "СѓРґР°Р»СЋ С‚РѕР»СЊРєРѕ Сѓ СЃРµР±СЏ", None)
        .await
        .expect("send hidden");
    let newest = alice
        .send_text(&chat.id, "РѕСЃС‚Р°РЅРµС‚СЃСЏ Сѓ РІСЃРµС…", None)
        .await
        .expect("send newest");
    assert_eq!(
        wait_body(&bob, &hidden.id).await.as_deref(),
        Some("СѓРґР°Р»СЋ С‚РѕР»СЊРєРѕ Сѓ СЃРµР±СЏ")
    );

    alice
        .delete_message(&hidden.id, false)
        .await
        .expect("delete for me");
    assert!(
        alice.message(&hidden.id).ok().flatten().is_none(),
        "the local copy is gone"
    );

    // A fresh sync must not resurrect the local-only deletion.
    alice.sync_all().await.expect("alice resync");
    assert!(
        alice.message(&hidden.id).ok().flatten().is_none(),
        "the peer copy must not come back"
    );
    assert_eq!(
        wait_body(&bob, &hidden.id).await.as_deref(),
        Some("СѓРґР°Р»СЋ С‚РѕР»СЊРєРѕ Сѓ СЃРµР±СЏ"),
        "the peer still has the message"
    );
    bob.sync_all().await.expect("bob resync");
    assert_eq!(
        wait_body(&bob, &hidden.id).await.as_deref(),
        Some("СѓРґР°Р»СЋ С‚РѕР»СЊРєРѕ Сѓ СЃРµР±СЏ")
    );
    assert_eq!(
        wait_body(&bob, &newest.id).await.as_deref(),
        Some("РѕСЃС‚Р°РЅРµС‚СЃСЏ Сѓ РІСЃРµС…")
    );
}

/// Saved messages: a single-participant chat still gets a tombstone, and the
/// author's second device purges the note from its own storage.
#[tokio::test]
async fn saved_chat_note_is_deleted_on_every_device() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let pc_dir = tempfile::tempdir().expect("pc dir");
    let phone_dir = tempfile::tempdir().expect("phone dir");
    let pc = engine(pc_dir.path(), "alice_pc", url.clone());
    pc.register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    let saved = pc.create_saved_chat().await.expect("saved chat");

    let phone = engine(phone_dir.path(), "alice_phone", url.clone());
    match phone.login("alice", PASSWORD).await.expect("phone login") {
        LoginOutcome::Done(_) => {}
        LoginOutcome::TwoFactor { .. } => panic!("no 2fa expected"),
    }
    phone.sync_all().await.expect("phone sync");

    let note = pc
        .send_text(&saved.id, "СЃРµРєСЂРµС‚РЅР°СЏ Р·Р°РјРµС‚РєР°", None)
        .await
        .expect("note");
    assert_eq!(
        wait_body(&phone, &note.id).await.as_deref(),
        Some("СЃРµРєСЂРµС‚РЅР°СЏ Р·Р°РјРµС‚РєР°")
    );

    pc.delete_message(&note.id, true)
        .await
        .expect("delete note");
    assert!(
        wait_gone(&pc, &note.id).await,
        "the author's row is gone right away"
    );
    assert!(
        wait_gone(&phone, &note.id).await,
        "the other device of the same account purges the note"
    );
}
