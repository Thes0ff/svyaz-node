//! Stage 2D: persistent zero-knowledge media storage and retention policies.
//!
//! The relay used to unlink every blob as soon as the last device acknowledged
//! it. These tests pin the replacement contract:
//!
//! * bytes live in `<data_dir>/blobs/`, keyed by an opaque media id, and the
//!   database keeps only sizes, hashes and timestamps;
//! * `forever` keeps files older than the old 24-hour TTL;
//! * `ttl_days` removes only the blobs that are actually older than the window;
//! * `max_disk_gb` evicts the oldest heavy originals first and encrypted
//!   previews last;
//! * the admin storage endpoints report usage and can prune on demand, while a
//!   non-admin account is denied.

#[path = "common/e2e.rs"]
mod e2e;
use messeger_server::api::default_test_config;
use messeger_server::db::Db;
use messeger_server::relay::{
    AcceptMedia, AcceptPreview, RelayStore, RetentionMode, RetentionPolicy,
};
use messeger_server::spawn_test_server;
use messeger_shared::{
    MediaInfo, MediaKind, NodeSettings, RegisterRequest, StoragePruneResult, StorageStats,
    UpdateNodeSettingsRequest,
};
use std::sync::Arc;

const MIB: i64 = 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn fixture(
    mode: RetentionMode,
    ttl_days: i64,
) -> (
    tempfile::TempDir,
    Arc<Db>,
    RelayStore,
    String,
    String,
    String,
) {
    let dir = tempfile::tempdir().expect("dir");
    let db = Arc::new(Db::open(dir.path().join("server.db")).expect("db"));
    let relay = RelayStore::new(
        db.clone(),
        dir.path(),
        RetentionPolicy {
            mode,
            max_disk_gb: 1,
            ttl_days,
        },
    )
    .expect("relay");
    let alice = db.get_or_create_user("alice").expect("alice").id;
    let bob = db.get_or_create_user("bob").expect("bob").id;
    let chat = db
        .get_or_create_direct_chat(&alice, &bob)
        .expect("direct chat");
    (dir, db, relay, alice, bob, chat)
}

fn upload(relay: &RelayStore, sender: &str, chat: &str, bytes: &[u8]) -> MediaInfo {
    relay
        .accept(AcceptMedia {
            message_id: uuid::Uuid::new_v4().to_string(),
            chat_id: chat.to_string(),
            sender_id: sender.to_string(),
            sender_device_id: format!("legacy:{sender}"),
            kind: MediaKind::File,
            mime: "application/octet-stream".into(),
            width: None,
            height: None,
            duration_ms: None,
            bytes: bytes.to_vec(),
            blake3: None,
            e2e_envelope: Some(e2e::media_envelope(chat)),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        })
        .expect("accept")
        .media
}

/// Insert a metadata row plus a tiny real file shaped like the declared size.
#[allow(clippy::too_many_arguments)]
fn seed_blob(
    relay: &RelayStore,
    db: &Db,
    chat: &str,
    sender: &str,
    id: &str,
    size_bytes: i64,
    created_at: i64,
    is_preview: bool,
) {
    relay
        .blob_store()
        .put_blocking(id, b"ciphertext-placeholder")
        .expect("seed file");
    let media = MediaInfo {
        media_id: id.to_string(),
        kind: MediaKind::File,
        mime: "application/octet-stream".into(),
        size_bytes,
        sha256: "0".repeat(64),
        width: None,
        height: None,
        duration_ms: None,
    };
    db.insert_media_blob(
        &media,
        if is_preview { "" } else { "message" },
        chat,
        sender,
        relay.blob_path(id).to_string_lossy().as_ref(),
        created_at,
        0,
        is_preview,
    )
    .expect("insert blob row");
}

#[test]
fn store_keeps_only_ciphertext_and_opaque_metadata() {
    let (dir, _db, relay, alice, _bob, chat) = fixture(RetentionMode::Forever, 90);
    let ciphertext = b"\x00SVYZCH01-opaque-ciphertext-without-any-signature".to_vec();
    let media = upload(&relay, &alice, &chat, &ciphertext);

    // Files live in the permanent store, named only by the opaque media id.
    let store_dir = dir.path().join("blobs");
    let files = std::fs::read_dir(&store_dir)
        .expect("blob dir")
        .flatten()
        .filter(|e| e.path().is_file())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let stored = std::fs::read(files[0].path()).expect("read stored blob");
    assert_eq!(stored, ciphertext, "the store keeps the bytes verbatim");
    assert!(
        !stored.windows(4).any(|w| w == b"\xFF\xD8\xFF\xE0"),
        "no JPEG header can appear in opaque storage"
    );

    let (mime, size, is_preview): (String, i64, i64) =
        rusqlite::Connection::open(dir.path().join("server.db"))
            .expect("sqlite")
            .query_row(
                "SELECT mime, size_bytes, is_preview FROM media_blobs WHERE media_id = ?1",
                [&media.media_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("media row");
    assert_eq!(mime, "application/octet-stream");
    assert_eq!(size, ciphertext.len() as i64);
    assert_eq!(is_preview, 0);
    assert_eq!(media.size_bytes, ciphertext.len() as i64);
    assert_eq!(media.mime, "application/octet-stream");
}

#[test]
fn forever_keeps_blobs_older_than_the_old_24h_ttl() {
    let (_dir, db, relay, alice, _bob, chat) = fixture(RetentionMode::Forever, 90);
    db.set_node_setting("media_retention_mode", "forever", 0)
        .expect("setting");
    let now = messeger_shared::now_ms();
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "old",
        1024,
        now - 30 * DAY_MS,
        false,
    );

    let report = relay.gc().expect("gc");
    assert_eq!(report.expired_deleted, 0);
    assert!(relay.blob_path("old").exists(), "forever keeps the file");
    assert_eq!(
        db.media_location("old").expect("row").expect("missing").1,
        "relay"
    );
}

#[test]
fn ttl_days_removes_only_expired_blobs() {
    let (_dir, db, relay, alice, _bob, chat) = fixture(RetentionMode::TtlDays, 2);
    let now = messeger_shared::now_ms();
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "stale",
        10 * MIB,
        now - 5 * DAY_MS,
        false,
    );
    seed_blob(&relay, &db, &chat, &alice, "fresh", 10 * MIB, now, false);
    seed_blob(&relay, &db, &chat, &alice, "fresh-preview", 1024, now, true);

    let report = relay.gc().expect("gc");
    assert_eq!(report.expired_deleted, 1, "only the stale blob expires");
    assert!(!relay.blob_path("stale").exists());
    assert!(relay.blob_path("fresh").exists());
    assert!(relay.blob_path("fresh-preview").exists());
    assert_eq!(
        db.media_location("stale").expect("row").expect("missing").1,
        "deleted"
    );
    assert_eq!(report.freed_bytes, 10 * MIB as u64);
}

#[test]
fn max_disk_gb_evicts_old_heavy_originals_first_and_keeps_previews() {
    let (_dir, db, relay, alice, _bob, chat) = fixture(RetentionMode::MaxDiskGb, 90);
    let now = messeger_shared::now_ms();
    // 600 MiB old + 600 MiB fresh + 100 MiB preview = 1.3 GiB over a 1 GiB quota.
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "old-heavy",
        600 * MIB,
        now - 10 * DAY_MS,
        false,
    );
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "fresh-heavy",
        600 * MIB,
        now,
        false,
    );
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "preview",
        100 * MIB,
        now - 20 * DAY_MS,
        true,
    );

    let report = relay.gc().expect("gc");
    assert_eq!(report.evicted, 1);
    assert_eq!(report.evicted_originals, 1);
    assert_eq!(report.evicted_previews, 0);
    assert_eq!(report.freed_bytes, 600 * MIB as u64);
    assert_eq!(
        db.media_location("old-heavy")
            .expect("row")
            .expect("missing")
            .1,
        "deleted"
    );
    // Fresh original and even the older preview survive: retention prefers to
    // drop heavy originals before small thumbnails.
    assert_eq!(
        db.media_location("fresh-heavy")
            .expect("row")
            .expect("missing")
            .1,
        "relay"
    );
    assert_eq!(
        db.media_location("preview")
            .expect("row")
            .expect("missing")
            .1,
        "relay"
    );
}

#[test]
fn quota_drops_an_original_before_a_preview_even_when_the_preview_is_older() {
    let (_dir, db, relay, alice, _bob, chat) = fixture(RetentionMode::MaxDiskGb, 90);
    let now = messeger_shared::now_ms();
    // Preview is the oldest row and the original is fresh: size ordering must
    // still protect the thumbnail.
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "preview",
        300 * MIB,
        now - 30 * DAY_MS,
        true,
    );
    seed_blob(
        &relay,
        &db,
        &chat,
        &alice,
        "original",
        900 * MIB,
        now,
        false,
    );

    let report = relay.gc().expect("gc");
    assert_eq!(report.evicted_originals, 1);
    assert_eq!(report.evicted_previews, 0);
    assert_eq!(
        db.media_location("original")
            .expect("row")
            .expect("missing")
            .1,
        "deleted"
    );
    assert_eq!(
        db.media_location("preview")
            .expect("row")
            .expect("missing")
            .1,
        "relay"
    );
}

#[test]
fn preview_blob_is_linked_and_shares_the_message_lifetime() {
    let (_dir, db, relay, alice, _bob, chat) = fixture(RetentionMode::Forever, 90);
    let preview = relay
        .accept_preview(AcceptPreview {
            chat_id: chat.clone(),
            sender_id: alice.clone(),
            kind: MediaKind::Photo,
            bytes: b"tiny-encrypted-preview".to_vec(),
            sha256: "0".repeat(64),
        })
        .expect("preview");
    let req = AcceptMedia {
        message_id: "with-preview".into(),
        chat_id: chat.clone(),
        sender_id: alice.clone(),
        sender_device_id: format!("legacy:{alice}"),
        kind: MediaKind::Photo,
        mime: "application/octet-stream".into(),
        width: None,
        height: None,
        duration_ms: None,
        bytes: b"original".to_vec(),
        blake3: None,
        e2e_envelope: Some(e2e::media_envelope(&chat)),
        reply_to_message_id: None,
        thread_root_id: None,
        preview_media_id: Some(preview.media_id.clone()),
    };
    let res = relay.accept(req).expect("accept");

    let stats = relay.storage_stats().expect("stats");
    assert_eq!(stats.originals_count, 1);
    assert_eq!(stats.previews_count, 1);
    assert_eq!(stats.mode, "forever");

    let ids = db.media_ids_for_message("with-preview").expect("ids");
    assert!(ids.contains(&preview.media_id));
    assert!(ids.contains(&res.media.media_id));
    assert_eq!(
        relay
            .delete_blobs_for_message("with-preview")
            .expect("delete"),
        2
    );
    assert!(!relay.blob_path(&preview.media_id).exists());
    assert_eq!(
        db.media_location(&preview.media_id)
            .expect("row")
            .expect("missing")
            .1,
        "deleted"
    );
}

// ---------------------------------------------------------------------------
// Admin storage endpoints
// ---------------------------------------------------------------------------

async fn register(client: &reqwest::Client, base: &str, username: &str, device: &str) -> String {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: "password-123".to_string(),
            display_name: None,
            public_key: Some(format!("{device}-key")),
            invite_code: None,
            device_name: Some(device.to_string()),
            device_id: Some(device.to_string()),
        })
        .send()
        .await
        .expect("register");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    let login: messeger_shared::LoginResponse = resp.json().await.expect("login json");
    login.token
}

#[tokio::test]
async fn admin_storage_stats_and_prune_are_admin_only() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("server");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    // The super-admin list in the test config is `3pex`; a normal account is not
    // allowed to see node storage.
    let admin = register(&client, &base, "3pex", "admin-pc").await;
    let user = register(&client, &base, "bob", "bob-pc").await;

    let stats: StorageStats = client
        .get(format!("{base}/api/admin/storage/stats"))
        .bearer_auth(&admin)
        .send()
        .await
        .expect("stats request")
        .json()
        .await
        .expect("stats json");
    assert_eq!(stats.mode, "max_disk_gb");
    assert_eq!(stats.max_disk_gb, 10);
    assert_eq!(stats.limit_bytes, 10 * 1024 * 1024 * 1024);
    assert_eq!(stats.used_bytes, 0);
    let disk = stats.data_dir.expect("test filesystem capacity");
    assert!(disk.total_bytes > 0);
    assert_eq!(disk.used_bytes + disk.free_bytes, disk.total_bytes);

    let denied = client
        .get(format!("{base}/api/admin/storage/stats"))
        .bearer_auth(&user)
        .send()
        .await
        .expect("denied request");
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);

    let settings: NodeSettings = client
        .patch(format!("{base}/api/admin/node/settings"))
        .bearer_auth(&admin)
        .json(&UpdateNodeSettingsRequest {
            media_retention_mode: Some("ttl_days".into()),
            media_ttl_days: Some(30),
            ..Default::default()
        })
        .send()
        .await
        .expect("patch settings")
        .json()
        .await
        .expect("settings json");
    assert_eq!(settings.media_retention_mode, "ttl_days");
    assert_eq!(settings.media_ttl_days, 30);

    let stats: StorageStats = client
        .get(format!("{base}/api/admin/storage/stats"))
        .bearer_auth(&admin)
        .send()
        .await
        .expect("stats request")
        .json()
        .await
        .expect("stats json");
    assert_eq!(stats.mode, "ttl_days");
    assert_eq!(stats.limit_bytes, 0, "TTL mode has no byte quota");

    let pruned: StoragePruneResult = client
        .post(format!("{base}/api/admin/storage/prune"))
        .bearer_auth(&admin)
        .send()
        .await
        .expect("prune request")
        .json()
        .await
        .expect("prune json");
    assert_eq!(pruned.removed_originals, 0);
    assert_eq!(pruned.removed_previews, 0);
    assert_eq!(pruned.stats.mode, "ttl_days");
    assert!(pruned.stats.data_dir.is_some());

    let denied = client
        .post(format!("{base}/api/admin/storage/prune"))
        .bearer_auth(&user)
        .send()
        .await
        .expect("denied prune");
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
}
