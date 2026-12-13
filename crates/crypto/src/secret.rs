//! Best-effort protected memory for key material.
//!
//! Two guarantees are provided for every secret:
//!
//! * the bytes are deterministically overwritten with zeroes when the value is
//!   dropped (or explicitly [`Zeroize::zeroize`]d), and
//! * the bytes are never printed by [`Debug`].
//!
//! Keeping the pages out of the swap file is a **best-effort** extra: on
//! Windows we call `VirtualLock`, on Unix/Android `mlock`. Both can legitimately
//! fail (Android is famous for a tiny `RLIMIT_MEMLOCK`), in which case the value
//! simply stays unlocked — no panic, no error, and the zero-on-drop guarantee is
//! unaffected. On wasm32 there is no OS to ask, so locking is a no-op.
//!
//! The heap allocation behind [`SecretBytes`]/[`SecretVec`] keeps the address
//! stable while the value moves around, so the lock covers the same buffer for
//! its whole lifetime.

use core::fmt;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Lock `len` bytes starting at `ptr`. Returns whether the OS accepted it.
fn lock_region(ptr: *const u8, len: usize) -> bool {
    platform::lock(ptr, len)
}

/// Release a region previously locked by [`lock_region`]. Always best-effort.
fn unlock_region(ptr: *const u8, len: usize) {
    platform::unlock(ptr, len)
}

#[cfg(windows)]
mod platform {
    use core::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualLock(lpaddress: *const c_void, dwsize: usize) -> i32;
        fn VirtualUnlock(lpaddress: *const c_void, dwsize: usize) -> i32;
    }

    pub fn lock(ptr: *const u8, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        // SAFETY: the caller owns `len` readable bytes at `ptr`; `VirtualLock`
        // only marks the pages containing them as non-pageable.
        unsafe { VirtualLock(ptr.cast::<c_void>(), len) != 0 }
    }

    pub fn unlock(ptr: *const u8, len: usize) {
        if len == 0 {
            return;
        }
        // SAFETY: the same region that `lock` successfully locked.
        unsafe {
            let _ = VirtualUnlock(ptr.cast::<c_void>(), len);
        }
    }
}

#[cfg(unix)]
mod platform {
    pub fn lock(ptr: *const u8, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        // SAFETY: the caller owns `len` readable bytes at `ptr`; `mlock` only
        // marks the pages containing them as non-pageable.
        unsafe { libc::mlock(ptr.cast(), len) == 0 }
    }

    pub fn unlock(ptr: *const u8, len: usize) {
        if len == 0 {
            return;
        }
        // SAFETY: the same region that `lock` successfully locked.
        unsafe {
            let _ = libc::munlock(ptr.cast(), len);
        }
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    // wasm32 and any other target: there is no page-locking primitive, but the
    // zero-on-drop guarantee still applies.
    pub fn lock(_ptr: *const u8, _len: usize) -> bool {
        false
    }

    pub fn unlock(_ptr: *const u8, _len: usize) {}
}

/// A fixed-size secret (32-byte keys, seeds, shared secrets).
///
/// Stored behind a `Box` so the address is stable for page-locking and dropped
/// with a guaranteed zero-fill.
pub struct SecretBytes<const N: usize> {
    bytes: Box<[u8; N]>,
    locked: bool,
}

impl<const N: usize> SecretBytes<N> {
    /// Take ownership of `bytes`, attempting a best-effort page lock.
    pub fn new(bytes: [u8; N]) -> Self {
        let bytes = Box::new(bytes);
        let locked = lock_region(bytes.as_ptr(), N);
        Self { bytes, locked }
    }

    /// An all-zero secret of the given size.
    pub fn zeroed() -> Self {
        Self::new([0u8; N])
    }

    /// Borrow the raw secret. Never log or copy it into a non-secret buffer.
    pub fn as_bytes(&self) -> &[u8; N] {
        &self.bytes
    }

    /// Mutate in place (e.g. let a KDF fill the buffer).
    pub fn as_mut_bytes(&mut self) -> &mut [u8; N] {
        &mut self.bytes
    }

    /// Whether the OS accepted the page lock. `false` is not an error.
    pub fn is_locked(&self) -> bool {
        self.locked
    }
}

impl<const N: usize> From<[u8; N]> for SecretBytes<N> {
    fn from(bytes: [u8; N]) -> Self {
        Self::new(bytes)
    }
}

impl<const N: usize> AsRef<[u8]> for SecretBytes<N> {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_slice()
    }
}

impl<const N: usize> fmt::Debug for SecretBytes<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl<const N: usize> Zeroize for SecretBytes<N> {
    fn zeroize(&mut self) {
        self.bytes.as_mut_slice().zeroize();
    }
}

impl<const N: usize> ZeroizeOnDrop for SecretBytes<N> {}

impl<const N: usize> Drop for SecretBytes<N> {
    fn drop(&mut self) {
        self.bytes.as_mut_slice().zeroize();
        #[cfg(test)]
        drop_probe::record(self.bytes.as_slice());
        if self.locked {
            unlock_region(self.bytes.as_ptr(), N);
        }
    }
}

/// A variable-length secret buffer (decrypted payloads, derived material, …).
///
/// The buffer must not be resized after construction, otherwise it may move and
/// the page lock would cover the old allocation.
pub struct SecretVec {
    bytes: Vec<u8>,
    locked: bool,
}

impl SecretVec {
    /// Take ownership of `bytes`, attempting a best-effort page lock.
    pub fn new(bytes: Vec<u8>) -> Self {
        let locked = lock_region(bytes.as_ptr(), bytes.len());
        Self { bytes, locked }
    }

    /// Copy an arbitrary slice into a locked secret buffer.
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::new(bytes.to_vec())
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// Mutate in place. Never resize: that can move the buffer out of the lock.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Whether the OS accepted the page lock. `false` is not an error.
    pub fn is_locked(&self) -> bool {
        self.locked
    }
}

impl AsRef<[u8]> for SecretVec {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for SecretVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Zeroize for SecretVec {
    fn zeroize(&mut self) {
        // Use the slice impl: `Vec::zeroize` also truncates the length, which
        // would hide the backing allocation from `munlock`/`VirtualUnlock`.
        self.bytes.as_mut_slice().zeroize();
    }
}

impl ZeroizeOnDrop for SecretVec {}

impl Drop for SecretVec {
    fn drop(&mut self) {
        self.bytes.as_mut_slice().zeroize();
        #[cfg(test)]
        drop_probe::record(self.bytes.as_slice());
        if self.locked {
            unlock_region(self.bytes.as_ptr(), self.bytes.len());
        }
    }
}

/// Test-only observation point: lets the unit tests see the buffer contents
/// *as the real drop implementation leaves them*, without reading freed memory.
#[cfg(test)]
mod drop_probe {
    use std::cell::RefCell;

    thread_local! {
        static LAST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    pub fn record(bytes: &[u8]) {
        LAST.with(|slot| *slot.borrow_mut() = bytes.to_vec());
    }

    pub fn take() -> Vec<u8> {
        LAST.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_the_secret() {
        let bytes = SecretBytes::new([0xAB; 32]);
        let vector = SecretVec::from_slice(&[0xCD; 12]);
        assert_eq!(format!("{bytes:?}"), "[REDACTED]");
        assert_eq!(format!("{vector:?}"), "[REDACTED]");
        let rendered = format!("{bytes:?} {vector:?}");
        assert!(!rendered.contains("171"));
        assert!(!rendered.contains("205"));
    }

    #[test]
    fn zeroize_overwrites_bytes_in_place() {
        let mut bytes = SecretBytes::new([0x5A; 32]);
        let ptr = bytes.as_bytes().as_ptr();
        bytes.zeroize();
        // SAFETY: the allocation is still alive; we only read the same buffer.
        let view = unsafe { std::slice::from_raw_parts(ptr, 32) };
        assert!(view.iter().all(|byte| *byte == 0));
        assert_eq!(bytes.as_bytes(), &[0u8; 32]);
    }

    #[test]
    fn zeroize_overwrites_variable_buffers_in_place() {
        let mut vector = SecretVec::from_slice(&[0x33; 48]);
        assert_eq!(vector.len(), 48);
        let ptr = vector.as_slice().as_ptr();
        vector.zeroize();
        // SAFETY: the allocation is still alive; we only read the same buffer.
        let view = unsafe { std::slice::from_raw_parts(ptr, 48) };
        assert!(view.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn the_drop_impl_clears_the_buffer() {
        // The probe snapshots the buffer from inside the real `Drop` impl, just
        // before the allocation is released.
        drop(SecretBytes::new([0x7E; 32]));
        assert_eq!(drop_probe::take(), vec![0u8; 32]);

        drop(SecretVec::from_slice(&[0x44; 16]));
        assert_eq!(drop_probe::take(), vec![0u8; 16]);
    }

    #[test]
    fn locking_is_best_effort_and_never_panics() {
        // `locked` may be true or false depending on `RLIMIT_MEMLOCK`; either
        // way construction and drop must succeed.
        let a = SecretBytes::new([1u8; 32]);
        let b = SecretVec::from_slice(&[2u8; 7]);
        let _ = a.is_locked();
        let _ = b.is_locked();
        assert_eq!(a.as_bytes()[0], 1);
        assert_eq!(b.as_slice()[0], 2);
    }

    #[test]
    fn zeroed_starts_all_zeroes() {
        let secret = SecretBytes::<16>::zeroed();
        assert_eq!(secret.as_bytes(), &[0u8; 16]);
    }
}
