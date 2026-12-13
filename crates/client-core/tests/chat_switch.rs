//! Rapid chat switching: the hot path of the desktop sidebar.
//!
//! Earlier builds ran the relay pass **before** handing the local feed to the
//! UI:
//! `open_chat` → `sync_chat_deletions` (HTTP) → `messages(500)`. Five quick
//! clicks therefore queued five round-trips and the feed changed only after all
//! of them, which is what looked like a freeze. The fixes have three testable
//! invariants:
//!
//! * the window the command returns is the compact tail
//!   ([`CHAT_INITIAL_WINDOW`]) of the **requested** chat, no matter how many
//!   switches came before it;
//! * that window is read from SQLite only — a dead relay cannot delay a click;
//! * older history is paged from the same total order `(created_at, seq, id)`
//!   without gaps or duplicates, and `open_chat_at` still finds a message far
//!   outside the newest window.

use messeger_client_core::{Engine, EngineConfig, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use std::path::Path;
use std::time::{Duration, Instant};

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

/// A confirmed local row, exactly like one pulled from the relay.
fn fixture(chat_id: &str, seq: i64, body: &str) -> MessageView {
    MessageView {
        id: format!("{chat_id}-m{seq}"),
        chat_id: chat_id.to_string(),
        sender_id: "peer".to_string(),
        is_mine: false,
        kind: "text".to_string(),
        media_kind: None,
        body: Some(body.to_string()),
        media_id: None,
        created_at: seq,
        seq,
        status: "sent".to_string(),
        media_state: "none".to_string(),
        media_mime: None,
        media_size: None,
        media_duration_ms: None,
        encrypted: false,
        decrypt_error: None,
        reply_to_message_id: None,
        edited_at: None,
        deleted: false,
        reactions: Vec::new(),
        media_name: None,
        media_protected: false,
        forwarded_from: None,
        requires_update: false,
        thread_root_id: None,
        comments_count: 0,
        views_count: 0,
        file_downloaded: false,
        file_saved_name: None,
    }
}

/// Three peers with one direct chat each, filled with `rows` local messages.
async fn world(
    rows: i64,
) -> (
    tempfile::TempDir,
    Vec<tempfile::TempDir>,
    Engine,
    Vec<String>,
) {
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

    let mut peers = Vec::new();
    let mut chats = Vec::new();
    for name in ["bob", "carol", "dave"] {
        let dir = tempfile::tempdir().expect("peer dir");
        let peer = engine(dir.path(), name, url.clone());
        peer.register(name, "password-123", None, None)
            .await
            .expect("peer register");
        let chat = alice.create_chat(name).await.expect("direct chat");
        for seq in 1..=rows {
            alice
                .db()
                .insert_synced_message(&fixture(&chat.id, seq, &format!("{name} #{seq}")))
                .expect("fixture row");
        }
        peers.push(dir);
        chats.push(chat.id);
    }
    (server_dir, peers, alice, chats)
}

#[tokio::test(flavor = "multi_thread")]
async fn rapid_switching_always_returns_the_last_chat() {
    let (_server_dir, _peers, alice, chats) = world(300).await;

    let mut last = String::new();
    let mut stale_generation = 0;
    for click in 0..20 {
        let chat_id = chats[click % chats.len()].clone();
        let generation = alice.begin_chat_switch();
        if click == 0 {
            stale_generation = generation;
        }
        alice.enter_chat(&chat_id).expect("enter chat");
        let window = alice.chat_window(&chat_id).expect("window");

        // Compact tail of the chat that was asked for, never a mixture.
        assert_eq!(window.len(), 60, "click {click} hands out the compact tail");
        assert!(
            window.iter().all(|message| message.chat_id == chat_id),
            "click {click} cannot leak rows of another chat"
        );
        assert_eq!(window.first().expect("first").id, format!("{chat_id}-m241"));
        assert_eq!(window.last().expect("last").id, format!("{chat_id}-m300"));
        assert!(
            alice.is_current_chat_switch(generation),
            "click {click} owns the newest generation"
        );
        last = chat_id;
    }

    // Every previous generation is dead, so its background relay pass stops at
    // the next page boundary instead of touching the feed.
    assert!(!alice.is_current_chat_switch(stale_generation));
    let final_window = alice.chat_window(&last).expect("final window");
    assert!(final_window.iter().all(|message| message.chat_id == last));
    assert_eq!(final_window.len(), 60);

    // The compatibility path (`open_chat`, used by tests and tools) still
    // returns the widest local window of the same chat.
    let wide = alice.open_chat(&last).expect("open chat");
    assert_eq!(wide.len(), 300);
    assert!(wide.iter().all(|message| message.chat_id == last));
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_chat_never_waits_for_the_relay() {
    let (_server_dir, _peers, alice, chats) = world(200).await;
    let chat_id = chats[0].clone();
    let generation = alice.begin_chat_switch();
    alice.enter_chat(&chat_id).expect("enter chat");

    // A non-routable address would stall every request for the full timeout.
    // The click path is synchronous and local, so it must be unaffected.
    alice
        .set_server_url("http://10.255.255.1:9")
        .expect("point at a black hole");
    let started = Instant::now();
    let window = alice.chat_window(&chat_id).expect("window");
    let elapsed = started.elapsed();

    assert_eq!(window.len(), 60);
    assert!(
        elapsed < Duration::from_millis(500),
        "the window is read from SQLite, not the relay (took {elapsed:?})"
    );
    assert!(alice.is_current_chat_switch(generation));
}

#[tokio::test(flavor = "multi_thread")]
async fn older_pages_walk_the_whole_history_without_gaps() {
    let (_server_dir, _peers, alice, chats) = world(300).await;
    let chat_id = chats[0].clone();
    alice.enter_chat(&chat_id).expect("enter chat");

    let window = alice.chat_window(&chat_id).expect("window");
    let mut collected: Vec<String> = window.iter().map(|message| message.id.clone()).collect();

    // Scroll up: each page is anchored on the current first bubble.
    loop {
        let before = collected.first().expect("anchor").clone();
        let page = alice
            .older_messages(&chat_id, &before, 80)
            .expect("older page");
        if page.is_empty() {
            break;
        }
        assert!(
            page.iter().all(|message| message.chat_id == chat_id),
            "pages stay inside the chat"
        );
        collected.splice(0..0, page.iter().map(|message| message.id.clone()));
    }

    let expected: Vec<String> = (1..=300).map(|seq| format!("{chat_id}-m{seq}")).collect();
    assert_eq!(collected, expected, "no duplicates and no missing rows");

    // Paging past the oldest row is an empty page, not a loop.
    assert!(alice
        .older_messages(&chat_id, &expected[0], 80)
        .expect("empty page")
        .is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn open_at_finds_a_message_outside_the_tail_window() {
    let (_server_dir, _peers, alice, chats) = world(600).await;
    let chat_id = chats[0].clone();
    alice.enter_chat(&chat_id).expect("enter chat");

    let tail = alice.chat_window(&chat_id).expect("window");
    assert!(
        !tail
            .iter()
            .any(|message| message.id == format!("{chat_id}-m10")),
        "the target really is older than the window"
    );

    let at_target = alice
        .messages_at(&chat_id, &format!("{chat_id}-m10"))
        .expect("jump window");
    assert!(
        at_target
            .iter()
            .any(|message| message.id == format!("{chat_id}-m10")),
        "open_chat_at loads a window around the target"
    );
    assert!(at_target.iter().all(|message| message.chat_id == chat_id));
}
