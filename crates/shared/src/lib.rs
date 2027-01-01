//! Shared messaging and media protocol for Svyaz.
//!
//! Both the relay server and the desktop/mobile client compile this crate, so the
//! wire format cannot drift between them.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Bumped whenever the wire format changes in a breaking way.
pub const PROTOCOL_VERSION: u32 = 2;

/// Ed25519 verification key for SHA256SUMS.txt (independent of Tauri signing).
pub const SERVER_RELEASE_PUBKEY_B64: &str = "TSOiigh/NsJuUPAyQDGDFmUscCxJUFvG9cLwwFT2Df4=";

/// Version of the end-to-end encryption envelope carried by a message.
///
/// v2 wraps the message key for every *device* of every participant. v1
/// envelopes (one key per user) are still accepted when reading.
pub const E2E_VERSION: u32 = 2;

/// `e2e_version` of the legacy per-user envelope, kept for backwards reads.
pub const E2E_VERSION_LEGACY: u32 = 1;

/// Version reported by `/api/server-info` and `/api/health`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Sliding lifetime of a login session (30 days).
pub const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Lifetime of a coturn `use-auth-secret` credential.
pub const TURN_TTL_SECS: i64 = 3600;

pub const MIN_PASSWORD_LEN: usize = 8;
pub const MIN_USERNAME_LEN: usize = 3;
pub const MAX_USERNAME_LEN: usize = 32;

/// HKDF context for wrapping the per-message key. The chat id is appended so a
/// wrapped key cannot be replayed into another chat.
pub const E2E_HKDF_INFO_PREFIX: &str = "messeger-e2e-v1";

/// Default local relay port. Deliberately offset from the legacy 0.6.x
/// build's port so both nodes can run side by side on one machine.
pub const DEFAULT_PORT: u16 = 8088;

/// Custom URL scheme registered by the desktop and Android builds. Invite
/// links shared by this node use it; `svyaz://` and `messeger://` stay accepted
/// on input for compatibility with older installs.
pub const DEEP_LINK_SCHEME: &str = "svyaz-node";

/// Default UDP port of the built-in TURN/STUN relay.
pub const DEFAULT_TURN_PORT: u16 = 3578;

/// Default UDP port of the built-in WebRTC SFU.
pub const DEFAULT_SFU_PORT: u16 = 3579;

/// First UDP port of the built-in TURN relay range.
pub const DEFAULT_TURN_RELAY_PORT_MIN: u16 = 49_352;

/// Last UDP port of the built-in TURN relay range.
pub const DEFAULT_TURN_RELAY_PORT_MAX: u16 = 49_452;

/// Unclaimed relay blobs are reaped after this TTL (24 h for local testing).
pub const RELAY_TTL_SECS: i64 = 24 * 60 * 60;

/// How long an unanswered call keeps ringing before the server ends it. `0`
/// disables the sweep (used by tests that want deterministic state).
pub const CALL_RING_TIMEOUT_SECS: u64 = 45;

/// How often the relay garbage collector sweeps.
pub const RELAY_GC_INTERVAL_SECS: u64 = 60;

/// Default upload policy and cap for buffered multipart and federation.
pub const MAX_MEDIA_BYTES: u64 = 200 * 1024 * 1024;
/// Administrative ceiling for a complete encrypted upload, in MiB.
/// Convert to u64 before scaling; never allocate a request buffer this large.
pub const MAX_UPLOAD_MIB: u32 = 32 * 1024;

/// Photo files are downscaled to this longest edge before upload (must match
/// `messeger-media-sanitize::DEFAULT_MAX_DIMENSION`).
pub const PHOTO_MAX_DIM: u32 = 2048;

/// JPEG quality used for photo re-encoding (must match
/// `messeger-media-sanitize::DEFAULT_JPEG_QUALITY`).
pub const PHOTO_JPEG_QUALITY: u8 = 82;

/// Voice notes are recorded as Opus at this bitrate (bits per second).
pub const VOICE_BITRATE: u32 = 40_000;

/// Video notes are square (1:1); this is their rendered edge in px.
pub const VIDEO_NOTE_EDGE: u32 = 480;

/// Longest edge for regular video.
pub const VIDEO_MAX_DIM: u32 = 1280;

/// Allowed cache limits, in bytes. These are the exact slider stops.
pub const CACHE_LIMIT_STEPS: [u64; 10] = [
    5 * 1024 * 1024,
    10 * 1024 * 1024,
    25 * 1024 * 1024,
    50 * 1024 * 1024,
    100 * 1024 * 1024,
    500 * 1024 * 1024,
    1024 * 1024 * 1024,
    2 * 1024 * 1024 * 1024,
    5 * 1024 * 1024 * 1024,
    10 * 1024 * 1024 * 1024,
];

/// Default cache limit (50 MB) — small enough to exercise eviction locally.
pub const DEFAULT_CACHE_LIMIT_BYTES: u64 = 50 * 1024 * 1024;

/// Auto-download thresholds. `0` means “manual only” (every incoming file is
/// deferred until the user explicitly downloads it).
pub const AUTO_DOWNLOAD_STEPS: [u64; 5] = [
    0,
    2 * 1024 * 1024,
    5 * 1024 * 1024,
    10 * 1024 * 1024,
    25 * 1024 * 1024,
];

/// Default auto-download limit (5 MB).
pub const DEFAULT_AUTO_DOWNLOAD_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Serde default for flags that are enabled unless explicitly disabled.
fn default_true() -> bool {
    true
}

pub mod ble;
pub mod pairing;
pub mod ratchet;

/// Current Unix time in milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Human readable binary size, e.g. `14.2 МБ`.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} Б");
    }
    if b < KB * KB {
        return format!("{:.1} КБ", b / KB);
    }
    if b < KB * KB * KB {
        return format!("{:.1} МБ", b / (KB * KB));
    }
    format!("{:.2} ГБ", b / (KB * KB * KB))
}

// ---------------------------------------------------------------------------
// Call signalling (media transport is handled separately)
// ---------------------------------------------------------------------------

/// Audio or video call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    Audio,
    Video,
}

impl CallKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CallKind::Audio => "audio",
            CallKind::Video => "video",
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            CallKind::Audio => "аудиозвонок",
            CallKind::Video => "видеозвонок",
        }
    }
}

impl fmt::Display for CallKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for CallKind {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "audio" => Ok(CallKind::Audio),
            "video" => Ok(CallKind::Video),
            other => Err(ProtocolError::UnknownCallKind(other.to_string())),
        }
    }
}

/// Lifecycle of one participant inside a call room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallParticipantState {
    /// Invited, the phone is ringing / the invite is on screen.
    Ringing,
    /// Accepted and attached to the mesh.
    Joined,
    /// Explicitly rejected the invite.
    Declined,
    /// Hung up, dropped its socket or never picked up.
    Left,
}

/// Lifecycle of a group invitation. Only `pending` invites grant no access
/// at all: the invitee is not a member until they accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GroupInviteStatus {
    #[default]
    Pending,
    Accepted,
    Declined,
    Cancelled,
}

impl GroupInviteStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupInviteStatus::Pending => "pending",
            GroupInviteStatus::Accepted => "accepted",
            GroupInviteStatus::Declined => "declined",
            GroupInviteStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(GroupInviteStatus::Pending),
            "accepted" => Some(GroupInviteStatus::Accepted),
            "declined" => Some(GroupInviteStatus::Declined),
            "cancelled" => Some(GroupInviteStatus::Cancelled),
            _ => None,
        }
    }
}

impl std::fmt::Display for GroupInviteStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Role of a member inside a chat. The creator of a group is its admin.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChatMemberRole {
    Admin,
    #[default]
    Member,
}

impl ChatMemberRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ChatMemberRole::Admin => "admin",
            ChatMemberRole::Member => "member",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(ChatMemberRole::Admin),
            "member" => Some(ChatMemberRole::Member),
            _ => None,
        }
    }

    pub fn is_admin(self) -> bool {
        self == ChatMemberRole::Admin
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            ChatMemberRole::Admin => "Админ",
            ChatMemberRole::Member => "Участник",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallParticipantDto {
    pub user_id: String,
    pub username: String,
    pub state: CallParticipantState,
    /// Role of this user in the underlying chat (admin controls group calls).
    #[serde(default)]
    pub role: ChatMemberRole,
    /// Live media flags, kept in the DTO so a reconnecting client sees them.
    #[serde(default)]
    pub muted: bool,
    #[serde(default = "default_true")]
    pub camera_on: bool,
    #[serde(default)]
    pub screen_sharing: bool,
}

/// A call room. Only participants listed here may signal or accept.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallDto {
    pub call_id: String,
    pub chat_id: String,
    pub kind: CallKind,
    pub initiator_id: String,
    pub participants: Vec<CallParticipantDto>,
    pub started_at: i64,
    /// Ephemeral ICE/TURN entries minted for this call (stage 3B). For a
    /// federated call both nodes append their own short-lived credentials, so
    /// the client can relay through either peer's strict-NAT relay. Old relays
    /// omit the field and clients keep using their local `ice_config`.
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
    /// Home node of the remote participant in a federated direct call. Used by
    /// the overlay to draw a compact node badge; `None` for local calls.
    #[serde(default)]
    pub peer_node_id: Option<String>,
    #[serde(default)]
    pub peer_node_name: Option<String>,
}

impl CallDto {
    pub fn participant(&self, user_id: &str) -> Option<&CallParticipantDto> {
        self.participants.iter().find(|p| p.user_id == user_id)
    }

    pub fn state_of(&self, user_id: &str) -> Option<CallParticipantState> {
        self.participant(user_id).map(|p| p.state)
    }

    pub fn count(&self, state: CallParticipantState) -> usize {
        self.participants
            .iter()
            .filter(|p| p.state == state)
            .count()
    }
}

/// WebRTC signalling payload. SDP and ICE candidates are opaque to the relay;
/// it only routes them between two participants of the same call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum CallSignal {
    Offer {
        sdp: String,
    },
    Answer {
        sdp: String,
    },
    IceCandidate {
        candidate: String,
        #[serde(default)]
        sdp_mid: Option<String>,
        #[serde(default)]
        sdp_mline_index: Option<i32>,
    },
    /// UI hint so peers can show a muted-mic / camera-off badge. No media.
    MediaState {
        audio_enabled: bool,
        video_enabled: bool,
    },
}

/// Coarse media categories used by the storage screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Photo,
    Video,
    VideoNote,
    Voice,
    /// A regular audio file (music, podcasts) — distinct from a recorded voice
    /// note because the UI renders it with a full player instead of a wave bar.
    Audio,
    #[default]
    File,
}

impl MediaKind {
    pub const ALL: [MediaKind; 6] = [
        MediaKind::Photo,
        MediaKind::Video,
        MediaKind::VideoNote,
        MediaKind::Voice,
        MediaKind::Audio,
        MediaKind::File,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Photo => "photo",
            MediaKind::Video => "video",
            MediaKind::VideoNote => "video_note",
            MediaKind::Voice => "voice",
            MediaKind::Audio => "audio",
            MediaKind::File => "file",
        }
    }

    /// Russian label used by the UI and the settings breakdown.
    pub fn label_ru(self) -> &'static str {
        match self {
            MediaKind::Photo => "фото",
            MediaKind::Video => "видео",
            MediaKind::VideoNote => "кружки",
            MediaKind::Voice => "голосовые",
            MediaKind::Audio => "аудио",
            MediaKind::File => "Файлы",
        }
    }

    /// Whether the client should run the photo compressor.
    pub fn is_photo(self) -> bool {
        matches!(self, MediaKind::Photo)
    }

    /// Whether the client should run the video transcoder.
    pub fn is_video(self) -> bool {
        matches!(self, MediaKind::Video | MediaKind::VideoNote)
    }

    /// Default file extension for stored blobs.
    pub fn default_ext(self) -> &'static str {
        match self {
            MediaKind::Photo => "jpg",
            MediaKind::Video | MediaKind::VideoNote => "mp4",
            MediaKind::Voice => "ogg",
            MediaKind::Audio => "mp3",
            MediaKind::File => "bin",
        }
    }

    /// Default MIME type for the produced blob.
    pub fn default_mime(self) -> &'static str {
        match self {
            MediaKind::Photo => "image/jpeg",
            MediaKind::Video | MediaKind::VideoNote => "video/mp4",
            MediaKind::Voice => "audio/ogg",
            MediaKind::Audio => "audio/mpeg",
            MediaKind::File => "application/octet-stream",
        }
    }
}

impl fmt::Display for MediaKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MediaKind {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "photo" => Ok(MediaKind::Photo),
            "video" => Ok(MediaKind::Video),
            "video_note" => Ok(MediaKind::VideoNote),
            "voice" => Ok(MediaKind::Voice),
            "audio" => Ok(MediaKind::Audio),
            "file" => Ok(MediaKind::File),
            other => Err(ProtocolError::UnknownMediaKind(other.to_string())),
        }
    }
}

/// Kind of a chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Text,
    Media,
    /// Server-generated event line (group renamed, member added/removed…).
    /// Never carries private message text, so plaintext storage is safe.
    System,
    /// End-to-end encrypted call history card (E2E body is opaque JSON).
    Call,
    /// A kind introduced by a newer peer. Kept as an opaque row so an older
    /// client never fails to parse (or drop) the whole message.
    Unknown,
}

impl<'de> Deserialize<'de> for MessageKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(MessageKind::from_str_opt(&raw).unwrap_or(MessageKind::Unknown))
    }
}

impl MessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MessageKind::Text => "text",
            MessageKind::Media => "media",
            MessageKind::System => "system",
            MessageKind::Call => "call",
            MessageKind::Unknown => "unknown",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "text" => Some(MessageKind::Text),
            "media" => Some(MessageKind::Media),
            "system" => Some(MessageKind::System),
            "call" => Some(MessageKind::Call),
            _ => None,
        }
    }
}

/// Emoji allowed by the quick-reaction bar.
pub const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "🔥", "😂", "😮", "😢"];

/// Aggregated reaction pill: every user who picked this emoji. The client
/// derives the count and its own highlight from `user_ids`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionDto {
    pub emoji: String,
    #[serde(default)]
    pub user_ids: Vec<String>,
}

/// Chat type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Direct,
    Group,
    /// Personal “Saved messages” chat: every user has exactly one, and its only
    /// member is the owner (messages are E2E-wrapped to all of the owner's
    /// devices).
    Saved,
}

impl ChatKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChatKind::Direct => "direct",
            ChatKind::Group => "group",
            ChatKind::Saved => "saved",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "direct" => Some(ChatKind::Direct),
            "group" => Some(ChatKind::Group),
            "saved" => Some(ChatKind::Saved),
            _ => None,
        }
    }
}

/// Lifecycle of a relayed blob on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayStatus {
    Relay,
    Delivered,
    Deleted,
}

impl RelayStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayStatus::Relay => "relay",
            RelayStatus::Delivered => "delivered",
            RelayStatus::Deleted => "deleted",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "relay" => Some(RelayStatus::Relay),
            "delivered" => Some(RelayStatus::Delivered),
            "deleted" => Some(RelayStatus::Deleted),
            _ => None,
        }
    }
}

/// Aggregated presence of one account.
///
/// Wire compatibility: every DTO that already carried `online: bool` keeps it
/// (`true` for `online` and `away`, `false` for `offline`), so a 0.6.0 client
/// still renders the right green dot / “был(а) в сети”. The tri-state value
/// travels in an additive `presence_status` field that old peers simply ignore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    /// At least one live session reported activity.
    #[default]
    Online,
    /// The desktop app is running but the user has not touched the machine for
    /// the configured idle window (the mobile/PWA clients never send this).
    Away,
    /// No live session is active (all sockets gone or explicitly hidden).
    Offline,
}

impl PresenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Away => "away",
            Self::Offline => "offline",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "online" => Some(Self::Online),
            "away" => Some(Self::Away),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }

    /// `away` still counts as reachable: an awake machine holds the session.
    pub fn is_online(self) -> bool {
        !matches!(self, Self::Offline)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserDto {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub created_at: i64,
    /// Base64 X25519 identity public key. `None` for legacy users that have not
    /// logged in with an E2E-capable client yet.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Server-wide administrator (invite management). Not the same thing as a
    /// group admin role inside one chat.
    #[serde(default)]
    pub is_server_admin: bool,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// Free-form “about me” line (max 300 chars), editable by the owner.
    #[serde(default)]
    pub bio: Option<String>,
    /// Whether this user shares read receipts (`✓✓`). Off means the client does
    /// not send `MarkChatRead` and peers never learn the read position.
    #[serde(default = "default_true")]
    pub read_receipts_enabled: bool,
    /// Opt-in: show this account in the cross-node nickname directory when the
    /// node itself is public (`directory_public`). Off by default.
    #[serde(default)]
    pub discoverable: bool,
    /// Who may start a direct conversation first: `everyone` (through the
    /// «Запросы» folder), `trusted_nodes` (own and allowlisted nodes only) or
    /// `contacts_only` (only an already accepted chat / personal link).
    #[serde(default = "default_dm_privacy")]
    pub dm_privacy: String,
    /// Stage 6: version of the node's legal documents this account accepted.
    /// `0` means nothing was accepted (legacy accounts and nodes without
    /// acceptance requirements); the client shows a banner when the node
    /// requires acceptance and this is behind the current version.
    #[serde(default)]
    pub legal_accepted_version: u32,
    /// Unix time in milliseconds when the acceptance was recorded.
    #[serde(default)]
    pub legal_accepted_at: Option<i64>,
    /// Cosmetic only. Neither the signed token nor its ID is shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_tier: Option<String>,
    /// Unix milliseconds; absent for a permanent perk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_expires_at: Option<i64>,
}

impl UserDto {
    pub fn without_expired_perk(mut self, now: i64) -> Self {
        if self.perk_expires_at.is_some_and(|end| end <= now) {
            self.perk_tier = None;
            self.perk_expires_at = None;
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatDto {
    pub id: String,
    pub kind: ChatKind,
    pub title: String,
    pub peer_id: Option<String>,
    /// Login or federated handle. The visible title need not be unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_username: Option<String>,
    /// Direct chat with a user of another node: the peer's canonical node id.
    /// `None` for local chats, so an old relay and a local chat stay unchanged.
    #[serde(default)]
    pub peer_node_id: Option<String>,
    /// Human name of the remote node (`/api/node/info`), for the federated badge.
    #[serde(default)]
    pub peer_node_name: Option<String>,
    /// Stage 3A: the node that owns a federated group. `None` for a local chat;
    /// `Some(node_id)` means membership, roles, metadata and message sequence
    /// are authoritative on that node and reached over S2S `group.*` events.
    #[serde(default)]
    pub owner_node_id: Option<String>,
    /// Human name of the owning node, for «Владелец группы: …».
    #[serde(default)]
    pub owner_node_name: Option<String>,
    pub created_at: i64,
    pub last_message_at: i64,
    pub last_message: Option<String>,
    /// Sender of `last_message` when the relay can see it (plaintext previews);
    /// E2E chats leave it empty and the client uses its own decrypted tail.
    #[serde(default)]
    pub last_message_sender_id: Option<String>,
    pub unread: i64,
    /// Role of the requesting user in this chat (`admin` only for a group owner).
    #[serde(default)]
    pub role: ChatMemberRole,
    /// Direct chats: whether the peer currently holds a live WebSocket.
    /// `true` for both `online` and `away` so 0.6.0 clients render a dot.
    #[serde(default)]
    pub peer_online: bool,
    /// Direct chats: tri-state presence. Absent from relays older than 0.6.1;
    /// the client then falls back to `peer_online`.
    #[serde(default)]
    pub peer_presence_status: Option<PresenceStatus>,
    /// Direct chats: last time the peer was seen online (Unix ms).
    #[serde(default)]
    pub peer_last_seen_at: Option<i64>,
    /// Pinned message (shown as a bar above the history).
    #[serde(default)]
    pub pinned_message_id: Option<String>,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// Group/direct chat description (max 500 chars), editable by an admin.
    #[serde(default)]
    pub description: Option<String>,
    /// Requesting user's own read position (highest `seq` marked read).
    #[serde(default)]
    pub last_read_seq: i64,
    /// Requesting user's own “Очистить историю” boundary: every message with
    /// `seq <= cleared_before_seq` was cleared on one of this account's
    /// devices and must stay hidden everywhere. Only the sequence number
    /// is needed to synchronize this boundary.
    #[serde(default)]
    pub cleared_before_seq: i64,
    /// Highest `seq` read by any *other* member — drives `✓✓` for own messages.
    #[serde(default)]
    pub peer_read_seq: i64,
    /// News channel: only the owner/admin publishes feed posts, everyone else
    /// can read and (optionally) comment in a thread.
    #[serde(default)]
    pub is_channel: bool,
    /// News channel: comments under feed posts are allowed.
    #[serde(default)]
    pub comments_enabled: bool,
    /// The node's own «Объявления узла» channel. Every account on this node is
    /// enrolled automatically and it accepts node-administrator publications.
    #[serde(default)]
    pub is_official: bool,
    /// `none` (normal/accepted chat), `incoming_request` (a stranger's first
    /// message is waiting in «Запросы») or `outgoing_request` (our first message
    /// awaits the peer's decision).
    #[serde(default = "default_request_state")]
    pub request_state: String,
}

/// Live status of a federated group as seen by a member: who owns it and
/// whether the owner node is currently reachable. `pending_events` is how many
/// actions/messages of this node still wait in the federation outbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupFederationStatus {
    /// `false` for a fully local group (no owner node).
    pub federated: bool,
    #[serde(default)]
    pub owner_node_id: Option<String>,
    #[serde(default)]
    pub owner_node_name: Option<String>,
    /// Stage 4A: public base URL of the owning node when known, so a portable
    /// snapshot can carry peer hints for disaster-recovery migration.
    #[serde(default)]
    pub owner_node_url: Option<String>,
    /// `true` unless the last delivery to the owner failed or the peer is
    /// blocked. The check is passive: it never pings the foreign node.
    pub reachable: bool,
    pub pending_events: i64,
    #[serde(default)]
    pub last_error: Option<String>,
}

pub const REQUEST_STATE_NONE: &str = "none";
pub const REQUEST_STATE_INCOMING: &str = "incoming_request";
pub const REQUEST_STATE_OUTGOING: &str = "outgoing_request";

pub const DM_PRIVACY_EVERYONE: &str = "everyone";
pub const DM_PRIVACY_TRUSTED_NODES: &str = "trusted_nodes";
pub const DM_PRIVACY_CONTACTS_ONLY: &str = "contacts_only";

fn default_dm_privacy() -> String {
    DM_PRIVACY_EVERYONE.to_string()
}

fn default_request_state() -> String {
    REQUEST_STATE_NONE.to_string()
}

/// Parse and validate `dm_privacy` values from the wire.
pub fn parse_dm_privacy(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        DM_PRIVACY_EVERYONE => Some(DM_PRIVACY_EVERYONE),
        DM_PRIVACY_TRUSTED_NODES => Some(DM_PRIVACY_TRUSTED_NODES),
        DM_PRIVACY_CONTACTS_ONLY => Some(DM_PRIVACY_CONTACTS_ONLY),
        _ => None,
    }
}

/// One account shown in the server administrator's access list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminUserDto {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub created_at: i64,
    #[serde(default)]
    pub invited_by_code: Option<String>,
    pub is_server_admin: bool,
    /// Whether the account has TOTP enabled (admin panel shows it).
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub backup_mode: RecoveryMode,
    /// Whether this account is temporarily banned by the server administrator.
    #[serde(default)]
    pub banned: bool,
}

/// Max characters of a feedback report text / contact / attached logs.
pub const FEEDBACK_MAX_TEXT: usize = 4000;
pub const FEEDBACK_MAX_CONTACT: usize = 200;
pub const FEEDBACK_MAX_LOGS: usize = 64 * 1024;
pub const FEEDBACK_MAX_META: usize = 500;

/// Maximum HTTP body size including JSON and base64 overhead.
pub const DEVELOPER_FEEDBACK_MAX_BODY: usize = 327_680;
pub const DEVELOPER_FEEDBACK_MAX_KID: usize = 64;
pub const DEVELOPER_FEEDBACK_MAX_TEXT_CHARS: usize = 4_000;
pub const DEVELOPER_FEEDBACK_MAX_CONTACT_CHARS: usize = 200;
pub const DEVELOPER_FEEDBACK_MAX_LOGS_BYTES: usize = 65_536;
pub const DEVELOPER_FEEDBACK_MAX_PLATFORM_CHARS: usize = 500;
pub const DEVELOPER_FEEDBACK_MAX_APP_VERSION_CHARS: usize = 64;

/// Category of a report sent to the software developers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeveloperFeedbackKind {
    Bug,
    Suggestion,
}

/// Plaintext for local sealing and opening only. Never submitted as an API body.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeveloperFeedbackPayload {
    pub kind: DeveloperFeedbackKind,
    pub text: String,
    pub contact: Option<String>,
    pub logs: Option<String>,
    pub platform: String,
    pub app_version: String,
}

/// Processing state for a developer-feedback report.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeveloperFeedbackStatus {
    New,
    Resolved,
}

/// Versioned, opaque payload encrypted to the developer's X25519 public key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeveloperFeedbackEnvelope {
    pub v: u8,
    pub kid: String,
    pub epk: String,
    pub nonce: String,
    pub ciphertext: String,
}

/// Developer-feedback inbox record. Times are Unix milliseconds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DeveloperFeedbackRecord {
    pub id: String,
    pub key_id: String,
    pub envelope: DeveloperFeedbackEnvelope,
    pub status: DeveloperFeedbackStatus,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
}

/// «Жалобы и предложения»: what the user is reporting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    Bug,
    Suggestion,
    Complaint,
}

impl FeedbackKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Suggestion => "suggestion",
            Self::Complaint => "complaint",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "bug" => Some(Self::Bug),
            "suggestion" => Some(Self::Suggestion),
            "complaint" => Some(Self::Complaint),
            _ => None,
        }
    }
}

/// `POST /api/feedback` — works signed in or anonymously (login screen).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackRequest {
    pub kind: FeedbackKind,
    pub text: String,
    #[serde(default)]
    pub contact: Option<String>,
    /// Sanitized diagnostic log (no messages, passwords or tokens).
    #[serde(default)]
    pub logs: Option<String>,
    /// `Windows 0.1.2`, `PWA iOS`… — free text from the client.
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackCreated {
    pub id: String,
}

/// One report in the administrator's inbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackReportDto {
    pub id: String,
    pub kind: FeedbackKind,
    pub text: String,
    #[serde(default)]
    pub contact: Option<String>,
    #[serde(default)]
    pub logs: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    /// `new` | `resolved`.
    pub status: String,
    pub created_at: i64,
    #[serde(default)]
    pub resolved_at: Option<i64>,
}

/// `PATCH /api/admin/feedback/:id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackStatusRequest {
    pub status: String,
}

/// Result of `GET /api/invites/validate/:code` — deliberately carries no
/// private data, only whether a link can still be used.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InviteValidation {
    pub valid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One row of `GET /api/users/search` — a registered user the caller may
/// invite. Never carries secrets: no password hash, no sessions, no email.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserSearchResult {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// Stage 3A: filled only for a row that came from the cross-node nickname
    /// directory. `username` then holds the canonical `name@node` address, so a
    /// picker can add the person to a federated group directly.
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub node_name: Option<String>,
    /// Cosmetic supporter perk; expiry is filtered by the server before exposure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_expires_at: Option<i64>,
}

/// One incoming group invitation as seen by the invitee.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupInviteDto {
    pub id: String,
    pub chat_id: String,
    pub chat_title: String,
    #[serde(default)]
    pub chat_description: Option<String>,
    #[serde(default)]
    pub chat_avatar_hash: Option<String>,
    pub member_count: i64,
    pub inviter_id: String,
    pub inviter_username: String,
    pub inviter_display_name: String,
    pub created_at: i64,
}

/// One `pending` invitation as seen by a group admin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupInviteInfo {
    pub id: String,
    pub chat_id: String,
    pub invitee_id: String,
    pub invitee_username: String,
    pub invitee_display_name: String,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    pub inviter_id: String,
    pub created_at: i64,
}

/// One entry of the caller's personal blacklist.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockedUserDto {
    pub user_id: String,
    pub username: String,
    pub display_name: String,
    pub created_at: i64,
}

/// Opaque, already-encrypted history bundle for the user's other devices.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncBundleRequest {
    pub bundle: String,
    /// When set, the bundle is sealed for this device and only that device is
    /// notified. `None` keeps the old passphrase workflow.
    #[serde(default)]
    pub target_device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncBundleDto {
    #[serde(default)]
    pub id: String,
    pub bundle: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Lifetime of a device-to-device sync bundle (15 minutes).
pub const SYNC_BUNDLE_TTL_MS: i64 = 15 * 60 * 1000;

/// Metadata of a blob travelling through the relay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct MediaInfo {
    pub media_id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
}

/// Files above this size are sent as `SVYZCH01` chunks with resumable uploads.
pub const MEDIA_CHUNKED_THRESHOLD_BYTES: u64 = 1024 * 1024;
/// FastCDC upper bound (an encrypted frame adds the 16-byte AEAD tag).
pub const MEDIA_CHUNK_MAX_BYTES: u32 = 1024 * 1024;
/// An unfinished upload session is dropped after this long.
pub const MEDIA_UPLOAD_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// Open a resumable media upload. Metadata is fixed at init so every chunk PUT
/// is a tiny opaque body the relay can hash without parsing anything else.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaUploadInitRequest {
    pub message_id: String,
    pub chat_id: String,
    pub kind: MediaKind,
    pub mime: String,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    pub size_bytes: i64,
    pub chunk_count: u32,
    #[serde(default)]
    pub sha256: Option<String>,
    /// BLAKE3 of the whole ciphertext container (not the plaintext).
    #[serde(default)]
    pub blake3: Option<String>,
    #[serde(default)]
    pub e2e: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// Set when this upload is a comment of a channel feed post.
    #[serde(default)]
    pub thread_root_id: Option<String>,
    /// Encrypted preview uploaded before the original (stage 2D).
    #[serde(default)]
    pub preview_media_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaUploadInitResponse {
    pub upload_id: String,
    pub chunk_count: u32,
}

/// Result of `POST /api/media/preview`: an encrypted thumbnail blob that the
/// original upload then links to its message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewUploadResponse {
    pub media_id: String,
    pub size_bytes: i64,
    pub sha256: String,
}

/// Resumable-upload status: which chunk indices are already stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaUploadStatus {
    pub upload_id: String,
    pub message_id: String,
    pub chat_id: String,
    pub chunk_count: u32,
    pub size_bytes: i64,
    pub chunks: Vec<u32>,
    pub received_bytes: i64,
    pub completed: bool,
    #[serde(default)]
    pub media_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageDto {
    pub id: String,
    pub chat_id: String,
    pub sender_id: String,
    pub seq: i64,
    pub kind: MessageKind,
    /// Plaintext body. E2E messages store an [`E2eEnvelope`] and set this to `None`.
    #[serde(default)]
    pub body: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub media: Option<MediaInfo>,
    /// End-to-end envelope with the ciphertext and per-recipient wrapped keys.
    #[serde(default)]
    pub e2e: Option<E2eEnvelope>,
    /// Message this one quotes, if any.
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// When the author last re-encrypted the body (Unix ms).
    #[serde(default)]
    pub edited_at: Option<i64>,
    /// Deleted for everyone: body/envelope/media are gone.
    #[serde(default)]
    pub deleted: bool,
    /// Aggregated reactions, newest last.
    #[serde(default)]
    pub reactions: Vec<ReactionDto>,
    /// Feed post this row is a comment of. `None` for every normal message and
    /// for the channel feed posts themselves; comments never appear in the feed.
    #[serde(default)]
    pub thread_root_id: Option<String>,
    /// Feed posts only: number of non-deleted comments under this post.
    #[serde(default)]
    pub comments_count: i64,
    /// Feed posts only: number of unique accounts that opened the post.
    #[serde(default)]
    pub views_count: i64,
}

/// One tombstone produced by “delete for everyone”.
///
/// The relay keeps the deleted row (body/envelope/media are already wiped) and
/// stamps it with a value that strictly increases per chat. A device that was
/// offline asks for everything newer than its cursor, so deletions of old
/// messages are still delivered after a reconnect — `messages?after_seq=`
/// cannot do that, because it only returns live rows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageDeletionDto {
    pub message_id: String,
    pub chat_id: String,
    /// Monotonic per-chat tombstone stamp (Unix ms, bumped on collision).
    pub deleted_at: i64,
    /// Set when the deleted row was a comment of a channel feed post, so the
    /// client can refresh that post's counter without re-downloading it.
    #[serde(default)]
    pub thread_root_id: Option<String>,
}

/// One recipient's copy of the message key, encrypted with a key derived from
/// `ECDH(ephemeral_secret, recipient_public)` + HKDF-SHA256.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WrappedKey {
    pub user_id: String,
    /// Device this copy is addressed to. Empty for legacy (v1) envelopes that
    /// only had one key per user.
    #[serde(default)]
    pub device_id: Option<String>,
    /// Base64 XChaCha20Poly1305(msg_key).
    pub wrapped_key: String,
    /// Base64 24-byte nonce used for `wrapped_key`.
    pub key_nonce: String,
}

/// Opaque E2E container stored by the server and forwarded to recipients.
/// The relay never has any of the keys needed to read it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct E2eEnvelope {
    pub e2e_version: u32,
    /// Base64 32-byte X25519 ephemeral public key.
    pub ephemeral_public: String,
    /// Base64 XChaCha20Poly1305(payload).
    pub ciphertext: String,
    /// Base64 24-byte nonce used for `ciphertext`.
    pub nonce: String,
    pub wrapped_keys: Vec<WrappedKey>,
}

/// One active device of a chat member. Each device has its own X25519 key so a
/// second login never overwrites (and never needs) the first device's key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMemberDevice {
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub public_key: Option<String>,
}

/// A chat member's published identity key (used by the sender to wrap keys).
/// `devices` carries every active device; `public_key` stays as the legacy
/// account-level key for clients that predate multi-device support.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMemberKey {
    pub user_id: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub role: ChatMemberRole,
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_expires_at: Option<i64>,
}

// ---------------------------------------------------------------------------
// Stage 4A — portable identity and cryptographic node migration
// ---------------------------------------------------------------------------

/// Domain separator of the canonical identity-bind payload. The exact string
/// is `svyaz-identity-bind-v1|<username>|<node_id>|<timestamp>`.
pub const IDENTITY_BIND_DOMAIN: &str = "svyaz-identity-bind-v1";
/// Domain separator of the portable migration certificate signature.
pub const IDENTITY_MIGRATE_DOMAIN: &str = "svyaz-identity-migrate-v1";

/// Canonical bytes signed by the client's permanent Ed25519 identity root key
/// to prove ownership of `identity_pubkey` for a local account.
pub fn identity_bind_payload(username: &str, node_id: &str, timestamp: i64) -> String {
    format!("{IDENTITY_BIND_DOMAIN}|{username}|{node_id}|{timestamp}")
}

fn default_migration_version() -> u32 {
    1
}

/// A self-signed, portable proof that one permanent identity (`identity_pubkey`)
/// moved from `old_username@old_node_id` to `new_username@new_node_id`.
///
/// Neither the old nor the new server ever holds the private Ed25519 key, so
/// only the user's own device can issue a certificate that verifies against
/// `identity_pubkey`. `migration_seq` is strictly increasing per identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationCert {
    #[serde(default = "default_migration_version")]
    pub version: u32,
    /// Standard base64 Ed25519 public key of the portable identity root.
    pub identity_pubkey: String,
    pub old_username: String,
    pub old_node_id: String,
    pub new_username: String,
    pub new_node_id: String,
    /// Public base URL of the new home node (`https://host[:port]`).
    #[serde(default)]
    pub new_node_url: String,
    pub migration_seq: u64,
    pub issued_at: i64,
    /// Standard base64 Ed25519 signature over [`Self::signing_payload`].
    #[serde(default)]
    pub signature: String,
}

impl MigrationCert {
    /// Canonical signed payload: domain, version and every field except
    /// `signature`, in a fixed order. `new_node_url` is normalized without a
    /// trailing slash by the issuer before signing.
    pub fn signing_payload(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            IDENTITY_MIGRATE_DOMAIN,
            self.version,
            self.identity_pubkey,
            self.old_username,
            self.old_node_id,
            self.new_username,
            self.new_node_id,
            self.new_node_url.trim_end_matches('/'),
            self.migration_seq,
            self.issued_at,
        )
    }

    pub fn canonical_old_handle(&self) -> String {
        format!("{}@{}", self.old_username, self.old_node_id)
    }

    pub fn canonical_new_handle(&self) -> String {
        format!("{}@{}", self.new_username, self.new_node_id)
    }
}

/// `POST /api/account/identity/bind` — prove ownership of a portable identity
/// root key for the currently authenticated local account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BindIdentityRequest {
    pub identity_pubkey: String,
    pub timestamp: i64,
    pub signature: String,
}

/// `GET /api/account/identity/status` — the local account's bound identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IdentityStatus {
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub migration_seq: i64,
    #[serde(default)]
    pub migrated_to: Option<String>,
    #[serde(default)]
    pub migration_cert: Option<MigrationCert>,
}

/// `POST /api/account/migrate-out` — old node records that the identity moved.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrateOutRequest {
    pub cert: MigrationCert,
}

/// One peer that a migration notification was sent to (or attempted).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationNodeStatus {
    pub node_id: String,
    #[serde(default)]
    pub node_name: String,
    /// `confirmed` (delivered), `queued` (still in the federation outbox),
    /// `rejected` (the peer answered 4xx) or `failed` (delivery error).
    pub status: String,
    /// Human-readable delivery error for `rejected` / `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `POST /api/account/migrate-out` reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrateOutResponse {
    pub migrated_to: String,
    pub migration_seq: i64,
    #[serde(default)]
    pub notified_nodes: Vec<MigrationNodeStatus>,
}

/// A peer node hint supplied by the client during a migration (typically the
/// home nodes of contacts and federated group owners).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationPeerHint {
    pub node_id: String,
    #[serde(default)]
    pub base_url: String,
}

/// `POST /api/account/migration/probe-node` — server-side fetch of another
/// node's signed `/api/node/info` for the migration wizard. The server only
/// enforces URL/SSRF rules and returns the raw JSON; the client verifies the
/// Ed25519 signature and `node_id` itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeMigrationNodeRequest {
    pub url: String,
}

/// `POST /api/account/migrate-in` — new node stores the certificate and
/// notifies the listed peer nodes directly (disaster recovery: old node dead).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrateInRequest {
    pub cert: MigrationCert,
    #[serde(default)]
    pub peers: Vec<MigrationPeerHint>,
}

/// `POST /api/account/migrate-in` reply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrateInResponse {
    pub migration_seq: i64,
    #[serde(default)]
    pub notified_nodes: Vec<MigrationNodeStatus>,
}

/// Contact record inside a portable encrypted account snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SnapshotContact {
    /// Canonical cross-node handle `<username>@<node_id>`.
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub node_url: Option<String>,
    #[serde(default)]
    pub local_alias: Option<String>,
}

/// Direct chat record inside a portable encrypted account snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SnapshotChat {
    pub chat_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    /// Canonical peer handle for direct chats (`alice@node`).
    #[serde(default)]
    pub peer_handle: Option<String>,
    #[serde(default)]
    pub peer_identity_pubkey: Option<String>,
    #[serde(default)]
    pub accepted: bool,
    #[serde(default)]
    pub local_alias: Option<String>,
}

/// Federated group record inside a portable encrypted account snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SnapshotGroup {
    pub chat_id: String,
    pub owner_node_id: String,
    #[serde(default)]
    pub owner_node_url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub key_epoch: i64,
}

/// Plaintext payload of a portable encrypted account snapshot. The whole struct
/// is serialized and encrypted with Argon2id + XChaCha20Poly1305 before leaving
/// the device; the server never sees any of these fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AccountSnapshotData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratchet_trust: Option<ratchet::PortableTrust>,
    #[serde(default = "default_migration_version")]
    pub version: u32,
    #[serde(default)]
    pub identity_pubkey: String,
    /// Standard base64 Ed25519 seed of the permanent identity root key.
    #[serde(default)]
    pub identity_root_secret: String,
    #[serde(default)]
    pub old_username: String,
    #[serde(default)]
    pub old_node_id: String,
    #[serde(default)]
    pub old_node_url: String,
    #[serde(default)]
    pub device_id: String,
    /// Standard base64 X25519 secret of the current device identity.
    #[serde(default)]
    pub identity_secret: String,
    #[serde(default)]
    pub migration_seq: u64,
    #[serde(default)]
    pub exported_at: i64,
    #[serde(default)]
    pub contacts: Vec<SnapshotContact>,
    #[serde(default)]
    pub chats: Vec<SnapshotChat>,
    #[serde(default)]
    pub groups: Vec<SnapshotGroup>,
}

// ---------------------------------------------------------------------------
// HTTP payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    /// Base64 X25519 identity public key generated on the first run of a profile.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Human readable device label shown in the session list.
    #[serde(default)]
    pub device_name: Option<String>,
    /// Stable per-installation UUID. The relay keeps one key per device, so a
    /// second login never overwrites the first device's key.
    #[serde(default)]
    pub device_id: Option<String>,
    /// Service/CLI login (release uploads, scripts). The session is created but
    /// no chat device row is published, so it can never block E2E sends for
    /// people whose chats include the owner.
    #[serde(default)]
    pub no_device: bool,
    /// Stage 4A: optional binding of a portable Ed25519 identity root key.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub identity_bind_timestamp: Option<i64>,
    #[serde(default)]
    pub identity_bind_signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub invite_code: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// Stage 4A: optional binding of a portable Ed25519 identity root key.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub identity_bind_timestamp: Option<i64>,
    #[serde(default)]
    pub identity_bind_signature: Option<String>,
    /// Stage 6: version of the node's legal documents the person accepted in
    /// the registration form. Required only when the node turns on
    /// `require_legal_acceptance`.
    #[serde(default)]
    pub accepted_legal_version: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct LegalChecks {
    pub terms: bool,
    pub privacy: bool,
    pub processing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registration {
    #[serde(flatten)]
    pub account: RegisterRequest,
    #[serde(default)]
    pub checks: LegalChecks,
}

/// `POST /api/account/accept-legal` — record acceptance of the current node
/// documents (used by the in-app banner for existing accounts).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptLegalRequest {
    pub version: u32,
    #[serde(default)]
    pub checks: LegalChecks,
}

/// Short legal summary published in the signed node profile. It carries no
/// document bodies, so it stays small and can be compared on every launch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegalSummary {
    /// Monotonic document version (`0` = node has no documents).
    pub version: u32,
    /// Registration requires the acceptance of exactly this version.
    pub require_acceptance: bool,
    pub has_terms: bool,
    pub has_privacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_processing: bool,
    /// Abuse/legal contact of the operator (empty = not configured).
    #[serde(default)]
    pub contact: String,
}

/// `GET /api/node/legal` — full public documents of the node. They are public
/// by nature (the operator must be able to show them before any account
/// exists), so the answer needs no session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegalDocuments {
    pub version: u32,
    pub require_acceptance: bool,
    #[serde(default)]
    pub contact: String,
    #[serde(default)]
    pub terms_markdown: String,
    #[serde(default)]
    pub privacy_markdown: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub processing_markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub user: UserDto,
    /// Device the session is bound to. The relay echoes the client value, or
    /// generates one for legacy clients that did not send it.
    #[serde(default)]
    pub device_id: String,
}

/// `POST /api/auth/login` reply when the account has TOTP enabled. No session
/// exists yet: the client must post the six-digit (or backup) code to
/// `POST /api/auth/login/2fa` together with this challenge token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginChallenge {
    pub requires_2fa: bool,
    pub challenge_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginTwoFactorRequest {
    pub challenge_token: String,
    /// Six-digit TOTP code or one of the `XXXX-XXXX` backup codes.
    pub code: String,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// Carry the CLI/service flag from the first step (`POST /api/auth/login`).
    #[serde(default)]
    pub no_device: bool,
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub identity_bind_timestamp: Option<i64>,
    #[serde(default)]
    pub identity_bind_signature: Option<String>,
}

/// How the server keeps the account's chat-key backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryMode {
    /// Legacy decoding fallback. The node can open the device secret backup.
    #[default]
    Server,
    /// New accounts start without server-readable escrow. Old messages require
    /// matching keys from a personal recovery package, device or offline backup.
    Strict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityStatus {
    pub totp_enabled: bool,
    #[serde(default)]
    pub backup_mode: RecoveryMode,
    #[serde(default)]
    pub has_recovery_key: bool,
    #[serde(default)]
    pub recovery_key_created_at: Option<i64>,
    /// Remaining one-time backup codes (never their values).
    #[serde(default)]
    pub backup_codes_left: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TotpSetupResponse {
    /// Base32 secret for manual entry. Shown once, never logged.
    pub secret_base32: String,
    /// `otpauth://` URL the client renders as a local QR code.
    pub otpauth_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TotpEnableRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TotpEnableResponse {
    pub backup_codes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupCodesResponse {
    pub backup_codes: Vec<String>,
}

/// Current password confirmation for sensitive account changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordConfirmRequest {
    pub current_password: String,
}

/// The escrowed device identity returned to the account owner (`server` mode).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityBackupDto {
    pub device_id: String,
    /// Base64 X25519 secret. Escrow is available only in server mode.
    pub identity_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityBackupRequest {
    pub device_id: String,
    pub identity_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryModeRequest {
    pub current_password: String,
    pub strict: bool,
}

/// Registers (or replaces) the personal recovery key. The server only ever sees
/// `auth_verifier` (derived by the client with a different HKDF label) and the
/// opaque `wrapped_backup`, so it cannot open the backup itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetRecoveryKeyRequest {
    pub current_password: String,
    pub auth_verifier: String,
    pub wrapped_backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryKeyInfo {
    pub created_at: i64,
}

/// Legacy single-step personal-key recovery request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoverWithKeyRequest {
    pub username: String,
    /// Client-derived verifier of the personal recovery key.
    pub recovery_key_verifier: String,
    pub new_password: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
}

/// “An administrator issued me a one-time reset code” path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoverWithAdminCodeRequest {
    pub username: String,
    pub code: String,
    pub new_password: String,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryResult {
    pub session: LoginResponse,
    /// Legacy key recovery returns the ciphertext here. Two-phase recovery
    /// returns it during prepare, before exchange.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_backup: Option<String>,
    /// Only admin-code recovery includes an available server backup inline.
    /// It can open messages addressed to the backed-up device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_backup: Option<IdentityBackupDto>,
    /// True exactly when the account is in server mode and
    /// `GET /api/account/identity-backup` can return a readable escrow whose
    /// `device_id` is non-empty, has no leading or trailing whitespace and is
    /// at most 128 bytes of UTF-8, with a standard Base64-encoded 32-byte
    /// `identity_secret`.
    #[serde(default)]
    pub server_backup_available: bool,
    /// True in strict mode. History requires matching keys from a device,
    /// personal recovery package or other backup.
    #[serde(default)]
    pub strict: bool,
}

/// Adopt a restored device identity on the freshly recovered session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebindDeviceRequest {
    pub device_id: String,
    pub device_name: String,
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminRecoveryCodeResponse {
    /// One-time `XXXX-XXXX-XXXX-XXXX` code, shown to the administrator once.
    pub code: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfoResponse {
    pub invite_required: bool,
    /// `true` while the server has no accounts: the first registration creates
    /// the administrator and needs no invite link.
    #[serde(default)]
    pub bootstrap_open: bool,
    pub turn_configured: bool,
    pub version: String,
    /// Protocol version this server speaks (`PROTOCOL_VERSION`).
    #[serde(default)]
    pub protocol_version: u32,
    /// Oldest client protocol this server still accepts. A client with a lower
    /// version keeps working in read-only mode; the UI shows a notice.
    #[serde(default)]
    pub min_protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_auth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
}

pub const WS_AUTH_FIRST_FRAME: &str = "first_frame";

/// Signed context for the separate LAN socket. Both peers generate a fresh
/// UUID v4 per connection. Ordered WS delivery makes counters implicit.
pub struct LanSession(String);

impl LanSession {
    pub fn hello(node_id: &str, nonce: &str, challenge: &str) -> String {
        format!("svyaz-lan-hello-v2|{node_id}|{nonce}|{challenge}")
    }

    pub fn new(node_id: &str, nonce: &str, challenge: &str, user: &str) -> Self {
        Self(format!("{node_id}|{nonce}|{challenge}|{user}"))
    }

    pub fn login(&self) -> String {
        format!("svyaz-lan-login-v2|{}", self.0)
    }

    pub fn from_client(&self, sequence: u64, request: &str) -> String {
        format!("svyaz-lan-send-v2|{}|{sequence}|{request}", self.0)
    }

    pub fn from_node(&self, sequence: u64, payload: &str) -> String {
        format!("svyaz-lan-frame-v2|{}|{sequence}|{payload}", self.0)
    }
}
pub const MIN_WS_CLIENT_VERSION: &str = "0.6.9";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatibilityStatus {
    Compatible,
    ServerOutdated,
    ClientOutdated,
}

/// An unparseable version is insufficient evidence to request an update.
fn semver_lt(left: &str, right: &str) -> bool {
    match (semver::Version::parse(left), semver::Version::parse(right)) {
        (Ok(a), Ok(b)) => a.cmp_precedence(&b).is_lt(),
        _ => false,
    }
}

impl ServerInfoResponse {
    /// `false` means the server already dropped this client's protocol: the UI
    /// must show “function unavailable” instead of calling newer endpoints.
    pub fn client_is_supported(&self, client_protocol: u32) -> bool {
        self.min_protocol_version <= client_protocol
    }

    pub fn ws_compatibility(
        &self,
        client_protocol: u32,
        client_version: &str,
    ) -> CompatibilityStatus {
        use CompatibilityStatus::*;
        if !self.client_is_supported(client_protocol)
            || self
                .min_client_version
                .as_deref()
                .is_some_and(|min| semver_lt(client_version, min))
        {
            return ClientOutdated;
        }
        match self.ws_auth.as_deref() {
            Some(WS_AUTH_FIRST_FRAME) => Compatible,
            Some(_) => ClientOutdated,
            // Legacy servers started accepting the first frame in 0.6.9.
            None if semver_lt(&self.version, "0.6.9") => ServerOutdated,
            None => Compatible,
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-config node identity (`GET /api/node/info`)
// ---------------------------------------------------------------------------

/// Registration policy of the node.
pub const REGISTRATION_MODE_INVITE_ONLY: &str = "invite_only";
pub const REGISTRATION_MODE_OPEN: &str = "open";

/// Server-to-server federation policy published at `GET /api/node/info`.
///
/// * [`FEDERATION_MODE_OFF`] — no S2S endpoints at all (the default).
/// * [`FEDERATION_MODE_ALLOWLIST`] — only peers approved by the administrator.
/// * [`FEDERATION_MODE_OPEN`] — an unknown peer that proves its key through
///   discovery is remembered as trusted-on-first-use.
pub const FEDERATION_MODE_OFF: &str = "off";
pub const FEDERATION_MODE_ALLOWLIST: &str = "allowlist";
pub const FEDERATION_MODE_OPEN: &str = "open";

/// Deep-link prefix of the first-run setup link (`svyaz-node://setup?...`).
pub const SETUP_DEEP_LINK_PREFIX: &str = "svyaz-node://setup";

/// Which optional subsystems this node actually runs. A client can hide the
/// “group call” button on a node without an SFU instead of failing on join.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct NodeCapabilities {
    /// Embedded WebRTC SFU (group calls).
    pub sfu: bool,
    /// STUN/TURN relay (one-to-one and group calls behind NAT).
    pub turn: bool,
    /// Adaptive QUIC/UDP transport (`GET /api/transport` is enabled).
    pub quic: bool,
    /// Built-in «Объявления узла» channel.
    pub announcements: bool,
}

impl NodeCapabilities {
    /// Stable, alphabetically sorted list of the enabled capabilities. This is
    /// part of the signed payload, so the order must never change.
    pub fn names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.announcements {
            out.push("announcements");
        }
        if self.quic {
            out.push("quic");
        }
        if self.sfu {
            out.push("sfu");
        }
        if self.turn {
            out.push("turn");
        }
        out
    }
}

/// Public node identity, signed with the node's long-lived Ed25519 key.
///
/// A client that reaches the node directly by IP (no domain, no CA) verifies
/// [`NodeInfoResponse::signature`] over [`NodeInfoResponse::signing_payload`] and
/// can then pin `node_id`/`public_key` on every later connection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeInfoResponse {
    /// Deterministic id derived from the public key (`svyaz1…`, base32).
    pub node_id: String,
    /// `Ed25519` public key, standard base64 (32 bytes).
    pub public_key: String,
    /// Short human-readable fingerprint, e.g. `A1B2-C3D4`.
    pub fingerprint: String,
    /// Operator-visible node name (`SVYAZ_NODE_NAME`), default «Узел Связь».
    pub node_name: String,
    /// Server build version (`SERVER_VERSION`).
    pub version: String,
    /// [`REGISTRATION_MODE_INVITE_ONLY`] or [`REGISTRATION_MODE_OPEN`].
    pub registration_mode: String,
    /// [`FEDERATION_MODE_OFF`], [`FEDERATION_MODE_ALLOWLIST`] or
    /// [`FEDERATION_MODE_OPEN`]. Part of the signed payload.
    pub federation_mode: String,
    pub capabilities: NodeCapabilities,
    /// `true` while the node has no administrator yet (first-run setup).
    pub setup_required: bool,
    /// Unix time in milliseconds of this answer.
    pub timestamp: i64,
    /// Base64 Ed25519 signature over [`Self::signing_payload`].
    pub signature: String,
}

impl NodeInfoResponse {
    /// Canonical bytes the node signs. Newline separated, fixed field order, so
    /// a client in any language can reproduce it byte for byte:
    ///
    /// ```text
    /// svyaz-node-info-v1
    /// <node_id>
    /// <public_key>
    /// <node_name>
    /// <version>
    /// <registration_mode>
    /// <federation_mode>
    /// <announcements,quic,sfu,turn>   (enabled, sorted, comma separated)
    /// <0|1>                            (setup_required)
    /// <timestamp>
    /// ```
    pub fn signing_payload(&self) -> String {
        format!(
            "svyaz-node-info-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.node_id,
            self.public_key,
            self.node_name,
            self.version,
            self.registration_mode,
            self.federation_mode,
            self.capabilities.names().join(","),
            u8::from(self.setup_required),
            self.timestamp,
        )
    }

    pub fn is_invite_only(&self) -> bool {
        self.registration_mode == REGISTRATION_MODE_INVITE_ONLY
    }
}

/// `POST /api/setup/claim` — redeem the one-time bootstrap token printed at the
/// first start and create the node administrator. The request mirrors the
/// ordinary registration payload plus the token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupClaimRequest {
    /// One-time token from `svyaz-node://setup?...` (never stored in clear).
    pub setup_token: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    /// Stage 4A: proof-of-possession of the portable identity root key. A
    /// snapshot imported before the first-admin claim supplies its root here.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub identity_bind_timestamp: Option<i64>,
    #[serde(default)]
    pub identity_bind_signature: Option<String>,
}

/// Result of `GET /api/transport`.
///
/// When the relay has an obfuscated UDP listener it publishes everything the
/// client needs to dial it directly: the public host/port, the 32-byte
/// transport PSK (`key_hex`) and the BLAKE3 fingerprint of the self-signed
/// QUIC certificate (`cert_blake3`). With no listener only `enabled: false`
/// is present, so old clients and the PWA stay on HTTPS/WSS 443.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TransportInfo {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_blake3: Option<String>,
}

impl TransportInfo {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            protocol: None,
            host: None,
            udp_port: None,
            key_hex: None,
            cert_blake3: None,
        }
    }
}

/// One published client build in the self-hosted update channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub platform: String,
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub filename: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub uploaded_at: i64,
    /// Optional iOS TestFlight invite link for builds that are distributed
    /// outside the relay channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub testflight_url: Option<String>,
}

/// Answer of `GET /api/admin/update-check`: the node compares its own build with
/// an operator-configured release manifest (GitHub Releases or any static host).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckResponse {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    /// Download page of the new build (strictly `https://`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default)]
    pub notes: String,
    /// SHA-256 of the published file, when the manifest carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Highest release protocol this build understands. Bump when a frame or DTO
/// stops being backward compatible; older clients then show “function
/// unavailable” instead of failing to parse.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInfo {
    /// Stable session id (safe to show in the UI, unlike the secret token).
    pub id: String,
    pub device_name: String,
    pub created_at: i64,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    /// Whether this is the session that made the request.
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Whether the device behind this session published an E2E public key.
    /// Old/service sessions without one are listed in Settings but cannot
    /// receive encrypted messages.
    #[serde(default)]
    pub has_e2e_key: bool,
}

/// Publish (or repair) the E2E public key of the device bound to the current
/// session. Sent by a client on start when its earlier publication failed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishDeviceKeyRequest {
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
    #[serde(default)]
    pub revoke_other_sessions: bool,
}

/// Opaque platform push token (APNs today, FCM-compatible shape for later).
/// The relay stores it as-is and never learns what a notification says.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushTokenRequest {
    /// `"ios"` or `"android"`.
    pub platform: String,
    pub token: String,
    /// APNs sandbox endpoint (`api.sandbox.push.apple.com`).
    #[serde(default)]
    pub sandbox: bool,
}

/// Browser push subscription (`PushSubscription.toJSON()` of a Service Worker).
/// The server keeps only the opaque endpoint and key material; the payload it
/// later sends is never anything but an event kind.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPushSubscribeRequest {
    pub endpoint: String,
    /// base64url P-256 public key (`getKey("p256dh")`).
    pub p256dh: String,
    /// base64url 16-byte auth secret (`getKey("auth")`).
    pub auth: String,
    /// Keep this browser endpoint only for opaque wake-up hints.
    #[serde(default)]
    pub wake_only: bool,
}

/// `GET /api/push/vapid-public-key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VapidPublicKeyResponse {
    /// Uncompressed P-256 point, base64url: `applicationServerKey`.
    pub public_key: String,
    /// `false` when the operator disabled Web Push on this server.
    pub enabled: bool,
    /// The server supports opaque wake-only Web Push subscriptions.
    #[serde(default)]
    pub wake_only: bool,
}

/// `POST /api/push/web-subscribe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebPushSubscribeResponse {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInviteRequest {
    #[serde(default)]
    pub max_uses: Option<i64>,
    /// `null` means the link never expires.
    #[serde(default)]
    pub ttl_hours: Option<i64>,
    /// Human note for the administrator, e.g. “Для Димы”.
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InviteCodeInfo {
    pub code: String,
    #[serde(default)]
    pub created_by: Option<String>,
    pub max_uses: i64,
    pub uses: i64,
    #[serde(default)]
    pub expires_at: Option<i64>,
    pub created_at: i64,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub revoked: bool,
    /// Shareable browser link, e.g. `https://chat.example/invite/ABCD1234`.
    #[serde(default)]
    pub invite_url: String,
    /// App deep link, e.g. `svyaz-node://invite/ABCD1234`.
    #[serde(default)]
    pub deep_link: String,
}

/// One `RTCIceServer`-shaped entry returned by the relay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IceServerConfig {
    /// `stun:`/`turn:`/`turns:` URLs (a single server entry may hold several).
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IceConfigResponse {
    pub ice_servers: Vec<IceServerConfig>,
    /// How long the temporary TURN credential is valid for.
    pub ttl_seconds: i64,
    pub turn_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateChatRequest {
    pub peer_username: String,
    /// Proof of work for a *new* federated chat with a stranger. The home node
    /// validates and stores it; the first `dm.message` forwards it to the peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pow: Option<PowStamp>,
}

/// One proof-of-work stamp attached to the first message of a federated chat.
/// The client finds `nonce` such that BLAKE3 over
/// `<sender_canonical>|<recipient_canonical>|<timestamp>|<nonce>` has at least
/// `difficulty` leading zero bits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowStamp {
    pub nonce: String,
    pub difficulty: u32,
    pub timestamp: i64,
}

impl PowStamp {
    /// The exact byte string a client hashes. Both nodes and every client use
    /// this helper, so the canonical form cannot drift between platforms.
    pub fn payload(sender: &str, recipient: &str, timestamp: i64, nonce: &str) -> String {
        format!("{sender}|{recipient}|{timestamp}|{nonce}")
    }
}

/// `GET /api/federation/pow/params` — what the client must solve for a new
/// federated chat, and the exact canonical strings the hash is bound to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowParamsResponse {
    pub sender: String,
    pub recipient: String,
    pub difficulty_bits: u32,
}

/// `POST /api/federation/directory/search` result row. Deliberately carries
/// only public profile data and the node badge, never E2E keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectorySearchResult {
    pub username: String,
    pub display_name: String,
    pub node_id: String,
    pub node_name: String,
    pub node_fingerprint: String,
    pub canonical_address: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
}

/// `GET/PATCH /api/profile/privacy` — the owner's directory and DM policy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrivacySettings {
    pub discoverable: bool,
    pub dm_privacy: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdatePrivacyRequest {
    #[serde(default)]
    pub discoverable: Option<bool>,
    #[serde(default)]
    pub dm_privacy: Option<String>,
}

/// `GET/PATCH /api/admin/node/settings` — operator-level switches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeSettings {
    /// Publish `discoverable` accounts to the cross-node nickname directory.
    pub directory_public: bool,
    /// Stage 2D media retention mode: `max_disk_gb`, `ttl_days` or `forever`.
    #[serde(default = "default_media_retention_mode")]
    pub media_retention_mode: String,
    #[serde(default = "default_media_max_disk_gb")]
    pub media_max_disk_gb: u64,
    #[serde(default = "default_media_ttl_days")]
    pub media_ttl_days: i64,
}

fn default_media_retention_mode() -> String {
    "max_disk_gb".to_string()
}

fn default_media_max_disk_gb() -> u64 {
    10
}

fn default_media_ttl_days() -> i64 {
    90
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateNodeSettingsRequest {
    #[serde(default)]
    pub directory_public: Option<bool>,
    #[serde(default)]
    pub media_retention_mode: Option<String>,
    #[serde(default)]
    pub media_max_disk_gb: Option<u64>,
    #[serde(default)]
    pub media_ttl_days: Option<i64>,
}

/// `GET /api/admin/storage/stats` — how much of the disk the media store uses.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct StorageStats {
    pub used_bytes: u64,
    /// `0` means no quota (the `forever` mode).
    pub limit_bytes: u64,
    pub mode: String,
    pub max_disk_gb: u64,
    pub ttl_days: i64,
    pub originals_bytes: u64,
    pub previews_bytes: u64,
    pub originals_count: u64,
    pub previews_count: u64,
    /// Filesystem capacity for the node data directory. Missing when the
    /// filesystem does not expose capacity information.
    #[serde(default)]
    pub data_dir: Option<DataDirDiskStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DataDirDiskStats {
    pub total_bytes: u64,
    /// Available to the service account, excluding reserved blocks.
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub low_space: bool,
    pub critical_space: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct StoragePruneResult {
    pub stats: StorageStats,
    pub removed_originals: u64,
    pub removed_previews: u64,
    pub freed_bytes: u64,
}

/// `GET /api/federation/directory/status` — whether the directory is enabled
/// and how many verified peer records are cached locally.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectoryStatus {
    pub enabled: bool,
    pub cached_entries: i64,
}

/// One self-certifying nickname-directory record. The home node signs it with
/// its Ed25519 node key; any node can recompute `node_id` from
/// `node_public_key` and verify `signature` without trusting the gossip source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub node_id: String,
    #[serde(default)]
    pub node_name: String,
    /// Standard base64 of the 32-byte Ed25519 public key of the home node.
    pub node_public_key: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// Transport addresses of the home node (`https://host`), never trusted on
    /// their own: discovery re-validates the signed `/api/node/info` answer.
    #[serde(default)]
    pub endpoints: Vec<String>,
    pub updated_at: i64,
    pub expires_at: i64,
    /// Stage 4A: permanent portable identity public key of this account.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    /// Stage 4A: latest migration certificate if this account migrated in.
    #[serde(default)]
    pub migration_cert: Option<MigrationCert>,
    /// Ed25519 signature by the home node over [`Self::signing_payload`].
    #[serde(default)]
    pub signature: String,
}

impl DirectoryEntry {
    /// Domain separator of the canonical signed payload (versioned).
    pub const SIGNING_DOMAIN: &'static str = "svyaz-directory-entry-v1";
    pub const SIGNING_DOMAIN_V2: &'static str = "svyaz-directory-entry-v2";

    /// Stable payload every field except `signature`, in a fixed order. Legacy
    /// entries without identity fields keep the v1 payload; entries carrying
    /// `identity_pubkey`/`migration_cert` sign a v2 payload with those fields.
    pub fn signing_payload(&self) -> String {
        let base = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.node_id,
            self.username,
            self.display_name,
            self.avatar_hash.as_deref().unwrap_or(""),
            self.node_name,
            self.node_public_key,
            self.endpoints.join(","),
            self.updated_at,
        );
        if self.identity_pubkey.is_none() && self.migration_cert.is_none() {
            format!("{}\n{}\n{}", Self::SIGNING_DOMAIN, base, self.expires_at)
        } else {
            let cert = self
                .migration_cert
                .as_ref()
                .map(|cert| serde_json::to_string(cert).unwrap_or_default())
                .unwrap_or_default();
            format!(
                "{}\n{}\n{}\n{}\n{}",
                Self::SIGNING_DOMAIN_V2,
                base,
                self.expires_at,
                self.identity_pubkey.as_deref().unwrap_or(""),
                cert,
            )
        }
    }
}

/// `GET /api/federation/v1/directory` — one node's own discoverable accounts
/// plus every fresh record it has gossiped from other public nodes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirectoryResponse {
    /// Identity of the answering node (checked against the pinned peer).
    pub node_id: String,
    #[serde(default)]
    pub entries: Vec<DirectoryEntry>,
}

/// `POST /api/chats/:id/accept` result is the updated chat; the decline request
/// optionally blocks the requester as well.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeclineRequest {
    #[serde(default)]
    pub block_user: bool,
}

/// `POST /api/federation/users/resolve` — turn `username@node` into a local
/// (shadow) user and, for remote peers, the E2E keys needed to write to them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveUserRequest {
    pub handle: String,
}

/// Public profile and E2E device keys of one user of a node. Served over S2S at
/// `GET /api/federation/v1/users/:username/keys` and reused by the client
/// resolve endpoint, so both paths always agree on the wire shape.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FederatedUserKeys {
    pub node_id: String,
    #[serde(default)]
    pub node_name: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// Legacy account-level key; devices carry the per-installation keys.
    #[serde(default)]
    pub public_key: Option<String>,
    /// Who may start a direct conversation first. The sender's home node checks
    /// it before creating a request, and the recipient's node re-checks it on
    /// the first `dm.message`.
    #[serde(default = "default_dm_privacy")]
    pub dm_privacy: String,
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    /// Stage 4A: portable Ed25519 identity root public key of the account.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    /// Stage 4A: latest migration certificate if the account migrated here.
    #[serde(default)]
    pub migration_cert: Option<MigrationCert>,
}

/// Result of resolving a handle on the home node: either a local account or a
/// cached remote (shadow) user plus its node and device keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FederatedUserInfo {
    /// `true` when the handle points at an account of this very node.
    pub local: bool,
    pub user: UserDto,
    /// Canonical node id of the user.
    pub node_id: String,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub base_url: String,
    /// `<username>@<node_id>` — the stable cross-node identity.
    pub canonical_handle: String,
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    #[serde(default)]
    pub identity_pubkey: Option<String>,
    #[serde(default)]
    pub migration_cert: Option<MigrationCert>,
    #[serde(default)]
    pub migration_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGroupChatRequest {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Users to invite. The creator is added as the group admin immediately;
    /// everyone here receives a `pending` invite and joins only after accepting.
    #[serde(default)]
    pub invitee_ids: Vec<String>,
    /// Legacy nickname list (pre-invite clients). Treated as invitees.
    #[serde(default)]
    pub members: Vec<String>,
    /// Alias some older clients used for `members`.
    #[serde(default)]
    pub member_usernames: Vec<String>,
    /// Create a news channel: only the owner/admin publishes feed posts.
    #[serde(default)]
    pub is_channel: bool,
    /// Start with comments under feed posts enabled (ignored outside channels).
    #[serde(default)]
    pub comments_enabled: bool,
}

/// Shared text-send payload for `/api/messages`, `/ws` and the stage-1 LAN relay.
///
/// LAN wire contract: `lan_text` accepts only the exact canonical JSON emitted
/// by `Serialize` for this struct (same field names, order and defaults, no
/// unknown fields) with an empty `body`, `kind = text`, and an E2EE v2 envelope
/// carrying `wrapped_keys`. If a field is added, removed, renamed or reordered
/// here, update the client LAN outbox and `crates/server/src/api/lan.rs` together
/// and extend the `lan_text_*` tests; otherwise the peer will reject LAN frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendTextRequest {
    #[serde(default)]
    pub client_id: Option<String>,
    pub chat_id: String,
    /// Plaintext body for legacy (non-E2E) messages. Empty when `envelope` is set.
    #[serde(default)]
    pub body: String,
    /// E2E container. When present the server stores only this opaque blob.
    #[serde(default)]
    pub envelope: Option<E2eEnvelope>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// `text` (default) or `call` for an encrypted call-history card.
    #[serde(default)]
    pub kind: Option<MessageKind>,
    /// Comment of a channel feed post. `None` posts top-level into the chat.
    #[serde(default)]
    pub thread_root_id: Option<String>,
}

impl SendTextRequest {
    /// Only canonical, encrypted text may leave the LAN outbox or be relayed.
    /// Reject extra fields instead of passing opaque user-supplied JSON on: an
    /// unknown field survives parsing but not the exact `Serialize` round-trip.
    /// Keep this contract in sync with `SendTextRequest` fields on both client
    /// and server (see the struct docs).
    pub fn lan_text(raw: &str) -> Option<Self> {
        let req: Self = serde_json::from_str(raw).ok()?;
        let env = req.envelope.as_ref()?;
        if !req.body.is_empty()
            || req.kind != Some(MessageKind::Text)
            || req.thread_root_id.is_some()
            || env.e2e_version != E2E_VERSION
            || env.ciphertext.is_empty()
            || env.wrapped_keys.is_empty()
            || env.wrapped_keys.len() > 256
            || serde_json::to_string(&req).ok()? != raw
        {
            return None;
        }
        Some(req)
    }
}

/// `PATCH /api/chats/:id/channel` — toggle the news-channel flags. Only the
/// owner/admin of a non-official channel may call this.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateChannelSettingsRequest {
    #[serde(default)]
    pub is_channel: Option<bool>,
    #[serde(default)]
    pub comments_enabled: Option<bool>,
}

/// `POST /api/chats/:id/views` — mark feed posts as viewed (idempotent).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelViewsRequest {
    pub message_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelViewsResponse {
    /// Fresh unique-viewer count for every post that was found in this chat.
    pub views: Vec<ChannelViewCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelViewCount {
    pub message_id: String,
    pub views_count: i64,
}

/// `POST /api/admin/official-news` — server admin publishes into the official
/// built-in «Объявления узла» channel as a plaintext post visible to every
/// account of this node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialNewsRequest {
    pub text: String,
    /// Optional bold headline rendered above the body.
    #[serde(default)]
    pub title: Option<String>,
    /// Pin the new post in the channel.
    #[serde(default)]
    pub pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfficialNewsResponse {
    pub chat_id: String,
    pub message_id: String,
    pub seq: i64,
}

/// `PATCH /api/admin/official-news/:message_id` — edit an official post.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditOfficialNewsRequest {
    pub text: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EditMessageRequest {
    /// Fresh E2E envelope: required for every encrypted chat, absent for a
    /// plaintext official-channel post.
    #[serde(default)]
    pub envelope: Option<E2eEnvelope>,
    /// New plaintext body: used only by the official channel, where posts are
    /// public and any admin may edit them (even a post by another author).
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendReactionRequest {
    pub emoji: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameChatRequest {
    pub title: String,
}

/// Body of `POST /api/chats/:id/clear`: the local “clear history” boundary.
/// Only an integer is sent — the relay still never sees message contents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearChatHistoryRequest {
    #[serde(default)]
    pub cleared_before_seq: i64,
}

/// Partial update of a chat's editable metadata. Both fields are optional so the
/// same endpoint serves rename, description edit and a combined change.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateChatRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Partial update of the owner's profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProfileRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub read_receipts_enabled: Option<bool>,
    #[serde(default)]
    pub discoverable: Option<bool>,
    #[serde(default)]
    pub dm_privacy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMemberRequest {
    pub username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInvitesRequest {
    /// Registered users to invite into an existing group (ids, not nicknames).
    #[serde(default)]
    pub user_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetRoleRequest {
    pub role: ChatMemberRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveredResponse {
    pub media_id: String,
    pub remaining: i64,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinMessageRequest {
    pub message_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvatarUploadResponse {
    pub avatar_id: String,
    pub avatar_hash: String,
}

/// Raw avatar bytes served by `GET /api/avatars/:id`.
pub struct AvatarData {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Group calls (SFU)
// ---------------------------------------------------------------------------

/// One participant of a group call. `device_id` is included because a user may
/// join from more than one device; each device is its own SFU peer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupCallParticipant {
    /// Stable SFU peer id of this device. It is the suffix of the msid
    /// (`svyaz-<peer_id>`) the SFU uses for its forwarded tracks, so the
    /// browser can map an incoming WebRTC track back to this participant.
    /// `0` on servers that predate the field.
    #[serde(default)]
    pub peer_id: u64,
    pub user_id: String,
    pub device_id: String,
    pub display_name: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub camera_on: bool,
    #[serde(default)]
    pub screen_sharing: bool,
    /// Normalised 0..1 microphone level reported by the participant.
    #[serde(default)]
    pub audio_level: f32,
}

/// `GET /api/chats/:id/call` — current SFU room state for a group chat.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupCallInfo {
    #[serde(default)]
    pub requires_frame_e2ee: bool,
    pub chat_id: String,
    pub active: bool,
    pub max_participants: usize,
    #[serde(default)]
    pub participants: Vec<GroupCallParticipant>,
    /// Ephemeral TURN entries of the node hosting the SFU (stage 3B). A member
    /// node returns the owner's credentials so its client can relay through
    /// the owner even behind strict NAT.
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
    /// Node that hosts the SFU room. `None` for a local group call; set for a
    /// federated group so the UI can show `SFU: <owner node>`.
    #[serde(default)]
    pub owner_node_id: Option<String>,
    #[serde(default)]
    pub owner_node_name: Option<String>,
}

// ---------------------------------------------------------------------------
// WebSocket envelopes
// ---------------------------------------------------------------------------

/// Client -> server frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientEvent {
    Ping,
    /// Recipient confirms it stored the blob locally.
    MediaDelivered {
        media_id: String,
    },
    /// Recipient asks for everything newer than `after_seq` in a chat.
    HistoryRequest {
        chat_id: String,
        after_seq: i64,
    },
    /// Start a call. In a direct chat `invitee_ids` holds the peer; in a group
    /// chat it holds exactly the members the initiator ticked.
    StartCall {
        chat_id: String,
        kind: CallKind,
        invitee_ids: Vec<String>,
    },
    AcceptCall {
        call_id: String,
    },
    DeclineCall {
        call_id: String,
    },
    LeaveCall {
        call_id: String,
    },
    /// Group admin only: end the call immediately for every participant.
    EndCall {
        call_id: String,
    },
    /// Report own mic/camera/screen-sharing flags to the relay room.
    SetCallMediaState {
        call_id: String,
        muted: bool,
        camera_on: bool,
        screen_sharing: bool,
    },
    CallSignal {
        call_id: String,
        to_user_id: String,
        signal: CallSignal,
    },
    /// Ephemeral typing indicator; never persisted.
    Typing {
        chat_id: String,
        is_typing: bool,
    },
    RatchetEphemeral {
        packet: String,
    },
    /// Report how far the user has read a chat. Only applied when the account
    /// keeps `read_receipts_enabled`; never carries message text.
    MarkChatRead {
        chat_id: String,
        last_read_seq: i64,
    },
    /// “Очистить историю” moved the account's clear boundary forward. The relay
    /// stores only the integer and mirrors it to this account's other sessions;
    /// the peer's history is never touched.
    ClearChatHistory {
        chat_id: String,
        cleared_before_seq: i64,
    },
    /// Join the SFU room of a group chat. The session/device is the participant
    /// identity, so one account can join from several devices.
    GroupCallJoin {
        chat_id: String,
    },
    GroupCallSecureJoin {
        chat_id: String,
        challenge: String,
    },
    /// SDP offer/answer for the SFU peer connection (`kind` = `offer`/`answer`).
    GroupCallSdp {
        chat_id: String,
        sdp: String,
        kind: String,
    },
    /// Optional trickle ICE candidate (the SFU normally uses non-trickle SDP).
    GroupCallIce {
        chat_id: String,
        candidate: String,
    },
    /// Report own mic/camera/screen flags and measured microphone level.
    GroupCallState {
        chat_id: String,
        #[serde(default)]
        muted: Option<bool>,
        #[serde(default)]
        camera_on: Option<bool>,
        #[serde(default)]
        screen_sharing: Option<bool>,
        #[serde(default)]
        audio_level: Option<f32>,
    },
    GroupCallLeave {
        chat_id: String,
    },
    /// Report own presence change (`online` / `away` / `offline`). Desktop
    /// sends `away` after the idle timeout; mobile/PWA send `offline` when the
    /// app leaves the foreground. Old clients never send this and keep the
    /// default `online` status of their live socket.
    SetPresence {
        status: PresenceStatus,
    },
}

/// Server -> client frames.
// Wire DTOs are serialized as-is; boxing a variant would change the JSON shape
// and force `Box` handling in every producer, so accept the size difference.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ServerEvent {
    Ready {
        protocol: u32,
        user: UserDto,
    },
    NewMessage {
        message: MessageDto,
        /// Chat snapshot for recipients that don't have this chat yet.
        #[serde(default)]
        chat: Option<ChatDto>,
    },
    /// A new group chat was created and this user is a member.
    ChatCreated {
        chat: ChatDto,
    },
    /// Chat metadata changed (title or own role). Sent per recipient.
    ChatUpdated {
        chat: ChatDto,
    },
    /// The pinned message of a chat changed (`None` = unpinned).
    ChatPinUpdated {
        chat_id: String,
        pinned_message_id: Option<String>,
    },
    /// Membership or roles changed: fresh member + public-key snapshot.
    ChatMembersUpdated {
        chat_id: String,
        members: Vec<ChatMemberKey>,
    },
    /// A device was added or revoked: every peer should refresh its device keys
    /// before wrapping the next message.
    DeviceKeysUpdated {
        chat_id: String,
        members: Vec<ChatMemberKey>,
    },
    /// Another device of the same user answered the invite; stop ringing here.
    CallHandledElsewhere {
        call_id: String,
        by_user_id: String,
    },
    /// This user was kicked or left: drop the chat locally.
    ChatRemoved {
        chat_id: String,
    },
    /// Someone invited this user into a group. Until they accept, the chat is
    /// not in `chats_for_user` and grants no read/send/E2E-key access.
    GroupInviteReceived {
        invite: GroupInviteDto,
    },
    /// An invitation changed state: cancelled by an admin, declined or accepted
    /// by the invitee (so banners disappear on the other devices).
    GroupInviteUpdated {
        invite_id: String,
        chat_id: String,
        status: GroupInviteStatus,
    },
    /// Author re-encrypted the body; `message.body` stays `None`.
    MessageEdited {
        message: MessageDto,
    },
    /// Deleted for everyone; recipients must drop the body and cached media.
    MessageDeleted {
        message_id: String,
        chat_id: String,
        deleted_by: String,
        /// See [`MessageDeletionDto::deleted_at`]. Older relays omit it.
        #[serde(default)]
        deleted_at: i64,
        /// Set when the deleted row was a channel comment.
        #[serde(default)]
        thread_root_id: Option<String>,
    },
    /// Aggregated reactions for one message after a toggle.
    ReactionUpdated {
        chat_id: String,
        message_id: String,
        reactions: Vec<ReactionDto>,
    },
    /// A shared-chat peer changed presence.
    PresenceUpdated {
        user_id: String,
        /// `true` for `online` and `away` (0.6.0 compatibility).
        online: bool,
        /// Aggregated tri-state value; absent from 0.6.0 relays.
        #[serde(default)]
        presence_status: Option<PresenceStatus>,
        last_seen_at: i64,
    },
    /// Comment count of a channel feed post changed (create or delete).
    ThreadUpdated {
        chat_id: String,
        root_message_id: String,
        comments_count: i64,
    },
    /// Another member is typing in a chat this user belongs to.
    Typing {
        chat_id: String,
        user_id: String,
        is_typing: bool,
    },
    RatchetEphemeral {
        packet: String,
        user_id: String,
    },
    RatchetWake,
    /// A member advanced their read position (`✓✓` for the sender).
    ReadReceiptUpdated {
        chat_id: String,
        user_id: String,
        last_read_seq: i64,
    },
    /// Another device of this account cleared the history up to this sequence.
    /// Sent only to the same user's other sessions, never to the peer.
    ChatHistoryCleared {
        chat_id: String,
        cleared_before_seq: i64,
    },
    /// Blob is sitting in the relay and is ready to be downloaded.
    MediaAvailable {
        media: MediaInfo,
        message_id: String,
        chat_id: String,
        sender_id: String,
        /// How many recipients still have to confirm delivery.
        pending: i64,
        /// E2E envelope needed to decrypt the message key and the blob.
        #[serde(default)]
        e2e: Option<E2eEnvelope>,
    },
    HistoryBatch {
        chat_id: String,
        messages: Vec<MessageDto>,
    },
    /// Everything the relay currently holds that this user still owes an ack for.
    PendingMedia {
        items: Vec<PendingMediaItem>,
    },
    /// A peer regenerated their identity key (fresh profile, same nickname).
    /// Older messages encrypted to the previous key can no longer be read.
    PeerKeyChanged {
        user_id: String,
        username: String,
        public_key: String,
    },
    /// Delivered only to explicitly invited participants.
    CallIncoming {
        call: CallDto,
    },
    /// Participant state changed (joined/declined/left) or the list changed.
    CallUpdated {
        call: CallDto,
    },
    CallEnded {
        call_id: String,
        chat_id: String,
        reason: String,
    },
    /// One participant changed mic/camera/screen state. Only active (joined)
    /// participants of the room receive it.
    CallMediaState {
        call_id: String,
        user_id: String,
        muted: bool,
        camera_on: bool,
        screen_sharing: bool,
    },
    /// WebRTC offer/answer/ICE routed inside one call room.
    CallSignal {
        call_id: String,
        from_user_id: String,
        signal: CallSignal,
    },
    /// Current participants of a group-call SFU room.
    GroupCallParticipants {
        chat_id: String,
        participants: Vec<GroupCallParticipant>,
    },
    /// SFU offer/answer for one participant device (`kind` = `offer`/`answer`).
    GroupCallSdp {
        chat_id: String,
        sdp: String,
        kind: String,
    },
    /// Trickle ICE candidate from the SFU (usually candidates are in the SDP).
    GroupCallIce {
        chat_id: String,
        candidate: String,
    },
    /// Short-lived TURN/SFU configuration for a federated group call. The owner
    /// node is the only SFU host and TURN relay, so its ephemeral credentials
    /// are pushed to every member device before the peer connection is built.
    GroupCallConfig {
        chat_id: String,
        #[serde(default)]
        ice_servers: Vec<IceServerConfig>,
        #[serde(default)]
        owner_node_id: Option<String>,
        #[serde(default)]
        owner_node_name: Option<String>,
    },
    /// The group-call room is gone (everyone left or the SFU restarted).
    GroupCallEnded {
        chat_id: String,
    },
    Pong,
    /// The session backing this socket was revoked (or the password changed):
    /// the client must drop its saved token and return to the login screen.
    SessionRevoked {
        reason: String,
    },
    /// Another device of this user parked an encrypted history bundle for the
    /// device named in `target_device_id`. Only that device should fetch it.
    AutoHistorySyncReady {
        bundle_id: String,
        target_device_id: String,
    },
    /// Stage 4A: a verified cryptographic migration certificate rebound a
    /// contact to a new home node. Local chat history stays intact and no new
    /// message request is created.
    ContactMigrated {
        chat_id: String,
        contact_id: String,
        old_handle: String,
        new_handle: String,
        old_node_id: String,
        new_node_id: String,
        #[serde(default)]
        old_node_name: String,
        #[serde(default)]
        new_node_name: String,
        migration_seq: u64,
    },
    Error {
        code: String,
        message: String,
    },
    /// A frame from a newer server that this client does not know. Ignored
    /// instead of tearing down the socket. Use [`ServerEvent::from_json`] to
    /// get it, because the derived deserializer needs a matching `type` tag.
    Unknown,
}

impl ServerEvent {
    /// Parse an inbound frame, mapping anything this build does not understand
    /// (a newer server's event, or malformed JSON) to [`ServerEvent::Unknown`].
    /// The socket loop then just skips it instead of closing the connection.
    pub fn from_json(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or(ServerEvent::Unknown)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingMediaItem {
    pub media: MediaInfo,
    pub message_id: String,
    pub chat_id: String,
    pub sender_id: String,
    #[serde(default)]
    pub e2e: Option<E2eEnvelope>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ProtocolError {
    #[error("unknown media kind: {0}")]
    UnknownMediaKind(String),
    #[error("unknown message kind: {0}")]
    UnknownMessageKind(String),
    #[error("unknown chat kind: {0}")]
    UnknownChatKind(String),
    #[error("unknown relay status: {0}")]
    UnknownRelayStatus(String),
    #[error("unknown call kind: {0}")]
    UnknownCallKind(String),
    #[error("invalid json: {0}")]
    Json(String),
}

/// Nearest allowed slider stop for a requested limit.
pub fn clamp_cache_limit(requested: u64) -> u64 {
    let mut best = CACHE_LIMIT_STEPS[0];
    let mut best_delta = requested.abs_diff(best);
    for step in CACHE_LIMIT_STEPS {
        let delta = requested.abs_diff(step);
        if delta < best_delta {
            best = step;
            best_delta = delta;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_lt_compares_versions_numerically() {
        assert!(semver_lt("0.6.9", "0.6.10"));
        assert!(semver_lt("0.7.0-rc.1", "0.7.0"));
        assert!(!semver_lt("0.7.0+build", "0.7.0"));
        assert!(!semver_lt("1.0.0", "0.10.0"));
        assert!(!semver_lt("unknown", "0.6.9"));
    }

    #[test]
    fn ws_compatibility_respects_legacy_and_explicit_auth() {
        use CompatibilityStatus::*;
        let mut info: ServerInfoResponse = serde_json::from_value(serde_json::json!({
            "version": "0.6.4", "invite_required": true, "turn_configured": false
        }))
        .unwrap();
        assert_eq!(info.ws_compatibility(2, "0.7.0"), ServerOutdated);
        for version in ["0.6.9", "0.7.0"] {
            info.version = version.into();
            assert_eq!(info.ws_compatibility(2, "0.7.0"), Compatible);
        }
        info.version = "0.7.1".into();
        info.ws_auth = Some("first_frame".into());
        info.min_client_version = Some("0.6.9".into());
        assert_eq!(info.ws_compatibility(2, "0.7.0"), Compatible);
        assert_eq!(info.ws_compatibility(2, "0.6.8"), ClientOutdated);
        info.min_protocol_version = 3;
        assert_eq!(info.ws_compatibility(2, "0.7.0"), ClientOutdated);
        info.ws_auth = Some("future".into());
        assert_eq!(info.ws_compatibility(3, "0.7.0"), ClientOutdated);
    }

    #[test]
    fn media_kind_roundtrip() {
        for kind in MediaKind::ALL {
            assert_eq!(kind.as_str().parse::<MediaKind>().unwrap(), kind);
            assert!(!kind.label_ru().is_empty());
        }
    }

    #[test]
    fn cache_limit_has_ten_steps_and_real_mb() {
        assert_eq!(CACHE_LIMIT_STEPS.len(), 10);
        assert_eq!(CACHE_LIMIT_STEPS[0], 5 * 1024 * 1024);
        assert_eq!(CACHE_LIMIT_STEPS[9], 10 * 1024 * 1024 * 1024);
        assert!(CACHE_LIMIT_STEPS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn clamp_snaps_to_nearest_step() {
        assert_eq!(clamp_cache_limit(0), CACHE_LIMIT_STEPS[0]);
        assert_eq!(clamp_cache_limit(6 * 1024 * 1024), CACHE_LIMIT_STEPS[0]);
        assert_eq!(clamp_cache_limit(9 * 1024 * 1024), CACHE_LIMIT_STEPS[1]);
        assert_eq!(clamp_cache_limit(u64::MAX), CACHE_LIMIT_STEPS[9]);
    }

    #[test]
    fn format_bytes_is_human_readable() {
        assert_eq!(format_bytes(512), "512 Б");
        assert_eq!(format_bytes(1536), "1.5 КБ");
        assert_eq!(format_bytes(14_941_184), "14.2 МБ");
    }

    #[test]
    fn server_events_use_tagged_json() {
        let ev = ServerEvent::MediaAvailable {
            media: MediaInfo {
                media_id: "m1".into(),
                kind: MediaKind::Photo,
                mime: "image/jpeg".into(),
                size_bytes: 10,
                sha256: "ab".into(),
                ..Default::default()
            },
            message_id: "msg".into(),
            chat_id: "c1".into(),
            sender_id: "u1".into(),
            pending: 1,
            e2e: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"type\":\"media_available\""));
        let back: ServerEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ServerEvent::MediaAvailable { .. }));
    }

    #[test]
    fn call_kind_roundtrip() {
        for kind in [CallKind::Audio, CallKind::Video] {
            assert_eq!(kind.as_str().parse::<CallKind>().unwrap(), kind);
            assert!(!kind.label_ru().is_empty());
        }
    }

    #[test]
    fn call_signal_is_tagged_json() {
        let signal = CallSignal::IceCandidate {
            candidate: "candidate:1".into(),
            sdp_mid: Some("0".into()),
            sdp_mline_index: Some(0),
        };
        let json = serde_json::to_string(&signal).unwrap();
        assert!(json.contains("\"type\":\"ice_candidate\""));
        assert!(json.contains("\"data\""));
        let back: CallSignal = serde_json::from_str(&json).unwrap();
        assert_eq!(back, signal);
    }

    #[test]
    fn call_events_use_tagged_json() {
        let call = CallDto {
            call_id: "call-1".into(),
            chat_id: "chat-1".into(),
            kind: CallKind::Video,
            initiator_id: "alice".into(),
            participants: vec![CallParticipantDto {
                user_id: "alice".into(),
                username: "alice".into(),
                state: CallParticipantState::Joined,
                role: ChatMemberRole::Admin,
                muted: false,
                camera_on: true,
                screen_sharing: false,
            }],
            started_at: 1,
            ice_servers: Vec::new(),
            peer_node_id: None,
            peer_node_name: None,
        };
        let json = serde_json::to_string(&ServerEvent::CallIncoming { call }).unwrap();
        assert!(json.contains("\"type\":\"call_incoming\""));
        let back: ServerEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ServerEvent::CallIncoming { .. }));

        let start = ClientEvent::StartCall {
            chat_id: "c".into(),
            kind: CallKind::Audio,
            invitee_ids: vec!["bob".into()],
        };
        let json = serde_json::to_string(&start).unwrap();
        assert!(json.contains("\"type\":\"start_call\""));
        let back: ClientEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, ClientEvent::StartCall { .. }));
    }

    #[test]
    fn client_events_roundtrip() {
        let ev = ClientEvent::HistoryRequest {
            chat_id: "c".into(),
            after_seq: 7,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("history_request"));
        let back: ClientEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ClientEvent::HistoryRequest { after_seq: 7, .. }
        ));
    }

    fn canonical_lan_text_request() -> SendTextRequest {
        SendTextRequest {
            client_id: Some("550e8400-e29b-41d4-a716-446655440000".into()),
            chat_id: "chat".into(),
            body: String::new(),
            envelope: Some(E2eEnvelope {
                e2e_version: E2E_VERSION,
                ephemeral_public: "AA==".into(),
                ciphertext: "ciphertext".into(),
                nonce: "nonce".into(),
                wrapped_keys: vec![WrappedKey {
                    user_id: "user".into(),
                    device_id: None,
                    wrapped_key: "wrapped".into(),
                    key_nonce: "key-nonce".into(),
                }],
            }),
            reply_to_message_id: None,
            kind: Some(MessageKind::Text),
            thread_root_id: None,
        }
    }

    #[test]
    fn lan_text_is_strict_canonical_encrypted_text() {
        let req = canonical_lan_text_request();
        let raw = serde_json::to_string(&req).unwrap();
        assert!(SendTextRequest::lan_text(&raw).is_some());

        // An added field (for example a new SendTextRequest field) must be
        // rejected until the LAN contract is updated on both sides.
        let mut extra = serde_json::to_value(&req).unwrap();
        extra["unexpected_field"] = serde_json::json!("hidden");
        assert!(SendTextRequest::lan_text(&extra.to_string()).is_none());

        let mut with_body = req.clone();
        with_body.body = "plaintext".into();
        assert!(SendTextRequest::lan_text(&serde_json::to_string(&with_body).unwrap()).is_none());

        let mut wrong_kind = req.clone();
        wrong_kind.kind = Some(MessageKind::Call);
        assert!(SendTextRequest::lan_text(&serde_json::to_string(&wrong_kind).unwrap()).is_none());

        let mut no_envelope = req;
        no_envelope.envelope = None;
        assert!(SendTextRequest::lan_text(&serde_json::to_string(&no_envelope).unwrap()).is_none());
    }
}
