//! Local SQLite storage for the client (chats, messages, media cache index).

use messeger_shared::{
    now_ms, ChatDto, ChatMemberRole, MediaInfo, MessageDto, MessageKind, PresenceStatus,
    ReactionDto,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::search::{LocalSearch, SearchInput};

#[derive(Debug, thiserror::Error)]
pub enum ClientDbError {
    #[error("{prefix}: {0}", prefix = crate::i18n::text("SQLite", "SQLite"))]
    Sqlite(#[from] rusqlite::Error),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("Файловая система", "Filesystem"))]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type ClientDbResult<T> = Result<T, ClientDbError>;

fn default_request_state() -> String {
    "none".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatView {
    pub id: String,
    /// `direct`, `group` or `saved` (personal bookmarks).
    pub kind: String,
    pub title: String,
    pub peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_username: Option<String>,
    /// Direct chat with a user of another node: the peer's canonical node id and
    /// a human name for the compact federation badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_node_name: Option<String>,
    /// Stage 3A: the node that owns a federated group (`None` for local chats).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_node_name: Option<String>,
    /// Stage 2C: `none` | `incoming_request` | `outgoing_request`. A pending
    /// federated chat lives in the quiet «Запросы» folder.
    #[serde(default = "default_request_state")]
    pub request_state: String,
    pub last_message: Option<String>,
    /// Sender of the previewed message (drives «Вы:» in the chat list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_sender_id: Option<String>,
    pub last_message_at: i64,
    pub unread: i64,
    pub last_seq: i64,
    /// Own role in this chat (`admin` only for the group owner).
    pub role: ChatMemberRole,
    /// Direct chats: live presence of the peer (kept from the last server snapshot).
    pub peer_online: bool,
    /// Direct chats: tri-state presence (`online` / `away` / `offline`). `None`
    /// until the relay sends it; the UI then falls back to `peer_online`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_presence_status: Option<PresenceStatus>,
    /// Direct chats: last time the peer was seen online (Unix ms).
    pub peer_last_seen_at: Option<i64>,
    /// Pinned message (shown as a bar above the history).
    pub pinned_message_id: Option<String>,
    /// Server-side avatar of a group, or of the peer in a direct chat.
    pub avatar_id: Option<String>,
    pub avatar_hash: Option<String>,
    /// Chat description (shown in the chat info panel).
    pub description: Option<String>,
    /// Highest `seq` read by another member — drives `✓✓` for own messages.
    pub peer_read_seq: i64,
    /// Local-only: chat is pinned to the top of the list.
    pub is_pinned_chat: bool,
    /// Local-only: chat is hidden in the “Archive” filter.
    pub is_archived: bool,
    /// Local-only: “Пометить как непрочитанное” — a blue dot without a counter.
    pub marked_unread: bool,
    /// Local-only: rows with `seq <= cleared_before_seq` were cleared here, so
    /// catch-up starts after them and cannot resurrect the deleted history.
    pub cleared_before_seq: i64,
    /// Local-only: the chat is muted (no sound/notifications).
    pub muted: bool,
    /// Local-only: unsent draft text.
    pub draft: Option<String>,
    /// Local-only disappearing-message TTL in seconds (0 = disabled).
    pub disappear_ttl_secs: i64,
    /// News channel: only the owner/admin publishes feed posts.
    pub is_channel: bool,
    /// Channel: members may comment under feed posts.
    pub comments_enabled: bool,
    /// The single built-in «Объявления узла» channel (plaintext posts).
    pub is_official: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageView {
    pub id: String,
    pub chat_id: String,
    pub sender_id: String,
    pub is_mine: bool,
    pub kind: String,
    pub media_kind: Option<String>,
    pub body: Option<String>,
    pub media_id: Option<String>,
    pub created_at: i64,
    pub seq: i64,
    pub status: String,
    /// `local` | `evicted` | `pending` | `missing` | `none`
    pub media_state: String,
    pub media_mime: Option<String>,
    pub media_size: Option<i64>,
    pub media_duration_ms: Option<i64>,
    /// This message arrived/stored with an E2E envelope.
    pub encrypted: bool,
    /// Set when an E2E message could not be decrypted (tamper, key change).
    pub decrypt_error: Option<String>,
    /// Quoted message id, when this message replies to another one.
    pub reply_to_message_id: Option<String>,
    /// Last author edit (Unix ms).
    pub edited_at: Option<i64>,
    /// Deleted for everyone (body/envelope/media removed).
    pub deleted: bool,
    /// Aggregated reactions (emoji pills).
    pub reactions: Vec<ReactionDto>,
    /// Original file name of an encrypted arbitrary file (E2E-only).
    pub media_name: Option<String>,
    /// The cached blob of this message is protected from cleanup.
    pub media_protected: bool,
    /// Name of the original author for forwarded messages (E2E-only).
    pub forwarded_from: Option<String>,
    /// The message comes from a newer peer (unknown kind, newer E2E envelope or
    /// `min_protocol_version` inside the payload). The UI shows an update card.
    pub requires_update: bool,
    /// Feed post this row is a comment of (`None` for feed posts themselves).
    pub thread_root_id: Option<String>,
    /// Feed post only: live comment count from the relay.
    pub comments_count: i64,
    /// Feed post only: unique-viewer count from the relay.
    pub views_count: i64,
    /// A decrypted copy of this file lives in the user's download folder.
    #[serde(default)]
    pub file_downloaded: bool,
    /// File name of that downloaded copy (as shown to the user).
    #[serde(default)]
    pub file_saved_name: Option<String>,
    /// Shared identifier for media sent as one album.
    #[serde(default)]
    pub album_id: Option<String>,
    /// Plaintext media dimensions used to keep the message layout stable.
    #[serde(default)]
    pub media_width: Option<i64>,
    #[serde(default)]
    pub media_height: Option<i64>,
}

/// One decrypted file saved into the user's download folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadedFile {
    pub message_id: String,
    pub chat_id: String,
    pub path: String,
    pub file_name: String,
    pub size_bytes: i64,
    pub mime: String,
    pub created_at: i64,
}

/// One local search hit (decrypted plaintext never leaves the device).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: String,
    pub chat_id: String,
    pub chat_title: String,
    pub sender_id: String,
    pub kind: String,
    pub seq: i64,
    pub created_at: i64,
    pub snippet: String,
    /// Set when the hit is a comment under a channel feed post, so the UI can
    /// open the `ChannelComments` thread instead of the channel timeline.
    #[serde(default)]
    pub thread_root_id: Option<String>,
}

/// Where one message lives. Used by “jump to message” to route a search hit or
/// a profile-media item before loading a feed window around it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageLocation {
    pub chat_id: String,
    /// Feed post this row is a comment of (`None` for feed posts themselves).
    pub thread_root_id: Option<String>,
    pub created_at: i64,
    pub seq: i64,
}

impl MessageView {
    pub fn is_media(&self) -> bool {
        self.kind == "media"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaRow {
    pub id: String,
    pub message_id: String,
    pub chat_id: String,
    pub kind: String,
    pub local_path: String,
    pub size_bytes: i64,
    pub created_at: i64,
    pub last_accessed_at: i64,
    pub evicted: bool,
    pub sha256: String,
    pub mime: String,
    /// Protected rows (`protected = 1`) are never evicted by the LRU or by
    /// “clear cache” — only an explicit “also delete protected” request.
    pub protected: bool,
}

/// Stage 2D: locally cached encrypted-preview thumbnail. It lives outside the
/// evictable media cache so a cleared cache or an evicted original can still
/// render a lightweight placeholder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaPreviewRow {
    pub message_id: String,
    pub preview_media_id: String,
    pub local_path: String,
    pub mime: String,
    pub size_bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub sha256: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct KindUsage {
    pub kind: String,
    pub label: String,
    pub bytes: u64,
    pub count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatUsage {
    pub chat_id: String,
    pub title: String,
    pub bytes: u64,
    pub protected_bytes: u64,
    pub count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageStats {
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub live_count: i64,
    pub evicted_count: i64,
    pub protected_bytes: u64,
    pub protected_count: i64,
    pub by_kind: Vec<KindUsage>,
    pub by_chat: Vec<ChatUsage>,
    /// Bytes never written to disk because an identical content-defined chunk
    /// was already in the local CAS. Monotonic across cache clears.
    #[serde(default)]
    pub saved_bytes: u64,
}

/// One unfinished chunked upload. Kept in SQLite so a relaunch can resume.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingUploadRow {
    pub message_id: String,
    pub chat_id: String,
    pub upload_id: Option<String>,
    pub kind: String,
    pub mime: String,
    pub file_name: Option<String>,
    pub duration_ms: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub caption: Option<String>,
    pub forwarded_from: Option<String>,
    /// Channel post this media belongs to as a comment (`None` for a feed post).
    pub thread_root_id: Option<String>,
    /// Reply target is retained so a resumed upload publishes the same relation.
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// Album identity survives a restart along with the encrypted envelope.
    #[serde(default)]
    pub album_id: Option<String>,
    pub plaintext_sha256: String,
    pub ciphertext_sha256: String,
    pub ciphertext_blake3: String,
    pub ciphertext_size: i64,
    pub plaintext_size: i64,
    pub local_media_id: String,
    pub chunk_count: i64,
    pub container_path: String,
    pub envelope_json: String,
    /// Stage 2D: encrypted thumbnail uploaded before the original. Persisted so
    /// a resumed upload still links the preview to its message.
    #[serde(default)]
    pub preview_media_id: Option<String>,
    pub state: String,
    pub attempts: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaCategoryCount {
    pub category: String,
    pub count: i64,
}

/// Buckets of the chat info panel (photo / video / files / audio / voice).
pub const MEDIA_CATEGORIES: [&str; 5] = ["photo", "video", "file", "audio", "voice"];

/// Maps a stored message `media_kind` to a panel bucket. Video notes share the
/// "video" bucket (they are videos with a round crop).
pub fn media_category(media_kind: Option<&str>) -> Option<&'static str> {
    match media_kind? {
        "photo" => Some("photo"),
        "video" | "video_note" => Some("video"),
        "file" => Some("file"),
        "audio" => Some("audio"),
        "voice" => Some("voice"),
        _ => None,
    }
}

/// Same cap as `search.rs::MAX_FETCH`: deeper fetches cannot return more.
const MAX_SEARCH_HITS: usize = 1_000;

/// `(chat_title, sender_id, kind, seq, media_name, thread_root_id)` read from
/// SQLite for one index hit, before it becomes a [`SearchHit`].
type SearchMeta = (String, String, String, i64, Option<String>, Option<String>);

/// Cumulative bytes saved by the local chunk CAS. Survives cache clears.
pub const CAS_SAVED_BYTES_KEY: &str = "cas_saved_bytes";

pub struct ClientDb {
    pub(crate) ratchet: Mutex<std::sync::Weak<crate::engine::ratchet::Vault>>,
    pub(crate) ratchet_sync: tokio::sync::Notify,
    profile: Option<Arc<ClientDb>>,
    conn: Mutex<Connection>,
    path: PathBuf,
    /// Local tantivy index mirrored from `messages` (never leaves the device).
    search: LocalSearch,
}

impl ClientDb {
    pub fn open(path: impl AsRef<Path>) -> ClientDbResult<Self> {
        Self::open_inner(path.as_ref(), true)
    }

    pub(crate) fn profile(path: &Path) -> ClientDbResult<Self> {
        Self::open_inner(path, false)
    }

    pub(crate) fn history(path: &Path, profile: Arc<Self>) -> ClientDbResult<Self> {
        let mut db = Self::open_inner(path, path != Path::new(":memory:"))?;
        db.profile = Some(profile);
        Ok(db)
    }

    fn open_inner(path: &Path, index: bool) -> ClientDbResult<Self> {
        let path = path.to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // The profile is a single-writer local cache: WAL + NORMAL keeps a commit
        // from waiting on an fsync storm while staying crash-safe (only the last
        // transaction can be lost on a power cut, and it is re-fetched anyway).
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        // ~8 MiB page cache and a 192 MiB mmap window: the message list and the
        // media-cache joins then run from memory instead of re-reading pages.
        conn.pragma_update(None, "cache_size", -8000)?;
        conn.pragma_update(None, "mmap_size", 201_326_592)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut db = Self {
            ratchet: Mutex::default(),
            ratchet_sync: tokio::sync::Notify::new(),
            profile: None,
            conn: Mutex::new(conn),
            path: path.clone(),
            search: LocalSearch::disabled(),
        };
        db.migrate()?;
        if !index {
            return Ok(db);
        }
        // The full-text index is opened only after the additive migrations, so
        // the rebuild can safely select `media_name`/`deleted` columns.
        let indexable = db.count_indexable_messages().unwrap_or(0);
        let index_dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("search_index");
        db.search = LocalSearch::open(&path, index_dir, indexable);
        Ok(db)
    }

    /// Number of rows that belong in the full-text index. Used to detect a
    /// stale/partial index and trigger a rebuild.
    fn count_indexable_messages(&self) -> ClientDbResult<u64> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE deleted = 0
               AND (COALESCE(body, '') <> '' OR COALESCE(media_name, '') <> '')",
            [],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    /// Re-open the local index after a logout removed it. History stays in
    /// SQLite, so the rebuild runs in the background while searches fall back
    /// to the `LIKE` scan.
    pub fn ensure_search_index(&self) {
        if self.search.is_open() {
            return;
        }
        let indexable = self.count_indexable_messages().unwrap_or(0);
        self.search.ensure_open(indexable);
    }

    /// Close and delete `<profile>/search_index` (logout / profile cleanup).
    pub fn purge_search_index(&self) {
        self.search.purge();
    }

    /// Persist pending index writes. The updater exits the process through
    /// `std::process::exit`, which skips `Drop`, so the caller flushes first.
    pub fn flush_search_index(&self) {
        self.search.flush();
    }

    /// Whether the tantivy index (not the SQLite fallback) answers searches.
    pub fn search_index_ready(&self) -> bool {
        self.search.is_available()
    }

    /// Test helper: wait for a background rebuild to finish.
    pub fn wait_search_index_ready(&self, timeout: std::time::Duration) -> bool {
        self.search.wait_ready(timeout)
    }

    /// Test helper: write a document straight into the index, bypassing SQLite.
    /// Reproduces a stale tantivy row (an index write survived while the
    /// message itself was already gone), which search must prune lazily.
    #[doc(hidden)]
    pub fn index_stale_doc(&self, message_id: &str, chat_id: &str, body: &str, created_at: i64) {
        self.search.upsert(&SearchInput {
            message_id,
            chat_id,
            created_at,
            body: Some(body),
            filename: None,
        });
    }

    /// Re-read one row and mirror it into the index. Called after every
    /// mutation so edits/deletes cannot leave stale plaintext behind.
    fn sync_search_row(&self, message_id: &str) {
        let row = {
            let conn = self.conn();
            conn.query_row(
                "SELECT chat_id, created_at, body, media_name, deleted
                 FROM messages WHERE id = ?1",
                params![message_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)? != 0,
                    ))
                },
            )
            .optional()
        };
        match row {
            Ok(Some((chat_id, created_at, body, filename, deleted))) => {
                if deleted {
                    self.search.delete(message_id);
                } else {
                    self.search.upsert(&SearchInput {
                        message_id,
                        chat_id: &chat_id,
                        created_at,
                        body: body.as_deref(),
                        filename: filename.as_deref(),
                    });
                }
            }
            Ok(None) => self.search.delete(message_id),
            Err(error) => tracing::warn!("search index sync skipped for {message_id}: {error}"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fold the write-ahead log back into `client.db` and truncate it.
    ///
    /// SQLite already auto-checkpoints every ~1000 pages, but a desktop profile
    /// that sits in the cold tray for hours keeps the last WAL segments on
    /// disk. Truncating on tray/exit keeps the profile small and lets the next
    /// start open without replaying a large WAL.
    pub fn checkpoint_wal(&self) -> ClientDbResult<()> {
        let conn = self.conn();
        // `TRUNCATE` also resets the WAL file to zero bytes; BUSY is not an
        // error here (another reader may be mid-transaction) — the next exit
        // or idle moment retries.
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn migrate(&self) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS trusted_fallback_nodes (
                node_id TEXT PRIMARY KEY, public_key TEXT NOT NULL, name TEXT NOT NULL,
                base_url TEXT NOT NULL, enabled INTEGER NOT NULL, root TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ble_pins (
                chat_id TEXT PRIMARY KEY, peer TEXT NOT NULL, signer TEXT NOT NULL,
                devices TEXT NOT NULL, fetched INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS lan_members (
                chat_id TEXT PRIMARY KEY, fetched INTEGER NOT NULL, members TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS lan_outbox (
                message_id TEXT PRIMARY KEY, root TEXT NOT NULL, request TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chats (
                id              TEXT PRIMARY KEY,
                peer_id         TEXT,
                title           TEXT NOT NULL,
                last_message_at INTEGER NOT NULL DEFAULT 0,
                unread          INTEGER NOT NULL DEFAULT 0,
                last_seq        INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS deleted_for_me (
                message_id TEXT PRIMARY KEY
            );

            CREATE TABLE IF NOT EXISTS messages (
                id                TEXT PRIMARY KEY,
                chat_id           TEXT NOT NULL,
                sender_id         TEXT NOT NULL,
                kind              TEXT NOT NULL,
                body              TEXT,
                media_id          TEXT,
                media_kind        TEXT,
                media_mime        TEXT,
                media_size        INTEGER,
                media_duration_ms INTEGER,
                created_at        INTEGER NOT NULL,
                seq               INTEGER NOT NULL DEFAULT 0,
                status            TEXT NOT NULL DEFAULT 'sent',
                media_state       TEXT NOT NULL DEFAULT 'none',
                e2e_envelope      TEXT,
                encrypted         INTEGER NOT NULL DEFAULT 0,
                decrypt_error     TEXT,
                reply_to_message_id TEXT,
                edited_at         INTEGER,
                deleted           INTEGER NOT NULL DEFAULT 0,
                reactions         TEXT NOT NULL DEFAULT '[]',
                media_name        TEXT,
                forwarded_from    TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_messages_chat ON messages(chat_id, seq);
            CREATE INDEX IF NOT EXISTS idx_messages_chat_created ON messages(chat_id, created_at);

            CREATE TABLE IF NOT EXISTS media_cache (
                id               TEXT PRIMARY KEY,
                message_id       TEXT NOT NULL,
                chat_id          TEXT NOT NULL,
                type             TEXT NOT NULL,
                local_path       TEXT NOT NULL,
                size_bytes       INTEGER NOT NULL,
                created_at       INTEGER NOT NULL,
                last_accessed_at INTEGER NOT NULL,
                evicted          INTEGER NOT NULL DEFAULT 0,
                sha256           TEXT NOT NULL DEFAULT '',
                mime             TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS media_previews (
                message_id       TEXT PRIMARY KEY,
                preview_media_id TEXT NOT NULL,
                local_path       TEXT NOT NULL,
                mime             TEXT NOT NULL,
                size_bytes       INTEGER NOT NULL,
                width            INTEGER,
                height           INTEGER,
                sha256           TEXT NOT NULL DEFAULT '',
                created_at       INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS settings (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS outbox (
                id         TEXT PRIMARY KEY,
                payload    TEXT NOT NULL,
                retries    INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            "#,
        )?;
        // Additive migrations for profiles created before E2E existed.
        ensure_column(
            &conn,
            "chats",
            "crypto_mode",
            "TEXT NOT NULL DEFAULT 'legacy'",
        )?;
        ensure_column(&conn, "chats", "crypto_commit_hash", "TEXT")?;
        ensure_column(&conn, "chats", "crypto_cutover", "INTEGER")?;
        conn.execute_batch(include_str!("engine/ratchet/schema.sql"))?;
        ensure_column(&conn, "messages", "e2e_envelope", "TEXT")?;
        ensure_column(&conn, "messages", "encrypted", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "messages", "decrypt_error", "TEXT")?;
        // Stage 4: group chats (older profiles are all direct chats).
        ensure_column(&conn, "chats", "kind", "TEXT NOT NULL DEFAULT 'direct'")?;
        // Stage 5.5: group admin role (local copy of the relay value).
        ensure_column(&conn, "chats", "role", "TEXT NOT NULL DEFAULT 'member'")?;
        // Stage 6A: replies, edits, tombstones, reactions, presence, file names.
        ensure_column(&conn, "messages", "reply_to_message_id", "TEXT")?;
        ensure_column(&conn, "messages", "edited_at", "INTEGER")?;
        ensure_column(&conn, "messages", "deleted", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "messages", "reactions", "TEXT NOT NULL DEFAULT '[]'")?;
        ensure_column(&conn, "messages", "media_name", "TEXT")?;
        ensure_column(&conn, "chats", "peer_online", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "chats", "peer_last_seen_at", "INTEGER")?;
        // Presence v2: "online" | "away" | "offline" (NULL on old rows).
        ensure_column(&conn, "chats", "peer_presence_status", "TEXT")?;
        // Stage 7.2: protected media survives LRU eviction and “clear cache”.
        ensure_column(
            &conn,
            "media_cache",
            "protected",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Older cache tables predate these columns; keep the LRU index after
        // the migrations so it can never reference a missing column.
        ensure_column(
            &conn,
            "media_cache",
            "evicted",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "media_cache",
            "last_accessed_at",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_media_lru
                 ON media_cache(evicted, last_accessed_at);
             -- `messages()` joins `media_cache` by message id to surface a
             -- locally evicted blob; without this every row scans the table.
             CREATE INDEX IF NOT EXISTS idx_media_message
                 ON media_cache(message_id, evicted);",
        )?;
        // Stage 7.3: pinning, avatars, local mute/drafts, forward attribution.
        ensure_column(&conn, "chats", "pinned_message_id", "TEXT")?;
        ensure_column(&conn, "chats", "avatar_id", "TEXT")?;
        ensure_column(&conn, "chats", "avatar_hash", "TEXT")?;
        ensure_column(&conn, "chats", "muted", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "chats", "draft", "TEXT")?;
        ensure_column(&conn, "messages", "forwarded_from", "TEXT")?;
        // Stage 8.4: a newer peer's message that this build cannot render yet.
        ensure_column(
            &conn,
            "messages",
            "requires_update",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Stage 8.1: chat description and profile bio live on the server; the
        // local copy of the description is enough to render the info panel.
        ensure_column(&conn, "chats", "description", "TEXT")?;
        // Stage 8.2: read receipts and per-device chat organization.
        ensure_column(
            &conn,
            "chats",
            "peer_read_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "chats",
            "is_pinned_chat",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "chats", "is_archived", "INTEGER NOT NULL DEFAULT 0")?;
        // Stage 8.3: local disappearing messages, blacklist mirror and sync.
        ensure_column(
            &conn,
            "chats",
            "disappear_ttl_secs",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Stage 12: news channels and post comments.
        ensure_column(&conn, "chats", "is_channel", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "chats",
            "comments_enabled",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "chats", "is_official", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "chats",
            "history_cursor",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Delete-for-everyone sync cursor: the largest `deleted_at` this profile
        // has already applied for the chat. Independent of `last_seq`, because
        // tombstones remove rows instead of adding them.
        ensure_column(
            &conn,
            "chats",
            "deleted_cursor",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Local chat-menu flags: a manual unread dot, the “Очистить историю”
        // boundary, and the “Удалить чат” hide-until-new-message flag.
        ensure_column(
            &conn,
            "chats",
            "marked_unread",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "chats",
            "cleared_before_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Stage 2B: a direct chat with a user of another node carries the peer's
        // node id and name for the compact federation badge.
        ensure_column(&conn, "chats", "peer_username", "TEXT")?;
        ensure_column(&conn, "chats", "peer_node_id", "TEXT")?;
        ensure_column(&conn, "chats", "owner_node_id", "TEXT")?;
        ensure_column(&conn, "chats", "owner_node_name", "TEXT")?;
        ensure_column(&conn, "chats", "peer_node_name", "TEXT")?;
        // Stage 2C: federated first-contact chats wait in the «Запросы» folder.
        ensure_column(
            &conn,
            "chats",
            "request_state",
            "TEXT NOT NULL DEFAULT 'none'",
        )?;
        ensure_column(&conn, "chats", "hidden", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "messages", "thread_root_id", "TEXT")?;
        ensure_column(
            &conn,
            "messages",
            "comments_count",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "messages",
            "views_count",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "messages", "album_id", "TEXT")?;
        ensure_column(&conn, "messages", "media_width", "INTEGER")?;
        ensure_column(&conn, "messages", "media_height", "INTEGER")?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_messages_thread
                 ON messages(chat_id, thread_root_id, seq);
             -- The feed is always “this chat, root posts only, newest first”.
             -- Matching the whole ORDER BY lets SQLite walk the index backwards
             -- and stop at LIMIT instead of sorting the chat in a temp B-tree.
             CREATE INDEX IF NOT EXISTS idx_messages_feed
                 ON messages(chat_id, thread_root_id, created_at DESC, seq DESC, id DESC);",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS blocked_users (
                 user_id      TEXT PRIMARY KEY,
                 username     TEXT NOT NULL DEFAULT '',
                 display_name TEXT NOT NULL DEFAULT '',
                 created_at   INTEGER NOT NULL DEFAULT 0
             );
             -- Resumable outbound media: one row per message whose chunked
             -- upload has not been acknowledged yet. The encrypted container is
             -- kept on disk, so a restart resumes without re-encrypting.
             CREATE TABLE IF NOT EXISTS pending_uploads (
                 message_id        TEXT PRIMARY KEY,
                 chat_id           TEXT NOT NULL,
                 upload_id         TEXT,
                 kind              TEXT NOT NULL,
                 mime              TEXT NOT NULL,
                 file_name         TEXT,
                 duration_ms       INTEGER,
                 width             INTEGER,
                 height            INTEGER,
                 caption           TEXT,
                 forwarded_from    TEXT,
                 thread_root_id    TEXT,
                 plaintext_sha256  TEXT NOT NULL,
                 ciphertext_sha256 TEXT NOT NULL,
                 ciphertext_blake3 TEXT NOT NULL,
                 ciphertext_size   INTEGER NOT NULL,
                 plaintext_size    INTEGER NOT NULL DEFAULT 0,
                 local_media_id    TEXT NOT NULL DEFAULT '',
                 chunk_count       INTEGER NOT NULL,
                 container_path    TEXT NOT NULL,
                 envelope_json     TEXT NOT NULL,
                 state             TEXT NOT NULL DEFAULT 'uploading',
                 attempts          INTEGER NOT NULL DEFAULT 0,
                 created_at        INTEGER NOT NULL,
                 updated_at        INTEGER NOT NULL
             );
             -- Local content-addressed chunk store (BLAKE3 of plaintext).
             -- `refcount` counts live media that still own the chunk; files with
             -- refcount 0 survive as a dedup cache until the CAS is cleared.
             CREATE TABLE IF NOT EXISTS media_chunks (
                 blake3       TEXT PRIMARY KEY,
                 size_bytes   INTEGER NOT NULL,
                 refcount     INTEGER NOT NULL DEFAULT 0,
                 created_at   INTEGER NOT NULL,
                 last_used_at INTEGER NOT NULL
             );
             -- Files the user explicitly downloaded into the OS download folder.
             -- Kept apart from `media_cache`: clearing or evicting the cache must
             -- not make an explicitly saved file look “not downloaded”.
             CREATE TABLE IF NOT EXISTS downloaded_files (
                 message_id TEXT PRIMARY KEY,
                 chat_id    TEXT NOT NULL,
                 path       TEXT NOT NULL,
                 file_name  TEXT NOT NULL,
                 size_bytes INTEGER NOT NULL DEFAULT 0,
                 mime       TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_downloaded_files_chat
                 ON downloaded_files(chat_id);",
        )?;
        // Must come after `CREATE TABLE pending_uploads`: on a fresh profile the
        // table does not exist yet, and `ALTER TABLE` on it would fail.
        ensure_column(&conn, "pending_uploads", "thread_root_id", "TEXT")?;
        ensure_column(&conn, "pending_uploads", "preview_media_id", "TEXT")?;
        ensure_column(&conn, "pending_uploads", "reply_to_message_id", "TEXT")?;
        ensure_column(&conn, "pending_uploads", "album_id", "TEXT")?;
        Ok(())
    }

    pub(crate) fn invalidate_ratchet(&self) -> ClientDbResult<()> {
        *self.ratchet.lock().unwrap_or_else(|p| p.into_inner()) = std::sync::Weak::new();
        self.ratchet_sync.notify_waiters();
        self.conn()
            .execute("UPDATE crypto_vault SET fence=''", [])?;
        Ok(())
    }

    fn require_legacy(conn: &Connection, chat: &str) -> ClientDbResult<()> {
        if conn.query_row("SELECT EXISTS(SELECT 1 FROM crypto_floor WHERE chat=?1 UNION ALL SELECT 1 FROM chats WHERE id=?1 AND crypto_mode<>'legacy')",[chat],|r|r.get::<_,bool>(0))? {
            return Err(ClientDbError::Invalid(crate::i18n::text("Чат E2EE v3: требуется защищённое соединение. BleCapsule v1, LAN и отправка v1/v2 отключены", "E2EE v3 chat requires a secure connection. BleCapsule v1, LAN, and v1/v2 sending are disabled").into()));
        }
        Ok(())
    }

    pub(crate) fn ensure_legacy(&self, chat: &str) -> ClientDbResult<()> {
        Self::require_legacy(&self.conn(), chat)
    }

    // -- settings ---------------------------------------------------------

    // Never import profile-level recovery_history: its node and owner are unknown.
    fn account_setting(key: &str) -> bool {
        matches!(
            key,
            "user_id"
                | "username"
                | "known_own_devices"
                | "identity_secret"
                | "identity_public"
                | "device_id"
                | "recovery_history"
        ) || key.starts_with("escrow_")
            || key.starts_with("cas_refs:")
    }

    fn settings_conn(&self, key: &str) -> MutexGuard<'_, Connection> {
        if Self::account_setting(key) {
            return self.conn();
        }
        self.profile.as_deref().unwrap_or(self).conn()
    }

    pub fn get_setting(&self, key: &str) -> ClientDbResult<Option<String>> {
        let conn = self.settings_conn(key);
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> ClientDbResult<()> {
        let conn = self.settings_conn(key);
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub(crate) fn set_key_pair(
        &self,
        secret: (&str, &str),
        public: (&str, &str),
        device_id: Option<&str>,
    ) -> ClientDbResult<()> {
        let mut entries = vec![(secret.0, Some(secret.1)), (public.0, Some(public.1))];
        if let Some(id) = device_id {
            entries.push(("device_id", Some(id)));
        }
        self.write_settings(&entries)
    }

    /// Each batch belongs to a single SQLite file (account or profile).
    pub(crate) fn write_settings(&self, entries: &[(&str, Option<&str>)]) -> ClientDbResult<()> {
        let Some((first, _)) = entries.first() else {
            return Ok(());
        };
        let mut conn = self.settings_conn(first);
        let tx = conn.transaction()?;
        for &(key, value) in entries {
            if Self::account_setting(first) != Self::account_setting(key) {
                return Err(ClientDbError::Invalid("mixed settings scopes".into()));
            }
            if let Some(value) = value {
                tx.execute(
                    "INSERT OR REPLACE INTO settings (key,value) VALUES (?1,?2)",
                    params![key, value],
                )?;
            } else {
                tx.execute("DELETE FROM settings WHERE key=?1", [key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> ClientDbResult<()> {
        let conn = self.settings_conn(key);
        conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        Ok(())
    }

    // -- chats ------------------------------------------------------------

    pub fn upsert_chat(&self, chat: &ChatDto) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO chats (id, kind, peer_id, title, last_message_at, unread, last_seq, role,
                    peer_online, peer_presence_status, peer_last_seen_at, pinned_message_id, avatar_id,
                    avatar_hash, description, peer_read_seq, is_channel, comments_enabled, is_official,
                    peer_node_id, peer_node_name, request_state, owner_node_id, owner_node_name, peer_username)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                peer_id = excluded.peer_id,
                peer_username = COALESCE(excluded.peer_username, chats.peer_username),
                title = excluded.title,
                role = excluded.role,
                -- A list_chats/sync snapshot can be older than a live WS event
                -- that landed while the HTTP response was in flight. When the
                -- snapshot carries an older timestamp, keep the newer state
                -- instead of resurrecting “был(а) в сети давно”.
                peer_online = CASE
                    WHEN chats.peer_last_seen_at IS NOT NULL
                         AND excluded.peer_last_seen_at IS NOT NULL
                         AND excluded.peer_last_seen_at < chats.peer_last_seen_at
                    THEN chats.peer_online
                    ELSE excluded.peer_online
                END,
                peer_presence_status = CASE
                    WHEN chats.peer_last_seen_at IS NOT NULL
                         AND excluded.peer_last_seen_at IS NOT NULL
                         AND excluded.peer_last_seen_at < chats.peer_last_seen_at
                    THEN chats.peer_presence_status
                    ELSE excluded.peer_presence_status
                END,
                peer_last_seen_at = CASE
                    WHEN chats.peer_last_seen_at IS NULL THEN excluded.peer_last_seen_at
                    WHEN excluded.peer_last_seen_at IS NULL THEN chats.peer_last_seen_at
                    ELSE MAX(chats.peer_last_seen_at, excluded.peer_last_seen_at)
                END,
                pinned_message_id = excluded.pinned_message_id,
                avatar_id = excluded.avatar_id,
                avatar_hash = excluded.avatar_hash,
                description = excluded.description,
                peer_read_seq = MAX(chats.peer_read_seq, excluded.peer_read_seq),
                is_channel = excluded.is_channel,
                comments_enabled = excluded.comments_enabled,
                is_official = excluded.is_official,
                peer_node_id = excluded.peer_node_id,
                peer_node_name = COALESCE(excluded.peer_node_name, chats.peer_node_name),
                owner_node_id = COALESCE(excluded.owner_node_id, chats.owner_node_id),
                owner_node_name = COALESCE(excluded.owner_node_name, chats.owner_node_name),
                request_state = excluded.request_state,
                -- The official channel can never be archived; heal a stale row.
                is_archived = CASE
                    WHEN excluded.is_official = 1 THEN 0
                    ELSE chats.is_archived
                END,
                last_message_at = MAX(chats.last_message_at, excluded.last_message_at)",
            params![
                chat.id,
                chat.kind.as_str(),
                chat.peer_id,
                chat.title,
                chat.last_message_at,
                chat.role.as_str(),
                if chat.peer_online { 1 } else { 0 },
                chat.peer_presence_status.map(PresenceStatus::as_str),
                chat.peer_last_seen_at,
                chat.pinned_message_id,
                chat.avatar_id,
                chat.avatar_hash,
                chat.description,
                chat.peer_read_seq,
                if chat.is_channel { 1 } else { 0 },
                if chat.comments_enabled { 1 } else { 0 },
                if chat.is_official { 1 } else { 0 },
                chat.peer_node_id,
                chat.peer_node_name,
                chat.request_state,
                chat.owner_node_id,
                chat.owner_node_name,
                chat.peer_username
            ],
        )?;
        // Refresh the preview line from the newest surviving stored message.
        // Deleted tombstones and channel comments never drive the chat order.
        conn.execute(
            "UPDATE chats SET last_message_at = COALESCE(
                (SELECT MAX(created_at) FROM messages
                  WHERE chat_id = ?1 AND deleted = 0 AND thread_root_id IS NULL),
                last_message_at)
             WHERE id = ?1",
            params![chat.id],
        )?;
        Ok(())
    }

    pub fn list_chats(&self) -> ClientDbResult<Vec<ChatView>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, c.peer_id, c.last_message_at, c.unread, c.last_seq, c.kind,
                    c.role, c.peer_online, c.peer_last_seen_at,
                    (SELECT CASE
                        WHEN m.status = 'failed' THEN ?1
                        WHEN m.decrypt_error IS NOT NULL THEN ?2
                        WHEN m.kind = 'call' THEN ?3
                        WHEN m.body IS NOT NULL AND m.body <> '' THEN m.body
                        WHEN m.media_id IS NOT NULL AND m.encrypted = 1 THEN ?4
                        WHEN m.media_id IS NOT NULL THEN ?5
                        WHEN m.encrypted = 1 THEN ?6
                        ELSE '' END
                     FROM messages m
                     WHERE m.chat_id = c.id AND m.deleted = 0
                       AND m.thread_root_id IS NULL
                     ORDER BY m.created_at DESC, m.seq DESC LIMIT 1),
                    c.pinned_message_id, c.avatar_id, c.avatar_hash, c.muted, c.draft,
                    c.description, c.peer_read_seq, c.is_pinned_chat, c.is_archived,
                    c.disappear_ttl_secs, c.is_channel, c.comments_enabled, c.is_official,
                    c.marked_unread, c.cleared_before_seq, c.peer_presence_status,
                    (SELECT m.sender_id FROM messages m
                     WHERE m.chat_id = c.id AND m.deleted = 0
                       AND m.thread_root_id IS NULL
                     ORDER BY m.created_at DESC, m.seq DESC LIMIT 1),
                    c.peer_node_id, c.peer_node_name, c.request_state,
                    c.owner_node_id, c.owner_node_name, c.peer_username
             FROM chats c
             -- A DM deleted from this device stays hidden until it gets a message.
             WHERE c.hidden = 0
             -- Official channel → “Избранное” → user pins → newest activity.
             ORDER BY CASE
                 WHEN c.is_official = 1 THEN 0
                 WHEN c.kind = 'saved' THEN 1
                 WHEN c.is_pinned_chat = 1 THEN 2
                 ELSE 3
             END ASC, c.last_message_at DESC, c.title ASC",
        )?;
        let rows = stmt
            .query_map(
                params![
                    crate::i18n::text("Не отправлено", "Not sent"),
                    crate::i18n::text("⚠ не расшифровано", "⚠ Could not decrypt"),
                    crate::i18n::text("📞 Звонок", "📞 Call"),
                    crate::i18n::text("🔒 медиа", "🔒 Media"),
                    crate::i18n::text("медиа", "Media"),
                    crate::i18n::text("🔒 сообщение", "🔒 Message"),
                ],
                |r| {
                    Ok(ChatView {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        peer_id: r.get(2)?,
                        last_message_at: r.get(3)?,
                        unread: r.get(4)?,
                        last_seq: r.get(5)?,
                        kind: r.get(6)?,
                        role: ChatMemberRole::from_str_opt(&r.get::<_, String>(7)?)
                            .unwrap_or_default(),
                        peer_online: r.get::<_, i64>(8)? != 0,
                        peer_presence_status: r
                            .get::<_, Option<String>>(26)?
                            .as_deref()
                            .and_then(PresenceStatus::parse),
                        peer_last_seen_at: r.get(9)?,
                        last_message: r.get(10)?,
                        pinned_message_id: r.get(11)?,
                        avatar_id: r.get(12)?,
                        avatar_hash: r.get(13)?,
                        muted: r.get::<_, i64>(14)? != 0,
                        draft: r.get(15)?,
                        description: r.get(16)?,
                        peer_read_seq: r.get(17)?,
                        is_pinned_chat: r.get::<_, i64>(18)? != 0,
                        is_archived: r.get::<_, i64>(19)? != 0,
                        disappear_ttl_secs: r.get(20)?,
                        is_channel: r.get::<_, i64>(21)? != 0,
                        comments_enabled: r.get::<_, i64>(22)? != 0,
                        is_official: r.get::<_, i64>(23)? != 0,
                        marked_unread: r.get::<_, i64>(24)? != 0,
                        cleared_before_seq: r.get(25)?,
                        last_message_sender_id: r.get(27)?,
                        peer_node_id: r.get(28)?,
                        peer_node_name: r.get(29)?,
                        request_state: r.get(30)?,
                        owner_node_id: r.get(31)?,
                        owner_node_name: r.get(32)?,
                        peer_username: r.get(33)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn chat(&self, chat_id: &str) -> ClientDbResult<Option<ChatView>> {
        Ok(self.list_chats()?.into_iter().find(|c| c.id == chat_id))
    }

    /// Reset the badge shown in the chat list when the user opens the chat.
    /// Opening also drops a manual “непрочитанное” mark and unhides a chat that
    /// was deleted locally (a notification tap or a fresh message brings back).
    pub fn mark_read(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET unread = 0, marked_unread = 0, hidden = 0 WHERE id = ?1",
            params![chat_id],
        )?;
        Ok(())
    }

    /// Manual unread dot: no counter, just a blue mark until the chat is opened.
    pub fn set_chat_marked_unread(&self, chat_id: &str, unread: bool) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET unread = 0, marked_unread = ?2 WHERE id = ?1",
            params![chat_id, if unread { 1 } else { 0 }],
        )?;
        Ok(())
    }

    /// Increment the unread badge for an incoming live message. A real message
    /// replaces a manual mark and brings a locally deleted chat back.
    pub fn bump_unread(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET unread = unread + 1, marked_unread = 0, hidden = 0
             WHERE id = ?1",
            params![chat_id],
        )?;
        Ok(())
    }

    /// A tombstone removed one unread incoming message; never go below zero.
    pub fn decrement_unread(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET unread = MAX(unread - 1, 0) WHERE id = ?1",
            params![chat_id],
        )?;
        Ok(())
    }

    /// After a tombstone, rewind the chat order to the newest surviving root
    /// message and drop a pin that pointed at the removed row.
    pub fn recompute_chat_tail(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET
                 last_message_at = COALESCE(
                     (SELECT MAX(created_at) FROM messages
                       WHERE chat_id = ?1 AND deleted = 0
                         AND thread_root_id IS NULL), 0),
                 pinned_message_id = CASE
                     WHEN pinned_message_id IS NULL THEN NULL
                     WHEN EXISTS(SELECT 1 FROM messages
                                  WHERE id = chats.pinned_message_id
                                    AND chat_id = ?1 AND deleted = 0)
                     THEN pinned_message_id ELSE NULL END
              WHERE id = ?1",
            params![chat_id],
        )?;
        Ok(())
    }

    /// Largest tombstone stamp already applied for this chat.
    pub fn chat_deleted_cursor(&self, chat_id: &str) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT deleted_cursor FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    pub fn set_chat_deleted_cursor(&self, chat_id: &str, cursor: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET deleted_cursor = MAX(deleted_cursor, ?2) WHERE id = ?1",
            params![chat_id, cursor],
        )?;
        Ok(())
    }

    pub fn set_chat_presence(
        &self,
        peer_id: &str,
        online: bool,
        last_seen_at: i64,
        status: Option<PresenceStatus>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        // Events are stamped by the relay, so an older one must never undo a
        // newer state (connect snapshot vs. a broadcast that crossed it).
        conn.execute(
            "UPDATE chats SET
                peer_online = CASE
                    WHEN peer_last_seen_at IS NOT NULL AND peer_last_seen_at > ?3
                    THEN peer_online
                    ELSE ?2
                END,
                peer_presence_status = CASE
                    WHEN peer_last_seen_at IS NOT NULL AND peer_last_seen_at > ?3
                    THEN peer_presence_status
                    ELSE ?4
                END,
                peer_last_seen_at = MAX(COALESCE(peer_last_seen_at, 0), ?3)
             WHERE peer_id = ?1",
            params![
                peer_id,
                if online { 1 } else { 0 },
                last_seen_at,
                status.map(PresenceStatus::as_str)
            ],
        )?;
        Ok(())
    }

    /// A typing frame proves the peer has a live socket right now. It carries
    /// no server timestamp, so only the flag is raised — never the clock.
    pub fn mark_chat_peer_online(&self, peer_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET peer_online = 1, peer_presence_status = 'online' WHERE peer_id = ?1",
            params![peer_id],
        )?;
        Ok(())
    }

    /// A fresh incoming message bumps `last_seen_at` without asserting online:
    /// the sender may have written over HTTP while its socket was down.
    pub fn touch_chat_presence(&self, peer_id: &str, last_seen_at: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET peer_last_seen_at =
                MAX(COALESCE(peer_last_seen_at, 0), ?2)
             WHERE peer_id = ?1",
            params![peer_id, last_seen_at],
        )?;
        Ok(())
    }

    pub fn delete_chat(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM messages WHERE chat_id = ?1", params![chat_id])?;
        conn.execute(
            "DELETE FROM downloaded_files WHERE chat_id = ?1",
            params![chat_id],
        )?;
        conn.execute("DELETE FROM chats WHERE id = ?1", params![chat_id])?;
        drop(conn);
        self.search.delete_chat(chat_id);
        Ok(())
    }

    // -- messages ---------------------------------------------------------

    fn deleted_for_me(conn: &Connection, id: &str) -> ClientDbResult<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM deleted_for_me WHERE message_id = ?1)",
            params![id],
            |row| row.get(0),
        )?)
    }

    /// False when a local deletion suppresses a replay from the relay.
    pub fn upsert_message(
        &self,
        msg: &MessageDto,
        my_user_id: &str,
        decrypted_body: Option<&str>,
        decrypt_error: Option<&str>,
        requires_update: bool,
    ) -> ClientDbResult<bool> {
        self.upsert_message_with_payload(
            msg,
            my_user_id,
            decrypted_body,
            decrypt_error,
            requires_update,
            None,
        )
    }

    pub(crate) fn upsert_message_with_payload(
        &self,
        msg: &MessageDto,
        my_user_id: &str,
        decrypted_body: Option<&str>,
        decrypt_error: Option<&str>,
        requires_update: bool,
        payload: Option<&messeger_crypto::MessagePayload>,
    ) -> ClientDbResult<bool> {
        let media = msg.media.clone();
        let visual = media.as_ref().filter(|m| {
            matches!(
                m.kind,
                messeger_shared::MediaKind::Photo | messeger_shared::MediaKind::Video
            )
        });
        let album_id = visual
            .and(payload)
            .and_then(|p| p.album_id.as_deref())
            .filter(|id| messeger_crypto::valid_album_id(id));
        let width = visual
            .and_then(|m| m.width)
            .filter(|v| *v > 0)
            .or_else(|| payload.and_then(|p| p.preview_width));
        let height = visual
            .and_then(|m| m.height)
            .filter(|v| *v > 0)
            .or_else(|| payload.and_then(|p| p.preview_height));
        let encrypted = msg.e2e.is_some();
        let envelope = msg.e2e.as_ref().and_then(|e| serde_json::to_string(e).ok());
        let body = decrypted_body
            .map(|s| s.to_string())
            .or_else(|| msg.body.clone());
        // For E2E media the relay only knows ciphertext metadata (`octet-stream`,
        // ciphertext length). Keep the plaintext MIME/size that decryption put
        // in the row; otherwise a later history sync would overwrite them.
        let (media_mime, media_size) = match (&media, encrypted) {
            (Some(m), false) => (Some(m.mime.clone()), Some(m.size_bytes)),
            _ => (None, None),
        };
        let conn = self.conn();
        if Self::deleted_for_me(&conn, &msg.id)? {
            return Ok(false);
        }
        let reactions = serde_json::to_string(&msg.reactions).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, kind, body, media_id, media_kind, media_mime,
                 media_size, media_duration_ms, created_at, seq, status, media_state,
                 e2e_envelope, encrypted, decrypt_error, reply_to_message_id, edited_at,
                 deleted, reactions, requires_update, thread_root_id, comments_count, views_count,
                 album_id, media_width, media_height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'sent', ?13, ?14,
                     ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)
             ON CONFLICT(id) DO UPDATE SET
                album_id = COALESCE(excluded.album_id, messages.album_id),
                media_width = COALESCE(excluded.media_width, messages.media_width),
                media_height = COALESCE(excluded.media_height, messages.media_height),
                body = COALESCE(excluded.body, messages.body),
                media_id = COALESCE(excluded.media_id, messages.media_id),
                media_kind = COALESCE(excluded.media_kind, messages.media_kind),
                media_mime = COALESCE(excluded.media_mime, messages.media_mime),
                media_size = COALESCE(excluded.media_size, messages.media_size),
                media_duration_ms = COALESCE(excluded.media_duration_ms, messages.media_duration_ms),
                e2e_envelope = COALESCE(excluded.e2e_envelope, messages.e2e_envelope),
                encrypted = MAX(messages.encrypted, excluded.encrypted),
                decrypt_error = CASE
                    WHEN excluded.body IS NULL AND messages.body IS NOT NULL THEN NULL
                    ELSE excluded.decrypt_error
                END,
                reply_to_message_id = COALESCE(excluded.reply_to_message_id, messages.reply_to_message_id),
                edited_at = COALESCE(excluded.edited_at, messages.edited_at),
                deleted = MAX(messages.deleted, excluded.deleted),
                reactions = CASE WHEN excluded.reactions <> '[]' THEN excluded.reactions
                                 ELSE messages.reactions END,
                requires_update = MAX(messages.requires_update, excluded.requires_update),
                thread_root_id = COALESCE(excluded.thread_root_id, messages.thread_root_id),
                comments_count = CASE
                    WHEN excluded.thread_root_id IS NULL THEN excluded.comments_count
                    ELSE messages.comments_count END,
                views_count = MAX(messages.views_count, excluded.views_count),
                seq = CASE WHEN messages.status IN ('sending', 'failed', 'ble_pending') THEN excluded.seq
                           ELSE MAX(messages.seq, excluded.seq) END,
                status = CASE WHEN messages.status IN ('sending', 'failed', 'ble_pending') THEN 'sent'
                              ELSE messages.status END",
            params![
                msg.id,
                msg.chat_id,
                msg.sender_id,
                msg.kind.as_str(),
                body,
                media.as_ref().map(|m| m.media_id.clone()),
                media.as_ref().map(|m| m.kind.as_str().to_string()),
                media_mime,
                media_size,
                media.as_ref().and_then(|m| m.duration_ms),
                msg.created_at,
                msg.seq,
                if msg.sender_id == my_user_id { "none" } else { "pending" },
                envelope,
                if encrypted { 1 } else { 0 },
                decrypt_error,
                msg.reply_to_message_id,
                msg.edited_at,
                if msg.deleted { 1 } else { 0 },
                reactions,
                if requires_update { 1 } else { 0 },
                msg.thread_root_id,
                msg.comments_count,
                msg.views_count,
                album_id,
                width,
                height,
            ],
        )?;
        conn.execute(
            "UPDATE chats SET last_message_at = MAX(last_message_at, ?1),
                 marked_unread = 0, hidden = 0
             WHERE id = ?2 AND ?3 IS NULL",
            params![msg.created_at, msg.chat_id, msg.thread_root_id],
        )?;
        drop(conn);
        self.sync_search_row(&msg.id);
        Ok(true)
    }

    /// Replace the display metadata of a media message after decrypting the
    /// real MIME type/size/duration out of the E2E payload.
    pub fn set_message_media_meta(
        &self,
        id: &str,
        mime: &str,
        size_bytes: i64,
        duration_ms: Option<i64>,
        file_name: Option<&str>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET media_mime = ?2, media_size = ?3,
                media_duration_ms = COALESCE(?4, media_duration_ms),
                media_name = COALESCE(?5, media_name) WHERE id = ?1",
            params![id, mime, size_bytes, duration_ms, file_name],
        )?;
        drop(conn);
        self.sync_search_row(id);
        Ok(())
    }

    /// Insert a locally-created media message before the server answers.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_local_media_message(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        media_id: &str,
        media_kind: &str,
        mime: &str,
        size_bytes: i64,
        duration_ms: Option<i64>,
        created_at: i64,
        file_name: Option<&str>,
        caption: Option<&str>,
    ) -> ClientDbResult<()> {
        self.insert_local_media_message_thread(
            id,
            chat_id,
            sender_id,
            media_id,
            media_kind,
            mime,
            size_bytes,
            duration_ms,
            created_at,
            file_name,
            caption,
            None,
            None,
            None,
            None,
            None,
        )
    }

    /// Same as `insert_local_media_message`, but may attach the row to a channel
    /// post as a comment.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_local_media_message_thread(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        media_id: &str,
        media_kind: &str,
        mime: &str,
        size_bytes: i64,
        duration_ms: Option<i64>,
        created_at: i64,
        file_name: Option<&str>,
        caption: Option<&str>,
        thread_root_id: Option<&str>,
        album_id: Option<&str>,
        reply_to_message_id: Option<&str>,
        width: Option<i64>,
        height: Option<i64>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, kind, body, media_id, media_kind, media_mime,
                 media_size, media_duration_ms, created_at, seq, status, media_state, encrypted,
                  media_name, thread_root_id, album_id, reply_to_message_id, media_width, media_height)
             VALUES (?1, ?2, ?3, 'media', ?11, ?4, ?5, ?6, ?7, ?8, ?9, 0, 'sending', 'local', 1,
                      ?10, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(id) DO UPDATE SET media_state = 'local', status = 'sending',
                  body = COALESCE(excluded.body, messages.body),
                  media_name = COALESCE(excluded.media_name, messages.media_name),
                  album_id = COALESCE(excluded.album_id, messages.album_id),
                  reply_to_message_id = COALESCE(excluded.reply_to_message_id, messages.reply_to_message_id),
                  media_width = COALESCE(excluded.media_width, messages.media_width),
                  media_height = COALESCE(excluded.media_height, messages.media_height)",
            params![
                id,
                chat_id,
                sender_id,
                media_id,
                media_kind,
                mime,
                size_bytes,
                duration_ms,
                created_at,
                file_name,
                caption,
                thread_root_id,
                album_id,
                reply_to_message_id,
                width,
                height,
            ],
        )?;
        conn.execute(
            "UPDATE chats SET last_message_at = MAX(last_message_at, ?1)
             WHERE id = ?2 AND ?3 IS NULL",
            params![created_at, chat_id, thread_root_id],
        )?;
        drop(conn);
        self.sync_search_row(id);
        Ok(())
    }

    pub fn insert_local_text_message(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        body: &str,
        created_at: i64,
        reply_to_message_id: Option<&str>,
    ) -> ClientDbResult<()> {
        self.insert_local_text_message_kind(
            id,
            chat_id,
            sender_id,
            body,
            created_at,
            reply_to_message_id,
            MessageKind::Text,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_local_text_message_kind(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        body: &str,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        kind: MessageKind,
        forwarded_from: Option<&str>,
    ) -> ClientDbResult<()> {
        self.insert_local_text_message_full(
            id,
            chat_id,
            sender_id,
            body,
            created_at,
            reply_to_message_id,
            kind,
            forwarded_from,
            None,
            true,
        )
    }

    /// Insert a locally-created text row, optionally attached to a channel post
    /// (`thread_root_id`) and optionally in the public (non-E2E) format used by
    /// the official channel.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_local_text_message_full(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        body: &str,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        kind: MessageKind,
        forwarded_from: Option<&str>,
        thread_root_id: Option<&str>,
        encrypted: bool,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, kind, body, created_at, seq, status, media_state,
                 encrypted, reply_to_message_id, forwarded_from, thread_root_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                    (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE chat_id = ?2),
                    'sending', 'none', ?9, ?7, ?8, ?10)
             ON CONFLICT(id) DO NOTHING",
            params![
                id,
                chat_id,
                sender_id,
                kind.as_str(),
                body,
                created_at,
                reply_to_message_id,
                forwarded_from,
                if encrypted { 1 } else { 0 },
                thread_root_id,
            ],
        )?;
        conn.execute(
            "UPDATE chats SET last_message_at = MAX(last_message_at, ?1)
             WHERE id = ?2 AND ?3 IS NULL",
            params![created_at, chat_id, thread_root_id],
        )?;
        drop(conn);
        self.sync_search_row(id);
        Ok(())
    }

    /// LAN rows have no primary sequence yet. The provisional status excludes
    /// them from last_seq and lets primary upsert replace their sequence.
    pub fn stage_lan_text(
        &self,
        req: &messeger_shared::SendTextRequest,
        sender: &str,
        body: &str,
        outgoing_root: Option<&str>,
    ) -> ClientDbResult<bool> {
        let invalid = || {
            ClientDbError::Invalid(
                crate::i18n::text("Некорректный конверт LAN", "Invalid LAN envelope").into(),
            )
        };
        let id = req.client_id.as_deref().ok_or_else(invalid)?;
        if uuid::Uuid::parse_str(id).is_err()
            || !req.body.is_empty()
            || req.envelope.is_none()
            || req.kind != Some(messeger_shared::MessageKind::Text)
            || req.thread_root_id.is_some()
        {
            return Err(invalid());
        }
        self.stage_offline(
            id,
            &req.chat_id,
            sender,
            body,
            req.reply_to_message_id.as_deref(),
            outgoing_root.map(|r| (r, req)),
            "sending",
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stage_offline(
        &self,
        id: &str,
        chat: &str,
        sender: &str,
        body: &str,
        reply: Option<&str>,
        outgoing: Option<(&str, &messeger_shared::SendTextRequest)>,
        status: &str,
    ) -> ClientDbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::require_legacy(&tx, chat)?;
        if Self::deleted_for_me(&tx, id)? || tx.execute(
            "INSERT OR IGNORE INTO messages
             (id,chat_id,sender_id,kind,body,created_at,seq,status,media_state,encrypted,reply_to_message_id)
             VALUES(?1,?2,?3,'text',?4,?5,(SELECT COALESCE(MAX(seq),0)+1 FROM messages WHERE chat_id=?2),
                    ?7,'none',1,?6)",
            params![id, chat, sender, body, messeger_shared::now_ms(), reply,status],
        )? == 0 {
            return Ok(false);
        }
        if let Some((root, req)) = outgoing {
            let raw = serde_json::to_string(req).map_err(|_| {
                ClientDbError::Invalid(
                    crate::i18n::text("Ошибка сериализации E2EE", "E2EE serialization failed")
                        .into(),
                )
            })?;
            tx.execute(
                "INSERT INTO lan_outbox(message_id,root,request) VALUES(?,?,?)",
                params![id, root, raw],
            )?;
        }
        tx.execute(
            "UPDATE chats SET last_message_at=MAX(last_message_at,?) WHERE id=?",
            params![messeger_shared::now_ms(), chat],
        )?;
        tx.commit()?;
        drop(conn);
        self.sync_search_row(id);
        Ok(true)
    }

    pub fn set_message_forwarded_from(
        &self,
        id: &str,
        forwarded_from: Option<&str>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET forwarded_from = ?2 WHERE id = ?1",
            params![id, forwarded_from],
        )?;
        Ok(())
    }

    // -- pinning / mute / drafts (local state) -----------------------------

    pub fn set_pinned_message(
        &self,
        chat_id: &str,
        message_id: Option<&str>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET pinned_message_id = ?2 WHERE id = ?1",
            params![chat_id, message_id],
        )?;
        Ok(())
    }

    pub fn set_chat_muted(&self, chat_id: &str, muted: bool) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET muted = ?2 WHERE id = ?1",
            params![chat_id, if muted { 1 } else { 0 }],
        )?;
        Ok(())
    }

    /// Store the avatar pointer returned by the relay. The bytes stay on the
    /// server; the client only keeps the content-addressed `(id, hash)` pair.
    /// Stage 4A: a verified `ContactMigrated` moved a direct peer to a new home
    /// node. Keep the local chat id and history, only refresh the badge and the
    /// display title when it still looked like the old handle.
    pub fn apply_contact_migrated(
        &self,
        chat_id: &str,
        new_node_id: &str,
        new_node_name: &str,
        new_title: &str,
        old_handle: &str,
        old_username: &str,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats
                SET peer_node_id = ?2,
                    peer_username = ?4,
                    peer_node_name = CASE WHEN ?3 <> '' THEN ?3 ELSE peer_node_name END,
                    title = CASE
                        WHEN title = ?5 OR title = ?6 OR title = '' THEN ?4
                        ELSE title
                    END
              WHERE id = ?1 AND kind = 'direct'",
            params![
                chat_id,
                new_node_id,
                new_node_name,
                new_title,
                old_handle,
                old_username
            ],
        )?;
        Ok(())
    }

    pub fn set_chat_avatar(
        &self,
        chat_id: &str,
        avatar_id: Option<&str>,
        avatar_hash: Option<&str>,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET avatar_id = ?2, avatar_hash = ?3 WHERE id = ?1",
            params![chat_id, avatar_id, avatar_hash],
        )?;
        Ok(())
    }

    pub fn set_chat_draft(&self, chat_id: &str, draft: Option<&str>) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET draft = ?2 WHERE id = ?1",
            params![chat_id, draft],
        )?;
        Ok(())
    }

    /// Local sort key: pinned chats stay above the rest of the list.
    /// The official channel is ranked by `is_official`, so pinning is a no-op.
    pub fn set_chat_pinned_chat(&self, chat_id: &str, pinned: bool) -> ClientDbResult<()> {
        let conn = self.conn();
        if Self::chat_is_official(&conn, chat_id)? {
            return Ok(());
        }
        conn.execute(
            "UPDATE chats SET is_pinned_chat = ?2 WHERE id = ?1",
            params![chat_id, if pinned { 1 } else { 0 }],
        )?;
        Ok(())
    }

    /// Archive is local-only, but the official channel must never disappear.
    pub fn set_chat_archived(&self, chat_id: &str, archived: bool) -> ClientDbResult<()> {
        let conn = self.conn();
        if archived && Self::chat_is_official(&conn, chat_id)? {
            return Err(ClientDbError::Invalid(
                crate::i18n::text(
                    "официальный канал нельзя отправить в архив",
                    "Official channels cannot be archived",
                )
                .into(),
            ));
        }
        conn.execute(
            "UPDATE chats SET is_archived = ?2 WHERE id = ?1",
            params![chat_id, if archived { 1 } else { 0 }],
        )?;
        Ok(())
    }

    /// Remove every local row of a chat but keep the chat itself, so the peer
    /// and the chat settings survive. `cleared_before_seq` advances past the
    /// newest seen sequence: catch-up asks the relay for `after_seq` >= boundary
    /// and the cleared history cannot be fetched back. Returns the effective
    /// boundary so the caller can mirror it to this account's other devices.
    pub fn clear_chat_history(&self, chat_id: &str) -> ClientDbResult<i64> {
        let conn = self.conn();
        let newest: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM messages
             WHERE chat_id = ?1 AND status NOT IN ('sending', 'failed', 'ble_pending')",
            params![chat_id],
            |r| r.get(0),
        )?;
        let current: i64 = conn.query_row(
            "SELECT COALESCE(cleared_before_seq, 0) FROM chats WHERE id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?;
        let boundary = newest.max(current);
        conn.execute("DELETE FROM messages WHERE chat_id = ?1", params![chat_id])?;
        conn.execute(
            "DELETE FROM downloaded_files WHERE chat_id = ?1",
            params![chat_id],
        )?;
        conn.execute(
            "DELETE FROM pending_uploads WHERE chat_id = ?1",
            params![chat_id],
        )?;
        conn.execute(
            "UPDATE chats SET
                 unread = 0,
                 marked_unread = 0,
                 last_message_at = 0,
                 pinned_message_id = NULL,
                 cleared_before_seq = MAX(cleared_before_seq, ?2),
                 last_seq = MAX(last_seq, ?2)
              WHERE id = ?1",
            params![chat_id, boundary],
        )?;
        drop(conn);
        self.search.delete_chat(chat_id);
        Ok(boundary)
    }

    /// Apply another device's higher “Очистить историю” boundary monotonically.
    /// Deletes only rows with `seq <= boundary` (newer history survives), drops
    /// their downloaded/upload bookkeeping and search documents, and returns the
    /// removed message ids so the caller can purge cached media.
    pub fn clear_chat_history_until(
        &self,
        chat_id: &str,
        boundary: i64,
    ) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let current: i64 = conn.query_row(
            "SELECT COALESCE(cleared_before_seq, 0) FROM chats WHERE id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?;
        let target = current.max(boundary.max(0));
        if target <= current {
            return Ok(Vec::new());
        }
        let ids = {
            let mut stmt = conn.prepare(
                "SELECT id FROM messages
                 WHERE chat_id = ?1 AND seq > 0 AND seq <= ?2",
            )?;
            let rows = stmt
                .query_map(params![chat_id, target], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        conn.execute(
            "DELETE FROM messages WHERE chat_id = ?1 AND seq > 0 AND seq <= ?2",
            params![chat_id, target],
        )?;
        for id in &ids {
            conn.execute(
                "DELETE FROM downloaded_files WHERE message_id = ?1",
                params![id],
            )?;
            conn.execute(
                "DELETE FROM pending_uploads WHERE message_id = ?1",
                params![id],
            )?;
        }
        conn.execute(
            "UPDATE chats SET
                 unread = 0,
                 marked_unread = 0,
                 cleared_before_seq = MAX(cleared_before_seq, ?2),
                 last_seq = MAX(last_seq, ?2),
                 last_message_at = COALESCE(
                     (SELECT MAX(created_at) FROM messages
                       WHERE chat_id = ?1 AND deleted = 0 AND thread_root_id IS NULL),
                     0)
              WHERE id = ?1",
            params![chat_id, target],
        )?;
        // Drop a pin that pointed at a row inside the cleared window.
        conn.execute(
            "UPDATE chats SET pinned_message_id = NULL
              WHERE id = ?1
                AND pinned_message_id IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM messages WHERE id = chats.pinned_message_id)",
            params![chat_id],
        )?;
        drop(conn);
        for id in &ids {
            self.search.delete(id);
        }
        Ok(ids)
    }

    /// Local “Удалить чат”: history is gone and the chat disappears from
    /// `list_chats` until a new message arrives or the user opens it again.
    pub fn hide_chat(&self, chat_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET hidden = 1 WHERE id = ?1",
            params![chat_id],
        )?;
        Ok(())
    }

    /// Shared guard for the two local list flags; unknown ids read as non-official.
    fn chat_is_official(conn: &Connection, chat_id: &str) -> ClientDbResult<bool> {
        let official = conn
            .query_row(
                "SELECT is_official FROM chats WHERE id = ?1",
                params![chat_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(official != 0)
    }

    /// Advance the peer-read watermark monotonically (`✓✓` never regresses).
    pub fn set_peer_read_seq(&self, chat_id: &str, seq: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET peer_read_seq = MAX(peer_read_seq, ?2) WHERE id = ?1",
            params![chat_id, seq],
        )?;
        Ok(())
    }

    pub fn set_message_status(&self, id: &str, status: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        Ok(())
    }

    pub fn set_message_media_id(&self, id: &str, media_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET media_id = ?2 WHERE id = ?1",
            params![id, media_id],
        )?;
        Ok(())
    }

    pub fn set_media_state_for_message(&self, id: &str, state: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET media_state = ?2 WHERE id = ?1",
            params![id, state],
        )?;
        Ok(())
    }

    /// The newest `limit` messages of a chat, oldest first.
    ///
    /// The window is taken from the tail (`DESC`) on purpose: ordering `ASC` with
    /// `LIMIT` returned the *oldest* rows, so once a chat held more messages than
    /// the UI window (500) every freshly sent message fell outside the result and
    /// the outgoing bubble vanished while the peer still received it. The rows are
    /// reversed only after the query so the feed keeps its chronological order.
    pub fn messages(&self, chat_id: &str, limit: i64) -> ClientDbResult<Vec<MessageView>> {
        let _ = self.purge_expired_messages(chat_id);
        let limit = limit.max(1);
        let conn = self.conn();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE m.chat_id = ?1 AND m.thread_root_id IS NULL AND m.deleted = 0
             ORDER BY m.created_at DESC, m.seq DESC, m.id DESC
             LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(params![chat_id, limit], map_message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// One page of feed history older than `before_message_id`, oldest first.
    ///
    /// The anchor is the first bubble of the current window, so the page
    /// continues exactly where the feed starts. `(created_at, seq, id)` is the
    /// total order used by [`Self::messages`]; an anchor that disappeared
    /// (deleted for everyone) yields nothing and the caller stops paging.
    pub fn older_messages(
        &self,
        chat_id: &str,
        before_message_id: &str,
        limit: i64,
    ) -> ClientDbResult<Vec<MessageView>> {
        let _ = self.purge_expired_messages(chat_id);
        let limit = limit.max(1);
        let conn = self.conn();
        let anchor = "(SELECT t.created_at, t.seq, t.id FROM messages t
                      WHERE t.id = ?2 AND t.chat_id = ?1)";
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE m.chat_id = ?1 AND m.thread_root_id IS NULL AND m.deleted = 0
               AND (m.created_at, m.seq, m.id) < {anchor}
             ORDER BY m.created_at DESC, m.seq DESC, m.id DESC
             LIMIT ?3"
        );
        let mut rows = conn
            .prepare(&sql)?
            .query_map(params![chat_id, before_message_id, limit], map_message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// The feed window around one target message (`before` older rows, `after`
    /// newer ones). Used by “jump to message” when the target is older than the
    /// newest-500 window returned by [`Self::messages`]. The row comparison uses
    /// the same `(created_at, seq, id)` order as the feed so equal timestamps
    /// keep a stable position. Empty when the target row no longer exists.
    pub fn messages_around(
        &self,
        chat_id: &str,
        message_id: &str,
        before: i64,
        after: i64,
    ) -> ClientDbResult<Vec<MessageView>> {
        let _ = self.purge_expired_messages(chat_id);
        let before = before.max(1);
        let after = after.max(0);
        let conn = self.conn();
        let anchor = "(SELECT t.created_at, t.seq, t.id FROM messages t
                      WHERE t.id = ?2 AND t.chat_id = ?1 AND t.deleted = 0)";
        let older_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE m.chat_id = ?1 AND m.thread_root_id IS NULL AND m.deleted = 0
               AND (m.created_at, m.seq, m.id) <= {anchor}
             ORDER BY m.created_at DESC, m.seq DESC, m.id DESC
             LIMIT ?3"
        );
        let newer_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE m.chat_id = ?1 AND m.thread_root_id IS NULL AND m.deleted = 0
               AND (m.created_at, m.seq, m.id) > {anchor}
             ORDER BY m.created_at ASC, m.seq ASC, m.id ASC
             LIMIT ?3"
        );
        let mut older = conn
            .prepare(&older_sql)?
            .query_map(params![chat_id, message_id, before], map_message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let newer = conn
            .prepare(&newer_sql)?
            .query_map(params![chat_id, message_id, after], map_message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        older.reverse();
        older.extend(newer);
        Ok(older)
    }

    /// Chat id and thread root of one stored message (deleted rows return
    /// `None`). A jump can then route a channel comment to its post.
    pub fn message_location(&self, message_id: &str) -> ClientDbResult<Option<MessageLocation>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT chat_id, thread_root_id, created_at, seq FROM messages
                 WHERE id = ?1 AND deleted = 0",
                params![message_id],
                |r| {
                    Ok(MessageLocation {
                        chat_id: r.get(0)?,
                        thread_root_id: r.get(1)?,
                        created_at: r.get(2)?,
                        seq: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Comments of one channel feed post, oldest first. `before_seq` pages
    /// further back in history (same contract as the relay comments endpoint).
    pub fn thread_messages(
        &self,
        chat_id: &str,
        root_id: &str,
        before_seq: Option<i64>,
        limit: i64,
    ) -> ClientDbResult<Vec<MessageView>> {
        let limit = limit.max(1);
        let conn = self.conn();
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE m.chat_id = ?1 AND m.thread_root_id = ?2
               AND (?3 IS NULL OR m.seq < ?3)
               AND m.deleted = 0
             ORDER BY m.created_at DESC, m.seq DESC, m.id DESC
             LIMIT ?4"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(
                params![chat_id, root_id, before_seq, limit],
                map_message_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Patch the live comment counter of one feed post (`ThreadUpdated`).
    pub fn set_comments_count(&self, message_id: &str, count: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET comments_count = ?2 WHERE id = ?1",
            params![message_id, count],
        )?;
        Ok(())
    }

    /// Patch the unique-viewer counter of one feed post after `mark_channel_views`.
    pub fn set_views_count(&self, message_id: &str, count: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET views_count = ?2 WHERE id = ?1",
            params![message_id, count],
        )?;
        Ok(())
    }

    pub fn message(&self, id: &str) -> ClientDbResult<Option<MessageView>> {
        Ok(self.messages_for_id(id)?.into_iter().next())
    }

    /// Raw E2E envelope of a stored message (used to resume a deferred media
    /// download without re-fetching history).
    pub fn message_envelope(&self, id: &str) -> ClientDbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT e2e_envelope FROM messages WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    fn messages_for_id(&self, id: &str) -> ClientDbResult<Vec<MessageView>> {
        let conn = self.conn();
        let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE m.id = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![id], map_message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Local disappearing-message TTL (0 disables). Applies to future reads.
    pub fn set_disappear_ttl(&self, chat_id: &str, ttl_secs: i64) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET disappear_ttl_secs = ?2 WHERE id = ?1",
            params![chat_id, ttl_secs.max(0)],
        )?;
        Ok(())
    }

    pub fn disappear_ttl(&self, chat_id: &str) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT disappear_ttl_secs FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Drop messages older than the chat's local TTL.
    pub fn purge_expired_messages(&self, chat_id: &str) -> ClientDbResult<usize> {
        let ttl = self.disappear_ttl(chat_id)?;
        if ttl <= 0 {
            return Ok(0);
        }
        let cutoff = messeger_shared::now_ms() - ttl * 1000;
        let conn = self.conn();
        // Collect the ids first: the search index must forget exactly the rows
        // that disappear physically, including disappearing messages.
        let expired: Vec<String> = {
            let mut stmt =
                conn.prepare("SELECT id FROM messages WHERE chat_id = ?1 AND created_at < ?2")?;
            let ids = stmt
                .query_map(params![chat_id, cutoff], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            ids
        };
        let removed = conn.execute(
            "DELETE FROM messages WHERE chat_id = ?1 AND created_at < ?2",
            params![chat_id, cutoff],
        )?;
        for id in &expired {
            conn.execute(
                "DELETE FROM downloaded_files WHERE message_id = ?1",
                params![id],
            )?;
        }
        drop(conn);
        for id in &expired {
            self.search.delete(id);
        }
        Ok(removed)
    }

    // -- local blacklist mirror --------------------------------------------

    /// Replace the local mirror of the server blacklist (ids only + names).
    pub fn set_blocked_users(
        &self,
        users: &[messeger_shared::BlockedUserDto],
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM blocked_users", [])?;
        for user in users {
            conn.execute(
                "INSERT OR REPLACE INTO blocked_users
                     (user_id, username, display_name, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    user.user_id,
                    user.username,
                    user.display_name,
                    user.created_at
                ],
            )?;
        }
        Ok(())
    }

    pub fn blocked_user_ids(&self) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT user_id FROM blocked_users")?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn is_user_blocked(&self, user_id: &str) -> ClientDbResult<bool> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocked_users WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    // -- device sync -------------------------------------------------------

    /// Insert/merge a message restored from another device, preserving the
    /// already-decrypted body and media metadata.
    pub fn insert_synced_message(&self, view: &MessageView) -> ClientDbResult<()> {
        let conn = self.conn();
        if Self::deleted_for_me(&conn, &view.id)? {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, kind, body, media_id, media_kind, media_mime,
                 media_size, media_duration_ms, created_at, seq, status, media_state,
                 encrypted, decrypt_error, reply_to_message_id, edited_at, deleted,
                  reactions, media_name, forwarded_from, requires_update, album_id, media_width, media_height)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                      ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
             ON CONFLICT(id) DO UPDATE SET
                body = COALESCE(excluded.body, messages.body),
                media_id = COALESCE(excluded.media_id, messages.media_id),
                media_kind = COALESCE(excluded.media_kind, messages.media_kind),
                media_mime = COALESCE(excluded.media_mime, messages.media_mime),
                media_size = COALESCE(excluded.media_size, messages.media_size),
                 media_duration_ms = COALESCE(excluded.media_duration_ms, messages.media_duration_ms),
                 album_id = COALESCE(excluded.album_id, messages.album_id),
                 media_width = COALESCE(excluded.media_width, messages.media_width),
                 media_height = COALESCE(excluded.media_height, messages.media_height),
                media_name = COALESCE(excluded.media_name, messages.media_name),
                forwarded_from = COALESCE(excluded.forwarded_from, messages.forwarded_from),
                decrypt_error = CASE WHEN excluded.body IS NOT NULL THEN NULL
                                     ELSE messages.decrypt_error END,
                seq = MAX(messages.seq, excluded.seq)",
            params![
                view.id,
                view.chat_id,
                view.sender_id,
                view.kind,
                view.body,
                view.media_id,
                view.media_kind,
                view.media_mime,
                view.media_size,
                view.media_duration_ms,
                view.created_at,
                view.seq,
                view.status,
                view.media_state,
                if view.encrypted { 1 } else { 0 },
                view.decrypt_error,
                view.reply_to_message_id,
                view.edited_at,
                if view.deleted { 1 } else { 0 },
                serde_json::to_string(&view.reactions).unwrap_or_else(|_| "[]".into()),
                view.media_name,
                view.forwarded_from,
                if view.requires_update { 1 } else { 0 },
                view.album_id,
                view.media_width,
                view.media_height,
            ],
        )?;
        drop(conn);
        self.sync_search_row(&view.id);
        Ok(())
    }

    /// Insert/merge a chat restored from another device without touching local
    /// organization flags (pin/archive/mute/draft/TTL).
    pub fn insert_synced_chat(&self, chat: &ChatView) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO chats
                (id, kind, peer_id, title, last_message_at, unread, last_seq, role,
                 peer_online, peer_last_seen_at, pinned_message_id, avatar_id, avatar_hash,
                 description, peer_read_seq, peer_node_id, peer_node_name, request_state,
                 owner_node_id, owner_node_name, peer_username)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                peer_id = excluded.peer_id,
                peer_username = COALESCE(excluded.peer_username, chats.peer_username),
                title = excluded.title,
                role = excluded.role,
                peer_last_seen_at = COALESCE(excluded.peer_last_seen_at, chats.peer_last_seen_at),
                pinned_message_id = excluded.pinned_message_id,
                avatar_id = excluded.avatar_id,
                avatar_hash = excluded.avatar_hash,
                description = excluded.description,
                peer_read_seq = MAX(chats.peer_read_seq, excluded.peer_read_seq),
                peer_node_id = COALESCE(excluded.peer_node_id, chats.peer_node_id),
                peer_node_name = COALESCE(excluded.peer_node_name, chats.peer_node_name),
                owner_node_id = COALESCE(excluded.owner_node_id, chats.owner_node_id),
                owner_node_name = COALESCE(excluded.owner_node_name, chats.owner_node_name),
                request_state = excluded.request_state,
                last_seq = MAX(chats.last_seq, excluded.last_seq),
                last_message_at = MAX(chats.last_message_at, excluded.last_message_at)",
            params![
                chat.id,
                chat.kind,
                chat.peer_id,
                chat.title,
                chat.last_message_at,
                chat.last_seq,
                chat.role.as_str(),
                chat.peer_last_seen_at,
                chat.pinned_message_id,
                chat.avatar_id,
                chat.avatar_hash,
                chat.description,
                chat.peer_read_seq,
                chat.peer_node_id,
                chat.peer_node_name,
                chat.request_state,
                chat.owner_node_id,
                chat.owner_node_name,
                chat.peer_username,
            ],
        )?;
        Ok(())
    }

    /// Every stored message across chats (for the sync bundle).
    pub fn all_messages(&self, limit: i64) -> ClientDbResult<Vec<MessageView>> {
        let chats = {
            let conn = self.conn();
            let mut stmt = conn.prepare("SELECT DISTINCT chat_id FROM messages")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut out = Vec::new();
        for chat_id in chats {
            out.extend(self.messages(&chat_id, limit)?);
        }
        Ok(out)
    }

    /// The newest `limit` plain-text messages across all chats, oldest first.
    /// Used by the silent device-to-device history sync.
    pub fn recent_text_messages(&self, limit: i64) -> ClientDbResult<Vec<MessageView>> {
        let mut items: Vec<MessageView> = self
            .all_messages(limit)?
            .into_iter()
            .filter(|m| m.kind == "text" && !m.deleted)
            .collect();
        items.sort_by_key(|m| m.created_at);
        if items.len() > limit as usize {
            items.drain(..items.len() - limit as usize);
        }
        Ok(items)
    }

    /// Only completed history pages and explicit clears can skip older rows.
    pub fn history_cursor(&self, chat_id: &str) -> ClientDbResult<i64> {
        Ok(self.conn().query_row(
            "SELECT COALESCE((SELECT MAX(history_cursor, cleared_before_seq)
                              FROM chats WHERE id = ?1), 0)",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    pub fn advance_history_cursor(&self, chat_id: &str, seq: i64) -> ClientDbResult<()> {
        self.conn().execute(
            "UPDATE chats SET history_cursor = MAX(history_cursor, ?2) WHERE id = ?1",
            params![chat_id, seq],
        )?;
        Ok(())
    }

    /// Highest relay sequence seen locally, used for read receipts.
    ///
    /// Local outgoing rows that never reached the relay (`sending`/`failed`)
    /// carry a provisional `MAX(seq)+1`; counting them would make the cursor
    /// jump over a peer message that the relay assigned that very number while
    /// this device was offline, and that message would never be fetched.
    pub fn last_seq(&self, chat_id: &str) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT MAX(
                 COALESCE((SELECT MAX(seq) FROM messages
                            WHERE chat_id = ?1 AND status NOT IN ('sending', 'failed', 'ble_pending')), 0),
                 COALESCE((SELECT cleared_before_seq FROM chats WHERE id = ?1), 0))
             ",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    /// Recompute the per-chat cursor from the stored rows.
    ///
    /// The 0.1.6 history window only *read* the wrong slice, so no message was
    /// ever lost; the cursor column, however, could drift because optimistic
    /// outgoing rows carry a provisional `MAX(seq)+1`. Recomputing `chats.last_seq`
    /// on startup heals such profiles in place (nothing is deleted or rewritten)
    /// and keeps read receipts/cursors consistent. Returns the chats that changed.
    pub fn repair_history_state(&self) -> ClientDbResult<usize> {
        let conn = self.conn();
        // A cleared chat keeps its boundary: recomputing from the (now empty)
        // rows alone would reset the cursor and let catch-up resurrect history.
        let updated = conn.execute(
            "UPDATE chats SET last_seq = MAX(
                 cleared_before_seq,
                 (SELECT COALESCE(MAX(seq), 0) FROM messages
                   WHERE messages.chat_id = chats.id
                     AND status NOT IN ('sending', 'failed', 'ble_pending'))
             )
             WHERE last_seq <> MAX(
                 cleared_before_seq,
                 (SELECT COALESCE(MAX(seq), 0) FROM messages
                   WHERE messages.chat_id = chats.id
                     AND status NOT IN ('sending', 'failed', 'ble_pending'))
             )",
            [],
        )?;
        Ok(updated)
    }

    /// Chats that still hold E2E messages this device could not decrypt.
    pub fn chats_with_decrypt_errors(&self) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT chat_id FROM messages
             WHERE decrypt_error IS NOT NULL AND body IS NULL AND deleted = 0",
        )?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Media messages that carry a relay id but have no live local file.
    pub fn messages_missing_media(&self, chat_id: &str) -> ClientDbResult<Vec<MessageView>> {
        Ok(self
            .messages(chat_id, 1000)?
            .into_iter()
            .filter(|m| m.media_id.is_some() && m.media_state != "local")
            .collect())
    }

    /// The five buckets shown by the chat info panel.
    pub fn list_chat_media(
        &self,
        chat_id: &str,
        category: &str,
    ) -> ClientDbResult<Vec<MessageView>> {
        let mut items: Vec<MessageView> = self
            .messages(chat_id, 100_000)?
            .into_iter()
            .filter(|m| {
                m.kind == "media"
                    && !m.deleted
                    && m.media_id.is_some()
                    && media_category(m.media_kind.as_deref()) == Some(category)
            })
            .collect();
        items.reverse();
        Ok(items)
    }

    /// Counts per bucket for the tab badges.
    pub fn chat_media_counts(&self, chat_id: &str) -> ClientDbResult<Vec<MediaCategoryCount>> {
        let items = self.messages(chat_id, 100_000)?;
        let mut counts: Vec<MediaCategoryCount> = MEDIA_CATEGORIES
            .iter()
            .map(|c| MediaCategoryCount {
                category: (*c).to_string(),
                count: 0,
            })
            .collect();
        for m in items {
            if m.kind != "media" || m.deleted || m.media_id.is_none() {
                continue;
            }
            let Some(cat) = media_category(m.media_kind.as_deref()) else {
                continue;
            };
            if let Some(row) = counts.iter_mut().find(|r| r.category == cat) {
                row.count += 1;
            }
        }
        Ok(counts)
    }

    /// Replace the aggregated reaction pills of one message.
    pub fn set_reactions(&self, message_id: &str, reactions: &[ReactionDto]) -> ClientDbResult<()> {
        let json = serde_json::to_string(reactions).unwrap_or_else(|_| "[]".into());
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET reactions = ?2 WHERE id = ?1",
            params![message_id, json],
        )?;
        Ok(())
    }

    /// Apply an author edit: new decrypted body + fresh envelope + timestamp.
    pub fn apply_edit(
        &self,
        message_id: &str,
        body: &str,
        envelope: Option<&str>,
        edited_at: i64,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET body = ?2,
                e2e_envelope = COALESCE(?3, e2e_envelope), edited_at = ?4, decrypt_error = NULL
             WHERE id = ?1",
            params![message_id, body, envelope, edited_at],
        )?;
        drop(conn);
        self.sync_search_row(message_id);
        Ok(())
    }

    /// Delete-for-me / delete-for-everyone: drop the local row.
    ///
    /// Returns the bound `media_id` (if any) so the caller can purge the cached
    /// file and update the used-bytes counter.
    pub fn delete_message_local(&self, message_id: &str) -> ClientDbResult<Option<String>> {
        self.remove_message(message_id, false)
    }

    pub fn delete_for_me(&self, message_id: &str) -> ClientDbResult<Option<String>> {
        self.remove_message(message_id, true)
    }

    fn remove_message(&self, message_id: &str, hide: bool) -> ClientDbResult<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if hide {
            tx.execute(
                "INSERT OR IGNORE INTO deleted_for_me(message_id) VALUES (?1)",
                params![message_id],
            )?;
        }
        let media_id: Option<String> = tx
            .query_row(
                "SELECT media_id FROM messages WHERE id = ?1",
                params![message_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        tx.execute("DELETE FROM messages WHERE id = ?1", params![message_id])?;
        tx.execute(
            "DELETE FROM downloaded_files WHERE message_id = ?1",
            params![message_id],
        )?;
        tx.commit()?;
        drop(conn);
        self.search.delete(message_id);
        Ok(media_id)
    }

    /// Remove the media-cache rows of a message and return their file paths.
    pub fn take_media_paths_for_message(&self, message_id: &str) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT local_path FROM media_cache WHERE message_id = ?1")?;
        let paths = stmt
            .query_map(params![message_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        conn.execute(
            "DELETE FROM media_cache WHERE message_id = ?1",
            params![message_id],
        )?;
        Ok(paths)
    }

    /// Same as [`Self::take_media_paths_for_message`] but for a whole chat
    /// (leaving a group / kicking the local user).
    pub fn take_media_paths_for_chat(&self, chat_id: &str) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT local_path FROM media_cache WHERE chat_id = ?1")?;
        let paths = stmt
            .query_map(params![chat_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        conn.execute(
            "DELETE FROM media_cache WHERE chat_id = ?1",
            params![chat_id],
        )?;
        Ok(paths)
    }

    /// Local plaintext search over decrypted messages.
    ///
    /// `chat_id == None` searches every chat. The Russian stemmer + prefix
    /// index handle inflections and incremental typing; while the index is
    /// being rebuilt (or if it is unavailable) the old SQLite `LIKE` scan is
    /// used transparently. The needle never reaches the relay.
    pub fn search_messages(
        &self,
        chat_id: Option<&str>,
        needle: &str,
        limit: i64,
    ) -> ClientDbResult<Vec<SearchHit>> {
        let needle = needle.trim();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.max(1) as usize;

        if self.search.is_available() {
            self.search.flush();
            // Over-fetch first: a stale index document (a row deleted after a
            // crash or a failed index write) must not eat the caller's limit.
            // `resolve_search_docs` prunes those documents lazily, so a second
            // deeper fetch only happens when the index really is short.
            let mut want = limit.saturating_mul(4).min(MAX_SEARCH_HITS).max(limit);
            loop {
                match self.search.search(chat_id, needle, want) {
                    Ok(docs) => {
                        let returned = docs.len();
                        let mut hits = self.resolve_search_docs(docs)?;
                        let exhausted =
                            want >= MAX_SEARCH_HITS || returned < want.min(MAX_SEARCH_HITS);
                        if hits.len() >= limit || exhausted {
                            hits.truncate(limit);
                            return Ok(hits);
                        }
                        want = MAX_SEARCH_HITS;
                    }
                    Err(error) => {
                        tracing::warn!("full-text search fell back to SQLite: {error}");
                        break;
                    }
                }
            }
        }

        self.search_messages_sql(chat_id, needle, limit as i64)
    }

    /// Attach chat titles / sender ids / sequence numbers from SQLite to raw
    /// index hits, preserving the relevance order computed by tantivy.
    fn resolve_search_docs(
        &self,
        docs: Vec<crate::search::SearchDoc>,
    ) -> ClientDbResult<Vec<SearchHit>> {
        if docs.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", docs.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT m.id, c.title, m.sender_id, m.kind, m.seq, m.media_name, m.thread_root_id
             FROM messages m JOIN chats c ON c.id = m.chat_id
             WHERE m.deleted = 0 AND m.id IN ({placeholders})"
        );
        let mut hits = Vec::with_capacity(docs.len());
        let mut stale = Vec::new();
        {
            let conn = self.conn();
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(
                docs.iter().map(|doc| doc.message_id.as_str()),
            ))?;
            let mut meta: std::collections::HashMap<String, SearchMeta> =
                std::collections::HashMap::with_capacity(docs.len());
            while let Some(row) = rows.next()? {
                meta.insert(
                    row.get(0)?,
                    (
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ),
                );
            }

            for doc in docs {
                let Some((chat_title, sender_id, kind, seq, media_name, thread_root_id)) =
                    meta.remove(&doc.message_id)
                else {
                    // The row is gone (deleted for everyone, expired, removed
                    // locally while the index write failed). Drop it from the
                    // index so it never occupies a result slot again.
                    stale.push(doc.message_id);
                    continue;
                };
                let snippet = if doc.body.trim().is_empty() {
                    media_name.unwrap_or_default()
                } else {
                    doc.body
                };
                hits.push(SearchHit {
                    message_id: doc.message_id,
                    chat_id: doc.chat_id,
                    chat_title,
                    sender_id,
                    kind,
                    seq,
                    created_at: doc.created_at,
                    snippet,
                    thread_root_id,
                });
            }
        }
        // Prune outside the SQLite guard: the search mutex must never be taken
        // while a database lock is held.
        for id in stale {
            self.search.delete(&id);
        }
        Ok(hits)
    }

    /// Transparent fallback while the index is rebuilding.
    ///
    /// Matching is case-insensitive in Rust (SQLite `LIKE`/`lower()` only fold
    /// ASCII) and the whole scan stays on-device.
    fn search_messages_sql(
        &self,
        chat_id: Option<&str>,
        needle: &str,
        limit: i64,
    ) -> ClientDbResult<Vec<SearchHit>> {
        // Each raw term plus its Russian stem (`машина` → `машин`), so the
        // fallback still matches inflections (`машину`, `машиной`).
        let terms = crate::search::fallback_terms(needle);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.chat_id, c.title, m.sender_id, m.kind, m.seq, m.created_at,
                    m.body, m.media_name, m.thread_root_id
             FROM messages m JOIN chats c ON c.id = m.chat_id
             WHERE m.deleted = 0
               AND (COALESCE(m.body, '') <> '' OR COALESCE(m.media_name, '') <> '')
               AND (?1 IS NULL OR m.chat_id = ?1)
             ORDER BY m.created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![chat_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut hits = Vec::new();
        for (
            message_id,
            chat_id,
            chat_title,
            sender_id,
            kind,
            seq,
            created_at,
            body,
            media_name,
            thread_root_id,
        ) in rows
        {
            let body = body.unwrap_or_default();
            let media_name = media_name.unwrap_or_default();
            let haystack = format!("{body}\n{media_name}").to_lowercase();
            if terms.iter().any(|term| haystack.contains(term.as_str())) {
                let snippet = if body.trim().is_empty() {
                    media_name
                } else {
                    body
                };
                hits.push(SearchHit {
                    message_id,
                    chat_id,
                    chat_title,
                    sender_id,
                    kind,
                    seq,
                    created_at,
                    snippet,
                    thread_root_id,
                });
                if limit > 0 && hits.len() as i64 >= limit {
                    break;
                }
            }
        }
        Ok(hits)
    }

    // -- pending chunked uploads / local chunk CAS -------------------------

    pub fn upsert_pending_upload(&self, row: &PendingUploadRow) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO pending_uploads
                (message_id, chat_id, upload_id, kind, mime, file_name, duration_ms, width,
                 height, caption, forwarded_from, plaintext_sha256, ciphertext_sha256,
                 ciphertext_blake3, ciphertext_size, plaintext_size, local_media_id, chunk_count,
                 container_path, envelope_json, state, attempts, created_at, updated_at,
                  thread_root_id, preview_media_id, reply_to_message_id, album_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                      ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)
             ON CONFLICT(message_id) DO UPDATE SET
                upload_id = excluded.upload_id,
                ciphertext_sha256 = excluded.ciphertext_sha256,
                ciphertext_blake3 = excluded.ciphertext_blake3,
                ciphertext_size = excluded.ciphertext_size,
                plaintext_size = excluded.plaintext_size,
                local_media_id = excluded.local_media_id,
                chunk_count = excluded.chunk_count,
                container_path = excluded.container_path,
                envelope_json = excluded.envelope_json,
                state = excluded.state,
                attempts = excluded.attempts,
                 preview_media_id = excluded.preview_media_id,
                 reply_to_message_id = excluded.reply_to_message_id,
                 album_id = excluded.album_id,
                 updated_at = excluded.updated_at",
            params![
                row.message_id,
                row.chat_id,
                row.upload_id,
                row.kind,
                row.mime,
                row.file_name,
                row.duration_ms,
                row.width,
                row.height,
                row.caption,
                row.forwarded_from,
                row.plaintext_sha256,
                row.ciphertext_sha256,
                row.ciphertext_blake3,
                row.ciphertext_size,
                row.plaintext_size,
                row.local_media_id,
                row.chunk_count,
                row.container_path,
                row.envelope_json,
                row.state,
                row.attempts,
                row.created_at,
                row.updated_at,
                row.thread_root_id,
                row.preview_media_id,
                row.reply_to_message_id,
                row.album_id,
            ],
        )?;
        Ok(())
    }

    pub fn pending_upload(&self, message_id: &str) -> ClientDbResult<Option<PendingUploadRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT message_id, chat_id, upload_id, kind, mime, file_name, duration_ms,
                        width, height, caption, forwarded_from, plaintext_sha256,
                        ciphertext_sha256, ciphertext_blake3, ciphertext_size, plaintext_size,
                        local_media_id, chunk_count, container_path, envelope_json, state,
                        attempts, created_at, updated_at, thread_root_id, preview_media_id,
                        reply_to_message_id, album_id
                 FROM pending_uploads WHERE message_id = ?1",
                params![message_id],
                map_pending_upload,
            )
            .optional()?)
    }

    pub fn pending_uploads(&self) -> ClientDbResult<Vec<PendingUploadRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT message_id, chat_id, upload_id, kind, mime, file_name, duration_ms,
                    width, height, caption, forwarded_from, plaintext_sha256,
                    ciphertext_sha256, ciphertext_blake3, ciphertext_size, plaintext_size,
                    local_media_id, chunk_count, container_path, envelope_json, state,
                    attempts, created_at, updated_at, thread_root_id, preview_media_id,
                    reply_to_message_id, album_id
             FROM pending_uploads ORDER BY created_at ASC",
        )?;
        let rows = stmt
            .query_map([], map_pending_upload)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_pending_upload_state(
        &self,
        message_id: &str,
        upload_id: Option<&str>,
        state: &str,
        attempts: i64,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE pending_uploads
             SET upload_id = COALESCE(?2, upload_id), state = ?3, attempts = ?4, updated_at = ?5
             WHERE message_id = ?1",
            params![message_id, upload_id, state, attempts, now_ms()],
        )?;
        Ok(())
    }

    pub fn delete_pending_upload(&self, message_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM pending_uploads WHERE message_id = ?1",
            params![message_id],
        )?;
        Ok(())
    }

    /// Insert a chunk into the CAS. Returns `true` when the bytes had to be
    /// written, `false` when an identical chunk already existed (a dedup hit).
    pub fn cas_insert(&self, blake3: &str, size_bytes: i64) -> ClientDbResult<bool> {
        let now = now_ms();
        let (inserted, saved) = {
            let conn = self.conn();
            let existing: Option<i64> = conn
                .query_row(
                    "SELECT refcount FROM media_chunks WHERE blake3 = ?1",
                    params![blake3],
                    |r| r.get(0),
                )
                .optional()?;
            match existing {
                Some(refcount) => {
                    conn.execute(
                        "UPDATE media_chunks
                         SET refcount = ?2, last_used_at = ?3
                         WHERE blake3 = ?1",
                        params![blake3, refcount + 1, now],
                    )?;
                    (false, size_bytes.max(0))
                }
                None => {
                    conn.execute(
                        "INSERT INTO media_chunks (blake3, size_bytes, refcount, created_at, last_used_at)
                         VALUES (?1, ?2, 1, ?3, ?3)",
                        params![blake3, size_bytes, now],
                    )?;
                    (true, 0)
                }
            }
        };
        if saved > 0 {
            self.add_cas_saved_bytes(saved as u64)?;
        }
        Ok(inserted)
    }

    pub fn cas_release(&self, blake3: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_chunks SET refcount = MAX(refcount - 1, 0) WHERE blake3 = ?1",
            params![blake3],
        )?;
        Ok(())
    }

    /// Oldest unreferenced CAS entries to drop once the store exceeds its budget.
    pub fn cas_evictable(&self, budget: u64) -> ClientDbResult<Vec<(String, i64)>> {
        let mut total = self.cas_total_bytes()?;
        if total <= budget {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT blake3, size_bytes FROM media_chunks
             WHERE refcount = 0 ORDER BY last_used_at ASC",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut victims = Vec::new();
        for (hash, size) in rows {
            if total <= budget {
                break;
            }
            total = total.saturating_sub(size.max(0) as u64);
            victims.push((hash, size));
        }
        Ok(victims)
    }

    pub fn cas_delete_row(&self, blake3: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM media_chunks WHERE blake3 = ?1",
            params![blake3],
        )?;
        Ok(())
    }

    pub fn cas_clear(&self) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM media_chunks", [])?;
        Ok(())
    }

    pub fn cas_total_bytes(&self) -> ClientDbResult<u64> {
        let conn = self.conn();
        let total: Option<i64> = conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM media_chunks",
            [],
            |r| r.get(0),
        )?;
        Ok(total.unwrap_or(0).max(0) as u64)
    }

    pub fn cas_count(&self) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row("SELECT COUNT(*) FROM media_chunks", [], |r| r.get(0))?)
    }

    pub fn cas_saved_bytes(&self) -> ClientDbResult<u64> {
        Ok(self
            .get_setting(CAS_SAVED_BYTES_KEY)?
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0))
    }

    fn add_cas_saved_bytes(&self, bytes: u64) -> ClientDbResult<()> {
        let current = self.cas_saved_bytes()?;
        self.set_setting(CAS_SAVED_BYTES_KEY, &(current + bytes).to_string())
    }

    // -- media cache index ------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn insert_cached_media(
        &self,
        id: &str,
        message_id: &str,
        chat_id: &str,
        kind: &str,
        local_path: &str,
        size_bytes: i64,
        created_at: i64,
        sha256: &str,
        mime: &str,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO media_cache
                (id, message_id, chat_id, type, local_path, size_bytes, created_at,
                 last_accessed_at, evicted, sha256, mime)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, 0, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                local_path = excluded.local_path,
                size_bytes = excluded.size_bytes,
                evicted = 0,
                sha256 = excluded.sha256,
                mime = excluded.mime,
                last_accessed_at = excluded.last_accessed_at",
            params![
                id, message_id, chat_id, kind, local_path, size_bytes, created_at, sha256, mime
            ],
        )?;
        conn.execute(
            "UPDATE messages SET media_state = 'local' WHERE id = ?1",
            params![message_id],
        )?;
        Ok(())
    }

    pub fn rekey_media(&self, old_id: &str, new_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE OR REPLACE media_cache SET id = ?2 WHERE id = ?1",
            params![old_id, new_id],
        )?;
        Ok(())
    }

    // -- stage 2D: encrypted preview thumbnails ----------------------------

    pub fn upsert_media_preview(&self, row: &MediaPreviewRow) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO media_previews
                (message_id, preview_media_id, local_path, mime, size_bytes, width, height,
                 sha256, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(message_id) DO UPDATE SET
                preview_media_id = excluded.preview_media_id,
                local_path = excluded.local_path,
                mime = excluded.mime,
                size_bytes = excluded.size_bytes,
                width = excluded.width,
                height = excluded.height,
                sha256 = excluded.sha256,
                created_at = excluded.created_at",
            params![
                row.message_id,
                row.preview_media_id,
                row.local_path,
                row.mime,
                row.size_bytes,
                row.width,
                row.height,
                row.sha256,
                row.created_at
            ],
        )?;
        Ok(())
    }

    pub fn media_preview(&self, message_id: &str) -> ClientDbResult<Option<MediaPreviewRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT message_id, preview_media_id, local_path, mime, size_bytes, width,
                        height, sha256, created_at
                 FROM media_previews WHERE message_id = ?1",
                params![message_id],
                |r| {
                    Ok(MediaPreviewRow {
                        message_id: r.get(0)?,
                        preview_media_id: r.get(1)?,
                        local_path: r.get(2)?,
                        mime: r.get(3)?,
                        size_bytes: r.get(4)?,
                        width: r.get(5)?,
                        height: r.get(6)?,
                        sha256: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// Remove the preview row and return its path so the caller can unlink it.
    pub fn take_media_preview_path(&self, message_id: &str) -> ClientDbResult<Option<String>> {
        let conn = self.conn();
        let path: Option<String> = conn
            .query_row(
                "SELECT local_path FROM media_previews WHERE message_id = ?1",
                params![message_id],
                |r| r.get(0),
            )
            .optional()?;
        conn.execute(
            "DELETE FROM media_previews WHERE message_id = ?1",
            params![message_id],
        )?;
        Ok(path)
    }

    pub fn touch_media(&self, id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_cache SET last_accessed_at = ?2 WHERE id = ?1 AND evicted = 0",
            params![id, now_ms()],
        )?;
        Ok(())
    }

    pub fn media_row(&self, id: &str) -> ClientDbResult<Option<MediaRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id, message_id, chat_id, type, local_path, size_bytes, created_at,
                        last_accessed_at, evicted, sha256, mime, protected
                 FROM media_cache WHERE id = ?1",
                params![id],
                map_media_row,
            )
            .optional()?)
    }

    pub fn media_row_by_message(&self, message_id: &str) -> ClientDbResult<Option<MediaRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id, message_id, chat_id, type, local_path, size_bytes, created_at,
                        last_accessed_at, evicted, sha256, mime, protected
                 FROM media_cache WHERE message_id = ?1 AND evicted = 0
                 ORDER BY created_at DESC LIMIT 1",
                params![message_id],
                map_media_row,
            )
            .optional()?)
    }

    pub fn total_cached_bytes(&self) -> ClientDbResult<u64> {
        let conn = self.conn();
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM media_cache WHERE evicted = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    pub fn live_media_count(&self) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM media_cache WHERE evicted = 0",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn evicted_media_count(&self) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM media_cache WHERE evicted = 1",
            [],
            |r| r.get(0),
        )?)
    }

    pub fn usage_by_kind(&self) -> ClientDbResult<Vec<KindUsage>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT type, COALESCE(SUM(size_bytes), 0), COUNT(*)
             FROM media_cache WHERE evicted = 0 GROUP BY type",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let kind: String = r.get(0)?;
                Ok(KindUsage {
                    label: kind
                        .parse::<messeger_shared::MediaKind>()
                        .map(|k| k.label_ru().to_string())
                        .unwrap_or_else(|_| kind.clone()),
                    kind,
                    bytes: r.get::<_, i64>(1)?.max(0) as u64,
                    count: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Oldest live row, optionally skipping one id (the file we just wrote).
    /// Protected rows are never returned.
    pub fn oldest_live_media(&self, exclude: Option<&str>) -> ClientDbResult<Option<MediaRow>> {
        let conn = self.conn();
        let sql = "SELECT id, message_id, chat_id, type, local_path, size_bytes, created_at,
                          last_accessed_at, evicted, sha256, mime, protected
                   FROM media_cache
                   WHERE evicted = 0 AND protected = 0 AND (?1 IS NULL OR id <> ?1)
                   ORDER BY last_accessed_at ASC, created_at ASC LIMIT 1";
        Ok(conn
            .query_row(sql, params![exclude], map_media_row)
            .optional()?)
    }

    pub fn mark_media_evicted(&self, id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_cache SET evicted = 1 WHERE id = ?1",
            params![id],
        )?;
        conn.execute(
            "UPDATE messages SET media_state = 'evicted'
             WHERE media_id = ?1 AND NOT EXISTS
                (SELECT 1 FROM media_cache mc WHERE mc.id = ?1 AND mc.evicted = 0)",
            params![id],
        )?;
        Ok(())
    }

    /// Flip every unprotected live row to evicted; returns the ids that changed.
    /// Protected files stay on disk and keep their `media_state = 'local'`.
    pub fn mark_all_evicted(&self) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT id FROM media_cache WHERE evicted = 0 AND protected = 0")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        conn.execute(
            "UPDATE media_cache SET evicted = 1 WHERE evicted = 0 AND protected = 0",
            [],
        )?;
        conn.execute(
            "UPDATE messages SET media_state = 'evicted'
             WHERE media_id IS NOT NULL
               AND EXISTS (SELECT 1 FROM media_cache mc
                           WHERE mc.id = messages.media_id AND mc.evicted = 1)
               AND NOT EXISTS (SELECT 1 FROM media_cache mc2
                               WHERE mc2.id = messages.media_id AND mc2.evicted = 0)",
            [],
        )?;
        Ok(ids)
    }

    /// Mark one cached file as protected/unprotected. Returns whether a live row
    /// actually matched.
    pub fn set_media_protected(&self, id: &str, protected: bool) -> ClientDbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE media_cache SET protected = ?2 WHERE id = ?1",
            params![id, if protected { 1 } else { 0 }],
        )?;
        Ok(changed > 0)
    }

    pub fn protected_cached_bytes(&self) -> ClientDbResult<u64> {
        let conn = self.conn();
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM media_cache WHERE evicted = 0 AND protected = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    pub fn protected_media_count(&self) -> ClientDbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM media_cache WHERE evicted = 0 AND protected = 1",
            [],
            |r| r.get(0),
        )?)
    }

    /// Per-chat usage (live rows), with the protected share.
    pub fn usage_by_chat(&self) -> ClientDbResult<Vec<ChatUsage>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT mc.chat_id, COALESCE(c.title, mc.chat_id),
                    COALESCE(SUM(mc.size_bytes), 0), COUNT(*),
                    COALESCE(SUM(CASE WHEN mc.protected = 1 THEN mc.size_bytes ELSE 0 END), 0)
             FROM media_cache mc
             LEFT JOIN chats c ON c.id = mc.chat_id
             WHERE mc.evicted = 0
             GROUP BY mc.chat_id
             ORDER BY SUM(mc.size_bytes) DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ChatUsage {
                    chat_id: r.get(0)?,
                    title: r.get(1)?,
                    bytes: r.get::<_, i64>(2)?.max(0) as u64,
                    count: r.get(3)?,
                    protected_bytes: r.get::<_, i64>(4)?.max(0) as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -- downloaded files -------------------------------------------------

    /// Remember that `message_id` now has a decrypted copy at `path`.
    #[allow(clippy::too_many_arguments)]
    pub fn set_downloaded_file(
        &self,
        message_id: &str,
        chat_id: &str,
        path: &str,
        file_name: &str,
        size_bytes: i64,
        mime: &str,
    ) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO downloaded_files
                (message_id, chat_id, path, file_name, size_bytes, mime, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(message_id) DO UPDATE SET
                chat_id = excluded.chat_id,
                path = excluded.path,
                file_name = excluded.file_name,
                size_bytes = excluded.size_bytes,
                mime = excluded.mime,
                created_at = excluded.created_at",
            params![
                message_id,
                chat_id,
                path,
                file_name,
                size_bytes,
                mime,
                now_ms()
            ],
        )?;
        Ok(())
    }

    pub fn downloaded_file(&self, message_id: &str) -> ClientDbResult<Option<DownloadedFile>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT message_id, chat_id, path, file_name, size_bytes, mime, created_at
                 FROM downloaded_files WHERE message_id = ?1",
                params![message_id],
                |r| {
                    Ok(DownloadedFile {
                        message_id: r.get(0)?,
                        chat_id: r.get(1)?,
                        path: r.get(2)?,
                        file_name: r.get(3)?,
                        size_bytes: r.get(4)?,
                        mime: r.get(5)?,
                        created_at: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn clear_downloaded_file(&self, message_id: &str) -> ClientDbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM downloaded_files WHERE message_id = ?1",
            params![message_id],
        )?;
        Ok(())
    }

    /// Drop rows whose file is gone from disk (moved, deleted by the user,
    /// wiped download folder). Called before the UI decides “ready”.
    pub fn prune_missing_downloaded_files(&self) -> ClientDbResult<Vec<String>> {
        let rows = {
            let conn = self.conn();
            let mut stmt = conn.prepare("SELECT message_id, path FROM downloaded_files")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut gone = Vec::new();
        for (message_id, path) in rows {
            if !Path::new(&path).exists() {
                gone.push(message_id);
            }
        }
        if !gone.is_empty() {
            let conn = self.conn();
            for message_id in &gone {
                conn.execute(
                    "DELETE FROM downloaded_files WHERE message_id = ?1",
                    params![message_id],
                )?;
            }
        }
        Ok(gone)
    }

    pub fn live_media_rows(&self) -> ClientDbResult<Vec<MediaRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, message_id, chat_id, type, local_path, size_bytes, created_at,
                    last_accessed_at, evicted, sha256, mime, protected
             FROM media_cache WHERE evicted = 0",
        )?;
        let rows = stmt
            .query_map([], map_media_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn chat_ids(&self) -> ClientDbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id FROM chats ORDER BY last_message_at DESC")?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }
}

fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> ClientDbResult<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let exists = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|name| name == column);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
            [],
        )?;
    }
    Ok(())
}

/// Parse the JSON reaction column, tolerating old/empty rows.
fn parse_reactions(raw: Option<String>) -> Vec<ReactionDto> {
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Shared projection of `MessageView` columns (aliased as `m`). Every message
/// query uses it so `media_state`, download bookkeeping and the new thread
/// fields can never drift between the feed, a thread and a single row.
const MESSAGE_COLUMNS: &str =
    "m.id, m.chat_id, m.sender_id, m.kind, m.body, m.media_id, m.created_at,
    m.seq, m.status, m.media_kind, m.media_mime, m.media_size, m.media_duration_ms,
    (SELECT CASE
        WHEN m.media_state = 'expired' THEN 'expired'
        WHEN mc.id IS NOT NULL THEN 'local'
        WHEN mc2.id IS NOT NULL THEN 'evicted'
        ELSE 'pending' END
     FROM (SELECT 1) d
     LEFT JOIN media_cache mc ON mc.id = m.media_id AND mc.evicted = 0
     LEFT JOIN media_cache mc2 ON mc2.message_id = m.id AND mc2.evicted = 1
     LIMIT 1) AS media_state,
    m.encrypted, m.decrypt_error, m.reply_to_message_id, m.edited_at,
    m.deleted, m.reactions, m.media_name, m.media_state,
    COALESCE((SELECT protected FROM media_cache WHERE id = m.media_id LIMIT 1), 0),
    m.forwarded_from, m.requires_update, m.thread_root_id, m.comments_count,
    m.views_count,
    (SELECT df.path FROM downloaded_files df WHERE df.message_id = m.id LIMIT 1),
     (SELECT df.file_name FROM downloaded_files df WHERE df.message_id = m.id LIMIT 1),
     m.album_id, m.media_width, m.media_height";

fn map_message_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageView> {
    let media_id: Option<String> = r.get(5)?;
    let media_state: Option<String> = r.get(13)?;
    let stored_state: String = r.get(21)?;
    let saved_path: Option<String> = r.get(28)?;
    let computed = match (&media_id, media_state.as_deref()) {
        (None, _) => "none".to_string(),
        (Some(_), Some("local")) => "local".to_string(),
        (Some(_), Some("evicted")) => "evicted".to_string(),
        (Some(_), _) if stored_state == "deferred" => "deferred".to_string(),
        (Some(_), _) if stored_state == "expired" => "expired".to_string(),
        (Some(_), _) => "pending".to_string(),
    };
    Ok(MessageView {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        sender_id: r.get(2)?,
        is_mine: false,
        kind: r.get(3)?,
        body: r.get(4)?,
        media_id,
        created_at: r.get(6)?,
        seq: r.get(7)?,
        status: r.get(8)?,
        media_kind: r.get(9)?,
        media_mime: r.get(10)?,
        media_size: r.get(11)?,
        media_duration_ms: r.get(12)?,
        media_state: computed,
        encrypted: r.get::<_, i64>(14)? != 0,
        decrypt_error: r.get(15)?,
        reply_to_message_id: r.get(16)?,
        edited_at: r.get(17)?,
        deleted: r.get::<_, i64>(18)? != 0,
        reactions: parse_reactions(r.get::<_, Option<String>>(19)?),
        media_name: r.get(20)?,
        media_protected: r.get::<_, i64>(22)? != 0,
        forwarded_from: r.get(23)?,
        requires_update: r.get::<_, i64>(24)? != 0,
        thread_root_id: r.get(25)?,
        comments_count: r.get(26)?,
        views_count: r.get(27)?,
        file_downloaded: saved_path
            .as_deref()
            .map(|path| Path::new(path).exists())
            .unwrap_or(false),
        file_saved_name: r.get(29)?,
        album_id: r.get(30)?,
        media_width: r.get(31)?,
        media_height: r.get(32)?,
    })
}

fn map_media_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MediaRow> {
    Ok(MediaRow {
        id: r.get(0)?,
        message_id: r.get(1)?,
        chat_id: r.get(2)?,
        kind: r.get(3)?,
        local_path: r.get(4)?,
        size_bytes: r.get(5)?,
        created_at: r.get(6)?,
        last_accessed_at: r.get(7)?,
        evicted: r.get::<_, i64>(8)? != 0,
        sha256: r.get(9)?,
        mime: r.get(10)?,
        protected: r.get::<_, i64>(11)? != 0,
    })
}

fn map_pending_upload(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingUploadRow> {
    Ok(PendingUploadRow {
        message_id: r.get(0)?,
        chat_id: r.get(1)?,
        upload_id: r.get(2)?,
        kind: r.get(3)?,
        mime: r.get(4)?,
        file_name: r.get(5)?,
        duration_ms: r.get(6)?,
        width: r.get(7)?,
        height: r.get(8)?,
        caption: r.get(9)?,
        forwarded_from: r.get(10)?,
        plaintext_sha256: r.get(11)?,
        ciphertext_sha256: r.get(12)?,
        ciphertext_blake3: r.get(13)?,
        ciphertext_size: r.get(14)?,
        plaintext_size: r.get(15)?,
        local_media_id: r.get(16)?,
        chunk_count: r.get(17)?,
        container_path: r.get(18)?,
        envelope_json: r.get(19)?,
        state: r.get(20)?,
        attempts: r.get(21)?,
        created_at: r.get(22)?,
        updated_at: r.get(23)?,
        thread_root_id: r.get(24)?,
        preview_media_id: r.get(25)?,
        reply_to_message_id: r.get(26)?,
        album_id: r.get(27)?,
    })
}

/// Build a `MessageDto` from locally stored data (used for retries/tests).
pub fn dto_from_parts(
    id: &str,
    chat_id: &str,
    sender_id: &str,
    body: Option<String>,
    media: Option<MediaInfo>,
    created_at: i64,
) -> MessageDto {
    MessageDto {
        id: id.to_string(),
        chat_id: chat_id.to_string(),
        sender_id: sender_id.to_string(),
        seq: 0,
        kind: if media.is_some() {
            MessageKind::Media
        } else {
            MessageKind::Text
        },
        body,
        created_at,
        media,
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use messeger_shared::{ChatKind, E2eEnvelope, MediaInfo, MediaKind, MessageKind, WrappedKey};

    fn e2e_envelope() -> E2eEnvelope {
        E2eEnvelope {
            e2e_version: 1,
            ephemeral_public: "AA==".into(),
            ciphertext: "BB==".into(),
            nonce: "CC==".into(),
            wrapped_keys: vec![WrappedKey {
                user_id: "u1".into(),
                device_id: None,
                wrapped_key: "DD==".into(),
                key_nonce: "EE==".into(),
            }],
        }
    }

    fn ciphertext_media() -> MediaInfo {
        MediaInfo {
            media_id: "m1".into(),
            kind: MediaKind::Photo,
            // The relay only ever sees the opaque blob.
            mime: "application/octet-stream".into(),
            size_bytes: 647,
            sha256: "cipher".into(),
            width: None,
            height: None,
            duration_ms: Some(0),
        }
    }

    fn encrypted_media_message() -> MessageDto {
        MessageDto {
            id: "msg1".into(),
            chat_id: "chat1".into(),
            sender_id: "u2".into(),
            seq: 1,
            kind: MessageKind::Media,
            body: None,
            created_at: 1,
            media: Some(ciphertext_media()),
            e2e: Some(e2e_envelope()),
            reply_to_message_id: None,
            edited_at: None,
            deleted: false,
            reactions: Vec::new(),
            thread_root_id: None,
            comments_count: 0,
            views_count: 0,
        }
    }

    /// A history re-sync must not replace the decrypted MIME/size with the
    /// relay's ciphertext metadata (`octet-stream`, ciphertext length).
    #[test]
    fn resync_keeps_decrypted_media_meta() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let dto = encrypted_media_message();

        db.upsert_message(&dto, "u1", Some("hi"), None, false)
            .unwrap();
        let stored = db.message("msg1").unwrap().unwrap();
        assert_eq!(stored.media_mime, None);
        assert_eq!(stored.media_size, None);

        db.set_message_media_meta("msg1", "image/jpeg", 633, None, None)
            .unwrap();
        // Same message delivered again by history/pending replay.
        db.upsert_message(&dto, "u1", Some("hi"), None, false)
            .unwrap();

        let stored = db.message("msg1").unwrap().unwrap();
        assert_eq!(stored.media_mime.as_deref(), Some("image/jpeg"));
        assert_eq!(stored.media_size, Some(633));
        assert!(stored.encrypted);
        assert_eq!(stored.body.as_deref(), Some("hi"));
    }

    #[test]
    fn media_album_and_dimensions_survive_resync_and_local_merge() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let mut dto = encrypted_media_message();
        let media = dto.media.as_mut().unwrap();
        media.kind = messeger_shared::MediaKind::Photo;
        media.width = Some(1200);
        media.height = Some(800);
        let mut payload = messeger_crypto::MessagePayload::text("caption");
        payload.album_id = Some("album-a".into());
        db.upsert_message_with_payload(
            &dto,
            "u1",
            Some(&payload.body),
            None,
            false,
            Some(&payload),
        )
        .unwrap();
        let synced = db.message("msg1").unwrap().unwrap();
        assert_eq!(synced.album_id, payload.album_id);
        db.insert_synced_message(&synced).unwrap();

        // A replay of server history must not erase the local decrypted metadata.
        db.upsert_message(&dto, "u1", Some("caption"), None, false)
            .unwrap();
        db.apply_edit("msg1", "edited caption", None, 2).unwrap();
        let stored = db.message("msg1").unwrap().unwrap();
        assert_eq!(stored.body.as_deref(), Some("edited caption"));
        assert_eq!(stored.album_id.as_deref(), Some("album-a"));
        assert_eq!(stored.media_width, Some(1200));
        assert_eq!(stored.media_height, Some(800));
    }

    #[test]
    fn media_album_migration_is_additive_and_repeatable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.db");
        let db = ClientDb::open(&path).unwrap();
        db.upsert_message(&encrypted_media_message(), "u1", Some("kept"), None, false)
            .unwrap();
        assert_eq!(db.message("msg1").unwrap().unwrap().album_id, None);
        // Recreate the pre-album schema in this disposable fixture only.
        db.conn()
            .execute_batch(
                "ALTER TABLE messages DROP COLUMN album_id;
            ALTER TABLE messages DROP COLUMN media_width;
            ALTER TABLE messages DROP COLUMN media_height;
            ALTER TABLE pending_uploads DROP COLUMN reply_to_message_id;
            ALTER TABLE pending_uploads DROP COLUMN album_id;",
            )
            .unwrap();
        drop(db);
        let db = ClientDb::open(&path).unwrap();
        db.migrate().unwrap();
        let old = db.message("msg1").unwrap().unwrap();
        assert_eq!(old.body.as_deref(), Some("kept"));
        assert_eq!(old.album_id, None);
        assert!(db.pending_uploads().unwrap().is_empty());
    }

    #[test]
    fn pending_upload_round_trip_keeps_album_and_reply_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let row = PendingUploadRow {
            message_id: "m1".into(),
            chat_id: "c1".into(),
            upload_id: None,
            kind: "photo".into(),
            mime: "image/jpeg".into(),
            file_name: None,
            duration_ms: None,
            width: Some(640),
            height: Some(480),
            caption: None,
            forwarded_from: None,
            thread_root_id: None,
            reply_to_message_id: Some("reply-1".into()),
            album_id: Some("album-1".into()),
            plaintext_sha256: "plain".into(),
            ciphertext_sha256: "cipher".into(),
            ciphertext_blake3: "blake3".into(),
            ciphertext_size: 12,
            plaintext_size: 8,
            local_media_id: "local-m1".into(),
            chunk_count: 1,
            container_path: "container".into(),
            envelope_json: "{}".into(),
            preview_media_id: None,
            state: "uploading".into(),
            attempts: 0,
            created_at: 1,
            updated_at: 1,
        };
        db.upsert_pending_upload(&row).unwrap();
        let stored = db.pending_upload("m1").unwrap().unwrap();
        assert_eq!(stored.album_id.as_deref(), Some("album-1"));
        assert_eq!(stored.reply_to_message_id.as_deref(), Some("reply-1"));
    }

    /// Legacy plaintext messages keep the relay metadata as before.
    #[test]
    fn plaintext_media_keeps_relay_meta() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let mut dto = encrypted_media_message();
        dto.e2e = None;
        dto.body = Some(String::new());

        db.upsert_message(&dto, "u1", None, None, false).unwrap();
        let stored = db.message("msg1").unwrap().unwrap();
        assert_eq!(
            stored.media_mime.as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(stored.media_size, Some(647));
        assert!(!stored.encrypted);
    }

    fn query_plan(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows
    }

    /// Local reads run on every open/scroll: the profile must be in WAL with a
    /// commit that does not fsync the world, and both hot lookups (the chat feed
    /// window and the media-cache join behind it) must be index-backed.
    #[test]
    fn open_uses_fast_pragmas_and_indexed_reads() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let conn = db.conn();

        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        let synchronous: i64 = conn
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            synchronous, 1,
            "NORMAL keeps WAL commits off the fsync path"
        );
        let cache: i64 = conn
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .unwrap();
        assert!(cache < 0, "a negative cache_size means KiB, got {cache}");
        let temp_store: i64 = conn
            .query_row("PRAGMA temp_store", [], |row| row.get(0))
            .unwrap();
        assert_eq!(temp_store, 2, "MEMORY keeps sorts out of temp files");

        // The feed window walks the (chat_id, created_at) index backwards.
        let feed = query_plan(
            &conn,
            "SELECT m.id FROM messages m
             WHERE m.chat_id = 'c' AND m.thread_root_id IS NULL
             ORDER BY m.created_at DESC, m.seq DESC, m.id DESC LIMIT 500",
        );
        assert!(
            feed.iter().any(|line| line.contains("idx_messages_feed")),
            "feed window is not index-backed: {feed:?}"
        );
        assert!(
            !feed.iter().any(|line| line.contains("TEMP B-TREE")),
            "feed window is still sorted in a temp B-tree: {feed:?}"
        );

        // The correlated media-cache probe must not scan the whole cache table.
        let cache_join = query_plan(
            &conn,
            "SELECT mc2.id FROM (SELECT 1) d
             LEFT JOIN media_cache mc2 ON mc2.message_id = 'm' AND mc2.evicted = 1
             LIMIT 1",
        );
        assert!(
            cache_join
                .iter()
                .any(|line| line.contains("idx_media_message")),
            "media_cache(message_id) lookup scans the table: {cache_join:?}"
        );
        assert!(
            !cache_join
                .iter()
                .any(|line| line.contains("SCAN media_cache")),
            "media_cache is still scanned: {cache_join:?}"
        );
    }

    /// A profile that sits in the Windows cold tray must not keep a growing
    /// `client.db-wal` on disk: the tray collapse calls this, and the WAL must
    /// come back to zero bytes so the next start opens without replaying it.
    #[test]
    fn checkpoint_folds_the_wal_back_into_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.db");
        let db = ClientDb::open(path.clone()).unwrap();
        for n in 0..200 {
            db.set_setting(&format!("k{n}"), "value").unwrap();
        }
        let wal = path.with_extension("db-wal");
        let before = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert!(before > 0, "committed pages should be in the WAL");

        db.checkpoint_wal().expect("checkpoint");
        let after = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert_eq!(after, 0, "TRUNCATE leaves an empty WAL behind");

        // The data itself survives in the main database file.
        assert_eq!(
            db.get_setting("k199").unwrap_or(None).as_deref(),
            Some("value")
        );
    }

    #[test]
    fn wave3d_delete_for_me_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.db");
        let db = ClientDb::open(&path).unwrap();
        db.upsert_chat(&clear_test_chat("c")).unwrap();
        let hidden = clear_test_message("c", "hidden", 102);
        db.upsert_message(&hidden, "u1", None, None, false).unwrap();
        db.delete_for_me(&hidden.id).unwrap();
        drop(db);

        let db = ClientDb::open(&path).unwrap();
        let older = clear_test_message("c", "older", 101);
        db.upsert_message(&older, "u1", None, None, false).unwrap();
        db.upsert_message(&hidden, "u1", None, None, false).unwrap();
        assert!(db.message(&older.id).unwrap().is_some());
        assert!(db.message(&hidden.id).unwrap().is_none());
        assert_eq!(db.history_cursor("c").unwrap(), 0);
    }

    #[test]
    fn wave3d_history_cursor_ignores_live_messages() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        db.upsert_chat(&clear_test_chat("c")).unwrap();
        db.advance_history_cursor("c", 100).unwrap();
        db.upsert_message(
            &clear_test_message("c", "live", 103),
            "u1",
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(db.last_seq("c").unwrap(), 103);
        assert_eq!(db.history_cursor("c").unwrap(), 100);
        db.advance_history_cursor("c", 103).unwrap();
        db.advance_history_cursor("c", 101).unwrap();
        assert_eq!(db.history_cursor("c").unwrap(), 103);
        db.clear_chat_history_until("c", 110).unwrap();
        assert_eq!(db.history_cursor("c").unwrap(), 110);
    }

    #[test]
    fn wave4a_canonical_seq() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        db.upsert_chat(&clear_test_chat("c")).unwrap();
        for id in ["failed", "ok"] {
            db.insert_local_text_message(id, "c", "u1", "text", 1, None)
                .unwrap();
            db.set_message_status(id, "failed").unwrap();
        }
        assert_eq!(db.message("ok").unwrap().unwrap().seq, 2);
        db.upsert_message(&clear_test_message("c", "ok", 1), "u1", None, None, false)
            .unwrap();
        let confirmed = db.message("ok").unwrap().unwrap();
        assert_eq!(confirmed.seq, 1);
        assert_eq!(confirmed.status, "sent");
    }

    pub(crate) fn clear_test_chat(chat_id: &str) -> ChatDto {
        ChatDto {
            id: chat_id.into(),
            kind: ChatKind::Direct,
            title: "peer".into(),
            peer_id: Some("u2".into()),
            peer_username: None,
            peer_node_id: None,
            peer_node_name: None,
            owner_node_id: None,
            owner_node_name: None,
            request_state: "none".into(),
            created_at: 0,
            last_message_at: 0,
            last_message: None,
            last_message_sender_id: None,
            unread: 0,
            role: ChatMemberRole::Member,
            peer_online: false,
            peer_presence_status: None,
            peer_last_seen_at: None,
            pinned_message_id: None,
            avatar_id: None,
            avatar_hash: None,
            description: None,
            last_read_seq: 0,
            cleared_before_seq: 0,
            peer_read_seq: 0,
            is_channel: false,
            comments_enabled: false,
            is_official: false,
        }
    }

    fn clear_test_message(chat_id: &str, id: &str, seq: i64) -> MessageDto {
        MessageDto {
            id: id.into(),
            chat_id: chat_id.into(),
            sender_id: "u2".into(),
            seq,
            kind: MessageKind::Text,
            body: Some(format!("row {seq}")),
            created_at: seq,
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

    /// A boundary learned from another device deletes only rows at or below it,
    /// keeps newer history, and can never move backwards.
    #[test]
    fn remote_clear_boundary_is_monotonic_and_keeps_newer_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = ClientDb::open(dir.path().join("client.db")).unwrap();
        let chat_id = "chat-clear";
        db.upsert_chat(&clear_test_chat(chat_id)).unwrap();
        for seq in 1..=3 {
            let id = format!("m{seq}");
            db.upsert_message(
                &clear_test_message(chat_id, &id, seq),
                "u1",
                Some("row"),
                None,
                false,
            )
            .unwrap();
        }

        let removed = db.clear_chat_history_until(chat_id, 2).unwrap();
        assert_eq!(removed, vec!["m1".to_string(), "m2".to_string()]);
        assert!(db.message("m1").unwrap().is_none());
        assert!(db.message("m2").unwrap().is_none());
        assert!(db.message("m3").unwrap().is_some());
        let chat = db.chat(chat_id).unwrap().unwrap();
        assert_eq!(chat.cleared_before_seq, 2);

        // A stale snapshot with a lower boundary must not roll it back or wipe m3.
        assert!(db.clear_chat_history_until(chat_id, 1).unwrap().is_empty());
        assert!(db.message("m3").unwrap().is_some());
        assert_eq!(db.chat(chat_id).unwrap().unwrap().cleared_before_seq, 2);

        let removed = db.clear_chat_history_until(chat_id, 3).unwrap();
        assert_eq!(removed, vec!["m3".to_string()]);
        assert!(db.message("m3").unwrap().is_none());
        assert_eq!(db.chat(chat_id).unwrap().unwrap().cleared_before_seq, 3);
    }
}
