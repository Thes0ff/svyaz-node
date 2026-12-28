//! Stage 8.3: local PIN lock, encrypted device sync bundles and disappearing
//! messages. All three are local/offline concerns, so the test drives the
//! client crate directly.

use messeger_client_core::db::ClientDb;
use messeger_client_core::ChatView;
use messeger_shared::{now_ms, ChatMemberRole, MessageDto, MessageKind};

fn chat(id: &str) -> ChatView {
    ChatView {
        id: id.to_string(),
        kind: "direct".to_string(),
        title: "Test".to_string(),
        peer_id: Some("peer".to_string()),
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

fn message(id: &str, chat_id: &str, created_at: i64) -> MessageDto {
    MessageDto {
        id: id.to_string(),
        chat_id: chat_id.to_string(),
        sender_id: "me".to_string(),
        seq: 1,
        kind: MessageKind::Text,
        body: Some("привет".to_string()),
        created_at,
        media: None,
        e2e: None,
        reply_to_message_id: None,
        edited_at: None,
        deleted: false,
        reactions: Vec::new(),
        thread_root_id: None,
        comments_count: 0,
        views_count: 0,
    }
}

#[test]
fn pin_hash_roundtrip_and_rejects_bad_format() {
    let (salt, hash) = messeger_client_core::crypto::hash_pin("1234").expect("hash pin");
    assert!(messeger_client_core::crypto::verify_pin(
        "1234", &salt, &hash
    ));
    assert!(!messeger_client_core::crypto::verify_pin(
        "9999", &salt, &hash
    ));
    // Wrong salt/hash encoding must fail closed.
    assert!(!messeger_client_core::crypto::verify_pin(
        "1234",
        "not-base64!!",
        &hash
    ));
    assert!(messeger_client_core::crypto::hash_pin("12").is_err());
    assert!(messeger_client_core::crypto::hash_pin("123456789").is_err());
    assert!(messeger_client_core::crypto::hash_pin("abcd").is_err());
}

#[test]
fn sync_bundle_roundtrip_and_wrong_passphrase() {
    let plaintext = r#"{"chat":"secret-history","n":42}"#;
    let bundle = messeger_client_core::crypto::export_sync_bundle("long-passphrase", plaintext)
        .expect("export");
    let restored = messeger_client_core::crypto::import_sync_bundle(&bundle, "long-passphrase")
        .expect("import");
    assert_eq!(restored, plaintext);

    assert!(messeger_client_core::crypto::import_sync_bundle(&bundle, "different-pass").is_err());
    assert!(
        messeger_client_core::crypto::import_sync_bundle("not json", "long-passphrase").is_err()
    );
}

#[test]
fn disappearing_messages_purge_only_expired_rows() {
    let dir = tempfile::tempdir().expect("dir");
    let db = ClientDb::open(dir.path().join("client.db")).expect("open db");
    db.insert_synced_chat(&chat("c1")).expect("chat");

    let now = now_ms();
    db.upsert_message(
        &message("old", "c1", now - 120_000),
        "me",
        None,
        None,
        false,
    )
    .expect("old message");
    db.upsert_message(&message("fresh", "c1", now), "me", None, None, false)
        .expect("fresh message");
    assert_eq!(
        db.messages("c1", 50).expect("before").len(),
        2,
        "TTL disabled keeps everything"
    );

    db.set_disappear_ttl("c1", 60).expect("ttl");
    let remaining = db.messages("c1", 50).expect("after");
    assert_eq!(remaining.len(), 1, "expired row must be purged");
    assert_eq!(remaining[0].id, "fresh");
    assert_eq!(db.disappear_ttl("c1").expect("ttl read"), 60);
}

#[test]
fn blacklist_mirror_filters_lookups() {
    let dir = tempfile::tempdir().expect("dir");
    let db = ClientDb::open(dir.path().join("client.db")).expect("open db");
    assert!(!db.is_user_blocked("u2").expect("lookup"));

    db.set_blocked_users(&[messeger_shared::BlockedUserDto {
        user_id: "u2".to_string(),
        username: "bob".to_string(),
        display_name: "Bob".to_string(),
        created_at: 1,
    }])
    .expect("set blocked");
    assert!(db.is_user_blocked("u2").expect("lookup"));
    assert_eq!(db.blocked_user_ids().expect("ids"), vec!["u2".to_string()]);

    db.set_blocked_users(&[]).expect("clear");
    assert!(!db.is_user_blocked("u2").expect("lookup"));
}
