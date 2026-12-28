//! The local tantivy index backing in-chat and global search.
//!
//! All assertions go through `ClientDb::search_messages`, so they exercise the
//! same path as the Tauri command: Russian morphology, incremental prefixes,
//! file-name fragments, chat scoping, the edit/delete/expiry lifecycle and
//! self-healing after a corrupt index.

use std::time::{Duration, Instant};

use messeger_client_core::db::ClientDb;
use messeger_client_core::ChatView;
use messeger_shared::{now_ms, ChatMemberRole};

fn chat(id: &str, title: &str) -> ChatView {
    ChatView {
        id: id.to_string(),
        kind: "direct".to_string(),
        title: title.to_string(),
        peer_id: Some(format!("peer-{id}")),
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

fn ids(hits: &[messeger_client_core::SearchHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.message_id.as_str()).collect()
}

#[test]
fn russian_morphology_matches_inflections() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Личные")).expect("chat");
    text(&db, "m1", "c1", "Вчера купил красную машину", 1);

    for query in ["машина", "машиной", "машину", "машины"] {
        let hits = db.search_messages(None, query, 20).expect("search");
        assert_eq!(ids(&hits), vec!["m1"], "query {query:?}");
        assert_eq!(hits[0].snippet, "Вчера купил красную машину");
        assert_eq!(hits[0].chat_title, "Личные");
    }

    // The adjective is stemmed too, regardless of grammatical case.
    for query in ["красный", "красная", "красной"] {
        let hits = db.search_messages(None, query, 20).expect("search");
        assert_eq!(ids(&hits), vec!["m1"], "query {query:?}");
    }

    // A different root must not match.
    assert!(db
        .search_messages(None, "велосипед", 20)
        .expect("search")
        .is_empty());
}

#[test]
fn prefix_matches_incremental_typing() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Работа")).expect("chat");
    text(&db, "m1", "c1", "Договор аренды квартиры", 1);
    text(&db, "m2", "c1", "Договорились о встрече", 2);

    let hits = db.search_messages(None, "догов", 20).expect("prefix");
    assert_eq!(hits.len(), 2, "both `договор` and `договорились` match");

    let hits = db.search_messages(None, "ДОГОВ", 20).expect("case");
    assert_eq!(hits.len(), 2, "prefix search is case-insensitive");

    let hits = db.search_messages(None, "арен", 20).expect("mid-prefix");
    assert_eq!(ids(&hits), vec!["m1"]);

    // Digits and Latin text tokenize like SimpleTokenizer.
    text(&db, "m3", "c1", "Счёт INV-2025-42 оплачен", 3);
    let hits = db.search_messages(None, "2025", 20).expect("digits");
    assert_eq!(ids(&hits), vec!["m3"]);
    let hits = db.search_messages(None, "inv", 20).expect("latin prefix");
    assert_eq!(ids(&hits), vec!["m3"]);
}

#[test]
fn filename_fragments_are_searchable() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Файлы")).expect("chat");
    db.insert_local_media_message(
        "m1",
        "c1",
        "me",
        "media-1",
        "file",
        "application/pdf",
        1024,
        None,
        1,
        Some("Отчёт за 2025.pdf"),
        None,
    )
    .expect("media");

    for query in ["Отчёт", "отч", "pdf", "2025"] {
        let hits = db.search_messages(None, query, 20).expect("search");
        assert_eq!(ids(&hits), vec!["m1"], "query {query:?}");
        assert_eq!(hits[0].snippet, "Отчёт за 2025.pdf");
    }
}

#[test]
fn chat_filter_and_freshness_ordering() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Первый")).expect("chat");
    db.insert_synced_chat(&chat("c2", "Второй")).expect("chat");
    text(&db, "old", "c1", "общее слово", 1_000);
    text(&db, "new", "c2", "общее слово", 2_000);

    let all = db.search_messages(None, "слово", 20).expect("global");
    assert_eq!(ids(&all), vec!["new", "old"], "newer first on equal score");

    let scoped = db.search_messages(Some("c1"), "слово", 20).expect("c1");
    assert_eq!(ids(&scoped), vec!["old"]);
    assert_eq!(scoped[0].chat_title, "Первый");

    let scoped = db.search_messages(Some("c2"), "слово", 20).expect("c2");
    assert_eq!(ids(&scoped), vec!["new"]);
}

#[test]
fn edit_delete_and_disappearing_messages_update_the_index() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Тест")).expect("chat");
    text(&db, "m1", "c1", "старый текст", 1_000);

    assert_eq!(
        ids(&db.search_messages(None, "старый", 20).expect("before")),
        vec!["m1"]
    );

    db.apply_edit("m1", "исправленный текст", None, 2_000)
        .expect("edit");
    assert!(
        db.search_messages(None, "старый", 20)
            .expect("old term")
            .is_empty(),
        "the replaced plaintext must disappear from the index"
    );
    assert_eq!(
        ids(&db.search_messages(None, "исправлен", 20).expect("new")),
        vec!["m1"]
    );

    db.delete_message_local("m1").expect("delete");
    assert!(db
        .search_messages(None, "исправлен", 20)
        .expect("after delete")
        .is_empty());

    // Disappearing messages are physically purged; the index must forget them.
    text(
        &db,
        "expired",
        "c1",
        "исчезающее сообщение",
        now_ms() - 120_000,
    );
    text(&db, "fresh", "c1", "свежее сообщение", now_ms());
    db.set_disappear_ttl("c1", 60).expect("ttl");
    let _ = db.messages("c1", 50).expect("purge");
    assert!(
        db.search_messages(None, "исчезающее", 20)
            .expect("expired")
            .is_empty(),
        "expired message must leave the index"
    );
    assert_eq!(
        ids(&db.search_messages(None, "свежее", 20).expect("fresh")),
        vec!["fresh"]
    );

    // Deleting a chat drops every document of that chat.
    db.delete_chat("c1").expect("delete chat");
    assert!(db
        .search_messages(None, "свежее", 20)
        .expect("after chat delete")
        .is_empty());
}

#[test]
fn tantivy_022_marker_forces_rebuild_even_when_document_counts_match() {
    let dir = tempfile::tempdir().expect("dir");
    {
        let db = open(&dir);
        db.insert_synced_chat(&chat("c1", "Архив")).expect("chat");
        text(&db, "m1", "c1", "старый текст", 1);
        db.flush_search_index();
    }
    let marker = dir.path().join("search_index/svyaz-search.version");
    std::fs::write(&marker, "1").expect("legacy marker");
    // Keep the index stale without changing the number of messages.
    rusqlite::Connection::open(dir.path().join("client.db"))
        .expect("sqlite")
        .execute(
            "UPDATE messages SET body = 'купил машину' WHERE id = 'm1'",
            [],
        )
        .expect("edit offline");

    let db = open(&dir);
    assert!(db.wait_search_index_ready(Duration::from_secs(60)));
    assert_eq!(
        std::fs::read_to_string(marker).expect("new marker"),
        messeger_client_core::SEARCH_SCHEMA_VERSION
    );
    assert_eq!(
        ids(&db
            .search_messages(Some("c1"), "машиной", 20)
            .expect("rebuilt")),
        vec!["m1"]
    );
}

#[test]
fn corrupt_index_is_recreated_and_rebuilt_in_the_background() {
    let dir = tempfile::tempdir().expect("dir");
    {
        let db = open(&dir);
        db.insert_synced_chat(&chat("c1", "Архив")).expect("chat");
        text(&db, "m1", "c1", "договор аренды", 1);
        assert_eq!(
            ids(&db.search_messages(None, "договор", 20).expect("live")),
            vec!["m1"]
        );
    }

    // Simulate a torn write / power loss: tantivy's meta file is garbage.
    let meta = dir.path().join("search_index").join("meta.json");
    std::fs::write(&meta, b"{ this is not json").expect("corrupt meta");

    let db = open(&dir);
    assert!(
        db.wait_search_index_ready(Duration::from_secs(60)),
        "background rebuild must finish"
    );
    assert_eq!(
        ids(&db.search_messages(None, "договор", 20).expect("rebuilt")),
        vec!["m1"]
    );

    // Missing directory (e.g. deleted by hand) heals the same way.
    drop(db);
    std::fs::remove_dir_all(dir.path().join("search_index")).expect("remove index");
    let db = open(&dir);
    assert!(db.wait_search_index_ready(Duration::from_secs(60)));
    assert_eq!(
        ids(&db
            .search_messages(None, "аренды", 20)
            .expect("second rebuild")),
        vec!["m1"]
    );
}

#[test]
fn searching_five_thousand_messages_is_fast() {
    let dir = tempfile::tempdir().expect("dir");
    let db = open(&dir);
    db.insert_synced_chat(&chat("c1", "Объём")).expect("chat");

    let start = Instant::now();
    for index in 0..5_000 {
        text(
            &db,
            &format!("m{index}"),
            "c1",
            &format!("Сообщение номер {index} про договор аренды и машину"),
            index as i64,
        );
    }
    let inserted = start.elapsed();

    let started = Instant::now();
    let hits = db.search_messages(None, "договор", 200).expect("search");
    let elapsed = started.elapsed();

    assert_eq!(hits.len(), 200, "limit is honoured");
    // Generous bound: the suite runs its cases in parallel on a busy machine,
    // the real number is tens of milliseconds (printed below).
    assert!(
        elapsed < Duration::from_secs(5),
        "search took {elapsed:?} after indexing 5000 messages in {inserted:?}"
    );
    eprintln!("5000 messages: indexed in {inserted:?}, search in {elapsed:?}");
}
