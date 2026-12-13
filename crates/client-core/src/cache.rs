//! `MediaCacheManager`: local media files + index + bounded LRU/FIFO eviction.
//!
//! Invariants:
//! * every byte on disk has a row in `media_cache`;
//! * a row is never deleted — eviction flips `evicted = 1`, so the chat keeps a
//!   placeholder ("Медиа удалено из локального кэша");
//! * after every insert / limit change the `total_size <= limit` invariant is
//!   restored by deleting the oldest files one by one, and the loop always
//!   terminates even when a single file is bigger than the whole limit.

use crate::db::{ClientDb, ClientDbResult, MediaRow, StorageStats};
use messeger_shared::{clamp_cache_limit, now_ms, MediaKind, DEFAULT_CACHE_LIMIT_BYTES};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const SETTING_CACHE_LIMIT: &str = "max_cache_bytes";

#[derive(Debug, Clone, Default)]
pub struct EvictionReport {
    pub evicted: Vec<String>,
    pub bytes_freed: u64,
    pub total_bytes: u64,
    /// True when the protected (just-written) file alone is bigger than the limit.
    pub over_limit: bool,
}

#[derive(Debug, Clone)]
pub struct StoreOutcome {
    pub row: MediaRow,
    pub eviction: EvictionReport,
}

#[derive(Debug)]
pub struct CacheError {
    pub message: String,
}

impl std::fmt::Display for CacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CacheError {}

fn io_err(context: &str, e: std::io::Error) -> CacheError {
    CacheError {
        message: format!("{context}: {e}"),
    }
}

/// Pick a safe extension from a MIME type.
pub fn ext_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/webm" | "audio/webm;codecs=opus" => "webm",
        "audio/mp4" | "audio/aac" | "audio/m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "application/pdf" => "pdf",
        "application/zip" | "application/x-zip-compressed" => "zip",
        "application/x-7z-compressed" => "7z",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/vnd.android.package-archive" => "apk",
        "application/json" => "json",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "video/x-msvideo" => "avi",
        _ => "bin",
    }
}

pub struct MediaCache {
    db: Arc<ClientDb>,
    media_dir: PathBuf,
}

impl MediaCache {
    pub fn new(db: Arc<ClientDb>, media_dir: impl AsRef<Path>) -> ClientDbResult<Self> {
        let media_dir = media_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&media_dir)?;
        Ok(Self { db, media_dir })
    }

    pub fn media_dir(&self) -> &Path {
        &self.media_dir
    }

    /// Stage 2D: previews live beside the evictable cache, so “clear cache”
    /// keeps the tiny thumbnails that make a placeholder useful.
    pub fn preview_dir(&self) -> PathBuf {
        self.media_dir.join("previews")
    }

    fn preview_file(&self, preview_media_id: &str, mime: &str) -> PathBuf {
        let safe: String = preview_media_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.preview_dir()
            .join(format!("{safe}.{}", ext_for_mime(mime)))
    }

    /// Write a decrypted preview thumbnail and return its path. Previews are not
    /// part of the LRU accounting: they are tiny and must survive eviction.
    pub fn store_preview(
        &self,
        preview_media_id: &str,
        mime: &str,
        bytes: &[u8],
    ) -> ClientDbResult<PathBuf> {
        let dir = self.preview_dir();
        std::fs::create_dir_all(&dir)?;
        let final_path = self.preview_file(preview_media_id, mime);
        let part_path = final_path.with_extension("part");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&part_path)?;
            f.write_all(bytes)?;
            f.sync_all().ok();
        }
        std::fs::rename(&part_path, &final_path)?;
        Ok(final_path)
    }

    /// Existing preview for one message, if its file still exists.
    pub fn preview_bytes(&self, preview_media_id: &str, mime: &str) -> Option<Vec<u8>> {
        let path = self.preview_file(preview_media_id, mime);
        std::fs::read(path).ok()
    }

    pub fn remove_preview_at(&self, path: &str) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("cache: cannot delete preview {path}: {e}"),
        }
    }

    pub fn db(&self) -> &Arc<ClientDb> {
        &self.db
    }

    pub fn limit_bytes(&self) -> u64 {
        self.db
            .get_setting(SETTING_CACHE_LIMIT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_CACHE_LIMIT_BYTES)
    }

    /// Persist a (clamped) new limit and immediately trim the cache.
    pub fn set_limit(&self, requested: u64) -> ClientDbResult<(u64, EvictionReport)> {
        let limit = clamp_cache_limit(requested);
        self.db
            .set_setting(SETTING_CACHE_LIMIT, &limit.to_string())?;
        let report = self.enforce_limit(limit, None)?;
        Ok((limit, report))
    }

    fn file_path(&self, media_id: &str, mime: &str) -> PathBuf {
        let safe: String = media_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        self.media_dir
            .join(format!("{safe}.{}", ext_for_mime(mime)))
    }

    /// Atomically write bytes to disk, index them, then trim to the limit.
    #[allow(clippy::too_many_arguments)]
    pub fn store(
        &self,
        media_id: &str,
        message_id: &str,
        chat_id: &str,
        kind: MediaKind,
        mime: &str,
        bytes: &[u8],
        sha256: &str,
        protect_new_file: bool,
    ) -> Result<StoreOutcome, CacheError> {
        let final_path = self.file_path(media_id, mime);
        let part_path = final_path.with_extension("part");
        {
            use std::io::Write;
            let mut f =
                std::fs::File::create(&part_path).map_err(|e| io_err("create cache file", e))?;
            f.write_all(bytes)
                .map_err(|e| io_err("write cache file", e))?;
            f.sync_all().ok();
        }
        std::fs::rename(&part_path, &final_path).map_err(|e| io_err("rename cache file", e))?;

        self.db
            .insert_cached_media(
                media_id,
                message_id,
                chat_id,
                kind.as_str(),
                final_path.to_string_lossy().as_ref(),
                bytes.len() as i64,
                now_ms(),
                sha256,
                mime,
            )
            .map_err(|e| CacheError {
                message: format!("index media: {e}"),
            })?;

        let protect = protect_new_file.then_some(media_id);
        let eviction = self
            .enforce_limit(self.limit_bytes(), protect)
            .map_err(|e| CacheError {
                message: format!("enforce cache limit: {e}"),
            })?;
        let row = self
            .db
            .media_row(media_id)
            .ok()
            .flatten()
            .ok_or_else(|| CacheError {
                message: "media row disappeared after store".into(),
            })?;
        Ok(StoreOutcome { row, eviction })
    }

    /// Delete the oldest files until `total <= limit` (or nothing is left).
    ///
    /// `protect` is skipped while evicting, which keeps a freshly received file
    /// even when it alone exceeds the limit — the loop still terminates.
    pub fn enforce_limit(
        &self,
        limit: u64,
        protect: Option<&str>,
    ) -> ClientDbResult<EvictionReport> {
        let mut report = EvictionReport::default();
        let mut total = self.db.total_cached_bytes()?;

        loop {
            if total <= limit {
                break;
            }
            let Some(row) = self.db.oldest_live_media(protect)? else {
                // Nothing left to evict: only the protected file remains.
                break;
            };
            // Remove the file first, then flag the row. Missing files are fine.
            match std::fs::remove_file(&row.local_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!("cache: cannot delete {}: {e}", row.local_path);
                }
            }
            self.db.mark_media_evicted(&row.id)?;
            let freed = row.size_bytes.max(0) as u64;
            total = total.saturating_sub(freed);
            report.bytes_freed += freed;
            report.evicted.push(row.id.clone());
            tracing::info!(
                "[cache] evicted media={} size={} total_now={}",
                row.id,
                messeger_shared::format_bytes(freed),
                messeger_shared::format_bytes(total)
            );
        }

        report.total_bytes = total;
        report.over_limit = total > limit;
        if report.over_limit {
            tracing::warn!(
                "[cache] over limit: {} of {} (single file larger than the limit)",
                messeger_shared::format_bytes(total),
                messeger_shared::format_bytes(limit)
            );
        }
        self.db
            .set_setting("last_total_bytes", &total.to_string())
            .ok();
        Ok(report)
    }

    /// Delete every unprotected local file and mark its row evicted. Messages
    /// stay as placeholders; protected media is left untouched.
    pub fn clear_all(&self) -> ClientDbResult<Vec<String>> {
        let rows = self.db.live_media_rows()?;
        let mut ids = Vec::new();
        for row in rows.iter().filter(|r| !r.protected) {
            match std::fs::remove_file(&row.local_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("cache: cannot delete {}: {e}", row.local_path),
            }
            self.db.mark_media_evicted(&row.id)?;
            ids.push(row.id.clone());
        }
        // “Clear cache” must also reclaim the deduplication store, which lives
        // next to the media directory under <profile>/chunks.
        if let Some(parent) = self.media_dir.parent() {
            let chunks = parent.join("chunks");
            if let Ok(entries) = std::fs::read_dir(&chunks) {
                for entry in entries.flatten() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            self.db.cas_clear().ok();
        }
        tracing::info!("[cache] cleared {} media files", ids.len());
        Ok(ids)
    }

    /// Clear a filtered subset: one chat, selected media types, and optionally
    /// protected files. Protected rows require `include_protected = true`.
    pub fn clear_filtered(
        &self,
        chat_id: Option<&str>,
        types: &[String],
        include_protected: bool,
    ) -> ClientDbResult<EvictionReport> {
        let mut report = EvictionReport::default();
        for row in self.db.live_media_rows()? {
            if row.protected && !include_protected {
                continue;
            }
            if let Some(chat) = chat_id {
                if row.chat_id != chat {
                    continue;
                }
            }
            if !types.is_empty() && !types.iter().any(|t| t == &row.kind) {
                continue;
            }
            match std::fs::remove_file(&row.local_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("cache: cannot delete {}: {e}", row.local_path),
            }
            self.db.mark_media_evicted(&row.id)?;
            report.bytes_freed += row.size_bytes.max(0) as u64;
            report.evicted.push(row.id.clone());
        }
        report.total_bytes = self.db.total_cached_bytes().unwrap_or(0);
        Ok(report)
    }

    /// Toggle the “keep from cleanup” flag of one cached file.
    pub fn set_protected(&self, media_id: &str, protected: bool) -> ClientDbResult<bool> {
        self.db.set_media_protected(media_id, protected)
    }

    /// Metadata for a displayable file without reading its bytes.
    ///
    /// The desktop client fetches bytes over a separate raw IPC command, so the
    /// header (status/mime/size) must not drag a base64 copy of a 40 MiB video
    /// through JSON. A cheap `is_file` stat keeps the status honest when the
    /// file was deleted outside the app.
    pub fn meta_by_message(&self, message_id: &str) -> ClientDbResult<Option<MediaRow>> {
        let Some(row) = self.db.media_row_by_message(message_id)? else {
            return Ok(None);
        };
        if std::path::Path::new(&row.local_path).is_file() {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Path of a cached file without reading its bytes.
    ///
    /// Copying a 300 МБ attachment into `Downloads` must not allocate the whole
    /// file in RAM, so the downloader copies from disk when the plaintext is
    /// already cached (own outgoing file, or an earlier automatic download).
    pub fn live_path_by_message(
        &self,
        message_id: &str,
    ) -> ClientDbResult<Option<(std::path::PathBuf, MediaRow)>> {
        let Some(row) = self.db.media_row_by_message(message_id)? else {
            return Ok(None);
        };
        let path = std::path::PathBuf::from(&row.local_path);
        if !path.is_file() {
            return Ok(None);
        }
        self.db.touch_media(&row.id)?;
        Ok(Some((path, row)))
    }

    /// Read a file for display and refresh its LRU timestamp.
    pub fn read_by_message(&self, message_id: &str) -> ClientDbResult<Option<(Vec<u8>, MediaRow)>> {
        let Some(row) = self.db.media_row_by_message(message_id)? else {
            return Ok(None);
        };
        match std::fs::read(&row.local_path) {
            Ok(bytes) => {
                self.db.touch_media(&row.id)?;
                Ok(Some((bytes, row)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(crate::db::ClientDbError::Io(e)),
        }
    }

    /// Purge the cached file(s) of a deleted message and drop their index rows.
    pub fn remove_for_message(&self, message_id: &str) -> ClientDbResult<()> {
        for path in self.db.take_media_paths_for_message(message_id)? {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("cache: cannot delete {path}: {e}"),
            }
        }
        if let Some(path) = self.db.take_media_preview_path(message_id)? {
            self.remove_preview_at(&path);
        }
        Ok(())
    }

    /// Purge every cached file of a chat (leaving a group).
    pub fn remove_for_chat(&self, chat_id: &str) -> ClientDbResult<()> {
        for path in self.db.take_media_paths_for_chat(chat_id)? {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => tracing::warn!("cache: cannot delete {path}: {e}"),
            }
        }
        Ok(())
    }

    pub fn stats(&self) -> ClientDbResult<StorageStats> {
        Ok(StorageStats {
            total_bytes: self.db.total_cached_bytes()?,
            limit_bytes: self.limit_bytes(),
            live_count: self.db.live_media_count()?,
            evicted_count: self.db.evicted_media_count()?,
            protected_bytes: self.db.protected_cached_bytes()?,
            protected_count: self.db.protected_media_count()?,
            by_kind: self.db.usage_by_kind()?,
            by_chat: self.db.usage_by_chat()?,
            saved_bytes: self.db.cas_saved_bytes()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ClientDb;
    use messeger_shared::MediaKind;
    use std::sync::Arc;

    struct Fixture {
        _dir: tempfile::TempDir,
        db: Arc<ClientDb>,
        cache: MediaCache,
    }

    fn fixture(limit: u64) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(ClientDb::open(dir.path().join("client.db")).unwrap());
        db.set_setting(SETTING_CACHE_LIMIT, &limit.to_string())
            .unwrap();
        let cache = MediaCache::new(db.clone(), dir.path().join("media")).unwrap();
        Fixture {
            _dir: dir,
            db,
            cache,
        }
    }

    fn store(cache: &MediaCache, id: &str, message_id: &str, size: usize) -> StoreOutcome {
        let bytes = vec![7u8; size];
        cache
            .store(
                id,
                message_id,
                "chat-1",
                MediaKind::Photo,
                "image/jpeg",
                &bytes,
                "sha",
                true,
            )
            .unwrap()
    }

    #[test]
    fn stores_file_and_indexes_it() {
        let f = fixture(1_000_000);
        let out = store(&f.cache, "m1", "msg1", 1000);
        assert_eq!(out.row.size_bytes, 1000);
        assert!(std::path::Path::new(&out.row.local_path).exists());
        assert_eq!(f.cache.stats().unwrap().total_bytes, 1000);
        assert_eq!(f.db.message("msg1").unwrap(), None); // no message row inserted here
    }

    #[test]
    fn raw_media_ipc_avoids_the_base64_copy() {
        // Mirrors what the desktop shell does for one media bubble: read the
        // cached file (new path) versus wrapping the same bytes in the base64
        // `MediaPayload.data_b64` string (old path). The old shape put a 33 %
        // larger ASCII string through the JSON bridge and WebView2 then held it
        // as UTF-16, so a 4 MiB video cost ~10.7 MiB of JS memory.
        const SIZE: usize = 4 * 1024 * 1024;
        const RUNS: usize = 10;
        let f = fixture(SIZE as u64 * 2);
        store(&f.cache, "m1", "msg1", SIZE);

        let started = std::time::Instant::now();
        let mut raw_bytes = 0usize;
        for _ in 0..RUNS {
            let (bytes, _) = f.cache.read_by_message("msg1").unwrap().unwrap();
            raw_bytes += bytes.len();
        }
        let raw = started.elapsed();

        let data = f.cache.read_by_message("msg1").unwrap().unwrap().0;
        let started = std::time::Instant::now();
        let mut encoded_len = 0usize;
        for _ in 0..RUNS {
            use base64::Engine as _;
            encoded_len = base64::engine::general_purpose::STANDARD
                .encode(&data)
                .len();
        }
        let encoded = started.elapsed();

        eprintln!(
            "media over IPC ({} runs, 4 MiB file): raw {:?} ({:.1} MB moved), \
             base64 {:?} ({:.1} MB string, +{:.0} %)",
            RUNS,
            raw / RUNS as u32,
            raw_bytes as f64 / (1024.0 * 1024.0),
            encoded / RUNS as u32,
            encoded_len as f64 / (1024.0 * 1024.0),
            (encoded_len as f64 / data.len() as f64 - 1.0) * 100.0,
        );
        assert_eq!(raw_bytes, SIZE * RUNS);
        assert!(
            encoded_len >= SIZE * 4 / 3,
            "base64 must be at least a third larger"
        );
    }

    #[test]
    fn evicts_oldest_when_limit_exceeded() {
        let f = fixture(2500);
        store(&f.cache, "a", "ma", 1000);
        std::thread::sleep(std::time::Duration::from_millis(5));
        store(&f.cache, "b", "mb", 1000);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let out = store(&f.cache, "c", "mc", 1000);

        assert!(out.eviction.total_bytes <= 2500);
        assert_eq!(out.eviction.evicted, vec!["a".to_string()]);
        let row_a = f.db.media_row("a").unwrap().unwrap();
        assert!(row_a.evicted, "oldest row must be flagged evicted");
        assert!(!std::path::Path::new(&row_a.local_path).exists());
        assert_eq!(f.db.total_cached_bytes().unwrap(), 2000);
    }

    #[test]
    fn lowering_limit_trims_immediately() {
        let f = fixture(10_000);
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            store(&f.cache, id, &format!("m{id}"), 3000);
            std::thread::sleep(std::time::Duration::from_millis(5 + i as u64));
        }
        assert_eq!(f.db.total_cached_bytes().unwrap(), 9000);

        let (limit, report) = f.cache.set_limit(5 * 1024 * 1024).unwrap();
        assert_eq!(limit, 5 * 1024 * 1024);
        // Nothing needs eviction: 9000 < 5 MiB.
        assert!(report.evicted.is_empty());

        let (_limit, report) = f.cache.set_limit(0).unwrap(); // snaps to 5 MiB
        assert!(report.evicted.is_empty());

        // Force a tiny limit by writing the setting directly.
        f.db.set_setting(SETTING_CACHE_LIMIT, "4000").unwrap();
        let report = f.cache.enforce_limit(4000, None).unwrap();
        assert_eq!(report.evicted, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(f.db.total_cached_bytes().unwrap(), 3000);
    }

    #[test]
    fn single_file_bigger_than_limit_does_not_hang_or_panic() {
        let f = fixture(5 * 1024 * 1024);
        store(&f.cache, "small", "ms", 1000);
        // 7 MB file while the configured limit is 5 MB.
        let out = store(&f.cache, "huge", "mh", 7 * 1024 * 1024);

        assert!(out.eviction.over_limit, "must report the overflow");
        assert_eq!(out.eviction.evicted, vec!["small".to_string()]);
        // The new file is kept so the user can still see what they received.
        let row = f.db.media_row("huge").unwrap().unwrap();
        assert!(!row.evicted);
        assert!(std::path::Path::new(&row.local_path).exists());
        assert_eq!(f.db.total_cached_bytes().unwrap(), 7 * 1024 * 1024);
    }

    #[test]
    fn clear_cache_deletes_files_but_keeps_rows() {
        let f = fixture(10_000);
        let a = store(&f.cache, "a", "ma", 500);
        let b = store(&f.cache, "b", "mb", 500);
        let ids = f.cache.clear_all().unwrap();
        assert_eq!(ids.len(), 2);
        assert!(!std::path::Path::new(&a.row.local_path).exists());
        assert!(!std::path::Path::new(&b.row.local_path).exists());
        assert_eq!(f.db.total_cached_bytes().unwrap(), 0);
        assert!(f.db.media_row("a").unwrap().unwrap().evicted);
        assert!(f.db.media_row("b").unwrap().unwrap().evicted);
        assert_eq!(f.db.evicted_media_count().unwrap(), 2);
    }

    #[test]
    fn stats_break_down_by_kind() {
        let f = fixture(10_000_000);
        f.cache
            .store(
                "p",
                "mp",
                "c",
                MediaKind::Photo,
                "image/jpeg",
                &[1u8; 100],
                "s",
                true,
            )
            .unwrap();
        f.cache
            .store(
                "v",
                "mv",
                "c",
                MediaKind::Video,
                "video/mp4",
                &[2u8; 300],
                "s",
                true,
            )
            .unwrap();
        let stats = f.cache.stats().unwrap();
        assert_eq!(stats.total_bytes, 400);
        assert_eq!(stats.live_count, 2);
        let photo = stats.by_kind.iter().find(|k| k.kind == "photo").unwrap();
        assert_eq!(photo.bytes, 100);
        assert_eq!(photo.label, "фото");
        let video = stats.by_kind.iter().find(|k| k.kind == "video").unwrap();
        assert_eq!(video.bytes, 300);
    }

    #[test]
    fn read_by_message_touches_lru() {
        let f = fixture(10_000);
        store(&f.cache, "a", "ma", 100);
        let before = f.db.media_row("a").unwrap().unwrap().last_accessed_at;
        std::thread::sleep(std::time::Duration::from_millis(10));
        let (bytes, row) = f.cache.read_by_message("ma").unwrap().unwrap();
        assert_eq!(bytes.len(), 100);
        assert_eq!(row.id, "a");
        let after = f.db.media_row("a").unwrap().unwrap().last_accessed_at;
        assert!(after >= before);
    }

    #[test]
    fn evicted_message_stays_with_placeholder_state() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(ClientDb::open(dir.path().join("c.db")).unwrap());
        db.set_setting(SETTING_CACHE_LIMIT, "1000").unwrap();
        let cache = MediaCache::new(db.clone(), dir.path().join("media")).unwrap();
        let msg = messeger_shared::MessageDto {
            id: "msg1".into(),
            chat_id: "c1".into(),
            sender_id: "me".into(),
            seq: 1,
            kind: messeger_shared::MessageKind::Media,
            body: None,
            created_at: 1,
            media: Some(messeger_shared::MediaInfo {
                media_id: "media1".into(),
                kind: MediaKind::Photo,
                mime: "image/jpeg".into(),
                size_bytes: 900,
                sha256: "x".into(),
                ..Default::default()
            }),
            e2e: None,
            reply_to_message_id: None,
            edited_at: None,
            deleted: false,
            reactions: Vec::new(),
            thread_root_id: None,
            comments_count: 0,
            views_count: 0,
        };
        db.upsert_message(&msg, "other", None, None, false).unwrap();
        cache
            .store(
                "media1",
                "msg1",
                "c1",
                MediaKind::Photo,
                "image/jpeg",
                &[0u8; 900],
                "x",
                true,
            )
            .unwrap();
        assert_eq!(db.message("msg1").unwrap().unwrap().media_state, "local");

        cache.clear_all().unwrap();
        let view = db.message("msg1").unwrap().unwrap();
        assert_eq!(
            view.media_state, "evicted",
            "message survives as a placeholder"
        );
        assert!(view.body.is_none());
    }

    #[test]
    fn protected_media_survives_lru_and_clear_all() {
        let f = fixture(2500);
        store(&f.cache, "keep", "mkeep", 1000);
        assert!(f.cache.set_protected("keep", true).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(5));
        store(&f.cache, "b", "mb", 1000);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let out = store(&f.cache, "c", "mc", 1000);

        assert_eq!(out.eviction.evicted, vec!["b".to_string()]);
        let keep = f.db.media_row("keep").unwrap().unwrap();
        assert!(!keep.evicted && keep.protected);
        assert!(std::path::Path::new(&keep.local_path).exists());

        // “Clear cache” must skip the protected file as well.
        let cleared = f.cache.clear_all().unwrap();
        assert_eq!(cleared, vec!["c".to_string()]);
        let keep = f.db.media_row("keep").unwrap().unwrap();
        assert!(!keep.evicted);
        assert!(std::path::Path::new(&keep.local_path).exists());
        assert_eq!(f.db.protected_cached_bytes().unwrap(), 1000);
    }

    #[test]
    fn protected_over_limit_does_not_loop() {
        let f = fixture(5 * 1024 * 1024);
        // Protect a 7 MB file, then store a small one. The over-limit loop must
        // stop once only protected media is left.
        let huge = f
            .cache
            .store(
                "huge",
                "mh",
                "c",
                MediaKind::Photo,
                "image/jpeg",
                &[3u8; 7 * 1024 * 1024],
                "s",
                true,
            )
            .unwrap();
        assert!(huge.eviction.over_limit);
        assert!(f.cache.set_protected("huge", true).unwrap());
        let out = store(&f.cache, "small", "ms", 100);
        // The small file was written after the protected one; eviction cannot
        // free enough space, but it must not spin.
        assert!(out.eviction.total_bytes >= 7 * 1024 * 1024);
        assert!(!f.db.media_row("huge").unwrap().unwrap().evicted);
    }

    #[test]
    fn clear_filtered_by_chat_type_and_protected_flag() {
        let f = fixture(10_000_000);
        let store_kind = |id: &str, message: &str, chat: &str, kind: MediaKind| {
            f.cache
                .store(
                    id,
                    message,
                    chat,
                    kind,
                    "image/jpeg",
                    &[1u8; 100],
                    "s",
                    true,
                )
                .unwrap();
        };
        store_kind("p1", "mp1", "chat-1", MediaKind::Photo);
        store_kind("v1", "mv1", "chat-1", MediaKind::Video);
        store_kind("p2", "mp2", "chat-2", MediaKind::Photo);
        f.cache.set_protected("p1", true).unwrap();

        // chat-1 photos, protected excluded -> nothing.
        let report = f
            .cache
            .clear_filtered(Some("chat-1"), &["photo".to_string()], false)
            .unwrap();
        assert!(report.evicted.is_empty());
        assert!(!f.db.media_row("p1").unwrap().unwrap().evicted);

        // chat-1 photos, protected included -> p1 only.
        let report = f
            .cache
            .clear_filtered(Some("chat-1"), &["photo".to_string()], true)
            .unwrap();
        assert_eq!(report.evicted, vec!["p1".to_string()]);
        assert!(!f.db.media_row("v1").unwrap().unwrap().evicted);
        assert!(!f.db.media_row("p2").unwrap().unwrap().evicted);

        // All chats, all types, protected included -> everything else.
        let report = f.cache.clear_filtered(None, &[], true).unwrap();
        assert_eq!(report.evicted.len(), 2);
        assert_eq!(f.db.total_cached_bytes().unwrap(), 0);
    }
}
