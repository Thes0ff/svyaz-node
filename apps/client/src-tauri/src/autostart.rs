//! Windows login autostart: one per-user `HKCU\...\Run` value.
//!
//! The NSIS installer writes exactly the same value (see `nsis/hooks.nsh`), so
//! the three parts must stay in sync:
//!
//! * key   — `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! * name  — [`VALUE_NAME`] (`SvyazNode`, latin on purpose: a stable technical
//!   id that also avoids clobbering the autostart entry of a legacy 0.6.x
//!   build installed side by side)
//! * data  — `"<full path to svyaz-node.exe>" --autostart`
//!
//! Both writers always quote the executable path: `C:\Program Files\...` and
//! `%LOCALAPPDATA%\Svyaz\...` contain spaces, so an unquoted `Run` value would
//! be split by the shell.
//!
//! Reading never trusts a cached flag: the settings switch asks the registry on
//! every open, so a value written by the installer or removed by hand is always
//! reflected. Off Windows every operation is a silent no-op (`Ok(false)`).
//!
//! `--autostart` is the tray-only start flag. Releases before 0.2.5 wrote
//! `--minimized`; it is still accepted so an old registry entry keeps working
//! until the installer or the switch rewrites it.

use std::path::{Path, PathBuf};

/// Registry key (relative to `HKEY_CURRENT_USER`).
pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// Value name. Also used by `nsis/hooks.nsh`; change both together.
pub const VALUE_NAME: &str = "SvyazNode";

/// Flag that starts the UI-less tray mode.
pub const FLAG: &str = "--autostart";

/// Legacy flag from earlier releases (accepted for compatibility).
pub const LEGACY_FLAG: &str = "--minimized";

/// `"<exe>" --autostart`, with the path always quoted.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" {FLAG}", exe.display())
}

/// Split a stored `Run` value back into `(executable, autostart flag)`.
///
/// Only used by tests and diagnostics; parsing is deliberately forgiving so a
/// hand-edited or legacy value never crashes the shell.
pub fn parse_command_line(value: &str) -> Option<(PathBuf, bool)> {
    let value = value.trim();
    let (exe, rest) = if let Some(inner) = value.strip_prefix('"') {
        let end = inner.find('"')?;
        (inner[..end].to_string(), &inner[end + 1..])
    } else {
        let mut parts = value.splitn(2, char::is_whitespace);
        let exe = parts.next()?.to_string();
        let rest = parts.next().unwrap_or("");
        (exe, rest)
    };
    if exe.is_empty() {
        return None;
    }
    let autostart = rest
        .split_whitespace()
        .any(|arg| arg.eq_ignore_ascii_case(FLAG) || arg.eq_ignore_ascii_case(LEGACY_FLAG));
    Some((PathBuf::from(exe), autostart))
}

/// Whether this process was launched by the `Run` entry (or by hand with the
/// same flag). Argument matching ignores the leading executable and case.
pub fn is_autostart_start<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| {
        let arg = arg.as_ref();
        arg.eq_ignore_ascii_case(FLAG) || arg.eq_ignore_ascii_case(LEGACY_FLAG)
    })
}

/// Real registry state: is the value present at all (whatever its data)?
#[cfg(windows)]
pub fn is_enabled() -> Result<bool, String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run = match hkcu.open_subkey(RUN_KEY) {
        Ok(run) => run,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    // `get_raw_value` keeps a REG_EXPAND_SZ or a non-string value readable; the
    // switch only cares whether the entry exists.
    match run.get_raw_value(VALUE_NAME) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// Add or remove the per-user autostart entry and return the state the registry
/// ended up in (so the UI never shows an optimistic value).
#[cfg(windows)]
pub fn set_enabled(enabled: bool) -> Result<bool, String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run = match hkcu.open_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE) {
        Ok(run) => run,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => hkcu
            .create_subkey(RUN_KEY)
            .map(|(run, _)| run)
            .map_err(|error| error.to_string())?,
        Err(error) => return Err(error.to_string()),
    };
    if enabled {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        run.set_value(VALUE_NAME, &command_line(&exe))
            .map_err(|error| error.to_string())?;
    } else {
        match run.delete_value(VALUE_NAME) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    is_enabled()
}

#[cfg(not(windows))]
pub fn is_enabled() -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_value_is_quoted_and_carries_the_tray_flag() {
        let value = command_line(Path::new(
            r"C:\Users\Иван\AppData\Local\Svyaz\svyaz-node.exe",
        ));
        assert_eq!(
            value,
            "\"C:\\Users\\Иван\\AppData\\Local\\Svyaz\\svyaz-node.exe\" --autostart"
        );
        assert!(value.starts_with('"'));
        assert!(value.ends_with(" --autostart"));
    }

    #[test]
    fn stored_value_round_trips() {
        let exe = Path::new(r"C:\Program Files\Svyaz\svyaz-node.exe");
        let parsed = parse_command_line(&command_line(exe)).expect("parse");
        assert_eq!(parsed.0, exe);
        assert!(parsed.1);
    }

    #[test]
    fn legacy_and_hand_edited_values_are_understood() {
        let legacy = parse_command_line(r#""D:\apps\svyaz-node.exe" --minimized"#).unwrap();
        assert_eq!(legacy.0, PathBuf::from(r"D:\apps\svyaz-node.exe"));
        assert!(legacy.1);

        let bare = parse_command_line(r#""C:\a b\svyaz-node.exe""#).unwrap();
        assert_eq!(bare.0, PathBuf::from(r"C:\a b\svyaz-node.exe"));
        assert!(!bare.1);

        assert!(parse_command_line("").is_none());
        assert!(parse_command_line("  ").is_none());
        assert!(parse_command_line(r#""C:\unterminated"#).is_none());
    }

    #[test]
    fn launch_flag_is_detected_case_insensitively() {
        let argv = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(is_autostart_start(argv(&[
            r"C:\Svyaz\svyaz-node.exe",
            "--autostart"
        ])));
        // A registry entry written by an older release must still start in the tray.
        assert!(is_autostart_start(argv(&["exe", "--minimized"])));
        assert!(is_autostart_start(argv(&["exe", "--AUTOSTART"])));
        assert!(!is_autostart_start(argv(&[r"C:\Svyaz\svyaz-node.exe"])));
        assert!(!is_autostart_start(argv(&["exe", "--autostart=1"])));
    }

    #[test]
    fn registry_contract_is_stable() {
        // The NSIS hook hardcodes the same three strings; keep them in one place
        // here so a rename shows up in a test instead of orphaned Run entries.
        assert_eq!(VALUE_NAME, "SvyazNode");
        assert_eq!(FLAG, "--autostart");
        assert_eq!(RUN_KEY, "Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    }
}
