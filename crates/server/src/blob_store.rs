//! Persistent zero-knowledge blob storage.
//!
//! The relay used to keep every attachment in `tmp_relay/` and unlink it as soon
//! as the last device acknowledged delivery. Stage 2D replaces that short-lived
//! buffer with a real store: bytes live under `<data_dir>/blobs/`, the retention
//! policy decides when they go away, and the database keeps only opaque
//! metadata (size, hashes, timestamps). Neither the file name nor the real MIME
//! type is ever written to disk.
//!
//! The trait is asynchronous so HTTP handlers and future remote backends never
//! have to know whether a blob is on a local disk or somewhere else. The local
//! implementation additionally exposes `*_blocking` helpers: the relay performs
//! its database and filesystem work on the blocking pool, where a synchronous
//! call is exactly what is wanted.

use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    #[error("blob not found")]
    NotFound,
    #[error("blob io: {0}")]
    Io(String),
    #[error("invalid blob key: {0}")]
    InvalidKey(String),
}

pub type BlobResult<T> = Result<T, BlobError>;

/// An inclusive byte range requested from a blob (`bytes=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// `bytes=start-end` / `bytes=start-`.
    FromTo(u64, Option<u64>),
    /// `bytes=-suffix` (the last N bytes).
    Suffix(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobMeta {
    pub key: String,
    pub size_bytes: u64,
}

/// One verified read: the bytes, the full blob length and the resolved range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobRead {
    pub bytes: Vec<u8>,
    pub total: u64,
    pub start: u64,
    pub end: u64,
    /// False when the requested range starts past the end of the blob.
    pub satisfiable: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlobUsage {
    pub total_bytes: u64,
    pub files: u64,
}

/// Backend-agnostic blob store. Async by design: callers never block the
/// runtime on a slow disk.
pub trait BlobStore: Send + Sync {
    fn put(&self, key: &str, bytes: Vec<u8>) -> impl Future<Output = BlobResult<BlobMeta>> + Send;

    fn get(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> impl Future<Output = BlobResult<BlobRead>> + Send;

    fn head(&self, key: &str) -> impl Future<Output = BlobResult<Option<BlobMeta>>> + Send;

    fn delete(&self, key: &str) -> impl Future<Output = BlobResult<bool>> + Send;

    fn usage_stats(&self) -> impl Future<Output = BlobResult<BlobUsage>> + Send;
}

/// One directory of opaque `.blob` files, keyed by an already sanitised id.
#[derive(Debug, Clone)]
pub struct LocalFsBlobStore {
    root: PathBuf,
}

impl LocalFsBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> BlobResult<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root)
            .map_err(|e| BlobError::Io(format!("create blob dir {root:?}: {e}")))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn safe_key(key: &str) -> BlobResult<String> {
        let safe: String = key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if safe.is_empty() || safe != key {
            return Err(BlobError::InvalidKey(key.to_string()));
        }
        Ok(safe)
    }

    pub fn path_for(&self, key: &str) -> BlobResult<PathBuf> {
        Ok(self.root.join(format!("{}.blob", Self::safe_key(key)?)))
    }

    pub fn put_blocking(&self, key: &str, bytes: &[u8]) -> BlobResult<BlobMeta> {
        let path = self.path_for(key)?;
        let part = path.with_extension("part");
        {
            let mut file = std::fs::File::create(&part)
                .map_err(|e| BlobError::Io(format!("create {part:?}: {e}")))?;
            file.write_all(bytes)
                .map_err(|e| BlobError::Io(format!("write {part:?}: {e}")))?;
            file.sync_all().ok();
        }
        // Never expose a half-written blob to a downloader.
        std::fs::rename(&part, &path)
            .map_err(|e| BlobError::Io(format!("rename {part:?}: {e}")))?;
        Ok(BlobMeta {
            key: key.to_string(),
            size_bytes: bytes.len() as u64,
        })
    }

    /// Move an already written file (a resumable upload) into the store.
    pub fn put_file_blocking(&self, key: &str, source: &Path) -> BlobResult<BlobMeta> {
        let path = self.path_for(key)?;
        if std::fs::rename(source, &path).is_err() {
            std::fs::copy(source, &path)
                .map_err(|e| BlobError::Io(format!("copy {source:?} -> {path:?}: {e}")))?;
            let _ = std::fs::remove_file(source);
        }
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Ok(BlobMeta {
            key: key.to_string(),
            size_bytes: size,
        })
    }

    pub fn read_blocking(&self, key: &str, range: Option<ByteRange>) -> BlobResult<BlobRead> {
        let path = self.path_for(key)?;
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(BlobError::NotFound),
            Err(e) => return Err(BlobError::Io(format!("read {path:?}: {e}"))),
        };
        let total = file
            .metadata()
            .map_err(|e| BlobError::Io(format!("stat {path:?}: {e}")))?
            .len();
        let (bytes, start, end, satisfiable) = match range {
            None => {
                let mut bytes = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
                file.read_to_end(&mut bytes)
                    .map_err(|e| BlobError::Io(format!("read {path:?}: {e}")))?;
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
                    let bytes = read_range(&mut file, &path, start, end)?;
                    (bytes, start, end, true)
                }
            }
            Some(ByteRange::Suffix(n)) => {
                let start = total.saturating_sub(n);
                let end = total.saturating_sub(1);
                if total == 0 || n == 0 {
                    (Vec::new(), start, end, false)
                } else {
                    let bytes = read_range(&mut file, &path, start, end)?;
                    (bytes, start, end, true)
                }
            }
        };
        Ok(BlobRead {
            bytes,
            total,
            start,
            end,
            satisfiable,
        })
    }

    pub fn head_blocking(&self, key: &str) -> BlobResult<Option<BlobMeta>> {
        let path = self.path_for(key)?;
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => Ok(Some(BlobMeta {
                key: key.to_string(),
                size_bytes: meta.len(),
            })),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(BlobError::Io(format!("stat {path:?}: {e}"))),
        }
    }

    pub fn delete_blocking(&self, key: &str) -> BlobResult<bool> {
        let path = self.path_for(key)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(BlobError::Io(format!("delete {path:?}: {e}"))),
        }
    }

    pub fn usage_blocking(&self) -> BlobResult<BlobUsage> {
        let mut usage = BlobUsage::default();
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(usage),
            Err(e) => return Err(BlobError::Io(format!("read {:?}: {e}", self.root))),
        };
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    usage.files += 1;
                    usage.total_bytes += meta.len();
                }
            }
        }
        Ok(usage)
    }

    /// Paths of every file currently in the store (used by the orphan sweep).
    pub fn live_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.root)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_file())
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl BlobStore for LocalFsBlobStore {
    fn put(&self, key: &str, bytes: Vec<u8>) -> impl Future<Output = BlobResult<BlobMeta>> + Send {
        let store = self.clone();
        let key = key.to_string();
        async move {
            tokio::task::spawn_blocking(move || store.put_blocking(&key, &bytes))
                .await
                .map_err(|e| BlobError::Io(format!("blob put task: {e}")))?
        }
    }

    fn get(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> impl Future<Output = BlobResult<BlobRead>> + Send {
        let store = self.clone();
        let key = key.to_string();
        async move {
            tokio::task::spawn_blocking(move || store.read_blocking(&key, range))
                .await
                .map_err(|e| BlobError::Io(format!("blob get task: {e}")))?
        }
    }

    fn head(&self, key: &str) -> impl Future<Output = BlobResult<Option<BlobMeta>>> + Send {
        let store = self.clone();
        let key = key.to_string();
        async move {
            tokio::task::spawn_blocking(move || store.head_blocking(&key))
                .await
                .map_err(|e| BlobError::Io(format!("blob head task: {e}")))?
        }
    }

    fn delete(&self, key: &str) -> impl Future<Output = BlobResult<bool>> + Send {
        let store = self.clone();
        let key = key.to_string();
        async move {
            tokio::task::spawn_blocking(move || store.delete_blocking(&key))
                .await
                .map_err(|e| BlobError::Io(format!("blob delete task: {e}")))?
        }
    }

    fn usage_stats(&self) -> impl Future<Output = BlobResult<BlobUsage>> + Send {
        let store = self.clone();
        async move {
            tokio::task::spawn_blocking(move || store.usage_blocking())
                .await
                .map_err(|e| BlobError::Io(format!("blob usage task: {e}")))?
        }
    }
}

fn read_range(file: &mut std::fs::File, path: &Path, start: u64, end: u64) -> BlobResult<Vec<u8>> {
    file.seek(SeekFrom::Start(start))
        .map_err(|e| BlobError::Io(format!("seek {path:?}: {e}")))?;
    let mut bytes = vec![0u8; (end - start + 1) as usize];
    file.read_exact(&mut bytes)
        .map_err(|e| BlobError::Io(format!("read range {path:?}: {e}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFsBlobStore::new(dir.path().join("blobs")).unwrap();
        let meta = store.put_blocking("abc", b"hello").unwrap();
        assert_eq!(meta.size_bytes, 5);
        let read = store.read_blocking("abc", None).unwrap();
        assert_eq!(read.bytes, b"hello");
        assert!(read.satisfiable);
        assert_eq!(store.head_blocking("abc").unwrap().unwrap().size_bytes, 5);
        assert!(store.delete_blocking("abc").unwrap());
        assert!(matches!(
            store.read_blocking("abc", None),
            Err(BlobError::NotFound)
        ));
    }

    #[test]
    fn range_reads_are_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFsBlobStore::new(dir.path()).unwrap();
        store.put_blocking("range", b"0123456789").unwrap();
        let read = store
            .read_blocking("range", Some(ByteRange::FromTo(2, Some(5))))
            .unwrap();
        assert_eq!(read.bytes, b"2345");
        assert_eq!((read.start, read.end, read.total), (2, 5, 10));
        let suffix = store
            .read_blocking("range", Some(ByteRange::Suffix(3)))
            .unwrap();
        assert_eq!(suffix.bytes, b"789");
        let past = store
            .read_blocking("range", Some(ByteRange::FromTo(50, None)))
            .unwrap();
        assert!(!past.satisfiable);
        assert!(past.bytes.is_empty());
    }

    #[test]
    fn rejects_unsafe_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFsBlobStore::new(dir.path()).unwrap();
        assert!(stores_nothing(&store, "../escape"));
        assert!(stores_nothing(&store, "a/b"));
    }

    fn stores_nothing(store: &LocalFsBlobStore, key: &str) -> bool {
        matches!(store.put_blocking(key, b"x"), Err(BlobError::InvalidKey(_)))
    }
}
