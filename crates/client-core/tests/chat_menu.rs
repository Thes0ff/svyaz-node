//! Sidebar chat context menu: the three local-only rows.
//!
//! Pin, archive, mute, block and leave already existed; the menu adds a manual
//! “непрочитанное” dot, “очистить историю” with a cursor boundary and a local
//! “удалить чат”. All three touch local state only, so the relay must stay
//! oblivious:
//!
//! * the blue dot is personal, survives a restart and disappears when the chat
//!   is opened or a new message arrives;
//! * cleared history leaves the chat in the list, drops the rows and the search
//!   documents, and catch-up cannot fetch the cleared tail back;
//! * a deleted direct chat is hidden from `list_chats` (even across `sync_all`)
//!   until the peer sends something new, and the old tail stays gone.

use messeger_client_core::{ChatView, Engine, EngineConfig};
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

fn chat_view(engine: &Engine, chat_id: &str) -> Option<ChatView> {
    engine
        .list_chats()
        .expect("chats")
        .into_iter()
        .find(|chat| chat.id == chat_id)
}

/// Live frames and relay catch-up are asynchronous; wait for the chat row to
/// come back instead of assuming one of them already landed.
async fn wait_chat(engine: &Engine, chat_id: &str) -> ChatView {
    for _ in 0..100 {
        if let Some(chat) = chat_view(engine, chat_id) {
            return chat;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("chat {chat_id} never came back");
}

fn body(engine: &Engine, message_id: &str) -> Option<String> {
    engine
        .message(message_id)
        .expect("message")
        .and_then(|m| m.body)
}

/// “Пометить как непрочитанное” sets a local dot without a counter, opening the
/// chat clears it, and a real incoming message replaces it with a normal badge.
#[tokio::test]
async fn manual_unread_mark_lives_until_the_chat_is_opened_or_gets_a_message() {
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

    let first = bob
        .send_text(&chat.id, "первое сообщение", None)
        .await
        .expect("send");
    assert_eq!(
        wait_body(&alice, &first.id).await.as_deref(),
        Some("первое сообщение")
    );
    alice.enter_chat(&chat.id).expect("open chat");
    let opened = chat_view(&alice, &chat.id).expect("chat");
    assert_eq!(opened.unread, 0);
    assert!(!opened.marked_unread);

    let marked = alice
        .set_chat_marked_unread(&chat.id, true)
        .expect("mark unread");
    assert!(marked.marked_unread, "the dot is on");
    assert_eq!(marked.unread, 0, "a manual mark never fakes a counter");
    assert!(
        chat_view(&alice, &chat.id).expect("chat").marked_unread,
        "the list row sees the mark"
    );

    alice
        .set_chat_marked_unread(&chat.id, false)
        .expect("mark read");
    assert!(!chat_view(&alice, &chat.id).expect("chat").marked_unread);

    // Opening the chat is the natural “I read it” gesture.
    alice
        .set_chat_marked_unread(&chat.id, true)
        .expect("mark again");
    alice.enter_chat(&chat.id).expect("open again");
    assert!(
        !chat_view(&alice, &chat.id).expect("chat").marked_unread,
        "opening drops the manual mark"
    );

    // A real message replaces the reminder with an ordinary unread badge.
    // Leave the chat first: an incoming frame for the visible chat is read by
    // design and never raises the counter.
    alice
        .set_chat_marked_unread(&chat.id, true)
        .expect("mark once more");
    alice.leave_chat();
    let second = bob
        .send_text(&chat.id, "второе сообщение", None)
        .await
        .expect("send again");
    assert_eq!(
        wait_body(&alice, &second.id).await.as_deref(),
        Some("второе сообщение")
    );
    let mut after = chat_view(&alice, &chat.id).expect("chat");
    for _ in 0..100 {
        if !after.marked_unread && after.unread >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        after = chat_view(&alice, &chat.id).expect("chat");
    }
    assert!(!after.marked_unread, "a message clears the manual dot");
    assert!(after.unread >= 1, "and raises the real counter");
}

/// “Очистить историю” removes the rows, the media links and the search
/// documents but keeps the chat; the boundary stops catch-up from restoring it.
#[tokio::test]
async fn cleared_history_does_not_resurrect_from_the_relay() {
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

    let photo = bob
        .send_text(&chat.id, "фотоохота в лесу", None)
        .await
        .expect("send photo");
    let secret = bob
        .send_text(&chat.id, "секретное слово", None)
        .await
        .expect("send secret");
    assert_eq!(
        wait_body(&alice, &photo.id).await.as_deref(),
        Some("фотоохота в лесу")
    );
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        alice
            .search_messages(Some(&chat.id), "фотоохота", 20)
            .expect("search")
            .len(),
        1,
        "the message is indexed before the clear"
    );

    alice.clear_chat_history(&chat.id).expect("clear history");

    assert!(
        alice.messages(&chat.id, 100).expect("messages").is_empty(),
        "no rows survive the clear"
    );
    assert!(
        alice
            .search_messages(Some(&chat.id), "фотоохота", 20)
            .expect("search")
            .is_empty(),
        "the search documents are gone"
    );
    let cleared = chat_view(&alice, &chat.id).expect("chat stays in the list");
    assert_eq!(cleared.last_message, None);
    assert_eq!(cleared.unread, 0);
    assert!(
        cleared.cleared_before_seq >= secret.seq,
        "the cursor advanced"
    );

    // The relay still knows both messages; catch-up must not bring them back.
    alice.sync_all().await.expect("resync");
    assert!(
        alice.messages(&chat.id, 100).expect("messages").is_empty(),
        "catch-up resurrected the cleared tail"
    );
    assert!(
        alice
            .search_messages(Some(&chat.id), "фотоохота", 20)
            .expect("search")
            .is_empty(),
        "catch-up reindexed the cleared tail"
    );
    assert_eq!(
        body(&bob, &photo.id).as_deref(),
        Some("фотоохота в лесу"),
        "the peer never lost anything"
    );

    // Only what the peer sends after the clear comes back.
    let fresh = bob
        .send_text(&chat.id, "после очистки", None)
        .await
        .expect("send fresh");
    assert_eq!(
        wait_body(&alice, &fresh.id).await.as_deref(),
        Some("после очистки")
    );
    alice.sync_all().await.expect("sync fresh");
    let rows = alice.messages(&chat.id, 100).expect("messages");
    assert_eq!(rows.len(), 1, "exactly the new message");
    assert_eq!(rows[0].id, fresh.id);
    assert!(body(&alice, &photo.id).is_none());
}

/// Local “Удалить чат” in a direct chat: the row leaves `list_chats`, the
/// history stays gone across a sync, and the next incoming message brings the
/// chat back without the old tail.
#[tokio::test]
async fn deleting_a_direct_chat_hides_it_until_the_peer_writes() {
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

    let old = bob
        .send_text(&chat.id, "старое сообщение", None)
        .await
        .expect("send old");
    assert_eq!(
        wait_body(&alice, &old.id).await.as_deref(),
        Some("старое сообщение")
    );

    alice.delete_chat_local(&chat.id).expect("delete chat");
    assert!(
        chat_view(&alice, &chat.id).is_none(),
        "the row is hidden from the list"
    );
    assert!(
        alice.messages(&chat.id, 100).expect("messages").is_empty(),
        "the local history is gone"
    );

    // A plain chat-list sync must not resurrect the deleted row.
    alice.sync_all().await.expect("resync");
    assert!(
        chat_view(&alice, &chat.id).is_none(),
        "sync_all must keep a locally deleted chat hidden"
    );
    assert!(
        alice.messages(&chat.id, 100).expect("messages").is_empty(),
        "sync_all must not restore the old tail"
    );

    // The peer's next message brings the chat back.
    let fresh = bob
        .send_text(&chat.id, "новое сообщение", None)
        .await
        .expect("send fresh");
    assert_eq!(
        wait_body(&alice, &fresh.id).await.as_deref(),
        Some("новое сообщение")
    );
    let back = wait_chat(&alice, &chat.id).await;
    assert!(back.unread >= 1, "the returning chat shows the new message");
    let rows = alice.messages(&chat.id, 100).expect("messages");
    assert_eq!(rows.len(), 1, "only the new message is back");
    assert_eq!(rows[0].id, fresh.id);
    assert!(
        body(&alice, &old.id).is_none(),
        "the old tail stays deleted"
    );
    assert_eq!(
        body(&bob, &old.id).as_deref(),
        Some("старое сообщение"),
        "the peer's history is untouched"
    );
}
