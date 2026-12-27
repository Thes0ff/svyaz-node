//! Zero-config first start: the bootstrap token, the `svyaz-node://setup` link
//! and the terminal banner with a QR code.
//!
//! Flow:
//!
//! 1. On a node without an administrator [`issue_token`] creates one random
//!    token (32 bytes, base64url) and stores only its SHA-256 in
//!    `setup_tokens`, valid for [`SETUP_TOKEN_TTL_MS`].
//! 2. The server prints the link and the QR code to the console; the operator
//!    scans it (or pastes it) in the client.
//! 3. `POST /api/setup/claim` redeems it exactly once and creates the node
//!    administrator; from then on no new token can be issued.
//!
//! Use a private terminal, one-shot input or the sidecar's protected setup file.
//! Neither the service log nor the database should ever contain the plaintext.

use std::io::IsTerminal;
use std::path::Path;

use messeger_shared::{SERVER_VERSION, SETUP_DEEP_LINK_PREFIX};
use serde::{Deserialize, Serialize};

use crate::db::{Db, DbResult};
use crate::node::{render_qr_terminal, NodeIdentity};
use crate::{security, ServerConfig};

/// Server-side language selection. Unknown or absent values safely fall back to
/// English; Russian is opt-in for operator-facing setup output and push alerts.
pub fn language_is_russian() -> bool {
    std::env::var("SVYAZ_LANG")
        .or_else(|_| std::env::var("LC_ALL"))
        .or_else(|_| std::env::var("LANG"))
        .ok()
        .is_some_and(|language| language.to_ascii_lowercase().starts_with("ru"))
}

/// Lifetime of the bootstrap link.
pub const SETUP_TOKEN_TTL_MS: i64 = 60 * 60 * 1000;

/// Entropy of the bootstrap token (32 random bytes → 43 base64url chars).
pub const SETUP_TOKEN_BYTES: usize = 32;

/// Issue a fresh bootstrap token, or `None` when the node is already set up.
///
/// Every call invalidates the previous unused token: only the link printed last
/// is valid. The plaintext is returned; the database keeps just the hash.
pub fn issue_token(db: &Db, now: i64) -> DbResult<Option<String>> {
    issue(db, now, None)
}

fn read_token(input: impl std::io::Read) -> anyhow::Result<String> {
    use std::io::{BufRead, BufReader};
    let mut token = zeroize::Zeroizing::new(String::new());
    BufReader::new(input.take(67)).read_line(&mut token)?;
    let value = token.trim_end_matches(['\r', '\n']);
    anyhow::ensure!(
        token.len() <= 66 && value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "setup: expected 32 random bytes in hex"
    );
    Ok(value.to_owned())
}

#[cfg(unix)]
fn consume_file(path: &Path) -> anyhow::Result<String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = input.metadata()?;
    anyhow::ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o7777 == 0o600
            && meta.uid() == unsafe { libc::geteuid() },
        "setup: expected owner-only regular file (0600)"
    );
    std::fs::remove_file(path)?;
    read_token(input)
}

pub fn issue_configured(db: &Db, config: &ServerConfig) -> anyhow::Result<Option<String>> {
    if db.has_server_admin()? {
        return Ok(None);
    }
    let supplied = if config.setup_info_file.is_some() {
        // The sidecar always generates its own secret inside the profile.
        None
    } else if config.setup_stdin {
        Some(read_token(std::io::stdin().lock())?)
    } else if let Some(path) = std::env::var_os("SVYAZ_SETUP_TOKEN_FILE") {
        #[cfg(unix)]
        {
            Some(consume_file(Path::new(&path))?)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            anyhow::bail!("setup: use --setup-stdin on this platform")
        }
    } else {
        None
    };
    Ok(issue(db, messeger_shared::now_ms(), supplied)?)
}

fn issue(db: &Db, now: i64, supplied: Option<String>) -> DbResult<Option<String>> {
    if db.has_server_admin()? {
        return Ok(None);
    }
    let token = supplied.unwrap_or_else(|| security::random_token(SETUP_TOKEN_BYTES));
    let hash = security::sha256_hex(&token);
    db.replace_setup_token(&hash, now, now + SETUP_TOKEN_TTL_MS)?;
    Ok(Some(token))
}

/// `svyaz-node://setup?url=<base_url>&node_id=<node_id>&token=<token>`.
pub fn setup_link(base_url: &str, node_id: &str, token: &str) -> String {
    format!(
        "{SETUP_DEEP_LINK_PREFIX}?url={}&node_id={}&token={}",
        encode_component(base_url),
        encode_component(node_id),
        encode_component(token),
    )
}

/// Machine-readable first-run state for the desktop sidecar.
///
/// The laptop client starts `svyaz-server --setup-info-file <PATH>` and reads
/// this JSON instead of scraping the ASCII QR code. The file lives in the
/// client profile, is written with `0600` on Unix, and is rewritten without a
/// token (never deleted on Windows while the client may still read it) as soon
/// as the administrator is created.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupInfo {
    /// Base URL phones/clients should use (LAN IP for the embedded node).
    pub url: String,
    pub node_id: String,
    /// One-time bootstrap token; `None` once the node has an administrator.
    pub setup_token: Option<String>,
    pub setup_required: bool,
    pub node_name: String,
    pub version: String,
}

impl SetupInfo {
    pub fn new(base_url: &str, node: &NodeIdentity, node_name: &str, token: Option<&str>) -> Self {
        Self {
            url: base_url.to_string(),
            node_id: node.node_id(),
            setup_token: token.map(str::to_string),
            setup_required: token.is_some(),
            node_name: node_name.to_string(),
            version: SERVER_VERSION.to_string(),
        }
    }
}

/// Write the setup state atomically (`tmp` → `rename`) with owner-only access.
///
/// A partial file would make the desktop wizard show a corrupt link, and a
/// world-readable one would leak the one-time token to other users of the PC.
pub fn write_setup_info_file(path: &Path, info: &SetupInfo) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_vec_pretty(info)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, &json)?;
        std::io::Write::flush(&mut file)?;
    }
    // `rename` replaces the target atomically on Unix. Windows refuses to
    // replace an existing file, so the old copy is removed first; the client
    // tolerates a missing file for the instant between the two calls.
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Refresh the file described by `config.setup_info_file`, if the operator
/// asked for one. Errors are logged by the caller, never fatal: a node must
/// still start when the profile directory is read-only.
pub fn refresh_setup_info_file(
    config: &ServerConfig,
    node: &NodeIdentity,
    token: Option<&str>,
) -> std::io::Result<Option<std::path::PathBuf>> {
    let Some(path) = config.setup_info_file.as_deref() else {
        return Ok(None);
    };
    let base_url = resolve_base_url(config);
    let info = SetupInfo::new(&base_url, node, &config.node_name, token);
    write_setup_info_file(path, &info)?;
    Ok(Some(path.to_path_buf()))
}

/// Base URL advertised in the setup link and in the console banner.
///
/// An explicit public URL (`SVYAZ_PUBLIC_URL`, `MESSEGER_PUBLIC_URL`) wins: the
/// operator already knows the domain and the TLS front. Otherwise the URL is
/// derived from the real listening socket — a wildcard bind advertises the
/// first LAN IPv4 so a phone on the same Wi-Fi can reach the node by IP.
pub fn resolve_base_url(config: &ServerConfig) -> String {
    if let Some(url) = usable_public_url(&config.public_url) {
        return url;
    }
    let port = config.port;
    if !crate::is_wildcard_bind(&config.bind) {
        if let Ok(ip) = config.bind.parse::<std::net::IpAddr>() {
            if !ip.is_loopback() && !ip.is_unspecified() {
                return format!("http://{ip}:{port}");
            }
        }
    } else if let Some(ip) = crate::lan_ipv4_addresses().into_iter().next() {
        return format!("http://{ip}:{port}");
    }
    format!("http://127.0.0.1:{port}")
}

/// The configured public URL when it is usable from another device.
fn usable_public_url(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('/');
    let host = url_host(raw)?;
    if host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if ip.is_loopback() || ip.is_unspecified() {
            return None;
        }
    }
    Some(raw.to_string())
}

/// Hint printed under the QR when the advertised address is only reachable on
/// the local network (or inside the Docker network). A phone on mobile data and
/// a client in another container cannot open such a link, so the operator needs
/// to pin the public address explicitly.
pub const AUTO_ADDRESS_HINT: &str = concat!(
    " Внимание: адрес определён автоматически и доступен только\n",
    " в этой сети. Для подключения из интернета или из Docker задайте\n",
    " SVYAZ_PUBLIC_URL=https://ваш-домен и выполните\n",
    " svyaz-server --print-setup.",
);

const AUTO_ADDRESS_HINT_EN: &str = concat!(
    " Warning: this address was detected automatically and is only reachable\n",
    " on this network. For internet or Docker access, set\n",
    " SVYAZ_PUBLIC_URL=https://your-domain and run\n",
    " svyaz-server --print-setup.",
);

/// `Some(hint)` whenever the setup link could be useless for a remote client:
/// `SVYAZ_PUBLIC_URL` was not set explicitly, or the resolved URL still points at
/// a loopback/private/container address.
pub fn banner_hint(config: &ServerConfig, base_url: &str) -> Option<&'static str> {
    let explicit = usable_public_url(&config.public_url).is_some();
    if explicit && host_is_public(base_url) {
        None
    } else {
        Some(if language_is_russian() {
            AUTO_ADDRESS_HINT
        } else {
            AUTO_ADDRESS_HINT_EN
        })
    }
}

pub(crate) fn host_is_public(base_url: &str) -> bool {
    match url_host(base_url) {
        Some(host) => !is_private_host(host),
        None => false,
    }
}

/// Loopback, RFC 1918, link-local, container and `.local` addresses. A real DNS
/// name is assumed to resolve from the internet.
fn is_private_host(host: &str) -> bool {
    let host = host.trim().trim_matches(|c| c == '[' || c == ']');
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || ip.is_unspecified() || ip.is_link_local()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback()
                || ip.is_unspecified()
                // fe80::/10 link-local
                || (first & 0xffc0) == 0xfe80
                // fc00::/7 unique local (including Docker's fd00::/8)
                || (first & 0xfe00) == 0xfc00
        }
        Err(_) => false,
    }
}

/// Host part of `http(s)://host[:port][/path]`, IPv6 brackets stripped.
fn url_host(raw: &str) -> Option<&str> {
    let rest = raw
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw.trim().strip_prefix("http://"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = match authority.strip_prefix('[') {
        // `[fe80::1]:8443`
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => authority.split(':').next().unwrap_or(authority),
    };
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// Print the first-run banner: node identity, setup link and the QR code.
///
/// Uses `println!` on purpose — the QR must reach the console even when the
/// operator runs with `RUST_LOG=error`, and it must not be wrapped by the
/// tracing formatter. `hint` ([`banner_hint`]) is printed right under the code.
pub fn print_banner(
    node_name: &str,
    node: &NodeIdentity,
    base_url: &str,
    link: &str,
    hint: Option<&str>,
) {
    let ru = language_is_russian();
    let rule = "─".repeat(58);
    println!();
    println!("{rule}");
    if ru {
        println!(" Узел «{node_name}» ещё не настроен");
    } else {
        println!(" Node ‘{node_name}’ is not configured yet");
    }
    println!(" Node ID  : {}", node.node_id());
    if ru {
        println!(" Отпечаток: {}", node.fingerprint());
        println!(" Адрес    : {base_url}");
        println!(" Ссылка   : {link}");
    } else {
        println!(" Fingerprint: {}", node.fingerprint());
        println!(" Address    : {base_url}");
        println!(" Link       : {link}");
    }
    println!();
    print_qr(link);
    if let Some(hint) = hint {
        println!("{hint}");
        println!();
    }
    if ru {
        println!(" Откройте приложение «Связь», отсканируйте код");
        println!(" или вставьте ссылку целиком.");
        println!(" Ссылка действует 60 минут и закрывается сразу после");
        println!(" создания администратора.");
    } else {
        println!(" Open Svyaz and scan the code, or paste the full link.");
        println!(" The link is valid for 60 minutes and expires after");
        println!(" the administrator account is created.");
    }
    println!("{rule}");
    println!();
}

/// Print the QR with an explicit black-on-white palette when stdout is a real
/// terminal (a dark theme would otherwise invert the symbol), and as plain
/// blocks when the output is redirected to a log.
fn print_qr(link: &str) {
    let Some(art) = render_qr_terminal(link) else {
        println!(" (QR-код не сформирован — воспользуйтесь ссылкой выше)");
        return;
    };
    let color = std::io::stdout().is_terminal();
    for line in art.lines() {
        if color {
            println!("\x1b[30;107m{line}\x1b[0m");
        } else {
            println!("{line}");
        }
    }
}

/// Percent-encode everything outside the unreserved set so the link survives a
/// copy-paste and a QR scan unchanged.
fn encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Console text of the `--print-setup` subcommand when the node is already set
/// up: no token is issued for a node that has an administrator.
pub fn already_setup_message() -> &'static str {
    if language_is_russian() {
        "Узел уже настроен: администратор создан, ссылка настройки больше не нужна."
    } else {
        "Node is already configured: an administrator exists, so no setup link is needed."
    }
}

/// Terminal block for a node that needs setup but whose token could not be
/// persisted (e.g. a read-only data dir).
pub fn token_error_message(error: &dyn std::fmt::Display) -> String {
    if language_is_russian() {
        format!("Не удалось подготовить ссылку настройки: {error}")
    } else {
        format!("Could not prepare setup link: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_round_trips_through_percent_encoding() {
        let link = setup_link(
            "http://192.0.2.10:8443",
            "svyaz1abcdefghijklmnopqrstuvwxyz",
            "abc-DEF_123",
        );
        assert_eq!(
            link,
            "svyaz-node://setup?url=http%3A%2F%2F192.0.2.10%3A8443\
             &node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token=abc-DEF_123"
        );
        assert!(link.starts_with(messeger_shared::SETUP_DEEP_LINK_PREFIX));
    }

    #[test]
    fn public_url_is_used_only_when_reachable() {
        let loopback = ServerConfig {
            public_url: "http://127.0.0.1:8088".to_string(),
            bind: "127.0.0.1".to_string(),
            port: 8088,
            ..ServerConfig::default()
        };
        let public = ServerConfig {
            public_url: "https://chat.example.org".to_string(),
            ..loopback.clone()
        };
        assert_eq!(resolve_base_url(&public), "https://chat.example.org");
        assert_eq!(resolve_base_url(&loopback), "http://127.0.0.1:8088");
        // An explicit bind address is advertised as is.
        let bound = ServerConfig {
            bind: "192.0.2.5".to_string(),
            ..loopback
        };
        assert_eq!(resolve_base_url(&bound), "http://192.0.2.5:8088");
    }

    #[test]
    fn banner_hints_when_the_address_is_only_local() {
        let local = ServerConfig {
            public_url: "http://127.0.0.1:8443".to_string(),
            bind: "127.0.0.1".to_string(),
            port: 8443,
            ..ServerConfig::default()
        };
        let base = resolve_base_url(&local);
        assert_eq!(base, "http://127.0.0.1:8443");
        let hint = if language_is_russian() {
            AUTO_ADDRESS_HINT
        } else {
            AUTO_ADDRESS_HINT_EN
        };
        assert_eq!(banner_hint(&local, &base), Some(hint));

        // A Docker bridge address is private as well: the published port alone
        // does not make the container-side IP reachable from outside.
        let container = ServerConfig {
            bind: "172.17.0.2".to_string(),
            ..local.clone()
        };
        let base = resolve_base_url(&container);
        assert_eq!(base, "http://172.17.0.2:8443");
        assert_eq!(banner_hint(&container, &base), Some(hint));

        // An explicit public URL (`SVYAZ_PUBLIC_URL`) is trusted and removes the
        // hint; the link is built from it.
        let public = ServerConfig {
            public_url: "https://chat.example.com".to_string(),
            ..local
        };
        let base = resolve_base_url(&public);
        assert_eq!(base, "https://chat.example.com");
        assert_eq!(banner_hint(&public, &base), None);
        assert_eq!(
            setup_link(&base, "svyaz1abcdefghijklmnopqrstuvwxyz", "tok"),
            "svyaz-node://setup?url=https%3A%2F%2Fchat.example.com\
             &node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token=tok"
        );

        // Host classification: loopback, RFC 1918, link-local, container and
        // zero-config names are private; a real IP/domain is not.
        for host in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "169.254.1.1",
            "0.0.0.0",
            "localhost",
            "node.local",
            "::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_private_host(host), "{host} must be private");
        }
        for host in ["203.0.113.10", "chat.example.com", "svyaz.example"] {
            assert!(!is_private_host(host), "{host} must be public");
        }
    }

    #[test]
    fn supplied_token_is_single_use() {
        let db = Db::open_in_memory().unwrap();
        assert!(read_token(&b"short"[..]).is_err());
        let input = security::sha256_hex(&security::random_token(32));
        let token = read_token(input.as_bytes()).unwrap();
        issue(&db, 1, Some(token)).unwrap();
        let hash = security::sha256_hex(&input);
        assert!(db.claim_setup("", "admin", None, "hash", None, 2).is_err());
        db.claim_setup(&hash, "admin", None, "hash", None, 2)
            .unwrap();
        assert!(db
            .claim_setup(&hash, "other", None, "hash", None, 3)
            .is_err());
        assert!(issue_token(&db, 4).unwrap().is_none());
    }

    #[test]
    fn token_is_issued_once_and_stored_hashed() {
        let db = Db::open_in_memory().unwrap();
        let now = 1_700_000_000_000;
        let token = issue_token(&db, now).unwrap().expect("fresh node");
        assert_eq!(token.len(), 43, "32 bytes base64url");
        let hash = security::sha256_hex(&token);
        assert!(db.setup_token_problem(&hash, now).unwrap().is_none());
        // A second call rotates the token: the old link stops working.
        let rotated = issue_token(&db, now).unwrap().expect("still no admin");
        assert_ne!(rotated, token);
        assert_eq!(
            db.setup_token_problem(&hash, now).unwrap(),
            Some("setup_token_invalid")
        );
    }

    #[test]
    fn expired_token_is_rejected() {
        let db = Db::open_in_memory().unwrap();
        let now = 1_700_000_000_000;
        let token = issue_token(&db, now).unwrap().unwrap();
        let hash = security::sha256_hex(&token);
        let later = now + SETUP_TOKEN_TTL_MS + 1;
        assert_eq!(
            db.setup_token_problem(&hash, later).unwrap(),
            Some("setup_token_expired")
        );
    }
}
