//! Persistent zero-knowledge media storage and retention.
//!
//! Stage 2D turns the temporary relay buffer into a store that survives a
//! restart. Blobs land in `<data_dir>/blobs/`, are addressed by an opaque
//! `media_id`, and are removed only when the operator retention policy says so:
//!
//! * `max_disk_gb` (default) — keep everything until the quota is exceeded, then
//!   evict the oldest heavy originals first, smaller originals next and encrypted
//!   previews last;
//! * `ttl_days` — drop blobs older than the configured number of days;
//! * `forever` — never expire automatically.
//!
//! The server still learns nothing about the content: names, MIME types and
//! keys stay inside the E2E envelope, and the database only stores sizes,
//! hashes and timestamps.

use crate::blob_store::{BlobError, LocalFsBlobStore};
use crate::db::{Db, DbError, DbResult};
use messeger_shared::{now_ms, MediaInfo, MediaKind, MessageDto, MessageKind, PendingMediaItem};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

pub use crate::blob_store::ByteRange;

/// Default retention mode: keep media while the node has free disk space.
pub const RETENTION_MODE_MAX_DISK: &str = "max_disk_gb";
pub const RETENTION_MODE_TTL_DAYS: &str = "ttl_days";
pub const RETENTION_MODE_FOREVER: &str = "forever";

/// Originals at or above this size are evicted before smaller files.
pub const HEAVY_ORIGINAL_BYTES: i64 = 3 * 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RetentionMode {
    #[default]
    MaxDiskGb,
    TtlDays,
    Forever,
}

impl RetentionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            RETENTION_MODE_MAX_DISK => Some(Self::MaxDiskGb),
            RETENTION_MODE_TTL_DAYS => Some(Self::TtlDays),
            RETENTION_MODE_FOREVER => Some(Self::Forever),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MaxDiskGb => RETENTION_MODE_MAX_DISK,
            Self::TtlDays => RETENTION_MODE_TTL_DAYS,
            Self::Forever => RETENTION_MODE_FOREVER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub mode: RetentionMode,
    pub max_disk_gb: u64,
    pub ttl_days: i64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            mode: RetentionMode::MaxDiskGb,
            max_disk_gb: 10,
            ttl_days: 90,
        }
    }
}

impl RetentionPolicy {
    pub fn limit_bytes(&self) -> u64 {
        self.max_disk_gb.saturating_mul(GIB)
    }

    pub fn ttl_ms(&self) -> i64 {
        self.ttl_days.max(0).saturating_mul(DAY_MS)
    }

    /// Apply the runtime `node_settings` overrides on top of the compiled
    /// defaults. A malformed stored value falls back to the default instead of
    /// making the node unable to sweep its own storage.
    pub fn resolve(&self, db: &Db) -> DbResult<Self> {
        let mut policy = *self;
        if let Some(raw) = db.node_setting("media_retention_mode")? {
            if let Some(mode) = RetentionMode::parse(&raw) {
                policy.mode = mode;
            }
        }
        if let Some(raw) = db.node_setting("media_max_disk_gb")? {
            if let Ok(value) = raw.trim().parse::<u64>() {
                policy.max_disk_gb = value;
            }
        }
        if let Some(raw) = db.node_setting("media_ttl_days")? {
            if let Ok(value) = raw.trim().parse::<i64>() {
                policy.ttl_days = value.max(0);
            }
        }
        Ok(policy)
    }
}

#[derive(Debug)]
pub struct AcceptMedia {
    pub message_id: String,
    pub chat_id: String,
    pub sender_id: String,
    /// Device that uploaded the blob. Its own ack is not required and it is
    /// excluded from the recipient fan-out.
    pub sender_device_id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    pub bytes: Vec<u8>,
    /// BLAKE3 root supplied by a resumable upload (advertised on Range responses).
    pub blake3: Option<String>,
    /// Opaque E2E envelope. When set the blob is ciphertext and the server must
    /// not inspect or advertise its real type.
    pub e2e_envelope: Option<String>,
    /// Optional quoted message id.
    pub reply_to_message_id: Option<String>,
    /// Set when this blob is a comment of a channel feed post.
    pub thread_root_id: Option<String>,
    /// Encrypted preview uploaded before the original (stage 2D).
    pub preview_media_id: Option<String>,
}

/// A standalone encrypted preview blob. It is linked to its message when the
/// original upload arrives; until then only its uploader can read it.
#[derive(Debug)]
pub struct AcceptPreview {
    pub chat_id: String,
    pub sender_id: String,
    pub kind: MediaKind,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug)]
pub struct AcceptResult {
    pub media: MediaInfo,
    pub message: MessageDto,
    /// `(device_id, user_id)` pairs that must confirm delivery — every active
    /// device of every member except the uploading device.
    pub recipients: Vec<(String, String)>,
    /// BLAKE3 root of the stored bytes. Advertised to a federated peer so its
    /// copy can be verified before caching.
    pub blake3: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub remaining: i64,
    pub deleted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GcReport {
    pub expired_deleted: usize,
    /// Blobs removed because the disk quota was exceeded.
    pub evicted: usize,
    pub evicted_originals: usize,
    pub evicted_previews: usize,
    /// Bytes freed by TTL expiry and quota eviction.
    pub freed_bytes: u64,
    /// Files moved from the old `tmp_relay/` layout into the permanent store.
    pub migrated: usize,
    /// Unfinished resumable-upload sessions dropped after 24 h.
    pub expired_uploads: usize,
    pub orphans_deleted: usize,
    pub files_remaining: usize,
    pub bytes_used: u64,
}

/// One verified range read of a relay blob.
#[derive(Debug)]
pub struct BlobRange {
    pub bytes: Vec<u8>,
    pub info: MediaInfo,
    pub blake3: Option<String>,
    pub total: u64,
    pub start: u64,
    pub end: u64,
    pub satisfiable: bool,
}

#[derive(Clone)]
pub struct RelayStore {
    // Publishers run concurrently; GC needs an exclusive view of files and rows.
    publication: Arc<std::sync::RwLock<()>>,
    db: Arc<Db>,
    blobs: Arc<LocalFsBlobStore>,
    /// Upload staging (`tmp_relay/uploads`). Finished blobs never live here.
    uploads_dir: PathBuf,
    /// Pre-2D single-directory layout, kept only for migration.
    legacy_dir: PathBuf,
    defaults: RetentionPolicy,
}

impl RelayStore {
    pub fn new(
        db: Arc<Db>,
        data_dir: impl AsRef<Path>,
        defaults: RetentionPolicy,
    ) -> DbResult<Self> {
        let data_dir = data_dir.as_ref();
        let blobs = LocalFsBlobStore::new(data_dir.join("blobs"))
            .map_err(|e| DbError::Invalid(e.to_string()))?;
        let uploads_dir = data_dir.join("tmp_relay").join("uploads");
        std::fs::create_dir_all(&uploads_dir)
            .map_err(|e| DbError::Invalid(format!("create upload dir {uploads_dir:?}: {e}")))?;
        Ok(Self {
            publication: Arc::default(),
            db,
            blobs: Arc::new(blobs),
            uploads_dir,
            legacy_dir: data_dir.join("tmp_relay"),
            defaults,
        })
    }

    pub fn blob_store(&self) -> &Arc<LocalFsBlobStore> {
        &self.blobs
    }

    /// Root of the permanent store (logs and the health endpoint use it).
    pub fn tmp_dir(&self) -> &Path {
        self.blobs.root()
    }

    pub fn blob_dir(&self) -> &Path {
        self.blobs.root()
    }

    pub fn blob_path(&self, media_id: &str) -> PathBuf {
        self.blobs
            .path_for(media_id)
            .unwrap_or_else(|_| self.blobs.root().join("invalid.blob"))
    }

    /// Root of all in-progress resumable uploads (`tmp_relay/uploads`).
    pub fn uploads_dir(&self) -> PathBuf {
        self.uploads_dir.clone()
    }

    fn upload_dir(&self, upload_id: &str) -> PathBuf {
        let safe: String = upload_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.uploads_dir.join(safe)
    }

    pub fn upload_chunk_path(&self, upload_id: &str, index: u32) -> PathBuf {
        self.upload_dir(upload_id).join(format!("{index}.chunk"))
    }

    /// Create the staging directory of an upload session (idempotent).
    pub fn ensure_upload_dir(&self, upload_id: &str) -> DbResult<()> {
        let dir = self.upload_dir(upload_id);
        std::fs::create_dir_all(&dir)
            .map_err(|e| DbError::Invalid(format!("create upload dir {dir:?}: {e}")))
    }

    pub fn upload_assembled_path(&self, upload_id: &str) -> PathBuf {
        self.upload_dir(upload_id).join("assembled.part")
    }

    /// Drop every directory that belongs to an upload that is no longer in the
    /// DB (completed sessions keep their blob, not their staging dir).
    pub fn gc_upload_dirs(&self) -> usize {
        let root = self.uploads_dir();
        let mut removed = 0;
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let id = entry.file_name().to_string_lossy().to_string();
                    if self.db.media_upload(&id).ok().flatten().is_none()
                        && std::fs::remove_dir_all(&path).is_ok()
                    {
                        removed += 1;
                    }
                }
            }
        }
        removed
    }

    /// Persist an uploaded blob, register the message and arm the recipient acks.
    pub fn accept(&self, req: AcceptMedia) -> DbResult<AcceptResult> {
        self.accept_inner(req, None)
    }

    /// Finish a resumable upload whose chunks were already concatenated into
    /// `source`: the file is moved into the store and hashed while streaming,
    /// so a 200 MiB blob never has to sit in RAM.
    pub fn accept_path(&self, req: AcceptMedia, source: PathBuf) -> DbResult<AcceptResult> {
        self.accept_inner(req, Some(source))
    }

    fn accept_inner(&self, req: AcceptMedia, source: Option<PathBuf>) -> DbResult<AcceptResult> {
        let _publication = self.publication.read().unwrap_or_else(|e| e.into_inner());
        if !self.db.is_member(&req.chat_id, &req.sender_id)? {
            return Err(DbError::NotFound(format!("chat {}", req.chat_id)));
        }
        let e2e = self
            .db
            .require_media_e2e(&req.chat_id, req.e2e_envelope.as_deref())?;
        let created_at = now_ms();
        let media_id = uuid::Uuid::new_v4().to_string();

        let (sha256, size_bytes, computed_blake3) = match source {
            Some(src) => {
                let (sha, size, b3) = hash_file(&src)?;
                self.blobs
                    .put_file_blocking(&media_id, &src)
                    .map_err(map_blob_error)?;
                (sha, size, b3)
            }
            None => {
                let b3 = blake3::hash(&req.bytes).to_hex().to_string();
                self.blobs
                    .put_blocking(&media_id, &req.bytes)
                    .map_err(map_blob_error)?;
                (
                    hex::encode(Sha256::digest(&req.bytes)),
                    req.bytes.len() as i64,
                    b3,
                )
            }
        };
        if let Some(expected) = req.blake3.as_deref() {
            if !expected.eq_ignore_ascii_case(&computed_blake3) {
                let _ = self.blobs.delete_blocking(&media_id);
                return Err(DbError::Invalid("blake3 загрузки не совпадает".into()));
            }
        }

        let media = MediaInfo {
            media_id: media_id.clone(),
            kind: req.kind,
            mime: req.mime.clone(),
            size_bytes,
            sha256,
            width: req.width,
            height: req.height,
            duration_ms: req.duration_ms,
        };

        let seq = match self.db.commit_media_message(
            &req,
            &media,
            self.blob_path(&media_id).to_string_lossy().as_ref(),
            created_at,
        ) {
            Ok(seq) => seq,
            Err(error) => {
                let _ = self.blobs.delete_blocking(&media_id);
                return Err(error);
            }
        };
        self.db.set_media_blake3(&media_id, &computed_blake3)?;
        if let Some(preview_id) = req.preview_media_id.as_deref() {
            // A preview is optional and never blocks the original message: a bad
            // or foreign id is ignored rather than failing the upload.
            if let Err(e) =
                self.db
                    .link_preview_blob(preview_id, &req.message_id, &req.chat_id, &req.sender_id)
            {
                warn!("[blob] preview {preview_id} not linked: {e}");
            }
        }

        let members = self.db.chat_member_ids(&req.chat_id)?;
        let mut recipients = Vec::new();
        for member in members {
            // A remote (shadow) member is one node, not a list of devices: the
            // peer acknowledges the blob once it cached it locally.
            if let Some(node_id) = self.db.remote_node_id_for_user(&member)? {
                let device_id = format!("node:{node_id}");
                self.db
                    .add_media_recipient(&media_id, &device_id, &member)?;
                recipients.push((device_id, member));
                continue;
            }
            let devices = self.db.devices_for_user(&member)?;
            if devices.is_empty() {
                // Legacy account that never logged in with a device-aware
                // client: keep the old user-level ack so the blob can still be
                // released. The sender itself never becomes a recipient.
                if member == req.sender_id {
                    continue;
                }
                let device_id = format!("legacy:{member}");
                self.db
                    .add_media_recipient(&media_id, &device_id, &member)?;
                recipients.push((device_id, member));
                continue;
            }
            for device in devices {
                if member == req.sender_id && device.device_id == req.sender_device_id {
                    continue;
                }
                self.db
                    .add_media_recipient(&media_id, &device.device_id, &member)?;
                recipients.push((device.device_id, member.clone()));
            }
        }

        let from = self
            .db
            .user_by_id(&req.sender_id)?
            .map(|u| u.username)
            .unwrap_or_else(|| req.sender_id.clone());
        let to = recipients
            .iter()
            .filter_map(|(_, id)| self.db.user_by_id(id).ok().flatten().map(|u| u.username))
            .collect::<Vec<_>>()
            .join(",");

        info!(
            "[blob] STORED media={} kind={} size={} mime={} encrypted={} preview={} from={} to=[{}]",
            media_id,
            req.kind,
            size_bytes,
            media.mime,
            req.e2e_envelope.is_some(),
            req.preview_media_id.is_some(),
            from,
            to
        );

        let message = MessageDto {
            id: req.message_id,
            chat_id: req.chat_id,
            sender_id: req.sender_id,
            seq,
            kind: MessageKind::Media,
            body: None,
            created_at,
            media: Some(media.clone()),
            e2e,
            reply_to_message_id: req.reply_to_message_id,
            edited_at: None,
            deleted: false,
            reactions: Vec::new(),
            thread_root_id: req.thread_root_id,
            comments_count: 0,
            views_count: 0,
        };

        Ok(AcceptResult {
            media,
            message,
            recipients,
            blake3: computed_blake3,
        })
    }

    /// Store an encrypted preview as a standalone blob. The original upload
    /// links it to the message with `preview_media_id`.
    pub fn accept_preview(&self, req: AcceptPreview) -> DbResult<MediaInfo> {
        let _publication = self.publication.read().unwrap_or_else(|e| e.into_inner());
        if !self.db.is_member(&req.chat_id, &req.sender_id)? {
            return Err(DbError::NotFound(format!("chat {}", req.chat_id)));
        }
        let media_id = uuid::Uuid::new_v4().to_string();
        self.blobs
            .put_blocking(&media_id, &req.bytes)
            .map_err(map_blob_error)?;
        let blake3 = blake3::hash(&req.bytes).to_hex().to_string();
        let media = MediaInfo {
            media_id: media_id.clone(),
            kind: req.kind,
            mime: "application/octet-stream".to_string(),
            size_bytes: req.bytes.len() as i64,
            sha256: req.sha256,
            width: None,
            height: None,
            duration_ms: None,
        };
        self.db.insert_media_blob(
            &media,
            "",
            &req.chat_id,
            &req.sender_id,
            self.blob_path(&media_id).to_string_lossy().as_ref(),
            now_ms(),
            0,
            true,
        )?;
        self.db.set_media_blake3(&media_id, &blake3)?;
        info!(
            "[blob] STORED preview media={} kind={} size={} from={}",
            media_id, req.kind, media.size_bytes, req.sender_id
        );
        Ok(media)
    }

    /// Read a full blob for a peer node. A blob is visible only to the node that
    /// hosts the other side of a federated direct chat, or to a node that still
    /// has an active member in the federated group owning the blob (original or
    /// preview). A peer can never probe local or other peers' blobs.
    pub fn read_blob_for_node(&self, media_id: &str, node_id: &str) -> DbResult<(Vec<u8>, String)> {
        let (path, status, chat_id) = self
            .db
            .media_location(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        if status == "deleted" || status == "remote" {
            return Err(DbError::Gone(format!("media {media_id} expired")));
        }
        let direct_peer =
            matches!(self.db.chat_remote_node(&chat_id)?, Some(owner) if owner == node_id);
        let group_member = !direct_peer
            && self.db.chat_owner_node(&chat_id)?.is_some()
            && self.db.node_has_chat_member(&chat_id, node_id)?;
        if !direct_peer && !group_member {
            return Err(DbError::NotFound(format!("media {media_id}")));
        }
        let bytes = self.read_bytes(media_id, &path)?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok((bytes, hash))
    }

    /// Store a blob fetched from a peer into the local store and arm the acks of
    /// every local device that still needs it. The caller verified the file.
    pub fn cache_remote_blob(
        &self,
        media_id: &str,
        source: &Path,
        recipients: &[(String, String)],
    ) -> DbResult<()> {
        // A losing fetch must never overwrite or unlink the winner's file.
        let _publication = self.publication.write().unwrap_or_else(|e| e.into_inner());
        let location = self.db.media_location(media_id)?;
        match location.as_ref().map(|row| row.1.as_str()) {
            Some("relay") => return Ok(()),
            Some("remote") => {}
            _ => return Err(DbError::Gone(format!("media {media_id}"))),
        }
        self.blobs
            .put_file_blocking(media_id, source)
            .map_err(map_blob_error)?;
        let path = self.blob_path(media_id);
        if let Err(error) = self.db.mark_remote_media_cached(
            media_id,
            path.to_string_lossy().as_ref(),
            0,
            recipients,
        ) {
            self.blobs
                .delete_blocking(media_id)
                .map_err(map_blob_error)?;
            return Err(error);
        }
        Ok(())
    }

    /// A peer node confirmed it stored the blob. Delivery no longer unlinks the
    /// file: retention decides when it goes, so a later device can still fetch it.
    pub fn ack_node(&self, media_id: &str, node_id: &str) -> DbResult<DeliveryOutcome> {
        self.mark_delivered(media_id, &format!("node:{node_id}"))
    }

    /// Confirm local storage by one device. The blob stays available under the
    /// node's retention policy; only the pending-ack bookkeeping changes.
    pub fn mark_delivered(&self, media_id: &str, device_id: &str) -> DbResult<DeliveryOutcome> {
        let (status, _) = self
            .db
            .media_location(media_id)?
            .map(|(_, status, _)| (status, ()))
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        if status == "deleted" {
            return Ok(DeliveryOutcome {
                remaining: 0,
                deleted: true,
            });
        }
        let pending = self.db.acknowledge_delivery(media_id, device_id)?;
        info!(
            "[blob] DELIVERED media={} by_device={} pending={}",
            media_id, device_id, pending
        );
        Ok(DeliveryOutcome {
            remaining: pending,
            deleted: false,
        })
    }

    /// Delete-for-everyone cleanup: unlink every blob of a message (including its
    /// preview) and mark the rows deleted. Returns how many files were removed.
    pub fn delete_blobs_for_message(&self, message_id: &str) -> DbResult<usize> {
        let _exclusive = self.publication.write().unwrap_or_else(|e| e.into_inner());
        let ids = self.db.media_ids_for_message(message_id)?;
        let mut removed = 0;
        for media_id in ids {
            if let Some((path, status, _)) = self.db.media_location(&media_id)? {
                if status != "deleted" {
                    removed += usize::from(self.unlink(&media_id, &path));
                    self.db
                        .mark_media_deleted_reason(&media_id, "message_deleted")?;
                }
            }
        }
        if removed > 0 {
            info!(
                "[blob] DELETED message={} blobs={} (delete for everyone)",
                message_id, removed
            );
        }
        Ok(removed)
    }

    /// Read a blob for a recipient. Only chat members may fetch it.
    pub fn read_blob(&self, media_id: &str, user_id: &str) -> DbResult<(Vec<u8>, MediaInfo)> {
        let range = self.read_blob_range(media_id, user_id, None)?;
        Ok((range.bytes, range.info))
    }

    /// Read the full blob or an inclusive byte range. `start`/`end` are clamped
    /// to the file length; the caller validates `HTTP Range` syntax before
    /// calling this. Returns the real total length for `Content-Range`.
    pub fn read_blob_range(
        &self,
        media_id: &str,
        user_id: &str,
        range: Option<ByteRange>,
    ) -> DbResult<BlobRange> {
        let (path, status, chat_id) = self
            .db
            .media_location(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        if !self.db.is_member(&chat_id, user_id)? {
            return Err(DbError::NotFound(format!("media {media_id}")));
        }
        if status == "deleted" {
            return Err(DbError::Gone(format!("media {media_id} expired")));
        }
        let read = self.read_range(media_id, &path, range)?;
        let _ = self.db.touch_media_access(media_id, now_ms());
        let info = self
            .db
            .media_info(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        let blake3 = self.db.media_blake3(media_id)?;
        Ok(BlobRange {
            bytes: read.bytes,
            info,
            blake3,
            total: read.total,
            start: read.start,
            end: read.end,
            satisfiable: read.satisfiable,
        })
    }

    /// Concatenate all uploaded chunks into one file, verifying the declared
    /// size/hashes while streaming. The staging directory is left in place; the
    /// caller moves the assembled file into the store before cleanup.
    pub fn assemble_upload(
        &self,
        upload_id: &str,
        chunk_count: u32,
        expected_size: i64,
        expected_sha256: Option<&str>,
        expected_blake3: Option<&str>,
    ) -> DbResult<PathBuf> {
        let dir = self.upload_dir(upload_id);
        let assembled = self.upload_assembled_path(upload_id);
        let part = assembled.with_extension("assembling");
        let result = (|| -> DbResult<()> {
            let mut out = std::fs::File::create(&part)
                .map_err(|e| DbError::Invalid(format!("create {part:?}: {e}")))?;
            let mut sha = Sha256::new();
            let mut b3 = blake3::Hasher::new();
            let mut total: i64 = 0;
            let mut buf = vec![0u8; 512 * 1024];
            for index in 0..chunk_count {
                let chunk = dir.join(format!("{index}.chunk"));
                let mut file = std::fs::File::open(&chunk).map_err(|e| {
                    DbError::Invalid(format!("missing chunk {index} ({chunk:?}): {e}"))
                })?;
                loop {
                    let read = file
                        .read(&mut buf)
                        .map_err(|e| DbError::Invalid(format!("read {chunk:?}: {e}")))?;
                    if read == 0 {
                        break;
                    }
                    out.write_all(&buf[..read])
                        .map_err(|e| DbError::Invalid(format!("write {part:?}: {e}")))?;
                    sha.update(&buf[..read]);
                    b3.update(&buf[..read]);
                    total += read as i64;
                }
            }
            out.sync_all().ok();
            drop(out);
            if total != expected_size {
                return Err(DbError::Invalid(format!(
                    "размер загрузки {total} вместо {expected_size}"
                )));
            }
            let actual_sha = hex::encode(sha.finalize());
            if let Some(expected) = expected_sha256 {
                if !expected.eq_ignore_ascii_case(&actual_sha) {
                    return Err(DbError::Invalid("sha256 загрузки не совпадает".into()));
                }
            }
            if let Some(expected) = expected_blake3 {
                if !expected.eq_ignore_ascii_case(b3.finalize().to_hex().as_str()) {
                    return Err(DbError::Invalid("blake3 загрузки не совпадает".into()));
                }
            }
            std::fs::rename(&part, &assembled)
                .map_err(|e| DbError::Invalid(format!("rename {part:?}: {e}")))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result.map(|()| assembled)
    }

    /// Remove the staging directory of a finished (or aborted) upload.
    pub fn cleanup_upload(&self, upload_id: &str) {
        let _ = std::fs::remove_dir_all(self.upload_dir(upload_id));
    }

    pub fn pending_for_device(&self, device_id: &str) -> DbResult<Vec<PendingMediaItem>> {
        self.db.pending_media_for_device(device_id)
    }

    /// A session/device was revoked: drop its pending acks. Blobs are no longer
    /// unlinked here — they belong to the chat and follow the retention policy.
    pub fn revoke_device(&self, device_id: &str) -> DbResult<usize> {
        if device_id.trim().is_empty() {
            return Ok(0);
        }
        let _ = self.db.drop_device_pending(device_id)?;
        Ok(0)
    }

    pub fn retention(&self) -> DbResult<RetentionPolicy> {
        self.defaults.resolve(&self.db)
    }

    /// Operator-facing snapshot of the media store (`GET /api/admin/storage/stats`).
    pub fn storage_stats(&self) -> DbResult<messeger_shared::StorageStats> {
        let policy = self.retention()?;
        let usage = self.db.media_storage_usage()?;
        Ok(messeger_shared::StorageStats {
            used_bytes: usage.used_bytes(),
            // `0` means “no byte quota”: TTL and forever modes are bounded by
            // time or not at all.
            limit_bytes: if policy.mode == RetentionMode::MaxDiskGb {
                policy.limit_bytes()
            } else {
                0
            },
            mode: policy.mode.as_str().to_string(),
            max_disk_gb: policy.max_disk_gb,
            ttl_days: policy.ttl_days,
            originals_bytes: usage.originals_bytes,
            previews_bytes: usage.previews_bytes,
            originals_count: usage.originals_count,
            previews_count: usage.previews_count,
            data_dir: None,
        })
    }

    /// TTL sweep, quota eviction, legacy migration and orphan cleanup. Safe to
    /// call on a timer.
    pub fn gc(&self) -> DbResult<GcReport> {
        let now = now_ms();
        let policy = self.retention()?;
        let mut report = GcReport::default();

        for upload_id in self.db.expired_media_uploads(now)? {
            let dir = self.upload_dir(&upload_id);
            if std::fs::remove_dir_all(&dir).is_ok() {
                report.expired_uploads += 1;
            }
            self.db.delete_media_upload(&upload_id)?;
            info!("[blob] GC unfinished upload={upload_id} (24h ttl)");
        }
        self.gc_upload_dirs();
        let _exclusive = self.publication.write().unwrap_or_else(|e| e.into_inner());
        report.migrated = self.migrate_legacy_blobs();

        let configured_retention_days = crate::policies::retention_days(&self.db)?;
        if policy.mode == RetentionMode::TtlDays || configured_retention_days.is_some() {
            let ttl_ms = configured_retention_days
                .map(|days| i64::from(days).saturating_mul(24 * 60 * 60 * 1000))
                .unwrap_or_else(|| policy.ttl_ms());
            let cutoff = now.saturating_sub(ttl_ms);
            for (media_id, path, is_preview) in self.db.expired_media_before(cutoff)? {
                self.unlink(&media_id, &path);
                self.db.mark_media_deleted_reason(&media_id, "expired")?;
                report.expired_deleted += 1;
                if let Some(size) = self
                    .db
                    .media_size(&media_id)?
                    .and_then(|size| u64::try_from(size).ok())
                {
                    report.freed_bytes = report.freed_bytes.saturating_add(size);
                }
                if is_preview {
                    info!("[blob] GC expired preview={media_id} (ttl reached)");
                } else {
                    info!("[blob] GC expired media={media_id} (ttl reached)");
                }
            }
        }

        if policy.mode == RetentionMode::MaxDiskGb {
            let limit = policy.limit_bytes();
            let usage = self.db.media_storage_usage()?;
            let mut used = usage.originals_bytes.saturating_add(usage.previews_bytes);
            if used > limit {
                for candidate in self.db.eviction_candidates()? {
                    if used <= limit {
                        break;
                    }
                    if candidate.size_bytes <= 0 {
                        continue;
                    }
                    self.unlink(&candidate.media_id, &candidate.path);
                    self.db
                        .mark_media_deleted_reason(&candidate.media_id, "quota")?;
                    used = used.saturating_sub(candidate.size_bytes as u64);
                    report.freed_bytes = report
                        .freed_bytes
                        .saturating_add(candidate.size_bytes.max(0) as u64);
                    if candidate.is_preview {
                        report.evicted_previews += 1;
                        info!("[blob] GC evicted preview={} (quota)", candidate.media_id);
                    } else {
                        report.evicted_originals += 1;
                        info!(
                            "[blob] GC evicted media={} size={} (quota)",
                            candidate.media_id,
                            messeger_shared::format_bytes(candidate.size_bytes as u64)
                        );
                    }
                    report.evicted += 1;
                }
            }
        }

        // Check candidates against current ownership while publishers are excluded.
        let candidates = self.blobs.live_files();
        let live: std::collections::HashSet<PathBuf> = self
            .db
            .all_live_media_paths()?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        for path in candidates {
            if !live.contains(&path) && std::fs::remove_file(&path).is_ok() {
                report.orphans_deleted += 1;
            }
        }
        // Top-level legacy files have no owners any more.
        if let Ok(entries) = std::fs::read_dir(&self.legacy_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && !live.contains(&path) && std::fs::remove_file(&path).is_ok() {
                    report.orphans_deleted += 1;
                }
            }
        }

        let usage = self.db.media_storage_usage()?;
        report.bytes_used = usage.originals_bytes.saturating_add(usage.previews_bytes);
        report.files_remaining = self
            .blobs
            .usage_blocking()
            .map(|u| u.files as usize)
            .unwrap_or(0);
        let (relay, delivered, deleted) = self.db.relay_status_counts()?;
        info!(
            "[blob] GC sweep mode={} expired={} evicted={} migrated={} orphans={} files={} used={} | blobs relay={} delivered={} deleted={}",
            policy.mode.as_str(),
            report.expired_deleted,
            report.evicted,
            report.migrated,
            report.orphans_deleted,
            report.files_remaining,
            messeger_shared::format_bytes(report.bytes_used),
            relay,
            delivered,
            deleted
        );
        Ok(report)
    }

    /// Move files left in the pre-2D `tmp_relay/` layout into `blobs/`.
    fn migrate_legacy_blobs(&self) -> usize {
        let Ok(rows) = self.db.all_live_media_paths_with_id() else {
            return 0;
        };
        let root = self.blobs.root();
        let mut moved = 0;
        for (media_id, path) in rows {
            if path.is_empty() {
                continue;
            }
            let source = PathBuf::from(&path);
            if source.parent() == Some(root) {
                continue;
            }
            if !source.is_file() {
                continue;
            }
            let Ok(destination) = self.blobs.path_for(&media_id) else {
                continue;
            };
            let part = destination.with_extension("part");
            match std::fs::copy(&source, &part).and_then(|size| {
                std::fs::File::options()
                    .write(true)
                    .open(&part)?
                    .sync_all()?;
                std::fs::rename(&part, &destination)?;
                Ok(size)
            }) {
                Ok(size) => {
                    if self
                        .db
                        .set_media_path(&media_id, destination.to_string_lossy().as_ref())
                        .is_ok()
                    {
                        let _ = std::fs::remove_file(&source);
                        moved += 1;
                        info!(
                            "[blob] migrated media={} size={} into permanent store",
                            media_id,
                            messeger_shared::format_bytes(size)
                        );
                    }
                }
                Err(e) => warn!("[blob] migrate media={media_id} failed: {e}"),
            }
        }
        moved
    }

    fn read_bytes(&self, media_id: &str, path: &str) -> DbResult<Vec<u8>> {
        match self.blobs.read_blocking(media_id, None) {
            Ok(read) => Ok(read.bytes),
            Err(BlobError::NotFound) => {
                let path = Path::new(path);
                std::fs::read(path).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        let _ = self.db.mark_media_deleted_reason(media_id, "missing");
                        DbError::Gone(format!("media {media_id} expired"))
                    } else {
                        DbError::Invalid(format!("read {path:?}: {e}"))
                    }
                })
            }
            Err(e) => Err(DbError::Invalid(e.to_string())),
        }
    }

    fn read_range(
        &self,
        media_id: &str,
        path: &str,
        range: Option<ByteRange>,
    ) -> DbResult<crate::blob_store::BlobRead> {
        match self.blobs.read_blocking(media_id, range) {
            Ok(read) => Ok(read),
            Err(BlobError::NotFound) => {
                // Legacy layout: read the file the row still points at.
                match read_legacy(Path::new(path), range) {
                    Ok(read) => Ok(read),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        // The row says the blob is live but neither the store nor
                        // the legacy path has it (a manual wipe, a lost volume).
                        // Mark it gone so clients get a real “deleted” answer.
                        let _ = self.db.mark_media_deleted_reason(media_id, "missing");
                        Err(DbError::Gone(format!("media {media_id} expired")))
                    }
                    Err(e) => Err(DbError::Invalid(format!("read {path}: {e}"))),
                }
            }
            Err(e) => Err(DbError::Invalid(e.to_string())),
        }
    }

    /// Unlink one blob from both the permanent store and the legacy layout.
    fn unlink(&self, media_id: &str, path: &str) -> bool {
        let mut removed = false;
        match self.blobs.delete_blocking(media_id) {
            Ok(true) => removed = true,
            Ok(false) => {}
            Err(e) => warn!("[blob] cannot unlink media={media_id}: {e}"),
        }
        let legacy = Path::new(path);
        if legacy.is_file() && self.blobs.path_for(media_id).ok().as_deref() != Some(legacy) {
            match std::fs::remove_file(legacy) {
                Ok(()) => removed = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!("[blob] cannot unlink legacy media={media_id}: {e}"),
            }
        }
        removed
    }
}

fn map_blob_error(error: BlobError) -> DbError {
    match error {
        BlobError::NotFound => DbError::NotFound("blob not found".into()),
        other => DbError::Invalid(other.to_string()),
    }
}

/// Convenience for tests: how many `.blob` files currently sit in the store.
pub fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .filter(|e| {
                    e.path().is_file()
                        && e.path().extension().and_then(|x| x.to_str()) == Some("blob")
                })
                .count()
        })
        .unwrap_or(0)
}

fn read_legacy(
    path: &Path,
    range: Option<ByteRange>,
) -> Result<crate::blob_store::BlobRead, std::io::Error> {
    use std::io::{Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let total = file.metadata()?.len();
    let (bytes, start, end, satisfiable) = match range {
        None => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            (bytes, 0, total.saturating_sub(1), total > 0)
        }
        Some(ByteRange::FromTo(start, end)) => {
            let start = start.min(total);
            let end = end
                .map(|end| end.min(total.saturating_sub(1)))
                .unwrap_or_else(|| total.saturating_sub(1));
            if total == 0 || start > end {
                (Vec::new(), start, end, false)
            } else {
                file.seek(SeekFrom::Start(start))?;
                let mut bytes = vec![0u8; (end - start + 1) as usize];
                file.read_exact(&mut bytes)?;
                (bytes, start, end, true)
            }
        }
        Some(ByteRange::Suffix(n)) => {
            let start = total.saturating_sub(n);
            let end = total.saturating_sub(1);
            if total == 0 || n == 0 {
                (Vec::new(), start, end, false)
            } else {
                file.seek(SeekFrom::Start(start))?;
                let mut bytes = vec![0u8; (end - start + 1) as usize];
                file.read_exact(&mut bytes)?;
                (bytes, start, end, true)
            }
        }
    };
    Ok(crate::blob_store::BlobRead {
        bytes,
        total,
        start,
        end,
        satisfiable,
    })
}

fn hash_file(path: &Path) -> DbResult<(String, i64, String)> {
    let mut file =
        std::fs::File::open(path).map_err(|e| DbError::Invalid(format!("open {path:?}: {e}")))?;
    let mut hasher = Sha256::new();
    let mut b3 = blake3::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total: i64 = 0;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| DbError::Invalid(format!("read {path:?}: {e}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        b3.update(&buf[..read]);
        total += read as i64;
    }
    Ok((
        hex::encode(hasher.finalize()),
        total,
        b3.finalize().to_hex().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn fixture(
        ttl_days: i64,
    ) -> (
        tempfile::TempDir,
        Arc<Db>,
        RelayStore,
        String,
        String,
        String,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(dir.path().join("server.db")).unwrap());
        let relay = RelayStore::new(
            db.clone(),
            dir.path(),
            RetentionPolicy {
                mode: RetentionMode::TtlDays,
                max_disk_gb: 1,
                ttl_days,
            },
        )
        .unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db.get_or_create_user("bob").unwrap();
        let chat = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        (dir, db, relay, alice.id, bob.id, chat)
    }

    fn upload(relay: &RelayStore, sender: &str, chat: &str, bytes: &[u8]) -> AcceptResult {
        relay
            .accept(AcceptMedia {
                message_id: uuid::Uuid::new_v4().to_string(),
                chat_id: chat.to_string(),
                sender_id: sender.to_string(),
                sender_device_id: format!("legacy:{sender}"),
                kind: MediaKind::Photo,
                mime: "image/jpeg".into(),
                width: Some(640),
                height: Some(480),
                duration_ms: None,
                bytes: bytes.to_vec(),
                blake3: None,
                e2e_envelope: Some(crate::db::test_envelope(chat, sender, "photo")),
                reply_to_message_id: None,
                thread_root_id: None,
                preview_media_id: None,
            })
            .unwrap()
    }

    #[test]
    fn wave2c_deleted_remote_blob() {
        let (_dir, db, relay, alice, bob, chat) = fixture(90);
        let uploaded = upload(&relay, &alice, &chat, b"original");
        let mut media = uploaded.media;
        media.media_id = uuid::Uuid::new_v4().to_string();
        db.insert_remote_media_blob(
            &media,
            &uploaded.message.id,
            &chat,
            &alice,
            "peer",
            "origin",
            None,
            1,
        )
        .unwrap();
        db.delete_message_for_all(&uploaded.message.id).unwrap();
        let id = &media.media_id;
        let late = _dir.path().join("late");
        std::fs::write(&late, b"late").unwrap();
        assert!(relay
            .cache_remote_blob(id, &late, &[("device".into(), bob)])
            .is_err());
        assert!(!relay.blob_path(id).exists());
        assert_ne!(db.media_location(id).unwrap().unwrap().1, "relay");
        assert!(relay.pending_for_device("device").unwrap().is_empty());
    }

    fn plain_media(chat: &str, alice: &str) -> AcceptMedia {
        AcceptMedia {
            message_id: "plain".into(),
            chat_id: chat.into(),
            sender_id: alice.into(),
            sender_device_id: format!("legacy:{alice}"),
            kind: MediaKind::Photo,
            mime: "image/jpeg".into(),
            width: None,
            height: None,
            duration_ms: None,
            bytes: vec![1],
            blake3: None,
            e2e_envelope: None,
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        }
    }

    #[test]
    fn wave2b_plaintext_media_rejected() {
        let (_dir, db, relay, alice, _, chat) = fixture(90);
        for owner in [None, Some("peer")] {
            db.set_chat_owner_node(&chat, owner).unwrap();
            assert!(db.require_media_e2e(&chat, None).is_err());
            let result = relay.accept(plain_media(&chat, &alice));
            assert!(matches!(result, Err(DbError::Invalid(_))));
        }
        assert!(db.message_by_id("plain").unwrap().is_none());
        assert!(db.all_live_media_paths().unwrap().is_empty());
        assert!(relay.blobs.live_files().is_empty());
    }

    #[test]
    fn invalid_e2e_envelope_is_rejected_without_storing_blob() {
        let (_dir, db, relay, alice, _, chat) = fixture(90);
        let mut env: messeger_shared::E2eEnvelope =
            serde_json::from_str(&crate::db::test_envelope(&chat, &alice, "photo")).unwrap();
        env.wrapped_keys.clear();
        for raw in ["not json".into(), serde_json::to_string(&env).unwrap()] {
            assert!(db.require_media_e2e(&chat, Some(&raw)).is_err());
            let result = relay.accept(AcceptMedia {
                e2e_envelope: Some(raw),
                ..plain_media(&chat, &alice)
            });
            assert!(matches!(result, Err(DbError::Invalid(_))));
        }
        assert!(db.message_by_id("plain").unwrap().is_none());
        assert!(relay.blobs.live_files().is_empty());
    }

    #[test]
    fn official_channel_keeps_plaintext_media_compatibility() {
        let (_dir, db, relay, alice, _, _) = fixture(90);
        let chat = db.ensure_official_channel().unwrap();
        let encrypted = relay.accept(AcceptMedia {
            e2e_envelope: Some(crate::db::test_envelope(&chat, &alice, "photo")),
            ..plain_media(&chat, &alice)
        });
        assert!(matches!(encrypted, Err(DbError::Invalid(_))));
        let accepted = relay.accept(plain_media(&chat, &alice)).unwrap();
        assert!(accepted.message.e2e.is_none());
        assert_eq!(accepted.media.mime, "image/jpeg");
    }

    #[test]
    fn wave2b_gc_waits_for_publication() {
        let (_dir, db, relay, alice, _, chat) = fixture(90);
        let guard = relay.publication.read().unwrap();
        let path = relay.blob_path("active");
        let part = path.with_extension("part");
        std::fs::write(&part, b"active").unwrap();
        let gc = relay.clone();
        let (done, result) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || done.send(gc.gc().unwrap()).unwrap());
        assert!(matches!(
            result.recv_timeout(std::time::Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        std::fs::rename(part, &path).unwrap();
        let media = MediaInfo {
            media_id: "active".into(),
            kind: MediaKind::Photo,
            mime: "image/jpeg".into(),
            size_bytes: 6,
            sha256: String::new(),
            width: None,
            height: None,
            duration_ms: None,
        };
        db.insert_media_blob(
            &media,
            "m",
            &chat,
            &alice,
            path.to_str().unwrap(),
            now_ms(),
            0,
            false,
        )
        .unwrap();
        drop(guard);
        worker.join().unwrap();
        assert_eq!(result.recv().unwrap().orphans_deleted, 0);
        assert_eq!(std::fs::read(path).unwrap(), b"active");
    }

    #[test]
    fn wave2b_migration_keeps_source_on_error() {
        let (_dir, db, relay, alice, _, chat) = fixture(90);
        let id = upload(&relay, &alice, &chat, b"old").media.media_id;
        let source = relay.legacy_dir.join("old");
        std::fs::rename(relay.blob_path(&id), &source).unwrap();
        db.set_media_path(&id, source.to_str().unwrap()).unwrap();
        db.conn()
            .execute_batch(
                "CREATE TRIGGER fail_path BEFORE UPDATE OF tmp_path ON media_blobs
             BEGIN SELECT RAISE(ABORT, 'busy'); END;",
            )
            .unwrap();
        assert_eq!(relay.gc().unwrap().migrated, 0);
        assert_eq!(std::fs::read(&source).unwrap(), b"old");
        db.conn().execute_batch("DROP TRIGGER fail_path").unwrap();
        assert_eq!(relay.gc().unwrap().migrated, 1);
        assert!(!source.exists());
        assert_eq!(std::fs::read(relay.blob_path(&id)).unwrap(), b"old");
    }

    #[test]
    fn upload_is_persistent_after_delivery() {
        let (dir, _db, relay, alice, bob, chat) = fixture(90);
        let res = upload(&relay, &alice, &chat, b"fake-jpeg-bytes");

        let path = relay.blob_path(&res.media.media_id);
        assert!(path.exists(), "blob must be in the permanent store");
        assert_eq!(count_files(relay.blob_dir()), 1);
        assert_eq!(res.recipients, vec![(format!("legacy:{bob}"), bob.clone())]);

        let outcome = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        assert!(!outcome.deleted, "delivery no longer deletes the blob");
        assert_eq!(outcome.remaining, 0);
        assert!(path.exists(), "blob survives the last ack");
        assert_eq!(count_files(relay.blob_dir()), 1);
        let _ = dir;
    }

    #[test]
    fn group_chat_waits_for_every_recipient() {
        let (_dir, db, relay, alice, bob, chat) = fixture(90);
        let carol = db.get_or_create_user("carol").unwrap();
        db.add_chat_member(&chat, &carol.id).unwrap();

        let res = upload(&relay, &alice, &chat, b"0123456789");
        assert_eq!(res.recipients.len(), 2);

        let first = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        assert_eq!(first.remaining, 1);
        let second = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{}", carol.id))
            .unwrap();
        assert_eq!(second.remaining, 0);
        assert!(relay.blob_path(&res.media.media_id).exists());
    }

    #[test]
    fn ttl_gc_deletes_only_expired_blobs() {
        let (_dir, db, relay, alice, _bob, chat) = fixture(0);
        let res = upload(&relay, &alice, &chat, b"expired-bytes");
        let path = relay.blob_path(&res.media.media_id);
        assert!(path.exists());

        std::thread::sleep(std::time::Duration::from_millis(5));
        let report = relay.gc().unwrap();
        assert_eq!(report.expired_deleted, 1);
        assert_eq!(report.files_remaining, 0);
        assert!(!path.exists());
        let (_, status, _) = db.media_location(&res.media.media_id).unwrap().unwrap();
        assert_eq!(status, "deleted");
    }

    #[test]
    fn forever_keeps_old_blobs() {
        let (_dir, db, relay, alice, _bob, chat) = fixture(0);
        db.set_node_setting("media_retention_mode", "forever", 0)
            .unwrap();
        let res = upload(&relay, &alice, &chat, b"keep-forever");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let report = relay.gc().unwrap();
        assert_eq!(report.expired_deleted, 0);
        assert!(relay.blob_path(&res.media.media_id).exists());
    }

    #[test]
    fn quota_evicts_heavy_originals_before_fresh_and_previews() {
        let (_dir, db, relay, alice, _bob, chat) = fixture(90);
        db.set_node_setting("media_retention_mode", "max_disk_gb", 0)
            .unwrap();
        db.set_node_setting("media_max_disk_gb", "1", 0).unwrap();
        let now = now_ms();

        // Two 600 MiB originals (old heavy + fresh) and one 100 MiB preview.
        for (id, size, created, preview) in [
            ("old-heavy", 600 * 1024 * 1024i64, now - 10_000, false),
            ("fresh-heavy", 600 * 1024 * 1024, now, false),
            ("preview", 100 * 1024 * 1024, now - 20_000, true),
        ] {
            let media = MediaInfo {
                media_id: id.to_string(),
                kind: MediaKind::File,
                mime: "application/octet-stream".into(),
                size_bytes: size,
                sha256: "0".repeat(64),
                width: None,
                height: None,
                duration_ms: None,
            };
            db.insert_media_blob(
                &media,
                if preview { "" } else { "m" },
                &chat,
                &alice,
                relay.blob_path(id).to_string_lossy().as_ref(),
                created,
                0,
                preview,
            )
            .unwrap();
        }
        let report = relay.gc().unwrap();
        assert_eq!(report.evicted, 1, "only the oldest heavy original goes");
        assert_eq!(
            db.media_location("old-heavy").unwrap().unwrap().1,
            "deleted"
        );
        assert_eq!(
            db.media_location("fresh-heavy").unwrap().unwrap().1,
            "relay"
        );
        assert_eq!(db.media_location("preview").unwrap().unwrap().1, "relay");
    }

    #[test]
    fn gc_removes_orphan_files_but_keeps_live_blobs() {
        let (_dir, _db, relay, alice, _bob, chat) = fixture(90);
        let live = upload(&relay, &alice, &chat, b"live");
        let orphan = relay.blob_dir().join("stray.part");
        std::fs::write(&orphan, b"junk").unwrap();

        let report = relay.gc().unwrap();
        assert_eq!(report.orphans_deleted, 1);
        assert!(!orphan.exists());
        assert!(relay.blob_path(&live.media.media_id).exists());
        assert_eq!(report.files_remaining, 1);
    }

    #[test]
    fn pending_media_lists_only_undelivered_blobs() {
        let (_dir, _db, relay, alice, bob, chat) = fixture(90);
        let a = upload(&relay, &alice, &chat, b"a");
        let b = upload(&relay, &alice, &chat, b"b");

        let pending = relay.pending_for_device(&format!("legacy:{bob}")).unwrap();
        assert_eq!(pending.len(), 2);

        relay
            .mark_delivered(&a.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        let pending = relay.pending_for_device(&format!("legacy:{bob}")).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].media.media_id, b.media.media_id);
    }

    #[test]
    fn non_member_cannot_read_blob() {
        let (_dir, db, relay, alice, _bob, chat) = fixture(90);
        let res = upload(&relay, &alice, &chat, b"secret");
        let mallory = db.get_or_create_user("mallory").unwrap();
        assert!(relay.read_blob(&res.media.media_id, &mallory.id).is_err());
        assert!(relay.read_blob(&res.media.media_id, &alice).is_ok());
    }

    #[test]
    fn upload_rejected_for_foreign_chat() {
        let (_dir, db, relay, _alice, _bob, _chat) = fixture(90);
        let mallory = db.get_or_create_user("mallory").unwrap();
        let err = relay.accept(AcceptMedia {
            message_id: "x".into(),
            chat_id: "no-such-chat".into(),
            sender_id: mallory.id,
            sender_device_id: "legacy:mallory".into(),
            kind: MediaKind::File,
            mime: "application/octet-stream".into(),
            width: None,
            height: None,
            duration_ms: None,
            bytes: b"x".to_vec(),
            blake3: None,
            e2e_envelope: None,
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        });
        assert!(err.is_err());
    }

    #[test]
    fn preview_is_linked_and_deleted_with_the_message() {
        let (_dir, db, relay, alice, _bob, chat) = fixture(90);
        let preview = relay
            .accept_preview(AcceptPreview {
                chat_id: chat.clone(),
                sender_id: alice.clone(),
                kind: MediaKind::Photo,
                bytes: b"tiny-preview".to_vec(),
                sha256: "0".repeat(64),
            })
            .unwrap();
        let mut req = AcceptMedia {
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
            e2e_envelope: Some(crate::db::test_envelope(&chat, &alice, "original")),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: Some(preview.media_id.clone()),
        };
        req.preview_media_id = Some(preview.media_id.clone());
        let res = relay.accept(req).unwrap();
        let ids = db.media_ids_for_message("with-preview").unwrap();
        assert!(ids.contains(&preview.media_id));
        assert!(relay.blob_path(&preview.media_id).exists());

        let removed = relay.delete_blobs_for_message("with-preview").unwrap();
        assert_eq!(removed, 2);
        assert!(!relay.blob_path(&res.media.media_id).exists());
        assert!(!relay.blob_path(&preview.media_id).exists());
    }
}
