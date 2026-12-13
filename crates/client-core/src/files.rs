//! Download-folder helpers shared by the native clients.
//!
//! Everything here is pure `std` (no platform crates) so the same code runs on
//! Windows, Android and in unit tests. The Android shell overrides the
//! destination with its app-specific `Download` folder; desktop uses the real
//! user `Downloads` directory.

use std::path::{Path, PathBuf};

/// Longest file name we are willing to keep (Windows has a 260-char path cap
/// on many systems, and the folder prefix eats into it).
const MAX_NAME_CHARS: usize = 180;

/// Strip path separators, Windows-reserved characters and control bytes from a
/// user-supplied file name. Never returns an empty string, never returns a name
/// that can escape the destination folder (`..`, absolute paths, drive letters).
pub fn sanitize_file_name(raw: &str) -> String {
    // Take the last path component first: some peers send `C:\foo\bar.exe` or
    // `../../etc/passwd`, and both must collapse to a plain file name.
    let base = raw
        .rsplit(['/', '\\'])
        .find(|part| !part.trim().is_empty())
        .unwrap_or(raw);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        return "svyaz-file".to_string();
    }
    // Windows refuses these device names even with an extension.
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let trimmed = if reserved {
        format!("_{trimmed}")
    } else {
        trimmed
    };
    trimmed.chars().take(MAX_NAME_CHARS).collect()
}

/// `file.exe` → `file (1).exe` → `file (2).exe` … until the name is free.
pub fn unique_target_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(name)
}

/// Folder the user expects downloads in: `<home>/Downloads/Связь`.
///
/// Android has no `HOME`; the shell passes its own app-specific folder instead.
pub fn default_download_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
    if home.as_os_str().is_empty() {
        return None;
    }
    Some(home.join("Downloads").join("Связь"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_separators_and_control_bytes() {
        assert_eq!(
            sanitize_file_name("YouTube-Music-3.12.0.exe"),
            "YouTube-Music-3.12.0.exe"
        );
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_file_name("C:\\Users\\me\\report.pdf"),
            "report.pdf"
        );
        assert_eq!(
            sanitize_file_name("a/b\\c:d*e?f\"g<h>i|j"),
            "c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_file_name("bad\u{7}name.txt"), "bad_name.txt");
    }

    #[test]
    fn never_returns_an_empty_or_dot_name() {
        assert_eq!(sanitize_file_name(""), "svyaz-file");
        assert_eq!(sanitize_file_name("   "), "svyaz-file");
        assert_eq!(sanitize_file_name("..."), "svyaz-file");
        assert_eq!(sanitize_file_name(".."), "svyaz-file");
    }

    #[test]
    fn refuses_windows_device_names() {
        assert_eq!(sanitize_file_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_file_name("lpt1"), "_lpt1");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
    }

    #[test]
    fn clips_absurdly_long_names() {
        let long = "x".repeat(500);
        assert_eq!(sanitize_file_name(&long).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn collisions_get_a_counter_suffix() {
        let dir = std::env::temp_dir().join(format!("svyaz-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let first = unique_target_path(&dir, "file.exe");
        assert_eq!(first.file_name().unwrap(), "file.exe");
        std::fs::write(&first, b"x").unwrap();

        let second = unique_target_path(&dir, "file.exe");
        assert_eq!(second.file_name().unwrap(), "file (1).exe");
        std::fs::write(&second, b"x").unwrap();

        let third = unique_target_path(&dir, "file.exe");
        assert_eq!(third.file_name().unwrap(), "file (2).exe");

        let no_ext = unique_target_path(&dir, "README");
        assert_eq!(no_ext.file_name().unwrap(), "README");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn download_dir_never_escapes_the_home_folder() {
        if let Some(dir) = default_download_dir() {
            assert!(dir.ends_with(Path::new("Downloads").join("Связь")));
        }
    }
}
