//! Tiny rotating diagnostic log for the desktop shell.
//!
//! `tracing` goes to stdout, which is invisible in a release Windows build
//! (GUI subsystem, no console). Tray/exit bugs are exactly the kind that only
//! reproduce after hours in a user session, so the four lifecycle transitions
//! (`hide_to_tray`, `restore_from_tray`, `tray_quit_start`, `tray_quit_done`)
//! are appended to `<profile>/shell-desktop.log`. The file rotates at 512 KiB
//! to a single `.1` so it can never grow without bound.

#![cfg(desktop)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// File name inside the client profile.
pub const LOG_FILE: &str = "shell-desktop.log";
/// Rotate once the live file passes this size.
const ROTATE_BYTES: u64 = 512 * 1024;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Point the log at a profile directory. Called once from `setup`.
pub fn init(profile_dir: &Path) {
    let _ = fs::create_dir_all(profile_dir);
    let _ = LOG_PATH.set(profile_dir.join(LOG_FILE));
}

/// Append one lifecycle event. Cheap enough for the main thread (rare events,
/// small line) and a no-op before [`init`].
pub fn event(name: &str, detail: &str) {
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    append(path, &format!("{} {name} {detail}", now_ms()));
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

fn append(path: &Path, line: &str) {
    rotate(path);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn rotate(path: &Path) {
    let too_big = fs::metadata(path)
        .map(|metadata| metadata.len() > ROTATE_BYTES)
        .unwrap_or(false);
    if too_big {
        let backup = path.with_extension("log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotates_and_keeps_one_backup() {
        let dir = std::env::temp_dir().join(format!(
            "svyaz-shell-log-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LOG_FILE);
        fs::write(&path, vec![b'x'; (ROTATE_BYTES + 1) as usize]).unwrap();

        append(&path, "tray_quit_start from=test");

        let backup = path.with_extension("log.1");
        assert!(backup.exists(), "oversized log must be rotated");
        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("tray_quit_start"));
        assert!(fresh.len() < 200, "the live file starts over after rotate");

        let _ = fs::remove_dir_all(&dir);
    }
}
