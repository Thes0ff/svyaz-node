//! Temporary relay buffer (Zero-Server Media Storage).
//!
//! Flow: `UPLOADED` (blob lands in `tmp_relay/`) -> `DELIVERED` (every recipient
//! confirmed it stored the file locally) -> `DELETED FROM SERVER` (file unlinked
//! immediately). A background GC reaps unclaimed blobs after the TTL.

use crate::db::{Db, DbError, DbResult};
use messeger_shared::{
    now_ms, E2eEnvelope, MediaInfo, MediaKind, MessageDto, MessageKind, PendingMediaItem,
};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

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
    /// Unfinished resumable-upload sessions dropped after 24 h.
    pub expired_uploads: usize,
    pub orphans_deleted: usize,
    pub files_remaining: usize,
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

/// A single HTTP byte range (`bytes=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// `bytes=start-end` / `bytes=start-`.
    FromTo(u64, Option<u64>),
    /// `bytes=-suffix` (the last N bytes).
    Suffix(u64),
}

#[derive(Clone)]
pub struct RelayStore {
    db: Arc<Db>,
    tmp_dir: PathBuf,
    ttl_secs: i64,
}

impl RelayStore {
    pub fn new(db: Arc<Db>, tmp_dir: impl AsRef<Path>, ttl_secs: i64) -> DbResult<Self> {
        let tmp_dir = tmp_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&tmp_dir)
            .map_err(|e| DbError::Invalid(format!("create relay dir {tmp_dir:?}: {e}")))?;
        Ok(Self {
            db,
            tmp_dir,
            ttl_secs,
        })
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp_dir
    }

    pub fn blob_path(&self, media_id: &str) -> PathBuf {
        // media_id is a server-generated UUID, but sanitise anyway.
        let safe: String = media_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.tmp_dir.join(format!("{safe}.blob"))
    }

    /// Root of all in-progress resumable uploads (`tmp_relay/uploads`).
    pub fn uploads_dir(&self) -> PathBuf {
        self.tmp_dir.join("uploads")
    }

    fn upload_dir(&self, upload_id: &str) -> PathBuf {
        let safe: String = upload_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.uploads_dir().join(safe)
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
    /// `source`: the file is renamed into the relay and hashed while streaming,
    /// so a 200 MiB blob never has to sit in RAM.
    pub fn accept_path(&self, req: AcceptMedia, source: PathBuf) -> DbResult<AcceptResult> {
        self.accept_inner(req, Some(source))
    }

    fn accept_inner(&self, req: AcceptMedia, source: Option<PathBuf>) -> DbResult<AcceptResult> {
        if !self.db.is_member(&req.chat_id, &req.sender_id)? {
            return Err(DbError::NotFound(format!("chat {}", req.chat_id)));
        }
        let created_at = now_ms();
        let expires_at = created_at + self.ttl_secs * 1000;
        let media_id = uuid::Uuid::new_v4().to_string();
        let path = self.blob_path(&media_id);

        let (sha256, size_bytes, computed_blake3) = match source {
            Some(src) => {
                let (sha, size, b3) = hash_file(&src)?;
                move_into_place(&src, &path)?;
                (sha, size, b3)
            }
            None => {
                let sha256 = hex::encode(Sha256::digest(&req.bytes));
                let size_bytes = req.bytes.len() as i64;
                // Atomic-ish write: never expose a half-written blob to a downloader.
                let part = path.with_extension("part");
                {
                    let mut f = std::fs::File::create(&part)
                        .map_err(|e| DbError::Invalid(format!("create {part:?}: {e}")))?;
                    f.write_all(&req.bytes)
                        .map_err(|e| DbError::Invalid(format!("write {part:?}: {e}")))?;
                    f.sync_all().ok();
                }
                std::fs::rename(&part, &path)
                    .map_err(|e| DbError::Invalid(format!("rename {part:?}: {e}")))?;
                let b3 = blake3::hash(&req.bytes).to_hex().to_string();
                (sha256, size_bytes, b3)
            }
        };
        if let Some(expected) = req.blake3.as_deref() {
            if !expected.eq_ignore_ascii_case(&computed_blake3) {
                return Err(DbError::Invalid("blake3 загрузки не совпадает".into()));
            }
        }

        let media = MediaInfo {
            media_id: media_id.clone(),
            kind: req.kind,
            mime: req.mime,
            size_bytes,
            sha256,
            width: req.width,
            height: req.height,
            duration_ms: req.duration_ms,
        };

        self.db.insert_media_blob(
            &media,
            &req.message_id,
            &req.chat_id,
            &req.sender_id,
            path.to_string_lossy().as_ref(),
            created_at,
            expires_at,
        )?;
        if let Some(hash) = req.blake3.as_deref() {
            self.db.set_media_blake3(&media_id, hash)?;
        }
        self.db.set_media_blake3(&media_id, &computed_blake3)?;
        let seq = self.db.insert_thread_message(
            &req.message_id,
            &req.chat_id,
            &req.sender_id,
            MessageKind::Media,
            None,
            Some(&media_id),
            req.e2e_envelope.as_deref(),
            created_at,
            req.reply_to_message_id.as_deref(),
            req.thread_root_id.as_deref(),
        )?;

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
            "[relay] UPLOADED media={} kind={} size={} mime={} encrypted={} from={} to=[{}] ttl={}h",
            media_id,
            req.kind,
            size_bytes,
            media.mime,
            req.e2e_envelope.is_some(),
            from,
            to,
            self.ttl_secs / 3600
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
            e2e: req
                .e2e_envelope
                .as_deref()
                .and_then(|s| serde_json::from_str::<E2eEnvelope>(s).ok()),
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

    /// Read a full blob for a peer node. Only allowed when the blob belongs to a
    /// federated direct chat with exactly that node — a peer can never probe
    /// blobs of local or other peers' chats. Returns `(bytes, BLAKE3 hex)`.
    pub fn read_blob_for_node(&self, media_id: &str, node_id: &str) -> DbResult<(Vec<u8>, String)> {
        let (path, status, chat_id) = self
            .db
            .media_location(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        if status == "deleted" || status == "remote" {
            return Err(DbError::NotFound(format!("media {media_id} expired")));
        }
        match self.db.chat_remote_node(&chat_id)? {
            Some(owner) if owner == node_id => {}
            _ => return Err(DbError::NotFound(format!("media {media_id}"))),
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DbError::NotFound(format!("media {media_id} expired"))
            } else {
                DbError::Invalid(format!("read {path:?}: {e}"))
            }
        })?;
        let hash = blake3::hash(&bytes).to_hex().to_string();
        Ok((bytes, hash))
    }

    /// Store a blob fetched from a peer into the local relay and arm the acks of
    /// every local device that still needs it. Returns the computed BLAKE3 root.
    pub fn cache_remote_blob(
        &self,
        media_id: &str,
        bytes: &[u8],
        recipients: &[(String, String)],
    ) -> DbResult<String> {
        let path = self.blob_path(media_id);
        let part = path.with_extension("part");
        std::fs::write(&part, bytes)
            .map_err(|e| DbError::Invalid(format!("write {part:?}: {e}")))?;
        std::fs::rename(&part, &path)
            .map_err(|e| DbError::Invalid(format!("rename {path:?}: {e}")))?;
        let now = now_ms();
        let expires_at = now + self.ttl_secs * 1000;
        self.db
            .mark_remote_media_cached(media_id, path.to_string_lossy().as_ref(), expires_at)?;
        for (device_id, user_id) in recipients {
            self.db.add_media_recipient(media_id, device_id, user_id)?;
        }
        Ok(blake3::hash(bytes).to_hex().to_string())
    }

    /// A peer node confirmed it stored the blob: treat `node:<id>` as one
    /// recipient and let the normal last-ack unlink run.
    pub fn ack_node(&self, media_id: &str, node_id: &str) -> DbResult<DeliveryOutcome> {
        self.mark_delivered(media_id, &format!("node:{node_id}"))
    }

    /// Confirm local storage by one device. When the last device acks, the file
    /// is unlinked immediately.
    pub fn mark_delivered(&self, media_id: &str, device_id: &str) -> DbResult<DeliveryOutcome> {
        let (path, status, _chat) = self
            .db
            .media_location(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;

        let pending = self.db.acknowledge_delivery(media_id, device_id)?;
        info!(
            "[relay] DELIVERED media={} by_device={} pending={}",
            media_id, device_id, pending
        );

        if pending > 0 {
            return Ok(DeliveryOutcome {
                remaining: pending,
                deleted: false,
            });
        }

        if status == "deleted" {
            // Idempotent re-ack after the file is already gone.
            return Ok(DeliveryOutcome {
                remaining: 0,
                deleted: true,
            });
        }

        let freed = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        match std::fs::remove_file(&path) {
            Ok(()) => {
                info!(
                    "[relay] DELETED FROM SERVER media={} (all recipients confirmed, {} freed)",
                    media_id,
                    messeger_shared::format_bytes(freed)
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                info!(
                    "[relay] DELETED FROM SERVER media={} (all recipients confirmed)",
                    media_id
                );
            }
            Err(e) => {
                warn!(
                    "[relay] could not unlink media={} path={}: {}",
                    media_id, path, e
                );
            }
        }
        self.db.mark_media_deleted(media_id)?;
        Ok(DeliveryOutcome {
            remaining: 0,
            deleted: true,
        })
    }

    /// Delete-for-everyone cleanup: unlink every relay blob of a message and mark
    /// the rows deleted. Returns how many files were removed.
    pub fn delete_blobs_for_message(&self, message_id: &str) -> DbResult<usize> {
        let ids = self.db.media_ids_for_message(message_id)?;
        let mut removed = 0;
        for media_id in ids {
            if let Some((path, status, _)) = self.db.media_location(&media_id)? {
                if status != "deleted" {
                    match std::fs::remove_file(&path) {
                        Ok(()) => removed += 1,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => warn!(
                            "[relay] cannot unlink media={} path={}: {}",
                            media_id, path, e
                        ),
                    }
                    self.db.mark_media_deleted(&media_id)?;
                }
            }
        }
        if removed > 0 {
            info!(
                "[relay] DELETED message={} blobs={} (delete for everyone)",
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
            return Err(DbError::NotFound(format!("media {media_id} expired")));
        }
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(DbError::NotFound(format!("media {media_id} expired")));
            }
            Err(e) => return Err(DbError::Invalid(format!("read {path}: {e}"))),
        };
        let total = file
            .metadata()
            .map_err(|e| DbError::Invalid(format!("stat {path}: {e}")))?
            .len();
        let bytes = match range {
            None => {
                let mut bytes = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
                file.read_to_end(&mut bytes)
                    .map_err(|e| DbError::Invalid(format!("read {path}: {e}")))?;
                bytes
            }
            Some(ByteRange::FromTo(start, end)) => {
                let start = start.min(total);
                let end = end
                    .map(|end| end.min(total.saturating_sub(1)))
                    .unwrap_or_else(|| total.saturating_sub(1));
                if total == 0 || start > end {
                    Vec::new()
                } else {
                    read_range(&mut file, &path, start, end)?
                }
            }
            Some(ByteRange::Suffix(n)) => {
                let start = total.saturating_sub(n);
                let end = total.saturating_sub(1);
                if total == 0 || n == 0 {
                    Vec::new()
                } else {
                    read_range(&mut file, &path, start, end)?
                }
            }
        };
        let (start, end, satisfiable) = match range {
            None => (0, total.saturating_sub(1), total > 0),
            Some(ByteRange::FromTo(start, end)) => {
                let start = start.min(total);
                let end = end
                    .map(|end| end.min(total.saturating_sub(1)))
                    .unwrap_or_else(|| total.saturating_sub(1));
                (start, end, total > 0 && start <= end)
            }
            Some(ByteRange::Suffix(n)) => (
                total.saturating_sub(n),
                total.saturating_sub(1),
                total > 0 && n > 0,
            ),
        };
        let info = self
            .db
            .media_info(media_id)?
            .ok_or_else(|| DbError::NotFound(format!("media {media_id}")))?;
        let blake3 = self.db.media_blake3(media_id)?;
        Ok(BlobRange {
            bytes,
            info,
            blake3,
            total,
            start,
            end,
            satisfiable,
        })
    }

    /// Concatenate all uploaded chunks into one file, verifying the declared
    /// size/hashes while streaming. The staging directory is left in place; the
    /// caller renames the assembled file into the relay before cleanup.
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

    /// A session/device was revoked: drop its pending acks and unlink every blob
    /// that no longer has a pending recipient. Returns how many files were freed.
    pub fn revoke_device(&self, device_id: &str) -> DbResult<usize> {
        if device_id.trim().is_empty() {
            return Ok(0);
        }
        let released = self.db.drop_device_pending(device_id)?;
        let mut freed = 0;
        for (media_id, path) in released {
            match std::fs::remove_file(&path) {
                Ok(()) => freed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!(
                    "[relay] cannot unlink media={} path={}: {}",
                    media_id, path, e
                ),
            }
            self.db.mark_media_deleted(&media_id)?;
            info!(
                "[relay] DELETED FROM SERVER media={} (revoked device was the last recipient)",
                media_id
            );
        }
        Ok(freed)
    }

    /// TTL sweep + orphan cleanup. Safe to call on a timer.
    pub fn gc(&self) -> DbResult<GcReport> {
        let now = now_ms();
        let mut report = GcReport::default();

        for upload_id in self.db.expired_media_uploads(now)? {
            let dir = self.upload_dir(&upload_id);
            if std::fs::remove_dir_all(&dir).is_ok() {
                report.expired_uploads += 1;
            }
            self.db.delete_media_upload(&upload_id)?;
            info!("[relay] GC unfinished upload={upload_id} (24h ttl)");
        }
        self.gc_upload_dirs();

        for (media_id, path) in self.db.expired_media(now)? {
            if std::fs::remove_file(&path).is_ok() {
                report.expired_deleted += 1;
                info!("[relay] GC expired media={} (ttl reached)", media_id);
            }
            self.db.mark_media_deleted(&media_id)?;
        }

        // Remove stray files (e.g. crashed upload left a .part behind).
        let live: std::collections::HashSet<PathBuf> = self
            .db
            .all_live_relay_paths()?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        if let Ok(entries) = std::fs::read_dir(&self.tmp_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && !live.contains(&path) && std::fs::remove_file(&path).is_ok() {
                    report.orphans_deleted += 1;
                }
            }
        }

        report.files_remaining = std::fs::read_dir(&self.tmp_dir)
            .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
            .unwrap_or(0);
        let (relay, delivered, deleted) = self.db.relay_status_counts()?;
        info!(
            "[relay] GC sweep expired={} orphans={} files_in_relay={} | blobs relay={} delivered={} deleted={}",
            report.expired_deleted, report.orphans_deleted, report.files_remaining, relay, delivered, deleted
        );
        Ok(report)
    }
}

/// Convenience for tests: how many files currently sit in the relay dir.
pub fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0)
}

fn read_range(file: &mut std::fs::File, path: &str, start: u64, end: u64) -> DbResult<Vec<u8>> {
    file.seek(SeekFrom::Start(start))
        .map_err(|e| DbError::Invalid(format!("seek {path}: {e}")))?;
    let mut bytes = vec![0u8; (end - start + 1) as usize];
    file.read_exact(&mut bytes)
        .map_err(|e| DbError::Invalid(format!("read range {path}: {e}")))?;
    Ok(bytes)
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

fn move_into_place(source: &Path, destination: &Path) -> DbResult<()> {
    if std::fs::rename(source, destination).is_ok() {
        return Ok(());
    }
    std::fs::copy(source, destination)
        .map_err(|e| DbError::Invalid(format!("copy {source:?} -> {destination:?}: {e}")))?;
    let _ = std::fs::remove_file(source);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use messeger_shared::RELAY_TTL_SECS;

    fn fixture(
        ttl: i64,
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
        let relay = RelayStore::new(db.clone(), dir.path().join("tmp_relay"), ttl).unwrap();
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
                e2e_envelope: None,
                reply_to_message_id: None,
                thread_root_id: None,
            })
            .unwrap()
    }

    #[test]
    fn full_cycle_uploaded_delivered_deleted() {
        let (dir, db, relay, alice, bob, chat) = fixture(RELAY_TTL_SECS);
        let res = upload(&relay, &alice, &chat, b"fake-jpeg-bytes");

        let path = relay.blob_path(&res.media.media_id);
        assert!(path.exists(), "blob must be in tmp_relay after UPLOADED");
        assert_eq!(count_files(&dir.path().join("tmp_relay")), 1);
        assert_eq!(res.recipients, vec![(format!("legacy:{bob}"), bob.clone())]);
        assert_eq!(res.media.size_bytes, 15);
        assert_eq!(res.media.sha256.len(), 64);

        let outcome = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        assert!(outcome.deleted);
        assert_eq!(outcome.remaining, 0);
        assert!(!path.exists(), "blob must be gone after last DELIVERED");
        assert_eq!(
            count_files(&dir.path().join("tmp_relay")),
            0,
            "tmp_relay must be empty"
        );

        let (_, status, _) = db.media_location(&res.media.media_id).unwrap().unwrap();
        assert_eq!(status, "deleted");

        // Idempotent second ack.
        let again = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        assert!(again.deleted);
    }

    #[test]
    fn group_chat_waits_for_every_recipient() {
        let (dir, db, relay, alice, bob, chat) = fixture(RELAY_TTL_SECS);
        let carol = db.get_or_create_user("carol").unwrap();
        db.add_chat_member(&chat, &carol.id).unwrap();

        let res = upload(&relay, &alice, &chat, b"0123456789");
        let path = relay.blob_path(&res.media.media_id);
        assert_eq!(res.recipients.len(), 2);

        let first = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{bob}"))
            .unwrap();
        assert!(!first.deleted);
        assert_eq!(first.remaining, 1);
        assert!(path.exists(), "file stays while one recipient is pending");

        let second = relay
            .mark_delivered(&res.media.media_id, &format!("legacy:{}", carol.id))
            .unwrap();
        assert!(second.deleted);
        assert!(!path.exists());
        assert_eq!(count_files(&dir.path().join("tmp_relay")), 0);
    }

    #[test]
    fn gc_deletes_expired_blobs() {
        let (dir, db, relay, alice, _bob, chat) = fixture(0); // TTL = 0 seconds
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
        assert_eq!(count_files(&dir.path().join("tmp_relay")), 0);
    }

    #[test]
    fn gc_removes_orphan_files_but_keeps_live_blobs() {
        let (dir, _db, relay, alice, _bob, chat) = fixture(RELAY_TTL_SECS);
        let live = upload(&relay, &alice, &chat, b"live");
        let orphan = dir.path().join("tmp_relay").join("stray.part");
        std::fs::write(&orphan, b"junk").unwrap();

        let report = relay.gc().unwrap();
        assert_eq!(report.orphans_deleted, 1);
        assert!(!orphan.exists());
        assert!(relay.blob_path(&live.media.media_id).exists());
        assert_eq!(report.files_remaining, 1);
    }

    #[test]
    fn pending_media_lists_only_undelivered_blobs() {
        let (_dir, _db, relay, alice, bob, chat) = fixture(RELAY_TTL_SECS);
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
        let (_dir, db, relay, alice, _bob, chat) = fixture(RELAY_TTL_SECS);
        let res = upload(&relay, &alice, &chat, b"secret");
        let mallory = db.get_or_create_user("mallory").unwrap();
        assert!(relay.read_blob(&res.media.media_id, &mallory.id).is_err());
        assert!(relay.read_blob(&res.media.media_id, &alice).is_ok());
    }

    #[test]
    fn upload_rejected_for_foreign_chat() {
        let (_dir, db, relay, _alice, _bob, _chat) = fixture(RELAY_TTL_SECS);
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
        });
        assert!(err.is_err());
    }
}
