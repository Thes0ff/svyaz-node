//! SQLite persistence for the relay server.
//!
//! One connection behind a `Mutex` is plenty for a local MVP relay and keeps the
//! crate free of a connection-pool dependency.

use messeger_shared::{
    now_ms, AdminUserDto, BlockedUserDto, ChatDto, ChatKind, ChatMemberDevice, ChatMemberKey,
    ChatMemberRole, DeveloperFeedbackEnvelope, DeveloperFeedbackRecord, DeveloperFeedbackStatus,
    E2eEnvelope, FeedbackKind, FeedbackReportDto, FeedbackRequest, GroupInviteDto, GroupInviteInfo,
    GroupInviteStatus, InviteCodeInfo, MediaInfo, MediaKind, MessageDeletionDto, MessageDto,
    MessageKind, PendingMediaItem, ReactionDto, SessionInfo, SyncBundleDto, UserDto,
    UserSearchResult, SESSION_TTL_MS, SYNC_BUNDLE_TTL_MS,
};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
type CryptoEventRow = (i64, String, String, i64, String, String, i64);
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("gone: {0}")]
    Gone(String),
    #[error("invalid data: {0}")]
    Invalid(String),
}

pub type DbResult<T> = Result<T, DbError>;
pub(crate) mod recovery;

pub(crate) fn check_message_encryption(
    is_official: bool,
    encrypted: bool,
) -> Result<(), &'static str> {
    match (is_official, encrypted) {
        (false, false) => Err("нужен e2e-конверт"),
        (true, true) => Err("официальный канал публикует открытые сообщения"),
        _ => Ok(()),
    }
}

/// Check the opaque envelope's structure without decrypting its contents.
pub(crate) fn validate_e2e_envelope(env: &E2eEnvelope) -> Result<(), &'static str> {
    if env.e2e_version != messeger_shared::E2E_VERSION {
        return Err("unsupported e2e version");
    }
    if env.wrapped_keys.is_empty() {
        return Err("e2e envelope has no wrapped keys");
    }
    Ok(())
}

/// One opaque push token registered by an installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushToken {
    pub language: Option<String>,
    pub device_id: String,
    pub platform: String,
    pub token: String,
    pub sandbox: bool,
    /// Session currently bound to the device, if it still exists. Used to skip
    /// pushes for devices that already hold a live socket.
    pub session_id: Option<String>,
}

/// A browser or Android Web Push subscription.
#[derive(Debug, Clone)]
pub struct WebPushRow {
    pub id: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub wake_only: bool,
    /// Session bound to the browser's device, if the install is still online.
    pub session_id: Option<String>,
}

/// One known federation peer (`federation_peers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationPeer {
    pub node_id: String,
    pub public_key: String,
    pub fingerprint: String,
    pub base_url: String,
    pub node_name: String,
    /// `allowed` | `tofu` | `blocked`.
    pub trust_state: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_seen_at: Option<i64>,
    pub last_error: Option<String>,
}

/// One queued outbound federation event (`federation_outbox`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationOutboxRow {
    pub event_id: String,
    pub target_node_id: String,
    pub event_type: String,
    pub payload_json: String,
    pub status: String,
    pub attempts: i64,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
}

/// Counts of outbox rows by status (admin federation screen).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FederationOutboxStats {
    pub pending: i64,
    pub delivered: i64,
    pub dead: i64,
}

/// Registry row of a remote (shadow) user (`remote_users`). The local `users`
/// row carries the canonical `<username>@<node_id>` login name and is never
/// able to authenticate; this row remembers where that person really lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUserRow {
    pub node_id: String,
    pub username: String,
    pub user_id: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub node_name: String,
    pub base_url: String,
    /// Stage 4A: pinned permanent identity public key of this remote person.
    pub identity_pubkey: Option<String>,
    /// Stage 4A: highest accepted migration sequence for this contact.
    pub migration_seq: i64,
}

/// Stage 4A: portable identity state of one local account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserIdentityRow {
    pub identity_pubkey: Option<String>,
    pub migration_seq: i64,
    pub migrated_to: Option<String>,
    pub migration_cert_json: Option<String>,
}

/// One federated group row as stored on this node. `owner_node_id = None` is a
/// purely local chat; the owner node is the only writer of membership and seq.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederatedChatRow {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub is_channel: bool,
    pub comments_enabled: bool,
    pub created_at: i64,
    pub key_epoch: i64,
    pub owner_node_id: Option<String>,
}

/// Where a media blob really lives when it arrived from another node. The blob
/// is fetched lazily through the S2S endpoint, verified by BLAKE3 and cached in
/// the local relay before the client ever sees the bytes.#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMediaRow {
    pub media_id: String,
    pub remote_node_id: String,
    pub remote_media_id: String,
    pub remote_blake3: Option<String>,
    pub status: String,
    pub tmp_path: String,
}

/// One cached record of the cross-node nickname directory. It is stored only
/// after its Ed25519 signature has been checked against the home node key baked
/// into the row, so a gossip source can never forge an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryRow {
    pub node_id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_hash: Option<String>,
    pub node_name: String,
    pub node_public_key: String,
    pub node_fingerprint: String,
    pub endpoints: Vec<String>,
    pub canonical_address: String,
    pub updated_at: i64,
    pub expires_at: i64,
    pub signature: String,
    /// Stage 4A: portable identity public key advertised by the entry.
    pub identity_pubkey: Option<String>,
    /// Stage 4A: raw canonical JSON of the latest migration certificate.
    pub migration_cert: Option<String>,
}

/// One resumable upload session (metadata fixed at `init`).
#[derive(Debug, Clone)]
pub struct MediaUploadRow {
    pub upload_id: String,
    pub user_id: String,
    pub session_id: Option<String>,
    pub device_id: Option<String>,
    pub message_id: String,
    pub chat_id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: i64,
    pub chunk_count: u32,
    pub sha256: Option<String>,
    pub blake3: Option<String>,
    pub e2e_envelope: Option<String>,
    pub reply_to_message_id: Option<String>,
    /// Set when the upload is a comment of a channel feed post.
    pub thread_root_id: Option<String>,
    /// Encrypted preview uploaded before the original (stage 2D).
    pub preview_media_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub completed_media_id: Option<String>,
}

/// Aggregate disk usage of locally stored blobs (stage 2D).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaStorageUsage {
    pub originals_bytes: u64,
    pub previews_bytes: u64,
    pub originals_count: u64,
    pub previews_count: u64,
}

impl MediaStorageUsage {
    pub fn used_bytes(&self) -> u64 {
        self.originals_bytes.saturating_add(self.previews_bytes)
    }
}

/// One blob the quota sweep may delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionCandidate {
    pub media_id: String,
    pub path: String,
    pub size_bytes: i64,
    pub is_preview: bool,
}

/// Account security state (2FA + recovery).
#[derive(Debug, Clone, Default)]
pub struct SecurityRow {
    pub recovery_version: i64,
    pub recovery_revision: i64,
    /// AEAD-sealed TOTP secret (`None` = never enrolled).
    pub totp_secret: Option<String>,
    pub pending_totp_secret: Option<String>,
    pub recovery_session_id: Option<String>,
    pub totp_enabled: bool,
    pub totp_last_step: i64,
    pub backup_mode: messeger_shared::RecoveryMode,
    /// AEAD-sealed `{device_id, identity_secret}` escrow (normal mode only).
    pub identity_backup: Option<String>,
    pub recovery_auth_hash: Option<String>,
    pub recovery_wrapped: Option<String>,
    pub recovery_created_at: Option<i64>,
    pub backup_codes_left: i64,
}

/// A pending second-factor login.
#[derive(Debug, Clone)]
pub struct ChallengeRow {
    pub user_id: String,
    pub device_name: String,
    pub device_id: String,
    pub public_key: Option<String>,
    pub attempts: i64,
    pub expires_at: i64,
}

/// A verified second factor that still has to be spent atomically with the
/// challenge and the new session.
#[derive(Debug, Clone)]
pub enum SecondFactorProof {
    Totp(i64),
    BackupCode(String),
}

pub struct TwoFactorLogin<'a> {
    pub token_hash: &'a str,
    pub user_id: &'a str,
    pub now: i64,
    pub second_factor: SecondFactorProof,
    pub identity_pubkey: Option<&'a str>,
    pub public_key: Option<&'a str>,
    pub device_name: &'a str,
    pub device_id: &'a str,
    pub no_device: bool,
}

pub struct TwoFactorSession {
    pub token: String,
    pub session_id: String,
    pub device_id: String,
    pub new_device: bool,
    pub public_key_updated: bool,
}

/// `(id, chat_id, inviter_id, invitee_id, status)` for one `group_invites` row.
type GroupInviteRow = (String, String, String, String, GroupInviteStatus);

pub(crate) struct RatchetUpload<'a> {
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub session_id: &'a str,
    pub root_pubkey: &'a str,
    pub generation: u64,
    pub cert: &'a str,
    pub cert_expires_at: u64,
    pub keys: &'a [(String, String, String, u64)],
}

pub struct Db {
    conn: Mutex<Connection>,
    // Serialize snapshot construction/application across separate DB calls.
    pub(crate) group_snapshots: Mutex<()>,
    path: PathBuf,
}

impl Db {
    pub fn open(path: impl AsRef<Path>) -> DbResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| DbError::Invalid(format!("create dir {parent:?}: {e}")))?;
        }
        let conn = Connection::open(&path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let db = Self {
            conn: Mutex::new(conn),
            group_snapshots: Mutex::new(()),
            path,
        };
        db.migrate()?;
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> DbResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self {
            conn: Mutex::new(conn),
            group_snapshots: Mutex::new(()),
            path: PathBuf::from(":memory:"),
        };
        db.migrate()?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn migrate(&self) -> DbResult<()> {
        self.conn().pragma_update(None, "secure_delete", "ON")?;
        let mut conn = self.conn();
        // SQLite's built-in lower() only handles ASCII. Keep filtering before
        // LIMIT, without materializing the whole directory in Rust.
        conn.create_scalar_function(
            "search_lower",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8
                | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(ctx.get_raw(0).as_str()?.to_lowercase()),
        )?;
        conn.execute_batch(include_str!("policies.sql"))?;
        conn.execute_batch(include_str!("guests.sql"))?;
        conn.execute_batch(include_str!("lan_pair.sql"))?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS users (
                id           TEXT PRIMARY KEY,
                username     TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                created_at   INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL,
                public_key   TEXT,
                password_hash TEXT,
                is_server_admin INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS admin_user_bans (
                user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                banned_by TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                token      TEXT PRIMARY KEY,
                id         TEXT,
                user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                created_at INTEGER NOT NULL,
                device_name TEXT NOT NULL DEFAULT '',
                device_id  TEXT NOT NULL DEFAULT '',
                last_used_at INTEGER,
                expires_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS user_devices (
                device_id   TEXT PRIMARY KEY,
                user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                session_id  TEXT,
                device_name TEXT NOT NULL DEFAULT '',
                public_key  TEXT,
                created_at  INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_user_devices_user ON user_devices(user_id);

            CREATE TABLE IF NOT EXISTS invite_codes (
                code       TEXT PRIMARY KEY,
                created_by TEXT,
                max_uses   INTEGER NOT NULL DEFAULT 1,
                uses       INTEGER NOT NULL DEFAULT 0,
                expires_at INTEGER,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS chats (
                id              TEXT PRIMARY KEY,
                kind            TEXT NOT NULL,
                title           TEXT NOT NULL DEFAULT '',
                created_at      INTEGER NOT NULL,
                last_message_at INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS chat_members (
                chat_id   TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                joined_at INTEGER NOT NULL,
                role      TEXT NOT NULL DEFAULT 'member',
                PRIMARY KEY (chat_id, user_id)
            );

            CREATE TABLE IF NOT EXISTS group_invites (
                id           TEXT PRIMARY KEY,
                chat_id      TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                inviter_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                invitee_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                status       TEXT NOT NULL DEFAULT 'pending',
                created_at   INTEGER NOT NULL,
                responded_at INTEGER
            );
            -- At most one live invitation per (chat, invitee). Partial, so old
            -- declined/cancelled rows do not block a later invite.
            CREATE UNIQUE INDEX IF NOT EXISTS idx_group_invites_pending
                ON group_invites(chat_id, invitee_id) WHERE status = 'pending';
            CREATE INDEX IF NOT EXISTS idx_group_invites_invitee
                ON group_invites(invitee_id, status);

            CREATE TABLE IF NOT EXISTS messages (
                id                  TEXT PRIMARY KEY,
                chat_id             TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                sender_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                seq                 INTEGER NOT NULL,
                kind                TEXT NOT NULL,
                body                TEXT,
                media_id            TEXT,
                e2e_envelope        TEXT,
                created_at          INTEGER NOT NULL,
                deleted             INTEGER NOT NULL DEFAULT 0,
                reply_to_message_id TEXT,
                edited_at           INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_messages_chat_seq ON messages(chat_id, seq);

            CREATE TABLE IF NOT EXISTS message_reactions (
                message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                user_id    TEXT NOT NULL,
                emoji      TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (message_id, user_id)
            );
            CREATE INDEX IF NOT EXISTS idx_reactions_message ON message_reactions(message_id);

            CREATE TABLE IF NOT EXISTS media_blobs (
                media_id    TEXT PRIMARY KEY,
                message_id  TEXT NOT NULL,
                chat_id     TEXT NOT NULL,
                sender_id   TEXT NOT NULL,
                type        TEXT NOT NULL,
                mime        TEXT NOT NULL,
                size_bytes  INTEGER NOT NULL,
                tmp_path    TEXT NOT NULL,
                sha256      TEXT NOT NULL,
                status      TEXT NOT NULL,
                created_at  INTEGER NOT NULL,
                expires_at  INTEGER NOT NULL,
                width       INTEGER,
                height      INTEGER,
                duration_ms INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_media_expires ON media_blobs(expires_at);

            -- Resumable chunked uploads. The metadata is fixed at init; each
            -- chunk PUT only writes an opaque body plus its BLAKE3 hash.
            CREATE TABLE IF NOT EXISTS media_upload_sessions (
                upload_id     TEXT PRIMARY KEY,
                user_id       TEXT NOT NULL,
                session_id    TEXT,
                device_id     TEXT,
                message_id    TEXT NOT NULL,
                chat_id       TEXT NOT NULL,
                kind          TEXT NOT NULL,
                mime          TEXT NOT NULL,
                width         INTEGER,
                height        INTEGER,
                duration_ms   INTEGER,
                size_bytes    INTEGER NOT NULL,
                chunk_count   INTEGER NOT NULL,
                sha256        TEXT,
                blake3        TEXT,
                e2e_envelope  TEXT,
                reply_to_message_id TEXT,
                created_at    INTEGER NOT NULL,
                expires_at    INTEGER NOT NULL,
                completed_media_id TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_media_uploads_expires
                ON media_upload_sessions(expires_at);

            CREATE TABLE IF NOT EXISTS media_upload_chunks (
                upload_id    TEXT NOT NULL,
                chunk_index  INTEGER NOT NULL,
                size_bytes   INTEGER NOT NULL,
                blake3       TEXT NOT NULL,
                created_at   INTEGER NOT NULL,
                PRIMARY KEY (upload_id, chunk_index)
            );

            CREATE TABLE IF NOT EXISTS media_recipients (
                media_id    TEXT NOT NULL REFERENCES media_blobs(media_id) ON DELETE CASCADE,
                device_id   TEXT NOT NULL,
                user_id     TEXT NOT NULL,
                state       TEXT NOT NULL,
                delivered_at INTEGER,
                PRIMARY KEY (media_id, device_id)
            );
            -- NOTE: do NOT create `idx_media_recipients_device` here. On a
            -- pre-7.1 database this table has no `device_id` column yet, so the
            -- index would fail before `migrate_media_recipients_to_devices`.
            -- Indexes on migrated columns are created after their migration
            -- (see the end of `migrate`).

            CREATE TABLE IF NOT EXISTS avatars (
                avatar_id  TEXT PRIMARY KEY,
                owner_kind TEXT NOT NULL,
                owner_id   TEXT NOT NULL,
                bytes      BLOB NOT NULL,
                mime       TEXT NOT NULL,
                hash       TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_avatars_owner ON avatars(owner_kind, owner_id);
            "#,
        )?;

        // Migrate databases created before E2E existed. `CREATE TABLE IF NOT
        // EXISTS` does not add columns to an existing table, so do it explicitly.
        ensure_column(&conn, "users", "public_key", "TEXT")?;
        // Guest links are bound to the exact SFU call instance. Legacy rows
        // remain NULL and are intentionally unusable for a later instance.
        ensure_column(&conn, "call_guest_links", "call_instance", "TEXT")?;
        ensure_column(&conn, "messages", "e2e_envelope", "TEXT")?;
        // Chunked media stores the ciphertext BLAKE3 root for Range responses.
        ensure_column(&conn, "media_blobs", "blake3", "TEXT")?;
        // Stage 6A: replies, edits and reactions.
        ensure_column(&conn, "messages", "deleted", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "messages", "reply_to_message_id", "TEXT")?;
        ensure_column(&conn, "messages", "edited_at", "INTEGER")?;
        // Stage 5.5: group admins. Existing groups get their earliest member
        // promoted so an old database never ends up without an admin.
        ensure_column(
            &conn,
            "chat_members",
            "role",
            "TEXT NOT NULL DEFAULT 'member'",
        )?;
        ensure_group_admin_roles(&conn)?;
        // Stage 6B: account passwords, server admins, richer sessions, invites.
        ensure_column(&conn, "users", "password_hash", "TEXT")?;
        ensure_column(
            &conn,
            "users",
            "is_server_admin",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "sessions", "id", "TEXT")?;
        ensure_column(&conn, "sessions", "device_name", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "sessions", "last_used_at", "INTEGER")?;
        ensure_column(&conn, "sessions", "expires_at", "INTEGER")?;
        // Existing sessions held bearer tokens in plaintext. Keep a version
        // marker so the one-time migration can safely hash even 64-hex tokens,
        // which otherwise look identical to SHA-256 digests.
        ensure_column(
            &conn,
            "sessions",
            "token_hash_version",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        migrate_session_tokens_to_sha256(&mut conn)?;
        // Stage 7.1: one persistent key per installation.
        ensure_column(&conn, "sessions", "device_id", "TEXT NOT NULL DEFAULT ''")?;
        // Stage 7.3: avatars and pinned messages.
        ensure_column(&conn, "users", "avatar_id", "TEXT")?;
        ensure_column(&conn, "users", "avatar_hash", "TEXT")?;
        ensure_column(&conn, "chats", "pinned_message_id", "TEXT")?;
        ensure_column(&conn, "chats", "avatar_id", "TEXT")?;
        ensure_column(&conn, "chats", "avatar_hash", "TEXT")?;
        // Stage 8.1: profile bio and chat description.
        ensure_column(&conn, "users", "bio", "TEXT")?;
        ensure_column(&conn, "chats", "description", "TEXT")?;
        // Stage 8.2: read receipts and the personal “Saved messages” chat.
        ensure_column(
            &conn,
            "users",
            "read_receipts_enabled",
            "INTEGER NOT NULL DEFAULT 1",
        )?;
        ensure_column(
            &conn,
            "chat_members",
            "last_read_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // “Очистить историю” boundary must exist before any later `CREATE
        // INDEX` runs on an old database. It stores only a sequence number.
        ensure_column(
            &conn,
            "chat_members",
            "cleared_before_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        // Stage 8.3: personal blacklist and short-lived device sync bundles.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS blocked_users (
                 blocker_id TEXT NOT NULL,
                 blocked_id TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (blocker_id, blocked_id)
             );
             CREATE TABLE IF NOT EXISTS sync_bundles (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 bundle TEXT NOT NULL,
                 target_device_id TEXT,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_sync_bundles_user
                 ON sync_bundles(user_id, created_at DESC);",
        )?; // Stage 8.6: consumer invite links. Columns must exist before the
            // `idx_invites_created` index below runs on a very old database.
        ensure_column(&conn, "invite_codes", "label", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(
            &conn,
            "invite_codes",
            "revoked",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "users", "invited_by_code", "TEXT")?;
        ensure_column(&conn, "sync_bundles", "target_device_id", "TEXT")?;
        // Stage 8.7: one opaque push token per installation. The table is new,
        // so its index can be created in the same batch.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS device_push_tokens (
                 device_id  TEXT PRIMARY KEY,
                 user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 platform   TEXT NOT NULL,
                 token      TEXT NOT NULL,
                 sandbox    INTEGER NOT NULL DEFAULT 0,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_device_push_tokens_user
                 ON device_push_tokens(user_id);",
        )?;
        ensure_column(&conn, "device_push_tokens", "language", "TEXT")?;
        // Stage 11: browser (Service Worker) push subscriptions. One row per
        // browser endpoint; the unique index lets a re-subscribe of the same
        // installation update its keys instead of piling up duplicates.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_push_subscriptions (
                 id           TEXT PRIMARY KEY,
                 user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 device_id    TEXT NOT NULL,
                 endpoint     TEXT NOT NULL,
                 p256dh       TEXT NOT NULL,
                 auth         TEXT NOT NULL,
                 wake_only    INTEGER NOT NULL DEFAULT 0,
                 created_at   INTEGER NOT NULL,
                 last_seen_at INTEGER NOT NULL
             );
             CREATE UNIQUE INDEX IF NOT EXISTS idx_web_push_endpoint
                 ON web_push_subscriptions(endpoint);
             CREATE INDEX IF NOT EXISTS idx_web_push_user
                 ON web_push_subscriptions(user_id);",
        )?;
        ensure_column(
            &conn,
            "web_push_subscriptions",
            "wake_only",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "web_push_subscriptions",
            "retry_after_until",
            "INTEGER",
        )?;
        // Stage 10: TOTP 2FA, short-lived login challenges, administrator-issued
        // one-time recovery codes and the optional identity escrow. All tables
        // are new, so their indexes are safe to create in the same batch.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS user_security (
                 user_id            TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                 totp_secret        TEXT,
                 totp_enabled       INTEGER NOT NULL DEFAULT 0,
                 totp_last_step     INTEGER NOT NULL DEFAULT 0,
                 backup_mode        TEXT NOT NULL DEFAULT 'server',
                 identity_backup    TEXT,
                 recovery_auth_hash TEXT,
                 recovery_wrapped   TEXT,
                 recovery_created_at INTEGER,
                 updated_at         INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS totp_backup_codes (
                 user_id   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 code_hash TEXT NOT NULL,
                 used_at   INTEGER,
                 PRIMARY KEY (user_id, code_hash)
             );
             CREATE TABLE IF NOT EXISTS auth_challenges (
                 token_hash  TEXT PRIMARY KEY,
                 user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 device_name TEXT NOT NULL DEFAULT '',
                 device_id   TEXT NOT NULL DEFAULT '',
                 public_key  TEXT,
                 created_at  INTEGER NOT NULL,
                 expires_at  INTEGER NOT NULL,
                 attempts    INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_auth_challenges_expires
                 ON auth_challenges(expires_at);
             CREATE TABLE IF NOT EXISTS account_recovery_codes (
                 code_hash  TEXT PRIMARY KEY,
                 user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 created_by TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 used_at    INTEGER,
                 revoked    INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_account_recovery_user
                 ON account_recovery_codes(user_id, revoked);",
        )?;
        ensure_column(&conn, "user_security", "pending_totp_secret", "TEXT")?;
        ensure_column(&conn, "user_security", "recovery_session_id", "TEXT")?;
        ensure_column(
            &conn,
            "user_security",
            "recovery_version",
            "INTEGER NOT NULL DEFAULT 1",
        )?;
        ensure_column(
            &conn,
            "user_security",
            "recovery_revision",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        conn.execute_batch(recovery::MIGRATION)?;
        // Release 0.1.3: «Жалобы и предложения». `user_id` is NULL for anonymous
        // reports from the login screen; the index follows the table.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS feedback_reports (
                 id          TEXT PRIMARY KEY,
                 user_id     TEXT,
                 kind        TEXT NOT NULL,
                 text        TEXT NOT NULL,
                 contact     TEXT,
                 logs        TEXT,
                 platform    TEXT,
                 app_version TEXT,
                 client_ip   TEXT,
                 status      TEXT NOT NULL DEFAULT 'new',
                 created_at  INTEGER NOT NULL,
                 resolved_at INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_feedback_reports_created
                 ON feedback_reports(status, created_at);",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS developer_feedback (
                 id            TEXT PRIMARY KEY,
                 key_id        TEXT NOT NULL,
                 envelope_json TEXT NOT NULL,
                 status        TEXT NOT NULL DEFAULT 'new',
                 created_at    INTEGER NOT NULL,
                 resolved_at   INTEGER
             );
             CREATE INDEX IF NOT EXISTS idx_developer_feedback_status_created
                 ON developer_feedback(status, created_at);",
        )?;
        // Stage 12: channels, post comments and the built-in «Объявления узла»
        // Связи» feed. All columns are additive so an old database keeps
        // working; indexes on the new column follow the migrations.
        ensure_column(&conn, "chats", "is_channel", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "chats",
            "comments_enabled",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "chats", "is_official", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(&conn, "messages", "thread_root_id", "TEXT")?;
        // Delete-for-everyone tombstones: a monotonic per-chat stamp lets an
        // offline device learn about deletions of rows it already synced.
        ensure_column(&conn, "messages", "deleted_at", "INTEGER")?;
        // Rows deleted for everyone before this column existed never reached
        // devices that were offline at the time. Number them per chat (above the
        // chat's current maximum) so the first sync after the update delivers
        // each of them exactly once; new stamps are wall-clock values and are
        // therefore always larger than any backfilled number.
        conn.execute(
            "UPDATE messages
                SET deleted_at = numbered.base + numbered.rn
               FROM (SELECT m.id,
                            m.chat_id,
                            ROW_NUMBER() OVER (PARTITION BY m.chat_id ORDER BY m.id) AS rn,
                            COALESCE((SELECT MAX(m2.deleted_at) FROM messages m2
                                       WHERE m2.chat_id = m.chat_id), 0) AS base
                       FROM messages m
                      WHERE m.deleted = 1 AND m.deleted_at IS NULL) AS numbered
              WHERE messages.id = numbered.id",
            [],
        )?;
        ensure_column(&conn, "media_upload_sessions", "thread_root_id", "TEXT")?;
        ensure_column(&conn, "media_upload_sessions", "preview_media_id", "TEXT")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS message_views (
                 message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                 chat_id    TEXT NOT NULL,
                 user_id    TEXT NOT NULL,
                 viewed_at  INTEGER NOT NULL,
                 PRIMARY KEY (message_id, user_id)
             );
             CREATE INDEX IF NOT EXISTS idx_message_views_chat
                 ON message_views(chat_id, message_id);
             CREATE INDEX IF NOT EXISTS idx_messages_thread
                 ON messages(chat_id, thread_root_id, seq);
             -- Tombstone cursor: `deleted_at > ?` per chat, oldest first.
             CREATE INDEX IF NOT EXISTS idx_messages_chat_deleted
                 ON messages(chat_id, deleted_at);",
        )?;
        migrate_media_recipients_to_devices(&conn)?;
        backfill_session_ids(&conn)?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_id ON sessions(id);\n             CREATE INDEX IF NOT EXISTS idx_invites_created ON invite_codes(created_at);\n             -- Must run *after* the device_id migration above: on an old DB the\n             -- column only appears while rebuilding the table.\n             CREATE INDEX IF NOT EXISTS idx_media_recipients_device\n                 ON media_recipients(device_id, state);",
        )?;
        // Stage 1A: the first-run bootstrap token. Only the SHA-256 of the token
        // is stored; a redeemed row stays as an audit trail and cannot be used
        // again because `used_at` is no longer NULL.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS setup_tokens (\n                 token_hash TEXT PRIMARY KEY,\n                 created_at INTEGER NOT NULL,\n                 expires_at INTEGER NOT NULL,\n                 used_at    INTEGER\n             );",
        )?;
        // Stage 2A: federation peers, the idempotent inbox and the retrying
        // outbox. Everything is additive; an old database keeps working with
        // federation off.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS federation_peers (\n                 node_id       TEXT PRIMARY KEY,\n                 public_key    TEXT NOT NULL UNIQUE,\n                 fingerprint   TEXT NOT NULL,\n                 base_url      TEXT NOT NULL,\n                 node_name     TEXT NOT NULL,\n                 trust_state   TEXT NOT NULL DEFAULT 'tofu',\n                 created_at    INTEGER NOT NULL,\n                 updated_at    INTEGER NOT NULL,\n                 last_seen_at  INTEGER,\n                 last_error    TEXT\n             );\n             -- One address, one identity: a domain may never point at two keys.\n             CREATE UNIQUE INDEX IF NOT EXISTS idx_federation_peers_base_url\n                 ON federation_peers(base_url);\n             CREATE TABLE IF NOT EXISTS federation_inbox (\n                 id             INTEGER PRIMARY KEY AUTOINCREMENT,\n                 sender_node_id TEXT NOT NULL,\n                 event_id       TEXT NOT NULL,\n                 event_type     TEXT NOT NULL,\n                 created_at     INTEGER NOT NULL,\n                 payload_json   TEXT NOT NULL,\n                 received_at    INTEGER NOT NULL,\n                 UNIQUE(sender_node_id, event_id)\n             );\n             CREATE TABLE IF NOT EXISTS federation_outbox (\n                 event_id       TEXT NOT NULL,\n                 target_node_id TEXT NOT NULL,\n                 event_type     TEXT NOT NULL,\n                 payload_json   TEXT NOT NULL,\n                 status         TEXT NOT NULL DEFAULT 'pending',\n                 attempts       INTEGER NOT NULL DEFAULT 0,\n                 next_retry_at  INTEGER NOT NULL,\n                 last_error     TEXT,\n                 created_at     INTEGER NOT NULL,\n                 delivered_at   INTEGER,\n                 PRIMARY KEY (event_id, target_node_id)\n             );\n             CREATE INDEX IF NOT EXISTS idx_federation_outbox_due\n                 ON federation_outbox(status, next_retry_at);",
        )?;
        // Index existing queued messages too, without rewriting signed payloads.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_outbox_message
             ON federation_outbox(json_extract(payload_json, '$.message_id'))
             WHERE event_type IN ('dm.message','group.submit','group.fanout') AND json_valid(payload_json)",
        )?;
        // Stage 2B: federated direct messages. A remote contact is a shadow
        // `users` row (canonical username `<username>@<node_id>`, no password,
        // never able to log in) so chats, members, devices and messages keep
        // working unchanged. The registry below maps the remote identity to it.
        ensure_column(&conn, "users", "remote_node_id", "TEXT")?;
        // is_official: 1 = local announcements (legacy), 2 = signed community feed.
        // NULL message_id records history skipped on initial subscription.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS community_posts (
                external_id TEXT PRIMARY KEY,
                external_revision INTEGER NOT NULL,
                message_id TEXT UNIQUE REFERENCES messages(id) ON DELETE SET NULL
             );
             CREATE TRIGGER IF NOT EXISTS community_enroll AFTER INSERT ON users
             WHEN NEW.remote_node_id IS NULL BEGIN
                INSERT OR IGNORE INTO chat_members(chat_id,user_id,joined_at,role,last_read_seq)
                SELECT id, NEW.id, NEW.created_at, 'member',
                       COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=chats.id),0)
                FROM chats WHERE is_official=2;
             END;",
        )?;
        ensure_column(&conn, "media_blobs", "remote_node_id", "TEXT")?;
        ensure_column(&conn, "media_blobs", "remote_media_id", "TEXT")?;
        ensure_column(&conn, "media_blobs", "remote_blake3", "TEXT")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS remote_users (\n                 node_id      TEXT NOT NULL,\n                 username     TEXT NOT NULL,\n                 user_id      TEXT NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,\n                 display_name TEXT NOT NULL DEFAULT '',\n                 avatar_hash  TEXT,\n                 node_name    TEXT NOT NULL DEFAULT '',\n                 base_url     TEXT NOT NULL DEFAULT '',\n                 created_at   INTEGER NOT NULL,\n                 updated_at   INTEGER NOT NULL,\n                 PRIMARY KEY (node_id, username)\n             );\n             CREATE INDEX IF NOT EXISTS idx_remote_users_user\n                 ON remote_users(user_id);\n             CREATE INDEX IF NOT EXISTS idx_users_remote_node\n                 ON users(remote_node_id);",
        )?;
        // Stage 2C: cross-node nickname directory, message requests and the
        // proof-of-work replay memory. Additive and idempotent; an old database
        // keeps working with the feature switched off.
        ensure_column(&conn, "users", "discoverable", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "users",
            "dm_privacy",
            "TEXT NOT NULL DEFAULT 'everyone'",
        )?;
        // Stage 6: accepted node legal documents (ToS / Privacy Policy).
        ensure_column(
            &conn,
            "users",
            "legal_accepted_version",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "users", "legal_accepted_at", "INTEGER")?;
        // Legacy aggregate acceptance cannot prove separate choices. Never backfill it.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS legal_consents (
            user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            document TEXT NOT NULL, version INTEGER NOT NULL, accepted_at INTEGER NOT NULL,
            PRIMARY KEY(user_id, document, version)
        );",
        )?;
        ensure_column(&conn, "users", "perk_tier", "TEXT")?;
        ensure_column(&conn, "users", "perk_expires_at", "INTEGER")?;
        ensure_column(
            &conn,
            "chat_members",
            "request_state",
            "TEXT NOT NULL DEFAULT 'none'",
        )?;
        ensure_column(&conn, "chats", "request_pow", "TEXT")?;
        // Stage 2D: persistent zero-knowledge media store. `is_preview` marks
        // the encrypted thumbnail, `last_accessed_at` feeds future policies and
        // `deleted_reason` records why a blob was evicted (`quota`, `expired`,
        // `message_deleted`). Indexes on migrated columns follow the migration.
        ensure_column(
            &conn,
            "media_blobs",
            "is_preview",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "media_blobs", "last_accessed_at", "INTEGER")?;
        ensure_column(&conn, "media_blobs", "deleted_reason", "TEXT")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bridge_allowed_nodes (
                node_id TEXT PRIMARY KEY,
                label TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );",
        )?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_media_blobs_created
                 ON media_blobs(created_at);
             CREATE INDEX IF NOT EXISTS idx_media_blobs_storage
                 ON media_blobs(status, is_preview);",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS node_settings (\n                 key        TEXT PRIMARY KEY,\n                 value      TEXT NOT NULL,\n                 updated_at INTEGER NOT NULL\n             );\n             CREATE TABLE IF NOT EXISTS federation_directory_cache (\n                 node_id           TEXT NOT NULL,\n                 username          TEXT NOT NULL,\n                 display_name      TEXT NOT NULL DEFAULT '',\n                 avatar_hash       TEXT,\n                 node_name         TEXT NOT NULL DEFAULT '',\n                 node_public_key   TEXT NOT NULL,\n                 node_fingerprint  TEXT NOT NULL DEFAULT '',\n                 endpoints         TEXT NOT NULL DEFAULT '',\n                 canonical_address TEXT NOT NULL DEFAULT '',\n                 updated_at        INTEGER NOT NULL,\n                 expires_at        INTEGER NOT NULL,\n                 signature         TEXT NOT NULL,\n                 PRIMARY KEY (node_id, username)\n             );\n             CREATE INDEX IF NOT EXISTS idx_directory_expires\n                 ON federation_directory_cache(expires_at);\n             CREATE INDEX IF NOT EXISTS idx_directory_username\n                 ON federation_directory_cache(username);\n             -- One first-contact proof of work is accepted exactly once.\n             CREATE TABLE IF NOT EXISTS federation_pow_used (\n                 sender    TEXT NOT NULL,\n                 recipient TEXT NOT NULL,\n                 nonce     TEXT NOT NULL,\n                 used_at   INTEGER NOT NULL,\n                 PRIMARY KEY (sender, recipient, nonce)\n             );",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS federation_directory_snapshots (
                 node_id TEXT PRIMARY KEY,
                 updated_at INTEGER NOT NULL
             );",
        )?;
        // Stage 3A: federated groups owned by one node. `owner_node_id` is NULL
        // for every local chat, so the migration changes nothing until a group
        // actually gains a remote member. `key_epoch` counts membership
        // generations and is bumped on kick/leave (clients re-wrap per message).
        ensure_column(&conn, "chats", "owner_node_id", "TEXT")?;
        ensure_column(&conn, "chats", "key_epoch", "INTEGER NOT NULL DEFAULT 0")?;
        // No FK to chats: a removed projection must still reject old invites.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS group_revisions (
                chat_id TEXT NOT NULL, owner_node_id TEXT NOT NULL,
                revision INTEGER NOT NULL, key_epoch INTEGER NOT NULL,
                PRIMARY KEY (chat_id, owner_node_id)
            );",
        )?;
        // Stage 4A: portable identity, migration certificates and canonical
        // chat-id aliases created when a remote contact moves to a new node.
        ensure_column(&conn, "users", "identity_pubkey", "TEXT")?;
        ensure_column(
            &conn,
            "users",
            "migration_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "users", "migrated_to", "TEXT")?;
        ensure_column(&conn, "users", "migration_cert_json", "TEXT")?;
        ensure_column(&conn, "remote_users", "identity_pubkey", "TEXT")?;
        ensure_column(
            &conn,
            "remote_users",
            "migration_seq",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "federation_directory_cache",
            "identity_pubkey",
            "TEXT",
        )?;
        ensure_column(
            &conn,
            "federation_directory_cache",
            "migration_cert",
            "TEXT",
        )?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS federated_chat_aliases (\n                 canonical_chat_id TEXT PRIMARY KEY,\n                 local_chat_id     TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,\n                 created_at        INTEGER NOT NULL\n             );\n             CREATE INDEX IF NOT EXISTS idx_federated_chat_aliases_local\n                 ON federated_chat_aliases(local_chat_id);",
        )?;
        // Stage 3B: public device certificates and one-time prekeys. These
        // tables intentionally contain no private ratchet state.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS device_bundles (
                 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 device_id TEXT NOT NULL,
                 generation INTEGER NOT NULL,
                 cert TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 revoked_at INTEGER,
                 PRIMARY KEY (user_id, device_id, generation)
             );
             CREATE TABLE IF NOT EXISTS device_otk (
                 device_id TEXT NOT NULL,
                 generation INTEGER NOT NULL,
                 key_id TEXT NOT NULL,
                 public TEXT NOT NULL,
                 sig TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 claimed_by TEXT,
                 request_id TEXT,
                 claimed_at INTEGER,
                 PRIMARY KEY (device_id, generation, key_id),
                 UNIQUE (device_id, generation, claimed_by, request_id)
             );",
        )?;
        ensure_column(&conn, "device_otk", "claimed_at", "INTEGER")?;
        ensure_column(&conn, "device_bundles", "session_id", "TEXT")?;
        ensure_column(
            &conn,
            "chats",
            "crypto_mode",
            "TEXT NOT NULL DEFAULT 'legacy'",
        )?;
        ensure_column(&conn, "chats", "crypto_commit_hash", "TEXT")?;
        ensure_column(&conn, "chats", "crypto_cutover", "INTEGER")?;
        // Stage 3B PR5: durable ratchet transition and opaque event journal.
        // The format stays server-local so old clients need no DTO migration.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS crypto_commits (
                 chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                 epoch INTEGER NOT NULL,
                 commit_blob TEXT NOT NULL,
                 cutover INTEGER NOT NULL,
                 commit_hash TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY(chat_id, epoch)
             );
             CREATE TABLE IF NOT EXISTS crypto_approvals (
                 chat TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                 device TEXT NOT NULL, proposal TEXT NOT NULL, approval TEXT NOT NULL,
                 PRIMARY KEY(chat,device)
             );
             CREATE TABLE IF NOT EXISTS crypto_events (
                 chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                 seq INTEGER NOT NULL,
                 event_id TEXT NOT NULL,
                 sender TEXT NOT NULL,
                 epoch INTEGER NOT NULL,
                 class TEXT NOT NULL,
                 packet TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY(chat_id, seq),
                 UNIQUE(chat_id, event_id)
             );
             CREATE TRIGGER IF NOT EXISTS crypto_reject_legacy BEFORE INSERT ON messages
             WHEN NEW.kind <> 'system' AND EXISTS (SELECT 1 FROM chats WHERE id=NEW.chat_id AND crypto_mode='ratchet3')
             BEGIN SELECT RAISE(ABORT,'ratchet_event_required'); END;
             CREATE TABLE IF NOT EXISTS device_mailbox (
                 recipient TEXT NOT NULL,
                 generation INTEGER NOT NULL,
                 event_id TEXT NOT NULL,
                 packet TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY(recipient, generation, event_id)
             );",
        )?;
        ensure_column(&conn, "crypto_commits", "roster", "TEXT")?;
        // New-column indexes are created only after the additive migration.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_device_otk_available
                 ON device_otk(device_id, generation, expires_at)
                 WHERE claimed_by IS NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS idx_device_otk_unique_public
                 ON device_otk(public);
             CREATE INDEX IF NOT EXISTS idx_device_otk_quota ON device_otk(claimed_at);
             CREATE INDEX IF NOT EXISTS idx_device_bundle_session ON device_bundles(session_id);
             CREATE UNIQUE INDEX IF NOT EXISTS idx_device_bundle_generation ON device_bundles(device_id,generation);
             CREATE TRIGGER IF NOT EXISTS ratchet_revoke_pool AFTER UPDATE OF revoked_at ON device_bundles
             WHEN NEW.revoked_at IS NOT NULL BEGIN
               DELETE FROM device_otk WHERE device_id=NEW.device_id AND generation=NEW.generation AND claimed_by IS NULL;
             END;
             CREATE TRIGGER IF NOT EXISTS ratchet_remove_pool AFTER DELETE ON device_bundles BEGIN
               DELETE FROM device_otk WHERE device_id=OLD.device_id AND generation=OLD.generation;
             END;
             CREATE TRIGGER IF NOT EXISTS ratchet_logout AFTER DELETE ON sessions BEGIN
               UPDATE device_bundles SET revoked_at=unixepoch()*1000 WHERE session_id=OLD.id AND revoked_at IS NULL;
             END;
             CREATE TRIGGER IF NOT EXISTS ratchet_rebind AFTER UPDATE OF device_id ON sessions
             WHEN OLD.device_id IS NOT NEW.device_id BEGIN
               UPDATE device_bundles SET revoked_at=unixepoch()*1000 WHERE session_id=OLD.id AND revoked_at IS NULL;
             END;
             CREATE TRIGGER IF NOT EXISTS ratchet_device_deleted AFTER DELETE ON user_devices BEGIN
               UPDATE device_bundles SET revoked_at=unixepoch()*1000 WHERE device_id=OLD.device_id AND revoked_at IS NULL;
             END;
             CREATE TRIGGER IF NOT EXISTS ratchet_root_changed AFTER UPDATE OF identity_pubkey ON users
             WHEN OLD.identity_pubkey IS NOT NEW.identity_pubkey BEGIN
               UPDATE device_bundles SET revoked_at=unixepoch()*1000 WHERE user_id=OLD.id AND revoked_at IS NULL;
             END;",
        )?;
        Ok(())
    }

    // -- users ------------------------------------------------------------

    /// Only for human-entered recipients. Authentication and protocol identities
    /// must keep using the exact, case-sensitive lookup.
    pub fn lookup_local_recipient(&self, username: &str) -> DbResult<Option<UserDto>> {
        let name = username.trim();
        if name.is_empty() || name.contains('@') {
            return Ok(None);
        }
        if let Some(user) = self.find_user_by_username(name)? {
            return Ok(Some(user));
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, username, display_name, created_at, public_key, is_server_admin,
                    avatar_id, avatar_hash, bio, read_receipts_enabled, discoverable, dm_privacy,
                    legal_accepted_version, legal_accepted_at, perk_tier, perk_expires_at
             FROM users WHERE remote_node_id IS NULL AND search_lower(username) = ?1 LIMIT 2",
        )?;
        let mut rows = stmt.query_map([name.to_lowercase()], map_user)?;
        let first = rows.next().transpose()?;
        if rows.next().transpose()?.is_some() {
            return Ok(None);
        }
        Ok(first)
    }

    pub fn find_user_by_username(&self, username: &str) -> DbResult<Option<UserDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, username, display_name, created_at, public_key, is_server_admin,
                        avatar_id, avatar_hash, bio, read_receipts_enabled, discoverable, dm_privacy,
                        legal_accepted_version, legal_accepted_at, perk_tier, perk_expires_at
                 FROM users WHERE username = ?1",
                params![username],
                map_user,
            )
            .optional()?;
        Ok(row)
    }

    /// Account row plus its Argon2 PHC hash (`None` = legacy, passwordless user).
    pub fn find_account_by_username(
        &self,
        username: &str,
    ) -> DbResult<Option<(UserDto, Option<String>)>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, username, display_name, created_at, public_key, is_server_admin,
                        avatar_id, avatar_hash, bio, read_receipts_enabled, discoverable, dm_privacy,
                        legal_accepted_version, legal_accepted_at, password_hash, perk_tier, perk_expires_at
                 FROM users WHERE username = ?1",
                params![username],
                |r| Ok((map_user(r)?, r.get(14)?)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn user_by_id(&self, id: &str) -> DbResult<Option<UserDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, username, display_name, created_at, public_key, is_server_admin,
                        avatar_id, avatar_hash, bio, read_receipts_enabled, discoverable, dm_privacy,
                        legal_accepted_version, legal_accepted_at, perk_tier, perk_expires_at
                 FROM users WHERE id = ?1",
                params![id],
                map_user,
            )
            .optional()?;
        Ok(row)
    }

    pub fn is_admin_banned(&self, user_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM admin_user_bans WHERE user_id=?1)",
            [user_id],
            |r| r.get(0),
        )?)
    }

    pub fn admin_ban_user(&self, user_id: &str, actor_id: &str, now: i64) -> DbResult<bool> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let changed = tx.execute(
            "INSERT INTO admin_user_bans(user_id,banned_by,created_at)
             SELECT id,?2,?3 FROM users WHERE id=?1 AND remote_node_id IS NULL
             ON CONFLICT(user_id) DO UPDATE SET
                 banned_by=excluded.banned_by, created_at=excluded.created_at",
            params![user_id, actor_id, now],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        tx.execute("DELETE FROM sessions WHERE user_id=?1", [user_id])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn admin_unban_user(&self, user_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM admin_user_bans WHERE user_id=?1", [user_id])? > 0)
    }

    /// Trusted local creation (used to seed fixtures). Public registration
    /// must never create the first administrator, even across a concurrent reset.
    pub fn register_user(
        &self,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
        public_key: Option<&str>,
        invited_by_code: Option<&str>,
    ) -> DbResult<UserDto> {
        self.register_user_limited(
            username,
            display_name,
            password_hash,
            public_key,
            invited_by_code,
            None,
            None,
            true,
        )
    }

    /// Account creation with a hard maximum checked while holding the same
    /// SQLite transaction that inserts the row (prevents concurrent overrun).
    /// `legal_accepted_version` records the node documents accepted in the
    /// registration form (`0` = nothing accepted).
    #[allow(clippy::too_many_arguments)]
    pub fn register_user_limited(
        &self,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
        public_key: Option<&str>,
        invited_by_code: Option<&str>,
        max_users: Option<u32>,
        registration_version: Option<u32>,
        allow_local_bootstrap: bool,
    ) -> DbResult<UserDto> {
        self.register_user_limited_with_recovery(
            username,
            display_name,
            password_hash,
            public_key,
            invited_by_code,
            max_users,
            registration_version,
            allow_local_bootstrap,
            None,
        )
    }

    /// Create an account and its v2 strict recovery record in the same SQLite
    /// transaction. The supplied values are already validated/hashed by API.
    #[allow(clippy::too_many_arguments)]
    pub fn register_user_limited_with_recovery(
        &self,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
        public_key: Option<&str>,
        invited_by_code: Option<&str>,
        max_users: Option<u32>,
        registration_version: Option<u32>,
        allow_local_bootstrap: bool,
        recovery: Option<(&str, &str)>,
    ) -> DbResult<UserDto> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let taken: Option<String> = tx
            .query_row(
                "SELECT id FROM users WHERE username = ?1",
                params![username],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(DbError::Invalid("username_taken".into()));
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM users WHERE remote_node_id IS NULL",
            [],
            |r| r.get(0),
        )?;
        if max_users.is_some_and(|max| count >= i64::from(max)) {
            return Err(DbError::Invalid("max_users_reached".into()));
        }
        if count == 0 && !allow_local_bootstrap {
            return Err(DbError::Invalid("setup_required".into()));
        }
        let is_admin = allow_local_bootstrap && count == 0;
        // Recheck after password hashing, inside the account transaction. Bootstrap
        // and internal creation (None) have no registration form.
        let legal = crate::policies::current_legal(&tx)?.public_view();
        let legal_accepted_version = registration_version.unwrap_or_default();
        if registration_version.is_some()
            && (legal.require_acceptance || legal_accepted_version != 0)
            && legal.version != legal_accepted_version
        {
            return Err(DbError::Invalid("legal_version_mismatch".into()));
        }
        let now = now_ms();
        let legal_accepted_at = (legal_accepted_version > 0).then_some(now);
        let user = UserDto {
            id: uuid::Uuid::new_v4().to_string(),
            username: username.to_string(),
            display_name: display_name
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(username)
                .to_string(),
            created_at: now,
            public_key: public_key.map(|s| s.to_string()),
            is_server_admin: is_admin,
            avatar_id: None,
            avatar_hash: None,
            bio: None,
            read_receipts_enabled: true,
            discoverable: false,
            dm_privacy: messeger_shared::DM_PRIVACY_EVERYONE.to_string(),
            legal_accepted_version,
            legal_accepted_at,
            perk_tier: None,
            perk_expires_at: None,
        };
        tx.execute(
            "INSERT INTO users
                (id, username, display_name, created_at, last_seen_at, public_key,
                 password_hash, is_server_admin, invited_by_code,
                 legal_accepted_version, legal_accepted_at)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                user.id,
                user.username,
                user.display_name,
                user.created_at,
                user.public_key,
                password_hash,
                i64::from(user.is_server_admin),
                invited_by_code,
                i64::from(legal_accepted_version),
                legal_accepted_at,
            ],
        )?;
        if legal_accepted_at.is_some() {
            Self::record_checks(&tx, &user.id, &legal, now)?;
        }
        if let Some((auth_hash, wrapped)) = recovery {
            tx.execute(
                "INSERT INTO user_security
                    (user_id, backup_mode, recovery_auth_hash, recovery_wrapped,
                     recovery_version, recovery_revision, recovery_created_at, updated_at)
                 VALUES (?1, 'strict', ?2, ?3, 2, 1, ?4, ?4)",
                params![user.id, auth_hash, wrapped, now],
            )?;
        }
        tx.commit()?;
        Ok(user)
    }

    fn record_checks(
        conn: &Connection,
        user_id: &str,
        legal: &crate::policies::Legal,
        now: i64,
    ) -> DbResult<()> {
        let checks = legal.required_checks();
        for (document, accepted) in [
            ("terms", checks.terms),
            ("privacy", checks.privacy),
            ("processing", checks.processing),
        ] {
            if accepted {
                conn.execute(
                    "INSERT INTO legal_consents(user_id, document, version, accepted_at)
                    VALUES (?1, ?2, ?3, ?4) ON CONFLICT(user_id, document, version) DO NOTHING",
                    params![user_id, document, legal.version, now],
                )?;
            }
        }
        Ok(())
    }

    /// Record acceptance of the current node legal documents.
    pub fn accept_legal(&self, user_id: &str, version: u32) -> DbResult<bool> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let legal = crate::policies::current_legal(&tx)?.public_view();
        if legal.version != version || version == 0 {
            return Ok(false);
        }
        let now = now_ms();
        let changed = tx.execute(
            "UPDATE users SET legal_accepted_version=?1, legal_accepted_at=?2 WHERE id=?3",
            params![i64::from(version), now, user_id],
        )?;
        if changed > 0 {
            Self::record_checks(&tx, user_id, &legal, now)?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Store a new Argon2 hash for an existing account.
    pub fn set_password_hash(&self, user_id: &str, password_hash: &str) -> DbResult<()> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user_id],
        )?;
        if changed == 0 {
            return Err(DbError::NotFound("user not found".into()));
        }
        Ok(())
    }

    /// Publish a new identity key. Returns `true` when an existing different key
    /// was actually replaced (peers need a rotation warning).
    pub fn update_public_key(&self, user_id: &str, public_key: &str) -> DbResult<bool> {
        let conn = self.conn();
        let current: Option<Option<String>> = conn
            .query_row(
                "SELECT public_key FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Err(DbError::NotFound("user not found".into()));
        };
        if current.as_deref() == Some(public_key) {
            return Ok(false);
        }
        let rotated = current.is_some();
        conn.execute(
            "UPDATE users SET public_key = ?1 WHERE id = ?2",
            params![public_key, user_id],
        )?;
        Ok(rotated)
    }

    pub fn count_users(&self) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM users WHERE remote_node_id IS NULL",
            [],
            |r| r.get(0),
        )?)
    }

    // -- federated (shadow) users ----------------------------------------

    /// The remote node a local `users` row acts as a shadow for.
    pub fn remote_node_id_for_user(&self, user_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT remote_node_id FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Registry row of a shadow user, if `user_id` is one.
    pub fn remote_user_row(&self, user_id: &str) -> DbResult<Option<RemoteUserRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT node_id, username, user_id, display_name, avatar_hash, node_name, base_url,
                        identity_pubkey, migration_seq
                   FROM remote_users WHERE user_id = ?1",
                params![user_id],
                map_remote_user,
            )
            .optional()?)
    }

    /// Registry row of a shadow user by its real home node and plain username.
    pub fn remote_user_by_handle(
        &self,
        node_id: &str,
        username: &str,
    ) -> DbResult<Option<RemoteUserRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT node_id, username, user_id, display_name, avatar_hash, node_name, base_url,
                        identity_pubkey, migration_seq
                   FROM remote_users WHERE node_id = ?1 AND username = ?2",
                params![node_id, username],
                map_remote_user,
            )
            .optional()?)
    }

    /// Registry row pinned to a portable identity public key.
    pub fn remote_user_by_identity(
        &self,
        identity_pubkey: &str,
    ) -> DbResult<Option<RemoteUserRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT node_id, username, user_id, display_name, avatar_hash, node_name, base_url,
                        identity_pubkey, migration_seq
                   FROM remote_users WHERE identity_pubkey = ?1 LIMIT 1",
                params![identity_pubkey],
                map_remote_user,
            )
            .optional()?)
    }

    /// Create or refresh the shadow `users` row and its `remote_users` registry
    /// entry. The canonical login name is `<username>@<node_id>`: it can never
    /// collide with a real account (`@` is not allowed in usernames) and makes
    /// the remote identity visible in every chat/member query unchanged.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_remote_user(
        &self,
        node_id: &str,
        username: &str,
        display_name: &str,
        avatar_hash: Option<&str>,
        node_name: &str,
        base_url: &str,
        now: i64,
    ) -> DbResult<UserDto> {
        self.ensure_remote_user_with_identity(
            node_id,
            username,
            display_name,
            avatar_hash,
            node_name,
            base_url,
            now,
            None,
            0,
        )
    }

    /// Stage 4A variant of [`Self::ensure_remote_user`] that pins the portable
    /// `identity_pubkey` on first sight and advances `migration_seq`. A peer
    /// trying to silently swap an already pinned identity is rejected with
    /// `federation_identity_changed`; migration itself must go through a
    /// signed migration certificate path.
    #[allow(clippy::too_many_arguments)]
    pub fn ensure_remote_user_with_identity(
        &self,
        node_id: &str,
        username: &str,
        display_name: &str,
        avatar_hash: Option<&str>,
        node_name: &str,
        base_url: &str,
        now: i64,
        identity_pubkey: Option<&str>,
        migration_seq: i64,
    ) -> DbResult<UserDto> {
        let display = display_name.trim();
        let display = if display.is_empty() {
            username
        } else {
            display
        };
        let user_id = {
            let conn = self.conn();
            let tx = conn.unchecked_transaction()?;
            let existing: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT user_id, identity_pubkey FROM remote_users
                      WHERE node_id = ?1 AND username = ?2",
                    params![node_id, username],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let id = match existing {
                Some((id, pinned)) => {
                    if let (Some(old), Some(new)) = (pinned.as_deref(), identity_pubkey) {
                        if !old.is_empty() && old != new {
                            return Err(DbError::Invalid("federation_identity_changed".into()));
                        }
                    }
                    tx.execute(
                        "UPDATE remote_users
                            SET display_name = ?3, avatar_hash = COALESCE(?4, avatar_hash),
                                node_name = ?5, base_url = ?6, updated_at = ?7,
                                identity_pubkey = COALESCE(identity_pubkey, ?8),
                                migration_seq = CASE WHEN ?9 > migration_seq THEN ?9 ELSE migration_seq END
                          WHERE node_id = ?1 AND username = ?2",
                        params![
                            node_id,
                            username,
                            display,
                            avatar_hash,
                            node_name,
                            base_url,
                            now,
                            identity_pubkey,
                            migration_seq
                        ],
                    )?;
                    tx.execute(
                        "UPDATE users
                            SET display_name = ?2, avatar_hash = COALESCE(?3, avatar_hash),
                                identity_pubkey = COALESCE(identity_pubkey, ?4),
                                migration_seq = CASE WHEN ?5 > migration_seq THEN ?5 ELSE migration_seq END
                          WHERE id = ?1",
                        params![id, display, avatar_hash, identity_pubkey, migration_seq],
                    )?;
                    id
                }
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let canonical = format!("{username}@{node_id}");
                    tx.execute(
                        "INSERT INTO users
                            (id, username, display_name, created_at, last_seen_at, remote_node_id,
                             identity_pubkey, migration_seq)
                         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)",
                        params![
                            id,
                            canonical,
                            display,
                            now,
                            node_id,
                            identity_pubkey,
                            migration_seq.max(0)
                        ],
                    )?;
                    tx.execute(
                        "INSERT INTO remote_users
                            (node_id, username, user_id, display_name, avatar_hash, node_name,
                             base_url, created_at, updated_at, identity_pubkey, migration_seq)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10)",
                        params![
                            node_id,
                            username,
                            id,
                            display,
                            avatar_hash,
                            node_name,
                            base_url,
                            now,
                            identity_pubkey,
                            migration_seq.max(0)
                        ],
                    )?;
                    id
                }
            };
            tx.commit()?;
            id
        };
        // The transaction guard is gone: `user_by_id` may lock again.
        self.user_by_id(&user_id)?
            .ok_or_else(|| DbError::NotFound("shadow user vanished".into()))
    }

    /// Stage 4A: local account's portable identity state.
    pub fn user_identity(&self, user_id: &str) -> DbResult<Option<UserIdentityRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT identity_pubkey, migration_seq, migrated_to, migration_cert_json
                   FROM users WHERE id = ?1",
                params![user_id],
                |r| {
                    Ok(UserIdentityRow {
                        identity_pubkey: r.get(0)?,
                        migration_seq: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                        migrated_to: r.get(2)?,
                        migration_cert_json: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Bind (or idempotently confirm) the portable identity public key of a
    /// local account. An already different key is rejected.
    pub fn bind_user_identity(
        &self,
        user_id: &str,
        identity_pubkey: &str,
    ) -> DbResult<UserIdentityRow> {
        let conn = self.conn();
        let current: Option<Option<String>> = conn
            .query_row(
                "SELECT identity_pubkey FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Err(DbError::NotFound("user not found".into()));
        };
        if let Some(existing) = current {
            if !existing.is_empty() && existing != identity_pubkey {
                return Err(DbError::Invalid("identity_already_bound".into()));
            }
        }
        conn.execute(
            "UPDATE users SET identity_pubkey = ?2 WHERE id = ?1",
            params![user_id, identity_pubkey],
        )?;
        drop(conn);
        self.user_identity(user_id)?
            .ok_or_else(|| DbError::NotFound("user not found".into()))
    }

    /// Old node records that this account migrated out with a signed cert.
    pub fn set_user_migrated_out(
        &self,
        user_id: &str,
        migrated_to: &str,
        migration_seq: i64,
        migration_cert_json: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE users
                SET migrated_to = ?2,
                    migration_seq = CASE WHEN ?3 > migration_seq THEN ?3 ELSE migration_seq END,
                    migration_cert_json = ?4
              WHERE id = ?1",
            params![user_id, migrated_to, migration_seq, migration_cert_json],
        )?;
        Ok(())
    }

    /// New node records an incoming migration certificate for a local account.
    pub fn record_migration_in(
        &self,
        user_id: &str,
        identity_pubkey: &str,
        migration_seq: i64,
        migration_cert_json: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE users
                SET identity_pubkey = ?2,
                    migration_seq = CASE WHEN ?3 > migration_seq THEN ?3 ELSE migration_seq END,
                    migration_cert_json = ?4
              WHERE id = ?1",
            params![user_id, identity_pubkey, migration_seq, migration_cert_json],
        )?;
        Ok(())
    }

    /// Remove every stored device of a shadow user (used before applying the
    /// device list of a migrated account).
    pub fn clear_devices_for_user(&self, user_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM user_devices WHERE user_id = ?1",
            params![user_id],
        )?;
        Ok(())
    }

    /// Rebind an existing shadow user row to its migrated home node/username,
    /// preserving its `user_id` so every chat, member and history row follows.
    #[allow(clippy::too_many_arguments)]
    pub fn rebind_remote_identity(
        &self,
        user_id: &str,
        new_node_id: &str,
        new_username: &str,
        display_name: Option<&str>,
        avatar_hash: Option<&str>,
        node_name: &str,
        base_url: &str,
        identity_pubkey: &str,
        migration_seq: i64,
        now: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let old: Option<(String, String, String, Option<String>, i64)> = tx
            .query_row(
                "SELECT node_id, username, display_name, avatar_hash, migration_seq
                   FROM remote_users WHERE user_id = ?1",
                params![user_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    ))
                },
            )
            .optional()?;
        let Some((old_node, old_username, old_display, old_avatar, old_seq)) = old else {
            return Err(DbError::NotFound("remote user not found".into()));
        };
        let conflict: Option<String> = tx
            .query_row(
                "SELECT user_id FROM remote_users WHERE node_id = ?1 AND username = ?2",
                params![new_node_id, new_username],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(other) = conflict {
            if other != user_id {
                return Err(DbError::Invalid("remote_user_conflict".into()));
            }
        }
        let final_display = display_name
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or(old_display);
        let final_avatar = avatar_hash
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or(old_avatar);
        let next_seq = old_seq.max(migration_seq);
        if old_node != new_node_id || old_username != new_username {
            tx.execute(
                "DELETE FROM remote_users WHERE user_id = ?1",
                params![user_id],
            )?;
            tx.execute(
                "INSERT INTO remote_users
                    (node_id, username, user_id, display_name, avatar_hash, node_name, base_url,
                     created_at, updated_at, identity_pubkey, migration_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10)",
                params![
                    new_node_id,
                    new_username,
                    user_id,
                    final_display,
                    final_avatar,
                    node_name,
                    base_url,
                    now,
                    identity_pubkey,
                    next_seq
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE remote_users
                    SET display_name = ?2, avatar_hash = COALESCE(?3, avatar_hash),
                        node_name = ?4, base_url = ?5, updated_at = ?6,
                        identity_pubkey = ?7, migration_seq = ?8
                  WHERE user_id = ?1",
                params![
                    user_id,
                    final_display,
                    avatar_hash,
                    node_name,
                    base_url,
                    now,
                    identity_pubkey,
                    next_seq
                ],
            )?;
        }
        let canonical = format!("{new_username}@{new_node_id}");
        tx.execute(
            "UPDATE users
                SET username = ?2, remote_node_id = ?3, display_name = ?4,
                    avatar_hash = COALESCE(?5, avatar_hash),
                    identity_pubkey = ?6, migration_seq = ?7
              WHERE id = ?1",
            params![
                user_id,
                canonical,
                new_node_id,
                final_display,
                avatar_hash,
                identity_pubkey,
                next_seq
            ],
        )?;
        tx.execute(
            "UPDATE chat_members
                SET request_state = 'none'
              WHERE user_id = ?1 AND request_state <> 'none'",
            params![user_id],
        )?;
        tx.execute(
            "UPDATE chats SET request_pow = NULL
              WHERE id IN (SELECT chat_id FROM chat_members WHERE user_id = ?1)",
            params![user_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Active direct chats between a local user who is migrating away and
    /// local interlocutors on this node (`request_state = 'none'` on both
    /// sides). Returns `(chat_id, local_peer_user_id)` pairs.
    pub fn active_local_direct_chats(&self, user_id: &str) -> DbResult<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT c.id, peer.user_id
               FROM chats c
               JOIN chat_members me ON me.chat_id = c.id AND me.user_id = ?1
               JOIN chat_members peer ON peer.chat_id = c.id AND peer.user_id <> ?1
               JOIN users u ON u.id = peer.user_id AND u.remote_node_id IS NULL
              WHERE c.kind = 'direct'
                AND me.request_state = 'none'
                AND peer.request_state = 'none'
                AND (SELECT COUNT(*) FROM chat_members m WHERE m.chat_id = c.id) = 2
              ORDER BY c.last_message_at DESC, c.id ASC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Federated group projections where this local user is still a member.
    pub fn federated_group_chats_for_user(&self, user_id: &str) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT c.id FROM chats c
               JOIN chat_members cm ON cm.chat_id = c.id AND cm.user_id = ?1
              WHERE c.kind = 'group' AND c.owner_node_id IS NOT NULL
              ORDER BY c.id ASC",
        )?;
        let rows = stmt.query_map(params![user_id], |r| r.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Move one chat membership row from a local account to its new remote
    /// shadow, preserving read marks and history. Returns `true` when a row was
    /// actually moved (so repeated migration notifications stay idempotent).
    pub fn transfer_chat_member(
        &self,
        chat_id: &str,
        from_user_id: &str,
        to_user_id: &str,
    ) -> DbResult<bool> {
        if from_user_id == to_user_id {
            return Ok(false);
        }
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let row: Option<(i64, String, i64, i64)> = tx
            .query_row(
                "SELECT joined_at, role, last_read_seq, cleared_before_seq
                   FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, from_user_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((joined_at, role, last_read_seq, cleared_before_seq)) = row else {
            return Ok(false);
        };
        tx.execute(
            "INSERT OR REPLACE INTO chat_members
                (chat_id, user_id, joined_at, role, request_state, last_read_seq, cleared_before_seq)
             VALUES (?1, ?2, ?3, ?4, 'none', ?5, ?6)",
            params![
                chat_id,
                to_user_id,
                joined_at,
                role,
                last_read_seq,
                cleared_before_seq
            ],
        )?;
        tx.execute(
            "DELETE FROM chat_members WHERE chat_id = ?1 AND user_id = ?2 AND user_id <> ?3",
            params![chat_id, from_user_id, to_user_id],
        )?;
        tx.execute(
            "UPDATE chats SET request_pow = NULL WHERE id = ?1",
            params![chat_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Map a canonical federated chat id to the existing local chat row that
    /// carries its history after a contact migration.
    pub fn local_chat_for_alias(&self, canonical_chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT local_chat_id FROM federated_chat_aliases WHERE canonical_chat_id = ?1",
                params![canonical_chat_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_federated_chat_alias(
        &self,
        canonical_chat_id: &str,
        local_chat_id: &str,
        now: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO federated_chat_aliases (canonical_chat_id, local_chat_id, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(canonical_chat_id) DO UPDATE SET
                local_chat_id = excluded.local_chat_id,
                created_at = excluded.created_at",
            params![canonical_chat_id, local_chat_id, now],
        )?;
        Ok(())
    }

    /// Direct chat between two members regardless of the chat's id.
    pub fn direct_chat_between(&self, a: &str, b: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT c.id FROM chats c
                 JOIN chat_members m1 ON m1.chat_id = c.id AND m1.user_id = ?1
                 JOIN chat_members m2 ON m2.chat_id = c.id AND m2.user_id = ?2
                 WHERE c.kind = 'direct'
                   AND (SELECT COUNT(*) FROM chat_members m3 WHERE m3.chat_id = c.id) = 2
                 LIMIT 1",
                params![a, b],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Remember (or refresh) one device of a remote person. The stored device id
    /// is namespaced with the node id, so a hostile peer cannot hijack a local
    /// device row through `publish_device_key`'s upsert-by-device-id.
    pub fn upsert_remote_device(
        &self,
        user_id: &str,
        node_id: &str,
        device_id: &str,
        device_name: &str,
        public_key: &str,
    ) -> DbResult<()> {
        let device_id = device_id.trim();
        if device_id.is_empty() || public_key.trim().is_empty() {
            return Ok(());
        }
        let stored = format!("{node_id}/{device_id}");
        self.publish_device_key(user_id, &stored, "", device_name, public_key)?;
        Ok(())
    }

    /// Canonical cross-node identity of a user: `<username>@<node_id>`. For a
    /// shadow row the stored username already is that string.
    pub fn canonical_user_handle(
        &self,
        user_id: &str,
        own_node_id: &str,
    ) -> DbResult<Option<String>> {
        let conn = self.conn();
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT username, remote_node_id FROM users WHERE id = ?1",
                params![user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(username, remote)| match remote {
            Some(_) => username,
            None => format!("{username}@{own_node_id}"),
        }))
    }

    /// Home node of a federated direct chat, if it has a remote member.
    pub fn chat_remote_node(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT u.remote_node_id
                   FROM chat_members cm JOIN users u ON u.id = cm.user_id
                  WHERE cm.chat_id = ?1 AND u.remote_node_id IS NOT NULL
                  LIMIT 1",
                params![chat_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// `(shadow_user_id, node_id)` of the remote member of a federated chat.
    pub fn chat_remote_member(&self, chat_id: &str) -> DbResult<Option<(String, String)>> {
        let conn = self.conn();
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT u.id, u.remote_node_id
                   FROM chat_members cm JOIN users u ON u.id = cm.user_id
                  WHERE cm.chat_id = ?1 AND u.remote_node_id IS NOT NULL
                  LIMIT 1",
                params![chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.and_then(|(id, node)| node.map(|node| (id, node))))
    }

    /// `true` once the node has an administrator, i.e. first-run setup is done.
    /// An old database whose first account predates the flag counts as set up
    /// only when that account actually holds the role.
    pub fn has_server_admin(&self) -> DbResult<bool> {
        let conn = self.conn();
        let admins: i64 = conn.query_row(
            "SELECT COUNT(*) FROM users WHERE is_server_admin = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(admins > 0)
    }

    // -- first-run bootstrap token ----------------------------------------

    /// Store a freshly issued bootstrap token, invalidating every previous
    /// unused one so exactly one setup link is live at a time.
    pub fn replace_setup_token(
        &self,
        token_hash: &str,
        created_at: i64,
        expires_at: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        tx.execute("DELETE FROM setup_tokens WHERE used_at IS NULL", [])?;
        tx.execute(
            "INSERT INTO setup_tokens (token_hash, created_at, expires_at)
             VALUES (?1, ?2, ?3)",
            params![token_hash, created_at, expires_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    // Compare fixed-length hashes in memory, including inside the claim transaction.
    // The table holds at most one live and one consumed bootstrap record.
    fn lookup_setup(conn: &Connection, hash: &str) -> DbResult<Option<(i64, Option<i64>)>> {
        let mut stmt = conn.prepare("SELECT token_hash, expires_at, used_at FROM setup_tokens")?;
        let mut rows = stmt.query([])?;
        let mut found = None;
        while let Some(row) = rows.next()? {
            let stored: String = row.get(0)?;
            if crate::security::constant_time_eq(stored.as_bytes(), hash.as_bytes()) {
                found = Some((row.get(1)?, row.get(2)?));
            }
        }
        Ok(found)
    }

    /// Why a bootstrap token cannot be redeemed (`None` = usable). The returned
    /// codes are stable: `setup_token_invalid`, `setup_token_expired`,
    /// `setup_token_used`.
    pub fn setup_token_problem(
        &self,
        token_hash: &str,
        now: i64,
    ) -> DbResult<Option<&'static str>> {
        let conn = self.conn();
        let row = Self::lookup_setup(&conn, token_hash)?;
        Ok(match row {
            None => Some("setup_token_invalid"),
            Some((_, Some(_))) => Some("setup_token_used"),
            Some((expires_at, None)) if expires_at <= now => Some("setup_token_expired"),
            Some(_) => None,
        })
    }

    /// Atomically redeem a bootstrap token and create the node administrator.
    ///
    /// Everything happens in one transaction: either the administrator exists
    /// and the token is burnt, or nothing changes. A node that already has an
    /// administrator can never be claimed again, even with a leaked token.
    pub fn claim_setup(
        &self,
        token_hash: &str,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
        public_key: Option<&str>,
        now: i64,
    ) -> DbResult<UserDto> {
        self.claim_setup_with_recovery(
            token_hash,
            username,
            display_name,
            password_hash,
            public_key,
            now,
            None,
        )
    }

    /// Claim bootstrap and persist the required v2 recovery material atomically
    /// with administrator creation and one-time-token consumption.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_setup_with_recovery(
        &self,
        token_hash: &str,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
        public_key: Option<&str>,
        now: i64,
        recovery: Option<(&str, &str)>,
    ) -> DbResult<UserDto> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let admins: i64 = tx.query_row(
            "SELECT COUNT(*) FROM users WHERE is_server_admin = 1",
            [],
            |r| r.get(0),
        )?;
        if admins > 0 {
            return Err(DbError::Invalid("already_setup".into()));
        }
        let token = Self::lookup_setup(&tx, token_hash)?;
        match token {
            None => return Err(DbError::Invalid("setup_token_invalid".into())),
            Some((_, Some(_))) => return Err(DbError::Invalid("setup_token_used".into())),
            Some((expires_at, None)) if expires_at <= now => {
                return Err(DbError::Invalid("setup_token_expired".into()))
            }
            Some(_) => {}
        }
        let taken: Option<String> = tx
            .query_row(
                "SELECT id FROM users WHERE username = ?1",
                params![username],
                |r| r.get(0),
            )
            .optional()?;
        if taken.is_some() {
            return Err(DbError::Invalid("username_taken".into()));
        }
        let user = UserDto {
            id: uuid::Uuid::new_v4().to_string(),
            username: username.to_string(),
            display_name: display_name
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(username)
                .to_string(),
            created_at: now,
            public_key: public_key.map(|value| value.to_string()),
            is_server_admin: true,
            avatar_id: None,
            avatar_hash: None,
            bio: None,
            read_receipts_enabled: true,
            discoverable: false,
            dm_privacy: messeger_shared::DM_PRIVACY_EVERYONE.to_string(),
            legal_accepted_version: 0,
            legal_accepted_at: None,
            perk_tier: None,
            perk_expires_at: None,
        };
        tx.execute(
            "INSERT INTO users
                (id, username, display_name, created_at, last_seen_at, public_key,
                 password_hash, is_server_admin)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, 1)",
            params![
                user.id,
                user.username,
                user.display_name,
                user.created_at,
                user.public_key,
                password_hash,
            ],
        )?;
        if let Some((auth_hash, wrapped)) = recovery {
            tx.execute(
                "INSERT INTO user_security
                    (user_id, backup_mode, recovery_auth_hash, recovery_wrapped,
                     recovery_version, recovery_revision, recovery_created_at, updated_at)
                 VALUES (?1, 'strict', ?2, ?3, 2, 1, ?4, ?4)",
                params![user.id, auth_hash, wrapped, now],
            )?;
        }
        tx.execute(
            "UPDATE setup_tokens SET used_at = ?2 WHERE token_hash = ?1",
            params![token_hash, now],
        )?;
        tx.execute(
            "DELETE FROM setup_tokens WHERE used_at IS NULL AND token_hash <> ?1",
            params![token_hash],
        )?;
        tx.commit()?;
        Ok(user)
    }

    pub fn get_or_create_user(&self, username: &str) -> DbResult<UserDto> {
        Ok(self.upsert_user(username, None)?.0)
    }

    /// Create the user or refresh their published identity key.
    ///
    /// Returns `(user, key_changed)`; `key_changed` lets the login handler notify
    /// peers when the same nickname comes back from a freshly generated profile.
    pub fn upsert_user(
        &self,
        username: &str,
        public_key: Option<&str>,
    ) -> DbResult<(UserDto, bool)> {
        if let Some(mut user) = self.find_user_by_username(username)? {
            if let Some(key) = public_key {
                if user.public_key.as_deref() != Some(key) {
                    // Publish/rotate. Only replacing an existing *different* key is a
                    // real rotation worth warning peers about; NULL -> key is just the
                    // first E2E-capable login of a pre-E2E profile.
                    let rotated = user.public_key.is_some();
                    let conn = self.conn();
                    conn.execute(
                        "UPDATE users SET public_key = ?1 WHERE id = ?2",
                        params![key, user.id],
                    )?;
                    user.public_key = Some(key.to_string());
                    return Ok((user, rotated));
                }
            }
            return Ok((user, false));
        }
        let user = UserDto {
            id: uuid::Uuid::new_v4().to_string(),
            username: username.to_string(),
            display_name: username.to_string(),
            created_at: now_ms(),
            public_key: public_key.map(|s| s.to_string()),
            is_server_admin: false,
            avatar_id: None,
            avatar_hash: None,
            bio: None,
            read_receipts_enabled: true,
            discoverable: false,
            dm_privacy: messeger_shared::DM_PRIVACY_EVERYONE.to_string(),
            legal_accepted_version: 0,
            legal_accepted_at: None,
            perk_tier: None,
            perk_expires_at: None,
        };
        let conn = self.conn();
        conn.execute(
            "INSERT INTO users (id, username, display_name, created_at, last_seen_at, public_key)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![
                user.id,
                user.username,
                user.display_name,
                user.created_at,
                user.public_key
            ],
        )?;
        Ok((user, false))
    }

    /// Create a session and return `(token, session_id)`. A separate random `id`
    /// is stored so the UI can address a device without ever seeing the token.
    /// The session is bound to a persistent `device_id` (generated for legacy
    /// callers that do not send one).
    pub fn create_session(
        &self,
        user_id: &str,
        device_id: &str,
        device_name: &str,
    ) -> DbResult<(String, String)> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let session_id = uuid::Uuid::new_v4().to_string();
        let device_id = match device_id.trim() {
            "" => uuid::Uuid::new_v4().to_string(),
            value => value.to_string(),
        };
        let now = now_ms();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO sessions
                (token, id, user_id, created_at, device_name, device_id, last_used_at, expires_at,
                 token_hash_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?4, ?7, 1)",
            params![
                session_token_hash(&token),
                session_id,
                user_id,
                now,
                device_name.trim(),
                device_id,
                now + SESSION_TTL_MS
            ],
        )?;
        conn.execute(
            "UPDATE users SET last_seen_at = ?1 WHERE id = ?2",
            params![now, user_id],
        )?;
        Ok((token, session_id))
    }

    /// Map a secret token to `(user_id, session_id, device_id)` while it is valid.
    pub fn session_identity(&self, token: &str) -> DbResult<Option<(String, String, String)>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT user_id, id, device_id FROM sessions
                 WHERE token = ?1 AND (expires_at IS NULL OR expires_at > ?2)",
                params![session_token_hash(token), now_ms()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Resolve the device behind a session id, if any.
    pub fn session_device(&self, session_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT device_id FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(row.filter(|id| !id.trim().is_empty()))
    }

    /// Display name bound to a session (used when it repairs its device key).
    pub fn session_device_name(&self, session_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT device_name FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    /// How many live sessions still use this device (a device may log in twice).
    pub fn sessions_for_device(&self, device_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE device_id = ?1
             AND (expires_at IS NULL OR expires_at > ?2)",
            params![device_id, now_ms()],
            |r| r.get(0),
        )?)
    }

    pub fn user_by_token(&self, token: &str) -> DbResult<Option<UserDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT u.id, u.username, u.display_name, u.created_at, u.public_key,
                        u.is_server_admin, u.avatar_id, u.avatar_hash, u.bio,
                        u.read_receipts_enabled, u.discoverable, u.dm_privacy,
                        u.legal_accepted_version, u.legal_accepted_at, u.perk_tier, u.perk_expires_at
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token = ?1 AND (s.expires_at IS NULL OR s.expires_at > ?2)",
                params![session_token_hash(token), now_ms()],
                map_user,
            )
            .optional()?;
        Ok(row)
    }

    /// Bump `last_used_at` for a request-authenticated token.
    pub fn touch_session(&self, token: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE sessions SET last_used_at = ?1 WHERE token = ?2",
            params![now_ms(), session_token_hash(token)],
        )?;
        Ok(())
    }

    pub fn list_sessions(&self, user_id: &str, current_id: &str) -> DbResult<Vec<SessionInfo>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.device_name, s.created_at, s.last_used_at, s.expires_at,
                    d.public_key
             FROM sessions s
             LEFT JOIN user_devices d
               ON d.device_id = s.device_id AND d.user_id = s.user_id
             WHERE s.user_id = ?1 AND (s.expires_at IS NULL OR s.expires_at > ?2)
             ORDER BY s.created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id, now_ms()], |r| {
                let id: String = r.get(0)?;
                let public_key: Option<String> = r.get(5)?;
                Ok(SessionInfo {
                    is_current: id == current_id,
                    id,
                    device_name: r.get(1)?,
                    created_at: r.get(2)?,
                    last_used_at: r.get(3)?,
                    expires_at: r.get(4)?,
                    has_e2e_key: public_key.is_some_and(|k| !k.trim().is_empty()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Delete one session owned by `user_id`. Returns the session id on success.
    pub fn revoke_session(&self, user_id: &str, session_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND id = ?2",
            params![user_id, session_id],
        )?;
        Ok((changed > 0).then(|| session_id.to_string()))
    }

    /// Ids of every other session of the user (used to close them one by one so
    /// each device's pending media is cleaned up as well).
    pub fn other_session_ids(&self, user_id: &str, keep_id: &str) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id FROM sessions WHERE user_id = ?1 AND id <> ?2
             AND (expires_at IS NULL OR expires_at > ?3)",
        )?;
        let ids = stmt
            .query_map(params![user_id, keep_id, now_ms()], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    // -- invite codes ------------------------------------------------------

    pub fn create_invite(
        &self,
        code: &str,
        created_by: Option<&str>,
        max_uses: i64,
        expires_at: Option<i64>,
        label: &str,
    ) -> DbResult<InviteCodeInfo> {
        let created_at = now_ms();
        let max_uses = max_uses.max(1);
        let conn = self.conn();
        conn.execute(
            "INSERT INTO invite_codes
                (code, created_by, max_uses, uses, expires_at, created_at, label, revoked)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, 0)",
            params![
                code,
                created_by,
                max_uses,
                expires_at,
                created_at,
                label.trim()
            ],
        )?;
        Ok(InviteCodeInfo {
            code: code.to_string(),
            created_by: created_by.map(|s| s.to_string()),
            max_uses,
            uses: 0,
            expires_at,
            created_at,
            label: label.trim().to_string(),
            revoked: false,
            invite_url: String::new(),
            deep_link: String::new(),
        })
    }

    pub fn list_invites(&self) -> DbResult<Vec<InviteCodeInfo>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT code, created_by, max_uses, uses, expires_at, created_at, label, revoked
             FROM invite_codes ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(InviteCodeInfo {
                    code: r.get(0)?,
                    created_by: r.get(1)?,
                    max_uses: r.get(2)?,
                    uses: r.get(3)?,
                    expires_at: r.get(4)?,
                    created_at: r.get(5)?,
                    label: r.get(6)?,
                    revoked: r.get::<_, i64>(7)? != 0,
                    invite_url: String::new(),
                    deep_link: String::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `None` = usable; otherwise a human reason the UI can show inline.
    pub fn invite_problem(&self, code: &str, now: i64) -> DbResult<Option<String>> {
        let conn = self.conn();
        let row: Option<(i64, i64, Option<i64>, i64)> = conn
            .query_row(
                "SELECT max_uses, uses, expires_at, revoked FROM invite_codes WHERE code = ?1",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((max_uses, uses, expires_at, revoked)) = row else {
            return Ok(Some("Ссылка-приглашение не найдена".into()));
        };
        if revoked != 0 {
            return Ok(Some("Ссылка-приглашение отозвана".into()));
        }
        if expires_at.map(|ts| ts <= now).unwrap_or(false) {
            return Ok(Some("Срок действия ссылки истёк".into()));
        }
        if uses >= max_uses {
            return Ok(Some("Ссылка уже использована".into()));
        }
        Ok(None)
    }

    /// Mark an invite as revoked. Returns `false` for an unknown code.
    pub fn revoke_invite(&self, code: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE invite_codes SET revoked = 1 WHERE code = ?1",
            params![code],
        )?;
        Ok(changed > 0)
    }

    // -- feedback ---------------------------------------------------------

    pub fn insert_feedback(
        &self,
        id: &str,
        user_id: Option<&str>,
        req: &FeedbackRequest,
        client_ip: &str,
        now: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO feedback_reports
                 (id, user_id, kind, text, contact, logs, platform, app_version, client_ip,
                  status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'new', ?10)",
            params![
                id,
                user_id,
                req.kind.as_str(),
                req.text,
                req.contact,
                req.logs,
                req.platform,
                req.app_version,
                client_ip,
                now
            ],
        )?;
        Ok(())
    }

    /// Newest first; unresolved reports before resolved ones.
    pub fn list_feedback(&self, limit: i64) -> DbResult<Vec<FeedbackReportDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT f.id, f.kind, f.text, f.contact, f.logs, f.platform, f.app_version,
                    f.user_id, u.username, f.status, f.created_at, f.resolved_at
             FROM feedback_reports f LEFT JOIN users u ON u.id = f.user_id
             ORDER BY (f.status = 'new') DESC, f.created_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], |r| {
                let kind: String = r.get(1)?;
                Ok(FeedbackReportDto {
                    id: r.get(0)?,
                    kind: FeedbackKind::parse(&kind).unwrap_or(FeedbackKind::Bug),
                    text: r.get(2)?,
                    contact: r.get(3)?,
                    logs: r.get(4)?,
                    platform: r.get(5)?,
                    app_version: r.get(6)?,
                    user_id: r.get(7)?,
                    username: r.get(8)?,
                    status: r.get(9)?,
                    created_at: r.get(10)?,
                    resolved_at: r.get(11)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_feedback_status(&self, id: &str, status: &str, now: i64) -> DbResult<bool> {
        let conn = self.conn();
        let resolved_at = (status == "resolved").then_some(now);
        let changed = conn.execute(
            "UPDATE feedback_reports SET status = ?2, resolved_at = ?3 WHERE id = ?1",
            params![id, status, resolved_at],
        )?;
        Ok(changed > 0)
    }

    /// Store only the encrypted developer-feedback envelope. Expired rows are
    /// removed before enforcing the hard inbox cap.
    pub fn insert_developer_feedback(
        &self,
        envelope: &DeveloperFeedbackEnvelope,
    ) -> DbResult<Option<String>> {
        const HARD_CAP: i64 = 2_000;
        const MAX_BYTES: i64 = 256 * 1024 * 1024;

        let now = now_ms();
        let serialized = serde_json::to_string(envelope)
            .map_err(|error| DbError::Invalid(format!("serialize developer feedback: {error}")))?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        purge_mailbox(&tx, now)?;
        // All validated envelope fields are ASCII, so SQLite LENGTH counts bytes here.
        let (count, bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(envelope_json)), 0) FROM developer_feedback",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count >= HARD_CAP || bytes + serialized.len() as i64 > MAX_BYTES {
            tx.commit()?;
            return Ok(None);
        }

        let id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO developer_feedback
                 (id, key_id, envelope_json, status, created_at, resolved_at)
             VALUES (?1, ?2, ?3, 'new', ?4, NULL)",
            params![id, envelope.kid, serialized, now],
        )?;
        tx.commit()?;
        Ok(Some(id))
    }

    /// Return developer feedback newest-first, with unresolved rows first.
    pub fn list_developer_feedback(
        &self,
        limit: usize,
        offset: usize,
    ) -> DbResult<Vec<DeveloperFeedbackRecord>> {
        self.purge_expired_developer_feedback()?;
        let limit = limit.clamp(1, 200) as i64;
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, key_id, envelope_json, status, created_at, resolved_at
             FROM developer_feedback
             ORDER BY status ASC, created_at DESC, id DESC
             LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit, offset], map_developer_feedback)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(DbError::from)
    }

    pub fn set_developer_feedback_status(
        &self,
        id: &str,
        status: DeveloperFeedbackStatus,
    ) -> DbResult<bool> {
        let conn = self.conn();
        purge_mailbox(&conn, now_ms())?;
        let status_text = match status {
            DeveloperFeedbackStatus::New => "new",
            DeveloperFeedbackStatus::Resolved => "resolved",
        };
        let resolved_at = (status == DeveloperFeedbackStatus::Resolved).then(now_ms);
        let changed = conn.execute(
            "UPDATE developer_feedback SET status = ?2, resolved_at = ?3 WHERE id = ?1",
            params![id, status_text, resolved_at],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_developer_feedback(&self, id: &str) -> DbResult<bool> {
        let conn = self.conn();
        purge_mailbox(&conn, now_ms())?;
        let changed = conn.execute("DELETE FROM developer_feedback WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn purge_expired_developer_feedback(&self) -> DbResult<()> {
        purge_mailbox(&self.conn(), now_ms())
    }

    pub fn admin_users(&self) -> DbResult<Vec<AdminUserDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.display_name, u.created_at, u.invited_by_code,
                    u.is_server_admin, COALESCE(s.totp_enabled, 0),
                    COALESCE(s.backup_mode, 'server'),
                    EXISTS(SELECT 1 FROM admin_user_bans b WHERE b.user_id = u.id)
             FROM users u LEFT JOIN user_security s ON s.user_id = u.id
             WHERE u.remote_node_id IS NULL
             ORDER BY u.created_at ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let mode: String = r.get(7)?;
                Ok(AdminUserDto {
                    user_id: r.get(0)?,
                    username: r.get(1)?,
                    display_name: r.get(2)?,
                    created_at: r.get(3)?,
                    invited_by_code: r.get(4)?,
                    is_server_admin: r.get(5)?,
                    totp_enabled: r.get::<_, i64>(6)? != 0,
                    backup_mode: if mode == "strict" {
                        messeger_shared::RecoveryMode::Strict
                    } else {
                        messeger_shared::RecoveryMode::Server
                    },
                    banned: r.get::<_, i64>(8)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -- security: 2FA, identity escrow, recovery -------------------------

    fn ensure_security_row(conn: &Connection, user_id: &str) -> DbResult<()> {
        conn.execute(
            "INSERT OR IGNORE INTO user_security (user_id, updated_at) VALUES (?1, ?2)",
            params![user_id, now_ms()],
        )?;
        Ok(())
    }

    pub fn security_row(&self, user_id: &str) -> DbResult<SecurityRow> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT totp_secret, totp_enabled, totp_last_step, backup_mode,
                        identity_backup, recovery_auth_hash, recovery_wrapped,
                        recovery_created_at,
                        (SELECT COUNT(*) FROM totp_backup_codes c
                          WHERE c.user_id = s.user_id AND c.used_at IS NULL),
                        pending_totp_secret, recovery_session_id, recovery_version, recovery_revision
                 FROM user_security s WHERE s.user_id = ?1",
                params![user_id],
                |r| {
                    let mode: String = r.get(3)?;
                    Ok(SecurityRow {
                        totp_secret: r.get(0)?,
                        totp_enabled: r.get::<_, i64>(1)? != 0,
                        totp_last_step: r.get(2)?,
                        backup_mode: if mode == "strict" {
                            messeger_shared::RecoveryMode::Strict
                        } else {
                            messeger_shared::RecoveryMode::Server
                        },
                        identity_backup: r.get(4)?,
                        recovery_auth_hash: r.get(5)?,
                        recovery_wrapped: r.get(6)?,
                        recovery_created_at: r.get(7)?,
                        backup_codes_left: r.get(8)?,
                        pending_totp_secret: r.get(9)?,
                        recovery_session_id: r.get(10)?,
                        recovery_version: r.get(11)?,
                        recovery_revision: r.get(12)?,
                    })
                },
            )
            .optional()?;
        Ok(row.unwrap_or_default())
    }

    /// Store a freshly generated (not yet enabled) TOTP secret.
    pub fn set_totp_secret(&self, user_id: &str, sealed: &str) -> DbResult<()> {
        let conn = self.conn();
        Self::ensure_security_row(&conn, user_id)?;
        conn.execute(
            "UPDATE user_security SET pending_totp_secret = ?2, updated_at = ?3 WHERE user_id = ?1",
            params![user_id, sealed, now_ms()],
        )?;
        Ok(())
    }

    /// Turn TOTP on. The caller stores the code consumed for confirmation so a
    /// replay of that same code cannot log in later.
    pub fn enable_totp(
        &self,
        user_id: &str,
        sealed: &str,
        last_step: i64,
        hashes: &[String],
    ) -> DbResult<bool> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let changed = tx.execute(
            "UPDATE user_security SET totp_enabled = 1, totp_last_step = ?2,
                    totp_secret = pending_totp_secret, pending_totp_secret = NULL, updated_at = ?3
             WHERE user_id = ?1 AND pending_totp_secret = ?4",
            params![user_id, last_step, now_ms(), sealed],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        Self::write_backup_codes(&tx, user_id, hashes)?;
        tx.commit()?;
        Ok(true)
    }

    /// Turn TOTP off and wipe both the secret and the backup codes.
    pub fn disable_totp(&self, user_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE user_security SET totp_secret = NULL, pending_totp_secret = NULL, totp_enabled = 0,
                    totp_last_step = 0, updated_at = ?2 WHERE user_id = ?1",
            params![user_id, now_ms()],
        )?;
        conn.execute(
            "DELETE FROM totp_backup_codes WHERE user_id = ?1",
            params![user_id],
        )?;
        Ok(())
    }

    /// Anti-replay: accept a TOTP step only if it is newer than the last one
    /// already used by this account.
    pub fn consume_totp_step(&self, user_id: &str, step: i64) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE user_security SET totp_last_step = ?2, updated_at = ?3
             WHERE user_id = ?1 AND totp_last_step < ?2",
            params![user_id, step, now_ms()],
        )?;
        Ok(changed > 0)
    }

    /// Replace the whole backup-code set (issuing a new batch invalidates old).
    pub fn replace_backup_codes(&self, user_id: &str, hashes: &[String]) -> DbResult<()> {
        let conn = self.conn();
        Self::ensure_security_row(&conn, user_id)?;
        Self::write_backup_codes(&conn, user_id, hashes)
    }

    fn write_backup_codes(conn: &Connection, user_id: &str, hashes: &[String]) -> DbResult<()> {
        conn.execute(
            "DELETE FROM totp_backup_codes WHERE user_id = ?1",
            params![user_id],
        )?;
        for hash in hashes {
            conn.execute(
                "INSERT INTO totp_backup_codes (user_id, code_hash) VALUES (?1, ?2)",
                params![user_id, hash],
            )?;
        }
        Ok(())
    }

    /// Check a backup code without spending it (the atomic login does the spend).
    pub fn has_unused_backup_code(&self, user_id: &str, hash: &str) -> DbResult<bool> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM totp_backup_codes
                           WHERE user_id = ?1 AND code_hash = ?2 AND used_at IS NULL)",
            params![user_id, hash],
            |r| r.get(0),
        )?)
    }

    /// Consume one backup code. Returns `false` when it is unknown or used.
    pub fn take_backup_code(&self, user_id: &str, hash: &str, now: i64) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE totp_backup_codes SET used_at = ?3
             WHERE user_id = ?1 AND code_hash = ?2 AND used_at IS NULL",
            params![user_id, hash, now],
        )?;
        Ok(changed > 0)
    }

    /// Only the first server-mode upload may populate escrow.
    pub fn set_identity_backup(&self, user_id: &str, sealed: &str) -> DbResult<bool> {
        let conn = self.conn();
        Self::ensure_security_row(&conn, user_id)?;
        let changed = conn.execute(
            "UPDATE user_security SET identity_backup = ?2, updated_at = ?3
             WHERE user_id = ?1 AND backup_mode = 'server' AND identity_backup IS NULL",
            params![user_id, sealed, now_ms()],
        )?;
        Ok(changed == 1)
    }

    pub fn identity_backup(&self, user_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT identity_backup FROM user_security WHERE user_id = ?1",
                params![user_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_backup_mode(
        &self,
        user_id: &str,
        mode: messeger_shared::RecoveryMode,
    ) -> DbResult<()> {
        let conn = self.conn();
        Self::ensure_security_row(&conn, user_id)?;
        let raw = match mode {
            messeger_shared::RecoveryMode::Server => "server",
            messeger_shared::RecoveryMode::Strict => "strict",
        };
        conn.execute(
            "UPDATE user_security SET backup_mode = ?2,
                    identity_backup = CASE WHEN ?2 = 'strict' THEN NULL ELSE identity_backup END,
                    updated_at = ?3 WHERE user_id = ?1",
            params![user_id, raw, now_ms()],
        )?;
        Ok(())
    }

    pub fn set_recovery_key(
        &self,
        user_id: &str,
        auth_hash: &str,
        wrapped: &str,
        now: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        Self::ensure_security_row(&conn, user_id)?;
        conn.execute(
            "UPDATE user_security SET recovery_auth_hash = ?2, recovery_wrapped = ?3,
                    recovery_created_at = ?4, recovery_session_id = NULL, updated_at = ?4 WHERE user_id = ?1",
            params![user_id, auth_hash, wrapped, now],
        )?;
        Ok(())
    }

    /// Reserve the verified key and change the password together. A lost response
    /// can only be retried against the same key, attempt and password hash.
    pub fn begin_key_recovery(
        &self,
        user_id: &str,
        auth_hash: &str,
        previous: Option<&str>,
        password_hash: &str,
    ) -> DbResult<String> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let attempt = uuid::Uuid::new_v4().to_string();
        let changed = tx.execute(
            "UPDATE user_security SET recovery_session_id = ?4, updated_at = ?5
             WHERE user_id = ?1 AND recovery_auth_hash = ?2 AND recovery_session_id IS ?3
               AND (?3 IS NULL OR EXISTS (SELECT 1 FROM users WHERE id = ?1 AND password_hash = ?6))",
            params![user_id, auth_hash, previous, attempt, now_ms(), password_hash],
        )?;
        if changed == 0 {
            return Err(DbError::Invalid("recovery changed".into()));
        }
        if previous.is_none() {
            tx.execute(
                "UPDATE users SET password_hash = ?2 WHERE id = ?1",
                params![user_id, password_hash],
            )?;
        }
        tx.commit()?;
        Ok(attempt)
    }

    pub fn bind_key_recovery(&self, user_id: &str, attempt: &str, token: &str) -> DbResult<()> {
        let conn = self.conn();
        let token_hash = session_token_hash(token);
        let changed = conn.execute(
            "UPDATE user_security SET recovery_session_id =
                (SELECT id FROM sessions WHERE user_id = ?1 AND token = ?3)
             WHERE user_id = ?1 AND recovery_session_id = ?2
               AND EXISTS (SELECT 1 FROM sessions WHERE user_id = ?1 AND token = ?3)",
            params![user_id, attempt, token_hash],
        )?;
        if changed == 0 {
            return Err(DbError::Invalid("recovery changed".into()));
        }
        Ok(())
    }

    pub fn clear_recovery_key(&self, user_id: &str) -> DbResult<()> {
        self.clear_recovery_for_session(user_id, None)
    }

    fn clear_recovery_for_session(&self, user_id: &str, session_id: Option<&str>) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE user_security SET recovery_auth_hash = NULL, recovery_wrapped = NULL,
                    recovery_created_at = NULL, recovery_session_id = NULL, updated_at = ?2
             WHERE user_id = ?1 AND ((?3 IS NULL AND backup_mode='server') OR recovery_session_id = ?3)",
            params![user_id, now_ms(), session_id],
        )?;
        Ok(())
    }

    /// One pending 2FA login challenge, keyed by `sha256(challenge_token)`.
    pub fn create_challenge(
        &self,
        token_hash: &str,
        user_id: &str,
        device_name: &str,
        device_id: &str,
        public_key: Option<&str>,
        ttl_ms: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        let now = now_ms();
        conn.execute(
            "DELETE FROM auth_challenges WHERE expires_at <= ?1",
            params![now],
        )?;
        conn.execute(
            "INSERT INTO auth_challenges
                (token_hash, user_id, device_name, device_id, public_key, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                token_hash,
                user_id,
                device_name,
                device_id,
                public_key,
                now,
                now + ttl_ms
            ],
        )?;
        Ok(())
    }

    pub fn challenge(&self, token_hash: &str, now: i64) -> DbResult<Option<ChallengeRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT user_id, device_name, device_id, public_key, attempts, expires_at
                 FROM auth_challenges WHERE token_hash = ?1 AND expires_at > ?2",
                params![token_hash, now],
                |r| {
                    Ok(ChallengeRow {
                        user_id: r.get(0)?,
                        device_name: r.get(1)?,
                        device_id: r.get(2)?,
                        public_key: r.get(3)?,
                        attempts: r.get(4)?,
                        expires_at: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn bump_challenge_attempts(&self, token_hash: &str) -> DbResult<i64> {
        let conn = self.conn();
        conn.execute(
            "UPDATE auth_challenges SET attempts = attempts + 1 WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok(conn.query_row(
            "SELECT attempts FROM auth_challenges WHERE token_hash = ?1",
            params![token_hash],
            |r| r.get(0),
        )?)
    }

    pub fn delete_challenge(&self, token_hash: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM auth_challenges WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok(())
    }

    /// Spend the challenge and second factor, apply the identity binding and
    /// create the session in one SQLite transaction. Validation happens before
    /// any mutation, so `identity_already_bound` leaves the challenge, TOTP step
    /// and backup code untouched. Concurrent replays lose on the conditional
    /// DELETE/UPDATE and roll back.
    pub fn complete_two_factor_login(&self, req: TwoFactorLogin<'_>) -> DbResult<TwoFactorSession> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let session_id = uuid::Uuid::new_v4().to_string();
        let device_id = match req.device_id.trim() {
            "" => uuid::Uuid::new_v4().to_string(),
            value => value.to_string(),
        };
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // 1. Re-validate the one-time challenge under the write lock.
        let challenge_user: Option<String> = tx
            .query_row(
                "SELECT user_id FROM auth_challenges WHERE token_hash = ?1 AND expires_at > ?2",
                params![req.token_hash, req.now],
                |r| r.get(0),
            )
            .optional()?;
        if challenge_user.as_deref() != Some(req.user_id) {
            return Err(DbError::Invalid("challenge_consumed".into()));
        }

        // 2. Re-check that the verified factor is still unused.
        let factor_ready: bool = match &req.second_factor {
            SecondFactorProof::Totp(step) => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM user_security
                                WHERE user_id = ?1 AND totp_enabled = 1 AND totp_last_step < ?2)",
                params![req.user_id, step],
                |r| r.get(0),
            )?,
            SecondFactorProof::BackupCode(hash) => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM totp_backup_codes
                                WHERE user_id = ?1 AND code_hash = ?2 AND used_at IS NULL)",
                params![req.user_id, hash],
                |r| r.get(0),
            )?,
        };
        if !factor_ready {
            return Err(DbError::Invalid("second_factor_used".into()));
        }

        // 3. Validate the portable identity binding before spending anything.
        let identity_pubkey = req
            .identity_pubkey
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(pubkey) = identity_pubkey {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT identity_pubkey FROM users WHERE id = ?1",
                    params![req.user_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if existing
                .as_deref()
                .is_some_and(|current| !current.is_empty() && current != pubkey)
            {
                return Err(DbError::Invalid("identity_already_bound".into()));
            }
        }

        // 4. Spend the challenge and the second factor.
        let challenge_deleted = tx.execute(
            "DELETE FROM auth_challenges WHERE token_hash = ?1 AND expires_at > ?2",
            params![req.token_hash, req.now],
        )?;
        if challenge_deleted != 1 {
            return Err(DbError::Invalid("challenge_consumed".into()));
        }
        let factor_spent = match &req.second_factor {
            SecondFactorProof::Totp(step) => tx.execute(
                "UPDATE user_security SET totp_last_step = ?2, updated_at = ?3
                 WHERE user_id = ?1 AND totp_enabled = 1 AND totp_last_step < ?2",
                params![req.user_id, step, req.now],
            )?,
            SecondFactorProof::BackupCode(hash) => tx.execute(
                "UPDATE totp_backup_codes SET used_at = ?3
                 WHERE user_id = ?1 AND code_hash = ?2 AND used_at IS NULL",
                params![req.user_id, hash, req.now],
            )?,
        };
        if factor_spent != 1 {
            return Err(DbError::Invalid("second_factor_used".into()));
        }

        // 5. Bind the portable identity and publish the missing device key.
        if let Some(pubkey) = identity_pubkey {
            let bound = tx.execute(
                "UPDATE users SET identity_pubkey = ?2
                 WHERE id = ?1 AND (identity_pubkey IS NULL OR identity_pubkey = '' OR identity_pubkey = ?2)",
                params![req.user_id, pubkey],
            )?;
            if bound != 1 {
                return Err(DbError::Invalid("identity_already_bound".into()));
            }
        }
        let current_public: Option<String> = tx
            .query_row(
                "SELECT public_key FROM users WHERE id = ?1",
                params![req.user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let supplied_public = req
            .public_key
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let public_key_updated = current_public.is_none() && supplied_public.is_some();
        if public_key_updated {
            tx.execute(
                "UPDATE users SET public_key = ?2 WHERE id = ?1",
                params![req.user_id, supplied_public],
            )?;
        }

        // 6. Create the session and its device row.
        tx.execute(
            "INSERT INTO sessions
                (token, id, user_id, created_at, device_name, device_id, last_used_at, expires_at,
                 token_hash_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?4, ?7, 1)",
            params![
                session_token_hash(&token),
                session_id,
                req.user_id,
                req.now,
                req.device_name.trim(),
                device_id,
                req.now + SESSION_TTL_MS
            ],
        )?;
        tx.execute(
            "UPDATE users SET last_seen_at = ?1 WHERE id = ?2",
            params![req.now, req.user_id],
        )?;
        let mut new_device = false;
        if !req.no_device {
            let existed: bool = tx
                .query_row(
                    "SELECT 1 FROM user_devices WHERE device_id = ?1 AND user_id = ?2",
                    params![device_id, req.user_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            tx.execute(
                "INSERT INTO user_devices
                    (device_id, user_id, session_id, device_name, public_key, created_at, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(device_id) DO UPDATE SET
                    user_id = excluded.user_id,
                    session_id = excluded.session_id,
                    device_name = excluded.device_name,
                    public_key = COALESCE(excluded.public_key, user_devices.public_key),
                    last_seen_at = excluded.last_seen_at",
                params![
                    device_id,
                    req.user_id,
                    session_id,
                    req.device_name.trim(),
                    supplied_public,
                    req.now
                ],
            )?;
            new_device = !existed;
        }
        tx.commit()?;
        Ok(TwoFactorSession {
            token,
            session_id,
            device_id,
            new_device,
            public_key_updated,
        })
    }

    /// Administrator-issued one-time reset code (only one active per account).
    pub fn create_recovery_code(
        &self,
        user_id: &str,
        code_hash: &str,
        created_by: &str,
        ttl_ms: i64,
    ) -> DbResult<i64> {
        let conn = self.conn();
        let now = now_ms();
        conn.execute(
            "UPDATE account_recovery_codes SET revoked = 1
             WHERE user_id = ?1 AND used_at IS NULL AND revoked = 0",
            params![user_id],
        )?;
        conn.execute(
            "INSERT INTO account_recovery_codes
                (code_hash, user_id, created_by, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![code_hash, user_id, created_by, now, now + ttl_ms],
        )?;
        Ok(now + ttl_ms)
    }

    pub fn revoke_recovery_codes(&self, user_id: &str) -> DbResult<usize> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE account_recovery_codes SET revoked = 1
             WHERE user_id = ?1 AND used_at IS NULL AND revoked = 0",
            params![user_id],
        )?;
        Ok(changed)
    }

    /// Consume a reset code atomically.
    pub fn take_recovery_code(&self, user_id: &str, code_hash: &str, now: i64) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE account_recovery_codes SET used_at = ?3
             WHERE code_hash = ?2 AND user_id = ?1 AND used_at IS NULL AND revoked = 0
               AND expires_at > ?3",
            params![user_id, code_hash, now],
        )?;
        Ok(changed > 0)
    }

    /// Atomically consume one use of an invite code.    ///
    /// Returns `Ok(false)` for unknown, expired or already-exhausted codes; the
    /// conditional `UPDATE` guarantees two concurrent registrations can never
    /// both take the last use.
    pub fn redeem_invite(&self, code: &str, now: i64) -> DbResult<bool> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let row: Option<(i64, i64, Option<i64>, i64)> = tx
            .query_row(
                "SELECT max_uses, uses, expires_at, revoked FROM invite_codes WHERE code = ?1",
                params![code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((max_uses, uses, expires_at, revoked)) = row else {
            return Ok(false);
        };
        if revoked != 0 || uses >= max_uses || expires_at.map(|ts| ts <= now).unwrap_or(false) {
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE invite_codes SET uses = uses + 1
             WHERE code = ?1 AND uses < max_uses AND revoked = 0
               AND (expires_at IS NULL OR expires_at > ?2)",
            params![code, now],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    // -- blocked users ----------------------------------------------------

    pub fn block_user(&self, blocker_id: &str, blocked_id: &str) -> DbResult<()> {
        if blocker_id == blocked_id {
            return Err(DbError::Invalid("нельзя заблокировать себя".into()));
        }
        let conn = self.conn();
        conn.execute(
            "INSERT INTO blocked_users (blocker_id, blocked_id, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(blocker_id, blocked_id) DO NOTHING",
            params![blocker_id, blocked_id, now_ms()],
        )?;
        Ok(())
    }

    pub fn unblock_user(&self, blocker_id: &str, blocked_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM blocked_users WHERE blocker_id = ?1 AND blocked_id = ?2",
            params![blocker_id, blocked_id],
        )?;
        Ok(())
    }

    pub fn blocked_users(&self, blocker_id: &str) -> DbResult<Vec<BlockedUserDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.display_name, b.created_at
             FROM blocked_users b JOIN users u ON u.id = b.blocked_id
             WHERE b.blocker_id = ?1
             ORDER BY b.created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![blocker_id], |r| {
                Ok(BlockedUserDto {
                    user_id: r.get(0)?,
                    username: r.get(1)?,
                    display_name: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn is_blocked(&self, blocker_id: &str, blocked_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocked_users WHERE blocker_id = ?1 AND blocked_id = ?2",
            params![blocker_id, blocked_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// Case-insensitive substring search over `username` and `display_name`.
    /// The caller is excluded, and so is anyone with a block in either
    /// direction (a person you blocked must not appear as an invite candidate).
    pub fn search_users(
        &self,
        query: &str,
        exclude_id: &str,
        limit: i64,
    ) -> DbResult<Vec<UserSearchResult>> {
        let needle = search_input(query).to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        // instr treats %, _ and backslash literally, without LIKE escaping.
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.display_name, u.avatar_id, u.avatar_hash,
                    u.perk_tier, u.perk_expires_at
             FROM users u
              WHERE u.id <> ?1
                AND u.remote_node_id IS NULL
                AND (instr(search_lower(u.username), ?2) OR instr(search_lower(u.display_name), ?2))
               AND NOT EXISTS (
                    SELECT 1 FROM blocked_users b
                    WHERE (b.blocker_id = ?1 AND b.blocked_id = u.id)
                       OR (b.blocker_id = u.id AND b.blocked_id = ?1)
               )
             ORDER BY u.username ASC
             LIMIT ?3",
        )?;
        let now = now_ms();
        let rows = stmt
            .query_map(params![exclude_id, needle, limit.clamp(1, 50)], |r| {
                let end: Option<i64> = r.get(6)?;
                let expired = end.is_some_and(|expires| expires <= now);
                Ok(UserSearchResult {
                    user_id: r.get(0)?,
                    username: r.get(1)?,
                    display_name: r.get(2)?,
                    avatar_id: r.get(3)?,
                    avatar_hash: r.get(4)?,
                    node_id: None,
                    node_name: None,
                    perk_tier: if expired { None } else { r.get(5)? },
                    perk_expires_at: if expired { None } else { end },
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // -- group invitations ---------------------------------------------------

    /// Create a `pending` invite unless this pair already has one. Returns the
    /// new invite id, or `None` when a live invite already existed.
    pub fn create_group_invite(
        &self,
        chat_id: &str,
        inviter_id: &str,
        invitee_id: &str,
        now: i64,
    ) -> DbResult<Option<String>> {
        let conn = self.conn();
        let id = uuid::Uuid::new_v4().to_string();
        let changed = conn.execute(
            "INSERT OR IGNORE INTO group_invites
                 (id, chat_id, inviter_id, invitee_id, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
            params![id, chat_id, inviter_id, invitee_id, now],
        )?;
        Ok((changed > 0).then_some(id))
    }

    pub fn has_pending_group_invite(&self, chat_id: &str, invitee_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM group_invites
             WHERE chat_id = ?1 AND invitee_id = ?2 AND status = 'pending'",
            params![chat_id, invitee_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// One invite row with its current status.
    pub fn group_invite(&self, invite_id: &str) -> DbResult<Option<GroupInviteRow>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, chat_id, inviter_id, invitee_id, status
                 FROM group_invites WHERE id = ?1",
                params![invite_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        Ok(
            row.and_then(|(id, chat_id, inviter_id, invitee_id, status)| {
                GroupInviteStatus::from_str_opt(&status)
                    .map(|status| (id, chat_id, inviter_id, invitee_id, status))
            }),
        )
    }

    /// Move a live invite to a terminal state. Returns `false` when someone
    /// else already answered/cancelled it.
    pub fn finish_group_invite(
        &self,
        invite_id: &str,
        invitee_id: Option<&str>,
        status: GroupInviteStatus,
        now: i64,
    ) -> DbResult<bool> {
        let conn = self.conn();
        let changed = match invitee_id {
            Some(invitee) => conn.execute(
                "UPDATE group_invites SET status = ?3, responded_at = ?4
                 WHERE id = ?1 AND invitee_id = ?2 AND status = 'pending'",
                params![invite_id, invitee, status.as_str(), now],
            )?,
            None => conn.execute(
                "UPDATE group_invites SET status = ?2, responded_at = ?3
                 WHERE id = ?1 AND status = 'pending'",
                params![invite_id, status.as_str(), now],
            )?,
        };
        Ok(changed > 0)
    }

    /// Atomically flip a `pending` invite to `accepted` and add the invitee to
    /// the group. Returns the chat id, or `None` when the invite is not theirs
    /// or was already answered/cancelled.
    pub fn accept_group_invite(
        &self,
        invite_id: &str,
        invitee_id: &str,
        role: ChatMemberRole,
        now: i64,
    ) -> DbResult<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row = tx
            .query_row(
                "SELECT chat_id, invitee_id, status FROM group_invites WHERE id = ?1",
                params![invite_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((chat_id, owner, status)) = row else {
            return Ok(None);
        };
        if owner != invitee_id || status != GroupInviteStatus::Pending.as_str() {
            return Ok(None);
        }
        tx.execute(
            "UPDATE group_invites SET status = 'accepted', responded_at = ?2
             WHERE id = ?1 AND status = 'pending'",
            params![invite_id, now],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO chat_members (chat_id, user_id, joined_at, role)
             VALUES (?1, ?2, ?3, ?4)",
            params![chat_id, invitee_id, now, role.as_str()],
        )?;
        tx.commit()?;
        Ok(Some(chat_id))
    }

    /// `pending` invites of one group, for the admin card.
    pub fn pending_group_invites(&self, chat_id: &str) -> DbResult<Vec<GroupInviteInfo>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT gi.id, gi.chat_id, gi.invitee_id, u.username, u.display_name,
                    u.avatar_id, u.avatar_hash, gi.inviter_id, gi.created_at
             FROM group_invites gi JOIN users u ON u.id = gi.invitee_id
             WHERE gi.chat_id = ?1 AND gi.status = 'pending'
             ORDER BY gi.created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![chat_id], |r| {
                Ok(GroupInviteInfo {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    invitee_id: r.get(2)?,
                    invitee_username: r.get(3)?,
                    invitee_display_name: r.get(4)?,
                    avatar_id: r.get(5)?,
                    avatar_hash: r.get(6)?,
                    inviter_id: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Incoming `pending` invites of one user, with a group snapshot.
    pub fn incoming_group_invites(&self, user_id: &str) -> DbResult<Vec<GroupInviteDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT gi.id, gi.chat_id, c.title, c.description, c.avatar_hash,
                    (SELECT COUNT(*) FROM chat_members cm WHERE cm.chat_id = c.id),
                    gi.inviter_id, u.username, u.display_name, gi.created_at
             FROM group_invites gi
             JOIN chats c ON c.id = gi.chat_id
             JOIN users u ON u.id = gi.inviter_id
             WHERE gi.invitee_id = ?1 AND gi.status = 'pending'
             ORDER BY gi.created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(GroupInviteDto {
                    id: r.get(0)?,
                    chat_id: r.get(1)?,
                    chat_title: r.get(2)?,
                    chat_description: r.get(3)?,
                    chat_avatar_hash: r.get(4)?,
                    member_count: r.get(5)?,
                    inviter_id: r.get(6)?,
                    inviter_username: r.get(7)?,
                    inviter_display_name: r.get(8)?,
                    created_at: r.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Same shape as `incoming_group_invites`, but for exactly one invite.
    pub fn group_invite_dto(&self, invite_id: &str) -> DbResult<Option<GroupInviteDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT gi.id, gi.chat_id, c.title, c.description, c.avatar_hash,
                        (SELECT COUNT(*) FROM chat_members cm WHERE cm.chat_id = c.id),
                        gi.inviter_id, u.username, u.display_name, gi.created_at
                 FROM group_invites gi
                 JOIN chats c ON c.id = gi.chat_id
                 JOIN users u ON u.id = gi.inviter_id
                 WHERE gi.id = ?1",
                params![invite_id],
                |r| {
                    Ok(GroupInviteDto {
                        id: r.get(0)?,
                        chat_id: r.get(1)?,
                        chat_title: r.get(2)?,
                        chat_description: r.get(3)?,
                        chat_avatar_hash: r.get(4)?,
                        member_count: r.get(5)?,
                        inviter_id: r.get(6)?,
                        inviter_username: r.get(7)?,
                        inviter_display_name: r.get(8)?,
                        created_at: r.get(9)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    // -- device-to-device history bundles ----------------------------------

    /// Store an already-encrypted bundle and drop this user's expired ones.
    /// Returns the row id so a sealed bundle can be announced over WS.
    pub fn store_sync_bundle(
        &self,
        user_id: &str,
        device_id: &str,
        bundle: &str,
        target_device_id: Option<&str>,
    ) -> DbResult<String> {
        let conn = self.conn();
        let now = now_ms();
        conn.execute(
            "DELETE FROM sync_bundles WHERE expires_at <= ?1",
            params![now],
        )?;
        let id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO sync_bundles
                (id, user_id, device_id, bundle, target_device_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                user_id,
                device_id,
                bundle,
                target_device_id,
                now,
                now + SYNC_BUNDLE_TTL_MS
            ],
        )?;
        Ok(id)
    }

    /// Newest live bundle addressed to this device: a sealed automatic snapshot
    /// first, then a legacy passphrase bundle from another device.
    pub fn latest_sync_bundle(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> DbResult<Option<SyncBundleDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, bundle, created_at, expires_at FROM sync_bundles
                 WHERE user_id = ?1 AND device_id <> ?2 AND expires_at > ?3
                   AND (target_device_id IS NULL OR target_device_id = ?2)
                 ORDER BY (target_device_id = ?2) DESC, created_at DESC LIMIT 1",
                params![user_id, device_id, now_ms()],
                |r| {
                    Ok(SyncBundleDto {
                        id: r.get(0)?,
                        bundle: r.get(1)?,
                        created_at: r.get(2)?,
                        expires_at: r.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// One bundle addressed to this device (or to any device of the account
    /// when `target_device_id` is NULL). Reading consumes it.
    pub fn take_sync_bundle(
        &self,
        user_id: &str,
        device_id: &str,
        bundle_id: &str,
    ) -> DbResult<Option<SyncBundleDto>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT id, bundle, created_at, expires_at FROM sync_bundles
                 WHERE id = ?1 AND user_id = ?2
                   AND (target_device_id IS NULL OR target_device_id = ?3)
                   AND expires_at > ?4",
                params![bundle_id, user_id, device_id, now_ms()],
                |r| {
                    Ok(SyncBundleDto {
                        id: r.get(0)?,
                        bundle: r.get(1)?,
                        created_at: r.get(2)?,
                        expires_at: r.get(3)?,
                    })
                },
            )
            .optional()?;
        if row.is_some() {
            conn.execute("DELETE FROM sync_bundles WHERE id = ?1", params![bundle_id])?;
        }
        Ok(row)
    }

    pub fn delete_sync_bundle(&self, user_id: &str, bundle_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM sync_bundles WHERE id = ?1 AND user_id = ?2",
            params![bundle_id, user_id],
        )?;
        Ok(changed > 0)
    }

    // -- chats ------------------------------------------------------------

    /// Explicit group chat. Used by the UI/tests; direct chats keep using
    /// [`Db::get_or_create_direct_chat`].
    pub fn create_group_chat(&self, title: &str) -> DbResult<String> {
        self.create_group_chat_with_flags(title, false, false)
    }

    /// Group chat that may also be a news channel (only the admin publishes
    /// feed posts, members read and optionally comment).
    pub fn create_group_chat_with_flags(
        &self,
        title: &str,
        is_channel: bool,
        comments_enabled: bool,
    ) -> DbResult<String> {
        let chat_id = uuid::Uuid::new_v4().to_string();
        let now = now_ms();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO chats (id, kind, title, created_at, last_message_at,
                    is_channel, comments_enabled)
             VALUES (?1, 'group', ?2, ?3, ?3, ?4, ?5)",
            params![
                chat_id,
                title,
                now,
                i64::from(is_channel),
                i64::from(comments_enabled && is_channel)
            ],
        )?;
        Ok(chat_id)
    }

    /// Stage 3A: create a group whose canonical id and owner are chosen by the
    /// owner node. Every member node stores exactly this id, so the per-message
    /// key wrapping (`xor_key(shared, chat_id)`) agrees everywhere.
    pub fn create_federated_group_chat(
        &self,
        chat_id: &str,
        title: &str,
        is_channel: bool,
        comments_enabled: bool,
        owner_node_id: &str,
    ) -> DbResult<()> {
        let now = now_ms();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO chats (id, kind, title, created_at, last_message_at,
                    is_channel, comments_enabled, owner_node_id, key_epoch)
             VALUES (?1, 'group', ?2, ?3, ?3, ?4, ?5, ?6, 1)",
            params![
                chat_id,
                title,
                now,
                i64::from(is_channel),
                i64::from(comments_enabled && is_channel),
                owner_node_id
            ],
        )?;
        Ok(())
    }

    /// Node that owns a federated group, or `None` for a local chat.
    pub fn chat_owner_node(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT owner_node_id FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Promote a local group into a federated one whose owner is this node.
    /// The existing id and message history stay untouched; only new messages
    /// are routed through the Owner-Node protocol.
    pub fn set_chat_owner_node(&self, chat_id: &str, node_id: Option<&str>) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET owner_node_id = ?2 WHERE id = ?1",
            params![chat_id, node_id],
        )?;
        Ok(())
    }

    pub(crate) fn add_owned_remote_member(
        &self,
        chat_id: &str,
        owner: &str,
        user_id: &str,
    ) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if tx.execute(
            "UPDATE chats SET owner_node_id = ?2, key_epoch = MAX(key_epoch, 1)
             WHERE id = ?1 AND kind = 'group' AND (owner_node_id IS NULL OR owner_node_id = ?2)",
            params![chat_id, owner],
        )? != 1
        {
            return Err(DbError::Invalid("group owner changed".into()));
        }
        tx.execute(
            "INSERT INTO chat_members (chat_id, user_id, joined_at, role)
             VALUES (?1, ?2, ?3, 'member')",
            params![chat_id, user_id, now_ms()],
        )?;
        Ok(tx.commit()?)
    }

    pub(crate) fn next_group_revision(&self, chat: &str, owner: &str) -> DbResult<i64> {
        Ok(self.conn().query_row(
            "INSERT INTO group_revisions VALUES (?1, ?2, 1, 0)
             ON CONFLICT(chat_id, owner_node_id) DO UPDATE SET revision = revision + 1
             RETURNING revision",
            params![chat, owner],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn group_revision(&self, chat: &str, owner: &str) -> DbResult<Option<(i64, i64)>> {
        Ok(self.conn().query_row(
            "SELECT revision, key_epoch FROM group_revisions WHERE chat_id = ?1 AND owner_node_id = ?2",
            params![chat, owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?)
    }

    pub(crate) fn finish_group_snapshot(
        &self,
        chat: &str,
        owner: &str,
        revision: i64,
        epoch: i64,
        removed: bool,
    ) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO group_revisions VALUES (?1, ?2, ?3, ?4)",
            params![chat, owner, revision, epoch],
        )?;
        if removed {
            tx.execute(
                "DELETE FROM chats WHERE id = ?1 AND owner_node_id = ?2",
                params![chat, owner],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn chat_key_epoch(&self, chat_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT key_epoch FROM chats WHERE id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    /// Bump the membership generation after a kick/leave and return the new one.
    pub fn bump_chat_key_epoch(&self, chat_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET key_epoch = key_epoch + 1 WHERE id = ?1",
            params![chat_id],
        )?;
        let epoch: i64 = conn.query_row(
            "SELECT key_epoch FROM chats WHERE id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?;
        Ok(epoch)
    }

    /// `true` when a verified peer node still has an active member in the chat.
    /// Used by the blob endpoint: a node may only fetch media of a group it is
    /// (still) part of.
    pub fn node_has_chat_member(&self, chat_id: &str, node_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chat_members cm JOIN users u ON u.id = cm.user_id
              WHERE cm.chat_id = ?1 AND u.remote_node_id = ?2",
            params![chat_id, node_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }
    pub fn get_or_create_direct_chat(&self, a: &str, b: &str) -> DbResult<String> {
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT c.id FROM chats c
                 JOIN chat_members m1 ON m1.chat_id = c.id AND m1.user_id = ?1
                 JOIN chat_members m2 ON m2.chat_id = c.id AND m2.user_id = ?2
                 WHERE c.kind = 'direct'
                   AND (SELECT COUNT(*) FROM chat_members m3 WHERE m3.chat_id = c.id) = 2
                 LIMIT 1",
                params![a, b],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let chat_id = uuid::Uuid::new_v4().to_string();
        let now = now_ms();
        conn.execute(
            "INSERT INTO chats (id, kind, title, created_at, last_message_at) VALUES (?1, 'direct', '', ?2, ?2)",
            params![chat_id, now],
        )?;
        conn.execute(
            "INSERT INTO chat_members (chat_id, user_id, joined_at) VALUES (?1, ?2, ?3), (?1, ?4, ?3)",
            params![chat_id, a, now, b],
        )?;
        Ok(chat_id)
    }

    /// Same as [`Self::get_or_create_direct_chat`], but a new chat gets the
    /// deterministic `chat_id` shared with the remote node. The E2E wrapping key
    /// is derived from `chat_id`, so both sides must agree on it byte for byte.
    pub fn get_or_create_direct_chat_with_id(
        &self,
        chat_id: &str,
        a: &str,
        b: &str,
    ) -> DbResult<String> {
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT c.id FROM chats c
                 JOIN chat_members m1 ON m1.chat_id = c.id AND m1.user_id = ?1
                 JOIN chat_members m2 ON m2.chat_id = c.id AND m2.user_id = ?2
                 WHERE c.kind = 'direct'
                   AND (SELECT COUNT(*) FROM chat_members m3 WHERE m3.chat_id = c.id) = 2
                 LIMIT 1",
                params![a, b],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let now = now_ms();
        conn.execute(
            "INSERT OR IGNORE INTO chats (id, kind, title, created_at, last_message_at)
             VALUES (?1, 'direct', '', ?2, ?2)",
            params![chat_id, now],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO chat_members (chat_id, user_id, joined_at)
             VALUES (?1, ?2, ?3), (?1, ?4, ?3)",
            params![chat_id, a, now, b],
        )?;
        Ok(chat_id.to_string())
    }

    /// The owner's single “Saved messages” chat, created on first use.
    pub fn get_or_create_saved_chat(&self, user_id: &str) -> DbResult<String> {
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT c.id FROM chats c
                 JOIN chat_members m ON m.chat_id = c.id AND m.user_id = ?1
                 WHERE c.kind = 'saved'
                 LIMIT 1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let chat_id = uuid::Uuid::new_v4().to_string();
        let now = now_ms();
        conn.execute(
            "INSERT INTO chats (id, kind, title, created_at, last_message_at)
             VALUES (?1, 'saved', 'Избранное', ?2, ?2)",
            params![chat_id, now],
        )?;
        conn.execute(
            "INSERT INTO chat_members (chat_id, user_id, joined_at, role)
             VALUES (?1, ?2, ?3, 'admin')",
            params![chat_id, user_id, now],
        )?;
        Ok(chat_id)
    }

    pub fn chats_for_user(&self, user_id: &str) -> DbResult<Vec<ChatDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.kind, c.title, c.created_at, c.last_message_at,
                    c.pinned_message_id, c.avatar_id, c.avatar_hash, c.description,
                    cm.last_read_seq, cm.cleared_before_seq,
                    c.is_channel, c.comments_enabled, c.is_official, cm.request_state,
                    c.owner_node_id,
                    (SELECT node_name FROM federation_peers p WHERE p.node_id = c.owner_node_id)
             FROM chats c JOIN chat_members cm ON cm.chat_id = c.id
             WHERE cm.user_id = ?1
             ORDER BY c.last_message_at DESC, c.created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                let kind_s: String = r.get(1)?;
                Ok((
                    r.get::<_, String>(0)?,
                    kind_s,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)? != 0,
                    r.get::<_, i64>(12)? != 0,
                    r.get::<_, i64>(13)? != 0,
                    r.get::<_, String>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (
            chat_id,
            kind_s,
            chat_title,
            created_at,
            last_message_at,
            pinned,
            chat_avatar_id,
            chat_avatar_hash,
            chat_description,
            my_read_seq,
            my_cleared_seq,
            is_channel,
            comments_enabled,
            is_official,
            request_state,
            owner_node_id,
            owner_node_name,
        ) in rows
        {
            let kind = ChatKind::from_str_opt(&kind_s).unwrap_or(ChatKind::Direct);
            let role_s: String = conn.query_row(
                "SELECT role FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )?;
            let role = ChatMemberRole::from_str_opt(&role_s).unwrap_or_default();
            let peer_read_seq: i64 = conn.query_row(
                "SELECT COALESCE(MAX(last_read_seq), 0) FROM chat_members
                 WHERE chat_id = ?1 AND user_id <> ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )?;
            let peer = if kind == ChatKind::Direct {
                conn.query_row(
                    "SELECT u.id, u.username,
                            u.last_seen_at, u.avatar_id, u.avatar_hash,
                            u.remote_node_id, ru.node_name, u.display_name
                     FROM chat_members cm JOIN users u ON u.id = cm.user_id
                     LEFT JOIN remote_users ru ON ru.user_id = u.id
                     WHERE cm.chat_id = ?1 AND cm.user_id <> ?2 LIMIT 1",
                    params![chat_id, user_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            (r.get::<_, String>(1)?, r.get::<_, String>(7)?),
                            r.get::<_, i64>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, Option<String>>(6)?,
                        ))
                    },
                )
                .optional()?
            } else {
                None
            };
            let last = conn
                .query_row(
                    "SELECT kind, body, e2e_envelope, sender_id FROM messages
                     WHERE chat_id = ?1 AND deleted = 0 AND thread_root_id IS NULL
                       AND seq > ?2
                     ORDER BY seq DESC LIMIT 1",
                    params![chat_id, my_cleared_seq],
                    |r| {
                        let k: String = r.get(0)?;
                        let body: Option<String> = r.get(1)?;
                        let e2e: Option<String> = r.get(2)?;
                        let sender: String = r.get(3)?;
                        Ok((k, body, e2e, sender))
                    },
                )
                .optional()?;
            let last_sender_id = last.as_ref().map(|(_, _, _, sender)| sender.clone());
            let last_message = last.map(|(k, body, e2e, _)| {
                if e2e.is_some() {
                    // E2E rows have no plaintext body; show a neutral marker.
                    if k == "media" {
                        "🔒 медиа".to_string()
                    } else {
                        "🔒 сообщение".to_string()
                    }
                } else {
                    match body {
                        Some(b) => b,
                        None => {
                            if k == "media" {
                                "медиа".to_string()
                            } else {
                                String::new()
                            }
                        }
                    }
                }
            });
            let (title, peer_username) = match &peer {
                Some((_, (username, display_name), ..)) => {
                    let name = display_name.trim();
                    let title = if name.is_empty() {
                        username.as_str()
                    } else {
                        name
                    };
                    (title.to_owned(), Some(username.clone()))
                }
                None => (chat_title, None),
            };
            out.push(ChatDto {
                id: chat_id,
                kind,
                title,
                peer_username,
                peer_id: peer.as_ref().map(|(id, _, _, _, _, _, _)| id.clone()),
                peer_node_id: peer
                    .as_ref()
                    .and_then(|(_, _, _, _, _, node, _)| node.clone()),
                peer_node_name: peer
                    .as_ref()
                    .and_then(|(_, _, _, _, _, _, node_name)| node_name.clone()),
                created_at,
                last_message_at,
                last_message,
                last_message_sender_id: last_sender_id,
                unread: 0,
                role,
                peer_online: false,
                peer_presence_status: None,
                peer_last_seen_at: peer.as_ref().map(|(_, _, seen, _, _, _, _)| *seen),
                pinned_message_id: pinned,
                avatar_id: peer
                    .as_ref()
                    .and_then(|(_, _, _, avatar, _, _, _)| avatar.clone())
                    .or(chat_avatar_id),
                avatar_hash: peer
                    .as_ref()
                    .and_then(|(_, _, _, _, hash, _, _)| hash.clone())
                    .or(chat_avatar_hash),
                description: chat_description,
                last_read_seq: my_read_seq,
                cleared_before_seq: my_cleared_seq,
                peer_read_seq,
                is_channel,
                comments_enabled,
                is_official,
                request_state,
                owner_node_id,
                owner_node_name,
            });
        }
        Ok(out)
    }

    /// Register/refresh one device identity and bind it to the newest session.
    /// Returns `true` when this is a brand-new device (peers must refresh keys).
    pub fn upsert_device(
        &self,
        user_id: &str,
        device_id: &str,
        session_id: &str,
        device_name: &str,
        public_key: Option<&str>,
    ) -> DbResult<bool> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Ok(false);
        }
        let now = now_ms();
        let conn = self.conn();
        let existed: bool = conn
            .query_row(
                "SELECT 1 FROM user_devices WHERE device_id = ?1 AND user_id = ?2",
                params![device_id, user_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        conn.execute(
            "INSERT INTO user_devices
                (device_id, user_id, session_id, device_name, public_key, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(device_id) DO UPDATE SET
                user_id = excluded.user_id,
                session_id = excluded.session_id,
                device_name = excluded.device_name,
                public_key = COALESCE(excluded.public_key, user_devices.public_key),
                last_seen_at = excluded.last_seen_at",
            params![
                device_id,
                user_id,
                session_id,
                device_name.trim(),
                public_key,
                now
            ],
        )?;
        Ok(!existed)
    }

    /// Move the current session onto a restored device identity (password
    /// recovery on a clean install). The temporary device created by the
    /// recovery login is dropped when nothing else uses it.
    pub fn rebind_session_device(
        &self,
        user_id: &str,
        session_id: &str,
        device_id: &str,
        device_name: &str,
        public_key: &str,
    ) -> DbResult<bool> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(DbError::Invalid("empty device id".into()));
        }
        let conn = self.conn();
        let previous: Option<String> = conn
            .query_row(
                "SELECT device_id FROM sessions WHERE id = ?1 AND user_id = ?2",
                params![session_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(previous) = previous else {
            return Err(DbError::NotFound("session not found".into()));
        };
        // A device id belongs to exactly one account.
        let owner: Option<String> = conn
            .query_row(
                "SELECT user_id FROM user_devices WHERE device_id = ?1",
                params![device_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(owner) = owner {
            if owner != user_id {
                return Err(DbError::Invalid("device belongs to another user".into()));
            }
        }
        conn.execute(
            "UPDATE sessions SET device_id = ?2, device_name = ?3 WHERE id = ?1",
            params![session_id, device_id, device_name.trim()],
        )?;
        drop(conn);
        if !previous.trim().is_empty() && previous != device_id {
            // Only drop the throwaway row this very session created.
            self.remove_device_of_session(&previous, session_id)?;
        }
        let created = self.upsert_device(
            user_id,
            device_id,
            session_id,
            device_name,
            Some(public_key),
        )?;
        // Only the session that imported this backup can acknowledge it.
        self.clear_recovery_for_session(user_id, Some(session_id))?;
        Ok(created)
    }

    fn remove_device_of_session(&self, device_id: &str, session_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM user_devices WHERE device_id = ?1 AND session_id = ?2",
            params![device_id, session_id],
        )?;
        Ok(())
    }

    pub fn remove_device(&self, device_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM user_devices WHERE device_id = ?1",
            params![device_id],
        )?;
        Ok(changed > 0)
    }

    /// Publish (or repair) the E2E public key of one device. Returns `true` when
    /// peers must refresh their member-key snapshot: a new device row appeared
    /// or a previously keyless/outdated row got a different key.
    pub fn publish_device_key(
        &self,
        user_id: &str,
        device_id: &str,
        session_id: &str,
        device_name: &str,
        public_key: &str,
    ) -> DbResult<bool> {
        let device_id = device_id.trim();
        let public_key = public_key.trim();
        if device_id.is_empty() || public_key.is_empty() {
            return Ok(false);
        }
        let now = now_ms();
        let conn = self.conn();
        let previous: Option<Option<String>> = conn
            .query_row(
                "SELECT public_key FROM user_devices WHERE device_id = ?1 AND user_id = ?2",
                params![device_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let changed = !matches!(&previous, Some(Some(key)) if key == public_key);
        conn.execute(
            "INSERT INTO user_devices
                (device_id, user_id, session_id, device_name, public_key, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(device_id) DO UPDATE SET
                user_id = excluded.user_id,
                session_id = excluded.session_id,
                device_name = CASE
                    WHEN excluded.device_name = '' THEN user_devices.device_name
                    ELSE excluded.device_name
                END,
                public_key = excluded.public_key,
                last_seen_at = excluded.last_seen_at",
            params![
                device_id,
                user_id,
                session_id,
                device_name.trim(),
                public_key,
                now
            ],
        )?;
        Ok(changed)
    }

    /// One device row (used by tests / diagnostics).
    pub fn device_row(
        &self,
        device_id: &str,
    ) -> DbResult<Option<(String, String, Option<String>)>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT user_id, device_name, public_key FROM user_devices WHERE device_id = ?1",
                params![device_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// Devices of one user, newest session first. Rows are removed when their
    /// session is revoked, so this is the set that can still decrypt new data.
    /// Devices of a shadow user are stored with a `<node_id>/` prefix; the
    /// prefix is stripped so the wire format stays the remote's real device id.
    pub fn devices_for_user(&self, user_id: &str) -> DbResult<Vec<ChatMemberDevice>> {
        let conn = self.conn();
        let remote_node: Option<String> = conn
            .query_row(
                "SELECT remote_node_id FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let mut stmt = conn.prepare(
            "SELECT device_id, device_name, public_key FROM user_devices
             WHERE user_id = ?1 ORDER BY last_seen_at DESC, created_at DESC",
        )?;
        let mut rows = stmt
            .query_map(params![user_id], |r| {
                Ok(ChatMemberDevice {
                    device_id: r.get(0)?,
                    device_name: r.get(1)?,
                    public_key: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(node) = remote_node {
            let prefix = format!("{node}/");
            for device in &mut rows {
                if let Some(stripped) = device.device_id.strip_prefix(&prefix) {
                    device.device_id = stripped.to_string();
                }
            }
        }
        Ok(rows)
    }

    /// Whether `device_id` is an active device of `user_id`.
    pub fn device_belongs_to(&self, user_id: &str, device_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let found = conn
            .query_row(
                "SELECT 1 FROM user_devices WHERE device_id = ?1 AND user_id = ?2",
                params![device_id, user_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        Ok(found)
    }

    /// Store the signed public certificate and insert only unseen public OTKs.
    /// Matching retries are no-ops, including after a claim.
    pub(crate) fn put_ratchet_bundle(&self, upload: RatchetUpload<'_>, now: u64) -> DbResult<()> {
        let RatchetUpload {
            user_id,
            device_id,
            session_id,
            root_pubkey,
            generation,
            cert,
            cert_expires_at,
            keys,
        } = upload;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s
             JOIN user_devices d ON d.user_id=s.user_id AND d.device_id=s.device_id
             JOIN users u ON u.id=s.user_id
             WHERE s.id=?1 AND s.user_id=?2 AND s.device_id=?3
               AND (s.expires_at IS NULL OR s.expires_at>?4)
               AND u.identity_pubkey=?5)",
            params![session_id, user_id, device_id, now as i64, root_pubkey],
            |r| r.get(0),
        )?;
        if !session_valid {
            return Err(DbError::Invalid(
                "ratchet_session_or_identity_changed".into(),
            ));
        }
        let current_cert: Option<String> = tx
            .query_row(
                "SELECT cert FROM device_bundles WHERE user_id=?1 AND device_id=?2 AND generation=?3",
                params![user_id, device_id, generation as i64],
                |r| r.get(0),
            )
            .optional()?;
        if current_cert
            .as_deref()
            .is_some_and(|existing| existing != cert)
        {
            return Err(DbError::Invalid(
                "device certificate changed without generation bump".into(),
            ));
        }
        let generation_revoked: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM device_bundles WHERE device_id=?2 AND
             (generation>?3 OR (generation=?3 AND (revoked_at IS NOT NULL OR user_id<>?1 OR session_id IS NOT ?4))))",
            params![user_id, device_id, generation as i64, session_id],
            |r| r.get(0),
        )?;
        if generation_revoked {
            return Err(DbError::Invalid("ratchet_generation_revoked".into()));
        }
        tx.execute(
            "UPDATE device_bundles SET revoked_at=?3
             WHERE device_id=?1 AND generation<?2 AND revoked_at IS NULL",
            params![device_id, generation as i64, now as i64],
        )?;
        let mut active_count: usize = tx.query_row(
            "SELECT COUNT(*) FROM device_otk WHERE device_id=?1 AND generation=?2 AND expires_at>?3 AND claimed_by IS NULL",
            params![device_id, generation as i64, now as i64],
            |r| r.get::<_, i64>(0).map(|count| count.max(0) as usize),
        )?;
        tx.execute(
            "INSERT INTO device_bundles(user_id,device_id,generation,cert,expires_at,session_id)
             VALUES(?1,?2,?3,?4,?5,?6)
             ON CONFLICT(user_id,device_id,generation) DO NOTHING",
            params![
                user_id,
                device_id,
                generation as i64,
                cert,
                cert_expires_at as i64,
                session_id
            ],
        )?;
        for (key_id, public, sig, expires_at) in keys {
            let existing: Option<(String, String, i64)> = tx
                .query_row(
                    "SELECT public,sig,expires_at FROM device_otk
                 WHERE device_id=?1 AND generation=?2 AND key_id=?3",
                    params![device_id, generation as i64, key_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((old_public, old_sig, old_expires)) = existing {
                if old_public != *public || old_sig != *sig || old_expires != *expires_at as i64 {
                    return Err(DbError::Invalid("one_time_key_id_reused".into()));
                }
                continue;
            }
            let duplicate_material: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM device_otk WHERE public=?1)",
                params![public],
                |r| r.get(0),
            )?;
            if duplicate_material {
                return Err(DbError::Invalid("one_time_key_material_reused".into()));
            }
            if active_count >= 50 {
                return Err(DbError::Invalid("one_time_key_pool_limit".into()));
            }
            tx.execute(
                "INSERT INTO device_otk
                 (device_id,generation,key_id,public,sig,expires_at,claimed_by,request_id)
                 VALUES(?1,?2,?3,?4,?5,?6,NULL,NULL)",
                params![
                    device_id,
                    generation as i64,
                    key_id,
                    public,
                    sig,
                    *expires_at as i64
                ],
            )?;
            active_count += 1;
        }
        tx.commit()?;
        Ok(())
    }

    /// Return the same claimed key for a retry by the same caller and request
    /// ID, otherwise atomically consume one still-live public OTK.
    pub fn claim_ratchet_key(
        &self,
        user_id: &str,
        device_id: &str,
        generation: u64,
        claimant: &str,
        request_id: &str,
        now: u64,
    ) -> DbResult<Option<(String, String, String, u64)>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bundle_active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM device_bundles
             WHERE user_id=?1 AND device_id=?2 AND generation=?3
               AND revoked_at IS NULL AND expires_at>?4
               AND EXISTS(SELECT 1 FROM sessions s WHERE s.id=device_bundles.session_id AND s.user_id=?1 AND s.device_id=?2 AND (s.expires_at IS NULL OR s.expires_at>?4)))",
            params![user_id, device_id, generation as i64, now as i64],
            |r| r.get(0),
        )?;
        if !bundle_active {
            tx.commit()?;
            return Ok(None);
        }
        let previous = tx
            .query_row(
                "SELECT key_id,public,sig,expires_at FROM device_otk
             WHERE device_id=?1 AND generation=?2 AND claimed_by=?3 AND request_id=?4",
                params![device_id, generation as i64, claimant, request_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? as u64,
                    ))
                },
            )
            .optional()?;
        if let Some(key) = previous {
            tx.commit()?;
            return Ok((key.3 > now).then_some(key));
        }
        // Check quotas after idempotent retries and under the same write lock
        // as the claim. Device IDs are opaque and must not be LIKE patterns.
        let user = claimant.split_once('/').map_or(claimant, |(id, _)| id);
        let limited: bool = tx.query_row(
            "SELECT COUNT(*)>=10000 OR COUNT(*) FILTER(WHERE substr(claimed_by,1,length(?1))=?1)>=50
             OR COUNT(*) FILTER(WHERE claimed_by=?2 AND device_id=?3 AND generation=?4)>=10
             FROM device_otk WHERE claimed_at>=?5",
            params![format!("{user}/"), claimant, device_id, generation as i64, now.saturating_sub(86_400_000) as i64],
            |r| r.get(0),
        )?;
        if limited {
            return Err(DbError::Invalid("ratchet_claim_limit".into()));
        }
        let key = tx
            .query_row(
                "SELECT key_id,public,sig,expires_at FROM device_otk
             WHERE device_id=?1 AND generation=?2 AND claimed_by IS NULL AND expires_at>?3
             ORDER BY key_id LIMIT 1",
                params![device_id, generation as i64, now as i64],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? as u64,
                    ))
                },
            )
            .optional()?;
        let Some((key_id, public, sig, expires_at)) = key else {
            tx.commit()?;
            return Ok(None);
        };
        let changed = tx.execute(
            "UPDATE device_otk SET claimed_by=?4,request_id=?5,claimed_at=?6
             WHERE device_id=?1 AND generation=?2 AND key_id=?3 AND claimed_by IS NULL",
            params![
                device_id,
                generation as i64,
                key_id,
                claimant,
                request_id,
                now as i64
            ],
        )?;
        tx.commit()?;
        Ok((changed == 1).then_some((key_id, public, sig, expires_at)))
    }

    /// Persist the irreversible per-chat mode boundary. Replays are accepted
    /// only when the exact commit bytes and boundary already exist.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_ratchet_mode(
        &self,
        chat_id: &str,
        epoch: u64,
        commit_blob: &str,
        cutover: u64,
        commit_hash: &str,
        now: u64,
        route: &crate::federation::CryptoRoute,
    ) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, i64, String)> = tx.query_row(
            "SELECT commit_blob,cutover,commit_hash FROM crypto_commits WHERE chat_id=?1 AND epoch=?2",
            params![chat_id, epoch as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
        if let Some((blob, old_cutover, hash)) = existing {
            if blob != commit_blob || old_cutover != cutover as i64 || hash != commit_hash {
                return Err(DbError::Invalid("crypto_commit_conflict".into()));
            }
            tx.commit()?;
            return Ok(false);
        }
        let state: Option<(String, Option<String>, Option<i64>)> = tx
            .query_row(
                "SELECT crypto_mode,crypto_commit_hash,crypto_cutover FROM chats WHERE id=?1",
                params![chat_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((mode, prior_hash, prior_cutover)) = state else {
            return Err(DbError::NotFound(chat_id.into()));
        };
        let blob: serde_json::Value = serde_json::from_str(commit_blob)
            .map_err(|_| DbError::Invalid("invalid_crypto_commit".into()))?;
        let (current,barrier,last):(i64,i64,i64)=tx.query_row("SELECT COALESCE((SELECT MAX(epoch) FROM crypto_commits WHERE chat_id=?1),0),key_epoch,MAX(COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=?1),0),COALESCE((SELECT MAX(seq) FROM crypto_events WHERE chat_id=?1),0)) FROM chats WHERE id=?1 AND is_official=0",[chat_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let roster = Self::checked_roster(&tx, chat_id, now, route)?;
        if (mode == "legacy") != (prior_hash.is_none() && prior_cutover.is_none())
            || blob["previous_commit_hash"].as_str() != prior_hash.as_deref()
            || blob["roster_hash"] != messeger_shared::ratchet::commit::roster_hash(&roster)
            || epoch as i64 <= current
            || (epoch as i64) < barrier
            || cutover as i64 != last
        {
            return Err(DbError::Invalid("invalid_crypto_transition".into()));
        }
        tx.execute(
            "INSERT INTO crypto_commits(chat_id,epoch,commit_blob,cutover,commit_hash,created_at,roster) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![chat_id, epoch as i64, commit_blob, cutover as i64, commit_hash, now as i64,serde_json::to_string(&roster).map_err(|_|DbError::Invalid("roster".into()))?],
        )?;
        tx.execute(
            "UPDATE chats SET crypto_mode='ratchet3',crypto_commit_hash=?2,crypto_cutover=?3,key_epoch=?4 WHERE id=?1",
            params![chat_id, commit_hash, cutover as i64,epoch as i64],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Re-read membership and device generations under the same write lock as submit/commit.
    pub(crate) fn checked_roster(
        tx: &Connection,
        chat: &str,
        now: u64,
        route: &crate::federation::CryptoRoute,
    ) -> DbResult<Vec<(messeger_shared::ratchet::DeviceCertificate, String)>> {
        let blocked:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM blocked_users b JOIN chat_members a ON a.user_id=b.blocker_id JOIN chat_members z ON z.user_id=b.blocked_id AND a.chat_id=z.chat_id JOIN chats c ON c.id=a.chat_id WHERE c.kind='direct' AND c.id=?)",[chat],|r|r.get(0))?;
        if blocked {
            return Err(DbError::Invalid("blocked".into()));
        }
        let mut stmt=tx.prepare("SELECT m.role,m.request_state,d.device_id,b.cert,m.user_id,u.remote_node_id,r.identity_pubkey FROM chat_members m JOIN users u ON u.id=m.user_id LEFT JOIN remote_users r ON r.user_id=m.user_id
            LEFT JOIN user_devices d ON d.user_id=m.user_id AND u.remote_node_id IS NULL
            LEFT JOIN device_bundles b ON b.user_id=m.user_id AND b.device_id=d.device_id AND b.revoked_at IS NULL AND b.expires_at>?2
            AND EXISTS(SELECT 1 FROM sessions s WHERE s.id=b.session_id AND s.device_id=d.device_id AND s.user_id=m.user_id AND (s.expires_at IS NULL OR s.expires_at>?2))
            WHERE m.chat_id=?1 LIMIT 257")?;
        let mut rows = stmt.query(params![chat, now as i64])?;
        let mut roster = Vec::new();
        while let Some(row) = rows.next()? {
            if let Some(node) = row.get::<_, Option<String>>(5)? {
                let id: String = row.get(4)?;
                let certs = route
                    .remote
                    .get(&id)
                    .ok_or_else(|| DbError::Invalid("remote_roster_missing".into()))?;
                let root: String = row.get(6)?;
                if certs.is_empty() || row.get::<_, String>(1)? != "none" {
                    return Err(DbError::Invalid("remote_member_unavailable".into()));
                }
                for c in certs {
                    if c.address.node_id != node
                        || messeger_crypto::identity_id_for_public(&root).as_deref()
                            != Some(&c.address.identity_id)
                        || c.expires_at <= now
                    {
                        return Err(DbError::Invalid("remote_identity_changed".into()));
                    }
                    roster.push((c.clone(), row.get(0)?));
                }
                continue;
            }
            let raw: Option<String> = row.get(3)?;
            let cert: messeger_shared::ratchet::DeviceCertificate = raw
                .and_then(|v| serde_json::from_str(&v).ok())
                .ok_or_else(|| DbError::Invalid("device_bundle_missing".into()))?;
            if row.get::<_, String>(1)? != "none"
                || cert.address.device_id != row.get::<_, String>(2)?
                || roster.len() >= 256
            {
                return Err(DbError::Invalid("invalid_crypto_roster".into()));
            }
            roster.push((cert, row.get(0)?));
        }
        let mut ids = std::collections::HashSet::new();
        if roster.len() > 256 || !roster.iter().all(|(c, _)| ids.insert(&c.address.device_id)) {
            return Err(DbError::Invalid("ambiguous_crypto_roster".into()));
        }
        Ok(roster)
    }

    pub(crate) fn allow_ephemeral(
        &self,
        user: &str,
        device: &str,
        e: &messeger_shared::ratchet::RatchetEnvelope,
    ) -> DbResult<bool> {
        let conn = self.conn();
        let active:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM chats c JOIN crypto_commits k ON k.commit_hash=c.crypto_commit_hash AND k.chat_id=c.id AND k.epoch=c.key_epoch JOIN chat_members m ON m.chat_id=c.id JOIN user_devices d ON d.user_id=m.user_id WHERE c.id=? AND k.epoch=? AND m.user_id=? AND d.device_id=? AND json_extract(k.commit_blob,'$.roster_hash')=?)",params![e.chat_id,e.epoch as i64,user,device,e.roster_hash],|r|r.get(0))?;
        if !active {
            return Ok(false);
        }
        let roster = Self::checked_roster(&conn, &e.chat_id, now_ms() as u64, &Default::default())?;
        Ok(e.suite == "megolm1"
            && e.sender_device == device
            && roster.iter().any(|(c, _)| {
                c.address.device_id == device && c.address.generation == e.generation
            })
            && messeger_shared::ratchet::commit::roster_hash(&roster) == e.roster_hash)
    }

    /// Append an opaque protected event, allocating a durable per-chat cursor.
    /// Returns the original sequence for an identical retry.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_crypto_event(
        &self,
        chat_id: &str,
        event_id: &str,
        sender: &str,
        epoch: u64,
        class: &str,
        packet: &str,
        now: u64,
        route: &crate::federation::CryptoRoute,
    ) -> DbResult<(i64, bool)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT crypto_mode,crypto_cutover FROM chats WHERE id=?1",
                params![chat_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((mode, cutover)) = state else {
            return Err(DbError::NotFound(chat_id.into()));
        };
        if mode != "ratchet3" || cutover.is_none() {
            return Err(DbError::Invalid("crypto_mode_not_committed".into()));
        }
        let previous: Option<(i64, String, i64, String, String)> = tx.query_row(
            "SELECT seq,packet,epoch,class,sender FROM crypto_events WHERE chat_id=?1 AND event_id=?2",
            params![chat_id, event_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).optional()?;
        if let Some((seq, old_packet, old_epoch, old_class, old_sender)) = previous {
            if old_packet != packet
                || old_epoch != epoch as i64
                || old_class != class
                || old_sender != sender
                || route.assigned.is_some_and(|assigned| assigned != seq)
            {
                return Err(DbError::Invalid("crypto_event_conflict".into()));
            }
            tx.commit()?;
            return Ok((seq, false));
        }
        let (user, device) = sender
            .split_once('/')
            .ok_or_else(|| DbError::Invalid("invalid_sender".into()))?;
        let (hash,kind,channel,comments,role):(String,String,bool,bool,String)=tx.query_row(
            "SELECT json_extract(k.commit_blob,'$.roster_hash'),c.kind,c.is_channel,c.comments_enabled,m.role
             FROM chats c JOIN crypto_commits k ON k.chat_id=c.id AND k.commit_hash=c.crypto_commit_hash AND k.epoch=c.key_epoch
             JOIN chat_members m ON m.chat_id=c.id WHERE c.id=?1 AND k.epoch=?2 AND m.user_id=?3",
             params![chat_id,epoch as i64,user],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?.ok_or_else(||DbError::Invalid("stale_crypto_epoch".into()))?;
        let owns = if let Some(certs) = route.remote.get(user) {
            certs.iter().any(|c| c.address.device_id == device)
        } else {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM user_devices WHERE user_id=? AND device_id=?)",
                params![user, device],
                |r| r.get(0),
            )?
        };
        if !owns {
            return Err(DbError::Invalid("crypto_sender_mismatch".into()));
        }
        let roster = Self::checked_roster(&tx, chat_id, now, route)?;
        let envelope: messeger_shared::ratchet::RatchetEnvelope = serde_json::from_str(packet)
            .map_err(|_| DbError::Invalid("invalid_crypto_packet".into()))?;
        let olm = matches!(envelope.payload, messeger_shared::ratchet::Payload::Olm(_));
        if hash != messeger_shared::ratchet::commit::roster_hash(&roster)
            || olm != (kind == "direct" || matches!(class, "room-key" | "key-control"))
            || (channel
                && !matches!(
                    (class, role.as_str()),
                    ("publish", "admin") | ("room-key" | "key-control" | "feedback", _)
                )
                && !(class == "comment" && comments))
            || (!channel && matches!(class, "publish" | "comment"))
        {
            return Err(DbError::Invalid("crypto_roster_or_class_mismatch".into()));
        }
        let source = &roster
            .iter()
            .find(|(c, _)| c.address.device_id == device)
            .ok_or_else(|| DbError::Invalid("invalid_sender".into()))?
            .0
            .address;
        let mut recipients = roster
            .iter()
            .filter(|(c, _)| &c.address != source)
            .map(|(c, _)| c.address.clone())
            .collect::<Vec<_>>();
        if class == "key-control" {
            let messeger_shared::ratchet::Payload::Olm(parts) = &envelope.payload else {
                return Err(DbError::Invalid("expected_olm".into()));
            };
            if parts.len() != 1 || kind != "group" || packet.len() > 8192 {
                return Err(DbError::Invalid("invalid_control".into()));
            }
            let count:i64=tx.query_row("SELECT count(*) FROM crypto_events WHERE chat_id=? AND sender=? AND class='key-control' AND created_at>?",params![chat_id,sender,now.saturating_sub(60000) as i64],|r|r.get(0))?;
            if count >= 20 {
                return Err(DbError::Invalid("ratchet_claim_limit".into()));
            }
            recipients.retain(|a| a == &parts[0].to);
        }
        let peers = route
            .peers
            .iter()
            .map(|(p, caps)| crate::federation::RatchetPeer {
                node_id: &p.node_id,
                public_key: &p.public_key,
                capabilities: Some(caps),
            })
            .collect::<Vec<_>>();
        crate::federation::ratchet_routes(
            &envelope,
            &crate::federation::RatchetRoute {
                local_node: &route.local,
                chat_id,
                event_id,
                sender_device: device,
                generation: source.generation,
                epoch,
                roster_hash: &hash,
                recipients: &recipients,
                peers: &peers,
            },
            now,
        )
        .map_err(|_| DbError::Invalid("invalid_crypto_route".into()))?;
        let seq: i64 = tx.query_row(
            "SELECT MAX(COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=?1),0),COALESCE((SELECT MAX(seq) FROM crypto_events WHERE chat_id=?1),0))+1",
            params![chat_id],
            |r| r.get(0),
        )?;
        if route.assigned.is_some_and(|assigned| assigned != seq) {
            return Err(DbError::Invalid("crypto_sequence_gap".into()));
        }
        let username:String=tx.query_row("SELECT COALESCE(r.username,u.username) FROM users u LEFT JOIN remote_users r ON r.user_id=u.id WHERE u.id=?",[user],|r|r.get(0))?;
        let payload=serde_json::json!({"chat_id":chat_id,"origin":source.node_id,"username":username,"seq":seq,"request":{"class":class,"packet":packet,"event_id":event_id,"epoch":epoch}}).to_string();
        if let Some((node, kind)) = &route.incoming {
            Self::insert_federation_event_tx(
                &tx, node, event_id, kind, now as i64, &payload, now as i64,
            )?;
        }
        if route.local == route.owner {
            let kind = if class == "room-key" {
                "e2ee.to_device"
            } else {
                "e2ee.fanout"
            };
            for peer in peers {
                tx.execute("INSERT INTO federation_outbox(event_id,target_node_id,event_type,payload_json,next_retry_at,created_at) VALUES(?,?,?,?,?5,?5)",params![event_id,peer.node_id,kind,payload,now as i64])?;
            }
        }
        tx.execute(
            "INSERT INTO crypto_events(chat_id,seq,event_id,sender,epoch,class,packet,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![chat_id, seq, event_id, sender, epoch as i64, class, packet, now as i64],
        )?;
        tx.commit()?;
        Ok((seq, true))
    }

    pub(crate) fn crypto_events_after(
        &self,
        chat_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> DbResult<Vec<CryptoEventRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT seq,event_id,sender,epoch,class,packet,created_at FROM crypto_events WHERE chat_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![chat_id, after_seq, limit], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub(crate) fn chat_crypto_mode(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT crypto_mode FROM chats WHERE id=?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub(crate) fn active_ratchet_certificates(
        &self,
        user_id: &str,
        now: u64,
    ) -> DbResult<Vec<(String, String, String, u64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT b.device_id,b.generation,b.cert,u.identity_pubkey FROM device_bundles b
             JOIN users u ON u.id=b.user_id
             JOIN sessions s ON s.id=b.session_id AND s.user_id=b.user_id AND s.device_id=b.device_id
             WHERE b.user_id=?1 AND b.revoked_at IS NULL AND b.expires_at>?2
               AND (s.expires_at IS NULL OR s.expires_at>?2)
             ORDER BY b.device_id,b.generation",
        )?;
        let rows = stmt
            .query_map(params![user_id, now as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<(String, i64, String, Option<String>)>, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(device, generation, cert, root)| {
                root.map(|root| (device, root, cert, generation as u64))
            })
            .collect())
    }

    pub(crate) fn ratchet_pool_available(
        &self,
        user_id: &str,
        device_id: &str,
        now: u64,
    ) -> DbResult<usize> {
        let conn = self.conn();
        let count = conn.query_row(
            "SELECT COUNT(*) FROM device_otk o
             JOIN device_bundles b ON b.device_id=o.device_id AND b.generation=o.generation
             JOIN sessions s ON s.id=b.session_id AND s.user_id=b.user_id AND s.device_id=b.device_id
             WHERE b.user_id=?1 AND b.device_id=?2 AND b.revoked_at IS NULL AND b.expires_at>?3
               AND (s.expires_at IS NULL OR s.expires_at>?3)
               AND b.generation=(SELECT MAX(b2.generation) FROM device_bundles b2
                 WHERE b2.user_id=b.user_id AND b2.device_id=b.device_id)
               AND o.claimed_by IS NULL AND o.expires_at>?3",
            params![user_id, device_id, now as i64],
            |r| r.get::<_, i64>(0),
        )?;
        Ok(count.max(0) as usize)
    }

    pub fn ratchet_bundle_owner(
        &self,
        identity_id: &str,
        device_id: &str,
        generation: u64,
        now: u64,
    ) -> DbResult<Option<(String, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
             "SELECT user_id,cert FROM device_bundles WHERE device_id=?1 AND generation=?2
             AND revoked_at IS NULL AND expires_at>?3 AND EXISTS(SELECT 1 FROM sessions s
             WHERE s.id=device_bundles.session_id AND s.user_id=device_bundles.user_id AND s.device_id=?1
             AND (s.expires_at IS NULL OR s.expires_at>?3))",
        )?;
        let rows = stmt
            .query_map(params![device_id, generation as i64, now as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().find(|(_, raw)| {
            serde_json::from_str::<messeger_shared::ratchet::DeviceCertificate>(raw)
                .is_ok_and(|cert| cert.address.identity_id == identity_id)
        }))
    }

    pub fn has_accepted_common_chat(&self, left: &str, right: &str) -> DbResult<bool> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_members a
             JOIN chat_members b ON b.chat_id=a.chat_id
             JOIN chats c ON c.id=a.chat_id
             WHERE a.user_id=?1 AND b.user_id=?2 AND a.user_id<>b.user_id
               AND a.request_state='none' AND b.request_state='none'
               AND NOT EXISTS(SELECT 1 FROM blocked_users WHERE (blocker_id=?1 AND blocked_id=?2) OR (blocker_id=?2 AND blocked_id=?1))
               AND c.kind<>'saved')",
            params![left, right],
            |r| r.get(0),
        )?)
    }

    /// Remember (or replace) the push token of one installation.
    pub fn set_push_token(
        &self,
        device_id: &str,
        user_id: &str,
        platform: &str,
        token: &str,
        sandbox: bool,
    ) -> DbResult<()> {
        self.set_push_token_with_language(device_id, user_id, platform, token, sandbox, None)
    }

    pub fn set_push_token_with_language(
        &self,
        device_id: &str,
        user_id: &str,
        platform: &str,
        token: &str,
        sandbox: bool,
        language: Option<&str>,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO device_push_tokens
                (device_id, user_id, platform, token, sandbox, updated_at, language)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(device_id) DO UPDATE SET
                user_id = excluded.user_id,
                platform = excluded.platform,
                token = excluded.token,
                sandbox = excluded.sandbox,
                language = excluded.language,
                updated_at = excluded.updated_at",
            params![
                device_id,
                user_id,
                platform,
                token,
                sandbox as i64,
                now_ms(),
                language
            ],
        )?;
        Ok(())
    }

    /// Forget the token of one installation (logout / revoked session).
    pub fn delete_push_token(&self, device_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM device_push_tokens WHERE device_id = ?1",
            params![device_id],
        )?;
        Ok(changed > 0)
    }

    /// Drop a token the push service reported as dead, unless the device has
    /// meanwhile registered a fresh one.
    pub fn delete_push_token_if(&self, device_id: &str, token: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM device_push_tokens WHERE device_id = ?1 AND token = ?2",
            params![device_id, token],
        )?;
        Ok(changed > 0)
    }

    /// Tokens that can receive a blind push for this user.
    pub fn push_tokens_for_user(&self, user_id: &str) -> DbResult<Vec<PushToken>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT p.device_id, p.platform, p.token, p.sandbox, d.session_id, p.language
             FROM device_push_tokens p
             LEFT JOIN user_devices d ON d.device_id = p.device_id
             WHERE p.user_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(PushToken {
                    language: r.get(5)?,
                    device_id: r.get(0)?,
                    platform: r.get(1)?,
                    token: r.get(2)?,
                    sandbox: r.get::<_, i64>(3)? != 0,
                    session_id: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Store (or refresh) one browser push subscription for a device.
    /// Returns the subscription id.
    pub fn upsert_web_push_subscription(
        &self,
        user_id: &str,
        device_id: &str,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        wake_only: bool,
    ) -> DbResult<String> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if wake_only {
            // Rotation must not evict browser subscriptions or leave a gap if the insert fails.
            tx.execute(
                "DELETE FROM web_push_subscriptions
                 WHERE user_id = ?1 AND device_id = ?2 AND wake_only = 1 AND endpoint <> ?3",
                params![user_id, device_id, endpoint],
            )?;
        }
        let now = now_ms();
        tx.execute(
            "INSERT INTO web_push_subscriptions
                (id, user_id, device_id, endpoint, p256dh, auth, wake_only, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(endpoint) DO UPDATE SET
                user_id = excluded.user_id,
                device_id = excluded.device_id,
                p256dh = excluded.p256dh,
                auth = excluded.auth,
                wake_only = excluded.wake_only,
                last_seen_at = excluded.last_seen_at",
            params![
                uuid::Uuid::new_v4().simple().to_string(),
                user_id,
                device_id,
                endpoint,
                p256dh,
                auth,
                wake_only as i64,
                now
            ],
        )?;
        let id: String = tx.query_row(
            "SELECT id FROM web_push_subscriptions WHERE endpoint = ?1",
            params![endpoint],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub(crate) fn web_push_ready(&self, id: &str) -> DbResult<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM web_push_subscriptions WHERE id = ?1
             AND (retry_after_until IS NULL OR retry_after_until <= ?2))",
            params![id, now_ms()],
            |r| r.get(0),
        )?)
    }

    // Unix milliseconds. Concurrent 429s may only extend the pause; an older
    // in-flight success must not clear a still-active deadline.
    pub(crate) fn update_web_push_retry(&self, id: &str, delay_secs: Option<u64>) -> DbResult<()> {
        let now = now_ms();
        let until = delay_secs.map(|seconds| now + seconds as i64 * 1000);
        self.conn().execute(
            "UPDATE web_push_subscriptions SET retry_after_until = ?2 WHERE id = ?1
             AND ((?2 IS NULL AND retry_after_until <= ?3)
               OR (?2 IS NOT NULL AND COALESCE(retry_after_until, 0) < ?2))",
            params![id, until, now],
        )?;
        Ok(())
    }

    /// Remove one subscription owned by `user_id`. A foreign id is reported as
    /// "not found" so ids cannot be probed (IDOR-safe).
    pub fn delete_web_push_subscription(&self, id: &str, user_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM web_push_subscriptions WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )?;
        Ok(changed > 0)
    }

    /// Remove a subscription the push service reported gone (`404`/`410`).
    pub fn delete_web_push_by_endpoint(&self, endpoint: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM web_push_subscriptions WHERE endpoint = ?1",
            params![endpoint],
        )?;
        Ok(changed > 0)
    }

    /// Drop every subscription of a leaving installation (logout, revoke).
    pub fn delete_web_push_for_device(&self, device_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM web_push_subscriptions WHERE device_id = ?1",
            params![device_id],
        )?;
        Ok(())
    }

    /// Subscriptions that may receive a blind push for this user, together with
    /// the session currently bound to their device (to skip live sockets).
    pub fn web_push_for_user(&self, user_id: &str) -> DbResult<Vec<WebPushRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT w.id, w.endpoint, w.p256dh, w.auth, d.session_id, w.wake_only
             FROM web_push_subscriptions w
             LEFT JOIN user_devices d ON d.device_id = w.device_id
             WHERE w.user_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![user_id], |r| {
                Ok(WebPushRow {
                    id: r.get(0)?,
                    endpoint: r.get(1)?,
                    p256dh: r.get(2)?,
                    auth: r.get(3)?,
                    session_id: r.get(4)?,
                    wake_only: r.get::<_, i64>(5)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn wake_web_push_for_device(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> DbResult<Option<crate::webpush::WebPushSubscription>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id, endpoint, p256dh, auth FROM web_push_subscriptions
             WHERE user_id = ?1 AND device_id = ?2 AND wake_only = 1",
                params![user_id, device_id],
                |r| {
                    Ok(crate::webpush::WebPushSubscription {
                        id: r.get(0)?,
                        endpoint: r.get(1)?,
                        p256dh: r.get(2)?,
                        auth: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn delete_wake_web_push_for_device(
        &self,
        user_id: &str,
        device_id: &str,
    ) -> DbResult<bool> {
        let conn = self.conn();
        Ok(conn.execute(
            "DELETE FROM web_push_subscriptions WHERE user_id = ?1 AND device_id = ?2 AND wake_only = 1",
            params![user_id, device_id],
        )? > 0)
    }

    /// Pending media acks of one device.
    pub fn pending_media_for_device(&self, device_id: &str) -> DbResult<Vec<PendingMediaItem>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT mb.media_id, mb.type, mb.mime, mb.size_bytes, mb.sha256,
                    mb.width, mb.height, mb.duration_ms,
                    mb.message_id, mb.chat_id, mb.sender_id, m.e2e_envelope
             FROM media_recipients r
             JOIN media_blobs mb ON mb.media_id = r.media_id
             LEFT JOIN messages m ON m.id = mb.message_id
             WHERE r.device_id = ?1 AND r.state = 'pending' AND mb.status = 'relay'
             ORDER BY mb.created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![device_id], |r| {
                let kind_s: String = r.get(1)?;
                let envelope: Option<String> = r.get(11)?;
                Ok(PendingMediaItem {
                    media: MediaInfo {
                        media_id: r.get(0)?,
                        kind: kind_s.parse::<MediaKind>().unwrap_or(MediaKind::File),
                        mime: r.get(2)?,
                        size_bytes: r.get(3)?,
                        sha256: r.get(4)?,
                        width: r.get(5)?,
                        height: r.get(6)?,
                        duration_ms: r.get(7)?,
                    },
                    message_id: r.get(8)?,
                    chat_id: r.get(9)?,
                    sender_id: r.get(10)?,
                    e2e: envelope.and_then(|s| serde_json::from_str(&s).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Drop every pending ack of a revoked device. Returns `(media_id, path)`
    /// for blobs whose last pending recipient disappeared.
    pub fn drop_device_pending(&self, device_id: &str) -> DbResult<Vec<(String, String)>> {
        let conn = self.conn();
        let ids: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT media_id FROM media_recipients
                 WHERE device_id = ?1 AND state = 'pending'",
            )?;
            let rows = stmt
                .query_map(params![device_id], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        conn.execute(
            "DELETE FROM media_recipients WHERE device_id = ?1 AND state = 'pending'",
            params![device_id],
        )?;
        let mut released = Vec::new();
        for media_id in ids {
            let pending: i64 = conn.query_row(
                "SELECT COUNT(*) FROM media_recipients WHERE media_id = ?1 AND state = 'pending'",
                params![media_id],
                |r| r.get(0),
            )?;
            if pending == 0 {
                let location: Option<(String, String)> = conn
                    .query_row(
                        "SELECT tmp_path, status FROM media_blobs WHERE media_id = ?1",
                        params![media_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((path, status)) = location {
                    if status != "deleted" {
                        released.push((media_id, path));
                    }
                }
            }
        }
        Ok(released)
    }

    /// Published identity keys of every member of a chat. The sender needs these
    /// to wrap the per-message key separately for each active device.
    pub fn chat_member_keys(&self, chat_id: &str) -> DbResult<Vec<ChatMemberKey>> {
        let members = self.chat_member_ids(chat_id)?;
        let mut out = Vec::with_capacity(members.len());
        for user_id in members {
            let Some(user) = self.user_by_id(&user_id)? else {
                continue;
            };
            let role = self
                .chat_member_role(chat_id, &user_id)?
                .unwrap_or_default();
            let devices = self.devices_for_user(&user_id)?;
            let devices = devices
                .into_iter()
                .filter(|d| {
                    d.public_key
                        .as_deref()
                        .is_some_and(|key| !key.trim().is_empty())
                })
                .collect();
            out.push(ChatMemberKey {
                user_id,
                username: user.username,
                display_name: user.display_name,
                public_key: user.public_key,
                role,
                devices,
                avatar_id: user.avatar_id,
                avatar_hash: user.avatar_hash,
                perk_tier: user.perk_tier,
                perk_expires_at: user.perk_expires_at,
            });
        }
        out.sort_by(|a, b| a.username.cmp(&b.username));
        Ok(out)
    }

    pub fn chat_member_ids(&self, chat_id: &str) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT user_id FROM chat_members WHERE chat_id = ?1")?;
        let ids = stmt
            .query_map(params![chat_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    /// Direct-chat peers of `user_id`. Presence only matters for one-to-one
    /// chats, so group members are deliberately left out of the fan-out.
    pub fn direct_chat_peers_for_user(&self, user_id: &str) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT cm2.user_id
             FROM chat_members cm1
             JOIN chats c ON c.id = cm1.chat_id AND c.kind = 'direct'
             JOIN chat_members cm2 ON cm2.chat_id = cm1.chat_id
             WHERE cm1.user_id = ?1 AND cm2.user_id <> ?1",
        )?;
        let ids = stmt
            .query_map(params![user_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    pub fn add_chat_member(&self, chat_id: &str, user_id: &str) -> DbResult<()> {
        self.add_chat_member_with_role(chat_id, user_id, ChatMemberRole::Member)
    }

    pub fn add_chat_member_with_role(
        &self,
        chat_id: &str,
        user_id: &str,
        role: ChatMemberRole,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO chat_members (chat_id, user_id, joined_at, role)
             VALUES (?1, ?2, ?3, ?4)",
            params![chat_id, user_id, now_ms(), role.as_str()],
        )?;
        Ok(())
    }

    /// Role of one user inside a chat, or `None` when they are not a member.
    pub fn chat_member_role(
        &self,
        chat_id: &str,
        user_id: &str,
    ) -> DbResult<Option<ChatMemberRole>> {
        let conn = self.conn();
        let role: Option<String> = conn
            .query_row(
                "SELECT role FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(role.and_then(|s| ChatMemberRole::from_str_opt(&s)))
    }

    pub fn chat_kind(&self, chat_id: &str) -> DbResult<Option<ChatKind>> {
        let conn = self.conn();
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(kind.and_then(|s| ChatKind::from_str_opt(&s)))
    }

    /// Everything the Owner-Node protocol needs from the `chats` row.
    pub fn federated_chat_row(&self, chat_id: &str) -> DbResult<Option<FederatedChatRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id, title, description, is_channel, comments_enabled,
                        created_at, key_epoch, owner_node_id
                   FROM chats WHERE id = ?1",
                params![chat_id],
                |r| {
                    Ok(FederatedChatRow {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        description: r.get(2)?,
                        is_channel: r.get::<_, i64>(3)? != 0,
                        comments_enabled: r.get::<_, i64>(4)? != 0,
                        created_at: r.get(5)?,
                        key_epoch: r.get(6)?,
                        owner_node_id: r.get(7)?,
                    })
                },
            )
            .optional()?)
    }

    /// Apply the owner's metadata to a local projection of the chat.
    pub fn apply_federated_chat_meta(
        &self,
        chat_id: &str,
        title: &str,
        description: Option<&str>,
        is_channel: bool,
        comments_enabled: bool,
        key_epoch: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET title = ?2, description = ?3, is_channel = ?4,
                    comments_enabled = ?5, key_epoch = MAX(key_epoch, ?6)
              WHERE id = ?1",
            params![
                chat_id,
                title,
                description,
                i64::from(is_channel),
                i64::from(comments_enabled && is_channel),
                key_epoch
            ],
        )?;
        Ok(())
    }

    pub fn is_member(&self, chat_id: &str, user_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
            params![chat_id, user_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn member_count(&self, chat_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM chat_members WHERE chat_id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    pub fn admin_count(&self, chat_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM chat_members WHERE chat_id = ?1 AND role = 'admin'",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    /// The member who joined earliest (used for automatic admin transfer).
    pub fn earliest_member(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT user_id FROM chat_members WHERE chat_id = ?1
                 ORDER BY joined_at ASC, rowid ASC LIMIT 1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn update_chat_title(&self, chat_id: &str, title: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET title = ?2 WHERE id = ?1",
            params![chat_id, title],
        )?;
        Ok(())
    }

    /// Set or clear the chat description (`None` clears it).
    pub fn update_chat_description(
        &self,
        chat_id: &str,
        description: Option<&str>,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET description = ?2 WHERE id = ?1",
            params![chat_id, description],
        )?;
        Ok(())
    }

    /// Update the owner's display name, bio and/or read-receipt preference.
    /// `None` leaves a field alone; an empty bio is stored as NULL.
    pub fn update_user_profile(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        bio: Option<&str>,
        read_receipts_enabled: Option<bool>,
    ) -> DbResult<UserDto> {
        let conn = self.conn();
        if let Some(name) = display_name {
            conn.execute(
                "UPDATE users SET display_name = ?2 WHERE id = ?1",
                params![user_id, name],
            )?;
        }
        if let Some(bio) = bio {
            let value = (!bio.trim().is_empty()).then(|| bio.trim());
            conn.execute(
                "UPDATE users SET bio = ?2 WHERE id = ?1",
                params![user_id, value],
            )?;
        }
        if let Some(enabled) = read_receipts_enabled {
            conn.execute(
                "UPDATE users SET read_receipts_enabled = ?2 WHERE id = ?1",
                params![user_id, i64::from(enabled)],
            )?;
        }
        // IMPORTANT: release the connection guard before calling another `Db`
        // method. `conn()` is a non-reentrant `std::sync::Mutex`; re-locking it
        // on the same thread deadlocks the whole relay forever (this exact
        // pattern froze production on a 1 vCPU VPS).
        drop(conn);
        self.user_by_id(user_id)?
            .ok_or_else(|| DbError::NotFound("user not found".into()))
    }

    pub(crate) fn set_perk(
        &self,
        user_id: &str,
        perk: Option<(String, Option<i64>)>,
    ) -> DbResult<UserDto> {
        let (tier, expires) = perk.unzip();
        self.conn().execute(
            "UPDATE users SET perk_tier=?2, perk_expires_at=?3 WHERE id=?1",
            params![user_id, tier, expires.flatten()],
        )?;
        self.user_by_id(user_id)?
            .ok_or_else(|| DbError::NotFound("user not found".into()))
    }

    /// Update the owner's directory and direct-message policy. `None` leaves a
    /// field alone.
    pub fn update_user_privacy(
        &self,
        user_id: &str,
        discoverable: Option<bool>,
        dm_privacy: Option<&str>,
    ) -> DbResult<UserDto> {
        {
            let conn = self.conn();
            if let Some(value) = discoverable {
                conn.execute(
                    "UPDATE users SET discoverable = ?2 WHERE id = ?1",
                    params![user_id, i64::from(value)],
                )?;
            }
            if let Some(value) = dm_privacy {
                conn.execute(
                    "UPDATE users SET dm_privacy = ?2 WHERE id = ?1",
                    params![user_id, value],
                )?;
            }
        }
        self.user_by_id(user_id)?
            .ok_or_else(|| DbError::NotFound("user not found".into()))
    }

    /// Advance the user's read position in a chat. Returns `true` when it moved
    /// forward (so the relay only broadcasts real changes).
    pub fn mark_chat_read(
        &self,
        chat_id: &str,
        user_id: &str,
        last_read_seq: i64,
    ) -> DbResult<bool> {
        let conn = self.conn();
        let current: Option<i64> = conn
            .query_row(
                "SELECT last_read_seq FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(false);
        };
        if last_read_seq <= current {
            return Ok(false);
        }
        conn.execute(
            "UPDATE chat_members SET last_read_seq = ?3 WHERE chat_id = ?1 AND user_id = ?2",
            params![chat_id, user_id, last_read_seq],
        )?;
        Ok(true)
    }

    /// Read the requesting member's “clear history” boundary. A non-member gets
    /// `0`; callers check membership separately when they need a 404.
    pub fn cleared_before_seq(&self, chat_id: &str, user_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        let boundary: Option<i64> = conn
            .query_row(
                "SELECT cleared_before_seq FROM chat_members
                 WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(boundary.unwrap_or(0))
    }

    /// Raise the member's per-device “clear history” boundary monotonically.
    /// Returns the effective boundary and whether it actually moved, so callers
    /// only broadcast a redundant no-op to the account's other sessions.
    pub fn set_cleared_before_seq(
        &self,
        chat_id: &str,
        user_id: &str,
        cleared_before_seq: i64,
    ) -> DbResult<(i64, bool)> {
        let conn = self.conn();
        let current: Option<i64> = conn
            .query_row(
                "SELECT cleared_before_seq FROM chat_members
                 WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Err(DbError::NotFound("chat member not found".into()));
        };
        let target = current.max(cleared_before_seq.max(0));
        let advanced = target > current;
        if advanced {
            conn.execute(
                "UPDATE chat_members SET cleared_before_seq = MAX(cleared_before_seq, ?3)
                 WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id, target],
            )?;
        }
        Ok((target, advanced))
    }

    pub fn read_receipts_enabled(&self, user_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let value: Option<i64> = conn
            .query_row(
                "SELECT read_receipts_enabled FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(value.unwrap_or(1) != 0)
    }

    pub fn remove_chat_member(&self, chat_id: &str, user_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
            params![chat_id, user_id],
        )?;
        Ok(())
    }

    pub fn set_chat_member_role(
        &self,
        chat_id: &str,
        user_id: &str,
        role: ChatMemberRole,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chat_members SET role = ?3 WHERE chat_id = ?1 AND user_id = ?2",
            params![chat_id, user_id, role.as_str()],
        )?;
        Ok(())
    }

    /// Drop a group nobody belongs to any more (messages cascade).
    pub fn delete_chat(&self, chat_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM chats WHERE id = ?1", params![chat_id])?;
        Ok(())
    }

    // -- avatars ----------------------------------------------------------

    /// Store (or replace) an avatar for a user or a chat. The old blob row is
    /// removed so a re-upload does not leak stale bytes.
    pub fn set_avatar(
        &self,
        owner_kind: &str,
        owner_id: &str,
        avatar_id: &str,
        bytes: &[u8],
        mime: &str,
        hash: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM avatars WHERE owner_kind = ?1 AND owner_id = ?2",
            params![owner_kind, owner_id],
        )?;
        conn.execute(
            "INSERT INTO avatars (avatar_id, owner_kind, owner_id, bytes, mime, hash, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![avatar_id, owner_kind, owner_id, bytes, mime, hash, now_ms()],
        )?;
        let (table, column) = match owner_kind {
            "user" => ("users", "id"),
            "chat" => ("chats", "id"),
            _ => return Ok(()),
        };
        conn.execute(
            &format!("UPDATE {table} SET avatar_id = ?2, avatar_hash = ?3 WHERE {column} = ?1"),
            params![owner_id, avatar_id, hash],
        )?;
        Ok(())
    }

    pub fn clear_avatar(&self, owner_kind: &str, owner_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM avatars WHERE owner_kind = ?1 AND owner_id = ?2",
            params![owner_kind, owner_id],
        )?;
        let (table, column) = match owner_kind {
            "user" => ("users", "id"),
            "chat" => ("chats", "id"),
            _ => return Ok(()),
        };
        conn.execute(
            &format!("UPDATE {table} SET avatar_id = NULL, avatar_hash = NULL WHERE {column} = ?1"),
            params![owner_id],
        )?;
        Ok(())
    }

    pub fn avatar(&self, avatar_id: &str) -> DbResult<Option<(Vec<u8>, String, String)>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT bytes, mime, hash FROM avatars WHERE avatar_id = ?1",
                params![avatar_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    // -- pinned messages ---------------------------------------------------

    /// `None` unpins. The caller enforces group-admin / direct-chat rights.
    pub fn set_pinned_message(&self, chat_id: &str, message_id: Option<&str>) -> DbResult<()> {
        let conn = self.conn();
        if let Some(message_id) = message_id {
            let belongs: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1 AND chat_id = ?2 AND deleted = 0)",
                params![message_id, chat_id],
                |r| r.get(0),
            )?;
            if !belongs {
                return Err(DbError::Invalid(
                    "message does not belong to the chat".into(),
                ));
            }
        }
        conn.execute(
            "UPDATE chats SET pinned_message_id = ?2 WHERE id = ?1",
            params![chat_id, message_id],
        )?;
        Ok(())
    }

    pub fn set_last_seen(&self, user_id: &str, ts: i64) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE users SET last_seen_at = ?2 WHERE id = ?1",
            params![user_id, ts],
        )?;
        Ok(())
    }

    pub fn last_seen_at(&self, user_id: &str) -> DbResult<Option<i64>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT last_seen_at FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Media ids attached to a message (for delete-for-everyone cleanup).
    pub fn media_ids_for_message(&self, message_id: &str) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT media_id FROM media_blobs WHERE message_id = ?1")?;
        let ids = stmt
            .query_map(params![message_id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    // -- messages ---------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn insert_message(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
    ) -> DbResult<i64> {
        self.insert_thread_message(
            id,
            chat_id,
            sender_id,
            kind,
            body,
            media_id,
            e2e_envelope,
            created_at,
            reply_to_message_id,
            None,
        )
    }

    /// Insert one row, optionally as a comment of a channel feed post. Only
    /// top-level rows (posts, normal messages, system lines) bump the chat's
    /// `last_message_at`, so comments never reorder the chat list.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_thread_message(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        thread_root_id: Option<&str>,
    ) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let seq = Self::insert_thread_message_tx(
            &tx,
            id,
            chat_id,
            sender_id,
            kind,
            body,
            media_id,
            e2e_envelope,
            created_at,
            reply_to_message_id,
            thread_root_id,
        )?;
        tx.commit()?;
        Ok(seq)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_thread_message_tx(
        tx: &Connection,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        thread_root_id: Option<&str>,
    ) -> DbResult<i64> {
        let next_seq: i64 = tx.query_row(
            "SELECT MAX(COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=?1),0),COALESCE((SELECT MAX(seq) FROM crypto_events WHERE chat_id=?1),0))+1",
            params![chat_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, seq, kind, body, media_id, e2e_envelope, created_at,
                 reply_to_message_id, thread_root_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                chat_id,
                sender_id,
                next_seq,
                kind.as_str(),
                body,
                media_id,
                e2e_envelope,
                created_at,
                reply_to_message_id,
                thread_root_id
            ],
        )?;
        if thread_root_id.is_none() {
            tx.execute(
                "UPDATE chats SET last_message_at = ?1 WHERE id = ?2",
                params![created_at, chat_id],
            )?;
        }
        Ok(next_seq)
    }

    /// Only official channels can store media without an envelope.
    pub(crate) fn require_media_e2e(
        &self,
        chat_id: &str,
        raw: Option<&str>,
    ) -> DbResult<Option<E2eEnvelope>> {
        Self::check_media_encryption(&self.conn(), chat_id, raw.is_some())?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let env = serde_json::from_str(raw)
            .map_err(|_| DbError::Invalid("invalid e2e envelope".into()))?;
        validate_e2e_envelope(&env).map_err(|msg| DbError::Invalid(msg.into()))?;
        Ok(Some(env))
    }

    fn check_media_encryption(conn: &Connection, chat_id: &str, encrypted: bool) -> DbResult<()> {
        let official: bool = conn.query_row(
            "SELECT is_official FROM chats WHERE id = ?1",
            [chat_id],
            |r| r.get(0),
        )?;
        check_message_encryption(official, encrypted).map_err(|msg| DbError::Invalid(msg.into()))
    }

    pub(crate) fn commit_media_message(
        &self,
        req: &crate::relay::AcceptMedia,
        media: &MediaInfo,
        path: &str,
        created_at: i64,
    ) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::check_media_encryption(&tx, &req.chat_id, req.e2e_envelope.is_some())?;
        Self::insert_media_blob_tx(
            &tx,
            media,
            &req.message_id,
            &req.chat_id,
            &req.sender_id,
            path,
            created_at,
            0,
            false,
        )?;
        let seq = Self::insert_thread_message_tx(
            &tx,
            &req.message_id,
            &req.chat_id,
            &req.sender_id,
            MessageKind::Media,
            None,
            Some(&media.media_id),
            req.e2e_envelope.as_deref(),
            created_at,
            req.reply_to_message_id.as_deref(),
            req.thread_root_id.as_deref(),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    /// The message id is the submit deduplication marker. Publish it only with
    /// its media reference and every delivery, including the origin's echo.
    pub(crate) fn commit_group_submit(
        &self,
        sender: &str,
        payload: &crate::federation::GroupFanoutPayload,
        now: i64,
    ) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut fanout = payload.clone();
        let id = &payload.message_id;
        let chat = &payload.chat_id;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?1)",
            [id],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(false);
        }
        let media_id = match (&payload.media, &payload.media_origin_id) {
            (Some(media), Some(origin)) => {
                let info = MediaInfo {
                    media_id: uuid::Uuid::new_v4().to_string(),
                    kind: media.kind,
                    mime: media.mime.clone(),
                    size_bytes: media.size_bytes,
                    sha256: media.sha256.clone(),
                    width: media.width,
                    height: media.height,
                    duration_ms: media.duration_ms,
                };
                Self::insert_remote_media_tx(
                    &tx,
                    &info,
                    id,
                    chat,
                    sender,
                    payload
                        .media_origin_node_id
                        .as_ref()
                        .unwrap_or(&payload.sender_node_id),
                    origin,
                    media.blake3.as_deref(),
                    payload.created_at,
                )?;
                Some(info.media_id)
            }
            _ => None,
        };
        let envelope = payload
            .e2e
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| DbError::Invalid(e.to_string()))?;
        fanout.seq = Self::insert_federated_group_message_tx(
            &tx,
            id,
            chat,
            sender,
            MessageKind::from_str_opt(&payload.kind).unwrap_or(MessageKind::Text),
            None,
            media_id.as_deref(),
            envelope.as_deref(),
            payload.created_at,
            payload.reply_to_message_id.as_deref(),
            payload.thread_root_id.as_deref(),
            None,
        )?;
        let json = serde_json::to_string(&fanout).map_err(|e| DbError::Invalid(e.to_string()))?;
        tx.execute(
            "INSERT INTO federation_outbox
                (event_id, target_node_id, event_type, payload_json, next_retry_at, created_at)
             SELECT DISTINCT ?1, u.remote_node_id, ?2, ?3, ?4, ?4
             FROM chat_members m JOIN users u ON u.id = m.user_id
             WHERE m.chat_id = ?5 AND u.remote_node_id IS NOT NULL",
            params![
                uuid::Uuid::new_v4().to_string(),
                crate::federation::EVENT_GROUP_FANOUT,
                json,
                now,
                chat
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Stage 3A: insert a message with the sequence number chosen by the group
    /// owner. `canonical_seq = Some(seq)` stores exactly the owner's number (the
    /// fanout path); `None` means this node *is* the owner and assigns the next
    /// one. Member nodes never invent their own seq, so every node agrees on the
    /// order. Idempotent by message id.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_federated_group_message(
        &self,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        thread_root_id: Option<&str>,
        canonical_seq: Option<i64>,
    ) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let seq = Self::insert_federated_group_message_tx(
            &tx,
            id,
            chat_id,
            sender_id,
            kind,
            body,
            media_id,
            e2e_envelope,
            created_at,
            reply_to_message_id,
            thread_root_id,
            canonical_seq,
        )?;
        tx.commit()?;
        Ok(seq)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_federated_group_message_tx(
        tx: &Connection,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        thread_root_id: Option<&str>,
        canonical_seq: Option<i64>,
    ) -> DbResult<i64> {
        let existing: Option<i64> = tx
            .query_row("SELECT seq FROM messages WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(seq) = existing {
            let Some(next_seq) = canonical_seq else {
                return Ok(seq);
            };
            // The origin stored an optimistic copy before submitting it; moving
            // it onto the owner's seq is what makes all nodes converge.
            tx.execute(
                "UPDATE messages SET seq = ?2 WHERE id = ?1",
                params![id, next_seq],
            )?;
            return Ok(next_seq);
        }
        let next_seq = match canonical_seq {
            Some(seq) => seq,
            None => tx.query_row(
                "SELECT MAX(COALESCE((SELECT MAX(seq) FROM messages WHERE chat_id=?1),0),COALESCE((SELECT MAX(seq) FROM crypto_events WHERE chat_id=?1),0))+1",
                [chat_id],
                |r| r.get(0),
            )?,
        };
        tx.execute(
            "INSERT INTO messages
                (id, chat_id, sender_id, seq, kind, body, media_id, e2e_envelope, created_at,
                 reply_to_message_id, thread_root_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                chat_id,
                sender_id,
                next_seq,
                kind.as_str(),
                body,
                media_id,
                e2e_envelope,
                created_at,
                reply_to_message_id,
                thread_root_id
            ],
        )?;
        if thread_root_id.is_none() {
            tx.execute(
                "UPDATE chats SET last_message_at = ?1 WHERE id = ?2",
                params![created_at, chat_id],
            )?;
        }
        Ok(next_seq)
    }

    /// A retry must see either the message and its inbox marker, or neither.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_incoming_message(
        &self,
        node: &str,
        event: &crate::federation::FederationEventEnvelope,
        id: &str,
        chat_id: &str,
        sender_id: &str,
        kind: MessageKind,
        body: Option<&str>,
        media_id: Option<&str>,
        e2e_envelope: Option<&str>,
        created_at: i64,
        reply_to_message_id: Option<&str>,
        thread_root_id: Option<&str>,
        canonical_seq: Option<i64>,
    ) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !Self::insert_federation_event_tx(
            &tx,
            node,
            &event.event_id,
            &event.event_type,
            event.created_at,
            &event.payload.to_string(),
            now_ms(),
        )? {
            return Ok(false);
        }
        if canonical_seq.is_some() {
            Self::insert_federated_group_message_tx(
                &tx,
                id,
                chat_id,
                sender_id,
                kind,
                body,
                media_id,
                e2e_envelope,
                created_at,
                reply_to_message_id,
                thread_root_id,
                canonical_seq,
            )?;
        } else {
            Self::insert_thread_message_tx(
                &tx,
                id,
                chat_id,
                sender_id,
                kind,
                body,
                media_id,
                e2e_envelope,
                created_at,
                reply_to_message_id,
                thread_root_id,
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Insert a server-generated timeline event (group changes). Returns the
    /// stored message so it can be broadcast.
    pub fn insert_system_message(
        &self,
        chat_id: &str,
        sender_id: &str,
        body: &str,
        created_at: i64,
    ) -> DbResult<MessageDto> {
        let id = uuid::Uuid::new_v4().to_string();
        let seq = self.insert_message(
            &id,
            chat_id,
            sender_id,
            MessageKind::System,
            Some(body),
            None,
            None,
            created_at,
            None,
        )?;
        Ok(MessageDto {
            id,
            chat_id: chat_id.to_string(),
            sender_id: sender_id.to_string(),
            seq,
            kind: MessageKind::System,
            body: Some(body.to_string()),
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
        })
    }

    pub fn message_by_id(&self, id: &str) -> DbResult<Option<MessageDto>> {
        let row = {
            let conn = self.conn();
            conn.query_row(
                "SELECT m.id, m.chat_id, m.sender_id, m.seq, m.kind, m.body, m.media_id,
                        m.created_at, m.e2e_envelope, m.reply_to_message_id, m.edited_at,
                        m.deleted, m.thread_root_id,
                        (SELECT COUNT(*) FROM messages c
                          WHERE c.chat_id = m.chat_id AND c.thread_root_id = m.id
                            AND c.deleted = 0),
                        (SELECT COUNT(*) FROM message_views v WHERE v.message_id = m.id)
                 FROM messages m WHERE m.id = ?1",
                params![id],
                map_message,
            )
            .optional()?
            // Drop the connection guard before resolving media rows: `media_info`
            // locks the same mutex, so holding it here would deadlock.
        };
        match row {
            Some(mut m) => {
                if let Some(media) = &m.media {
                    let full = self.media_info(&media.media_id)?;
                    if let Some(info) = full {
                        m.media = Some(info);
                    }
                }
                m.reactions = self.reactions_for(&m.id)?;
                Ok(Some(m))
            }
            None => Ok(None),
        }
    }

    /// Aggregate reactions of one message as emoji groups.
    pub fn reactions_for(&self, message_id: &str) -> DbResult<Vec<ReactionDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT emoji, user_id FROM message_reactions
             WHERE message_id = ?1 ORDER BY created_at ASC, emoji ASC",
        )?;
        let rows = stmt
            .query_map(params![message_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(group_reactions(rows))
    }

    /// Toggle one user's reaction on a message. One reaction per user per
    /// message; picking the same emoji removes it. Returns the new aggregate.
    pub fn toggle_reaction(
        &self,
        message_id: &str,
        user_id: &str,
        emoji: &str,
    ) -> DbResult<Vec<ReactionDto>> {
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT emoji FROM message_reactions WHERE message_id = ?1 AND user_id = ?2",
                params![message_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing.as_deref() == Some(emoji) {
            conn.execute(
                "DELETE FROM message_reactions WHERE message_id = ?1 AND user_id = ?2",
                params![message_id, user_id],
            )?;
        } else {
            conn.execute(
                "INSERT INTO message_reactions (message_id, user_id, emoji, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(message_id, user_id) DO UPDATE SET emoji = excluded.emoji,
                    created_at = excluded.created_at",
                params![message_id, user_id, emoji, now_ms()],
            )?;
        }
        drop(conn);
        self.reactions_for(message_id)
    }

    /// Author edit: replace the ciphertext and stamp `edited_at`. The plaintext
    /// `body` must also be cleared when upgrading a legacy message.
    pub fn edit_message(&self, id: &str, e2e_envelope: &str, edited_at: i64) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET e2e_envelope = ?2, edited_at = ?3, body = NULL
             WHERE id = ?1 AND deleted = 0 AND kind = 'text'",
            params![id, e2e_envelope, edited_at],
        )?;
        Ok(())
    }

    /// Delete for everyone: wipe body, envelope and media pointer, stamp a
    /// monotonic per-chat tombstone and roll the chat preview back.
    ///
    /// Returns the tombstone stamp (`deleted_at`). Repeating the call for an
    /// already-deleted row is idempotent and returns the original stamp.
    pub fn delete_message_for_all(&self, id: &str) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row: Option<(String, i64, Option<i64>)> = tx
            .query_row(
                "SELECT chat_id, deleted, deleted_at FROM messages WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((chat_id, already_deleted, existing_at)) = row else {
            return Ok(0);
        };
        if already_deleted != 0 {
            return Ok(existing_at.unwrap_or(0));
        }
        let max_at: Option<i64> = tx.query_row(
            "SELECT MAX(deleted_at) FROM messages WHERE chat_id = ?1",
            params![chat_id],
            |r| r.get(0),
        )?;
        // `now_ms` can repeat inside one millisecond (and the wall clock can
        // step back), so the stamp is `max(now, previous + 1)` per chat.
        let deleted_at = now_ms().max(max_at.unwrap_or(0) + 1).max(1);
        tx.execute(
            "UPDATE messages SET deleted = 1, body = NULL, e2e_envelope = NULL,
                media_id = NULL, edited_at = NULL, deleted_at = ?2 WHERE id = ?1",
            params![id, deleted_at],
        )?;
        tx.execute(
            "DELETE FROM message_reactions WHERE message_id = ?1",
            params![id],
        )?;
        // The last message can be gone now: rewind the chat list timestamp to
        // the newest surviving root post (comments never reorder a chat) and
        // drop a pin that pointed at the tombstone.
        tx.execute(
            "UPDATE chats SET
                 last_message_at = COALESCE(
                     (SELECT MAX(m.created_at) FROM messages m
                       WHERE m.chat_id = ?1 AND m.deleted = 0
                         AND m.thread_root_id IS NULL), created_at),
                 pinned_message_id = CASE WHEN pinned_message_id = ?2
                     THEN NULL ELSE pinned_message_id END
              WHERE id = ?1",
            params![chat_id, id],
        )?;
        tx.commit()?;
        Ok(deleted_at)
    }

    /// Tombstones of one chat newer than `after`, oldest first.
    pub fn deletions_since(
        &self,
        chat_id: &str,
        after: i64,
        limit: i64,
    ) -> DbResult<Vec<MessageDeletionDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, chat_id, deleted_at, thread_root_id FROM messages
             WHERE chat_id = ?1 AND deleted = 1 AND deleted_at IS NOT NULL
               AND deleted_at > ?2
             ORDER BY deleted_at ASC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![chat_id, after, limit], |r| {
                Ok(MessageDeletionDto {
                    message_id: r.get(0)?,
                    chat_id: r.get(1)?,
                    deleted_at: r.get(2)?,
                    thread_root_id: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Current pinned message of a chat (`None` when nothing is pinned).
    pub fn pinned_message_id(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT pinned_message_id FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn messages_after(
        &self,
        chat_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> DbResult<Vec<MessageDto>> {
        let rows = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT m.id, m.chat_id, m.sender_id, m.seq, m.kind, m.body, m.media_id,
                        m.created_at, m.e2e_envelope, m.reply_to_message_id, m.edited_at,
                        m.deleted, m.thread_root_id,
                        (SELECT COUNT(*) FROM messages c
                          WHERE c.chat_id = m.chat_id AND c.thread_root_id = m.id
                            AND c.deleted = 0),
                        (SELECT COUNT(*) FROM message_views v WHERE v.message_id = m.id)
                 FROM messages m
                 WHERE m.chat_id = ?1 AND m.seq > ?2 AND m.deleted = 0
                   AND m.thread_root_id IS NULL
                 ORDER BY m.seq ASC LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![chat_id, after_seq, limit], map_message)?
                .collect::<Result<Vec<_>, _>>()?;
            rows
            // Guard released here; `media_info` below takes the same mutex.
        };
        let mut out = Vec::with_capacity(rows.len());
        for mut m in rows {
            if let Some(media) = &m.media {
                m.media = self.media_info(&media.media_id)?;
            }
            m.reactions = self.reactions_for(&m.id)?;
            out.push(m);
        }
        Ok(out)
    }

    /// Comments of one channel feed post, newest-first window returned in
    /// ascending order (same shape as history pagination, but per thread).
    pub fn comments_for_post(
        &self,
        chat_id: &str,
        root_message_id: &str,
        before_seq: Option<i64>,
        limit: i64,
    ) -> DbResult<Vec<MessageDto>> {
        let rows = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT m.id, m.chat_id, m.sender_id, m.seq, m.kind, m.body, m.media_id,
                        m.created_at, m.e2e_envelope, m.reply_to_message_id, m.edited_at,
                        m.deleted, m.thread_root_id,
                        (SELECT COUNT(*) FROM messages c
                          WHERE c.chat_id = m.chat_id AND c.thread_root_id = m.id
                            AND c.deleted = 0),
                        (SELECT COUNT(*) FROM message_views v WHERE v.message_id = m.id)
                 FROM messages m
                 WHERE m.chat_id = ?1 AND m.thread_root_id = ?2 AND m.deleted = 0
                   AND (?3 IS NULL OR m.seq < ?3)
                 ORDER BY m.seq DESC LIMIT ?4",
            )?;
            let rows = stmt
                .query_map(
                    params![chat_id, root_message_id, before_seq, limit],
                    map_message,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut out = Vec::with_capacity(rows.len());
        for mut m in rows {
            if let Some(media) = &m.media {
                m.media = self.media_info(&media.media_id)?;
            }
            m.reactions = self.reactions_for(&m.id)?;
            out.push(m);
        }
        // Newest-first window -> ascending for rendering.
        out.reverse();
        Ok(out)
    }

    /// Number of live comments under one feed post.
    pub fn comments_count(&self, chat_id: &str, root_message_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE chat_id = ?1 AND thread_root_id = ?2 AND deleted = 0",
            params![chat_id, root_message_id],
            |r| r.get(0),
        )?)
    }

    /// Mark feed posts as viewed by one account (idempotent). Returns the fresh
    /// unique-viewer count for every post that exists in this chat.
    pub fn record_message_views(
        &self,
        chat_id: &str,
        message_ids: &[String],
        user_id: &str,
    ) -> DbResult<Vec<(String, i64)>> {
        let now = now_ms();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = Vec::new();
        for id in message_ids {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM messages
                     WHERE id = ?1 AND chat_id = ?2 AND thread_root_id IS NULL AND deleted = 0",
                    params![id, chat_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                continue;
            }
            tx.execute(
                "INSERT OR IGNORE INTO message_views (message_id, chat_id, user_id, viewed_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, chat_id, user_id, now],
            )?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM message_views WHERE message_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            out.push((id.clone(), count));
        }
        tx.commit()?;
        Ok(out)
    }

    /// Channel flags of one chat: `(is_channel, comments_enabled, is_official)`.
    pub fn chat_channel_flags(&self, chat_id: &str) -> DbResult<Option<(bool, bool, bool)>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT is_channel, comments_enabled, is_official FROM chats WHERE id = ?1",
                params![chat_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?)
    }

    /// Toggle news-channel flags. Comments can only be enabled on a channel.
    pub fn set_channel_settings(
        &self,
        chat_id: &str,
        is_channel: Option<bool>,
        comments_enabled: Option<bool>,
    ) -> DbResult<()> {
        let conn = self.conn();
        if let Some(value) = is_channel {
            conn.execute(
                "UPDATE chats SET is_channel = ?2 WHERE id = ?1",
                params![chat_id, i64::from(value)],
            )?;
            if !value {
                conn.execute(
                    "UPDATE chats SET comments_enabled = 0 WHERE id = ?1",
                    params![chat_id],
                )?;
            }
        }
        if let Some(value) = comments_enabled {
            let channel: i64 = conn.query_row(
                "SELECT is_channel FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )?;
            if channel != 0 {
                conn.execute(
                    "UPDATE chats SET comments_enabled = ?2 WHERE id = ?1",
                    params![chat_id, i64::from(value)],
                )?;
            }
        }
        Ok(())
    }

    /// The single built-in «Объявления узла» channel. Idempotent: creates it on
    /// first start, heals its title/description/flags afterwards (an older
    /// database carries the previous title) and enrolls every existing account.
    /// Returns the chat id.
    pub fn ensure_official_channel(&self) -> DbResult<String> {
        const TITLE: &str = "Объявления узла";
        const DESCRIPTION: &str = "Объявления администратора этого узла";
        let conn = self.conn();
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM chats WHERE is_official = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let chat_id = match existing {
            Some(id) => {
                conn.execute(
                    "UPDATE chats SET kind = 'group', title = ?2, description = ?3,
                            is_channel = 1, comments_enabled = 1
                     WHERE id = ?1",
                    params![id, TITLE, DESCRIPTION],
                )?;
                id
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let now = now_ms();
                conn.execute(
                    "INSERT INTO chats (id, kind, title, description, created_at,
                            last_message_at, is_channel, comments_enabled, is_official)
                     VALUES (?1, 'group', ?2, ?3, ?4, ?4, 1, 1, 1)",
                    params![id, TITLE, DESCRIPTION, now],
                )?;
                id
            }
        };
        conn.execute(
            "INSERT OR IGNORE INTO chat_members (chat_id, user_id, joined_at, role)
             SELECT ?1, id, ?2, 'member' FROM users WHERE id <> 'system:community'",
            params![chat_id, now_ms()],
        )?;
        Ok(chat_id)
    }

    /// Id of the official channel, without creating it.
    pub fn official_channel_id(&self) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id FROM chats WHERE is_official = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Replace the plaintext body of a server-authored post (official news).
    pub fn set_message_body(
        &self,
        message_id: &str,
        body: Option<&str>,
        edited_at: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE messages SET body = ?2, edited_at = ?3 WHERE id = ?1",
            params![message_id, body, edited_at],
        )?;
        Ok(())
    }

    /// Enroll one account (a freshly registered user) into the official channel
    /// when it exists. Returns the chat id so the caller can greet it.
    pub fn enroll_in_official_channel(&self, user_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        let chat_id: Option<String> = conn
            .query_row(
                "SELECT id FROM chats WHERE is_official = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(chat_id) = chat_id else {
            return Ok(None);
        };
        conn.execute(
            "INSERT OR IGNORE INTO chat_members (chat_id, user_id, joined_at, role)
             VALUES (?1, ?2, ?3, 'member')",
            params![chat_id, user_id, now_ms()],
        )?;
        Ok(Some(chat_id))
    }

    /// Grant group-admin role in the official channel to the listed usernames.
    pub fn grant_official_channel_admins(&self, usernames: &[String]) -> DbResult<usize> {
        let conn = self.conn();
        let chat_id: Option<String> = conn
            .query_row(
                "SELECT id FROM chats WHERE is_official = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(chat_id) = chat_id else {
            return Ok(0);
        };
        let mut granted = 0;
        for name in usernames {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            granted += conn.execute(
                "UPDATE chat_members SET role = 'admin'
                 WHERE chat_id = ?1 AND user_id IN (SELECT id FROM users WHERE LOWER(username) = LOWER(?2))",
                params![chat_id, trimmed],
            )?;
        }
        Ok(granted)
    }

    /// Feed post / comment lookup for permission checks: `(thread_root_id,
    /// deleted)`, or `None` when the message is not in this chat.
    pub fn message_thread(
        &self,
        chat_id: &str,
        message_id: &str,
    ) -> DbResult<Option<(Option<String>, bool)>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT thread_root_id, deleted FROM messages WHERE id = ?1 AND chat_id = ?2",
                params![message_id, chat_id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?)
    }

    // -- media ------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn insert_media_blob(
        &self,
        media: &MediaInfo,
        message_id: &str,
        chat_id: &str,
        sender_id: &str,
        tmp_path: &str,
        created_at: i64,
        expires_at: i64,
        is_preview: bool,
    ) -> DbResult<()> {
        Self::insert_media_blob_tx(
            &self.conn(),
            media,
            message_id,
            chat_id,
            sender_id,
            tmp_path,
            created_at,
            expires_at,
            is_preview,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_media_blob_tx(
        conn: &Connection,
        media: &MediaInfo,
        message_id: &str,
        chat_id: &str,
        sender_id: &str,
        tmp_path: &str,
        created_at: i64,
        expires_at: i64,
        is_preview: bool,
    ) -> DbResult<()> {
        conn.execute(
            "INSERT INTO media_blobs
                (media_id, message_id, chat_id, sender_id, type, mime, size_bytes, tmp_path,
                 sha256, status, created_at, expires_at, width, height, duration_ms, is_preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'relay', ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                media.media_id,
                message_id,
                chat_id,
                sender_id,
                media.kind.as_str(),
                media.mime,
                media.size_bytes,
                tmp_path,
                media.sha256,
                created_at,
                expires_at,
                media.width,
                media.height,
                media.duration_ms,
                i64::from(is_preview)
            ],
        )?;
        Ok(())
    }

    /// Register a blob that still belongs to another node. The local row has a
    /// fresh `media_id` and no file yet: [`crate::api`] fetches the bytes lazily
    /// over S2S, verifies the BLAKE3 root and only then caches them.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_remote_media_blob(
        &self,
        media: &MediaInfo,
        message_id: &str,
        chat_id: &str,
        sender_id: &str,
        remote_node_id: &str,
        remote_media_id: &str,
        remote_blake3: Option<&str>,
        created_at: i64,
    ) -> DbResult<()> {
        Self::insert_remote_media_tx(
            &self.conn(),
            media,
            message_id,
            chat_id,
            sender_id,
            remote_node_id,
            remote_media_id,
            remote_blake3,
            created_at,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_remote_media_tx(
        conn: &Connection,
        media: &MediaInfo,
        message_id: &str,
        chat_id: &str,
        sender_id: &str,
        remote_node_id: &str,
        remote_media_id: &str,
        remote_blake3: Option<&str>,
        created_at: i64,
    ) -> DbResult<()> {
        conn.execute(
            "INSERT INTO media_blobs
                (media_id, message_id, chat_id, sender_id, type, mime, size_bytes, tmp_path,
                 sha256, status, created_at, expires_at, width, height, duration_ms,
                 remote_node_id, remote_media_id, remote_blake3)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, 'remote', ?9, 0, ?10, ?11, ?12,
                     ?13, ?14, ?15)",
            params![
                media.media_id,
                message_id,
                chat_id,
                sender_id,
                media.kind.as_str(),
                media.mime,
                media.size_bytes,
                media.sha256,
                created_at,
                media.width,
                media.height,
                media.duration_ms,
                remote_node_id,
                remote_media_id,
                remote_blake3,
            ],
        )?;
        Ok(())
    }

    /// Remote provenance of a blob (`None` for a normal relay blob).
    pub fn remote_media(&self, media_id: &str) -> DbResult<Option<RemoteMediaRow>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT media_id, remote_node_id, remote_media_id, remote_blake3, status, tmp_path
                   FROM media_blobs
                  WHERE media_id = ?1 AND remote_node_id IS NOT NULL",
                params![media_id],
                |r| {
                    Ok(RemoteMediaRow {
                        media_id: r.get(0)?,
                        remote_node_id: r.get(1)?,
                        remote_media_id: r.get(2)?,
                        remote_blake3: r.get(3)?,
                        status: r.get(4)?,
                        tmp_path: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Local media id of a blob that arrived from `(remote_node_id,
    /// remote_media_id)`. The origin node keeps the original id, so its own
    /// fanout can resolve the already-stored row.
    pub fn media_id_by_remote(
        &self,
        remote_node_id: &str,
        remote_media_id: &str,
    ) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT media_id FROM media_blobs
                  WHERE remote_node_id = ?1 AND remote_media_id = ?2 LIMIT 1",
                params![remote_node_id, remote_media_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// A fetched remote blob is now a normal local relay blob with a real path
    /// and a fresh TTL; its device acks are armed by the caller.
    pub fn mark_remote_media_cached(
        &self,
        media_id: &str,
        tmp_path: &str,
        expires_at: i64,
        recipients: &[(String, String)],
    ) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "UPDATE media_blobs SET tmp_path = ?2, expires_at = ?3, status = 'relay'
              WHERE media_id = ?1 AND status = 'remote'
                AND EXISTS (SELECT 1 FROM messages m WHERE m.id = media_blobs.message_id
                            AND m.chat_id = media_blobs.chat_id AND m.deleted = 0)",
            params![media_id, tmp_path, expires_at],
        )?;
        if changed == 0 {
            return Err(DbError::Gone(format!("media {media_id}")));
        }
        for (device_id, user_id) in recipients {
            tx.execute(
                "INSERT OR IGNORE INTO media_recipients (media_id, device_id, user_id, state)
                 VALUES (?1, ?2, ?3, 'pending')",
                params![media_id, device_id, user_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Id of the newest live top-level message at or before `seq` (read-receipt
    /// payloads carry a message id because seqs differ between nodes).
    pub fn message_id_at_seq(&self, chat_id: &str, seq: i64) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT id FROM messages
                  WHERE chat_id = ?1 AND seq <= ?2 AND deleted = 0
                  ORDER BY seq DESC LIMIT 1",
                params![chat_id, seq],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Local sequence number of one message id inside a chat.
    pub fn message_seq(&self, chat_id: &str, message_id: &str) -> DbResult<Option<i64>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT seq FROM messages WHERE chat_id = ?1 AND id = ?2",
                params![chat_id, message_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn add_media_recipient(
        &self,
        media_id: &str,
        device_id: &str,
        user_id: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO media_recipients (media_id, device_id, user_id, state)
             VALUES (?1, ?2, ?3, 'pending')",
            params![media_id, device_id, user_id],
        )?;
        Ok(())
    }

    pub fn media_info(&self, media_id: &str) -> DbResult<Option<MediaInfo>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT media_id, type, mime, size_bytes, sha256, width, height, duration_ms
                 FROM media_blobs WHERE media_id = ?1",
                params![media_id],
                |r| {
                    let kind_s: String = r.get(1)?;
                    Ok(MediaInfo {
                        media_id: r.get(0)?,
                        kind: kind_s.parse::<MediaKind>().unwrap_or(MediaKind::File),
                        mime: r.get(2)?,
                        size_bytes: r.get(3)?,
                        sha256: r.get(4)?,
                        width: r.get(5)?,
                        height: r.get(6)?,
                        duration_ms: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Path + status of a relayed blob.
    pub fn media_location(&self, media_id: &str) -> DbResult<Option<(String, String, String)>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT tmp_path, status, chat_id FROM media_blobs WHERE media_id = ?1",
                params![media_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn media_message_id(&self, media_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT message_id FROM media_blobs WHERE media_id = ?1",
                params![media_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row)
    }

    /// Mark one device as delivered; returns how many device acks are pending.
    pub fn acknowledge_delivery(&self, media_id: &str, device_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_recipients SET state = 'delivered', delivered_at = ?1
             WHERE media_id = ?2 AND device_id = ?3",
            params![now_ms(), media_id, device_id],
        )?;
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM media_recipients WHERE media_id = ?1 AND state = 'pending'",
            params![media_id],
            |r| r.get(0),
        )?;
        Ok(pending)
    }

    pub fn mark_media_deleted(&self, media_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_blobs SET status = 'deleted' WHERE media_id = ?1",
            params![media_id],
        )?;
        Ok(())
    }

    /// Rows whose TTL expired while still sitting in the relay.
    pub fn expired_media(&self, now: i64) -> DbResult<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT media_id, tmp_path FROM media_blobs
             WHERE status = 'relay' AND expires_at <= ?1",
        )?;
        let rows = stmt
            .query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn all_live_relay_paths(&self) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT tmp_path FROM media_blobs WHERE status <> 'deleted'")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn relay_status_counts(&self) -> DbResult<(i64, i64, i64)> {
        let conn = self.conn();
        let count = |s: &str| -> DbResult<i64> {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM media_blobs WHERE status = ?1",
                params![s],
                |r| r.get(0),
            )?)
        };
        Ok((count("relay")?, count("delivered")?, count("deleted")?))
    }

    /// Remember the last download so a future policy can favour hot blobs.
    pub fn touch_media_access(&self, media_id: &str, now: i64) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_blobs SET last_accessed_at = ?2 WHERE media_id = ?1",
            params![media_id, now],
        )?;
        Ok(())
    }

    /// Mark a blob gone and record why (`quota`, `expired`, `message_deleted`).
    pub fn mark_media_deleted_reason(&self, media_id: &str, reason: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_blobs SET status = 'deleted', deleted_reason = ?2, tmp_path = ''
              WHERE media_id = ?1",
            params![media_id, reason],
        )?;
        Ok(())
    }

    /// Size declared for one blob (used by the retention sweep to report the
    /// number of bytes it just freed).
    pub fn media_size(&self, media_id: &str) -> DbResult<Option<i64>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT size_bytes FROM media_blobs WHERE media_id = ?1",
                params![media_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Repoint a blob after it was migrated from `tmp_relay/` into `blobs/`.
    pub fn set_media_path(&self, media_id: &str, path: &str) -> DbResult<()> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE media_blobs SET tmp_path = ?2 WHERE media_id = ?1 AND status <> 'deleted'",
            params![media_id, path],
        )?;
        if changed != 1 {
            return Err(DbError::NotFound(media_id.into()));
        }
        Ok(())
    }

    /// Attach an encrypted preview to the message it belongs to. Only the
    /// uploader may link it, and only inside the chat it was uploaded for.
    pub fn link_preview_blob(
        &self,
        preview_media_id: &str,
        message_id: &str,
        chat_id: &str,
        sender_id: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE media_blobs
                SET message_id = ?2
              WHERE media_id = ?1 AND is_preview = 1 AND sender_id = ?4 AND chat_id = ?3
                AND (message_id = '' OR message_id = ?2)",
            params![preview_media_id, message_id, chat_id, sender_id],
        )?;
        if changed == 0 {
            return Err(DbError::NotFound(format!(
                "preview {preview_media_id} is not linkable"
            )));
        }
        Ok(())
    }

    /// Live blobs older than `cutoff` (TTL retention mode).
    pub fn expired_media_before(&self, cutoff: i64) -> DbResult<Vec<(String, String, bool)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT media_id, tmp_path, is_preview FROM media_blobs
              WHERE status IN ('relay', 'delivered') AND tmp_path <> '' AND created_at <= ?1
              ORDER BY created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![cutoff], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Total bytes and counts of blobs that actually occupy local disk.
    pub fn media_storage_usage(&self) -> DbResult<MediaStorageUsage> {
        let conn = self.conn();
        let row = conn.query_row(
            "SELECT
                 COALESCE(SUM(size_bytes), 0),
                 COALESCE(SUM(CASE WHEN is_preview = 0 THEN size_bytes ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN is_preview = 1 THEN size_bytes ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN is_preview = 0 THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN is_preview = 1 THEN 1 ELSE 0 END), 0)
               FROM media_blobs
              WHERE status IN ('relay', 'delivered') AND tmp_path <> ''",
            [],
            |r| {
                Ok(MediaStorageUsage {
                    originals_bytes: r.get::<_, i64>(1)?.max(0) as u64,
                    previews_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                    originals_count: r.get::<_, i64>(3)?.max(0) as u64,
                    previews_count: r.get::<_, i64>(4)?.max(0) as u64,
                })
            },
        )?;
        Ok(row)
    }

    /// Eviction order under `max_disk_gb`: oldest heavy originals, then smaller
    /// originals, then encrypted previews last.
    pub fn eviction_candidates(&self) -> DbResult<Vec<EvictionCandidate>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT media_id, tmp_path, size_bytes, is_preview FROM media_blobs
              WHERE status IN ('relay', 'delivered') AND tmp_path <> ''
              ORDER BY is_preview ASC,
                       CASE
                         WHEN is_preview = 1 THEN 2
                         WHEN size_bytes >= ?1 THEN 0
                         ELSE 1
                       END ASC,
                       created_at ASC",
        )?;
        let rows = stmt
            .query_map(params![crate::relay::HEAVY_ORIGINAL_BYTES], |r| {
                Ok(EvictionCandidate {
                    media_id: r.get(0)?,
                    path: r.get(1)?,
                    size_bytes: r.get(2)?,
                    is_preview: r.get::<_, i64>(3)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `(media_id, path)` of every blob that still has a file.
    pub fn all_live_media_paths_with_id(&self) -> DbResult<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT media_id, tmp_path FROM media_blobs
              WHERE status <> 'deleted' AND tmp_path <> ''",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn all_live_media_paths(&self) -> DbResult<Vec<String>> {
        Ok(self
            .all_live_media_paths_with_id()?
            .into_iter()
            .map(|(_, path)| path)
            .collect())
    }

    // -- resumable chunked uploads ---------------------------------------

    pub fn create_media_upload(&self, row: &MediaUploadRow) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO media_upload_sessions
                (upload_id, user_id, session_id, device_id, message_id, chat_id, kind, mime,
                 width, height, duration_ms, size_bytes, chunk_count, sha256, blake3,
                 e2e_envelope, reply_to_message_id, thread_root_id, preview_media_id, created_at,
                 expires_at, completed_media_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                     ?16, ?17, ?18, ?19, ?20, ?21, NULL)",
            params![
                row.upload_id,
                row.user_id,
                row.session_id,
                row.device_id,
                row.message_id,
                row.chat_id,
                row.kind.as_str(),
                row.mime,
                row.width,
                row.height,
                row.duration_ms,
                row.size_bytes,
                i64::from(row.chunk_count),
                row.sha256,
                row.blake3,
                row.e2e_envelope,
                row.reply_to_message_id,
                row.thread_root_id,
                row.preview_media_id,
                row.created_at,
                row.expires_at
            ],
        )?;
        Ok(())
    }

    pub fn media_upload(&self, upload_id: &str) -> DbResult<Option<MediaUploadRow>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT upload_id, user_id, session_id, device_id, message_id, chat_id, kind,
                        mime, width, height, duration_ms, size_bytes, chunk_count, sha256,
                        blake3, e2e_envelope, reply_to_message_id, thread_root_id, created_at,
                        expires_at, completed_media_id, preview_media_id
                 FROM media_upload_sessions WHERE upload_id = ?1",
                params![upload_id],
                |r| {
                    let kind: String = r.get(6)?;
                    Ok(MediaUploadRow {
                        upload_id: r.get(0)?,
                        user_id: r.get(1)?,
                        session_id: r.get(2)?,
                        device_id: r.get(3)?,
                        message_id: r.get(4)?,
                        chat_id: r.get(5)?,
                        kind: kind.parse::<MediaKind>().unwrap_or(MediaKind::File),
                        mime: r.get(7)?,
                        width: r.get(8)?,
                        height: r.get(9)?,
                        duration_ms: r.get(10)?,
                        size_bytes: r.get(11)?,
                        chunk_count: r.get::<_, i64>(12)?.max(0) as u32,
                        sha256: r.get(13)?,
                        blake3: r.get(14)?,
                        e2e_envelope: r.get(15)?,
                        reply_to_message_id: r.get(16)?,
                        thread_root_id: r.get(17)?,
                        created_at: r.get(18)?,
                        expires_at: r.get(19)?,
                        completed_media_id: r.get(20)?,
                        preview_media_id: r.get(21)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// The unfinished session for a client message id, so a retry after a
    /// crash resumes the same staging directory instead of starting over.
    pub fn media_upload_for_message(
        &self,
        user_id: &str,
        message_id: &str,
    ) -> DbResult<Option<MediaUploadRow>> {
        let conn = self.conn();
        let upload_id = conn
            .query_row(
                "SELECT upload_id FROM media_upload_sessions
                 WHERE user_id = ?1 AND message_id = ?2 AND completed_media_id IS NULL
                 ORDER BY created_at DESC LIMIT 1",
                params![user_id, message_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        drop(conn);
        match upload_id {
            Some(id) => self.media_upload(&id),
            None => Ok(None),
        }
    }

    pub fn media_upload_chunk_blake3(
        &self,
        upload_id: &str,
        chunk_index: u32,
    ) -> DbResult<Option<String>> {
        let conn = self.conn();
        let value = conn
            .query_row(
                "SELECT blake3 FROM media_upload_chunks
                 WHERE upload_id = ?1 AND chunk_index = ?2",
                params![upload_id, i64::from(chunk_index)],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(value)
    }

    /// `(chunk_index, size_bytes)` of the chunks already stored.
    pub fn media_upload_chunks(&self, upload_id: &str) -> DbResult<Vec<(u32, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT chunk_index, size_bytes FROM media_upload_chunks
             WHERE upload_id = ?1 ORDER BY chunk_index ASC",
        )?;
        let rows = stmt
            .query_map(params![upload_id], |r| {
                Ok((r.get::<_, i64>(0)?.max(0) as u32, r.get(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn put_media_upload_chunk(
        &self,
        upload_id: &str,
        chunk_index: u32,
        size_bytes: i64,
        blake3: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO media_upload_chunks
                (upload_id, chunk_index, size_bytes, blake3, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(upload_id, chunk_index) DO UPDATE SET
                size_bytes = excluded.size_bytes,
                blake3 = excluded.blake3,
                created_at = excluded.created_at",
            params![
                upload_id,
                i64::from(chunk_index),
                size_bytes,
                blake3,
                now_ms()
            ],
        )?;
        Ok(())
    }

    pub fn complete_media_upload(&self, upload_id: &str, media_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_upload_sessions SET completed_media_id = ?2 WHERE upload_id = ?1",
            params![upload_id, media_id],
        )?;
        Ok(())
    }

    pub fn expired_media_uploads(&self, now: i64) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT upload_id FROM media_upload_sessions WHERE expires_at <= ?1")?;
        let rows = stmt
            .query_map(params![now], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_media_upload(&self, upload_id: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM media_upload_chunks WHERE upload_id = ?1",
            params![upload_id],
        )?;
        conn.execute(
            "DELETE FROM media_upload_sessions WHERE upload_id = ?1",
            params![upload_id],
        )?;
        Ok(())
    }

    pub fn set_media_blake3(&self, media_id: &str, blake3: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE media_blobs SET blake3 = ?2 WHERE media_id = ?1",
            params![media_id, blake3],
        )?;
        Ok(())
    }

    pub fn media_blake3(&self, media_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        let value = conn
            .query_row(
                "SELECT blake3 FROM media_blobs WHERE media_id = ?1",
                params![media_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        Ok(value)
    }
}

// ---------------------------------------------------------------------------
// Federation (stage 2A): peers, idempotent inbox, retrying outbox
// ---------------------------------------------------------------------------

impl Db {
    pub fn federation_peer_by_node_id(&self, node_id: &str) -> DbResult<Option<FederationPeer>> {
        let conn = self.conn();
        conn.query_row(
            "SELECT node_id, public_key, fingerprint, base_url, node_name, trust_state,\n                    created_at, updated_at, last_seen_at, last_error\n               FROM federation_peers WHERE node_id = ?1",
            params![node_id],
            map_federation_peer,
        )
        .optional()
        .map_err(DbError::from)
    }

    pub fn federation_peer_by_base_url(&self, base_url: &str) -> DbResult<Option<FederationPeer>> {
        let conn = self.conn();
        conn.query_row(
            "SELECT node_id, public_key, fingerprint, base_url, node_name, trust_state,\n                    created_at, updated_at, last_seen_at, last_error\n               FROM federation_peers WHERE base_url = ?1",
            params![base_url],
            map_federation_peer,
        )
        .optional()
        .map_err(DbError::from)
    }

    pub fn federation_peers(&self) -> DbResult<Vec<FederationPeer>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT node_id, public_key, fingerprint, base_url, node_name, trust_state,\n                    created_at, updated_at, last_seen_at, last_error\n               FROM federation_peers ORDER BY node_name COLLATE NOCASE, node_id",
        )?;
        let rows = stmt
            .query_map([], map_federation_peer)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Insert a discovered peer or refresh it in place.
    ///
    /// The stored trust is never weakened by a later refresh: an explicit
    /// `allowed` survives a `tofu` discovery, and `blocked` survives everything
    /// short of the administrator approving the peer again.
    pub fn upsert_federation_peer(&self, peer: &FederationPeer) -> DbResult<FederationPeer> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO federation_peers\n                 (node_id, public_key, fingerprint, base_url, node_name, trust_state,\n                  created_at, updated_at, last_seen_at, last_error)\n             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)\n             ON CONFLICT(node_id) DO UPDATE SET\n                 public_key   = excluded.public_key,\n                 fingerprint  = excluded.fingerprint,\n                 base_url     = excluded.base_url,\n                 node_name    = excluded.node_name,\n                 trust_state  = CASE\n                     WHEN federation_peers.trust_state = 'blocked'\n                          AND excluded.trust_state <> 'allowed' THEN 'blocked'\n                     WHEN federation_peers.trust_state = 'allowed'\n                          AND excluded.trust_state = 'tofu' THEN 'allowed'\n                     ELSE excluded.trust_state END,\n                 updated_at   = excluded.updated_at,\n                 last_seen_at = excluded.last_seen_at,\n                 last_error   = excluded.last_error",
            params![
                peer.node_id,
                peer.public_key,
                peer.fingerprint,
                peer.base_url,
                peer.node_name,
                peer.trust_state,
                peer.created_at,
                peer.updated_at,
                peer.last_seen_at,
                peer.last_error,
            ],
        )?;
        conn.query_row(
            "SELECT node_id, public_key, fingerprint, base_url, node_name, trust_state,\n                    created_at, updated_at, last_seen_at, last_error\n               FROM federation_peers WHERE node_id = ?1",
            params![peer.node_id],
            map_federation_peer,
        )
        .map_err(DbError::from)
    }

    /// `false` when the peer does not exist (already removed).
    pub fn set_federation_peer_trust(
        &self,
        node_id: &str,
        trust_state: &str,
        now: i64,
    ) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE federation_peers SET trust_state = ?2, updated_at = ?3,\n                    last_error = NULL\n               WHERE node_id = ?1",
            params![node_id, trust_state, now],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_federation_peer(&self, node_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let changed = conn.execute(
            "DELETE FROM federation_peers WHERE node_id = ?1",
            params![node_id],
        )?;
        Ok(changed > 0)
    }

    /// Remember a successful exchange, or the last delivery error. A failed
    /// attempt records `last_error` but does not pretend the peer was seen.
    pub fn touch_federation_peer(
        &self,
        node_id: &str,
        at: i64,
        error: Option<&str>,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE federation_peers\n                SET last_seen_at = CASE WHEN ?3 IS NULL THEN ?2 ELSE last_seen_at END,\n                    last_error = ?3,\n                    updated_at = ?4\n              WHERE node_id = ?1",
            params![node_id, at, error, at],
        )?;
        Ok(())
    }

    /// Insert an inbox row; `false` means `(sender_node_id, event_id)` was
    /// already delivered and this is a duplicate.
    pub fn insert_federation_event(
        &self,
        sender_node_id: &str,
        event_id: &str,
        event_type: &str,
        created_at: i64,
        payload_json: &str,
        received_at: i64,
    ) -> DbResult<bool> {
        Self::insert_federation_event_tx(
            &self.conn(),
            sender_node_id,
            event_id,
            event_type,
            created_at,
            payload_json,
            received_at,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_federation_event_tx(
        conn: &Connection,
        sender_node_id: &str,
        event_id: &str,
        event_type: &str,
        created_at: i64,
        payload_json: &str,
        received_at: i64,
    ) -> DbResult<bool> {
        let changed = conn.execute(
            "INSERT OR IGNORE INTO federation_inbox\n                 (sender_node_id, event_id, event_type, created_at, payload_json, received_at)\n             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                sender_node_id,
                event_id,
                event_type,
                created_at,
                payload_json,
                received_at
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn federation_event_seen(&self, sender_node_id: &str, event_id: &str) -> DbResult<bool> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM federation_inbox
              WHERE sender_node_id = ?1 AND event_id = ?2",
            params![sender_node_id, event_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    pub fn federation_inbox_count(&self) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row("SELECT COUNT(*) FROM federation_inbox", [], |r| r.get(0))?)
    }

    /// Stored inbox payloads of one event type with their authenticated sender.
    /// Used to recognise the same migration certificate announced by the other
    /// legitimate node (old and new both fan it out).
    pub fn federation_inbox_payloads(&self, event_type: &str) -> DbResult<Vec<(String, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT sender_node_id, payload_json FROM federation_inbox
              WHERE event_type = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![event_type], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn enqueue_federation_event(
        &self,
        event_id: &str,
        target_node_id: &str,
        event_type: &str,
        payload_json: &str,
        created_at: i64,
        next_retry_at: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO federation_outbox\n                 (event_id, target_node_id, event_type, payload_json, status,\n                  attempts, next_retry_at, last_error, created_at, delivered_at)\n             VALUES (?1, ?2, ?3, ?4, 'pending', 0, ?5, NULL, ?6, NULL)",
            params![
                event_id,
                target_node_id,
                event_type,
                payload_json,
                next_retry_at,
                created_at
            ],
        )?;
        Ok(())
    }

    pub fn federation_outbox_due(
        &self,
        now: i64,
        limit: i64,
    ) -> DbResult<Vec<FederationOutboxRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT event_id, target_node_id, event_type, payload_json, status, attempts,\n                    next_retry_at, last_error, created_at, delivered_at\n               FROM federation_outbox\n              WHERE status = 'pending' AND next_retry_at <= ?1\n              ORDER BY next_retry_at, created_at\n              LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![now, limit], map_federation_outbox)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn federation_delivery_states(
        &self,
        sender: &str,
        chat: &str,
        ids: &[String],
    ) -> DbResult<std::collections::BTreeMap<String, String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, CASE
                WHEN MAX(o.status = 'dead') THEN 'dead'
                WHEN MAX(o.status = 'pending' AND o.attempts > 0 AND o.last_error IS NOT 'policy_paused') THEN 'retry'
                WHEN MIN(o.status = 'delivered') THEN 'delivered'
                ELSE 'pending' END
             FROM messages m JOIN federation_outbox o ON json_extract(o.payload_json, '$.message_id') = m.id
             WHERE o.event_type IN ('dm.message','group.submit','group.fanout') AND json_valid(o.payload_json)
               AND m.sender_id = ?1 AND m.chat_id = ?2 AND m.deleted = 0
               AND m.id IN (SELECT value FROM json_each(?3)) GROUP BY m.id",
        )?;
        let ids = serde_json::to_string(ids).map_err(|e| DbError::Invalid(e.to_string()))?;
        let rows = stmt.query_map(params![sender, chat, ids], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn federation_outbox_stats(&self) -> DbResult<FederationOutboxStats> {
        let conn = self.conn();
        let mut stats = FederationOutboxStats::default();
        let mut stmt =
            conn.prepare("SELECT status, COUNT(*) FROM federation_outbox GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (status, count) = row?;
            match status.as_str() {
                "pending" => stats.pending = count,
                "delivered" => stats.delivered = count,
                "dead" => stats.dead = count,
                _ => {}
            }
        }
        Ok(stats)
    }

    /// Events still waiting for one peer. Used by the member-visible group
    /// status: a federated group with a silent owner queues messages here.
    pub fn federation_outbox_pending_for(&self, target_node_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM federation_outbox
              WHERE target_node_id = ?1 AND status = 'pending'",
            params![target_node_id],
            |r| r.get(0),
        )?)
    }

    pub fn mark_federation_outbox_delivered(
        &self,
        event_id: &str,
        target_node_id: &str,
        now: i64,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE federation_outbox\n                SET status = 'delivered', delivered_at = ?3, last_error = NULL\n              WHERE event_id = ?1 AND target_node_id = ?2",
            params![event_id, target_node_id, now],
        )?;
        Ok(())
    }

    pub fn mark_federation_outbox_failed(
        &self,
        event_id: &str,
        target_node_id: &str,
        attempts: i64,
        next_retry_at: i64,
        last_error: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE federation_outbox\n                SET attempts = ?3, next_retry_at = ?4, last_error = ?5\n              WHERE event_id = ?1 AND target_node_id = ?2",
            params![event_id, target_node_id, attempts, next_retry_at, last_error],
        )?;
        Ok(())
    }

    pub fn mark_federation_outbox_dead(
        &self,
        event_id: &str,
        target_node_id: &str,
        attempts: i64,
        last_error: &str,
    ) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE federation_outbox\n                SET status = 'dead', attempts = ?3, last_error = ?4\n              WHERE event_id = ?1 AND target_node_id = ?2",
            params![event_id, target_node_id, attempts, last_error],
        )?;
        Ok(())
    }

    // -- stage 2C: node settings, nickname directory and requests -----------

    pub(crate) fn bridge_nodes(&self) -> DbResult<Vec<(String, String, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT node_id,label,created_at FROM bridge_allowed_nodes")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn bridge_allow(&self, id: &str, label: Option<&str>, now: i64) -> DbResult<()> {
        let conn = self.conn();
        if let Some(label) = label {
            conn.execute(
                "INSERT INTO bridge_allowed_nodes(node_id,label,created_at) VALUES(?1,?2,?3)
                 ON CONFLICT(node_id) DO UPDATE SET label=excluded.label",
                params![id, label, now],
            )?;
        } else {
            conn.execute("DELETE FROM bridge_allowed_nodes WHERE node_id=?1", [id])?;
        }
        Ok(())
    }

    /// Runtime operator switches (`node_settings`). The environment value is
    /// only the seed: an administrator may flip a switch without a restart.
    pub fn node_setting(&self, key: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT value FROM node_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_node_setting(&self, key: &str, value: &str, now: i64) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO node_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
        Ok(())
    }

    /// Store one verified directory record (newest `updated_at` wins).
    pub fn upsert_directory_entry(&self, row: &DirectoryRow) -> DbResult<()> {
        let conn = self.conn();
        // A legacy response or third-party gossip must not resurrect a record
        // removed by a newer authenticated snapshot, including after restart.
        let revoked: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM federation_directory_snapshots WHERE node_id=?1 AND updated_at>=?2)",
            params![row.node_id, row.updated_at], |r| r.get(0))?;
        if revoked {
            return Ok(());
        }
        Self::write_directory_entry(&conn, row)
    }

    fn write_directory_entry(conn: &Connection, row: &DirectoryRow) -> DbResult<()> {
        conn.execute(
            "INSERT INTO federation_directory_cache
                (node_id, username, display_name, avatar_hash, node_name, node_public_key,
                 node_fingerprint, endpoints, canonical_address, updated_at, expires_at, signature,
                 identity_pubkey, migration_cert)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(node_id, username) DO UPDATE SET
                display_name = excluded.display_name,
                avatar_hash = excluded.avatar_hash,
                node_name = excluded.node_name,
                node_public_key = excluded.node_public_key,
                node_fingerprint = excluded.node_fingerprint,
                endpoints = excluded.endpoints,
                canonical_address = excluded.canonical_address,
                updated_at = excluded.updated_at,
                expires_at = excluded.expires_at,
                signature = excluded.signature,
                identity_pubkey = excluded.identity_pubkey,
                migration_cert = excluded.migration_cert
             WHERE excluded.updated_at >= federation_directory_cache.updated_at",
            params![
                row.node_id,
                row.username,
                row.display_name,
                row.avatar_hash,
                row.node_name,
                row.node_public_key,
                row.node_fingerprint,
                row.endpoints.join(","),
                row.canonical_address,
                row.updated_at,
                row.expires_at,
                row.signature,
                row.identity_pubkey,
                row.migration_cert,
            ],
        )?;
        Ok(())
    }

    /// Atomically apply a complete authenticated snapshot; stale snapshots are ignored.
    pub fn replace_directory_snapshot(
        &self,
        snapshot_node: &str,
        updated_at: i64,
        rows: &[DirectoryRow],
    ) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let latest: Option<i64> = tx
            .query_row(
                "SELECT updated_at FROM federation_directory_snapshots WHERE node_id=?1",
                [snapshot_node],
                |row| row.get(0),
            )
            .optional()?;
        if latest.is_some_and(|latest| updated_at <= latest) {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM federation_directory_cache WHERE node_id=?1 AND updated_at<=?2",
            params![snapshot_node, updated_at],
        )?;
        for row in rows.iter().filter(|row| row.node_id == snapshot_node) {
            Self::write_directory_entry(&tx, row)?;
        }
        tx.execute(
            "INSERT INTO federation_directory_snapshots(node_id,updated_at) VALUES (?1,?2)
                    ON CONFLICT(node_id) DO UPDATE SET updated_at=excluded.updated_at",
            params![snapshot_node, updated_at],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Drop expired records and keep the table under its hard cap (oldest
    /// expiry first). Called by the gossip worker and before every search.
    pub fn purge_directory_cache(&self, now: i64, cap: i64) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "DELETE FROM federation_directory_cache WHERE expires_at <= ?1",
            params![now],
        )?;
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM federation_directory_cache", [], |r| {
                r.get(0)
            })?;
        let excess = count.saturating_sub(cap.max(0));
        if excess > 0 {
            conn.execute(
                "DELETE FROM federation_directory_cache WHERE rowid IN (
                    SELECT rowid FROM federation_directory_cache
                     ORDER BY expires_at ASC, updated_at ASC LIMIT ?1)",
                params![excess],
            )?;
        }
        Ok(())
    }

    /// Every fresh cached record (used to answer a peer's gossip request).
    pub fn directory_entries(&self, now: i64, limit: i64) -> DbResult<Vec<DirectoryRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT node_id, username, display_name, avatar_hash, node_name, node_public_key,
                    node_fingerprint, endpoints, canonical_address, updated_at, expires_at, signature,
                    identity_pubkey, migration_cert
               FROM federation_directory_cache
              WHERE expires_at > ?1
              ORDER BY updated_at DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![now, limit], map_directory_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn directory_cache_count(&self, now: i64) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM federation_directory_cache WHERE expires_at > ?1",
            params![now],
            |r| r.get(0),
        )?)
    }

    /// Every local account that opted into the cross-node nickname directory.
    pub fn discoverable_users(&self, limit: i64) -> DbResult<Vec<UserDto>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.display_name, u.created_at, u.public_key,
                    u.is_server_admin, u.avatar_id, u.avatar_hash, u.bio,
                    u.read_receipts_enabled, u.discoverable, u.dm_privacy,
                    u.legal_accepted_version, u.legal_accepted_at, u.perk_tier, u.perk_expires_at
               FROM users u
              WHERE u.remote_node_id IS NULL AND u.discoverable = 1
              ORDER BY u.username LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit], map_user)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Search the cache by nickname or display name. Blocked users and blocked
    /// nodes are filtered by the caller (the API layer knows the block list).
    pub fn search_directory(
        &self,
        query: &str,
        now: i64,
        limit: i64,
    ) -> DbResult<Vec<DirectoryRow>> {
        let needle = search_input(query).to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT node_id, username, display_name, avatar_hash, node_name, node_public_key,
                    node_fingerprint, endpoints, canonical_address, updated_at, expires_at, signature,
                    identity_pubkey, migration_cert
               FROM federation_directory_cache
              WHERE expires_at > ?1
                AND (instr(search_lower(CASE WHEN instr(?2, '@') THEN canonical_address ELSE username END), ?2)
                     OR instr(search_lower(display_name), ?2))
              ORDER BY username LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![now, needle, limit], map_directory_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Local accounts that opted into the cross-node nickname directory.
    pub fn search_discoverable_users(
        &self,
        query: &str,
        exclude_id: &str,
        limit: i64,
    ) -> DbResult<Vec<UserDto>> {
        let needle = search_input(query).to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT u.id, u.username, u.display_name, u.created_at, u.public_key,
                    u.is_server_admin, u.avatar_id, u.avatar_hash, u.bio,
                    u.read_receipts_enabled, u.discoverable, u.dm_privacy,
                    u.legal_accepted_version, u.legal_accepted_at, u.perk_tier, u.perk_expires_at
               FROM users u
              WHERE u.id <> ?1
                AND u.remote_node_id IS NULL
                AND u.discoverable = 1
                AND (instr(search_lower(u.username), ?2) OR instr(search_lower(u.display_name), ?2))
                AND NOT EXISTS (
                    SELECT 1 FROM blocked_users b
                     WHERE (b.blocker_id = ?1 AND b.blocked_id = u.id)
                        OR (b.blocker_id = u.id AND b.blocked_id = ?1))
              ORDER BY u.username LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![exclude_id, needle, limit], map_user)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Burn one first-contact proof of work. `false` means the nonce was
    /// already used for this pair (replay) or lost a race.
    pub fn consume_pow(
        &self,
        sender: &str,
        recipient: &str,
        nonce: &str,
        now: i64,
    ) -> DbResult<bool> {
        let conn = self.conn();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO federation_pow_used (sender, recipient, nonce, used_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![sender, recipient, nonce, now],
        )?;
        if inserted > 0 {
            // A stamp is only accepted inside a ±10 min window; an hour of
            // history is plenty and keeps the table from growing forever.
            conn.execute(
                "DELETE FROM federation_pow_used WHERE used_at < ?1",
                params![now - 3_600_000],
            )?;
        }
        Ok(inserted > 0)
    }

    /// One member's message-request state (`none` for normal chats).
    pub fn request_state(&self, chat_id: &str, user_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT request_state FROM chat_members WHERE chat_id = ?1 AND user_id = ?2",
                params![chat_id, user_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_request_state(&self, chat_id: &str, user_id: &str, state: &str) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chat_members SET request_state = ?3 WHERE chat_id = ?1 AND user_id = ?2",
            params![chat_id, user_id, state],
        )?;
        Ok(())
    }

    /// Retry the original ciphertext and event id only. Acknowledged or still
    /// pending deliveries must not be duplicated or have their backoff reset.
    pub(crate) fn retry_intro(&self, chat: &str, message: &str, now: i64) -> DbResult<()> {
        self.conn().execute(
            "UPDATE federation_outbox SET status = 'pending', next_retry_at = ?1,
                attempts = 0, last_error = NULL,
                payload_json = json_set(payload_json, '$.pow', json((SELECT request_pow FROM chats WHERE id = ?2)))
             WHERE event_type = 'dm.message' AND status = 'dead'
               AND json_extract(payload_json, '$.message_id') = ?3
               AND target_node_id IN (SELECT u.remote_node_id FROM users u
                 JOIN chat_members m ON m.user_id = u.id WHERE m.chat_id = ?2)",
            params![now, chat, message],
        )?;
        Ok(())
    }

    pub fn set_chat_request_pow(&self, chat_id: &str, pow: Option<&str>) -> DbResult<()> {
        let conn = self.conn();
        conn.execute(
            "UPDATE chats SET request_pow = ?2 WHERE id = ?1",
            params![chat_id, pow],
        )?;
        Ok(())
    }

    pub fn chat_request_pow(&self, chat_id: &str) -> DbResult<Option<String>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT request_pow FROM chats WHERE id = ?1",
                params![chat_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Live (non-deleted, non-system) messages of one chat. A pending message
    /// request may carry exactly one of them.
    pub fn count_chat_messages(&self, chat_id: &str) -> DbResult<i64> {
        let conn = self.conn();
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM messages
              WHERE chat_id = ?1 AND deleted = 0 AND kind <> 'system'",
            params![chat_id],
            |r| r.get(0),
        )?)
    }

    /// `true` when the two accounts already share an accepted direct chat.
    /// This is what `contacts_only` privacy means.
    pub fn direct_contact_exists(&self, a: &str, b: &str) -> DbResult<bool> {
        let conn = self.conn();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chats c
              WHERE c.kind = 'direct'
                AND EXISTS (SELECT 1 FROM chat_members x
                             WHERE x.chat_id = c.id AND x.user_id = ?1 AND x.request_state = 'none')
                AND EXISTS (SELECT 1 FROM chat_members y
                             WHERE y.chat_id = c.id AND y.user_id = ?2 AND y.request_state = 'none')",
            params![a, b],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }
}

fn purge_mailbox(conn: &Connection, now: i64) -> DbResult<()> {
    const TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;
    conn.execute(
        "DELETE FROM developer_feedback WHERE created_at < ?1",
        [now - TTL_MS],
    )?;
    Ok(())
}

fn map_developer_feedback(r: &Row<'_>) -> rusqlite::Result<DeveloperFeedbackRecord> {
    let envelope_json: String = r.get(2)?;
    let envelope = serde_json::from_str(&envelope_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let raw_status: String = r.get(3)?;
    let status = match raw_status.as_str() {
        "new" => DeveloperFeedbackStatus::New,
        "resolved" => DeveloperFeedbackStatus::Resolved,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                format!("unknown developer-feedback status: {raw_status}").into(),
            ));
        }
    };
    Ok(DeveloperFeedbackRecord {
        id: r.get(0)?,
        key_id: r.get(1)?,
        envelope,
        status,
        created_at: r.get(4)?,
        resolved_at: r.get(5)?,
    })
}

fn map_federation_peer(r: &Row<'_>) -> rusqlite::Result<FederationPeer> {
    Ok(FederationPeer {
        node_id: r.get(0)?,
        public_key: r.get(1)?,
        fingerprint: r.get(2)?,
        base_url: r.get(3)?,
        node_name: r.get(4)?,
        trust_state: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        last_seen_at: r.get(8)?,
        last_error: r.get(9)?,
    })
}

pub(crate) fn search_input(raw: &str) -> &str {
    let text = raw.trim();
    text.strip_prefix('@').unwrap_or(text).trim_start()
}

fn map_directory_row(r: &Row<'_>) -> rusqlite::Result<DirectoryRow> {
    let endpoints: String = r.get(7)?;
    Ok(DirectoryRow {
        node_id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        avatar_hash: r.get(3)?,
        node_name: r.get(4)?,
        node_public_key: r.get(5)?,
        node_fingerprint: r.get(6)?,
        endpoints: endpoints
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect(),
        canonical_address: r.get(8)?,
        updated_at: r.get(9)?,
        expires_at: r.get(10)?,
        signature: r.get(11)?,
        identity_pubkey: r.get(12)?,
        migration_cert: r.get(13)?,
    })
}

fn map_federation_outbox(r: &Row<'_>) -> rusqlite::Result<FederationOutboxRow> {
    Ok(FederationOutboxRow {
        event_id: r.get(0)?,
        target_node_id: r.get(1)?,
        event_type: r.get(2)?,
        payload_json: r.get(3)?,
        status: r.get(4)?,
        attempts: r.get(5)?,
        next_retry_at: r.get(6)?,
        last_error: r.get(7)?,
        created_at: r.get(8)?,
        delivered_at: r.get(9)?,
    })
}

/// Give every group without an admin its earliest member as the owner.
fn ensure_group_admin_roles(conn: &Connection) -> rusqlite::Result<()> {
    let groups = {
        let mut stmt = conn.prepare("SELECT id FROM chats WHERE kind = 'group'")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    for chat_id in groups {
        let admins: i64 = conn.query_row(
            "SELECT COUNT(*) FROM chat_members WHERE chat_id = ?1 AND role = 'admin'",
            params![chat_id],
            |r| r.get(0),
        )?;
        if admins > 0 {
            continue;
        }
        conn.execute(
            "UPDATE chat_members SET role = 'admin'
             WHERE rowid = (SELECT rowid FROM chat_members
                            WHERE chat_id = ?1
                            ORDER BY joined_at ASC, rowid ASC LIMIT 1)",
            params![chat_id],
        )?;
    }
    Ok(())
}

/// Old databases stored sessions with `token` only. Give each row a stable id
/// so the UI can address sessions without ever exposing the token.
fn backfill_session_ids(conn: &Connection) -> rusqlite::Result<()> {
    let tokens = {
        let mut stmt = conn.prepare("SELECT token FROM sessions WHERE id IS NULL OR id = ''")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    for token in tokens {
        conn.execute(
            "UPDATE sessions SET id = ?2, last_used_at = COALESCE(last_used_at, created_at),
                expires_at = COALESCE(expires_at, created_at + ?3)
             WHERE token = ?1",
            params![token, uuid::Uuid::new_v4().to_string(), SESSION_TTL_MS],
        )?;
    }
    Ok(())
}

fn session_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Hash every legacy plaintext session token exactly once. The marker is
/// necessary because the opaque bearer token and its digest are both 64 hex
/// characters; their contents alone cannot reliably distinguish the formats.
fn migrate_session_tokens_to_sha256(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let legacy_tokens = {
        let mut stmt = tx.prepare("SELECT token FROM sessions WHERE token_hash_version = 0")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for token in legacy_tokens {
        tx.execute(
            "UPDATE sessions SET token = ?1, token_hash_version = 1
             WHERE token = ?2 AND token_hash_version = 0",
            params![session_token_hash(&token), token],
        )?;
    }
    tx.commit()
}

/// Preserve user-level acknowledgements on all known devices and legacy accounts.
fn migrate_media_recipients_to_devices(conn: &Connection) -> rusqlite::Result<()> {
    let columns: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(media_recipients)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let has_device = columns.iter().any(|name| name == "device_id");
    if has_device {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "ALTER TABLE media_recipients RENAME TO media_recipients_old;
         CREATE TABLE media_recipients (
            media_id    TEXT NOT NULL REFERENCES media_blobs(media_id) ON DELETE CASCADE,
            device_id   TEXT NOT NULL,
            user_id     TEXT NOT NULL,
            state       TEXT NOT NULL,
            delivered_at INTEGER,
            PRIMARY KEY (media_id, device_id)
         );
         INSERT INTO media_recipients(media_id, device_id, user_id, state, delivered_at)
         SELECT r.media_id, COALESCE(d.device_id, 'legacy:' || r.user_id),
                r.user_id, r.state, r.delivered_at
           FROM media_recipients_old r
           JOIN media_blobs b ON b.media_id = r.media_id
           LEFT JOIN user_devices d ON d.user_id = r.user_id;
         DROP TABLE media_recipients_old;
         CREATE INDEX IF NOT EXISTS idx_media_recipients_device
            ON media_recipients(device_id, state);",
    )?;
    tx.commit()
}

fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> rusqlite::Result<()> {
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

fn map_user(r: &Row<'_>) -> rusqlite::Result<UserDto> {
    Ok(UserDto {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        created_at: r.get(3)?,
        public_key: r.get(4)?,
        is_server_admin: r.get(5)?,
        avatar_id: r.get(6)?,
        avatar_hash: r.get(7)?,
        bio: r.get(8)?,
        read_receipts_enabled: r.get(9)?,
        discoverable: r.get::<_, i64>(10)? != 0,
        dm_privacy: r
            .get::<_, Option<String>>(11)?
            .unwrap_or_else(|| messeger_shared::DM_PRIVACY_EVERYONE.to_string()),
        legal_accepted_version: r.get::<_, Option<i64>>(12)?.unwrap_or(0).max(0) as u32,
        legal_accepted_at: r.get::<_, Option<i64>>(13)?,
        perk_tier: r.get("perk_tier")?,
        perk_expires_at: r.get("perk_expires_at")?,
    }
    .without_expired_perk(now_ms()))
}

fn map_remote_user(r: &Row<'_>) -> rusqlite::Result<RemoteUserRow> {
    Ok(RemoteUserRow {
        node_id: r.get(0)?,
        username: r.get(1)?,
        user_id: r.get(2)?,
        display_name: r.get(3)?,
        avatar_hash: r.get(4)?,
        node_name: r.get(5)?,
        base_url: r.get(6)?,
        identity_pubkey: r.get(7)?,
        migration_seq: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
    })
}

/// Group raw `(emoji, user_id)` rows into pill DTOs, preserving first use order.
fn group_reactions(rows: Vec<(String, String)>) -> Vec<ReactionDto> {
    let mut out: Vec<ReactionDto> = Vec::new();
    for (emoji, user_id) in rows {
        match out.iter_mut().find(|r| r.emoji == emoji) {
            Some(pill) => {
                if !pill.user_ids.contains(&user_id) {
                    pill.user_ids.push(user_id);
                }
            }
            None => out.push(ReactionDto {
                emoji,
                user_ids: vec![user_id],
            }),
        }
    }
    out
}

fn map_message(r: &Row<'_>) -> rusqlite::Result<MessageDto> {
    let kind_s: String = r.get(4)?;
    let media_id: Option<String> = r.get(6)?;
    let e2e_json: Option<String> = r.get(8)?;
    Ok(MessageDto {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        sender_id: r.get(2)?,
        seq: r.get(3)?,
        kind: MessageKind::from_str_opt(&kind_s).unwrap_or(MessageKind::Text),
        body: r.get(5)?,
        created_at: r.get(7)?,
        reply_to_message_id: r.get(9)?,
        edited_at: r.get(10)?,
        deleted: r.get::<_, i64>(11)? != 0,
        reactions: Vec::new(),
        thread_root_id: r.get(12)?,
        comments_count: r.get(13)?,
        views_count: r.get(14)?,
        media: media_id.map(|id| MediaInfo {
            media_id: id,
            // Filled in by the caller when the full row is needed.
            kind: MediaKind::File,
            mime: String::new(),
            size_bytes: 0,
            sha256: String::new(),
            width: None,
            height: None,
            duration_ms: None,
        }),
        e2e: e2e_json.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

#[cfg(test)]
pub(crate) fn test_envelope(chat: &str, sender: &str, body: &str) -> String {
    use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
    let recipient = RecipientKey {
        user_id: sender.into(),
        device_id: format!("legacy:{sender}"),
        public_key: IdentityKeys::generate().public_key(),
    };
    let env = encrypt_message(&MessagePayload::text(body), chat, &[recipient]).unwrap();
    serde_json::to_string(&env).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_directory_snapshot_empty_revokes_and_stale_snapshot_is_ignored() -> DbResult<()> {
        let db = Db::open_in_memory()?;
        let row = DirectoryRow {
            node_id: "peer".into(),
            username: "hidden".into(),
            display_name: String::new(),
            avatar_hash: None,
            node_name: String::new(),
            node_public_key: "key".into(),
            node_fingerprint: String::new(),
            endpoints: vec![],
            canonical_address: "hidden@home".into(),
            updated_at: 10,
            expires_at: 100,
            signature: "sig".into(),
            identity_pubkey: None,
            migration_cert: None,
        };
        let other = DirectoryRow {
            node_id: "other-node".into(),
            username: "keep".into(),
            canonical_address: "keep@other-node".into(),
            ..row.clone()
        };
        db.upsert_directory_entry(&other)?;
        assert!(db.replace_directory_snapshot("peer", 20, std::slice::from_ref(&row))?);
        assert_eq!(db.directory_cache_count(0)?, 2);
        assert!(!db.replace_directory_snapshot("peer", 19, &[])?);
        assert_eq!(db.directory_cache_count(0)?, 2);
        assert!(db.replace_directory_snapshot("peer", 21, &[])?);
        db.upsert_directory_entry(&row)?;
        assert_eq!(db.directory_cache_count(0)?, 1);
        assert!(db
            .search_directory("keep", 0, 10)?
            .iter()
            .any(|entry| entry.node_id == "other-node"));
        Ok(())
    }

    #[test]
    fn unicode_directory_search_respects_visibility_and_blocks() -> DbResult<()> {
        let db = Db::open_in_memory()?;
        let me = db.get_or_create_user("viewer")?;
        let peer = db.get_or_create_user("3Pex")?;
        db.update_user_profile(&peer.id, Some("Александр Рабочий"), None, None)?;
        assert!(db.search_discoverable_users("3PEX", &me.id, 10)?.is_empty());
        db.update_user_privacy(&peer.id, Some(true), None)?;
        for query in ["3pex", " @3PEX ", "рабочий", "РАБОЧИЙ", "александр"] {
            let hits = db.search_discoverable_users(query, &me.id, 10)?;
            assert_eq!(hits.len(), 1, "{query}");
            assert_eq!(hits[0].username, "3Pex");
        }
        db.block_user(&peer.id, &me.id)?;
        assert!(db
            .search_discoverable_users("рабочий", &me.id, 10)?
            .is_empty());
        assert!(db.search_users("3pex", &me.id, 10)?.is_empty());
        Ok(())
    }

    #[test]
    fn existing_dm_reads_current_display_name_without_rewriting_profile() -> DbResult<()> {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("names.db"))?;
        let me = db.get_or_create_user("alice")?;
        let peer = db.get_or_create_user("bob")?;
        let id = db.get_or_create_direct_chat(&me.id, &peer.id)?;
        for (stored, expected) in [("", "bob"), (" \t\u{a0}", "bob"), (" Bobby ", "Bobby")] {
            db.conn().execute(
                "UPDATE users SET display_name = ?1 WHERE id = ?2",
                params![stored, peer.id],
            )?;
            let chats = db.chats_for_user(&me.id)?;
            assert_eq!(chats.iter().find(|c| c.id == id).unwrap().title, expected);
            assert_eq!(db.user_by_id(&peer.id)?.unwrap().display_name, stored);
        }
        Ok(())
    }

    #[test]
    fn ratchet_catalog_migration_is_additive_and_idempotent() -> DbResult<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ratchet.db");
        let db = Db::open(&path)?;
        let user = db.get_or_create_user("ratchet-migration")?;
        drop(db);

        let db = Db::open(&path)?;
        assert!(db.user_by_id(&user.id)?.is_some());
        let conn = db.conn();
        for table in ["device_bundles", "device_otk"] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                params![table],
                |row| row.get(0),
            )?;
            assert!(exists, "missing table {table}");
        }
        Ok(())
    }

    #[test]
    fn ratchet_claim_is_single_use_and_idempotent_per_caller_request() -> DbResult<()> {
        let db = Db::open_in_memory()?;
        let user = db.get_or_create_user("ratchet-claims")?;
        db.bind_user_identity(&user.id, "test-root")?;
        let (_, session_id) = db.create_session(&user.id, "device-a", "test")?;
        db.upsert_device(&user.id, "device-a", &session_id, "test", None)?;
        let upload = || {
            db.put_ratchet_bundle(
                RatchetUpload {
                    user_id: &user.id,
                    device_id: "device-a",
                    session_id: &session_id,
                    root_pubkey: "test-root",
                    generation: 4,
                    cert: "{}",
                    cert_expires_at: 1_000,
                    keys: &[("k1".into(), "pub1".into(), "sig1".into(), 1_000)],
                },
                1,
            )
        };
        upload()?;
        let caller = format!("{}/device-a", user.id);
        let first = db.claim_ratchet_key(&user.id, "device-a", 4, &caller, "r1", 10)?;
        assert_eq!(
            first,
            Some(("k1".into(), "pub1".into(), "sig1".into(), 1_000))
        );
        assert_eq!(
            db.claim_ratchet_key(&user.id, "device-a", 4, &caller, "r1", 11)?,
            first
        );
        assert_eq!(
            db.claim_ratchet_key(&user.id, "device-a", 4, "bob", "r2", 12)?,
            None
        );
        upload()?;
        assert!(db
            .claim_ratchet_key(&user.id, "device-a", 4, &caller, "fresh", 13)?
            .is_none());
        assert_eq!(
            db.claim_ratchet_key(&user.id, "device-a", 4, "carol", "r3", 1_000)?,
            None
        );
        db.revoke_session(&user.id, &session_id)?;
        assert!(upload().is_err());
        assert!(db
            .claim_ratchet_key(&user.id, "device-a", 4, &caller, "r1", 21)?
            .is_none());
        assert_eq!(
            db.claim_ratchet_key(&user.id, "device-a", 4, &caller, "r4", 21)?,
            None
        );
        Ok(())
    }

    #[test]
    fn ratchet_competing_claims_cannot_reuse_one_key() -> DbResult<()> {
        let db = Db::open_in_memory()?;
        let user = db.get_or_create_user("ratchet-race")?;
        db.bind_user_identity(&user.id, "race-root")?;
        let (_, session_id) = db.create_session(&user.id, "race-device", "test")?;
        db.upsert_device(&user.id, "race-device", &session_id, "test", None)?;
        db.put_ratchet_bundle(
            RatchetUpload {
                user_id: &user.id,
                device_id: "race-device",
                session_id: &session_id,
                root_pubkey: "race-root",
                generation: 1,
                cert: "race-cert",
                cert_expires_at: 1000,
                keys: &[(
                    "race-key".into(),
                    "race-public".into(),
                    "race-signature".into(),
                    900,
                )],
            },
            1,
        )?;
        let db = std::sync::Arc::new(db);
        let threads = ["caller-a", "caller-b"].map(|caller| {
            let db = db.clone();
            let owner = user.id.clone();
            std::thread::spawn(move || {
                db.claim_ratchet_key(&owner, "race-device", 1, caller, caller, 2)
                    .unwrap()
            })
        });
        let outcomes = threads.map(|thread| thread.join().unwrap());
        assert_eq!(outcomes.iter().filter(|result| result.is_some()).count(), 1);
        Ok(())
    }

    #[test]
    fn ratchet_refill_quota_rotation_and_device_removal() -> DbResult<()> {
        let db = Db::open_in_memory()?;
        let user = db.get_or_create_user("ratchetquota")?;
        db.bind_user_identity(&user.id, "root")?;
        let (_, session) = db.create_session(&user.id, "device", "test")?;
        db.upsert_device(&user.id, "device", &session, "test", None)?;
        let keys: Vec<_> = (0..52)
            .map(|i| (i.to_string(), format!("p{i}"), "sig".into(), 500))
            .collect();
        let put = |generation, keys: &[_]| {
            db.put_ratchet_bundle(
                RatchetUpload {
                    user_id: &user.id,
                    device_id: "device",
                    session_id: &session,
                    root_pubkey: "root",
                    generation,
                    cert: "cert",
                    cert_expires_at: 1000,
                    keys,
                },
                1,
            )
        };
        put(1, &keys[..50])?;
        assert!(put(1, &keys[50..51]).is_err());
        for i in 0..10 {
            assert!(db
                .claim_ratchet_key(&user.id, "device", 1, "u/d", &i.to_string(), 2)?
                .is_some());
        }
        put(1, &keys[50..51])?;
        assert!(db
            .claim_ratchet_key(&user.id, "device", 1, "u/d", "11", 2)
            .is_err());
        assert!(db
            .claim_ratchet_key(&user.id, "device", 1, "u/d", "0", 3)?
            .is_some());
        assert!(db
            .claim_ratchet_key(&user.id, "device", 1, "u/d", "0", 500)?
            .is_none());
        put(2, &keys[51..])?;
        assert!(put(1, &keys[..1]).is_err());
        assert!(db
            .claim_ratchet_key(&user.id, "device", 1, "other", "12", 4)?
            .is_none());
        db.remove_device("device")?;
        assert!(db
            .claim_ratchet_key(&user.id, "device", 2, "other", "13", 5)?
            .is_none());
        let free: i64 = db.conn().query_row(
            "SELECT count(*) FROM device_otk WHERE claimed_by IS NULL",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(free, 0);
        Ok(())
    }

    #[test]
    fn legacy_web_push_survives_wake_rotation_and_disable() -> DbResult<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("push.db");
        let db = Db::open(&path)?;
        let user = db.get_or_create_user("alice")?.id;
        let browser =
            db.upsert_web_push_subscription(&user, "phone", "web", "pk", "auth", false)?;
        db.conn()
            .execute_batch("ALTER TABLE web_push_subscriptions DROP COLUMN wake_only")?;
        drop(db);

        let db = Db::open(&path)?;
        for endpoint in ["first", "second", "second"] {
            db.upsert_web_push_subscription(&user, "phone", endpoint, "pk", "auth", true)?;
        }
        assert_eq!(db.web_push_for_user(&user)?.len(), 2);
        assert_eq!(
            db.wake_web_push_for_device(&user, "phone")?
                .unwrap()
                .endpoint,
            "second"
        );
        assert!(db.wake_web_push_for_device(&user, "other")?.is_none());
        assert!(!db.delete_wake_web_push_for_device("other", "phone")?);
        assert!(db.delete_wake_web_push_for_device(&user, "phone")?);
        let rows = db.web_push_for_user(&user)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, browser);
        assert!(!rows[0].wake_only);
        Ok(())
    }

    #[test]
    fn perk_visibility_in_search_and_members() {
        let db = Db::open_in_memory().unwrap();
        let me = db.get_or_create_user("alice").unwrap();
        let peer = db.get_or_create_user("bob").unwrap();
        let chat = db.get_or_create_direct_chat(&me.id, &peer.id).unwrap();
        for end in [None, Some(now_ms() + 60_000), Some(1)] {
            db.set_perk(&peer.id, Some(("spark".into(), end))).unwrap();
            let row = db.search_users("bob", &me.id, 1).unwrap().pop().unwrap();
            let member = db
                .chat_member_keys(&chat)
                .unwrap()
                .into_iter()
                .find(|m| m.user_id == peer.id)
                .unwrap();
            let expected = if end == Some(1) { None } else { Some("spark") };
            assert_eq!(row.perk_tier.as_deref(), expected);
            assert_eq!(row.perk_expires_at, expected.and(end));
            assert_eq!(member.perk_tier, row.perk_tier);
            assert_eq!(member.perk_expires_at, row.perk_expires_at);
        }
    }

    #[test]
    fn wave3b_submit_atomic() {
        let db = Db::open_in_memory().unwrap();
        let chat = db.create_group_chat("test").unwrap();
        let mut sender = String::new();
        for node in ["a", "b"] {
            let user = db
                .ensure_remote_user(node, "alice", "Alice", None, node, "", 1)
                .unwrap();
            db.add_chat_member(&chat, &user.id).unwrap();
            sender = user.id;
        }
        let payload = serde_json::from_value(serde_json::json!({
            "chat_id": chat, "owner_node_id": "owner", "seq": 0, "message_id": "m",
            "sender_node_id": "b", "sender_username": "alice", "kind": "text", "created_at": 1,
            "e2e": serde_json::from_str::<E2eEnvelope>(&test_envelope(&chat, &sender, "text")).unwrap()
        }))
        .unwrap();
        db.conn().execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON federation_outbox
            WHEN (SELECT count(*) FROM federation_outbox) = 1 BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        let submit = || db.commit_group_submit(&sender, &payload, 1);
        assert!(submit().is_err());
        assert!(db.message_by_id("m").unwrap().is_none());
        assert!(db.federation_outbox_due(1, 5).unwrap().is_empty());
        db.conn().execute_batch("DROP TRIGGER fail_second").unwrap();
        assert!(submit().unwrap());
        assert!(!submit().unwrap());
        let rows = db.federation_outbox_due(1, 5).unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            let data: serde_json::Value = serde_json::from_str(&row.payload_json).unwrap();
            assert_eq!(data["seq"], db.message_by_id("m").unwrap().unwrap().seq);
        }
    }

    #[test]
    fn wave3b_owner_seq() {
        let db = Db::open_in_memory().unwrap();
        let chat = db.create_group_chat("test").unwrap();
        let user = db.get_or_create_user("alice").unwrap();
        db.add_chat_member(&chat, &user.id).unwrap();
        let env = test_envelope(&chat, &user.id, "text");
        let insert = |id| {
            db.insert_message(
                id,
                &chat,
                &user.id,
                MessageKind::Text,
                None,
                None,
                Some(&env),
                1,
                None,
            )
            .unwrap()
        };
        let first = insert("first");
        insert("second");
        let seq = db
            .insert_federated_group_message(
                "first",
                &chat,
                &user.id,
                MessageKind::Text,
                None,
                None,
                Some(&env),
                1,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(seq, first);
        assert_eq!(db.message_seq(&chat, "first").unwrap(), Some(first));
    }

    #[test]
    fn wave2b_inbox_atomic_with_message() {
        let db = Db::open_in_memory().unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db.get_or_create_user("bob").unwrap();
        let chat = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        for (event, seq) in [("dm.message", None), ("group.fanout", Some(2))] {
            let envelope = crate::federation::FederationEventEnvelope {
                event_id: event.into(),
                event_type: event.into(),
                created_at: 1,
                payload: serde_json::json!({}),
            };
            let apply = || {
                db.insert_incoming_message(
                    "peer",
                    &envelope,
                    event,
                    &chat,
                    &alice.id,
                    MessageKind::Text,
                    None,
                    None,
                    Some("sealed"),
                    1,
                    None,
                    None,
                    seq,
                )
            };
            db.conn()
                .execute_batch(
                    "CREATE TRIGGER fail_message BEFORE INSERT ON messages
                 BEGIN SELECT RAISE(ABORT, 'busy'); END;",
                )
                .unwrap();
            assert!(apply().is_err());
            assert!(!db.federation_event_seen("peer", event).unwrap());
            db.conn()
                .execute_batch("DROP TRIGGER fail_message")
                .unwrap();
            assert!(apply().unwrap());
            assert!(!apply().unwrap());
            assert!(db.federation_event_seen("peer", event).unwrap());
        }
        assert_eq!(db.messages_after(&chat, 0, 10).unwrap().len(), 2);
    }

    #[test]
    fn wave2b_legacy_recipient_states() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE media_blobs(media_id TEXT PRIMARY KEY);
             INSERT INTO media_blobs VALUES ('m');
             CREATE TABLE user_devices(user_id TEXT, device_id TEXT);
             INSERT INTO user_devices VALUES ('u','a'), ('u','b');
             CREATE TABLE media_recipients(media_id TEXT, user_id TEXT, state TEXT, delivered_at INTEGER);
             INSERT INTO media_recipients VALUES ('m','u','delivered',42), ('m','v','pending',NULL);",
        ).unwrap();
        migrate_media_recipients_to_devices(&conn).unwrap();
        migrate_media_recipients_to_devices(&conn).unwrap();
        let rows: Vec<(String, String, Option<i64>)> = conn
            .prepare("SELECT device_id,state,delivered_at FROM media_recipients ORDER BY device_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("a".into(), "delivered".into(), Some(42)),
                ("b".into(), "delivered".into(), Some(42)),
                ("legacy:v".into(), "pending".into(), None),
            ]
        );
    }

    #[test]
    fn wave2a_first_backup_only_in_server_mode() {
        let db = Db::open_in_memory().unwrap();
        let id = db.get_or_create_user("alice").unwrap().id;
        db.set_identity_backup(&id, "first").unwrap();
        assert!(!db.set_identity_backup(&id, "second").unwrap());
        assert_eq!(db.identity_backup(&id).unwrap().as_deref(), Some("first"));
        db.set_backup_mode(&id, messeger_shared::RecoveryMode::Strict)
            .unwrap();
        assert!(!db.set_identity_backup(&id, "late").unwrap());
        assert!(db.identity_backup(&id).unwrap().is_none());
    }

    #[test]
    fn wave2a_totp_rotation_requires_confirmation() {
        let db = Db::open_in_memory().unwrap();
        let id = db.get_or_create_user("alice").unwrap().id;
        db.set_totp_secret(&id, "old").unwrap();
        db.enable_totp(&id, "old", 5, &["code".into()]).unwrap();
        db.set_totp_secret(&id, "new").unwrap();
        assert!(!db.enable_totp(&id, "stale", 6, &[]).unwrap());
        let row = db.security_row(&id).unwrap();
        assert!(row.totp_enabled);
        assert_eq!(row.totp_secret.as_deref(), Some("old"));
        assert_eq!(row.totp_last_step, 5);
        assert_eq!(row.backup_codes_left, 1);
        assert!(db.enable_totp(&id, "new", 6, &["next".into()]).unwrap());
        let row = db.security_row(&id).unwrap();
        assert_eq!(row.totp_secret.as_deref(), Some("new"));
        assert!(!db.take_backup_code(&id, "code", 7).unwrap());
        assert!(db.take_backup_code(&id, "next", 7).unwrap());
    }

    #[test]
    fn wave2a_e2e_edit_clears_body() {
        let db = Db::open_in_memory().unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db.get_or_create_user("bob").unwrap();
        let chat = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        db.insert_message(
            "m",
            &chat,
            &alice.id,
            MessageKind::Text,
            Some("old"),
            None,
            None,
            1,
            None,
        )
        .unwrap();
        // A pre-upgrade row may still have an old plaintext body.
        db.edit_message("m", &test_envelope(&chat, &alice.id, "sealed"), 2)
            .unwrap();
        let messages = db.messages_after(&chat, 0, 10).unwrap();
        assert_eq!(messages[0].edited_at, Some(2));
        assert!(messages[0].body.is_none());
    }

    #[test]
    fn creates_users_chats_and_messages() {
        let db = Db::open_in_memory().unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db.get_or_create_user("bob").unwrap();
        // Idempotent by username.
        assert_eq!(db.get_or_create_user("alice").unwrap().id, alice.id);

        let chat_id = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        let same = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        assert_eq!(chat_id, same, "direct chat must be reused");

        let seq1 = db
            .insert_message(
                "m1",
                &chat_id,
                &alice.id,
                MessageKind::Text,
                None,
                None,
                Some(&test_envelope(&chat_id, &alice.id, "hi")),
                1,
                None,
            )
            .unwrap();
        let seq2 = db
            .insert_message(
                "m2",
                &chat_id,
                &bob.id,
                MessageKind::Text,
                None,
                None,
                Some(&test_envelope(&chat_id, &bob.id, "yo")),
                2,
                None,
            )
            .unwrap();
        assert_eq!((seq1, seq2), (1, 2));

        let msgs = db.messages_after(&chat_id, 0, 50).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(db.messages_after(&chat_id, 1, 50).unwrap().len(), 1);

        let chats = db.chats_for_user(&alice.id).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].peer_id.as_deref(), Some(bob.id.as_str()));
        assert_eq!(chats[0].last_message.as_deref(), Some("🔒 сообщение"));
    }

    /// Fetching a media message over HTTP used to self-deadlock: the query held
    /// the connection mutex while `media_info` tried to lock it again.
    #[test]
    fn messages_after_resolves_media_without_deadlock() {
        let db = Db::open_in_memory().unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db.get_or_create_user("bob").unwrap();
        let chat_id = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();

        let media_id = "media-1";
        db.insert_message(
            "m-media",
            &chat_id,
            &alice.id,
            MessageKind::Media,
            None,
            Some(media_id),
            Some(&test_envelope(&chat_id, &alice.id, "photo")),
            1,
            None,
        )
        .unwrap();
        let info = MediaInfo {
            media_id: media_id.to_string(),
            kind: MediaKind::Photo,
            mime: "application/octet-stream".to_string(),
            size_bytes: 128,
            sha256: "deadbeef".to_string(),
            width: Some(64),
            height: Some(64),
            duration_ms: None,
        };
        db.insert_media_blob(
            &info,
            "m-media",
            &chat_id,
            &alice.id,
            "x",
            1,
            i64::MAX,
            false,
        )
        .unwrap();

        let msgs = db.messages_after(&chat_id, 0, 50).unwrap();
        assert_eq!(msgs.len(), 1);
        let media = msgs[0].media.as_ref().expect("media resolved");
        assert_eq!(media.media_id, media_id);
        assert_eq!(media.width, Some(64));
        assert_eq!(
            db.message_by_id("m-media").unwrap().unwrap().media,
            Some(info)
        );
    }

    #[test]
    fn sessions_resolve_to_users() {
        let db = Db::open_in_memory().unwrap();
        let u = db.get_or_create_user("carol").unwrap();
        let token = db.create_session(&u.id, "dev-test", "test").unwrap().0;
        let stored_token: String = db
            .conn()
            .query_row("SELECT token FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored_token, session_token_hash(&token));
        assert_ne!(stored_token, token);
        assert!(db.session_identity(&stored_token).unwrap().is_none());
        assert_eq!(stored_token.len(), 64);
        assert_eq!(db.user_by_token(&token).unwrap().unwrap().id, u.id);
        assert_eq!(db.session_identity(&token).unwrap().unwrap().0, u.id);
        assert!(db.user_by_token("nope").unwrap().is_none());
        db.touch_session(&token).unwrap();
    }

    #[test]
    fn migrates_legacy_plaintext_session_tokens_without_invalidating_them() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("server.db");
        let user_id;
        let token;
        {
            let db = Db::open(&path).expect("new db");
            user_id = db.get_or_create_user("session-migration").unwrap().id;
            token = db
                .create_session(&user_id, "dev-migration", "test")
                .unwrap()
                .0;
            // Simulate the legacy schema and its plaintext bearer token.
            let conn = db.conn();
            conn.execute(
                "UPDATE sessions SET token = ?1 WHERE user_id = ?2",
                params![token, user_id],
            )
            .unwrap();
            conn.execute_batch("ALTER TABLE sessions DROP COLUMN token_hash_version")
                .unwrap();
        }

        let db = Db::open(&path).expect("legacy db migration");
        let stored_token: String = db
            .conn()
            .query_row(
                "SELECT token FROM sessions WHERE user_id = ?1",
                [&user_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_token, session_token_hash(&token));
        assert_eq!(db.user_by_token(&token).unwrap().unwrap().id, user_id);
        assert_eq!(db.session_identity(&token).unwrap().unwrap().0, user_id);

        // Reopening must not hash an already migrated token a second time.
        drop(db);
        let db = Db::open(&path).expect("reopen migrated db");
        let stored_again: String = db
            .conn()
            .query_row(
                "SELECT token FROM sessions WHERE user_id = ?1",
                [&user_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_again, stored_token);
        assert_eq!(db.user_by_token(&token).unwrap().unwrap().id, user_id);
    }

    /// Regression: a pre-7.1 database has `media_recipients` without
    /// `device_id`. `CREATE INDEX idx_media_recipients_device` used to run in the
    /// first schema batch, i.e. before the rebuild, and aborted startup with
    /// “no such column: device_id”.
    #[test]
    fn migrates_legacy_media_recipients_before_creating_the_index() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("server.db");
        {
            let raw = Connection::open(&path).expect("raw db");
            raw.execute_batch(
                "CREATE TABLE media_blobs (
                     media_id TEXT PRIMARY KEY,
                     message_id TEXT NOT NULL,
                     chat_id TEXT NOT NULL,
                     sender_id TEXT NOT NULL,
                     type TEXT NOT NULL,
                     mime TEXT NOT NULL,
                     size_bytes INTEGER NOT NULL,
                     tmp_path TEXT NOT NULL,
                     sha256 TEXT NOT NULL,
                     status TEXT NOT NULL,
                     created_at INTEGER NOT NULL,
                     expires_at INTEGER NOT NULL,
                     width INTEGER,
                     height INTEGER,
                     duration_ms INTEGER
                 );
                 CREATE TABLE media_recipients (
                     media_id    TEXT NOT NULL,
                     user_id     TEXT NOT NULL,
                     state       TEXT NOT NULL,
                     delivered_at INTEGER,
                     PRIMARY KEY (media_id, user_id)
                 );
                 INSERT INTO media_recipients VALUES ('old-media', 'u1', 'pending', NULL);",
            )
            .expect("legacy schema");
        }

        let db = Db::open(&path).expect("opening an old database must not fail");
        {
            let conn = db.conn();
            let has_device: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('media_recipients')
                     WHERE name = 'device_id'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(has_device, 1, "device_id was added by the rebuild");
            let has_index: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index' AND name = 'idx_media_recipients_device'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(has_index, 1, "index is created after the migration");
        }

        // The migrated table serves per-device acks like a fresh one.
        let info = MediaInfo {
            media_id: "m1".to_string(),
            kind: MediaKind::File,
            mime: "application/octet-stream".to_string(),
            size_bytes: 1,
            sha256: "deadbeef".to_string(),
            width: None,
            height: None,
            duration_ms: None,
        };
        db.insert_media_blob(&info, "msg", "chat", "sender", "x", 1, i64::MAX, false)
            .unwrap();
        db.add_media_recipient("m1", "device-a", "u1").unwrap();
        assert_eq!(db.acknowledge_delivery("m1", "device-a").unwrap(), 0);
    }
}
