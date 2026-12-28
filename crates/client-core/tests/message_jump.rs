//! “Jump to message”: the loaded window, channel-comment paging and deleted
//! targets.
//!
//! Three real failure modes are pinned here:
//!
//! * the newest-500 feed window simply does not contain an old target, so a
//!   jump loaded the wrong slice and the bubble never appeared;
//! * a channel comment never lives in the feed at all, so it has to open its
//!   post's thread with a page that ends at the comment;
//! * a deleted message (deleted for me / for everyone, or a row left behind with
//!   `deleted = 1`) must never be returned by search or by the profile media
//!   tabs — not even when a stale tantivy document survived the deletion and
//!   would otherwise consume the caller's result limit.

use messeger_client_core::db::ClientDb;
use messeger_client_core::{ChatView, MessageView};
use messeger_shared::{ChatMemberRole, MessageKind};

fn chat(id: &str, title: &str) -> ChatView {
    ChatView {
        id: id.to_string(),
        kind: "group".to_string(),
        title: title.to_string(),
        peer_id: None,
        peer_username: None,
        peer_node_id: None,
        peer_node_name: None,
        owner_node_id: None,
        owner_node_name: None,
        last_message: None,
        last_message_sender_id: None,
        last_message_at: 0,
        unread: 0,
        last_seq: 0,
        role: ChatMemberRole::Member,
        peer_online: false,
        peer_presence_status: None,
        peer_last_seen_at: None,
        pinned_message_id: None,
        avatar_id: None,
        avatar_hash: None,
        description: None,
        peer_read_seq: 0,
        is_pinned_chat: false,
        is_archived: false,
        marked_unread: false,
        cleared_before_seq: 0,
        muted: false,
        draft: None,
        disappear_ttl_secs: 0,
        is_channel: false,
        comments_enabled: false,
        is_official: false,
        request_state: "none".to_string(),
    }
}

fn open(dir: &tempfile::TempDir) -> ClientDb {
    ClientDb::open(dir.path().join("client.db")).expect("open db")
}

fn text(db: &ClientDb, id: &str, chat_id: &str, body: &str, created_at: i64) {
    db.insert_local_text_message(id, chat_id, "me", body, created_at, None)
        .expect("insert text");
}

fn synced_text(id: &str, chat_id: &str, body: &str, created_at: i64, deleted: bool) -> MessageView {
    MessageView {
        id: id.to_string(),
        chat_id: chat_id.to_string(),
        sender_id: "peer".to_string(),
        is_mine: false,
        kind: "text".to_string(),
        media_kind: None,
        body: Some(body.to_string()),
        media_id: None,
        created_at,
        seq: 1,
        status: "sent".to_string(),
        media_state: "none".to_string(),
        media_mime: None,
        media_size: None,
        media_duration_ms: None,
        encrypted: false,
        decrypt_error: None,
        reply_to_message_id: None,
        edited_at: None,
        deleted,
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
        album_id: None,
        media_width: None,
        media_height: None,
    }
}

fn ids(hits: &[messeger_client_core::SearchHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.message_id.as_str()).collect()
}

#[test]
fn an_old_target_stays_inside_the_jump_window() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "История")).expect("chat");
    for i in 1..=600 {
        text(
            &db,
            &format!("m{i}"),
            "c1",
            &format!("сообщение {i}"),
            i as i64,
        );
    }

    // The regular feed is the newest 500 rows, so the 10th message is outside it.
    let newest = db.messages("c1", 500).expect("newest");
    assert_eq!(newest.first().expect("first").id, "m101");
    assert!(
        !newest.iter().any(|m| m.id == "m10"),
        "the newest window really does not hold the target"
    );

    // The jump window is anchored on the target: everything older (here just
    // m1..m10) plus 250 newer replies.
    let around = db.messages_around("c1", "m10", 500, 250).expect("around");
    assert_eq!(around.first().expect("head").id, "m1");
    assert_eq!(around.len(), 260, "10 older + 250 newer rows");
    assert_eq!(around.last().expect("tail").id, "m260");
    assert_eq!(around.iter().filter(|m| m.id == "m10").count(), 1);
    // The target keeps its chronological neighbours, so the user can scroll up.
    let target = around.iter().position(|m| m.id == "m10").expect("target");
    assert_eq!(around[target - 1].id, "m9");
    assert_eq!(around[target + 1].id, "m11");
}

#[test]
fn a_short_history_around_an_older_target_returns_everything() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Короткая"))
        .expect("chat");
    for i in 1..=160 {
        text(
            &db,
            &format!("m{i}"),
            "c1",
            &format!("строка {i}"),
            i as i64,
        );
    }

    let around = db.messages_around("c1", "m10", 500, 250).expect("around");
    assert_eq!(around.len(), 160);
    assert_eq!(around.first().expect("head").id, "m1");
    assert_eq!(around.last().expect("tail").id, "m160");
    assert!(around.iter().any(|m| m.id == "m10"));
}

#[test]
fn an_absent_target_yields_an_empty_window() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "История")).expect("chat");
    text(&db, "m1", "c1", "единственное", 1);
    db.delete_message_local("m1").expect("delete");

    // The engine reads this as “target is not here” and falls back to the
    // newest window instead of scrolling into the void.
    assert!(db
        .messages_around("c1", "m1", 500, 250)
        .expect("around")
        .is_empty());
    assert!(db.message_location("m1").expect("location").is_none());
}

#[test]
fn a_comment_target_resolves_to_its_post_and_pages_into_view() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    let mut channel = chat("c1", "Канал");
    channel.is_channel = true;
    channel.comments_enabled = true;
    db.insert_synced_chat(&channel).expect("chat");

    // The feed post (seq 1), then 50 comments (seq 2..=51).
    text(&db, "post1", "c1", "Новость канала", 1);
    for i in 1..=50 {
        db.insert_local_text_message_full(
            &format!("comment-{i}"),
            "c1",
            "peer",
            &format!("комментарий {i}"),
            10 + i,
            None,
            MessageKind::Text,
            None,
            Some("post1"),
            true,
        )
        .expect("comment");
    }

    let location = db
        .message_location("comment-10")
        .expect("location")
        .expect("comment exists");
    assert_eq!(location.chat_id, "c1");
    assert_eq!(location.thread_root_id.as_deref(), Some("post1"));
    assert_eq!(location.seq, 11, "post + ten comments");

    // The relay keeps `seq < before_seq`, so a jump passes `seq + 1`.
    let page = db
        .thread_messages("c1", "post1", Some(location.seq + 1), 200)
        .expect("thread page");
    assert!(
        page.iter().any(|m| m.id == "comment-10"),
        "the target comment must be inside the page"
    );
    assert_eq!(
        page.last().expect("last").id,
        "comment-10",
        "the target is the newest row of its page"
    );
    assert_eq!(
        page.len(),
        10,
        "only comments 1..10 are older than the target"
    );
    // Older pages keep working from the same anchor.
    let older = db
        .thread_messages("c1", "post1", Some(5), 200)
        .expect("older page");
    assert_eq!(older.last().expect("last").id, "comment-3");
}

#[test]
fn deleted_targets_never_return_from_search_or_the_media_tabs() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Файлы")).expect("chat");

    text(&db, "note", "c1", "секретный проект", 1);
    db.insert_local_media_message(
        "photo",
        "c1",
        "me",
        "media-1",
        "file",
        "application/pdf",
        1024,
        None,
        2,
        Some("отчёт.pdf"),
        Some("секретный проект"),
    )
    .expect("media");

    // Sanity: before deletion both are searchable and visible in the tabs.
    let before = db.search_messages(None, "секретный", 10).expect("before");
    assert_eq!(before.len(), 2, "note + media caption");
    assert_eq!(db.list_chat_media("c1", "file").expect("files").len(), 1);

    // “Delete for me” and “delete for everyone” both drop the local row.
    db.delete_message_local("note").expect("delete note");
    db.delete_message_local("photo").expect("delete photo");

    // A crash can leave the index writes behind. Simulate that stale tantivy
    // state, including enough ghosts to eat a small result limit.
    db.index_stale_doc("note", "c1", "секретный проект", 1);
    db.index_stale_doc("photo", "c1", "секретный проект", 2);
    for i in 0..60 {
        db.index_stale_doc(&format!("ghost-{i}"), "c1", "секретный проект", 100 + i);
    }

    // A live row with the same term must still come back first even though the
    // stale documents outnumber the small limit; the ghosts are pruned lazily.
    text(&db, "live", "c1", "секретный проект", 500);
    let after = db.search_messages(None, "секретный", 2).expect("after");
    assert_eq!(ids(&after), vec!["live"], "no deleted row, no ghost");
    assert!(
        db.list_chat_media("c1", "file").expect("files").is_empty(),
        "the deleted file must leave the profile media tab"
    );
    let counts = db.chat_media_counts("c1").expect("counts");
    assert!(
        counts.iter().all(|row| row.count == 0),
        "the deleted file must not be counted: {counts:?}"
    );
}

#[test]
fn a_row_left_with_deleted_flag_is_hidden_everywhere() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Файлы")).expect("chat");

    // A tombstone that only marked the row (no physical delete) must still be
    // invisible to the feed, search and the media tabs.
    db.insert_synced_message(&synced_text("ghost-row", "c1", "секретный проект", 1, true))
        .expect("tombstone");
    // A stale index document for that same id, as an interrupted delete leaves.
    db.index_stale_doc("ghost-row", "c1", "секретный проект", 1);

    assert!(db
        .search_messages(None, "секретный", 10)
        .expect("search")
        .is_empty());
    assert!(db.messages("c1", 50).expect("feed").is_empty());
    assert!(db.list_chat_media("c1", "file").expect("files").is_empty());
    assert!(db
        .message_location("ghost-row")
        .expect("location")
        .is_none());
}
