// Desktop-only supervisor for the embedded node (stage 1C).
//
// The “создать свой сервер» path runs a real `svyaz-server` process next to the
// client: the node keeps its own SQLite, BlobStore and Ed25519 identity, and the
// client only starts/stops it and shows honest LAN/UPnP reachability. Everything
// here is compiled for desktop targets only (see `mod local_server` in `lib.rs`);
// Android has no business spawning a server and the PWA cannot.
//
// Contract:
//   * config        — `<profile>/local_server.json` (this file is the only state
//                     that survives a client restart; `enabled` means “start the
//                     node again next time”);
//   * setup info    — `<profile>/local-server-setup.json`, written by the server
//                     itself (`--setup-info-file`) and parsed here, never parsed
//                     from console output;
//   * logs          — `<profile>/local-server.log`, append-only, truncated when
//                     it grows past 5 MiB so a forgotten node cannot fill the PC;
//   * binary        — the Tauri sidecar `svyaz-server[.exe]` next to the client,
//                     or `target/{debug,release}/svyaz-server` during development
//                     (also `SVYAZ_SERVER_BIN` for tests and unusual layouts).
//
// The supervisor never holds a mutex across an `.await`: `Child` is moved out of
// the state, awaited on a blocking thread, then the result is written back.

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::Manager;
use tracing::{info, warn};

/// File with the persisted [`LocalServerConfig`], inside the client profile.
pub const CONFIG_FILE: &str = "local_server.json";
/// Machine-readable first-run state written by the node (`--setup-info-file`).
pub const SETUP_FILE: &str = "local-server-setup.json";
/// Append-only node log; the panel links to it when the node refuses to start.
pub const LOG_FILE: &str = "local-server.log";
/// Default data directory, relative to the client profile.
pub const DEFAULT_DATA_DIR: &str = "local-server-data";
/// Default port matches `messeger_shared::DEFAULT_PORT` (dev HTTP/API/WS).
pub const DEFAULT_PORT: u16 = 8088;
/// Default node name of a home node.
pub const DEFAULT_NODE_NAME: &str = "Home node";
/// Sidecar base name (the Windows build appends `.exe`).
pub const SIDECAR_BASE: &str = "svyaz-server";
/// Rotate the log once it grows past this many bytes.
pub const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;
/// How long `start` waits for `GET /api/node/info` before giving up.
const START_HEALTH_TIMEOUT: Duration = Duration::from_secs(12);
/// How long `stop` waits for a graceful exit before killing the process.
/// Windows has no portable graceful signal, so the value is Unix-only.
#[cfg(not(windows))]
const STOP_TIMEOUT: Duration = Duration::from_secs(6);

/// Persisted configuration of the embedded node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct LocalServerConfig {
    /// The user turned the node on; it is started again on the next app launch.
    pub enabled: bool,
    /// Start the client (and the node) at Windows login.
    pub autostart_with_system: bool,
    /// Absolute data directory; empty means [`DEFAULT_DATA_DIR`] in the profile.
    pub data_dir: String,
    pub port: u16,
    pub node_name: String,
    /// Try UPnP on the home router; off by default for a VPS deployment.
    pub upnp_enabled: bool,
    /// Optional manual public address (`http://` or `https://`, no trailing `/`),
    /// e.g. a white IP or a Radmin/Hamachi/Tailscale address.
    #[serde(default)]
    pub public_url: Option<String>,
    pub bridge_upstream_url: Option<String>,
}

impl Default for LocalServerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            autostart_with_system: false,
            data_dir: String::new(),
            port: DEFAULT_PORT,
            node_name: crate::language::text(DEFAULT_NODE_NAME).to_string(),
            upnp_enabled: true,
            public_url: None,
            bridge_upstream_url: None,
        }
    }
}

impl LocalServerConfig {
    /// Defaults bound to a concrete client profile.
    pub fn for_profile(profile: &Path) -> Self {
        Self {
            data_dir: profile
                .join(DEFAULT_DATA_DIR)
                .to_string_lossy()
                .into_owned(),
            ..Self::default()
        }
    }

    /// Fill unset fields (a hand-edited `local_server.json`) and trim text.
    pub fn normalize(&mut self, profile: &Path) {
        if self.data_dir.trim().is_empty() {
            self.data_dir = profile
                .join(DEFAULT_DATA_DIR)
                .to_string_lossy()
                .into_owned();
        }
        if self.node_name.trim().is_empty() {
            self.node_name = crate::language::text(DEFAULT_NODE_NAME).to_string();
        } else {
            let trimmed = self.node_name.trim().to_string();
            self.node_name = trimmed;
        }
        if let Some(raw) = self.public_url.take() {
            let trimmed = raw.trim().trim_end_matches('/').to_string();
            self.public_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        if let Some(raw) = self.bridge_upstream_url.take() {
            let trimmed = raw.trim().to_string();
            self.bridge_upstream_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
    }

    /// Reject values that would make the node fail at startup with a cryptic
    /// error (`port 0`, an empty name, a filesystem root as data dir).
    pub fn validate(&self) -> Result<(), String> {
        if let Some(raw) = &self.public_url {
            messeger_client_core::node_url::node_base(raw).map_err(|e| e.to_string())?;
            if raw.ends_with('/') {
                return Err(crate::language::text(
                    "Remove the trailing / from the external address",
                )
                .to_string());
            }
        }
        if let Some(raw) = &self.bridge_upstream_url {
            if !reqwest::Url::parse(raw).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.path() == "/"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            }) {
                return Err(
                    crate::language::text("Enter a bridge HTTPS address without a path").into(),
                );
            }
        }
        if self.port == 0 {
            return Err(crate::language::text("port must be between 1 and 65535").to_string());
        }
        let name = self.node_name.trim();
        if name.is_empty() {
            return Err(crate::language::text("node name cannot be empty").to_string());
        }
        if name.chars().count() > 64 {
            return Err(crate::language::text("node name exceeds 64 characters").to_string());
        }
        if self.data_dir.trim().is_empty() {
            return Err(crate::language::text("choose a node data directory").to_string());
        }
        Ok(())
    }

    /// Absolute data directory (a relative value resolves against the profile).
    pub fn data_dir_path(&self, profile: &Path) -> PathBuf {
        let raw = self.data_dir.trim();
        if raw.is_empty() {
            return profile.join(DEFAULT_DATA_DIR);
        }
        let path = Path::new(raw);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            profile.join(path)
        }
    }
}

/// Where the server binary lives and whether this install can start a node.
#[derive(Debug, Clone, Serialize)]
pub struct BinaryInfo {
    pub path: Option<String>,
    pub available: bool,
}

/// Last known LAN/UPnP answer (`GET /api/node/local-network`), mirrored here so
/// the panel keeps working while the node is booting.
#[derive(Debug, Clone, Default, Deserialize)]
struct NetworkAnswer {
    #[serde(default)]
    lan_urls: Vec<String>,
    #[serde(default)]
    vpn_urls: Vec<String>,
    #[serde(default)]
    external_url: Option<String>,
    #[serde(default)]
    public_url: Option<String>,
    #[serde(default)]
    reachability: Option<String>,
    #[serde(default)]
    upnp_error: Option<String>,
    #[serde(default)]
    external_ip: Option<String>,
    #[serde(default)]
    bridge_status: String,
    bridge_public_url: Option<String>,
    bridge_error: Option<String>,
}

/// Subset of `/api/node/info` needed by the panel and by the start health check.
#[derive(Debug, Clone, Deserialize)]
struct NodeInfoAnswer {
    node_id: String,
    node_name: String,
    version: String,
    #[serde(default)]
    setup_required: bool,
}

/// Machine-readable first-run file written by `svyaz-server`.
#[derive(Debug, Clone, Deserialize)]
pub struct SetupFile {
    pub url: String,
    pub node_id: String,
    #[serde(default)]
    pub setup_token: Option<String>,
    #[serde(default)]
    pub setup_required: bool,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub version: String,
}

/// Tauri event emitted whenever the supervisor starts/stops/restarts the node.
/// The login screen listens to it for instant updates in addition to polling.
pub const STATUS_CHANGED_EVENT: &str = "local-server-status-changed";

/// Answer of `local_server_status`; the UI renders it as-is.
#[derive(Debug, Clone, Serialize)]
pub struct LocalServerStatus {
    pub available: bool,
    /// `true` for a debug/`cargo run` build where developer hints are allowed.
    pub is_dev_build: bool,
    pub binary_path: Option<String>,
    /// Stable node id derived from `<data_dir>/node_identity.key` even while
    /// the server is stopped (lets the login screen recognise its own node).
    pub local_node_id: Option<String>,
    /// `node_identity.key` or `server.db` already exists in the data directory.
    pub data_dir_initialized: bool,
    /// Non-loopback IPv4 addresses of this PC (LAN plus Radmin/Hamachi/Tailscale
    /// interfaces), used to recognise a pinned LAN/VPN URL while stopped.
    pub local_ips: Vec<String>,
    pub config: LocalServerConfig,
    pub running: bool,
    pub pid: Option<u32>,
    pub uptime_secs: Option<u64>,
    /// `svyaz-node://setup?…` while the node has no administrator.
    pub setup_link: Option<String>,
    pub setup_required: bool,
    pub node_id: Option<String>,
    pub node_name: Option<String>,
    pub node_version: Option<String>,
    pub lan_urls: Vec<String>,
    /// Virtual-LAN addresses (Radmin VPN / Hamachi / Tailscale) reported by the node.
    pub vpn_urls: Vec<String>,
    pub external_url: Option<String>,
    /// Explicit public URL reported by the node (non-loopback only).
    pub public_url: Option<String>,
    /// `lan_only` | `public_upnp` | `cgnat_or_no_upnp`.
    pub reachability: String,
    pub upnp_error: Option<String>,
    pub external_ip: Option<String>,
    pub bridge_status: String,
    pub bridge_public_url: Option<String>,
    pub bridge_error: Option<String>,
    pub data_dir: String,
    pub data_bytes: u64,
    pub log_path: String,
    /// Last lines of `local-server.log`, shown in the pre-login setup modal.
    pub log_tail: Vec<String>,
    pub last_error: Option<String>,
}

impl LocalServerStatus {
    fn stopped(config: LocalServerConfig, profile: &Path, binary: BinaryInfo) -> Self {
        let data_dir = config.data_dir_path(profile);
        let local_node_id = read_local_node_id(&data_dir);
        let data_dir_initialized =
            data_dir.join("node_identity.key").is_file() || data_dir.join("server.db").is_file();
        Self {
            available: binary.available,
            is_dev_build: cfg!(debug_assertions),
            binary_path: binary.path,
            local_node_id,
            data_dir_initialized,
            local_ips: local_ip_strings(),
            running: false,
            pid: None,
            uptime_secs: None,
            setup_link: None,
            setup_required: false,
            node_id: None,
            node_name: None,
            node_version: None,
            lan_urls: Vec::new(),
            vpn_urls: Vec::new(),
            external_url: None,
            public_url: config.public_url.clone(),
            reachability: "lan_only".to_string(),
            upnp_error: None,
            external_ip: None,
            bridge_status: "disabled".into(),
            bridge_public_url: None,
            bridge_error: None,
            data_dir: data_dir.to_string_lossy().into_owned(),
            data_bytes: 0,
            log_path: profile.join(LOG_FILE).to_string_lossy().into_owned(),
            log_tail: Vec::new(),
            last_error: None,
            config,
        }
    }
}

/// Process-wide supervisor state, managed by `run()`.
pub struct LocalServerState {
    profile_dir: PathBuf,
    child: Mutex<Option<Child>>,
    started_at: Mutex<Option<Instant>>,
    last_error: Mutex<Option<String>>,
    /// Data-directory size is cached: walking a media store on every 5 s poll
    /// would be wasteful, and the number does not need to be live to the byte.
    usage: Mutex<Option<(Instant, u64)>>,
}

impl LocalServerState {
    pub fn new(profile_dir: PathBuf) -> Self {
        Self {
            profile_dir,
            child: Mutex::new(None),
            started_at: Mutex::new(None),
            last_error: Mutex::new(None),
            usage: Mutex::new(None),
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// -- config ------------------------------------------------------------------

pub fn config_path(profile: &Path) -> PathBuf {
    profile.join(CONFIG_FILE)
}

/// Read `local_server.json`. A corrupt file never prevents the client from
/// starting: defaults are used and the panel will overwrite it on save.
pub fn load_config(profile: &Path) -> LocalServerConfig {
    let parsed = std::fs::read(config_path(profile))
        .ok()
        .and_then(|raw| serde_json::from_slice::<LocalServerConfig>(&raw).ok());
    match parsed {
        Some(mut config) => {
            config.normalize(profile);
            if config.validate().is_ok() {
                config
            } else {
                LocalServerConfig::for_profile(profile)
            }
        }
        None => LocalServerConfig::for_profile(profile),
    }
}

/// Write the config atomically, owner-readable only on Unix.
pub fn save_config(profile: &Path, config: &LocalServerConfig) -> Result<(), String> {
    let mut config = config.clone();
    config.normalize(profile);
    config.validate()?;
    if let Err(error) = std::fs::create_dir_all(profile) {
        return Err(crate::language::localized!(
            "profile directory: {error}",
            error
        ));
    }
    let json = serde_json::to_vec_pretty(&config)
        .map_err(|error| crate::language::localized!("node configuration: {error}", error))?;
    let path = config_path(profile);
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|error| format!("{}: {error}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(&json)
            .and_then(|_| file.flush())
            .map_err(|error| format!("{}: {error}", tmp.display()))?;
    }
    #[cfg(windows)]
    {
        // Windows `rename` refuses to replace an existing file.
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp, &path).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(())
}

fn mark_enabled(profile: &Path, enabled: bool) {
    let mut config = load_config(profile);
    if config.enabled == enabled {
        return;
    }
    config.enabled = enabled;
    if let Err(error) = save_config(profile, &config) {
        warn!("local server: cannot persist enabled={enabled}: {error}");
    }
}

// -- binary discovery --------------------------------------------------------

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "svyaz-server.exe"
    } else {
        SIDECAR_BASE
    }
}

/// Tauri names a staged sidecar `svyaz-server-<target-triple>[.exe]`. Accept
/// that spelling next to the client as well: dev/`tauri dev` may leave the
/// triple-suffixed file there, while installers drop the suffix.
fn is_sidecar_triple_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    #[cfg(windows)]
    let Some(stem) = name.strip_suffix(".exe") else {
        return false;
    };
    #[cfg(not(windows))]
    let stem = name;
    stem.strip_prefix("svyaz-server-")
        .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains('.'))
}

fn find_sidecar_in_dir(dir: &Path) -> Option<PathBuf> {
    let exact = dir.join(binary_name());
    if exact.is_file() {
        return Some(exact);
    }
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_sidecar_triple_name(path))
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn find_server_binary_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        if let Some(found) = find_sidecar_in_dir(dir) {
            return Some(found);
        }
    }
    None
}

fn binary_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // Installed app: Tauri v2 puts the externalBin sidecar right next
            // to the main executable without the target triple.
            dirs.push(dir.to_path_buf());
            // Tests and `cargo run` start from `target/<profile>/`; a sibling
            // `svyaz-server` is exactly what `cargo build` produces.
            for ancestor in dir.ancestors().take(6) {
                dirs.push(ancestor.join("target").join("debug"));
                dirs.push(ancestor.join("target").join("release"));
            }
        }
    }
    // Last resort during development: the workspace root next to the client.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    dirs.push(manifest.join("binaries"));
    dirs.push(manifest.join("target").join("debug"));
    dirs.push(manifest.join("target").join("release"));
    let mut unique = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if !unique.contains(&dir) {
            unique.push(dir);
        }
    }
    unique
}

/// Find the node executable without relying on the Tauri shell plugin.
///
/// Order matters: an explicit env override (tests, portable install), the
/// sidecar copied next to the client by the installer (plain or target-triple
/// name), then a development checkout's cargo target directory.
pub fn discover_binary() -> BinaryInfo {
    if let Ok(raw) = std::env::var("SVYAZ_SERVER_BIN") {
        let candidate = PathBuf::from(raw.trim());
        if candidate.is_file() {
            return BinaryInfo {
                path: Some(candidate.to_string_lossy().into_owned()),
                available: true,
            };
        }
    }
    match find_server_binary_in(&binary_search_dirs()) {
        Some(candidate) => BinaryInfo {
            path: Some(candidate.to_string_lossy().into_owned()),
            available: true,
        },
        None => BinaryInfo {
            path: None,
            available: false,
        },
    }
}

// -- setup info --------------------------------------------------------------

pub fn setup_path(profile: &Path) -> PathBuf {
    profile.join(SETUP_FILE)
}

/// Read the first-run state file (written by the node, never by the client).
pub fn read_setup_file(profile: &Path) -> Option<SetupFile> {
    let raw = std::fs::read(setup_path(profile)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Rebuild the deep link the server printed. Only a fresh token is used: an
/// already-claimed node has no `setup_token`, so the panel offers “подключиться”.
pub fn setup_link(file: &SetupFile) -> Option<String> {
    messeger_client_core::node_url::node_base(&file.url).ok()?;
    let token = file
        .setup_token
        .as_deref()
        .filter(|token| !token.is_empty())?;
    Some(format!(
        "svyaz-node://setup?url={}&node_id={}&token={}",
        encode_component(&file.url),
        encode_component(&file.node_id),
        encode_component(token)
    ))
}

// -- LAN/UPnP ----------------------------------------------------------------

fn lan_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for target in ["8.8.8.8:80", "1.1.1.1:80"] {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if socket.connect(target).is_err() {
            continue;
        }
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        if let IpAddr::V4(ip) = local.ip() {
            if !ip.is_loopback() && !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

fn base32_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

/// Same commitment as `svyaz-server` (`crates/server/src/node.rs`): read the
/// persisted Ed25519 seed and derive the public `svyaz1…` node id without
/// creating or modifying anything in the data directory.
fn read_local_node_id(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join("node_identity.key")).ok()?;
    let bytes = hex::decode(raw.trim()).ok()?;
    let seed: [u8; 32] = bytes.as_slice().try_into().ok()?;
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let public = signing.verifying_key().to_bytes();
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"svyaz-node-id-v1");
    hasher.update(&public);
    let digest = hasher.finalize();
    let encoded = base32_encode(&digest.as_bytes()[..16]).to_ascii_lowercase();
    Some(format!("svyaz1{encoded}"))
}

#[cfg(unix)]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut current = head;
        while !current.is_null() {
            let ifa = &*current;
            if !ifa.ifa_addr.is_null() {
                let addr = &*ifa.ifa_addr;
                if addr.sa_family as i32 == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
            current = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(windows)]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_SKIP_FRIENDLY_NAME
        | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 15 * 1024;
    let mut buffer: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
    let result = loop {
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            buffer.resize((size as usize).div_ceil(8), 0);
            continue;
        }
        break rc;
    };
    if result != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let mut current = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !current.is_null() {
            let adapter = &*current;
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let entry = &*unicast;
                let sockaddr = entry.Address.lpSockaddr;
                if !sockaddr.is_null() && (*sockaddr).sa_family == AF_INET {
                    let sin = &*sockaddr.cast::<SOCKADDR_IN>();
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
                unicast = entry.Next;
            }
            current = adapter.Next;
        }
    }
    out
}

#[cfg(not(any(unix, windows)))]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    Vec::new()
}

fn local_ip_strings() -> Vec<String> {
    let mut ips = lan_ipv4_addresses();
    for ip in interface_ipv4_addresses() {
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    let mut out = Vec::new();
    for ip in ips {
        if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
            continue;
        }
        let text = ip.to_string();
        if !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

async fn fetch_network(port: u16) -> Option<NetworkAnswer> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1_500))
        .build()
        .ok()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/node/local-network"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<NetworkAnswer>().await.ok()
}

async fn fetch_node_info(port: u16) -> Option<NodeInfoAnswer> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1_500))
        .build()
        .ok()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/node/info"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<NodeInfoAnswer>().await.ok()
}

// -- state helpers -----------------------------------------------------------

fn running_pid(state: &LocalServerState) -> (Option<u32>, Option<String>) {
    let mut guard = lock(&state.child);
    let Some(child) = guard.as_mut() else {
        return (None, None);
    };
    match child.try_wait() {
        Ok(None) => (Some(child.id()), None),
        Ok(Some(status)) => {
            *guard = None;
            *lock(&state.started_at) = None;
            // The process was stopped externally (Task Manager, killed child):
            // the node is simply stopped, not a configuration error. Keep the
            // bar's «остановлен» + «Запустить» state instead of an error badge.
            warn!("local server: process exited ({status})");
            (None, None)
        }
        Err(error) => (Some(child.id()), Some(error.to_string())),
    }
}

fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > 50_000 {
                return total;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn cached_dir_size(state: &LocalServerState, root: &Path) -> u64 {
    {
        let usage = lock(&state.usage);
        if let Some((at, bytes)) = usage.as_ref() {
            if at.elapsed() < Duration::from_secs(30) {
                return *bytes;
            }
        }
    }
    let bytes = dir_size(root);
    *lock(&state.usage) = Some((Instant::now(), bytes));
    bytes
}

fn tail_log(path: &Path) -> Option<String> {
    let lines = read_log_tail(path, 3);
    if lines.is_empty() {
        None
    } else {
        Some(lines.join(" · "))
    }
}

fn read_log_tail(path: &Path, max_lines: usize) -> Vec<String> {
    let Ok(raw) = std::fs::read(path) else {
        return Vec::new();
    };
    let start = raw.len().saturating_sub(8 * 1024);
    let text = String::from_utf8_lossy(&raw[start..]);
    let mut lines: Vec<String> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect();
    if lines.len() > max_lines {
        lines.drain(0..lines.len() - max_lines);
    }
    lines
}

fn rotate_log(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= LOG_ROTATE_BYTES {
        return;
    }
    let old = path.with_extension("log.old");
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::rename(path, &old);
}

// -- status ------------------------------------------------------------------

pub async fn status(state: &LocalServerState) -> Result<LocalServerStatus, String> {
    let profile = state.profile_dir.as_path();
    let config = load_config(profile);
    let binary = discover_binary();
    let mut status = LocalServerStatus::stopped(config.clone(), profile, binary);
    let (pid, wait_error) = running_pid(state);
    if let Some(error) = wait_error {
        *lock(&state.last_error) = Some(error);
    }
    status.running = pid.is_some();
    status.pid = pid;
    status.uptime_secs = if pid.is_some() {
        lock(&state.started_at).map(|at| at.elapsed().as_secs())
    } else {
        None
    };

    let setup = read_setup_file(profile);
    if let Some(file) = setup.as_ref() {
        status.setup_required = file.setup_required && file.setup_token.is_some();
        status.node_id = Some(file.node_id.clone());
        if status.local_node_id.is_none() {
            status.local_node_id = Some(file.node_id.clone());
        }
        status.node_name = Some(file.node_name.clone());
        status.node_version = Some(file.version.clone());
        if !file.url.trim().is_empty() {
            status.lan_urls = vec![file.url.clone()];
        }
    }
    if status.node_id.is_none() {
        status.node_id = status.local_node_id.clone();
    }
    if status.running {
        if let Some(network) = fetch_network(config.port).await {
            if !network.lan_urls.is_empty() {
                status.lan_urls = network.lan_urls;
            }
            status.vpn_urls = network.vpn_urls;
            status.external_url = network.external_url;
            status.public_url = network.public_url;
            status.reachability = network
                .reachability
                .unwrap_or_else(|| "lan_only".to_string());
            status.upnp_error = network.upnp_error;
            status.external_ip = network.external_ip;
            status.bridge_status = network.bridge_status;
            status.bridge_public_url = network.bridge_public_url;
            status.bridge_error = network.bridge_error;
        }
        if status.node_id.is_none() {
            if let Some(info) = fetch_node_info(config.port).await {
                status.node_id = Some(info.node_id);
                status.node_name = Some(info.node_name);
                status.node_version = Some(info.version);
                status.setup_required = info.setup_required;
            }
        }
    }
    let valid_lan = |url: &String| {
        messeger_client_core::node_url::node_base(url).is_ok_and(|base| {
            base.host_str()
                .is_some_and(messeger_client_core::node_url::is_local_or_private_host)
        })
    };
    status.lan_urls.retain(valid_lan);
    if status.lan_urls.is_empty() {
        status.lan_urls = lan_ipv4_addresses()
            .into_iter()
            .map(|ip| format!("http://{ip}:{}", config.port))
            .filter(valid_lan)
            .collect();
    }
    if let Some(mut file) = setup {
        // UPnP may advertise an unusable public HTTP URL. Prefer a secure
        // external endpoint, then fall back to the node's LAN address.
        if let Some(url) = status
            .external_url
            .iter()
            .chain(&status.bridge_public_url)
            .chain(&status.lan_urls)
            .find(|url| messeger_client_core::node_url::node_base(url).is_ok())
        {
            file.url.clone_from(url);
        }
        status.setup_link = setup_link(&file);
    }
    status.data_dir = config.data_dir_path(profile).to_string_lossy().into_owned();
    status.data_bytes = cached_dir_size(state, Path::new(&status.data_dir));
    status.log_tail = read_log_tail(Path::new(&status.log_path), 20);
    status.last_error = lock(&state.last_error).clone();
    Ok(status)
}

// -- start / stop ------------------------------------------------------------

/// Start the node, wait for its signed `/api/node/info`, and keep the process.
/// The tray is refreshed by the command wrappers, not here, so the same
/// function is usable from the background autostart and from tests without an
/// `AppHandle`.
pub async fn start(state: &LocalServerState) -> Result<LocalServerStatus, String> {
    let profile = state.profile_dir.clone();
    let config = load_config(&profile);
    config.validate()?;
    if !discover_binary().available {
        let message = if cfg!(debug_assertions) {
            crate::language::text("svyaz-server not found. Build the node (`cargo build -p messeger-server`) or install the release next to the app.")
                .to_string()
        } else {
            crate::language::text("Bundled server missing from the app directory. Reinstall Svyaz or choose another startup method.")
                .to_string()
        };
        *lock(&state.last_error) = Some(message.clone());
        return Err(message);
    }
    stop(state).await?;

    let data_dir = config.data_dir_path(&profile);
    std::fs::create_dir_all(&data_dir).map_err(|error| {
        crate::language::localized!("data directory {}: {error}", error, data_dir.display())
    })?;
    let log_path = profile.join(LOG_FILE);
    rotate_log(&log_path);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| {
            crate::language::localized!("node log {}: {error}", error, log_path.display())
        })?;
    let log_stderr = log
        .try_clone()
        .map_err(|error| crate::language::localized!("node log: {error}", error))?;
    let binary = discover_binary()
        .path
        .ok_or_else(|| crate::language::text("svyaz-server not found").to_string())?;

    let mut command = Command::new(&binary);
    if let Some(public_url) = &config.public_url {
        command.env("SVYAZ_PUBLIC_URL", public_url);
    }
    if let Some(url) = &config.bridge_upstream_url {
        command
            .env("SVYAZ_BRIDGE_UPSTREAM_URL", url)
            .env("SVYAZ_BRIDGE_CLIENT_ENABLED", "1");
    }
    command
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--bind-host")
        .arg("0.0.0.0")
        .arg("--port")
        .arg(config.port.to_string())
        .arg("--setup-info-file")
        .arg(setup_path(&profile))
        .env(
            "SVYAZ_UPNP_ENABLED",
            if config.upnp_enabled { "1" } else { "0" },
        )
        .env("SVYAZ_NODE_NAME", config.node_name.clone())
        // A home node is invite-only out of the box; the operator opens it in
        // the admin settings after the first administrator exists.
        .env("SVYAZ_REGISTRATION_MODE", "invite_only")
        .env(
            "RUST_LOG",
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_stderr));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A GUI client must not flash a console window for the node.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let child = command.spawn().map_err(|error| {
        crate::language::localized!("could not start {binary}: {error}", binary, error)
    })?;
    info!(
        "local server: started pid={} port={} data={}",
        child.id(),
        config.port,
        data_dir.display()
    );
    *lock(&state.child) = Some(child);
    *lock(&state.started_at) = Some(Instant::now());
    *lock(&state.last_error) = None;
    mark_enabled(&profile, true);

    let deadline = Instant::now() + START_HEALTH_TIMEOUT;
    let mut healthy = false;
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if fetch_node_info(config.port).await.is_some() {
            healthy = true;
            break;
        }
        if running_pid(state).0.is_none() {
            break;
        }
    }
    if !healthy {
        let detail = tail_log(&log_path)
            .unwrap_or_else(|| crate::language::text("log is empty").to_string());
        let _ = stop(state).await;
        let message =
            crate::language::localized!("Node did not respond on port {}. {}", config.port, detail);
        *lock(&state.last_error) = Some(message.clone());
        return Err(message);
    }
    status(state).await
}

/// Stop the node. On Unix asks for `SIGTERM` first so axum can close the
/// listener and SQLite can checkpoint; Windows has no portable graceful signal,
/// so the child is terminated and WAL recovery covers the next start.
pub async fn stop(state: &LocalServerState) -> Result<(), String> {
    let Some(child) = lock(&state.child).take() else {
        *lock(&state.started_at) = None;
        return Ok(());
    };
    mark_enabled(&state.profile_dir, false);
    let pid = child.id();
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status();
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut child = child;
        #[cfg(windows)]
        {
            // No portable graceful signal: terminate and let SQLite recover the
            // WAL on the next start.
            let _ = child.kill();
            let _ = child.wait();
            Ok::<(), String>(())
        }
        #[cfg(not(windows))]
        {
            let deadline = Instant::now() + STOP_TIMEOUT;
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => return Ok(()),
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(error) => {
                        let _ = child.kill();
                        return Err(error.to_string());
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            Ok(())
        }
    })
    .await
    .map_err(|error| crate::language::localized!("stop node: {error}", error))?
    .map_err(|error| crate::language::localized!("stop node: {error}", error))?;
    info!("local server: pid={pid} stopped");
    *lock(&state.started_at) = None;
    Ok(())
}

/// Synchronous stop for `RunEvent::Exit` / the tray quit path, where no async
/// runtime is guaranteed. The caller passes its own grace period: a node that
/// ignores `SIGTERM` must not outlive the client's shutdown deadline.
pub fn stop_on_exit_bounded(app: &tauri::AppHandle, grace: Duration) {
    stop_child(app, grace, false);
}

/// Preserve `enabled` so the updated client starts the user's node again.
pub fn stop_for_update(app: &tauri::AppHandle, grace: Duration) {
    stop_child(app, grace, true);
}

fn stop_child(app: &tauri::AppHandle, grace: Duration, restarting: bool) {
    let _ = grace;
    let Some(state) = app.try_state::<LocalServerState>() else {
        return;
    };
    let Some(mut child) = lock(&state.child).take() else {
        return;
    };
    if !restarting {
        mark_enabled(&state.profile_dir, false);
    }
    // Unix gets a real SIGTERM so axum closes the listener and SQLite
    // checkpoints; the bounded wait keeps a hung server from blocking logout.
    // On Windows the process is terminated immediately and WAL recovery covers
    // the next start (`Child::kill` has no graceful variant).
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status();
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Start on app boot when the user left the node enabled. Called once from
/// `run().setup`; a failure is logged and shown in the panel, never fatal.
pub fn spawn_autostart(app: tauri::AppHandle) {
    let Some(state) = app.try_state::<LocalServerState>() else {
        return;
    };
    let config = load_config(&state.profile_dir);
    if !config.enabled && !config.autostart_with_system {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let state = app.state::<LocalServerState>();
        if let Err(error) = start(&state).await {
            warn!("local server autostart failed: {error}");
        }
        refresh_tray(&app);
        notify_status_changed(&app);
    });
}

/// Notify the login/settings UI that the supervisor state changed. Fire-and-forget:
/// the event is only a hint to re-read `local_server_status`.
fn notify_status_changed(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let _ = app.emit(STATUS_CHANGED_EVENT, ());
}

/// Tray menu line that reports the embedded node (stage 1C). It is its own
/// item because the unread badge already owns the tooltip; two writers to one
/// tooltip would clobber each other.
static NODE_TRAY_ITEM: std::sync::OnceLock<tauri::menu::MenuItem<tauri::Wry>> =
    std::sync::OnceLock::new();

/// Called once from `setup_tray`; the clone updates its own text later.
pub(crate) fn register_tray_item(item: tauri::menu::MenuItem<tauri::Wry>) {
    let _ = NODE_TRAY_ITEM.set(item);
}

fn set_tray_status(state: Option<&str>) {
    let Some(item) = NODE_TRAY_ITEM.get() else {
        return;
    };
    let label = match state {
        Some(state) => crate::language::localized!("My server: {state}", state),
        None => crate::language::text("My server: —").to_string(),
    };
    let _ = item.set_text(label);
}

/// Tray menu row is the always-visible status even in a cold tray.
pub fn refresh_tray(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<LocalServerState>() else {
        return;
    };
    let (pid, _) = running_pid(&state);
    set_tray_status(Some(if pid.is_some() {
        crate::language::text("running")
    } else if discover_binary().available {
        crate::language::text("stopped")
    } else {
        crate::language::text("not found")
    }));
}

/// Tray menu “Запустить мой сервер”: runs in the async runtime so the menu
/// handler never blocks the UI/EventLoop thread.
pub fn spawn_tray_start(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<LocalServerState>() else {
            return;
        };
        if let Err(error) = start(state.inner()).await {
            warn!("local server tray start failed: {error}");
        }
        refresh_tray(&app);
        notify_status_changed(&app);
    });
}

/// Tray menu “Перезапустить мой сервер”: stop + start in the background.
pub fn spawn_tray_restart(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let Some(state) = app.try_state::<LocalServerState>() else {
            return;
        };
        if let Err(error) = restart(state.inner()).await {
            warn!("local server tray restart failed: {error}");
        }
        refresh_tray(&app);
        notify_status_changed(&app);
    });
}

// -- Tauri commands ----------------------------------------------------------

#[tauri::command]
pub async fn local_server_pair(
    state: tauri::State<'_, LocalServerState>,
    action: String,
    value: String,
) -> Result<serde_json::Value, String> {
    use messeger_shared::pairing::{local_url, random_id};
    let profile = state.profile_dir.clone();
    crate::blocking(move || {
        let valid = match action.as_str() {
            "list" => value.is_empty(),
            "create" => local_url(&value),
            "approve" | "reject" | "revoke" => random_id(&value),
            _ => false,
        };
        if !valid {
            return Err(crate::language::text("Check the action and local node address").into());
        }
        let config = load_config(&profile);
        config.validate()?;
        let binary = discover_binary()
            .path
            .ok_or(crate::language::text("svyaz-server not found"))?;
        let mut cmd = Command::new(binary);
        cmd.arg("--data-dir")
            .arg(config.data_dir_path(&profile))
            .arg("--lan-pair-json")
            .arg(&action);
        if action != "list" {
            cmd.arg(value);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        // Never send the invitation to the sidecar log.
        let output = cmd
            .output()
            .map_err(|_| crate::language::text("Could not start node management"))?;
        if !output.status.success() {
            return Err(crate::language::text(
                "Action unavailable. Check node version, expiration and existing links",
            )
            .into());
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|_| crate::language::text("Invalid local node response").into())
    })
    .await
}

#[tauri::command]
pub async fn local_server_status(
    state: tauri::State<'_, LocalServerState>,
) -> Result<LocalServerStatus, String> {
    // The autostart spawn and a manual start may race; status is read-only and
    // always reflects whatever process is currently alive.
    status(state.inner()).await
}

#[tauri::command]
pub async fn local_server_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalServerState>,
) -> Result<LocalServerStatus, String> {
    let result = start(state.inner()).await;
    refresh_tray(&app);
    notify_status_changed(&app);
    result
}

#[tauri::command]
pub async fn local_server_stop(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalServerState>,
) -> Result<LocalServerStatus, String> {
    let state = state.inner();
    stop(state).await?;
    *lock(&state.last_error) = None;
    refresh_tray(&app);
    notify_status_changed(&app);
    status(state).await
}

/// Shared by the “перезапустить” button and by a config change that needs a
/// fresh process (port, data dir, node name, UPnP).
async fn restart(state: &LocalServerState) -> Result<LocalServerStatus, String> {
    stop(state).await?;
    start(state).await
}

#[tauri::command]
pub async fn local_server_restart(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalServerState>,
) -> Result<LocalServerStatus, String> {
    let result = restart(state.inner()).await;
    refresh_tray(&app);
    notify_status_changed(&app);
    result
}

#[tauri::command]
pub async fn local_server_update_config(
    app: tauri::AppHandle,
    state: tauri::State<'_, LocalServerState>,
    config: LocalServerConfig,
) -> Result<LocalServerStatus, String> {
    let state = state.inner();
    let profile = state.profile_dir.clone();
    let previous = load_config(&profile);
    let mut next = config;
    next.normalize(&profile);
    next.validate()?;
    // The switch in this panel owns the per-user Run entry too, so “start with
    // Windows” is not a server-only setting the rest of the app ignores.
    if next.autostart_with_system != previous.autostart_with_system {
        let _ = crate::autostart::set_enabled(next.autostart_with_system);
    }
    save_config(&profile, &next)?;
    let needs_restart = running_pid(state).0.is_some()
        && (previous.port != next.port
            || previous.data_dir != next.data_dir
            || previous.node_name != next.node_name
            || previous.public_url != next.public_url
            || previous.bridge_upstream_url != next.bridge_upstream_url
            || previous.upnp_enabled != next.upnp_enabled);
    if needs_restart {
        let result = restart(state).await;
        refresh_tray(&app);
        notify_status_changed(&app);
        return result;
    }
    notify_status_changed(&app);
    status(state).await
}

#[tauri::command]
pub async fn local_server_pick_data_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |path| {
        let _ = tx.send(path);
    });
    let picked = rx
        .await
        .map_err(|_| crate::language::text("folder picker closed").to_string())?;
    Ok(picked
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_profile(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("svyaz-local-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("profile dir");
        dir
    }

    #[test]
    fn defaults_are_a_home_node_with_upnp() {
        let profile = temp_profile("defaults");
        let config = LocalServerConfig::for_profile(&profile);
        assert!(!config.enabled);
        assert!(!config.autostart_with_system);
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.node_name, crate::language::text(DEFAULT_NODE_NAME));
        assert!(config.upnp_enabled);
        assert_eq!(
            config.data_dir_path(&profile),
            profile.join(DEFAULT_DATA_DIR)
        );
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn missing_fields_fall_back_and_config_round_trips() {
        let profile = temp_profile("round-trip");
        // A hand-edited file that predates a field must not reset the node.
        std::fs::write(config_path(&profile), r#"{"enabled":true,"port":9000}"#)
            .expect("write config");
        let loaded = load_config(&profile);
        assert!(loaded.enabled);
        assert_eq!(loaded.port, 9000);
        assert_eq!(loaded.node_name, crate::language::text(DEFAULT_NODE_NAME));
        assert!(loaded.upnp_enabled);
        save_config(&profile, &loaded).expect("save config");
        assert_eq!(load_config(&profile), loaded);
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn cyrillic_node_name_round_trips_as_utf8() {
        let profile = temp_profile("cyrillic-name");
        let mut config = LocalServerConfig::for_profile(&profile);
        config.node_name = "Домашний узел".to_string();
        save_config(&profile, &config).expect("save config");
        let raw = std::fs::read(config_path(&profile)).expect("config bytes");
        assert!(
            std::str::from_utf8(&raw).is_ok(),
            "config must be valid UTF-8"
        );
        assert!(
            String::from_utf8(raw)
                .expect("utf8")
                .contains("Домашний узел"),
            "node_name must be stored as UTF-8, not CP1252 mojibake"
        );
        assert_eq!(load_config(&profile).node_name, "Домашний узел");
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn invalid_config_is_rejected() {
        let profile = temp_profile("invalid");
        let mut config = LocalServerConfig::for_profile(&profile);
        config.port = 0;
        assert!(config.validate().is_err());

        config = LocalServerConfig::for_profile(&profile);
        config.node_name = "   ".to_string();
        assert!(config.validate().is_err());

        config = LocalServerConfig::for_profile(&profile);
        config.node_name = "у".repeat(65);
        assert!(config.validate().is_err());

        config = LocalServerConfig::for_profile(&profile);
        config.data_dir = String::new();
        assert!(config.validate().is_err());
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn public_url_is_normalized_and_validated() {
        let profile = temp_profile("public-url");
        let mut config = LocalServerConfig::for_profile(&profile);
        assert!(config.public_url.is_none());

        config.public_url = Some(" https://chat.example.org/ ".to_string());
        config.normalize(&profile);
        assert_eq!(
            config.public_url.as_deref(),
            Some("https://chat.example.org")
        );
        assert!(config.validate().is_ok());

        config.public_url = Some("http://203.0.113.7:8088".to_string());
        assert!(config.validate().is_err());
        config.public_url = Some("http://192.168.1.7:8088".to_string());
        assert!(config.validate().is_ok());
        config.public_url = Some("https://26.12.34.56:8088".to_string());
        assert!(
            config.validate().is_ok(),
            "Radmin/Hamachi/Tailscale URLs are allowed"
        );

        for bad in [
            "ftp://chat.example.org",
            "chat.example.org",
            "http://",
            "https://user:pass@example.org",
        ] {
            config.public_url = Some(bad.to_string());
            assert!(config.validate().is_err(), "{bad} must be rejected");
        }

        config.public_url = Some("https://example.org/".to_string());
        assert!(config.validate().is_err(), "raw trailing slash is rejected");
        config.normalize(&profile);
        assert_eq!(config.public_url.as_deref(), Some("https://example.org"));
        assert!(config.validate().is_ok());

        config.public_url = Some("   ".to_string());
        config.normalize(&profile);
        assert!(config.public_url.is_none());

        save_config(&profile, &config).expect("save");
        let raw = std::fs::read_to_string(config_path(&profile)).expect("config json");
        assert!(raw.contains("\"public_url\": null"));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn relative_data_dir_resolves_against_the_profile() {
        let profile = temp_profile("relative");
        let mut config = LocalServerConfig::for_profile(&profile);
        config.data_dir = "node-data".to_string();
        assert_eq!(config.data_dir_path(&profile), profile.join("node-data"));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn setup_link_carries_url_id_and_token() {
        let file = SetupFile {
            url: "http://192.168.1.5:8088".to_string(),
            node_id: "svyaz1abc".to_string(),
            setup_token: Some("abcdefghijkl".to_string()),
            setup_required: true,
            node_name: "Домашний узел".to_string(),
            version: "0.6.2".to_string(),
        };
        let link = setup_link(&file).expect("fresh node has a link");
        assert!(link.starts_with("svyaz-node://setup?"));
        assert!(link.contains("url=http%3A%2F%2F192.168.1.5%3A8088"));
        assert!(link.contains("node_id=svyaz1abc"));
        assert!(link.ends_with("token=abcdefghijkl"));
        let mut public = file.clone();
        public.url = "http://example.org".into();
        assert!(setup_link(&public).is_none());

        let claimed = SetupFile {
            setup_token: None,
            setup_required: false,
            ..file
        };
        assert!(setup_link(&claimed).is_none());
    }

    #[test]
    fn binary_discovery_prefers_the_env_override() {
        let profile = temp_profile("binary");
        let fake = profile.join(binary_name());
        std::fs::write(&fake, b"not a real server").expect("fake binary");
        // The env var is process-wide; this test is the only writer and reads it
        // back immediately, so a serialised cargo test run sees no interference.
        std::env::set_var("SVYAZ_SERVER_BIN", &fake);
        let found = discover_binary();
        std::env::remove_var("SVYAZ_SERVER_BIN");
        assert!(found.available);
        assert_eq!(found.path.as_deref(), Some(fake.to_string_lossy().as_ref()));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn binary_discovery_finds_plain_sidecar_next_to_exe() {
        let dir = temp_profile("sidecar-plain");
        let fake = dir.join(binary_name());
        std::fs::write(&fake, b"not a real server").expect("fake sidecar");
        assert_eq!(find_sidecar_in_dir(&dir), Some(fake));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_discovery_finds_triple_sidecar_and_prefers_plain_name() {
        let dir = temp_profile("sidecar-triple");
        let ext = if cfg!(windows) { ".exe" } else { "" };
        let triple = dir.join(format!("svyaz-server-x86_64-test-triple{ext}"));
        std::fs::write(&triple, b"not a real server").expect("fake triple sidecar");
        assert_eq!(find_sidecar_in_dir(&dir), Some(triple.clone()));

        let plain = dir.join(binary_name());
        std::fs::write(&plain, b"not a real server").expect("fake plain sidecar");
        assert_eq!(
            find_sidecar_in_dir(&dir),
            Some(plain),
            "plain installer name wins"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_triple_sidecar_requires_exe_suffix() {
        assert!(is_sidecar_triple_name(Path::new(
            "svyaz-server-x86_64-pc-windows-msvc.exe"
        )));
        assert!(!is_sidecar_triple_name(Path::new(
            "svyaz-server-x86_64-pc-windows-msvc"
        )));
        assert!(!is_sidecar_triple_name(Path::new("svyaz-server-.exe")));
        assert!(!is_sidecar_triple_name(Path::new("other-tool.exe")));
    }

    #[test]
    fn binary_search_walks_directories_in_order() {
        let first = temp_profile("sidecar-dir-first");
        let second = temp_profile("sidecar-dir-second");
        let fake = second.join(binary_name());
        std::fs::write(&fake, b"not a real server").expect("fake sidecar");
        assert_eq!(
            find_server_binary_in(&[first.clone(), second.clone()]),
            Some(fake)
        );
        assert_eq!(find_server_binary_in(std::slice::from_ref(&first)), None);
        let _ = std::fs::remove_dir_all(&first);
        let _ = std::fs::remove_dir_all(&second);
    }

    #[test]
    fn local_node_identity_and_data_dir_are_recognised_while_stopped() {
        let profile = temp_profile("local-node-id");
        let config = LocalServerConfig::for_profile(&profile);
        let data_dir = config.data_dir_path(&profile);
        std::fs::create_dir_all(&data_dir).expect("data dir");
        assert!(read_local_node_id(&data_dir).is_none());
        std::fs::write(
            data_dir.join("node_identity.key"),
            format!("{}\n", "07".repeat(32)),
        )
        .expect("key file");
        let id = read_local_node_id(&data_dir).expect("derived node id");
        assert_eq!(id.len(), 32, "svyaz1 + 26 base32 chars");
        assert!(id.starts_with("svyaz1"));
        assert!(id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        let status = LocalServerStatus::stopped(
            config,
            &profile,
            BinaryInfo {
                path: None,
                available: false,
            },
        );
        assert!(status.data_dir_initialized);
        assert_eq!(status.local_node_id.as_deref(), Some(id.as_str()));
        assert!(status.node_id.is_none());
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn status_reports_whether_this_is_a_dev_build() {
        let profile = temp_profile("dev-flag");
        let config = LocalServerConfig::for_profile(&profile);
        let status = LocalServerStatus::stopped(
            config,
            &profile,
            BinaryInfo {
                path: None,
                available: false,
            },
        );
        assert_eq!(status.is_dev_build, cfg!(debug_assertions));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn log_rotation_keeps_the_previous_file() {
        let profile = temp_profile("log-rotate");
        let log = profile.join(LOG_FILE);
        std::fs::write(&log, vec![b'x'; (LOG_ROTATE_BYTES + 10) as usize]).expect("big log");
        rotate_log(&log);
        assert!(!log.exists(), "a rotated log is moved aside");
        assert!(log.with_extension("log.old").exists());
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn data_size_walks_the_directory() {
        let profile = temp_profile("usage");
        std::fs::create_dir_all(profile.join("blobs")).expect("blobs");
        std::fs::write(profile.join("blobs/a"), b"12345").expect("a");
        std::fs::write(profile.join("b"), b"123").expect("b");
        assert_eq!(dir_size(&profile), 8);
        let _ = std::fs::remove_dir_all(&profile);
    }

    /// End-to-end supervisor check against the real node binary.
    ///
    /// Ignored by default: it needs a compiled `svyaz-server`, which an ordinary
    /// `cargo test` does not produce. Run it explicitly before a release:
    ///
    /// ```text
    /// cargo build -p messeger-server
    /// $env:SVYAZ_SERVER_BIN = "$env:CARGO_TARGET_DIR\debug\svyaz-server.exe"
    /// cargo test -p messeger-client --lib local_server::tests::smoke -- --ignored
    /// ```
    #[tokio::test]
    #[ignore = "requires a built svyaz-server (set SVYAZ_SERVER_BIN)"]
    async fn smoke_start_health_and_stop() {
        let profile = temp_profile("smoke");
        assert!(
            discover_binary().available,
            "set SVYAZ_SERVER_BIN to a built svyaz-server"
        );
        // Never fight a node the developer already runs on the default port: a
        // bound UDP socket reports a free TCP port often enough for a test.
        let port = {
            let socket = UdpSocket::bind("127.0.0.1:0").expect("free port");
            socket.local_addr().expect("local addr").port()
        };
        let mut config = LocalServerConfig::for_profile(&profile);
        config.port = port;
        config.upnp_enabled = false;
        config.node_name = "Тестовый узел".to_string();
        save_config(&profile, &config).expect("save config");

        let state = LocalServerState::new(profile.clone());
        let started = start(&state).await.expect("node starts");
        assert!(started.running);
        assert!(started.pid.is_some());
        assert!(started.uptime_secs.is_some());
        assert!(
            started
                .node_id
                .as_deref()
                .unwrap_or("")
                .starts_with("svyaz1"),
            "node_id from /api/node/info: {:?}",
            started.node_id
        );
        assert_eq!(started.node_name.as_deref(), Some("Тестовый узел"));
        assert!(started.setup_required, "a fresh node needs its first admin");
        assert!(started
            .setup_link
            .as_deref()
            .unwrap_or("")
            .starts_with("svyaz-node://setup?"));

        // The node itself wrote the machine-readable file the panel reads, and
        // the token in it is the one from the link.
        let file = read_setup_file(&profile).expect("setup info file");
        assert!(file.url.starts_with("http://"), "url: {}", file.url);
        assert!(file.url.ends_with(&format!(":{port}")), "url: {}", file.url);
        assert!(file.setup_token.as_deref().unwrap_or("").len() >= 8);
        assert!(started
            .setup_link
            .unwrap()
            .contains(&file.setup_token.clone().expect("token is in the link")));

        stop(&state).await.expect("node stops");
        let stopped = status(&state).await.expect("status after stop");
        assert!(!stopped.running);
        assert!(stopped.pid.is_none());
        let _ = std::fs::remove_dir_all(&profile);
    }
}
