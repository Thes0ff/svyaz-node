//! Svyaz node server: auth, chat routing and encrypted media storage.
//!
//! `blobs/` holds encrypted files under the node's retention policy. The
//! separate `media_retention_days` limit can also apply in `forever` mode.
//! `tmp_relay/` is for temporary chunks.

pub mod api;
pub mod apns;
pub mod auth;
pub mod blob_store;
pub mod bridge;
pub mod call;
pub mod callpush;
pub mod community;
pub mod db;
pub mod download_page;
pub mod dpi;
pub mod fcm;
pub mod fed_calls;
pub mod federation;
mod lan_mdns;
pub mod media;
pub mod network;
pub mod node;
pub mod perk;
pub mod policies;
pub mod relay;
pub mod security;
pub mod setup;
pub mod webpush;
pub mod ws;

use anyhow::{Context, Result};
use call::CallManager;
use db::Db;
use relay::RelayStore;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::{info, warn};
use ws::Hub;

/// Default public name of a fresh node (`SVYAZ_NODE_NAME` overrides it).
pub const DEFAULT_NODE_NAME: &str = "Узел Связь";

/// Default manifest location checked by `GET /api/admin/update-check`.
/// `SVYAZ_UPDATE_FEED_URL` overrides it; forks point it at their own releases.
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://github.com/Thes0ff/svyaz-node/releases/latest/download/latest.json";

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub bind: String,
    pub port: u16,
    /// How long an unclaimed relay blob lives, in seconds.
    pub ttl_secs: i64,
    pub gc_interval_secs: u64,
    /// Unanswered calls are ended after this many seconds (`0` disables).
    pub call_ring_timeout_secs: u64,
    /// Whether registration requires an invite code. On by default: a
    /// consumer deployment is invite-only after first-admin setup.
    pub require_invite: bool,
    /// Only for legacy integration fixtures. Never loaded from env or CLI.
    #[doc(hidden)]
    pub test_open_bootstrap: bool,
    pub setup_stdin: bool,
    /// Public name of this node (`SVYAZ_NODE_NAME`), shown in the first-run
    /// banner and published at `GET /api/node/info`.
    pub node_name: String,
    /// Public base URL printed in invite links, e.g. `https://chat.example`.
    pub public_url: String,
    /// Dev escape hatch: allow registration without an invite even when the
    /// server normally requires one (e.g. to create the first admin).
    pub bootstrap_invite: bool,
    /// Attempts allowed per key inside [`auth_rate_limit_window_secs`].
    pub auth_rate_limit_max: u32,
    pub auth_rate_limit_window_secs: u64,
    /// Upper bound of concurrent Argon2 hashes. Each hash needs ~19 MiB, so a
    /// login burst must never fan out over every request (this is what pushed
    /// the 1 vCPU / 957 MiB relay into swap).
    pub argon2_concurrency: usize,
    /// Largest ordinary JSON request body. Media and release uploads set their
    /// own (much larger) limits per route.
    pub json_body_limit_bytes: usize,
    /// STUN URLs handed to clients for calls.
    pub stun_urls: Vec<String>,
    /// TURN URLs handed to clients for calls.
    pub turn_urls: Vec<String>,
    /// Shared secret for coturn `use-auth-secret`.
    pub turn_secret: Option<String>,
    /// Optional static TURN credentials when no shared secret is configured.
    pub turn_username: Option<String>,
    pub turn_password: Option<String>,
    /// Self-hosted update channel directory (`manifest.json` + installers).
    /// Defaults to `<data_dir>/releases` when the env var is not set.
    pub releases_dir: PathBuf,
    /// Blind APNs delivery for iOS. `None` disables it completely.
    pub apns: Option<apns::ApnsConfig>,
    /// Firebase Cloud Messaging for Android (`SVYAZ_FCM_SERVICE_ACCOUNT_PATH`).
    /// None disables it; the server still starts normally.
    pub fcm: Option<fcm::FcmConfig>,
    /// Web Push schedule of an incoming call, ms after the start (empty =
    /// the default 0, 5000, 10000).
    pub call_push_schedule_ms: Vec<u64>,
    /// Built PWA directory (`MESSEGER_WEB_DIR`). `None` = the relay does not
    /// serve a web client at all.
    pub web_dir: Option<PathBuf>,
    /// Adaptive QUIC listener (`DPI_UDP_LISTEN`, e.g. `0.0.0.0:8443`). `None`
    /// leaves the adaptive UDP transport completely off.
    pub dpi_udp_listen: Option<String>,
    /// Static transport PSK (`DPI_TRANSPORT_KEY`, 64 hex chars). When unset a
    /// key is generated once and persisted in `<data_dir>/dpi_transport.key`.
    pub dpi_transport_key: Option<String>,
    /// Port advertised in `/api/transport` (defaults to the bound UDP port; use
    /// it when UDP is forwarded through a NAT).
    pub dpi_public_port: Option<u16>,
    /// Host advertised in `/api/transport` (defaults to the `public_url` host).
    pub dpi_public_host: Option<String>,
    /// Create/keep the built-in «Объявления узла» channel and enroll every
    /// account automatically (`SVYAZ_ANNOUNCEMENTS_ENABLED`, default on). Tests
    /// that count chats turn it off.
    pub official_channel: bool,
    /// Usernames granted `admin` in the built-in channel (`OFFICIAL_CHANNEL_ADMINS`).
    pub official_channel_admins: Vec<String>,
    /// Super-admins (`SUPER_ADMIN_USERNAMES`): accounts that automatically get
    /// `admin` in the official channel and are treated as administrators by
    /// every future admin/moderator feature. Case-insensitive. Empty by
    /// default: a self-hosted node must not ship with someone else's account
    /// pre-promoted.
    pub super_admin_usernames: Vec<String>,
    /// Embedded STUN/TURN relay (`TURN_ENABLED`). Off by default; the embedded
    /// relay is the supported production setup and external coturn is optional.
    pub turn_enabled: bool,
    /// UDP address the embedded relay binds (`TURN_BIND_ADDR`).
    pub turn_bind_addr: String,
    /// Public IP advertised in `XOR-RELAYED-ADDRESS` and the `turn:` URLs
    /// (`TURN_PUBLIC_IP`). Defaults to the bound address.
    pub turn_public_ip: Option<String>,
    /// TURN realm (`TURN_REALM`). Defaults to the `public_url` host.
    pub turn_realm: String,
    /// Shared secret of the embedded relay (`TURN_SECRET`). When unset a secret
    /// is generated once and persisted in `<data_dir>/turn_secret`.
    pub turn_secret_embedded: Option<String>,
    /// UDP relay port range (`TURN_RELAY_PORT_MIN`/`MAX`).
    pub turn_relay_port_min: u16,
    pub turn_relay_port_max: u16,
    /// WebRTC SFU UDP address (`SFU_BIND_ADDR`). `None`/empty disables them.
    pub sfu_bind_addr: Option<String>,
    /// True when `SFU_BIND_ADDR` was supplied by the operator; keeps that
    /// choice even when the HTTP API is bound to loopback.
    pub sfu_bind_explicit: bool,
    /// Public IP advertised by the SFU in ICE candidates (`SFU_PUBLIC_IP`).
    pub sfu_public_ip: Option<String>,
    /// Devices allowed in one group call (`SFU_MAX_PARTICIPANTS`).
    pub sfu_max_participants: usize,
    /// Server-to-server federation policy (`SVYAZ_FEDERATION_MODE`): `off`
    /// (default), `allowlist` or `open`.
    pub federation_mode: federation::FederationMode,
    /// Dev/test escape hatch: allow S2S requests to loopback/RFC1918 hosts
    /// (`SVYAZ_FEDERATION_ALLOW_PRIVATE_NET=1`). Never enable it in production.
    pub federation_allow_private_net: bool,
    /// Base of the exponential outbox retry (tests set it to ~100 ms).
    pub federation_outbox_retry_base_ms: u64,
    /// Attempts before a queued event is marked `dead`.
    pub federation_outbox_max_attempts: i64,
    /// Opt-in server-side ratchet delivery and downgrade guards
    /// (`SVYAZ_E2EE_RATCHET=1`). Off until PR 5/6 integration is enabled.
    pub e2ee_ratchet_enabled: bool,
    /// Stage 2C: publish this node's discoverable accounts to the cross-node
    /// nickname directory (`SVYAZ_DIRECTORY_PUBLIC`, default off). The runtime
    /// value lives in `node_settings` and can be toggled by an administrator.
    pub directory_public: bool,
    /// How often the background worker gossips peer directories, seconds.
    pub directory_sync_interval_secs: u64,
    /// Lifetime of one cached directory record, seconds (default 24 h).
    pub directory_ttl_secs: i64,
    /// Hard cap of cached directory rows; the oldest expire out first.
    pub directory_cache_max: i64,
    /// Leading zero bits a first-contact proof of work must have.
    pub pow_difficulty_bits: u32,
    /// Stage 2D: how long encrypted media stays on this node
    /// (`SVYAZ_MEDIA_RETENTION_MODE`): `max_disk_gb` (default), `ttl_days` or
    /// `forever`. Runtime overrides live in `node_settings`.
    pub media_retention: relay::RetentionPolicy,
    /// Stage 1C: optional machine-readable first-run file
    /// (`--setup-info-file`). The desktop sidecar reads it instead of parsing
    /// the ASCII QR code.
    pub setup_info_file: Option<PathBuf>,
    /// Stage 1C: try to open HTTP/TURN/SFU ports through the home router with
    /// UPnP (`SVYAZ_UPNP_ENABLED`). Off for a normal VPS; the desktop sidecar
    /// turns it on for a home PC.
    pub upnp_enabled: bool,
    pub bridge: bridge::Settings,
    /// Stage 6: URL of the `latest.json` manifest for the node update check
    /// (`SVYAZ_UPDATE_FEED_URL`). `None` disables the admin check.
    pub update_feed_url: Option<String>,
    /// Test-only escape hatch: allow `http://` and loopback/private addresses
    /// for the update feed so a local mock server can be used. Never enable in
    /// production.
    pub update_allow_private_net: bool,
    pub developer_feedback_receiver_enabled: bool,
    pub developer_feedback_allowed_key_ids: Vec<String>,
    pub developer_feedback_reader_user_ids: Vec<String>,
    /// Optional PWA connect-src destination. The server never contacts it.
    pub developer_feedback_url: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./svyaz-data"),
            // Listen on every interface so a phone in the same Wi-Fi network (or an
            // emulator, or `adb reverse`) can reach the relay. Override with
            // `MESSENGER_BIND=127.0.0.1` for a loopback-only server.
            bind: "0.0.0.0".to_string(),
            port: messeger_shared::DEFAULT_PORT,
            ttl_secs: messeger_shared::RELAY_TTL_SECS,
            gc_interval_secs: messeger_shared::RELAY_GC_INTERVAL_SECS,
            call_ring_timeout_secs: messeger_shared::CALL_RING_TIMEOUT_SECS,
            require_invite: true,
            node_name: if setup::language_is_russian() {
                DEFAULT_NODE_NAME
            } else {
                "Svyaz node"
            }
            .to_string(),
            bootstrap_invite: false,
            test_open_bootstrap: false,
            setup_stdin: false,
            public_url: format!("http://127.0.0.1:{}", messeger_shared::DEFAULT_PORT),
            auth_rate_limit_max: 10,
            auth_rate_limit_window_secs: 60,
            argon2_concurrency: default_argon2_concurrency(),
            json_body_limit_bytes: 512 * 1024,
            stun_urls: Vec::new(),
            turn_urls: Vec::new(),
            turn_secret: None,
            turn_username: None,
            turn_password: None,
            releases_dir: PathBuf::new(),
            apns: None,
            fcm: None,
            call_push_schedule_ms: Vec::new(),
            web_dir: None,
            dpi_udp_listen: None,
            dpi_transport_key: None,
            dpi_public_port: None,
            dpi_public_host: None,
            official_channel: true,
            official_channel_admins: Vec::new(),
            super_admin_usernames: Vec::new(),
            turn_enabled: false,
            turn_bind_addr: format!("0.0.0.0:{}", messeger_shared::DEFAULT_TURN_PORT),
            turn_public_ip: None,
            turn_realm: "svyaz".to_string(),
            turn_secret_embedded: None,
            turn_relay_port_min: messeger_shared::DEFAULT_TURN_RELAY_PORT_MIN,
            turn_relay_port_max: messeger_shared::DEFAULT_TURN_RELAY_PORT_MAX,
            sfu_bind_addr: Some(format!("0.0.0.0:{}", messeger_shared::DEFAULT_SFU_PORT)),
            sfu_bind_explicit: false,
            sfu_public_ip: None,
            sfu_max_participants: messeger_media_sfu::sfu::SFU_MAX_PARTICIPANTS,
            federation_mode: federation::FederationMode::Off,
            federation_allow_private_net: false,
            federation_outbox_retry_base_ms: 5_000,
            federation_outbox_max_attempts: 20,
            e2ee_ratchet_enabled: false,
            directory_public: false,
            directory_sync_interval_secs: 3_600,
            directory_ttl_secs: 24 * 60 * 60,
            directory_cache_max: 50_000,
            pow_difficulty_bits: 19,
            media_retention: relay::RetentionPolicy::default(),
            setup_info_file: None,
            upnp_enabled: false,
            bridge: Default::default(),
            update_feed_url: Some(DEFAULT_UPDATE_FEED_URL.to_string()),
            update_allow_private_net: false,
            developer_feedback_receiver_enabled: false,
            developer_feedback_allowed_key_ids: Vec::new(),
            developer_feedback_reader_user_ids: Vec::new(),
            developer_feedback_url: None,
        }
    }
}

impl ServerConfig {
    // CLI --data-dir can replace the environment value before build_state.
    fn resolve_releases_dir(&mut self) {
        if self.releases_dir.as_os_str().is_empty() {
            self.releases_dir = self.data_dir.join("releases");
        }
    }

    /// Read overrides from the environment (used by `scripts/dev-server.ps1`).
    ///
    /// Returns an error for an invalid value instead of silently falling back:
    /// a typo in `SVYAZ_FEDERATION_MODE` must stop the node at startup, not
    /// leave it in an unexpected trust mode.
    /// `SVYAZ_BIND_ADDR` is accepted as an alias of `SVYAZ_BIND` for operator
    /// scripts that predate the rename.
    pub fn from_env() -> Result<Self, String> {
        let mut cfg = Self {
            developer_feedback_receiver_enabled: env_flag("DEVELOPER_FEEDBACK_RECEIVER_ENABLED"),
            developer_feedback_allowed_key_ids: env_nonempty("DEVELOPER_FEEDBACK_ALLOWED_KEY_IDS")
                .map(|s| split_csv(&s))
                .unwrap_or_default(),
            developer_feedback_reader_user_ids: env_nonempty("DEVELOPER_FEEDBACK_READER_USER_IDS")
                .map(|s| split_csv(&s))
                .unwrap_or_default(),
            developer_feedback_url: env_nonempty("DEVELOPER_FEEDBACK_URL"),
            ..Self::default()
        };
        if let Ok(dir) = env_any(&["SVYAZ_DATA_DIR", "MESSENGER_DATA_DIR", "MESSEGER_DATA_DIR"]) {
            cfg.data_dir = PathBuf::from(dir);
        }
        if let Ok(bind) = env_any(&[
            "SVYAZ_BIND",
            "SVYAZ_BIND_ADDR",
            "MESSENGER_BIND",
            "MESSEGER_BIND",
        ]) {
            cfg.bind = bind;
        }
        if let Ok(port) = env_any(&["SVYAZ_PORT", "MESSENGER_PORT", "MESSEGER_PORT"]) {
            if let Ok(port) = port.parse() {
                cfg.port = port;
            }
        }
        if let Ok(path) = env_any(&["SVYAZ_SETUP_INFO_FILE", "MESSENGER_SETUP_INFO_FILE"]) {
            if !path.trim().is_empty() {
                cfg.setup_info_file = Some(PathBuf::from(path.trim()));
            }
        }
        cfg.upnp_enabled = env_flag("SVYAZ_UPNP_ENABLED");
        cfg.e2ee_ratchet_enabled = env_flag("SVYAZ_E2EE_RATCHET");
        cfg.bridge.bridge_enabled = env_flag("SVYAZ_BRIDGE_ENABLED");
        cfg.bridge.bridge_mode =
            std::env::var("SVYAZ_BRIDGE_MODE").unwrap_or_else(|_| "allowlist".into());
        cfg.bridge.bridge_upstream_url = std::env::var("SVYAZ_BRIDGE_UPSTREAM_URL")
            .ok()
            .filter(|s| !s.is_empty());
        cfg.bridge.bridge_client_enabled = std::env::var("SVYAZ_BRIDGE_CLIENT_ENABLED")
            .map_or(cfg.bridge.bridge_upstream_url.is_some(), |_| {
                env_flag("SVYAZ_BRIDGE_CLIENT_ENABLED")
            });
        if let Ok(ttl) = std::env::var("MESSENGER_TTL_SECS") {
            if let Ok(ttl) = ttl.parse() {
                cfg.ttl_secs = ttl;
            }
        }
        if let Ok(gc) = std::env::var("MESSENGER_GC_SECS") {
            if let Ok(gc) = gc.parse() {
                cfg.gc_interval_secs = gc;
            }
        }
        if let Ok(timeout) = std::env::var("MESSENGER_CALL_RING_TIMEOUT_SECS") {
            if let Ok(timeout) = timeout.parse() {
                cfg.call_ring_timeout_secs = timeout;
            }
        }
        // Invite-only is the default; an explicit `open` (or
        // `MESSEGER_REQUIRE_INVITE=false`) re-opens registration for local
        // development and for community nodes that want an open signup.
        match env_any(&[
            "SVYAZ_REGISTRATION_MODE",
            "MESSEGER_REGISTRATION_MODE",
            "MESSENGER_REGISTRATION_MODE",
        ]) {
            Ok(raw) => {
                cfg.require_invite = !matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "open" | "public" | "0" | "false" | "no" | "off"
                );
            }
            Err(_) => {
                if let Ok(raw) = env_any(&["MESSEGER_REQUIRE_INVITE", "MESSENGER_REQUIRE_INVITE"]) {
                    cfg.require_invite = matches!(
                        raw.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    );
                }
            }
        }
        if let Ok(raw) = env_any(&[
            "SVYAZ_NODE_NAME",
            "MESSEGER_NODE_NAME",
            "MESSENGER_NODE_NAME",
        ]) {
            if let Some(name) = sanitize_node_name(&raw) {
                cfg.node_name = name;
            }
        }
        cfg.bootstrap_invite = env_flag("MESSEGER_BOOTSTRAP_INVITE")
            || env_flag("MESSENGER_BOOTSTRAP_INVITE")
            || cfg.bootstrap_invite;
        if let Ok(raw) = env_any(&["MESSEGER_AUTH_RATE_LIMIT", "MESSENGER_AUTH_RATE_LIMIT"]) {
            if let Ok(value) = raw.parse() {
                cfg.auth_rate_limit_max = value;
            }
        }
        if let Ok(raw) = env_any(&[
            "MESSEGER_AUTH_RATE_WINDOW_SECS",
            "MESSENGER_AUTH_RATE_WINDOW_SECS",
        ]) {
            if let Ok(value) = raw.parse() {
                cfg.auth_rate_limit_window_secs = value;
            }
        }
        if let Ok(raw) = env_any(&[
            "MESSEGER_ARGON2_CONCURRENCY",
            "MESSENGER_ARGON2_CONCURRENCY",
        ]) {
            if let Ok(value) = raw.trim().parse() {
                cfg.argon2_concurrency = value;
            }
        }
        if let Ok(raw) = env_any(&["MESSEGER_STUN_URLS", "MESSENGER_STUN_URLS"]) {
            cfg.stun_urls = split_csv(&raw);
        }
        if let Ok(raw) = env_any(&["MESSEGER_TURN_URLS", "MESSENGER_TURN_URLS"]) {
            cfg.turn_urls = split_csv(&raw);
        }
        if let Ok(secret) = env_any(&["MESSEGER_TURN_SECRET", "MESSENGER_TURN_SECRET"]) {
            if !secret.trim().is_empty() {
                cfg.turn_secret = Some(secret.trim().to_string());
            }
        }
        if let Ok(user) = env_any(&["MESSEGER_TURN_USERNAME", "MESSENGER_TURN_USERNAME"]) {
            if !user.trim().is_empty() {
                cfg.turn_username = Some(user.trim().to_string());
            }
        }
        if let Ok(pass) = env_any(&["MESSEGER_TURN_PASSWORD", "MESSENGER_TURN_PASSWORD"]) {
            if !pass.trim().is_empty() {
                cfg.turn_password = Some(pass.trim().to_string());
            }
        }
        cfg.releases_dir = match env_any(&["MESSEGER_RELEASES_DIR", "MESSENGER_RELEASES_DIR"]) {
            Ok(raw) if !raw.trim().is_empty() => PathBuf::from(raw.trim()),
            _ => PathBuf::new(),
        };
        cfg.public_url = match env_any(&[
            "SVYAZ_PUBLIC_URL",
            "MESSEGER_PUBLIC_URL",
            "MESSENGER_PUBLIC_URL",
        ]) {
            Ok(raw) if !raw.trim().is_empty() => raw.trim().trim_end_matches('/').to_string(),
            _ => format!("http://127.0.0.1:{}", cfg.port),
        };
        cfg.apns = apns::ApnsConfig::from_env();
        cfg.fcm = fcm::FcmConfig::from_env();
        // `SVYAZ_WEB_DIR` is the operator-facing name; the two legacy spellings
        // stay supported for existing deployments and templates.
        cfg.web_dir = env_any(&["SVYAZ_WEB_DIR", "MESSEGER_WEB_DIR", "MESSENGER_WEB_DIR"])
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from);
        cfg.dpi_udp_listen = std::env::var("DPI_UDP_LISTEN")
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty());
        cfg.dpi_transport_key = std::env::var("DPI_TRANSPORT_KEY")
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty());
        cfg.dpi_public_port = std::env::var("DPI_PUBLIC_PORT")
            .ok()
            .and_then(|raw| raw.trim().parse().ok());
        cfg.dpi_public_host = std::env::var("DPI_PUBLIC_HOST")
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty());
        if let Ok(raw) = env_any(&[
            "SVYAZ_ANNOUNCEMENTS_ENABLED",
            "MESSEGER_OFFICIAL_CHANNEL",
            "MESSENGER_OFFICIAL_CHANNEL",
        ]) {
            cfg.official_channel = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Ok(raw) = env_any(&[
            "OFFICIAL_CHANNEL_ADMINS",
            "MESSEGER_OFFICIAL_CHANNEL_ADMINS",
        ]) {
            cfg.official_channel_admins = raw
                .split(',')
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect();
        }
        if let Ok(raw) = env_any(&["SUPER_ADMIN_USERNAMES", "MESSEGER_SUPER_ADMIN_USERNAMES"]) {
            let parsed: Vec<String> = raw
                .split(',')
                .map(|name| name.trim().trim_start_matches('@').to_string())
                .filter(|name| !name.is_empty())
                .collect();
            // An explicit (possibly empty) list replaces the default entirely.
            cfg.super_admin_usernames = parsed;
        }
        // Embedded STUN/TURN relay.
        if let Ok(raw) = env_any(&["TURN_ENABLED", "MESSEGER_TURN_ENABLED"]) {
            cfg.turn_enabled = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Ok(raw) = std::env::var("TURN_BIND_ADDR") {
            if !raw.trim().is_empty() {
                cfg.turn_bind_addr = raw.trim().to_string();
            }
        }
        cfg.turn_public_ip = env_nonempty("TURN_PUBLIC_IP").or(cfg.turn_public_ip);
        if let Ok(raw) = std::env::var("TURN_REALM") {
            if !raw.trim().is_empty() {
                cfg.turn_realm = raw.trim().to_string();
            }
        }
        cfg.turn_secret_embedded = env_nonempty("TURN_SECRET").or(cfg.turn_secret_embedded);
        if let Some(port) = std::env::var("TURN_RELAY_PORT_MIN")
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
        {
            cfg.turn_relay_port_min = port;
        }
        if let Some(port) = std::env::var("TURN_RELAY_PORT_MAX")
            .ok()
            .and_then(|raw| raw.trim().parse().ok())
        {
            cfg.turn_relay_port_max = port;
        }
        // WebRTC SFU: `SFU_BIND_ADDR` unset keeps the default; an explicit empty
        // value (or `off`) disables group media.
        if let Ok(raw) = std::env::var("SFU_BIND_ADDR") {
            let raw = raw.trim();
            cfg.sfu_bind_explicit = true;
            cfg.sfu_bind_addr = if raw.is_empty() || raw.eq_ignore_ascii_case("off") {
                None
            } else {
                Some(raw.to_string())
            };
        }
        cfg.sfu_public_ip = env_nonempty("SFU_PUBLIC_IP").or(cfg.sfu_public_ip);
        if let Some(value) = std::env::var("SFU_MAX_PARTICIPANTS")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
        {
            cfg.sfu_max_participants = value.clamp(2, 64);
        }
        // Federation is off by default. The mode is validated here (not later)
        // so an unknown value aborts the start with a readable message.
        let federation_raw = env_any(&[
            "SVYAZ_FEDERATION_MODE",
            "MESSEGER_FEDERATION_MODE",
            "MESSENGER_FEDERATION_MODE",
        ])
        .unwrap_or_default();
        cfg.federation_mode = federation::FederationMode::parse(&federation_raw)?;
        cfg.federation_allow_private_net = env_flag("SVYAZ_FEDERATION_ALLOW_PRIVATE_NET")
            || env_flag("MESSEGER_FEDERATION_ALLOW_PRIVATE_NET");
        if let Ok(raw) = env_any(&["SVYAZ_UPDATE_FEED_URL", "MESSEGER_UPDATE_FEED_URL"]) {
            let trimmed = raw.trim();
            cfg.update_feed_url = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        cfg.update_allow_private_net = env_flag("SVYAZ_UPDATE_ALLOW_PRIVATE_NET");
        if let Ok(raw) = env_any(&[
            "SVYAZ_FEDERATION_OUTBOX_RETRY_MS",
            "MESSEGER_FEDERATION_OUTBOX_RETRY_MS",
        ]) {
            if let Ok(value) = raw.trim().parse::<u64>() {
                cfg.federation_outbox_retry_base_ms = value.clamp(50, 3_600_000);
            }
        }
        if let Ok(raw) = env_any(&[
            "SVYAZ_FEDERATION_OUTBOX_MAX_ATTEMPTS",
            "MESSEGER_FEDERATION_OUTBOX_MAX_ATTEMPTS",
        ]) {
            if let Ok(value) = raw.trim().parse::<i64>() {
                cfg.federation_outbox_max_attempts = value.clamp(1, 1_000);
            }
        }
        if let Ok(raw) = env_any(&[
            "SVYAZ_DIRECTORY_PUBLIC",
            "MESSEGER_DIRECTORY_PUBLIC",
            "MESSENGER_DIRECTORY_PUBLIC",
        ]) {
            cfg.directory_public = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
        if let Ok(raw) = env_any(&[
            "SVYAZ_DIRECTORY_SYNC_INTERVAL_SECS",
            "MESSEGER_DIRECTORY_SYNC_INTERVAL_SECS",
        ]) {
            if let Ok(value) = raw.trim().parse::<u64>() {
                cfg.directory_sync_interval_secs = value.clamp(30, 7 * 24 * 3_600);
            }
        }
        if let Ok(raw) = env_any(&["SVYAZ_DIRECTORY_TTL_SECS", "MESSEGER_DIRECTORY_TTL_SECS"]) {
            if let Ok(value) = raw.trim().parse::<i64>() {
                cfg.directory_ttl_secs = value.clamp(300, 30 * 24 * 3_600);
            }
        }
        if let Ok(raw) = env_any(&["SVYAZ_DIRECTORY_CACHE_MAX", "MESSEGER_DIRECTORY_CACHE_MAX"]) {
            if let Ok(value) = raw.trim().parse::<i64>() {
                cfg.directory_cache_max = value.clamp(100, 1_000_000);
            }
        }
        if let Ok(raw) = env_any(&["SVYAZ_POW_DIFFICULTY_BITS", "MESSEGER_POW_DIFFICULTY_BITS"]) {
            if let Ok(value) = raw.trim().parse::<u32>() {
                cfg.pow_difficulty_bits = value.clamp(1, 32);
            }
        }
        // Stage 2D: media retention. An unknown mode is a start-up error, not a
        // silent fallback: an operator must not think media is kept forever when
        // a typo disabled the sweep.
        if let Ok(raw) = env_any(&[
            "SVYAZ_MEDIA_RETENTION_MODE",
            "MESSEGER_MEDIA_RETENTION_MODE",
        ]) {
            let raw = raw.trim();
            if !raw.is_empty() {
                cfg.media_retention.mode = relay::RetentionMode::parse(raw).ok_or_else(|| {
                    if !setup::language_is_russian() {
                        return format!("Unknown media retention mode '{raw}': expected max_disk_gb, ttl_days or forever");
                    }
                    format!(
                        "неизвестный режим хранения медиа '{raw}': ожидается max_disk_gb, ttl_days или forever"
                    )
                })?;
            }
        }
        if let Ok(raw) = env_any(&["SVYAZ_MEDIA_MAX_DISK_GB", "MESSEGER_MEDIA_MAX_DISK_GB"]) {
            if let Ok(value) = raw.trim().parse::<u64>() {
                cfg.media_retention.max_disk_gb = value.clamp(1, 1_000_000);
            }
        }
        if let Ok(raw) = env_any(&["SVYAZ_MEDIA_TTL_DAYS", "MESSEGER_MEDIA_TTL_DAYS"]) {
            if let Ok(value) = raw.trim().parse::<i64>() {
                cfg.media_retention.ttl_days = value.clamp(1, 3_650);
            }
        }
        Ok(cfg)
    }

    /// True when `username` is configured as a super-admin (case-insensitive,
    /// leading `@` tolerated). This is the single source of truth for the role.
    pub fn is_super_admin_username(&self, username: &str) -> bool {
        let needle = username.trim().trim_start_matches('@');
        !needle.is_empty()
            && self
                .super_admin_usernames
                .iter()
                .any(|name| name.eq_ignore_ascii_case(needle))
    }

    /// Registration policy published at `GET /api/node/info`.
    pub fn registration_mode(&self) -> &'static str {
        if self.require_invite {
            messeger_shared::REGISTRATION_MODE_INVITE_ONLY
        } else {
            messeger_shared::REGISTRATION_MODE_OPEN
        }
    }
}

/// Feedback reports allowed per IP (and per signed-in user) per window.
pub const FEEDBACK_RATE_MAX: u32 = 5;
pub const FEEDBACK_RATE_WINDOW_SECS: u64 = 600;

pub struct AppState {
    pub db: Arc<Db>,
    /// Permanent `Ed25519` identity of this node; signs `/api/node/info`.
    pub node: Arc<node::NodeIdentity>,
    /// Plaintext of the first-run bootstrap token, only when this process
    /// printed it (never serialized, never logged). `None` once the node has an
    /// administrator.
    pub setup_token: Option<String>,
    pub relay: RelayStore,
    pub hub: Hub,
    pub calls: CallManager,
    pub config: ServerConfig,
    /// Generic fixed-window limiter for non-password endpoints (register,
    /// invite validation, recovery lookups).
    pub rate: auth::RateLimiter,
    /// Progressive, failure-driven cooldown used by every password/TOTP check.
    pub attempts: auth::AttemptLimiter,
    /// «Жалобы и предложения»: a few reports per IP/user per window, so the
    /// public endpoint cannot be used to flood the admin inbox or the disk.
    pub feedback_rate: auth::RateLimiter,
    pub developer_feedback_rate: auth::RateLimiter,
    /// Argon2 work, capped so a login burst cannot exhaust RAM/CPU.
    pub argon: auth::Argon2Hasher,
    /// Server master key: seals TOTP secrets and the normal-mode identity escrow.
    pub secrets: Arc<security::SecretsKey>,
    /// Blind APNs dispatcher; disabled when no credentials are configured.
    pub apns: apns::Apns,
    /// Blind Web Push dispatcher (VAPID). Always available: it generates its
    /// own key on first start unless explicitly disabled.
    pub webpush: webpush::WebPush,
    /// Data-only FCM delivery for Android; disabled without a service account.
    pub fcm: fcm::Fcm,
    /// Receiver of call lifecycle notes, taken once by callpush::spawn.
    pub call_notes_rx:
        std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<call::CallNote>>>,
    /// Adaptive QUIC endpoint settings; `None` when the transport is off.
    pub dpi: Option<Arc<dpi::DpiServer>>,
    /// Embedded STUN/TURN relay + WebRTC SFU; `None` when both are off or could
    /// not bind a listener.
    pub media: Option<Arc<media::MediaState>>,
    pub(crate) call_keys: api::call_keys::Exchanges,
    /// S2S HTTP client and the replay-nonce memory.
    pub federation: federation::FederationState,
    /// Stage 3B: sessions and participant mirrors of federated group calls
    /// whose SFU lives on another (owner) node.
    pub federated_calls: fed_calls::FederatedCallState,
    /// Stage 1C: last known LAN/UPnP reachability, refreshed in the background.
    pub network: network::NetworkState,
    pub bridge: bridge::BridgeRegistry,
}

impl AppState {
    /// Resolve a user id to the super-admin role. Used where only the id is at
    /// hand (grants, future moderator checks); everywhere that already has a
    /// `UserDto` should call [`ServerConfig::is_super_admin_username`].
    pub fn is_super_admin(&self, user_id: &str) -> bool {
        match self.db.user_by_id(user_id) {
            Ok(Some(user)) => self.config.is_super_admin_username(&user.username),
            _ => false,
        }
    }
}

/// Keep Argon2 parallelism small: the reference VPS has one core and under
/// 1 GiB of RAM, where each hash costs ~19 MiB.
pub fn default_argon2_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(2, 4)
}

#[test]
fn releases_dir_follows_final_data_dir_unless_overridden() {
    let mut config = ServerConfig {
        data_dir: PathBuf::from("profile/local-server-data"),
        ..ServerConfig::default()
    };
    config.resolve_releases_dir();
    assert_eq!(config.releases_dir, config.data_dir.join("releases"));

    config.releases_dir = PathBuf::from("custom");
    config.resolve_releases_dir();
    assert_eq!(config.releases_dir, PathBuf::from("custom"));
}

pub fn build_state(config: &ServerConfig) -> Result<Arc<AppState>> {
    build_state_inner(config, false)
}

fn build_state_inner(config: &ServerConfig, fixture: bool) -> Result<Arc<AppState>> {
    if config
        .developer_feedback_url
        .as_deref()
        .is_some_and(|url| !url.trim().is_empty() && api::developer_feedback_origin(url).is_none())
    {
        tracing::warn!(
            "Invalid DEVELOPER_FEEDBACK_URL; no additional CSP connect-src origin added"
        );
    }
    if config.developer_feedback_receiver_enabled
        && config.developer_feedback_allowed_key_ids.is_empty()
    {
        tracing::warn!("DEVELOPER_FEEDBACK_ALLOWED_KEY_IDS is empty; submissions will receive 503");
    }
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("create data dir {}", config.data_dir.display()))?;
    let mut config = config.clone();
    config.test_open_bootstrap &=
        fixture && config.bind == "127.0.0.1" && config.setup_info_file.is_none();
    config.resolve_releases_dir();
    std::fs::create_dir_all(&config.releases_dir)
        .with_context(|| format!("create releases dir {}", config.releases_dir.display()))?;
    let config = config;
    let db = Arc::new(
        Db::open(config.data_dir.join("server.db"))
            .with_context(|| "open server sqlite database")?,
    );
    // Permanent node identity (Ed25519). Created once, then reused on every
    // start; it is what makes federation and signed node info possible.
    let node = Arc::new(
        node::NodeIdentity::load_or_create(&config.data_dir)
            .with_context(|| "load node identity")?,
    );
    // First-run bootstrap token. The plaintext stays in this process (it is
    // printed to the console only); SQLite keeps the SHA-256.
    let setup_token =
        setup::issue_configured(&db, &config).context("issue first-run setup token")?;
    // The built-in «Объявления узла» channel exists on every healthy start and
    // enrolls every account, including accounts created before this release.
    if config.official_channel {
        db.ensure_official_channel()
            .with_context(|| "ensure official news channel")?;
        // Super-admins are always channel admins; merge them with the explicit
        // admin list so one UPDATE covers both.
        let mut admins = config.official_channel_admins.clone();
        admins.extend(config.super_admin_usernames.iter().cloned());
        admins.sort();
        admins.dedup();
        if !admins.is_empty() {
            db.grant_official_channel_admins(&admins)
                .with_context(|| "grant official channel admins")?;
        }
    }
    let relay = RelayStore::new(db.clone(), &config.data_dir, config.media_retention)
        .context("init blob store")?;
    let secrets = Arc::new(
        security::SecretsKey::load_or_create(&config.data_dir)
            .with_context(|| "load server secrets key")?,
    );

    let calls = CallManager::new();
    let (notes_tx, notes_rx) = tokio::sync::mpsc::unbounded_channel();
    calls.attach_notes(notes_tx);
    let dpi = dpi::prepare(&config).context("prepare adaptive QUIC transport")?;
    let media = media::prepare(&config);
    let federation = federation::FederationState::new().context("init federation client")?;

    Ok(Arc::new(AppState {
        bridge: bridge::BridgeRegistry::load(&db, &config)?,
        db,
        node,
        setup_token,
        relay,
        hub: Hub::new(),
        calls,
        rate: auth::RateLimiter::new(
            config.auth_rate_limit_max,
            config.auth_rate_limit_window_secs,
        ),
        attempts: auth::AttemptLimiter::new(),
        feedback_rate: auth::RateLimiter::new(FEEDBACK_RATE_MAX, FEEDBACK_RATE_WINDOW_SECS),
        developer_feedback_rate: auth::RateLimiter::new(5, 600),
        argon: auth::Argon2Hasher::new(config.argon2_concurrency),
        secrets,
        apns: apns::Apns::from_config(config.apns.as_ref()),
        webpush: webpush::WebPush::load_or_create(&config.data_dir)
            .context("initialise web push (VAPID)")?,
        fcm: fcm::Fcm::from_config(config.fcm.as_ref()),
        call_notes_rx: std::sync::Mutex::new(Some(notes_rx)),
        dpi,
        media,
        call_keys: Default::default(),
        federation,
        federated_calls: fed_calls::FederatedCallState::default(),
        network: network::NetworkState::initial(&config),
        config: config.clone(),
    }))
}

pub fn build_router(state: Arc<AppState>) -> axum::Router {
    api::router(state)
}

/// Spawn the periodic TTL sweep. Returns the join handle.
///
/// The sweep touches the filesystem and SQLite, so it runs on the blocking pool:
/// a slow disk must never stall the async runtime (and with it `/api/health`).
pub fn spawn_gc(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    let interval_secs = state.config.gc_interval_secs.max(1);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
        ticker.tick().await; // first tick fires immediately
        loop {
            ticker.tick().await;
            let relay = state.relay.clone();
            let db = state.db.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || db.checkpoint_recovery()).await,
                Ok(Ok(true))
            ) {
                tracing::warn!("[recovery] WAL cleanup pending; will retry");
            }
            match tokio::task::spawn_blocking(move || relay.gc()).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!("[relay] GC failed: {e}"),
                Err(e) => tracing::warn!("[relay] GC task failed: {e}"),
            }
        }
    })
}

/// Bind and serve until cancelled.
pub async fn run(config: ServerConfig) -> Result<()> {
    let state = build_state(&config)?;
    // The desktop sidecar reads this file instead of scraping the QR code. Write
    // it before the listener starts so the client never has to guess whether the
    // node is simply still booting. A read-only profile must not stop the node.
    if let Err(error) =
        setup::refresh_setup_info_file(&config, &state.node, state.setup_token.as_deref())
    {
        warn!("cannot write setup info file: {error}");
    }
    let app = build_router(state.clone());
    let addr: SocketAddr = format!("{}:{}", config.bind, config.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    let mdns = lan_mdns::start(&config, &state.node.node_id());

    info!("Svyaz node listening on http://{addr}");
    if is_wildcard_bind(&config.bind) {
        info!("  local    : http://127.0.0.1:{}", config.port);
        let lan = lan_ipv4_addresses();
        if lan.is_empty() {
            warn!("  LAN      : no IPv4 LAN address detected (Wi-Fi/Ethernet down?)");
        } else {
            for ip in lan {
                info!("  LAN      : http://{ip}:{}", config.port);
            }
        }
        info!(
            "  USB      : adb reverse tcp:{0} tcp:{0}  ->  http://127.0.0.1:{0}",
            config.port
        );
    }
    info!("  data dir : {}", config.data_dir.display());
    // The PWA is optional: a bare binary is a pure JSON relay. Say which way
    // this node is configured, and warn (instead of 404-ing mysteriously) when
    // the operator pointed at a directory that has no `index.html` yet.
    match config.web_dir.as_deref() {
        Some(dir) if dir.join("index.html").is_file() => {
            info!("  web UI   : {}", dir.display());
        }
        Some(dir) => {
            warn!(
                "  web UI   : {} has no index.html — build it with `pnpm build:web` \
                 and point SVYAZ_WEB_DIR at `apps/client/dist-web`",
                dir.display()
            );
        }
        None => info!("  web UI   : disabled (SVYAZ_WEB_DIR is not set)"),
    }
    info!(
        "  node     : {} ({})",
        state.node.node_id(),
        state.node.fingerprint()
    );
    info!(
        "  federation: {} ({})",
        config.federation_mode.as_str(),
        if config.federation_allow_private_net {
            "private network allowed"
        } else {
            "public addresses only"
        }
    );
    info!("  relay dir: {}", state.relay.tmp_dir().display());
    info!(
        "  relay TTL: {} h, GC every {} s",
        config.ttl_secs / 3600,
        config.gc_interval_secs
    );

    // Zero-config first start: print the setup link and its QR code. The node
    // is unusable until an administrator claims the token, so this block is the
    // only way in.
    use std::io::IsTerminal;
    if let Some(token) = state.setup_token.as_deref().filter(|_| {
        std::io::stdout().is_terminal()
            && config.setup_info_file.is_none()
            && !config.setup_stdin
            && std::env::var_os("SVYAZ_SETUP_TOKEN_FILE").is_none()
    }) {
        let base_url = setup::resolve_base_url(&config);
        let link = setup::setup_link(&base_url, &state.node.node_id(), token);
        let hint = setup::banner_hint(&config, &base_url);
        setup::print_banner(&config.node_name, &state.node, &base_url, &link, hint);
    } else if state.setup_token.is_none() {
        info!("  setup    : node is configured (administrator exists)");
    } else {
        info!("  setup    : administrator pending; use --print-setup on a private terminal");
    }

    spawn_gc(state.clone());
    callpush::spawn(state.clone());
    spawn_call_sweeper(state.clone());
    dpi::spawn(&state, app.clone())?;
    media::spawn(&state);
    media::spawn_events(state.clone());
    federation::spawn(state.clone());
    federation::spawn_directory_sync(state.clone());
    network::spawn(state.clone());
    tokio::spawn(community::run(state.clone()));
    tokio::spawn(bridge::manage(state.clone(), app.clone()));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    if let Some(mdns) = mdns {
        mdns.shutdown();
    }
    info!("Svyaz node stopped (SQLite and sockets closed)");
    Ok(())
}

/// Resolve on Ctrl-C (all platforms) or `SIGTERM` (Linux service / sidecar stop),
/// so axum stops accepting connections and the process can flush SQLite.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            warn!("cannot listen for Ctrl-C: {error}");
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => warn!("cannot listen for SIGTERM: {error}"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    info!("shutdown requested, closing listeners");
}

fn is_wildcard_bind(bind: &str) -> bool {
    matches!(bind, "0.0.0.0" | "::" | "[::]")
}

/// Normalise an operator-supplied node name: single line, trimmed, at most 64
/// characters. `None` when nothing printable is left.
fn sanitize_node_name(raw: &str) -> Option<String> {
    let name: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return None;
    }
    Some(name.chars().take(64).collect())
}

fn env_any(keys: &[&str]) -> Result<String, std::env::VarError> {
    let mut last = Err(std::env::VarError::NotPresent);
    for key in keys {
        match std::env::var(key) {
            Ok(value) => return Ok(value),
            Err(e) => last = Err(e),
        }
    }
    last
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
}

fn env_flag(key: &str) -> bool {
    matches!(
        std::env::var(key).as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes") | Ok("on")
    )
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .map(|item| item.to_string())
        .collect()
}

/// Best-effort list of the PC's LAN IPv4 addresses.
///
/// A UDP socket "connect" does not send packets, it only asks the OS which local
/// address would be used for that route. Several destinations are probed so that
/// multi-homed machines (Wi-Fi + Ethernet) yield more than one address.
pub(crate) fn lan_ipv4_addresses() -> Vec<std::net::Ipv4Addr> {
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};

    let mut out: Vec<Ipv4Addr> = Vec::new();
    for target in ["8.8.8.8:80", "1.1.1.1:80", "192.168.1.1:80", "10.0.0.1:80"] {
        let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if sock.connect(target).is_err() {
            continue;
        }
        let Ok(local) = sock.local_addr() else {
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

/// Ring-timeout sweeper for call rooms (one second resolution).
pub fn spawn_call_sweeper(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    let timeout = std::time::Duration::from_secs(state.config.call_ring_timeout_secs);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
        ticker.tick().await; // first tick fires immediately
        loop {
            ticker.tick().await;
            state.calls.reap(&state.hub, timeout);
        }
    })
}

/// Start a server on an ephemeral port (integration tests).
pub async fn spawn_test_server(
    config: ServerConfig,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let (addr, handle, _state) = spawn_test_server_with_state(config).await?;
    Ok((addr, handle))
}

/// Same as [`spawn_test_server`], but also hands back the shared state so a suite
/// can read the in-memory first-run token (the database keeps only its hash).
pub async fn spawn_test_server_with_state(
    config: ServerConfig,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>, Arc<AppState>)> {
    let state = build_state_inner(&config, true)?;
    // Keep test helpers faithful to `run()`: a suite that asks for a setup info
    // file must see exactly what the desktop sidecar sees.
    if let Err(error) =
        setup::refresh_setup_info_file(&config, &state.node, state.setup_token.as_deref())
    {
        warn!("cannot write setup info file: {error}");
    }
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind((config.bind.as_str(), config.port)).await?;
    let addr = listener.local_addr()?;
    spawn_gc(state.clone());
    callpush::spawn(state.clone());
    spawn_call_sweeper(state.clone());
    dpi::spawn(&state, app.clone())?;
    media::spawn(&state);
    media::spawn_events(state.clone());
    federation::spawn(state.clone());
    federation::spawn_directory_sync(state.clone());
    let manager = bridge::manage(state.clone(), app.clone());
    let shutdown = state.bridge.shutdown.clone().drop_guard();
    let handle = tokio::spawn(async move {
        let _shutdown = shutdown;
        tokio::select! { _ = manager => (), _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        ) => () }
    });
    Ok((addr, handle, state))
}
