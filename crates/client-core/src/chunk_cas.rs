//! Local content-addressed chunk store (CAS) for media deduplication.
//!
//! Files are split on content-defined boundaries (FastCDC) and every chunk is
//! keyed by the BLAKE3 of its **plaintext**. Identical chunks are written once
//! and referenced, which is what makes “send the same file twice” or “forward a
//! photo” cheap: the bytes are already on disk.
//!
//! The store is strictly local. Nothing here is ever sent to the relay: the
//! encrypted container uses a fresh random key per file, so ciphertext cannot be
//! deduplicated without leaking cross-user information.
//!
//! `refcount` counts live owners of a chunk. Chunks with `refcount = 0` survive
//! as a dedup cache until the byte budget is exceeded or the user clears the
//! cache, so a later upload can still hit them.

use crate::crypto::split_fastcdc;
use crate::db::{ClientDb, ClientDbResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Upper bound of the on-disk CAS. Unreferenced chunks are evicted first.
pub const CAS_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct CasReport {
    /// Every chunk hash of the file, in order. Pass to [`ChunkCas::release`]
    /// when the file stops owning them.
    pub hashes: Vec<String>,
    pub chunks: usize,
    /// Bytes that did not have to be written because the chunk already existed.
    pub saved_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CasStats {
    pub chunks: i64,
    pub bytes: u64,
    /// Cumulative bytes never rewritten because of a dedup hit.
    pub saved_bytes: u64,
}

pub struct ChunkCas {
    db: Arc<ClientDb>,
    dir: PathBuf,
}

impl ChunkCas {
    pub fn new(db: Arc<ClientDb>, dir: impl AsRef<Path>) -> ClientDbResult<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { db, dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, hash: &str) -> Option<PathBuf> {
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        Some(self.dir.join(hash))
    }

    pub fn contains(&self, hash: &str) -> bool {
        self.path(hash).map(|p| p.exists()).unwrap_or(false)
    }

    /// Split `bytes` and make sure every chunk is on disk. Pins each chunk
    /// (refcount + 1); call [`Self::release`] with `report.hashes` when the
    /// owning upload finishes or is abandoned.
    pub fn put_plaintext(&self, bytes: &[u8]) -> ClientDbResult<CasReport> {
        let mut report = CasReport::default();
        for chunk in split_fastcdc(bytes) {
            let hash = blake3::hash(chunk).to_hex().to_string();
            let inserted = self.db.cas_insert(&hash, chunk.len() as i64)?;
            if !inserted {
                report.saved_bytes += chunk.len() as u64;
            }
            if (inserted || !self.contains(&hash)) && self.path(&hash).is_some() {
                let path = self.path(&hash).expect("validated hash");
                let part = path.with_extension("part");
                std::fs::write(&part, chunk)?;
                std::fs::rename(&part, &path)?;
            }
            report.hashes.push(hash);
            report.chunks += 1;
        }
        Ok(report)
    }

    pub fn release(&self, hashes: &[String]) {
        for hash in hashes {
            if let Err(e) = self.db.cas_release(hash) {
                tracing::warn!("cas release {hash}: {e}");
            }
        }
    }

    /// Drop unreferenced chunks until the store fits into `budget`.
    pub fn enforce_budget(&self, budget: u64) -> ClientDbResult<u64> {
        let victims = self.db.cas_evictable(budget)?;
        let mut freed = 0u64;
        for (hash, size) in victims {
            if let Some(path) = self.path(&hash) {
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => tracing::warn!("cas delete {path:?}: {e}"),
                }
            }
            self.db.cas_delete_row(&hash)?;
            freed += size.max(0) as u64;
        }
        Ok(freed)
    }

    /// Delete every chunk. `saved_bytes` is a lifetime statistic and survives.
    pub fn clear(&self) -> ClientDbResult<u64> {
        let freed = self.db.cas_total_bytes()?;
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        self.db.cas_clear()?;
        Ok(freed)
    }

    pub fn stats(&self) -> ClientDbResult<CasStats> {
        Ok(CasStats {
            chunks: self.db.cas_count()?,
            bytes: self.db.cas_total_bytes()?,
            saved_bytes: self.db.cas_saved_bytes()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ClientDb;

    fn fixture() -> (tempfile::TempDir, Arc<ClientDb>, ChunkCas) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(ClientDb::open(dir.path().join("client.db")).unwrap());
        let cas = ChunkCas::new(db.clone(), dir.path().join("chunks")).unwrap();
        (dir, db, cas)
    }

    /// Deterministic pseudo-random bytes: unlike a uniform fill, content-defined
    /// chunking yields distinct chunks, so a single file is not self-deduplicated.
    fn varied(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            out.push((x & 0xff) as u8);
        }
        out
    }

    #[test]
    fn identical_files_are_stored_once_and_savings_accumulate() {
        let (_dir, _db, cas) = fixture();
        let data = varied(2 * 1024 * 1024 + 77, 0x5eed_1234);
        let first = cas.put_plaintext(&data).unwrap();
        assert!(first.chunks >= 3);
        assert_eq!(first.saved_bytes, 0);
        let on_disk = cas.stats().unwrap();
        assert_eq!(on_disk.chunks, first.chunks as i64);
        assert_eq!(on_disk.bytes, data.len() as u64);

        let second = cas.put_plaintext(&data).unwrap();
        assert_eq!(second.chunks, first.chunks);
        assert_eq!(second.saved_bytes, data.len() as u64);
        assert_eq!(cas.stats().unwrap().saved_bytes, data.len() as u64);
        // Still one physical copy per chunk.
        assert_eq!(cas.stats().unwrap().bytes, data.len() as u64);
    }

    #[test]
    fn refcount_lifecycle_and_budget_eviction() {
        let (_dir, _db, cas) = fixture();
        let data = varied(2 * 1024 * 1024 + 5, 0xabcd_ef01);
        let report = cas.put_plaintext(&data).unwrap();
        // Pinned: the budget cannot reap it even though it is way too small.
        let freed = cas.enforce_budget(1024).unwrap();
        assert_eq!(freed, 0);
        assert_eq!(cas.stats().unwrap().chunks, report.chunks as i64);

        cas.release(&report.hashes);
        let freed = cas.enforce_budget(1024).unwrap();
        assert_eq!(freed, data.len() as u64);
        assert_eq!(cas.stats().unwrap().chunks, 0);
        // Savings survive a clear.
        cas.put_plaintext(&data).unwrap();
        cas.put_plaintext(&data).unwrap();
        let saved = cas.stats().unwrap().saved_bytes;
        cas.clear().unwrap();
        assert_eq!(cas.stats().unwrap().chunks, 0);
        assert_eq!(cas.stats().unwrap().saved_bytes, saved);
    }

    #[test]
    fn clear_removes_files() {
        let (_dir, _db, cas) = fixture();
        cas.put_plaintext(&vec![1u8; 900 * 1024]).unwrap();
        assert!(std::fs::read_dir(cas.dir()).unwrap().next().is_some());
        cas.clear().unwrap();
        assert!(std::fs::read_dir(cas.dir()).unwrap().next().is_none());
    }
}
