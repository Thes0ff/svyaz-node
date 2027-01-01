//! Headless client engine: auth, sync, relay upload/download, cache orchestration.
//!
//! The UI never talks to the network or SQLite directly — it calls these methods
//! and listens to `EngineEvent`s.

pub mod ble;
#[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
pub mod developer_feedback;
#[cfg(not(target_arch = "wasm32"))]
pub mod feedback_sender;
mod home;
mod pairing;
pub mod ratchet;
use crate::cache::{MediaCache, StoreOutcome};
use crate::compress::{prepare_media, PreparedMedia};
use crate::crypto::{
    chunk_frame_ranges, decrypt_media, encrypt_media, encrypt_media_chunked, encrypt_message,
    fingerprint, CryptoError, MessagePayload, RecipientKey,
};
use crate::db::{
    ChatView, ClientDb, ClientDbError, DownloadedFile, MediaCategoryCount, MediaPreviewRow,
    MessageView, PendingUploadRow, SearchHit, StorageStats,
};
use crate::http::Client as HttpClient;
use crate::transport::{
    ActiveTransport, HttpsWs, Transport, TransportMode, TransportSettings, TransportWs,
};
use futures_util::{SinkExt, StreamExt};
use messeger_audio_engine::{
    AudioDevices, AudioEngine, AudioError, AudioSettings, ErrorCallback, LevelCallback,
    DEFAULT_DEVICE_ID,
};
use messeger_native_call::{
    CallMode, IceServerConfig as NativeIceServerConfig, NativeCallConfig, NativeCallEvent,
    NativeCallSession, SdpKind,
};
use messeger_shared::{
    now_ms, AccountSnapshotData, AddMemberRequest, AdminRecoveryCodeResponse, AdminUserDto,
    ApiErrorBody, BackupCodesResponse, BindIdentityRequest, BlockedUserDto, CallDto, CallKind,
    CallSignal, ChangePasswordRequest, ChannelViewCount, ChannelViewsRequest, ChannelViewsResponse,
    ChatDto, ChatMemberDevice, ChatMemberKey, ChatMemberRole, ClientEvent, CreateChatRequest,
    CreateGroupChatRequest, CreateInviteRequest, CreateInvitesRequest, DeclineRequest,
    DirectorySearchResult, EditMessageRequest, FederatedUserInfo, FeedbackCreated,
    FeedbackReportDto, FeedbackRequest, FeedbackStatusRequest, GroupCallInfo, GroupCallParticipant,
    GroupFederationStatus, GroupInviteDto, GroupInviteInfo, GroupInviteStatus, IceConfigResponse,
    IceServerConfig, IdentityBackupDto, IdentityBackupRequest, IdentityStatus, InviteCodeInfo,
    InviteValidation, LoginChallenge, LoginRequest, LoginResponse, LoginTwoFactorRequest,
    MediaInfo, MediaKind, MediaUploadInitRequest, MediaUploadInitResponse, MediaUploadStatus,
    MessageDeletionDto, MessageDto, MessageKind, MigrateInRequest, MigrateInResponse,
    MigrateOutRequest, MigrateOutResponse, MigrationCert, MigrationPeerHint, NodeInfoResponse,
    NodeSettings, PasswordConfirmRequest, PowParamsResponse, PowStamp, PresenceStatus,
    PreviewUploadResponse, PrivacySettings, ProbeMigrationNodeRequest, PublishDeviceKeyRequest,
    PushTokenRequest, ReactionDto, RebindDeviceRequest, RecoverWithAdminCodeRequest, RecoveryMode,
    RecoveryResult, RegisterRequest, ReleaseInfo, ResolveUserRequest, SecurityStatus,
    SendReactionRequest, SendTextRequest, ServerEvent, ServerInfoResponse, SessionInfo,
    SetRoleRequest, SetupClaimRequest, SnapshotChat, SnapshotContact, SnapshotGroup,
    StoragePruneResult, StorageStats as ServerStorageStats, SyncBundleDto, SyncBundleRequest,
    TotpEnableRequest, TotpEnableResponse, TotpSetupResponse, UpdateChannelSettingsRequest,
    UpdateChatRequest, UpdateNodeSettingsRequest, UpdatePrivacyRequest, UpdateProfileRequest,
    UserDto, UserSearchResult, DEFAULT_AUTO_DOWNLOAD_MAX_BYTES, DEFAULT_CACHE_LIMIT_BYTES,
    E2E_VERSION, MEDIA_CHUNKED_THRESHOLD_BYTES, PROTOCOL_VERSION,
};
pub use pairing::PairView;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use zeroize::{Zeroize, Zeroizing};

/// Settings key: files up to this size are downloaded automatically; bigger
/// ones stay `deferred` until the user asks for them explicitly.
pub const SETTING_AUTO_DOWNLOAD: &str = "auto_download_max_bytes";

/// Voice preferences (stage 3A). They live in the profile's local SQLite and
/// are never sent to the relay: which microphone someone uses is theirs alone.
pub const SETTING_AUDIO_NOISE: &str = "audio_noise_suppression";
pub const SETTING_AUDIO_INPUT: &str = "audio_input_device";
pub const SETTING_AUDIO_OUTPUT: &str = "audio_output_device";
/// Whether calls use the native `str0m` media plane instead of the WebView's
/// WebRTC. Kept local to the profile: the relay never learns the choice.
pub const SETTING_AUDIO_NATIVE_CALLS: &str = "audio_native_calls";

fn setting_is_on(value: Option<String>, fallback: bool) -> bool {
    match value.as_deref() {
        Some("0" | "false" | "off") => false,
        Some(_) => true,
        None => fallback,
    }
}

fn load_audio_settings(db: &ClientDb) -> AudioSettings {
    AudioSettings {
        noise_suppression: setting_is_on(db.get_setting(SETTING_AUDIO_NOISE).ok().flatten(), true),
        input_device_id: db
            .get_setting(SETTING_AUDIO_INPUT)
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_DEVICE_ID.to_string()),
        output_device_id: db
            .get_setting(SETTING_AUDIO_OUTPUT)
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_DEVICE_ID.to_string()),
    }
    .normalized()
}

/// Settings key: device ids this profile has already seen in its own account.
/// A device missing from the list is “new” and receives a history snapshot.
const KNOWN_OWN_DEVICES: &str = "known_own_devices";
/// The relay pings every 25 s; this much silence means the socket is dead.
const WS_SILENCE_TIMEOUT: Duration = Duration::from_secs(70);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Exponential reconnect backoff: 1, 2, 4, 8, 16, 30 s (capped) plus up to
/// 25 % pseudo-random jitter so many clients do not reconnect in lockstep.
fn reconnect_delay(attempt: u32) -> Duration {
    let base_ms = 1000u64.saturating_mul(1u64 << attempt.saturating_sub(1).min(5));
    let capped = base_ms.min(30_000);
    let jitter = (now_ms().unsigned_abs() % 1000) * capped / 4000;
    Duration::from_millis(capped + jitter)
}

/// Upload chunk; progress is reported per chunk (throttled to ~1 % steps).
const UPLOAD_CHUNK: usize = 64 * 1024;

/// Stream `data` as a request body, reporting progress and honouring a cancel
/// flag (a stream error aborts the request).
fn progress_body(
    data: Vec<u8>,
    events: broadcast::Sender<EngineEvent>,
    message_id: String,
    chat_id: String,
    cancel: Arc<AtomicBool>,
) -> crate::http::Body {
    let total = data.len() as u64;
    let step = (total / 100).max(UPLOAD_CHUNK as u64);
    let mut offset = 0usize;
    let mut last_report = 0u64;
    let stream = futures_util::stream::poll_fn(move |_| {
        if cancel.load(Ordering::SeqCst) {
            return std::task::Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "upload cancelled",
            ))));
        }
        if offset >= data.len() {
            return std::task::Poll::Ready(None);
        }
        let end = (offset + UPLOAD_CHUNK).min(data.len());
        let chunk = bytes::Bytes::from(data[offset..end].to_vec());
        offset = end;
        let sent = offset as u64;
        if sent - last_report >= step || sent == total {
            last_report = sent;
            let _ = events.send(EngineEvent::UploadProgress {
                message_id: message_id.clone(),
                chat_id: chat_id.clone(),
                stage: "uploading".into(),
                sent,
                total,
                bytes_sent: sent,
                bytes_total: total,
                chunks_done: 0,
                chunks_total: 0,
                state: "uploading".into(),
            });
        }
        std::task::Poll::Ready(Some(Ok::<_, std::io::Error>(chunk)))
    });
    crate::http::Body::wrap_stream(stream)
}

async fn cancellable_upload<T>(
    cancel: &AtomicBool,
    work: impl std::future::Future<Output = Result<T, EngineError>>,
) -> Result<T, EngineError> {
    tokio::pin!(work);
    while !cancel.load(Ordering::SeqCst) {
        tokio::select! {
            result = &mut work => {
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                return result;
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }
    }
    Err(upload_cancelled())
}

fn upload_cancelled() -> EngineError {
    EngineError::Other(crate::i18n::text("загрузка отменена", "Upload cancelled").into())
}

fn is_upload_cancelled(e: &EngineError) -> bool {
    matches!(e, EngineError::Other(message) if message == "загрузка отменена" || message == "Upload cancelled")
}

/// Catch-up page size for `GET /api/messages` (server caps at 1000).
const SYNC_PAGE: i64 = 500;
/// Upper bound of pages per chat and pass (50 000 messages).
const SYNC_MAX_PAGES: usize = 100;
/// Rows handed to the UI when a chat is opened. Decrypting the whole 500-row
/// window on every click cost tens of milliseconds per switch; the rest of the
/// local history is pulled on demand by [`Engine::older_messages`] while the
/// user scrolls up.
pub const CHAT_INITIAL_WINDOW: i64 = 60;
/// Page size for “load older messages”. Also mirrored in the frontend.
pub const CHAT_HISTORY_PAGE: i64 = 80;

/// Latest-wins guard shared with the relay paging helpers. `None` means the
/// caller must not be cancelled; `Some` stops at the next page boundary once a
/// newer chat switch has bumped the generation.
type SwitchCancel<'a> = Option<(&'a AtomicU64, u64)>;

fn switch_cancelled(cancel: SwitchCancel<'_>) -> bool {
    cancel.is_some_and(|(generation, value)| generation.load(Ordering::SeqCst) != value)
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub profile: String,
    pub profile_dir: PathBuf,
    pub server_url: String,
}

impl EngineConfig {
    pub fn media_dir(&self) -> PathBuf {
        self.profile_dir.join("media")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.profile_dir.join("tmp")
    }
    pub fn db_path(&self) -> PathBuf {
        self.profile_dir.join("client.db")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(
        "{0}",
        crate::i18n::text("нужно войти в аккаунт", "Sign in to your account")
    )]
    NotAuthenticated,
    #[error("{prefix}: {0}", prefix = crate::i18n::text("сеть", "Network"))]
    Http(#[from] crate::http::Error),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("локальная БД", "Local database"))]
    Db(#[from] ClientDbError),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("файлы", "Files"))]
    Io(#[from] std::io::Error),
    #[error("{prefix}: {0}", prefix = crate::i18n::text("шифрование", "Encryption"))]
    Crypto(#[from] crate::crypto::CryptoError),
    #[error("{message}")]
    Api { code: String, message: String },
    /// `POST /api/setup/claim` failure. The HTTP status is kept so the setup
    /// wizard can tell an expired link (403) from a used one (410) and from an
    /// already configured node (409).
    #[error("{message}")]
    SetupClaim { status: u16, message: String },
    #[error("{prefix}: {0}", prefix = crate::i18n::text("аудио", "Audio"))]
    Audio(#[from] AudioError),
    #[error("{message}")]
    RecoveryProbe {
        message: &'static str,
        #[source]
        source: Box<EngineError>,
    },
    #[error("{0}")]
    Other(String),
}

impl From<reqwest::Error> for EngineError {
    fn from(error: reqwest::Error) -> Self {
        EngineError::Http(crate::http::Error::Reqwest(error))
    }
}

/// Result of `Engine::login`: a real session, or a pending second factor.
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    Done(Box<UserDto>),
    TwoFactor { challenge_token: String },
}

/// Result of a password recovery.
#[derive(Debug, Clone)]
pub struct RecoveryOutcome {
    pub user: UserDto,
    /// Strict mode, also assumed when fallback login cannot fetch the mode.
    pub strict: bool,
    /// A device identity was restored. Other messages may require other keys.
    pub restored_identity: bool,
    /// Legacy UI field. Two-phase recovery uses the replacement already
    /// confirmed by the user before exchange and returns None here.
    pub new_recovery_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EngineEvent {
    Log {
        message: String,
    },
    Message(Box<MessageView>),
    Chats(Vec<ChatView>),
    Storage(StorageStats),
    MediaStored {
        message_id: String,
    },
    /// Blob stayed in the relay because it is bigger than the auto-download
    /// threshold. The UI shows a “download” action instead of the media.
    MediaDeferred {
        message_id: String,
        size_bytes: i64,
    },
    Warning {
        message: String,
    },
    /// AEAD/integrity failure: the message or blob was rejected and not cached.
    IntegrityError {
        message_id: String,
        message: String,
    },
    /// A peer rotated their identity key; older messages are undecryptable.
    PeerKeyChanged {
        user_id: String,
        username: String,
        fingerprint: String,
    },
    Connection {
        online: bool,
    },
    Auth {
        user: UserDto,
    },
    /// The server revoked this session (another device ended it, or the password
    /// changed). The UI must drop the token and return to the login screen.
    SessionRevoked {
        reason: String,
    },
    /// Delivered only when this user was explicitly invited to a group call.
    CallIncoming {
        call: CallDto,
    },
    CallUpdated {
        call: CallDto,
    },
    CallEnded {
        call_id: String,
        chat_id: String,
        reason: String,
    },
    /// A federated peer refused the call or its node could not be reached
    /// (`remote_node_unreachable`, `request_pending`, ...). The UI resets the
    /// ringing/connecting state and shows `message` instead of waiting out the
    /// local ring timeout.
    CallError {
        code: String,
        message: String,
    },
    CallSignal {
        call_id: String,
        from_user_id: String,
        signal: CallSignal,
    },
    /// One participant changed mic/camera/screen state inside the active call.
    CallMediaState {
        call_id: String,
        user_id: String,
        muted: bool,
        camera_on: bool,
        screen_sharing: bool,
    },
    /// The message was deleted for everyone (or for me): drop it from the UI.
    MessageDeleted {
        chat_id: String,
        message_id: String,
    },
    /// A shared-chat peer changed presence.
    Presence {
        user_id: String,
        online: bool,
        /// Tri-state value; `None` when an older relay only sent `online`.
        #[serde(default)]
        presence_status: Option<PresenceStatus>,
        last_seen_at: i64,
    },
    /// Ephemeral "typing…" indicator from another member.
    Typing {
        chat_id: String,
        user_id: String,
        is_typing: bool,
    },
    /// The local user is no longer a member of the chat (kicked/left).
    ChatRemoved {
        chat_id: String,
    },
    /// Someone invited this user into a group. The chat does not exist locally
    /// until the invite is accepted.
    GroupInviteReceived {
        invite: GroupInviteDto,
    },
    /// An invitation changed state (cancelled/declined/accepted).
    GroupInviteUpdated {
        invite_id: String,
        chat_id: String,
        status: GroupInviteStatus,
    },
    /// Installer download progress (bytes written so far and the expected total).
    UpdateProgress {
        downloaded: u64,
        total: u64,
    },
    /// The active transport changed (QUIC ⇄ HTTPS, or lost).
    TransportChanged {
        active_transport: ActiveTransport,
        mode: TransportMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u64>,
    },
    /// Several stored messages of a chat changed at once (catch-up after a
    /// reconnect, old history decrypted with a newly available key). The UI
    /// reloads the chat if it is open.
    ChatHistoryUpdated {
        chat_id: String,
    },
    /// Media upload progress for an outgoing message (`stage`: `encrypting`
    /// | `uploading` | `done` | `failed` | `cancelled`; `state`: `uploading`
    /// | `paused` | `failed`). Chunked uploads also report per-chunk counters.
    UploadProgress {
        message_id: String,
        chat_id: String,
        stage: String,
        sent: u64,
        total: u64,
        #[serde(default)]
        bytes_sent: u64,
        #[serde(default)]
        bytes_total: u64,
        #[serde(default)]
        chunks_done: u32,
        #[serde(default)]
        chunks_total: u32,
        #[serde(default)]
        state: String,
    },
    /// Saving one attachment into the user's download folder (`stage`:
    /// `downloading` | `decrypting` | `ready` | `failed` | `cancelled`).
    /// `received`/`total` are the bytes seen on the wire, so the UI can show a
    /// real bar; `saved_path`/`saved_name` arrive with `ready`.
    FileDownloadProgress {
        message_id: String,
        chat_id: String,
        stage: String,
        received: u64,
        total: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Current participants of a group-call SFU room for one chat.
    GroupCallParticipants {
        chat_id: String,
        participants: Vec<GroupCallParticipant>,
    },
    /// Ephemeral TURN entries and owner identity of a federated group call
    /// (stage 3B). Pushed before the first SDP so the member device can build
    /// its peer connection against the owner node's relay.
    GroupCallConfig {
        chat_id: String,
        ice_servers: Vec<IceServerConfig>,
        owner_node_id: Option<String>,
        owner_node_name: Option<String>,
    },
    /// SFU offer/answer for this device (`kind` = `offer`/`answer`).
    GroupCallSdp {
        chat_id: String,
        sdp: String,
        kind: String,
    },
    /// Trickle ICE candidate produced by the SFU.
    GroupCallIce {
        chat_id: String,
        candidate: String,
    },
    /// The group-call room of this chat is gone.
    GroupCallEnded {
        chat_id: String,
    },
    /// The server refused a group-call signalling frame: a channel, a direct
    /// chat, a missing membership or a disabled SFU. Surfacing it as an event
    /// lets the overlay stop waiting instead of showing a false timeout.
    GroupCallError {
        code: String,
        message: String,
    },
    /// Stage 4A: a verified migration certificate rebound a contact to a new
    /// home node. History stays intact and the chat is not a new request.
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
}

/// Live WebSocket state. Kept in the engine (not only in the UI) so a window
/// rebuilt from the Windows cold tray can read the truth after `restore_session`:
/// the socket may still be connected while the fresh WebView starts from a
/// blank “connecting” indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    ServerOutdated,
    ClientOutdated,
}

impl ConnectionState {
    fn as_u8(self) -> u8 {
        match self {
            ConnectionState::Disconnected => 0,
            ConnectionState::Connecting => 1,
            ConnectionState::Connected => 2,
            ConnectionState::ServerOutdated => 3,
            ConnectionState::ClientOutdated => 4,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            4 => ConnectionState::ClientOutdated,
            3 => ConnectionState::ServerOutdated,
            2 => ConnectionState::Connected,
            1 => ConnectionState::Connecting,
            _ => ConnectionState::Disconnected,
        }
    }

    /// UI indicator: only a live socket counts as “на связи”.
    pub fn is_online(self) -> bool {
        matches!(self, ConnectionState::Connected)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaPayload {
    /// `local` | `evicted` | `deferred` | `expired` | `missing`
    pub status: String,
    pub mime: String,
    pub size_bytes: i64,
    pub data_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub profile: String,
    pub profile_dir: String,
    pub server_url: String,
    pub username: Option<String>,
    pub user_id: Option<String>,
    /// Short fingerprint of the local identity key.
    pub identity_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct E2eDeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub fingerprint: Option<String>,
    pub is_me: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct E2eMemberInfo {
    pub user_id: String,
    pub username: String,
    pub fingerprint: Option<String>,
    pub is_me: bool,
    /// `admin` | `member` inside the group.
    pub role: String,
    /// Every active device of this member (empty for legacy clients).
    #[serde(default)]
    pub devices: Vec<E2eDeviceInfo>,
    #[serde(default)]
    pub avatar_id: Option<String>,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perk_expires_at: Option<i64>,
}

/// Header data for the `🔒 E2E` panel: own + peer key fingerprints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatE2eInfo {
    pub encrypted: bool,
    pub members: Vec<E2eMemberInfo>,
}

/// Identity of the session a live WebSocket worker belongs to. Reusing the
/// socket is only safe while it is the same login on the same device.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WsSessionKey {
    token: String,
    user_id: String,
    device_id: String,
}

/// Whether `start_ws` may keep the running worker instead of aborting it and
/// dialling again. The Windows cold tray keeps this worker alive after the
/// WebView is unloaded; `restore_session` runs again when the window is rebuilt.
/// Dropping a healthy socket there would lose in-flight relay frames — exactly
/// the ringing `CallIncoming` that woke the UI up.
fn ws_worker_is_reusable(
    alive: bool,
    task_finished: bool,
    existing: Option<&WsSessionKey>,
    wanted: &WsSessionKey,
) -> bool {
    alive && !task_finished && existing == Some(wanted)
}

pub struct Engine {
    cfg: EngineConfig,
    profile: Arc<ClientDb>,
    signed_out: Arc<History>,
    history: RwLock<Arc<History>>,
    history_pull: Mutex<Option<tokio::task::JoinHandle<()>>>,
    node_key: RwLock<Option<String>>,
    transition: Mutex<()>,
    generation: AtomicU64,
    #[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
    pub developer_inbox: developer_feedback::Inbox,
    ble: Mutex<Option<ble::BleMeshEngine>>,
    identity: RwLock<Arc<crate::crypto::IdentityKeys>>,
    /// Stage 4A: permanent portable Ed25519 identity root key. Independent of
    /// the device's X25519 key and of any node.
    identity_root: RwLock<crate::crypto::IdentityRootKey>,
    http: HttpClient,
    server_url: RwLock<String>,
    token: RwLock<Option<String>>,
    me: RwLock<Option<UserDto>>,
    events: broadcast::Sender<EngineEvent>,
    ws_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Session the running worker belongs to. `start_ws` reuses the socket when
    /// it still matches, so rebuilding the cold-tray window does not drop frames.
    ws_session: Mutex<Option<WsSessionKey>>,
    /// Live status shared with the worker, readable by the UI at any time.
    ws_state: Arc<AtomicU8>,
    lan_active: Arc<AtomicBool>,
    pairing: Mutex<Option<pairing::Pending>>,
    alive: Arc<AtomicBool>,
    /// Chat currently visible in the UI. Live messages for it do not raise the
    /// unread badge.
    active_chat: Arc<RwLock<Option<String>>>,
    /// Whether the desktop window is actually in front of the user. A hidden or
    /// cold-tray window must keep counting messages for the visible chat,
    /// otherwise the tray badge and the AFK summary would miss them.
    window_focused: Arc<AtomicBool>,
    /// Last presence reported by this process (`PresenceStatus` encoded as `u8`).
    /// Shared with the WebSocket worker so a reconnect can replay it instead of
    /// silently telling the relay the idle PC is active again.
    presence: Arc<AtomicU8>,
    /// The relay confirmed this device's E2E public key. Shared with the
    /// WebSocket worker: a reconnect is the first moment a failed publication
    /// can be repaired without a restart (P0-3).
    device_key_published: Arc<AtomicBool>,
    /// Outbound frames for the WebSocket worker (call signalling).
    ws_tx: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<ClientEvent>>>>,
    /// The call room this user is currently ringing in or joined to.
    current_call: Arc<RwLock<Option<CallDto>>>,
    /// Cached `/api/calls/ice-config` response and the moment it was fetched.
    ice_cache: RwLock<Option<(IceConfigResponse, i64)>>,
    /// Cancel flags of in-flight media uploads, keyed by message id.
    upload_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Cancel flags of in-flight attachment downloads, keyed by message id.
    download_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Generation of the newest “open chat”. Background relay work compares
    /// against it and stops as soon as the user has moved on.
    switch_gen: Arc<AtomicU64>,
    /// Native voice controller: device pickers, noise suppression and the
    /// “проверить микрофон” test. Shared with the WS worker so an incoming call
    /// can release the microphone before the UI opens it.
    audio: Arc<AudioEngine>,
    /// Running `str0m` call session (stage 3Б-2), if the shell started one.
    native_call: Mutex<Option<NativeCallSession>>,
}

/// Plaintext payload moved between the user's own devices. It is encrypted
/// before it leaves the machine; the relay only stores the opaque string.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncBundleFile {
    version: u32,
    exported_at: i64,
    chats: Vec<ChatView>,
    messages: Vec<MessageView>,
}

#[derive(Serialize, Deserialize)]
struct SavedSession {
    base: String,
    key: String,
    user_id: String,
    token: String,
}

mod recovered;
use recovered::{pending_key, RecoveryRollback};

struct RecoveredDevice {
    id: String,
    identity: crate::crypto::IdentityKeys,
    root: Option<crate::crypto::IdentityRootKey>,
}

struct RecoveryIdentity {
    id: String,
    secret: Zeroizing<[u8; 32]>,
    root: crate::crypto::IdentityRootKey,
}

#[derive(Serialize)]
struct RecoveryWirePackage {
    version: u32,
    #[serde(serialize_with = "str::serialize")]
    auth_verifier: Zeroizing<String>,
    wrapped_backup: String,
    confirmed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct RecoveryWireState {
    revision: u64,
    backup_mode: String,
    identity_backup: Option<RecoveryHistoryDevice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryPrepareResponse {
    user_id: Option<String>,
    revision: u64,
    version: u32,
    wrapped_backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecoveryExchangeResponse {
    session: LoginResponse,
    #[serde(default)]
    strict: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecoveryHistoryDevice {
    device_id: String,
    identity_secret: String,
}

impl Drop for RecoveryHistoryDevice {
    fn drop(&mut self) {
        self.identity_secret.zeroize();
    }
}

#[derive(Serialize)]
struct RecoveryChangeRequest<'a> {
    revision: u64,
    current_password: &'a str,
    action: &'a str,
    consent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<&'a RecoveryWirePackage>,
}

struct History {
    dir: PathBuf,
    db: Arc<ClientDb>,
    cache: Arc<MediaCache>,
    cas: Arc<crate::chunk_cas::ChunkCas>,
}

impl History {
    fn open(
        cfg: &EngineConfig,
        profile: Arc<ClientDb>,
        owner: Option<&SavedSession>,
    ) -> Result<Self, EngineError> {
        // Never infer ownership of the old, potentially mixed profile history.
        let (dir, path) = match owner {
            Some(session) => {
                let scope = (&session.base, &session.key, &session.user_id);
                let bytes =
                    serde_json::to_vec(&scope).map_err(|e| EngineError::Other(e.to_string()))?;
                let dir = cfg
                    .profile_dir
                    .join("accounts")
                    .join(hex::encode(Sha256::digest(bytes)));
                let path = dir.join("client.db");
                (dir, path)
            }
            None => (
                cfg.profile_dir.join("signed-out"),
                PathBuf::from(":memory:"),
            ),
        };
        std::fs::create_dir_all(dir.join("tmp"))?;
        let db = Arc::new(ClientDb::history(&path, profile)?);
        // Self-heal profiles written by 0.1.6 and older: the history window used
        // to be read from the head of the chat, so long chats looked frozen and
        // a provisional outgoing `seq` could leave `chats.last_seq` drifted.
        // Recompute the cursor once at startup; stored messages are untouched.
        if let Err(e) = db.repair_history_state() {
            warn!("history cursor repair skipped: {e}");
        }
        // Saved attachments live outside the cache and can be moved or deleted
        // by the user. Forget those rows at startup so the card says «Скачать»
        // instead of offering a dead «Открыть» for a file that is gone.
        match db.prune_missing_downloaded_files() {
            Ok(cleared) if !cleared.is_empty() => {
                warn!("forgot {} missing downloaded file(s)", cleared.len());
            }
            Ok(_) => {}
            Err(e) => warn!("downloaded file prune skipped: {e}"),
        }
        let cache = Arc::new(MediaCache::new(db.clone(), dir.join("media"))?);
        let cas = Arc::new(crate::chunk_cas::ChunkCas::new(
            db.clone(),
            dir.join("chunks"),
        )?);
        Ok(Self {
            dir,
            db,
            cache,
            cas,
        })
    }
}

impl Engine {
    /// Generate a recovery key without contacting the node or mutating account state.
    pub fn generate_recovery_key() -> String {
        crate::crypto::generate_recovery_key()
    }

    pub fn new(cfg: EngineConfig) -> Result<Self, EngineError> {
        std::fs::create_dir_all(&cfg.profile_dir)?;
        let db = Arc::new(ClientDb::profile(&cfg.db_path())?);
        db.delete_setting("token")?;
        if db.get_setting("max_cache_bytes")?.is_none() {
            db.set_setting("max_cache_bytes", &DEFAULT_CACHE_LIMIT_BYTES.to_string())?;
        }
        if db.get_setting(SETTING_AUTO_DOWNLOAD)?.is_none() {
            db.set_setting(
                SETTING_AUTO_DOWNLOAD,
                &DEFAULT_AUTO_DOWNLOAD_MAX_BYTES.to_string(),
            )?;
        }
        let server_url = cfg.server_url.trim().trim_end_matches('/').to_string();
        crate::node_url::node_base(&server_url)?;
        let signed_out = Arc::new(History::open(&cfg, db.clone(), None)?);
        // A pre-login device is disposable. Only a verified session can open
        // the account's persistent X25519 key.
        let identity = Arc::new(crate::crypto::IdentityKeys::generate());
        let identity_root = crate::crypto::load_or_create_identity_root(&db)?;
        let raw_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(180))
            .build()?;
        let (events, _) = broadcast::channel(512);
        let transport = Transport::new(db.clone(), events.clone(), raw_http.clone());
        let http = HttpClient::with_transport(raw_http, transport);
        let audio = Arc::new(AudioEngine::with_settings(
            messeger_audio_engine::backend::default_backend(),
            load_audio_settings(&db),
        ));

        let engine = Self {
            cfg,
            profile: db,
            history: RwLock::new(signed_out.clone()),
            signed_out,
            history_pull: Mutex::new(None),
            node_key: RwLock::new(None),
            transition: Mutex::new(()),
            generation: AtomicU64::new(0),
            #[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
            developer_inbox: Default::default(),
            ble: Mutex::new(None),
            identity: RwLock::new(identity),
            identity_root: RwLock::new(identity_root),
            http,
            server_url: RwLock::new(server_url),
            token: RwLock::new(None),
            me: RwLock::new(None),
            events,
            ws_task: Mutex::new(None),
            ws_session: Mutex::new(None),
            ws_state: Arc::new(AtomicU8::new(ConnectionState::Disconnected.as_u8())),
            lan_active: Arc::new(AtomicBool::new(false)),
            pairing: Mutex::new(None),
            alive: Arc::new(AtomicBool::new(false)),
            active_chat: Arc::new(RwLock::new(None)),
            window_focused: Arc::new(AtomicBool::new(true)),
            presence: Arc::new(AtomicU8::new(presence_code(PresenceStatus::Online))),
            device_key_published: Arc::new(AtomicBool::new(false)),
            ws_tx: Arc::new(Mutex::new(None)),
            current_call: Arc::new(RwLock::new(None)),
            ice_cache: RwLock::new(None),
            upload_cancels: Mutex::new(HashMap::new()),
            download_cancels: Mutex::new(HashMap::new()),
            switch_gen: Arc::new(AtomicU64::new(0)),
            audio,
            native_call: Mutex::new(None),
        };
        Ok(engine)
    }

    fn history(&self) -> Arc<History> {
        self.history
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    pub fn db(&self) -> Arc<ClientDb> {
        self.history().db.clone()
    }

    pub fn cache(&self) -> Arc<MediaCache> {
        self.history().cache.clone()
    }

    fn cas(&self) -> Arc<crate::chunk_cas::ChunkCas> {
        self.history().cas.clone()
    }

    /// Current transport selector and live front door for the settings screen.
    pub async fn get_transport_settings(&self) -> TransportSettings {
        let transport = self.http.transport();
        if transport.config().is_none() && transport.mode() != TransportMode::Https {
            let _ = transport.refresh(&self.server_url()).await;
        }
        transport.settings()
    }

    /// Switch between `auto`, QUIC-only and HTTPS-only. Persisted locally.
    pub async fn set_transport_mode(
        &self,
        mode: TransportMode,
    ) -> Result<TransportSettings, EngineError> {
        let transport = self.http.transport().clone();
        transport.set_mode(mode).await?;
        if mode != TransportMode::Https && transport.config().is_none() {
            let _ = transport.refresh(&self.server_url()).await;
        }
        Ok(transport.settings())
    }

    // -- native voice engine (stage 3A) ------------------------------------

    /// The thread-safe audio controller, for the shell's level callbacks.
    pub fn audio(&self) -> &AudioEngine {
        &self.audio
    }

    /// Microphones and speakers of the running backend. `default` is always
    /// listed, even when the OS hides its device list.
    pub fn audio_devices(&self) -> Result<AudioDevices, EngineError> {
        Ok(self.audio.list_devices()?)
    }

    /// Persisted voice preferences (noise suppression, chosen devices).
    pub fn audio_settings(&self) -> AudioSettings {
        self.audio.settings()
    }

    /// Apply and persist voice preferences. Noise suppression flips on the next
    /// captured frame; changing a device restarts a running mic test on it.
    pub fn set_audio_settings(
        &self,
        settings: AudioSettings,
    ) -> Result<AudioSettings, EngineError> {
        let saved = self.audio.set_settings(settings)?;
        self.db().set_setting(
            SETTING_AUDIO_NOISE,
            if saved.noise_suppression { "1" } else { "0" },
        )?;
        self.db()
            .set_setting(SETTING_AUDIO_INPUT, &saved.input_device_id)?;
        self.db()
            .set_setting(SETTING_AUDIO_OUTPUT, &saved.output_device_id)?;
        Ok(saved)
    }

    /// Open the microphone (and, with `loopback`, the speakers) and report
    /// levels until [`Engine::stop_audio_mic_test`]. Any previous test is
    /// replaced, not stacked.
    pub fn start_audio_mic_test(
        &self,
        loopback: bool,
        on_level: LevelCallback,
        on_error: ErrorCallback,
    ) -> Result<(), EngineError> {
        self.audio.start_mic_test(loopback, on_level, on_error)?;
        Ok(())
    }

    /// Stop the mic test and join its threads. Safe on any shutdown path.
    pub fn stop_audio_mic_test(&self) {
        self.audio.stop_mic_test();
    }

    pub fn audio_mic_test_running(&self) -> bool {
        self.audio.is_mic_test_running()
    }

    /// Whether this profile opts into the native `str0m` calls. Off by
    /// default: the native media plane is an experimental opt-in until the
    /// call hand-off is finished for 0.6.0, so a normal install keeps using the
    /// WebView's WebRTC.
    pub fn native_calls_enabled(&self) -> bool {
        setting_is_on(
            self.db()
                .get_setting(SETTING_AUDIO_NATIVE_CALLS)
                .ok()
                .flatten(),
            false,
        )
    }

    /// Persist the native-call preference and return the saved value.
    pub fn set_native_calls_enabled(&self, enabled: bool) -> Result<bool, EngineError> {
        self.db()
            .set_setting(SETTING_AUDIO_NATIVE_CALLS, if enabled { "1" } else { "0" })?;
        Ok(enabled)
    }

    /// Start the native call media plane. Any mic test and any previous session
    /// are released first: the microphone belongs to exactly one owner.
    pub fn start_native_call(
        &self,
        mode: CallMode,
        ice_servers: Vec<NativeIceServerConfig>,
        on_event: Arc<dyn Fn(NativeCallEvent) + Send + Sync + 'static>,
    ) -> Result<(), EngineError> {
        self.stop_audio_mic_test();
        self.stop_native_call();
        let mut config = NativeCallConfig::new(mode);
        config.ice_servers = ice_servers;
        let session = NativeCallSession::start(config, Arc::clone(&self.audio), on_event).map_err(
            |error| {
                EngineError::Other(format!(
                    "{}: {error}",
                    crate::i18n::text("нативный звонок", "Native call")
                ))
            },
        )?;
        *self
            .native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(session);
        Ok(())
    }

    /// Feed a remote SDP offer/answer into the running session.
    pub fn native_call_apply_sdp(&self, kind: SdpKind, sdp: String) -> Result<(), EngineError> {
        let guard = self
            .native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let session = guard.as_ref().ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("нативный звонок не запущен", "Native call is not running")
                    .to_string(),
            )
        })?;
        session
            .apply_remote_sdp(kind, sdp)
            .map_err(|error| EngineError::Other(error.to_string()))
    }

    /// Trickle a remote ICE candidate into the running session.
    pub fn native_call_add_ice(&self, candidate: String) -> Result<(), EngineError> {
        let guard = self
            .native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let session = guard.as_ref().ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("нативный звонок не запущен", "Native call is not running")
                    .to_string(),
            )
        })?;
        session
            .add_remote_ice(candidate)
            .map_err(|error| EngineError::Other(error.to_string()))
    }

    pub fn native_call_set_volume(&self, peer: Option<u64>, percent: u8) {
        if let Some(session) = self
            .native_call
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            session.set_volume(peer, percent);
        }
    }

    /// Mute or unmute the outgoing microphone of the native session.
    pub fn native_call_set_muted(&self, muted: bool) {
        if let Some(session) = self
            .native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            session.set_muted(muted);
        }
    }

    /// Whether a native call session is currently alive. The shell uses this
    /// together with `CALL_ACTIVE` so the cold tray never unloads a WebView
    /// while the Rust media plane still owns the microphone.
    pub fn has_native_call(&self) -> bool {
        self.native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Stop the native session and release the microphone/speakers. Idempotent,
    /// so every shutdown path may call it unconditionally.
    pub fn stop_native_call(&self) {
        let session = self
            .native_call
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(session) = session {
            session.stop();
        }
    }

    pub fn identity_public_key(&self) -> String {
        self.identity().public_b64()
    }

    pub fn identity_fingerprint(&self) -> String {
        self.identity().fingerprint()
    }

    /// Stage 4A: permanent portable Ed25519 identity root public key.
    pub fn identity_root_public_key(&self) -> String {
        self.identity_root().public_b64()
    }

    pub fn identity_root_fingerprint(&self) -> String {
        self.identity_root().fingerprint()
    }

    pub fn identity_root_id(&self) -> String {
        self.identity_root().identity_id()
    }

    pub fn identity_root(&self) -> crate::crypto::IdentityRootKey {
        self.identity_root
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn install_identity_root(
        &self,
        root: crate::crypto::IdentityRootKey,
    ) -> Result<(), EngineError> {
        crate::crypto::persist_identity_root(&self.db(), &root)?;
        *self
            .identity_root
            .write()
            .unwrap_or_else(|p| p.into_inner()) = root;
        Ok(())
    }

    /// Stage 4A: portable identity binding and migration (see AGENTS.md §7.9).
    pub async fn identity_status(&self) -> Result<IdentityStatus, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/account/identity/status")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Bind the permanent identity root key to the current local account by
    /// signing the canonical node-bound proof with the private root key.
    pub async fn bind_identity(&self) -> Result<IdentityStatus, EngineError> {
        let me = self.require_me()?;
        let node = self.node_identity_info().await?;
        let root = self.identity_root();
        let timestamp = now_ms();
        let req = BindIdentityRequest {
            identity_pubkey: root.public_b64(),
            timestamp,
            signature: root.sign_identity_bind(&me.username, &node.node_id, timestamp),
        };
        let resp = self
            .authed(self.http.post(self.url("/api/account/identity/bind")))?
            .json(&req)
            .send()
            .await?;
        parse_json(resp).await
    }

    async fn ensure_identity_bound(&self) -> Result<(), EngineError> {
        let status = self.identity_status().await?;
        let root_pub = self.identity_root().public_b64();
        if let Some(bound) = status
            .identity_pubkey
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if bound != root_pub {
                warn!("account is already bound to another portable identity");
            }
            return Ok(());
        }
        let _ = self.bind_identity().await?;
        Ok(())
    }

    fn direct_chat_handle(chat: &ChatView) -> Option<String> {
        if chat.kind != "direct" {
            return None;
        }
        // Legacy snapshots only carried the login in the local DM title.
        let username = chat.peer_username.as_deref().unwrap_or(&chat.title).trim();
        if username.is_empty() {
            return None;
        }
        if let Some(node) = chat
            .peer_node_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if username.contains('@') {
                Some(username.to_string())
            } else {
                Some(format!("{username}@{node}"))
            }
        } else {
            Some(username.to_string())
        }
    }

    /// Build the plaintext portable account snapshot: permanent root + device
    /// keys, accepted contacts (with pinned peer identity keys), chats and
    /// federated groups. Callers encrypt it before it leaves the device.
    pub async fn build_account_snapshot(&self) -> Result<AccountSnapshotData, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let me = self.current_user();
        let node = self.node_identity_info().await.ok();
        let status = self.identity_status().await?;
        let root = self.identity_root();
        self.check_generation(generation)?;
        if status
            .identity_pubkey
            .as_deref()
            .map(str::trim)
            .is_some_and(|bound| !bound.is_empty() && bound != root.public_b64())
        {
            return Err(EngineError::Crypto(CryptoError::BadKey(
                crate::i18n::text("Аккаунт привязан к другому корневому ключу. Импортируйте исходный снимок личности.", "The account is bound to another root key. Import the original identity snapshot.").into(),
            )));
        }
        let identity = self.identity();
        let device_id = self.device_id();
        let old_username = me
            .as_ref()
            .map(|user| user.username.clone())
            .unwrap_or_default();
        let old_node_id = node
            .as_ref()
            .map(|info| info.node_id.clone())
            .unwrap_or_default();
        let old_node_url = self.server_url();
        let migration_seq = status.migration_seq.max(0) as u64;

        let chats = self.db().list_chats()?;
        let mut contacts: Vec<SnapshotContact> = Vec::new();
        let mut snapshot_chats: Vec<SnapshotChat> = Vec::new();
        let mut groups: Vec<SnapshotGroup> = Vec::new();
        for chat in &chats {
            if chat.kind == "direct" {
                let derived = Self::direct_chat_handle(chat);
                let mut canonical = derived.clone().unwrap_or_default();
                let mut display_name = chat.title.clone();
                let mut identity_pubkey = None;
                let mut node_url = None;
                if let Some(handle) = derived.as_deref() {
                    if let Ok(info) = self.resolve_federated_user(handle).await {
                        canonical = info.canonical_handle.clone();
                        if !info.user.display_name.trim().is_empty() {
                            display_name = info.user.display_name.clone();
                        }
                        identity_pubkey = info.identity_pubkey.clone();
                        if !info.base_url.trim().is_empty() {
                            node_url = Some(info.base_url.clone());
                        }
                    }
                }
                let accepted = chat.request_state == "none";
                let peer_handle = if canonical.trim().is_empty() {
                    None
                } else {
                    Some(canonical.clone())
                };
                snapshot_chats.push(SnapshotChat {
                    chat_id: chat.id.clone(),
                    kind: chat.kind.clone(),
                    title: chat.title.clone(),
                    peer_handle: peer_handle.clone(),
                    peer_identity_pubkey: identity_pubkey.clone(),
                    accepted,
                    local_alias: None,
                });
                if accepted && peer_handle.is_some() {
                    contacts.push(SnapshotContact {
                        handle: canonical,
                        display_name,
                        identity_pubkey,
                        node_url,
                        local_alias: None,
                    });
                }
            } else {
                if let Some(owner) = chat.owner_node_id.as_deref() {
                    let owner_node_url = self
                        .chat_federation_status(&chat.id)
                        .await
                        .ok()
                        .and_then(|value| value.owner_node_url)
                        .unwrap_or_default();
                    groups.push(SnapshotGroup {
                        chat_id: chat.id.clone(),
                        owner_node_id: owner.to_string(),
                        owner_node_url,
                        title: chat.title.clone(),
                        key_epoch: 0,
                    });
                }
                snapshot_chats.push(SnapshotChat {
                    chat_id: chat.id.clone(),
                    kind: chat.kind.clone(),
                    title: chat.title.clone(),
                    peer_handle: None,
                    peer_identity_pubkey: None,
                    accepted: chat.request_state == "none",
                    local_alias: None,
                });
            }
        }
        self.check_generation(generation)?;
        let snapshot = AccountSnapshotData {
            ratchet_trust: self
                .db()
                .ratchet_snapshot(&device_id)
                .map_err(|e| EngineError::Other(e.to_string()))?,
            version: 1,
            identity_pubkey: root.public_b64(),
            identity_root_secret: root.secret_b64(),
            old_username,
            old_node_id,
            old_node_url,
            device_id,
            identity_secret: identity.secret_b64(),
            migration_seq,
            exported_at: now_ms(),
            contacts,
            chats: snapshot_chats,
            groups,
        };
        Ok(snapshot)
    }

    /// Password-protected portable account snapshot (Argon2id + XChaCha20).
    pub async fn export_account_snapshot(&self, password: &str) -> Result<String, EngineError> {
        let snapshot = self.build_account_snapshot().await?;
        Ok(crate::crypto::encrypt_account_snapshot(
            password, &snapshot,
        )?)
    }

    /// Snapshot encrypted under the personal recovery key (no password prompt).
    pub async fn export_account_snapshot_with_recovery_key(
        &self,
        recovery_key: &str,
    ) -> Result<String, EngineError> {
        let snapshot = self.build_account_snapshot().await?;
        Ok(crate::crypto::encrypt_account_snapshot_with_recovery_key(
            recovery_key,
            &snapshot,
        )?)
    }

    /// Decrypt and apply a portable account snapshot: installs the permanent
    /// root + device identity and remembers old-node hints for migration.
    pub async fn apply_account_snapshot(
        &self,
        snapshot: AccountSnapshotData,
    ) -> Result<AccountSnapshotData, EngineError> {
        self.apply_snapshot_for_session(snapshot, self.generation.load(Ordering::SeqCst))
            .await
    }

    async fn apply_snapshot_for_session(
        &self,
        mut snapshot: AccountSnapshotData,
        generation: u64,
    ) -> Result<AccountSnapshotData, EngineError> {
        self.check_generation(generation)?;
        if snapshot.identity_root_secret.trim().is_empty() {
            return Err(EngineError::Crypto(CryptoError::Format(
                crate::i18n::text(
                    "в снимке нет корневого ключа личности",
                    "Snapshot does not contain an identity root key",
                )
                .into(),
            )));
        }
        let root = crate::crypto::IdentityRootKey::from_secret_b64(&snapshot.identity_root_secret)?;
        if snapshot.identity_pubkey.trim().is_empty() {
            snapshot.identity_pubkey = root.public_b64();
        } else if snapshot.identity_pubkey.trim() != root.public_b64() {
            return Err(EngineError::Crypto(CryptoError::BadKey(
                crate::i18n::text(
                    "корневой ключ снимка не совпадает с публичным ключом",
                    "Snapshot root key does not match the public key",
                )
                .into(),
            )));
        }
        if !snapshot.identity_secret.trim().is_empty() && !snapshot.device_id.trim().is_empty() {
            let device = RecoveredDevice {
                id: snapshot.device_id.clone(),
                identity: crate::crypto::IdentityKeys::from_secret_b64(&snapshot.identity_secret)?,
                root: Some(root),
            };
            self.install_restored_device(generation, device, snapshot.ratchet_trust.as_ref())
                .await?;
        } else {
            {
                let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
                self.check_generation(generation)?;
                self.install_identity_root(root)?;
            }
            if self.current_user().is_some() {
                self.sync_restored_device(generation).await?;
            }
        }
        if !snapshot.old_username.trim().is_empty() {
            self.db()
                .set_setting("migration_old_username", &snapshot.old_username)?;
        }
        if !snapshot.old_node_id.trim().is_empty() {
            self.db()
                .set_setting("migration_old_node_id", &snapshot.old_node_id)?;
        }
        if !snapshot.old_node_url.trim().is_empty() {
            self.db()
                .set_setting("migration_old_node_url", &snapshot.old_node_url)?;
        }
        self.db().set_setting(
            "migration_old_migration_seq",
            &snapshot.migration_seq.to_string(),
        )?;
        let mut hints: Vec<MigrationPeerHint> = Vec::new();
        for contact in &snapshot.contacts {
            if let Some((_, node_id)) = contact.handle.rsplit_once('@') {
                let node_id = node_id.trim();
                if !node_id.is_empty() && !hints.iter().any(|hint| hint.node_id == node_id) {
                    hints.push(MigrationPeerHint {
                        node_id: node_id.to_string(),
                        base_url: contact.node_url.clone().unwrap_or_default(),
                    });
                }
            }
        }
        for group in &snapshot.groups {
            let node_id = group.owner_node_id.trim();
            if !node_id.is_empty() && !hints.iter().any(|hint| hint.node_id == node_id) {
                hints.push(MigrationPeerHint {
                    node_id: node_id.to_string(),
                    base_url: group.owner_node_url.clone(),
                });
            }
        }
        if let Ok(json) = serde_json::to_string(&hints) {
            let _ = self.db().set_setting("migration_peer_hints", &json);
        }
        Ok(snapshot)
    }

    pub async fn import_account_snapshot(
        &self,
        file: &str,
        password: &str,
    ) -> Result<AccountSnapshotData, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let snapshot = crate::crypto::decrypt_account_snapshot(file, password)?;
        self.apply_snapshot_for_session(snapshot, generation).await
    }

    pub async fn import_account_snapshot_with_recovery_key(
        &self,
        file: &str,
        recovery_key: &str,
    ) -> Result<AccountSnapshotData, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let snapshot =
            crate::crypto::decrypt_account_snapshot_with_recovery_key(file, recovery_key)?;
        self.apply_snapshot_for_session(snapshot, generation).await
    }

    /// Peer node hints remembered from the imported snapshot (contacts and
    /// federated group owners).
    pub fn migration_peer_hints(&self) -> Vec<MigrationPeerHint> {
        self.db()
            .get_setting("migration_peer_hints")
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<MigrationPeerHint>>(&raw).ok())
            .unwrap_or_default()
    }

    /// Sign a self-certifying migration certificate with the permanent root key.
    /// On the old node the old address is the current account; after importing a
    /// snapshot and registering on the new node the old address comes from the
    /// snapshot and `migration_seq` strictly increases.
    pub async fn issue_migration_cert(
        &self,
        new_username: &str,
        new_node_id: &str,
        new_node_url: &str,
    ) -> Result<MigrationCert, EngineError> {
        let me = self.require_me()?;
        let node = self.node_identity_info().await?;
        let current_node_id = node.node_id;
        let new_username = new_username.trim();
        let new_node_id = new_node_id.trim();
        if new_username.is_empty() || new_node_id.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "укажите никнейм и узел назначения",
                    "Enter a username and destination node",
                )
                .into(),
            ));
        }
        let (old_username, old_node_id, _old_node_url, base_seq) = if new_node_id == current_node_id
        {
            let stored_user = self
                .db()
                .get_setting("migration_old_username")?
                .unwrap_or_default();
            let stored_node = self
                .db()
                .get_setting("migration_old_node_id")?
                .unwrap_or_default();
            let stored_url = self
                .db()
                .get_setting("migration_old_node_url")?
                .unwrap_or_default();
            let stored_seq = self
                .db()
                .get_setting("migration_old_migration_seq")?
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0);
            if stored_user.trim().is_empty() || stored_node.trim().is_empty() {
                return Err(EngineError::Other(
                        crate::i18n::text("на этом устройстве нет данных о прежнем аккаунте — сначала импортируйте снимок", "No previous account data exists on this device; import a snapshot first").into(),
                    ));
            }
            (stored_user, stored_node, stored_url, stored_seq)
        } else {
            let status = self.identity_status().await.ok();
            let seq = status
                .map(|value| value.migration_seq.max(0) as u64)
                .unwrap_or(0);
            (
                me.username.clone(),
                current_node_id.clone(),
                self.server_url(),
                seq,
            )
        };
        let root = self.identity_root();
        let mut cert = MigrationCert {
            version: 1,
            identity_pubkey: root.public_b64(),
            old_username,
            old_node_id,
            new_username: new_username.to_string(),
            new_node_id: new_node_id.to_string(),
            new_node_url: new_node_url.trim().trim_end_matches('/').to_string(),
            migration_seq: base_seq.saturating_add(1),
            issued_at: now_ms(),
            signature: String::new(),
        };
        root.sign_migration_cert(&mut cert)?;
        Ok(cert)
    }

    /// Graceful migration (scenario A): tell the old node this identity moved.
    pub async fn migrate_out(
        &self,
        cert: &MigrationCert,
    ) -> Result<MigrateOutResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/account/migrate-out")))?
            .json(&MigrateOutRequest { cert: cert.clone() })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Disaster recovery / direct announcement (scenario B): the new node stores
    /// the certificate and notifies the peer hints directly.
    pub async fn migrate_in(
        &self,
        cert: &MigrationCert,
        peers: Vec<MigrationPeerHint>,
    ) -> Result<MigrateInResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/account/migrate-in")))?
            .json(&MigrateInRequest {
                cert: cert.clone(),
                peers,
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn migrate_in_with_hints(
        &self,
        cert: &MigrationCert,
    ) -> Result<MigrateInResponse, EngineError> {
        let peers = self.migration_peer_hints();
        self.migrate_in(cert, peers).await
    }

    /// The current identity key. Read through a guard so a restored backup can
    /// swap the key without restarting the process.
    pub fn identity(&self) -> Arc<crate::crypto::IdentityKeys> {
        self.identity
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Export the identity key under a password phrase. Stage 4A also embeds
    /// the permanent portable identity root key so a backup can restore it.
    pub fn export_identity_backup(&self, password: &str) -> Result<String, EngineError> {
        let identity = self.identity();
        let root = self.identity_root();
        let mut secret = identity.secret_bytes();
        let mut root_secret = root.secret_bytes();
        let backup = crate::crypto::export_backup_with_root(
            password,
            &self.device_id(),
            &secret,
            Some(&root_secret),
        );
        secret.zeroize();
        root_secret.zeroize();
        Ok(backup?)
    }

    /// Restore `device_id` + identity secret (and the root key when the backup
    /// carries one) from a backup. The active keys are swapped in memory so a
    /// fresh login publishes the restored device key.
    pub fn import_identity_backup(
        &self,
        backup: &str,
        password: &str,
    ) -> Result<String, EngineError> {
        let imported = crate::crypto::import_backup(backup, password)?;
        let mut secret = imported.secret_bytes;
        let identity = crate::crypto::IdentityKeys::from_secret_bytes(secret);
        secret.zeroize();
        let root = imported.identity_root_secret.map(|mut secret| {
            let root = crate::crypto::IdentityRootKey::from_secret_bytes(secret);
            secret.zeroize();
            root
        });
        let device = RecoveredDevice {
            id: imported.device_id.clone(),
            identity,
            root,
        };
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        RecoveryRollback::install(self, &self.db(), &device, Vec::new())?;
        *self.identity.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(device.identity);
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(imported.device_id)
    }

    pub fn current_user(&self) -> Option<UserDto> {
        self.me
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .map(|user| user.without_expired_perk(now_ms()))
    }

    pub fn profile_info(&self) -> ProfileInfo {
        let me = self.current_user();
        ProfileInfo {
            profile: self.cfg.profile.clone(),
            profile_dir: self.cfg.profile_dir.to_string_lossy().to_string(),
            server_url: self.server_url(),
            username: me.as_ref().map(|u| u.username.clone()),
            user_id: me.map(|u| u.id),
            identity_fingerprint: self.identity().fingerprint(),
        }
    }

    pub fn server_url(&self) -> String {
        self.server_url
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Persist a new relay address (login screen / phone pointing at the PC's LAN IP).
    pub fn set_server_url(&self, url: &str) -> Result<String, EngineError> {
        self.select_node(url, None)
    }

    pub fn set_verified_node(&self, url: &str, key: &str) -> Result<ProfileInfo, EngineError> {
        if key.trim().is_empty() {
            return Err(EngineError::NotAuthenticated);
        }
        self.select_node(url, Some(key))?;
        Ok(self.profile_info())
    }

    fn select_node(&self, url: &str, key: Option<&str>) -> Result<String, EngineError> {
        let trimmed = url.trim().trim_end_matches('/');
        crate::node_url::node_base(trimmed)?;
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let mut current = self.node_key.write().unwrap_or_else(|p| p.into_inner());
        let changed = self.server_url() != trimmed || key.is_some() && current.as_deref() != key;
        if changed {
            // A cold engine starts with the build-time URL, not necessarily the pinned one.
            let cold_match = current.is_none()
                && self.token().is_none()
                && self
                    .saved_session()?
                    .is_some_and(|s| s.base == trimmed && Some(s.key.as_str()) == key);
            if !cold_match {
                self.reset_session()?;
            }
            *current = key.map(str::to_owned);
        }
        self.profile.set_setting("server_url", trimmed)?;
        *self.server_url.write().unwrap_or_else(|p| p.into_inner()) = trimmed.to_string();
        self.log(format!(
            "{}: {trimmed}",
            crate::i18n::text("адрес сервера", "Server address")
        ));
        Ok(trimmed.to_string())
    }

    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
    }

    fn log(&self, message: impl Into<String>) {
        let message = message.into();
        info!("[client] {}", message);
        self.emit(EngineEvent::Log { message });
    }

    fn require_me(&self) -> Result<UserDto, EngineError> {
        self.current_user().ok_or(EngineError::NotAuthenticated)
    }

    fn token(&self) -> Option<String> {
        self.token.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn url(&self, path: &str) -> String {
        endpoint(&self.server_url(), path)
    }

    fn authed(
        &self,
        req: crate::http::RequestBuilder,
    ) -> Result<crate::http::RequestBuilder, EngineError> {
        let token = self.token.read().unwrap_or_else(|p| p.into_inner());
        let token = token.as_ref().ok_or(EngineError::NotAuthenticated)?;
        if !req.targets_api(&self.server_url()) {
            return Err(EngineError::NotAuthenticated);
        }
        Ok(req.bearer_auth(token))
    }

    fn session_parts(&self) -> Result<(String, String, Arc<History>), EngineError> {
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let token = self.token().ok_or(EngineError::NotAuthenticated)?;
        Ok((self.server_url(), token, self.history()))
    }

    // -- auth -------------------------------------------------------------

    fn device_name(&self) -> String {
        // A human name for the device list: never the technical profile name.
        if let Ok(name) = std::env::var("MESSEGER_DEVICE_NAME") {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
        match std::env::consts::OS {
            "android" => "Android".to_string(),
            "windows" => crate::i18n::text("Windows ПК", "Windows PC").to_string(),
            "macos" => "Mac".to_string(),
            "ios" => "iPhone".to_string(),
            "linux" => crate::i18n::text("Linux ПК", "Linux PC").to_string(),
            other => other.to_string(),
        }
    }

    /// Stable per account and verified node. Signed-out IDs are provisional.
    pub fn device_id(&self) -> String {
        if let Ok(Some(saved)) = self.db().get_setting("device_id") {
            if !saved.trim().is_empty() {
                return saved;
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let _ = self.db().set_setting("device_id", &id);
        id
    }

    fn saved_session(&self) -> Result<Option<SavedSession>, EngineError> {
        Ok(self
            .profile
            .get_setting("session_v1")?
            .and_then(|raw| serde_json::from_str(&raw).ok()))
    }

    async fn verified_key(&self) -> Result<String, EngineError> {
        let info = self.node_identity_info().await?;
        messeger_crypto::verify_identity_signature(
            &info.public_key,
            info.signing_payload().as_bytes(),
            &info.signature,
        )?;
        if self
            .node_key
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|key| key != &info.public_key)
        {
            return Err(EngineError::NotAuthenticated);
        }
        Ok(info.public_key)
    }

    fn check_generation(&self, generation: u64) -> Result<(), EngineError> {
        if self.generation.load(Ordering::SeqCst) != generation {
            return Err(EngineError::NotAuthenticated);
        }
        Ok(())
    }

    fn activate(
        &self,
        generation: u64,
        saved: SavedSession,
        user: &UserDto,
        recovered: Option<(RecoveredDevice, Vec<RecoveryHistoryDevice>)>,
    ) -> Result<(u64, Option<RecoveryRollback>), EngineError> {
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        self.check_generation(generation)?;
        if saved.base != self.server_url() || saved.user_id != user.id || user.id.is_empty() {
            return Err(EngineError::NotAuthenticated);
        }
        if self.current_user().is_some() {
            self.reset_session()?;
        }
        let history = History::open(&self.cfg, self.profile.clone(), Some(&saved))?;
        let db = &history.db;
        let legacy = self.saved_session()?.is_some_and(|old| {
            old.base == saved.base && old.key == saved.key && old.user_id == user.id
        });
        let raw = serde_json::to_string(&saved).map_err(|e| EngineError::Other(e.to_string()))?;
        let mut rollback = None;
        let identity = if let Some((device, additional)) = recovered {
            rollback = Some(RecoveryRollback::install(self, db, &device, additional)?);
            Arc::new(device.identity)
        } else if self.signed_out.db.get_setting("identity_public")?.is_some() {
            // Explicit offline import takes precedence over an existing device.
            let key = self.identity();
            crate::crypto::persist_device(db, &key, Some(&self.device_id()))?;
            key
        } else if let Some(key) = crate::crypto::load_identity(db)? {
            if db
                .get_setting("device_id")?
                .is_none_or(|id| id.trim().is_empty())
            {
                return Err(EngineError::Other(
                    crate::i18n::text(
                        "Отсутствует идентификатор устройства",
                        "Device ID is missing",
                    )
                    .into(),
                ));
            }
            Arc::new(key)
        } else if db.get_setting("device_id")?.is_some() {
            return Err(EngineError::Other(
                crate::i18n::text("Отсутствует ключ устройства", "Device key is missing").into(),
            ));
        } else if legacy {
            // Upgrade only a legacy device with a matching saved session.
            let key = crate::crypto::load_identity(&self.profile)?.ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text("Отсутствует ключ устройства", "Device key is missing")
                        .into(),
                )
            })?;
            let id = self.profile.get_setting("device_id")?.ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text(
                        "Отсутствует идентификатор устройства",
                        "Device ID is missing",
                    )
                    .into(),
                )
            })?;
            crate::crypto::persist_device(db, &key, Some(&id))?;
            Arc::new(key)
        } else {
            let key = self.identity();
            crate::crypto::persist_device(db, &key, Some(&self.device_id()))?;
            key
        };
        if let Err(error) = self.profile.set_setting("session_v1", &raw) {
            if let Some(rollback) = rollback {
                rollback.restore(self)?;
            }
            return Err(error.into());
        }
        *self.identity.write().unwrap_or_else(|p| p.into_inner()) = identity;
        *self.history.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(history);
        *self.node_key.write().unwrap_or_else(|p| p.into_inner()) = Some(saved.key);
        *self.token.write().unwrap_or_else(|p| p.into_inner()) = Some(saved.token);
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = Some(user.clone());
        #[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
        self.developer_inbox.clear();
        Ok((self.generation.fetch_add(1, Ordering::SeqCst) + 1, rollback))
    }

    async fn finish_auth(
        &self,
        data: LoginResponse,
        generation: u64,
    ) -> Result<UserDto, EngineError> {
        self.finish_auth_with_device(data, generation, None, Vec::new())
            .await
    }

    async fn finish_auth_with_device(
        &self,
        data: LoginResponse,
        generation: u64,
        recovered: Option<RecoveredDevice>,
        recovered_history: Vec<RecoveryHistoryDevice>,
    ) -> Result<UserDto, EngineError> {
        let provisional = self.identity_public_key();
        let imported =
            recovered.is_some() || self.signed_out.db.get_setting("identity_public")?.is_some();
        let saved = SavedSession {
            base: self.server_url(),
            key: self.verified_key().await?,
            user_id: data.user.id.clone(),
            token: data.token,
        };
        let pending = recovered
            .as_ref()
            .map(|_| pending_key(&saved.base, &data.user.username));
        let (generation, rollback) = self.activate(
            generation,
            saved,
            &data.user,
            recovered.map(|device| (device, recovered_history)),
        )?;
        let initialized = async {
            if self.device_id() != data.device_id || self.identity_public_key() != provisional {
                self.rebind_device(generation, &self.device_id(), &self.identity())
                    .await?;
                self.check_generation(generation)?;
            }
            let _ = self.db().delete_setting("pending_login_username");
            self.db().set_setting("username", &data.user.username)?;
            self.db().set_setting("user_id", &data.user.id)?;
            // Stage 4A: make sure the account's portable identity root is bound.
            // Old accounts are bound lazily on the first login; accounts already
            // bound to another root keep working untouched.
            if let Err(e) = self.ensure_identity_bound().await {
                debug!("identity bind deferred: {e}");
            }
            self.check_generation(generation)?;

            // A publication may have been lost (interrupted login, old server);
            // repair it before peers ask for this device's key. Peers cannot seal
            // a message for a device without one, so a failure after the retries is
            // fatal instead of the old silent `let _ =` (P0-3).
            self.publish_device_key_with_retry().await?;
            // Fetch the escrow before the first sync so history written before this
            // device existed decrypts on the very first pass.
            let escrow_new = self.adopt_escrow_for_history().await.unwrap_or(false);
            self.sync_all().await?;
            self.check_generation(generation)?;
            Ok::<_, EngineError>(escrow_new)
        }
        .await;
        let escrow_new = match initialized {
            Ok(value) => value,
            Err(error) => {
                let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
                // A concurrent logout or login already replaced this session.
                if self.check_generation(generation).is_ok() {
                    let reset = self.reset_session();
                    if let Some(rollback) = rollback {
                        rollback.restore(self)?;
                    }
                    reset?;
                }
                return Err(error);
            }
        };
        {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            if let Some(scope) = pending {
                if self.profile.delete_setting(&scope).is_err() {
                    warn!("pending recovery cleanup failed");
                }
            }
        }
        self.emit(EngineEvent::Auth {
            user: data.user.clone(),
        });
        self.emit(EngineEvent::Log {
            message: format!(
                "{}: {} ({} «{}»)",
                crate::i18n::text("вход", "signed in"),
                data.user.username,
                crate::i18n::text("профиль", "profile"),
                self.cfg.profile
            ),
        });
        if imported || escrow_new {
            let _ = self.redecrypt_history().await;
        }
        let _ = self.refresh_blocked_users().await;
        let _ = self.http.transport().refresh(&self.server_url()).await;
        self.start_ws();
        self.seed_known_devices().await;
        self.spawn_history_pull();
        // Only server mode permits uploading the first device's identity.
        self.upload_identity_escrow_best_effort().await;
        self.check_generation(generation)?;
        Ok(data.user)
    }

    /// Upload only after confirming server mode for this session.
    async fn upload_identity_escrow_best_effort(&self) {
        let generation = self.generation.load(Ordering::SeqCst);
        if let Ok(status) = self.security_status().await {
            if status.backup_mode == RecoveryMode::Strict {
                return;
            }
        } else {
            return;
        }
        let req = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            if self.check_generation(generation).is_err() || self.current_user().is_none() {
                return;
            }
            let Ok(req) = self.authed(self.http.put(self.url("/api/account/identity-backup")))
            else {
                return;
            };
            let mut payload = IdentityBackupRequest {
                device_id: self.device_id(),
                identity_secret: self.identity().secret_b64(),
            };
            let req = req.json(&payload);
            payload.identity_secret.zeroize();
            req
        };
        let _ = req.send().await;
    }

    /// Remember which own devices exist so the next new device can be detected.
    async fn seed_known_devices(&self) {
        let db = self.db();
        if let Ok(devices) = self.my_devices().await {
            let ids = devices
                .iter()
                .map(|d| d.device_id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let _ = db.set_setting(KNOWN_OWN_DEVICES, &ids);
        }
    }

    /// Poll briefly for a sealed snapshot uploaded by another device. Covers the
    /// race where the “new device” notice was sent before this socket connected.
    fn spawn_history_pull(&self) {
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(token) = self.token() else {
            return;
        };
        let http = self.http.clone();
        let base = self.server_url();
        let db = self.db();
        let events = self.events.clone();
        let identity = self.identity();
        let device_id = self.device_id();
        let task = tokio::spawn(async move {
            for _ in 0..10 {
                if pull_auto_history(&http, &base, &token, &db, &events, &identity, &device_id)
                    .await
                {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        if let Some(old) = self
            .history_pull
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(task)
        {
            old.abort();
        }
    }

    async fn node_identity_info(&self) -> Result<NodeInfoResponse, EngineError> {
        let resp = self.http.get(self.url("/api/node/info")).send().await?;
        parse_json(resp).await
    }

    /// Stage 4A: optional proof-of-possession of the portable identity root key
    /// for register/login/2FA. Missing node info is tolerated: `finish_auth`
    /// binds explicitly via `POST /api/account/identity/bind` when needed.
    async fn identity_bind_fields(
        &self,
        username: &str,
    ) -> (Option<String>, Option<i64>, Option<String>) {
        let Ok(node) = self.node_identity_info().await else {
            return (None, None, None);
        };
        let root = self.identity_root();
        let timestamp = now_ms();
        let signature = root.sign_identity_bind(username, &node.node_id, timestamp);
        (Some(root.public_b64()), Some(timestamp), Some(signature))
    }

    fn is_identity_already_bound(bytes: &[u8]) -> bool {
        serde_json::from_slice::<ApiErrorBody>(bytes)
            .map(|body| body.code == "identity_already_bound")
            .unwrap_or(false)
    }

    pub async fn login(&self, username: &str, password: &str) -> Result<LoginOutcome, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let (pubkey, timestamp, signature) = if self
            .profile
            .get_setting(&pending_key(&self.server_url(), username))?
            .is_some()
        {
            (None, None, None)
        } else {
            self.identity_bind_fields(username).await
        };
        let resp = self
            .http
            .post(self.url("/api/auth/login"))
            .json(&LoginRequest {
                identity_pubkey: pubkey,
                identity_bind_timestamp: timestamp,
                identity_bind_signature: signature,
                username: username.to_string(),
                password: password.to_string(),
                public_key: Some(self.identity().public_b64()),
                device_name: Some(self.device_name()),
                device_id: Some(self.device_id()),
                no_device: false,
            })
            .send()
            .await?;
        let (mut status, mut bytes) = read_json_bytes(resp).await?;
        if !status.is_success() && Self::is_identity_already_bound(&bytes) {
            // This device has a fresh root key, while the account is already
            // bound to its permanent one: log in normally, `finish_auth` then
            // leaves the existing binding untouched.
            let resp = self
                .http
                .post(self.url("/api/auth/login"))
                .json(&LoginRequest {
                    identity_pubkey: None,
                    identity_bind_timestamp: None,
                    identity_bind_signature: None,
                    username: username.to_string(),
                    password: password.to_string(),
                    public_key: Some(self.identity().public_b64()),
                    device_name: Some(self.device_name()),
                    device_id: Some(self.device_id()),
                    no_device: false,
                })
                .send()
                .await?;
            (status, bytes) = read_json_bytes(resp).await?;
        }
        if !status.is_success() {
            return Err(api_error_from(bytes, status));
        }
        // Success is a `LoginResponse`; TOTP-enabled accounts answer with a
        // `LoginChallenge` instead.
        if let Ok(challenge) = serde_json::from_slice::<LoginChallenge>(&bytes) {
            if challenge.requires_2fa {
                let _ = self.db().set_setting("pending_login_username", username);
                return Ok(LoginOutcome::TwoFactor {
                    challenge_token: challenge.challenge_token,
                });
            }
        }
        let data: LoginResponse = serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("ответ сервера", "Server response")
            ))
        })?;
        Ok(LoginOutcome::Done(Box::new(
            self.finish_login(data, generation).await?,
        )))
    }

    /// Second step of a two-factor login: six-digit TOTP or a backup code.
    pub async fn login_two_factor(
        &self,
        challenge_token: &str,
        code: &str,
    ) -> Result<UserDto, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let username = self
            .db()
            .get_setting("pending_login_username")?
            .unwrap_or_default();
        let (pubkey, timestamp, signature) = if username.trim().is_empty()
            || self
                .profile
                .get_setting(&pending_key(&self.server_url(), &username))?
                .is_some()
        {
            (None, None, None)
        } else {
            self.identity_bind_fields(&username).await
        };
        let resp = self
            .http
            .post(self.url("/api/auth/login/2fa"))
            .json(&LoginTwoFactorRequest {
                identity_pubkey: pubkey,
                identity_bind_timestamp: timestamp,
                identity_bind_signature: signature,
                challenge_token: challenge_token.to_string(),
                code: code.trim().to_string(),
                public_key: Some(self.identity().public_b64()),
                device_name: Some(self.device_name()),
                device_id: Some(self.device_id()),
                no_device: false,
            })
            .send()
            .await?;
        let (status, bytes) = read_json_bytes(resp).await?;
        if !status.is_success() {
            if Self::is_identity_already_bound(&bytes) {
                let resp = self
                    .http
                    .post(self.url("/api/auth/login/2fa"))
                    .json(&LoginTwoFactorRequest {
                        identity_pubkey: None,
                        identity_bind_timestamp: None,
                        identity_bind_signature: None,
                        challenge_token: challenge_token.to_string(),
                        code: code.trim().to_string(),
                        public_key: Some(self.identity().public_b64()),
                        device_name: Some(self.device_name()),
                        device_id: Some(self.device_id()),
                        no_device: false,
                    })
                    .send()
                    .await?;
                let data: LoginResponse = parse_json(resp).await?;
                return self.finish_login(data, generation).await;
            }
            return Err(api_error_from(bytes, status));
        }
        let data: LoginResponse = serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("ответ сервера", "Server response")
            ))
        })?;
        self.finish_login(data, generation).await
    }

    pub async fn register(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        invite_code: Option<&str>,
    ) -> Result<UserDto, EngineError> {
        self.register_with_legal(
            username,
            password,
            display_name,
            invite_code,
            None,
            Default::default(),
        )
        .await
    }

    /// Register and, when the node requires it, record the accepted legal
    /// document version in the same request. `accepted_legal_version` is the
    /// `legal.version` from `GET /api/node/info`; the node rejects the account
    /// with `legal_acceptance_required` when it is missing or stale.
    pub async fn register_with_legal(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        invite_code: Option<&str>,
        accepted_legal_version: Option<u32>,
        checks: messeger_shared::LegalChecks,
    ) -> Result<UserDto, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let (pubkey, timestamp, signature) = self.identity_bind_fields(username).await;
        let resp = self
            .http
            .post(self.url("/api/auth/register"))
            .json(&messeger_shared::Registration {
                checks,
                account: RegisterRequest {
                    accepted_legal_version,
                    identity_pubkey: pubkey,
                    identity_bind_timestamp: timestamp,
                    identity_bind_signature: signature,
                    username: username.to_string(),
                    password: password.to_string(),
                    display_name: display_name
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    public_key: Some(self.identity().public_b64()),
                    invite_code: invite_code
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    device_name: Some(self.device_name()),
                    device_id: Some(self.device_id()),
                },
            })
            .send()
            .await?;
        let data: LoginResponse = parse_json(resp).await?;
        self.finish_auth(data, generation).await
    }

    /// Native registration path: the UI has already shown and confirmed
    /// `saved_key`; only its verifier and authenticated ciphertext are sent.
    #[allow(clippy::too_many_arguments)]
    pub async fn register_with_recovery(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        invite_code: Option<&str>,
        accepted_legal_version: Option<u32>,
        checks: messeger_shared::LegalChecks,
        saved_key: &str,
    ) -> Result<UserDto, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let recovery = self
            .build_recovery_package(saved_key, &self.recovery_identity(), &[])
            .await?;
        let (pubkey, timestamp, signature) = self.identity_bind_fields(username).await;
        let registration = messeger_shared::Registration {
            checks,
            account: RegisterRequest {
                accepted_legal_version,
                identity_pubkey: pubkey,
                identity_bind_timestamp: timestamp,
                identity_bind_signature: signature,
                username: username.to_string(),
                password: password.to_string(),
                display_name: display_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                public_key: Some(self.identity().public_b64()),
                invite_code: invite_code
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                device_name: Some(self.device_name()),
                device_id: Some(self.device_id()),
            },
        };
        let mut body =
            serde_json::to_value(registration).map_err(|e| EngineError::Other(e.to_string()))?;
        body["recovery"] =
            serde_json::to_value(recovery).map_err(|e| EngineError::Other(e.to_string()))?;
        let resp = self
            .http
            .post(self.url("/api/auth/register-v2"))
            .json(&body)
            .send()
            .await?;
        let data: LoginResponse = parse_json(resp).await?;
        self.finish_auth(data, generation).await
    }

    /// Redeem the one-time bootstrap token printed by the node on first start
    /// and become its first administrator. The server answers with the same
    /// `LoginResponse` as a normal login, so the session starts immediately.
    pub async fn setup_claim(
        &self,
        setup_token: &str,
        username: &str,
        password: &str,
        display_name: Option<&str>,
    ) -> Result<UserDto, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let username = username.trim();
        let (pubkey, timestamp, signature) = self.identity_bind_fields(username).await;
        let resp = self
            .http
            .post(self.url("/api/setup/claim"))
            .json(&SetupClaimRequest {
                setup_token: setup_token.trim().to_string(),
                username: username.to_string(),
                password: password.to_string(),
                display_name: display_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                public_key: Some(self.identity().public_b64()),
                device_name: Some(self.device_name()),
                device_id: Some(self.device_id()),
                identity_pubkey: pubkey,
                identity_bind_timestamp: timestamp,
                identity_bind_signature: signature,
            })
            .send()
            .await?;
        let (status, bytes) = read_json_bytes(resp).await?;
        if !status.is_success() {
            let message = api_error_from(bytes, status).to_string();
            return Err(EngineError::SetupClaim {
                status: status.as_u16(),
                message,
            });
        }
        let data: LoginResponse = serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("ответ сервера", "Server response")
            ))
        })?;
        self.finish_auth(data, generation).await
    }

    pub async fn setup_claim_with_recovery(
        &self,
        setup_token: &str,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        saved_key: &str,
    ) -> Result<UserDto, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let username = username.trim();
        let recovery = self
            .build_recovery_package(saved_key, &self.recovery_identity(), &[])
            .await?;
        let (pubkey, timestamp, signature) = self.identity_bind_fields(username).await;
        let request = SetupClaimRequest {
            setup_token: setup_token.trim().to_string(),
            username: username.to_string(),
            password: password.to_string(),
            display_name: display_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            public_key: Some(self.identity().public_b64()),
            device_name: Some(self.device_name()),
            device_id: Some(self.device_id()),
            identity_pubkey: pubkey,
            identity_bind_timestamp: timestamp,
            identity_bind_signature: signature,
        };
        let mut body =
            serde_json::to_value(request).map_err(|e| EngineError::Other(e.to_string()))?;
        body["recovery"] =
            serde_json::to_value(recovery).map_err(|e| EngineError::Other(e.to_string()))?;
        let resp = self
            .http
            .post(self.url("/api/setup/claim-v2"))
            .json(&body)
            .send()
            .await?;
        let (status, bytes) = read_json_bytes(resp).await?;
        if !status.is_success() {
            return Err(EngineError::SetupClaim {
                status: status.as_u16(),
                message: api_error_from(bytes, status).to_string(),
            });
        }
        let data: LoginResponse = serde_json::from_slice(&bytes)
            .map_err(|e| EngineError::Other(format!("setup claim response: {e}")))?;
        self.finish_auth(data, generation).await
    }

    /// Silent re-login on app start when a saved token is still valid.
    pub async fn restore_session(&self) -> Result<Option<UserDto>, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let Some(saved) = self.saved_session()? else {
            return Ok(None);
        };
        if saved.base != self.server_url() || saved.key != self.verified_key().await? {
            return Ok(None);
        }
        self.check_generation(generation)?;
        if let Some(user) = self.current_user() {
            return Ok(Some(user));
        }
        let resp = self
            .http
            .get(endpoint(&saved.base, "/api/me"))
            .bearer_auth(&saved.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            self.profile.delete_setting("session_v1")?;
            return Ok(None);
        }
        let user: UserDto = parse_json(resp).await?;
        let imported = self.signed_out.db.get_setting("identity_public")?.is_some();
        let (generation, _) = self.activate(generation, saved, &user, None)?;
        if imported {
            self.rebind_activated_device(generation).await?;
        }
        if let Err(e) = self.ensure_identity_bound().await {
            debug!("identity bind deferred: {e}");
        }
        // Restore is the point where a missed key publication is noticed: the
        // server may have a session but no usable E2E key for this device.
        // An offline start must still work, so a failure only clears the flag —
        // the next `Ready` keeps retrying until the relay confirms the key.
        if let Err(e) = self.publish_device_key_with_retry().await {
            warn!("device key publication deferred until the socket is ready: {e}");
        }
        let _ = self.refresh_blocked_users().await;
        self.check_generation(generation)?;
        self.emit(EngineEvent::Auth { user: user.clone() });
        let escrow_new = self.adopt_escrow_for_history().await.unwrap_or(false);
        // Messages that arrived while the app was closed: a saved token alone
        // used to bring the socket up without ever fetching them.
        if let Err(e) = self.sync_all().await {
            warn!("restore sync failed: {e}");
        }
        if imported || escrow_new {
            let _ = self.redecrypt_history().await;
        }
        let _ = self.http.transport().refresh(&self.server_url()).await;
        self.start_ws();
        self.seed_known_devices().await;
        self.spawn_history_pull();
        self.check_generation(generation)?;
        Ok(Some(user))
    }

    fn forget_escrow(&self) {
        let _ = self.db().write_settings(&[
            (SETTING_ESCROW_SECRET, None),
            (SETTING_ESCROW_DEVICE_ID, None),
        ]);
    }

    pub fn logout(&self) -> Result<(), EngineError> {
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        self.reset_session()
    }

    fn reset_session(&self) -> Result<(), EngineError> {
        #[cfg(not(any(target_os = "android", target_os = "ios", target_arch = "wasm32")))]
        self.developer_inbox.clear();
        if self.current_user().is_some() {
            self.db().invalidate_ratchet()?;
            for key in ["identity_secret", "identity_public", "device_id"] {
                self.signed_out.db.delete_setting(key)?;
            }
            *self.identity.write().unwrap_or_else(|p| p.into_inner()) =
                Arc::new(crate::crypto::IdentityKeys::generate());
        }
        self.ble_stop();
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.switch_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(task) = self
            .history_pull
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            task.abort();
        }
        for cancels in [&self.upload_cancels, &self.download_cancels] {
            for (_, flag) in cancels.lock().unwrap_or_else(|p| p.into_inner()).drain() {
                flag.store(true, Ordering::SeqCst);
            }
        }
        *self.active_chat.write().unwrap_or_else(|p| p.into_inner()) = None;
        // The mic test must never survive the session that started it.
        self.audio.stop_mic_test();
        self.stop_native_call();
        self.forget_escrow();
        self.stop_ws();
        self.http.transport().forget();
        *self.current_call.write().unwrap_or_else(|p| p.into_inner()) = None;
        *self.ice_cache.write().unwrap_or_else(|p| p.into_inner()) = None;
        *self.token.write().unwrap_or_else(|p| p.into_inner()) = None;
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = None;
        // The next account must publish its own key before sending anything.
        self.device_key_published.store(false, Ordering::SeqCst);
        // Plaintext search data must not survive the session that produced it.
        self.db().purge_search_index();
        *self.history.write().unwrap_or_else(|p| p.into_inner()) = self.signed_out.clone();
        self.profile.delete_setting("session_v1")?;
        self.profile.delete_setting("token")?;
        self.profile.delete_setting("pending_login_username")?;
        Ok(())
    }

    /// Tell the server to drop this session, then clear it locally.
    pub async fn logout_remote(&self) -> Result<(), EngineError> {
        if let Ok(req) = self.authed(self.http.post(self.url("/api/auth/logout"))) {
            let _ = req.send().await;
        }
        self.logout()
    }

    // -- two-factor auth, recovery keys, identity escrow ------------------

    pub async fn security_status(&self) -> Result<SecurityStatus, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/security/status")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn totp_setup(
        &self,
        current_password: &str,
    ) -> Result<TotpSetupResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/security/2fa/setup")))?
            .json(&PasswordConfirmRequest {
                current_password: current_password.to_string(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn totp_enable(&self, code: &str) -> Result<TotpEnableResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/security/2fa/enable")))?
            .json(&TotpEnableRequest {
                code: code.trim().to_string(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn totp_disable(&self, current_password: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/security/2fa/disable")))?
            .json(&PasswordConfirmRequest {
                current_password: current_password.to_string(),
            })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    pub async fn regenerate_backup_codes(
        &self,
        current_password: &str,
    ) -> Result<BackupCodesResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/security/2fa/backup-codes")))?
            .json(&PasswordConfirmRequest {
                current_password: current_password.to_string(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    fn recovery_identity(&self) -> RecoveryIdentity {
        RecoveryIdentity {
            id: self.device_id(),
            secret: Zeroizing::new(self.identity().secret_bytes()),
            root: self.identity_root(),
        }
    }

    fn validate_recovery_history(
        current_id: &str,
        current_secret: &str,
        devices: Vec<RecoveryHistoryDevice>,
    ) -> Result<Vec<RecoveryHistoryDevice>, EngineError> {
        let mut result = Vec::<RecoveryHistoryDevice>::new();
        let mut seen = HashMap::<String, usize>::new();
        for mut device in devices {
            if device.device_id.trim().is_empty()
                || device.device_id.trim() != device.device_id
                || device.device_id.len() > 128
            {
                return Err(EngineError::Other("invalid recovery device id".into()));
            }
            if device.device_id == current_id {
                if device.identity_secret != current_secret {
                    return Err(EngineError::Other("conflicting recovery identity".into()));
                }
                continue;
            }
            let identity = crate::crypto::IdentityKeys::from_secret_b64(&device.identity_secret)
                .map_err(|_| EngineError::Other("invalid recovery history key".into()))?;
            device.identity_secret.zeroize();
            device.identity_secret = identity.secret_b64();
            if let Some(previous) = seen.get(&device.device_id) {
                if result[*previous].identity_secret != device.identity_secret {
                    return Err(EngineError::Other(
                        "recovery history contains conflicting keys for one device".into(),
                    ));
                }
                continue;
            }
            seen.insert(device.device_id.clone(), result.len());
            result.push(device);
        }
        if result.len() > 64 {
            return Err(EngineError::Other("recovery history limit exceeded".into()));
        }
        Ok(result)
    }

    fn pack_recovery_device(
        key: &str,
        device_id: &str,
        secret: &[u8; 32],
        root: Option<&[u8; 32]>,
        history: &[RecoveryHistoryDevice],
    ) -> Result<RecoveryWirePackage, EngineError> {
        let history = Self::validate_recovery_history(
            device_id,
            &Zeroizing::new(crate::crypto::secret_b64(secret)),
            history.to_vec(),
        )?;
        let mut wrapped_history = Vec::with_capacity(history.len());
        for device in &history {
            let old = crate::crypto::IdentityKeys::from_secret_b64(&device.identity_secret)?;
            let mut old_secret = old.secret_bytes();
            let wrapped =
                crate::crypto::wrap_identity_for_recovery(key, &device.device_id, &old_secret);
            old_secret.zeroize();
            wrapped_history.push(wrapped?);
        }
        let wrapped_backup = crate::crypto::wrap_identity_for_recovery_v2(
            key,
            device_id,
            secret,
            root,
            &wrapped_history,
        )?;
        let (check, checked_history) = Self::open_recovery_backup(key, 2, &wrapped_backup)?;
        let checked_secret = zeroize::Zeroizing::new(check.identity.secret_bytes());
        let checked_root = check
            .root
            .map(|key| zeroize::Zeroizing::new(key.secret_bytes()));
        if check.id != device_id
            || &*checked_secret != secret
            || checked_root.as_deref() != root
            || checked_history != history
        {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "Проверка пакета восстановления не прошла",
                    "Recovery package verification failed",
                )
                .into(),
            ));
        }
        Ok(RecoveryWirePackage {
            version: 2,
            auth_verifier: Zeroizing::new(crate::crypto::recovery_auth_verifier(key)?),
            wrapped_backup,
            confirmed: true,
        })
    }

    async fn build_recovery_package(
        &self,
        key: &str,
        device: &RecoveryIdentity,
        additional: &[RecoveryHistoryDevice],
    ) -> Result<RecoveryWirePackage, EngineError> {
        if key.trim().is_empty() {
            return Err(EngineError::Other(
                "confirmed recovery key is required".into(),
            ));
        }

        // A root that is not the account's pinned root is local-only and must
        // never be smuggled into the new recovery package (same rule as PWA).
        let include_root = if self.current_user().is_some() {
            self.identity_status()
                .await?
                .identity_pubkey
                .as_deref()
                .map(str::trim)
                .filter(|bound| !bound.is_empty())
                .is_none_or(|bound| bound == device.root.public_b64())
        } else {
            true
        };

        let root = include_root.then(|| Zeroizing::new(device.root.secret_bytes()));
        Self::pack_recovery_device(key, &device.id, &device.secret, root.as_deref(), additional)
    }

    /// Rotate using only the key already displayed and reconfirmed by the UI.
    pub async fn create_recovery_key(
        &self,
        current_password: &str,
        saved_key: &str,
    ) -> Result<String, EngineError> {
        self.change_recovery("rotate", current_password, Some(saved_key), true)
            .await?;
        Ok(saved_key.to_string())
    }

    pub async fn delete_recovery_key(&self, current_password: &str) -> Result<(), EngineError> {
        self.change_recovery("delete", current_password, None, true)
            .await?;
        Ok(())
    }

    pub async fn set_recovery_mode(
        &self,
        strict: bool,
        current_password: &str,
        saved_key: Option<&str>,
        consent: bool,
    ) -> Result<SecurityStatus, EngineError> {
        if !consent {
            return Err(EngineError::Other(
                "recovery change consent is required".into(),
            ));
        }
        self.change_recovery(
            if strict { "strict" } else { "server" },
            current_password,
            saved_key,
            consent,
        )
        .await
    }

    async fn change_recovery(
        &self,
        action: &str,
        current_password: &str,
        saved_key: Option<&str>,
        consent: bool,
    ) -> Result<SecurityStatus, EngineError> {
        if !consent || !matches!(action, "server" | "strict" | "rotate" | "delete") {
            return Err(EngineError::Other("invalid recovery change".into()));
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let (base, token, scope) = self.session_parts()?;
        let (device, original) = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            (
                self.recovery_identity(),
                Zeroizing::new(scope.db.get_setting(SETTING_RECOVERY_HISTORY)?),
            )
        };
        let mut additional: Vec<RecoveryHistoryDevice> =
            serde_json::from_str(original.as_deref().unwrap_or("[]"))
                .map_err(|_| EngineError::Other("invalid local recovery history".into()))?;
        let check_snapshot = |expected: Option<&str>| -> Result<(), EngineError> {
            self.check_generation(generation)?;
            if self.device_id() != device.id
                || Zeroizing::new(self.identity().secret_bytes()) != device.secret
                || Zeroizing::new(self.identity_root().secret_bytes())
                    != Zeroizing::new(device.root.secret_bytes())
                || Zeroizing::new(scope.db.get_setting(SETTING_RECOVERY_HISTORY)?).as_deref()
                    != expected
            {
                return Err(EngineError::Other("local recovery state changed".into()));
            }
            Ok(())
        };
        let state: RecoveryWireState = parse_json(
            self.http
                .get(format!("{base}/api/account/recovery-state"))
                .bearer_auth(&token)
                .send()
                .await?,
        )
        .await?;
        {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            check_snapshot(original.as_deref())?;
        }
        additional.extend(state.identity_backup);
        let history = Self::validate_recovery_history(
            &device.id,
            &Zeroizing::new(crate::crypto::secret_b64(&device.secret)),
            additional,
        )?;
        let recovery = if matches!(action, "server" | "delete") {
            None
        } else {
            let key = saved_key
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| EngineError::Other("confirmed recovery key is required".into()))?;
            Some(self.build_recovery_package(key, &device, &history).await?)
        };
        let request = RecoveryChangeRequest {
            revision: state.revision,
            current_password,
            action,
            consent,
            recovery: recovery.as_ref(),
        };
        let send = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            check_snapshot(original.as_deref())?;
            if recovery.is_some() && (original.is_some() || !history.is_empty()) {
                let serialized = Zeroizing::new(
                    serde_json::to_string(&history)
                        .map_err(|e| EngineError::Other(e.to_string()))?,
                );
                if original.as_deref() != Some(serialized.as_str()) {
                    scope
                        .db
                        .set_setting(SETTING_RECOVERY_HISTORY, &serialized)?;
                }
                check_snapshot(Some(&serialized))?;
            }
            self.http
                .post(format!("{base}/api/account/recovery-change"))
                .bearer_auth(token)
                .json(&request)
                .send()
        };
        let status: SecurityStatus = parse_json(send.await?).await?;
        self.check_generation(generation)?;
        if action == "strict" {
            self.forget_escrow();
        } else if action == "server" {
            self.upload_identity_escrow_best_effort().await;
        }
        Ok(status)
    }

    /// Fetch the escrowed identity of this account (`server` mode) and adopt it.
    pub async fn restore_identity_from_escrow(&self) -> Result<bool, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let (base, token, _) = self.session_parts()?;
        let resp = self
            .http
            .get(endpoint(&base, "/api/account/identity-backup"))
            .bearer_auth(&token)
            .send()
            .await?;
        let backup: Option<IdentityBackupDto> = parse_json(resp).await?;
        let Some(mut backup) = backup else {
            return Ok(false);
        };
        let identity = crate::crypto::IdentityKeys::from_secret_b64(&backup.identity_secret);
        backup.identity_secret.zeroize();
        self.install_restored_device(
            generation,
            RecoveredDevice {
                id: backup.device_id,
                identity: identity?,
                root: None,
            },
            None,
        )
        .await?;
        Ok(true)
    }

    async fn install_restored_device(
        &self,
        generation: u64,
        device: RecoveredDevice,
        trust: Option<&messeger_shared::ratchet::PortableTrust>,
    ) -> Result<(), EngineError> {
        let (rollback, previous, active) = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            let previous = self.identity();
            let rollback = RecoveryRollback::install(self, &self.db(), &device, Vec::new())?;
            self.stop_ws();
            self.device_key_published.store(false, Ordering::SeqCst);
            *self.identity.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(device.identity);
            (rollback, previous, self.current_user().is_some())
        };
        let result = async {
            if active {
                self.rebind_device(generation, &device.id, &self.identity())
                    .await?;
            }
            {
                let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
                self.check_generation(generation)?;
                self.db()
                    .retire_ratchet(&device.id, trust)
                    .map_err(|e| EngineError::Other(e.to_string()))?;
            }
            if active {
                self.sync_restored_device(generation).await?;
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            // A rebind reply may be lost. Do not publish the old key on an
            // uncertain server session. The next login reopens the restored DB.
            let reset = if active {
                self.reset_session()
            } else {
                *self.identity.write().unwrap_or_else(|p| p.into_inner()) = previous;
                Ok(())
            };
            rollback.restore(self)?;
            reset?;
        }
        result
    }

    async fn rebind_activated_device(&self, generation: u64) -> Result<(), EngineError> {
        if let Err(error) = self
            .rebind_device(generation, &self.device_id(), &self.identity())
            .await
        {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            self.check_generation(generation)?;
            self.reset_session()?;
            return Err(error);
        }
        self.check_generation(generation)
    }

    /// Move the session onto the restored device id.
    async fn rebind_device(
        &self,
        generation: u64,
        device_id: &str,
        identity: &crate::crypto::IdentityKeys,
    ) -> Result<(), EngineError> {
        let (base, token, _) = self.session_parts()?;
        self.check_generation(generation)?;
        let resp = self
            .http
            .post(endpoint(&base, "/api/auth/rebind-device"))
            .bearer_auth(&token)
            .json(&RebindDeviceRequest {
                device_id: device_id.to_string(),
                device_name: self.device_name(),
                public_key: identity.public_b64(),
            })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    async fn sync_restored_device(&self, generation: u64) -> Result<(), EngineError> {
        let (base, token, history) = self.session_parts()?;
        let me = self.require_me()?;
        let identity = self.identity();
        let device_id = self.device_id();
        self.check_generation(generation)?;
        let published = self.ensure_device_key_published().await;
        self.check_generation(generation)?;
        self.start_ws();
        let synced = catch_up_all(
            &self.http,
            &base,
            &token,
            &history.db,
            &history.cache,
            &self.events,
            &identity,
            &me.id,
            &device_id,
        )
        .await;
        self.check_generation(generation)?;
        self.redecrypt_history().await?;
        published?;
        synced?;
        Ok(())
    }

    /// Reset account access with an admin code and install the escrowed
    /// device identity if the node returned one.
    pub async fn recover_with_admin_code(
        &self,
        username: &str,
        code: &str,
        new_password: &str,
    ) -> Result<RecoveryOutcome, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let resp = self
            .http
            .post(self.url("/api/auth/recover/admin"))
            .json(&RecoverWithAdminCodeRequest {
                username: username.to_string(),
                code: code.trim().to_string(),
                new_password: new_password.to_string(),
                device_id: None,
                device_name: Some(self.device_name()),
                public_key: None,
            })
            .send()
            .await?;
        let result: RecoveryResult = parse_json(resp).await?;
        let recovered = if let Some(mut backup) = result.identity_backup {
            let identity = crate::crypto::IdentityKeys::from_secret_b64(&backup.identity_secret);
            backup.identity_secret.zeroize();
            Some(RecoveredDevice {
                id: backup.device_id,
                identity: identity?,
                root: None,
            })
        } else {
            None
        };
        let restored = recovered.is_some();
        let user = self
            .finish_auth_with_device(result.session, generation, recovered, Vec::new())
            .await?;
        Ok(RecoveryOutcome {
            user,
            strict: result.strict,
            restored_identity: restored,
            new_recovery_key: None,
        })
    }

    fn open_recovery_backup(
        key: &str,
        version: u32,
        wrapped: &str,
    ) -> Result<(RecoveredDevice, Vec<RecoveryHistoryDevice>), EngineError> {
        if version != 1 && version != 2 {
            return Err(EngineError::Other(
                "unsupported recovery package version".into(),
            ));
        }
        let mut backup = crate::crypto::unwrap_identity_with_recovery(key, wrapped)?;
        // Move into zeroizing key types before any fallible manifest parsing.
        let identity = crate::crypto::IdentityKeys::from_secret_bytes(backup.secret_bytes);
        backup.secret_bytes.zeroize();
        let root = backup
            .identity_root_secret
            .map(crate::crypto::IdentityRootKey::from_secret_bytes);
        backup.identity_root_secret.zeroize();
        let (device_id, history_blobs) = if version == 1 {
            (backup.device_id.clone(), Vec::new())
        } else {
            let manifest: serde_json::Value = serde_json::from_str(&backup.device_id)
                .map_err(|e| EngineError::Other(format!("recovery v2 manifest: {e}")))?;
            let id = manifest
                .get("device_id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| EngineError::Other("invalid recovery v2 device id".into()))?;
            let blobs = manifest
                .get("history")
                .and_then(serde_json::Value::as_array)
                .filter(|items| items.len() <= 64)
                .ok_or_else(|| EngineError::Other("invalid recovery v2 history".into()))?
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| EngineError::Other("invalid recovery history item".into()))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if manifest.get("version").and_then(serde_json::Value::as_u64) != Some(2) {
                return Err(EngineError::Other("invalid recovery v2 version".into()));
            }
            (id.to_string(), blobs)
        };
        let current = RecoveredDevice {
            id: device_id.clone(),
            identity,
            root,
        };
        let mut history = Vec::with_capacity(history_blobs.len());
        for blob in history_blobs {
            let mut item = crate::crypto::unwrap_identity_with_recovery(key, &blob)?;
            if item.device_id.trim().is_empty() || item.identity_root_secret.is_some() {
                item.secret_bytes.zeroize();
                item.identity_root_secret.zeroize();
                return Err(EngineError::Other(
                    "invalid v1 recovery history item".into(),
                ));
            }
            history.push(RecoveryHistoryDevice {
                device_id: item.device_id,
                identity_secret: crate::crypto::secret_b64(&item.secret_bytes),
            });
            item.secret_bytes.zeroize();
        }
        let count = history.len();
        let history = Self::validate_recovery_history(
            &device_id,
            &Zeroizing::new(current.identity.secret_b64()),
            history,
        )?;
        if count != history.len()
            || device_id.trim().is_empty()
            || device_id.trim() != device_id
            || device_id.len() > 128
        {
            return Err(EngineError::Other("invalid recovery device list".into()));
        }
        Ok((current, history))
    }

    /// Two-phase personal-key recovery. The replacement key/package has already
    /// been confirmed in the UI; the old key is never replayed after exchange.
    pub async fn recover_with_key(
        &self,
        saved_key: &str,
        username: &str,
        recovery_key: &str,
        new_password: &str,
        second_factor: &str,
    ) -> Result<RecoveryOutcome, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let recovery_key = recovery_key.trim();
        let old_verifier = Zeroizing::new(crate::crypto::recovery_auth_verifier(recovery_key)?);
        let new_verifier = Zeroizing::new(crate::crypto::recovery_auth_verifier(saved_key)?);
        if new_verifier == old_verifier {
            return Err(EngineError::Other(
                "replacement recovery key must differ".into(),
            ));
        }
        let base = self.server_url();
        let prepare = |verifier: &str| {
            self.http
                .post(format!("{base}/api/auth/recover/prepare"))
                .json(&serde_json::json!({
                    "username": username.trim(),
                    "recovery_key_verifier": verifier,
                }))
        };
        let original: RecoveryPrepareResponse =
            parse_json(prepare(&old_verifier).send().await?).await?;
        let (recovered, history) =
            Self::open_recovery_backup(recovery_key, original.version, &original.wrapped_backup)?;
        let replacement = {
            let secret = Zeroizing::new(recovered.identity.secret_bytes());
            let root = recovered
                .root
                .as_ref()
                .map(|key| Zeroizing::new(key.secret_bytes()));
            Self::pack_recovery_device(
                saved_key,
                &recovered.id,
                &secret,
                root.as_deref(),
                &history,
            )?
        };
        if replacement.auth_verifier != new_verifier {
            return Err(EngineError::Other(
                "replacement key verifier mismatch".into(),
            ));
        }
        let request = serde_json::json!({
            "username": username.trim(),
            "recovery_key_verifier": old_verifier.as_str(),
            "second_factor": second_factor,
            "new_password": new_password,
            "device_name": self.device_name(),
            "revision": original.revision,
            "recovery": replacement,
        });
        self.check_generation(generation)?;
        let exchange = self
            .http
            .post(format!("{base}/api/auth/recover/exchange"))
            .json(&request)
            .send()
            .await;
        let result = match exchange {
            // A gateway can time out after the node commits the exchange.
            Ok(response) if response.status() == reqwest::StatusCode::REQUEST_TIMEOUT => None,
            Ok(response) if response.status().is_client_error() => {
                return Err(response_error(response).await)
            }
            Ok(response) => parse_json::<RecoveryExchangeResponse>(response).await.ok(),
            Err(_) => None,
        };
        let committed_error = || {
            EngineError::Other(
                crate::i18n::text(
                    "Ключ заменён. Используйте новый пароль и сохранённый новый ключ.",
                    "Key replaced. Use the new password and saved new key.",
                )
                .into(),
            )
        };
        let (session, strict_hint) = match result {
            Some(result) => (result.session, Some(result.strict)),
            None => {
                // The exchange may have committed even if the response was lost.
                // Probe using the replacement verifier and require byte-identical
                // ciphertext before completing login. Never rotate again here.
                let committed =
                    async { parse_json(prepare(&replacement.auth_verifier).send().await?).await }
                        .await;
                let committed: RecoveryPrepareResponse = committed.map_err(|source| {
                    EngineError::RecoveryProbe {
                        source: Box::new(source),
                        message: crate::i18n::text(
                            "Статус обмена неизвестен. Сохраните оба ключа и проверьте новый. Если обмен не состоялся, действует старый.",
                            "Exchange status unknown. Keep both keys and check the new one. The old one works if the exchange did not commit.",
                        ),
                    }
                })?;
                if committed.wrapped_backup != replacement.wrapped_backup {
                    return Err(EngineError::Other(
                        "recovery key was changed with a different package; use the new key".into(),
                    ));
                }
                if matches!(
                    (&original.user_id, &committed.user_id),
                    (Some(old), Some(new)) if old != new
                ) {
                    return Err(EngineError::NotAuthenticated);
                }
                {
                    let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
                    self.check_generation(generation)?;
                    self.save_pending(
                        pending_key(&base, username),
                        committed
                            .user_id
                            .clone()
                            .or_else(|| original.user_id.clone()),
                        &recovered,
                        &history,
                    )?;
                }
                let login = self
                    .http
                    .post(format!("{base}/api/auth/login"))
                    .json(&LoginRequest {
                        username: username.trim().to_string(),
                        password: new_password.to_string(),
                        // Publish only through rebind, after the account DB commits.
                        public_key: None,
                        device_name: Some(self.device_name()),
                        device_id: None,
                        no_device: true,
                        identity_pubkey: None,
                        identity_bind_timestamp: None,
                        identity_bind_signature: None,
                    })
                    .send()
                    .await
                    .map_err(|_| committed_error())?;
                let (status, bytes) = read_json_bytes(login)
                    .await
                    .map_err(|_| committed_error())?;
                if !status.is_success() {
                    return Err(committed_error());
                }
                if serde_json::from_slice::<LoginChallenge>(&bytes)
                    .is_ok_and(|challenge| challenge.requires_2fa)
                {
                    return Err(EngineError::Other(
                        crate::i18n::text("Ключ заменён. Войдите с новым паролем и пройдите 2FA. Для истории используйте новый ключ.","Key replaced. Sign in with the new password and complete 2FA. Use the new key for history.").into(),
                    ));
                }
                let session: LoginResponse =
                    serde_json::from_slice(&bytes).map_err(|_| committed_error())?;
                if !session.user.username.eq_ignore_ascii_case(username.trim())
                    || committed.user_id.is_some_and(|id| id != session.user.id)
                {
                    return Err(EngineError::NotAuthenticated);
                }
                (session, None)
            }
        };
        if !session.user.username.eq_ignore_ascii_case(username.trim())
            || original.user_id.is_some_and(|id| id != session.user.id)
        {
            return Err(EngineError::NotAuthenticated);
        }
        let user = self
            .finish_auth_with_device(session, generation, Some(recovered), history)
            .await
            .map_err(|_| committed_error())?;
        let strict = match strict_hint {
            Some(strict) => strict,
            None => match self.security_status().await {
                Ok(status) => status.backup_mode == RecoveryMode::Strict,
                Err(_) => {
                    // Unknown mode must never imply that escrow is available.
                    warn!("security status unavailable after recovery");
                    true
                }
            },
        };
        Ok(RecoveryOutcome {
            user,
            strict,
            restored_identity: true,
            new_recovery_key: None,
        })
    }

    // -- sessions / account security --------------------------------------
    pub async fn list_sessions(&self) -> Result<Vec<SessionInfo>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/auth/sessions")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn revoke_session(&self, session_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/auth/sessions/{session_id}"))),
            )?
            .send()
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            let _: serde_json::Value = parse_json(resp).await?;
            Ok(())
        }
    }

    pub async fn change_password(
        &self,
        current_password: &str,
        new_password: &str,
        revoke_other_sessions: bool,
    ) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/auth/change-password")))?
            .json(&ChangePasswordRequest {
                current_password: current_password.to_string(),
                new_password: new_password.to_string(),
                revoke_other_sessions,
            })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    #[cfg(target_os = "android")]
    pub fn push_owner(&self) -> Result<String, EngineError> {
        let binding = [self.server_url(), self.require_me()?.id, self.device_id()].join("\0");
        Ok(blake3::hash(binding.as_bytes()).to_hex().to_string())
    }

    #[cfg(target_os = "android")]
    pub async fn unified_push_key(&self) -> Result<String, EngineError> {
        let resp = self
            .http
            .get(self.url("/api/push/vapid-public-key"))
            .send()
            .await?;
        let config: serde_json::Value = parse_json(resp).await?;
        if config["enabled"] != true || config["wake_only"] != true {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "Узел не поддерживает фоновые уведомления UnifiedPush",
                    "Node does not support background UnifiedPush notifications",
                )
                .into(),
            ));
        }
        config["public_key"]
            .as_str()
            .filter(|s| s.len() == 87)
            .map(str::to_owned)
            .ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text("Некорректный ключ VAPID", "Invalid VAPID key").into(),
                )
            })
    }

    #[cfg(target_os = "android")]
    pub async fn update_unified_push(
        &self,
        owner: &str,
        subscription: Option<serde_json::Value>,
    ) -> Result<(), EngineError> {
        let request = match subscription {
            Some(mut data) => {
                data["wake_only"] = true.into();
                self.http
                    .post(self.url("/api/push/web-subscribe"))
                    .json(&data)
            }
            None => self
                .http
                .delete(self.url("/api/push/web-subscribe?wake_only=true")),
        };
        let request = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            if self.push_owner()? != owner {
                return Err(EngineError::NotAuthenticated);
            }
            self.authed(request)?
        };
        let _: serde_json::Value = parse_json(request.send().await?).await?;
        Ok(())
    }

    #[cfg(target_os = "android")]
    pub async fn test_unified_push(&self) -> Result<(), EngineError> {
        let request = self.authed(self.http.post(self.url("/api/push/test")))?;
        let result: serde_json::Value = parse_json(request.send().await?).await?;
        if result["sent"] != true {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "Push-сервер не подтвердил приём уведомления",
                    "Push server did not confirm notification delivery",
                )
                .into(),
            ));
        }
        Ok(())
    }

    /// Register the opaque APNs/FCM token of this installation. The relay only
    /// stores it and uses it for blind “something arrived” alerts.
    pub async fn register_push_token(
        &self,
        platform: &str,
        token: &str,
        sandbox: bool,
    ) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/devices/push-token")))?
            .json(&PushTokenRequest {
                platform: platform.to_string(),
                token: token.to_string(),
                sandbox,
            })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    /// Forget this installation's token (best effort; session revoke does it too).
    pub async fn unregister_push_token(&self) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.delete(self.url("/api/devices/push-token")))?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    pub async fn create_invite(
        &self,
        max_uses: Option<i64>,
        ttl_hours: Option<i64>,
        label: Option<&str>,
    ) -> Result<InviteCodeInfo, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/admin/invites")))?
            .json(&CreateInviteRequest {
                max_uses,
                ttl_hours,
                label: label
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn list_invites(&self) -> Result<Vec<InviteCodeInfo>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/admin/invites")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn revoke_invite(&self, code: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/admin/invites/{}", urlencoding(code)))),
            )?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    pub async fn admin_users(&self) -> Result<Vec<AdminUserDto>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/admin/users")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// «Жалобы и предложения». Works without a session (login screen); `logs`
    /// is the already-sanitized client diagnostic log.
    pub async fn submit_feedback(
        &self,
        request: FeedbackRequest,
    ) -> Result<FeedbackCreated, EngineError> {
        let mut req = self.http.post(self.url("/api/feedback")).json(&request);
        if self.token().is_some() {
            req = self.authed(req)?;
        }
        parse_json(req.send().await?).await
    }

    pub async fn admin_feedback(&self) -> Result<Vec<FeedbackReportDto>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/admin/feedback")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn admin_set_feedback_status(
        &self,
        id: &str,
        status: &str,
    ) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .patch(self.url(&format!("/api/admin/feedback/{}", urlencoding(id))))
                    .json(&FeedbackStatusRequest {
                        status: status.to_string(),
                    }),
            )?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    /// Issue a one-time password-reset code for another account (admin only).
    pub async fn admin_issue_recovery_code(
        &self,
        user_id: &str,
    ) -> Result<AdminRecoveryCodeResponse, EngineError> {
        let resp = self
            .authed(self.http.post(self.url(&format!(
                "/api/admin/users/{}/recovery-code",
                urlencoding(user_id)
            ))))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn admin_revoke_recovery_codes(&self, user_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.delete(self.url(&format!(
                "/api/admin/users/{}/recovery-code",
                urlencoding(user_id)
            ))))?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    /// Emergency removal of a lost authenticator (admin only, logged).
    pub async fn admin_reset_totp(&self, user_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/admin/users/{}/2fa", urlencoding(user_id)))),
            )?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    /// Public server description used by the login screen (`bootstrap_open`).
    pub async fn server_info(&self) -> Result<ServerInfoResponse, EngineError> {
        fetch_server_info(&self.server_url()).await
    }

    /// Public, rate-limited check of an invite link before registration.
    pub async fn validate_invite(&self, code: &str) -> Result<InviteValidation, EngineError> {
        let trimmed = invite_code_from_input(code);
        let resp = self
            .http
            .get(self.url(&format!("/api/invites/validate/{}", urlencoding(&trimmed))))
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn my_devices(&self) -> Result<Vec<ChatMemberDevice>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/auth/devices")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Repair a device key that failed to publish earlier (interrupted login,
    /// server restart, old build). Returns `true` when the key was re-sent.
    pub async fn ensure_device_key_published(&self) -> Result<bool, EngineError> {
        let (base, token, _) = self.session_parts()?;
        let sent = publish_device_key_if_missing(
            &self.http,
            &base,
            &token,
            &self.device_id(),
            &self.identity(),
        )
        .await?;
        self.device_key_published.store(true, Ordering::SeqCst);
        Ok(sent)
    }

    /// Three attempts with a short backoff. Login/register treat a failure as
    /// fatal; restore logs it and leaves the flag clear so every `Ready` retries
    /// the publication without blocking an offline start (P0-3).
    async fn publish_device_key_with_retry(&self) -> Result<bool, EngineError> {
        let (base, token, _) = self.session_parts()?;
        let identity = self.identity();
        let device_id = self.device_id();
        let result = retry_device_key(3, || {
            publish_device_key_if_missing(&self.http, &base, &token, &device_id, &identity)
        })
        .await;
        self.device_key_published
            .store(result.is_ok(), Ordering::SeqCst);
        result
    }

    // -- call network config ----------------------------------------------

    async fn fetch_ice_config(&self) -> Result<IceConfigResponse, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/calls/ice-config")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Cached ICE servers: refreshed once half of the TURN TTL has elapsed.
    /// A failed refresh silently falls back to the stale value.
    pub async fn ice_config(&self) -> Result<IceConfigResponse, EngineError> {
        let cached = self
            .ice_cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some((config, fetched_at)) = &cached {
            let half_ttl_ms = config.ttl_seconds.max(60) * 500;
            if now_ms() - fetched_at < half_ttl_ms {
                return Ok(config.clone());
            }
        }
        match self.fetch_ice_config().await {
            Ok(config) => {
                *self.ice_cache.write().unwrap_or_else(|p| p.into_inner()) =
                    Some((config.clone(), now_ms()));
                Ok(config)
            }
            Err(e) => cached.map(|(config, _)| config).ok_or(e),
        }
    }

    pub fn cached_ice_servers(&self) -> Vec<IceServerConfig> {
        self.ice_cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(config, _)| config.ice_servers.clone())
            .unwrap_or_default()
    }

    // -- sync -------------------------------------------------------------

    pub async fn sync_all(&self) -> Result<(), EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let (base, token, history) = self.session_parts()?;
        let db = &history.db;
        let me = self.require_me()?;
        let resp = self
            .authed(self.http.get(self.url("/api/chats")))?
            .send()
            .await?;
        let chats: Vec<ChatDto> = parse_json(resp).await?;
        for chat in &chats {
            self.check_generation(generation)?;
            db.upsert_chat(chat)?;
            if chat.cleared_before_seq > 0 {
                let _ = self.apply_cleared_before_seq(&chat.id, chat.cleared_before_seq);
            }
        }
        discover_locked_chats(&self.http, &base, &token, db).await;
        self.emit_chats();

        for chat in &chats {
            self.check_generation(generation)?;
            if let Err(e) = self.sync_chat(&chat.id, &me.id).await {
                debug!("sync chat {} failed: {e}", chat.id);
            }
        }
        self.emit_chats();
        Ok(())
    }

    async fn sync_chat(&self, chat_id: &str, me_id: &str) -> Result<(), EngineError> {
        let after = self.db().history_cursor(chat_id)?;
        if let Err(e) = self.sync_chat_deletions(chat_id).await {
            debug!("sync deletions {chat_id} failed: {e}");
        }
        self.sync_chat_from_guarded(chat_id, me_id, after, None)
            .await
    }

    /// Refresh one chat from the relay **after** its local window was handed to
    /// the UI, so a click never waits for the network. The generation check
    /// runs before each step and between pages: rapid A → B → C switching stops
    /// the work of A and B instead of piling up requests and database writes.
    pub async fn refresh_chat_in_background(&self, chat_id: String, generation: u64) {
        let Some(me) = self.current_user() else {
            return;
        };
        let cancel = Some((self.switch_gen.as_ref(), generation));
        if !self.is_current_chat_switch(generation) {
            return;
        }
        if let Err(error) = self.sync_chat_deletions_guarded(&chat_id, cancel).await {
            debug!("background deletions {chat_id}: {error}");
        }
        if !self.is_current_chat_switch(generation) {
            return;
        }
        let after = match self.db().history_cursor(&chat_id) {
            Ok(seq) => seq,
            Err(error) => {
                debug!("background last_seq {chat_id}: {error}");
                return;
            }
        };
        if let Err(error) = self
            .sync_chat_from_guarded(&chat_id, &me.id, after, cancel)
            .await
        {
            debug!("background chat sync {chat_id}: {error}");
        }
    }

    /// Apply the delete-for-everyone tombstones this device has not seen yet.
    ///
    /// Live `MessageDeleted` frames are fire-and-forget, so a phone that was
    /// offline — or a window that was unloaded in the cold tray — never gets a
    /// replay. `messages?after_seq=` only returns live rows, so deletions of
    /// already-synced messages need their own per-chat cursor.
    pub async fn sync_chat_deletions(&self, chat_id: &str) -> Result<usize, EngineError> {
        self.sync_chat_deletions_guarded(chat_id, None).await
    }

    async fn sync_chat_deletions_guarded(
        &self,
        chat_id: &str,
        cancel: SwitchCancel<'_>,
    ) -> Result<usize, EngineError> {
        let me = self.require_me()?;
        let (base, token, history) = self.session_parts()?;
        let applied = fetch_deletions(
            &self.http,
            &base,
            &token,
            &history.db,
            &history.cache,
            &me.id,
            chat_id,
            cancel,
        )
        .await?;
        if applied > 0 {
            self.emit(EngineEvent::ChatHistoryUpdated {
                chat_id: chat_id.to_string(),
            });
            self.emit_chats();
        }
        Ok(applied)
    }

    /// Page through `GET /api/messages?after_seq=` until the relay has nothing
    /// newer. A single request is capped by the server, so a device that was
    /// offline for a long time would otherwise silently miss the tail.
    async fn sync_chat_from_guarded(
        &self,
        chat_id: &str,
        me_id: &str,
        after: i64,
        cancel: SwitchCancel<'_>,
    ) -> Result<(), EngineError> {
        let (base, token, history) = self.session_parts()?;
        fetch_chat_after(
            &self.http,
            &base,
            &token,
            &history.db,
            &history.cache,
            &self.events,
            &self.identity(),
            me_id,
            &self.device_id(),
            chat_id,
            after,
            cancel,
        )
        .await
        .map(|_| ())
    }

    /// In `server` mode, remember the account escrow identity so history
    /// written before this device existed becomes readable. The device keeps
    /// its own id/key pair; the escrow is only a decryption fallback.
    /// Returns `true` when a new (different) escrow identity was stored.
    pub async fn adopt_escrow_for_history(&self) -> Result<bool, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let (base, token, _) = self.session_parts()?;
        let resp = self
            .http
            .get(endpoint(&base, "/api/account/identity-backup"))
            .bearer_auth(&token)
            .send()
            .await?;
        let backup: Option<IdentityBackupDto> = parse_json(resp).await?;
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        self.check_generation(generation)?;
        let Some(mut backup) = backup else {
            // Strict mode (or no escrow): do not keep a local copy either.
            self.forget_escrow();
            return Ok(false);
        };
        if backup.device_id.trim().is_empty() || backup.device_id == self.device_id() {
            backup.identity_secret.zeroize();
            return Ok(false);
        }
        // Validate before storing: a broken escrow must not poison decryption.
        if let Err(error) = crate::crypto::IdentityKeys::from_secret_b64(&backup.identity_secret) {
            backup.identity_secret.zeroize();
            return Err(error.into());
        }
        let known = self.db().get_setting(SETTING_ESCROW_DEVICE_ID)?;
        let mut secret_known = self.db().get_setting(SETTING_ESCROW_SECRET)?;
        let unchanged = known.as_deref() == Some(backup.device_id.as_str())
            && secret_known.as_deref() == Some(backup.identity_secret.as_str());
        if let Some(secret) = secret_known.as_mut() {
            secret.zeroize();
        }
        if unchanged {
            backup.identity_secret.zeroize();
            return Ok(false);
        }
        let stored = self.db().write_settings(&[
            (SETTING_ESCROW_SECRET, Some(&backup.identity_secret)),
            (SETTING_ESCROW_DEVICE_ID, Some(&backup.device_id)),
        ]);
        backup.identity_secret.zeroize();
        stored?;
        self.emit(EngineEvent::Log {
            message: crate::i18n::text(
                "получена резервная копия ключей: старая история будет расшифрована",
                "Key backup received; old history will be decrypted",
            )
            .into(),
        });
        Ok(true)
    }

    /// Re-fetch chats that still hold undecryptable rows from the beginning so
    /// a newly available key (escrow, re-published device) fills them in.
    /// `upsert_message` keeps existing plaintext and clears `decrypt_error`.
    pub async fn redecrypt_history(&self) -> Result<(), EngineError> {
        let me = self.require_me()?;
        let chats = self.db().chats_with_decrypt_errors()?;
        for chat_id in &chats {
            if let Err(e) = self.sync_chat_from_guarded(chat_id, &me.id, 0, None).await {
                debug!("redecrypt {chat_id} failed: {e}");
            }
        }
        if !chats.is_empty() {
            self.emit_chats();
            for chat_id in &chats {
                self.emit(EngineEvent::ChatHistoryUpdated {
                    chat_id: chat_id.clone(),
                });
            }
        }
        Ok(())
    }

    // -- chats ------------------------------------------------------------

    pub fn list_chats(&self) -> Result<Vec<ChatView>, EngineError> {
        Ok(self.db().list_chats()?)
    }

    /// Unread messages across every non-muted chat. Muted chats never raise the
    /// tray/taskbar badge, matching the notification policy. Signed-out profiles
    /// report `0`: the login screen must not inherit the previous badge.
    pub fn unread_total(&self) -> i64 {
        if self.current_user().is_none() {
            return 0;
        }
        self.db()
            .list_chats()
            .map(|chats| {
                chats
                    .iter()
                    .filter(|chat| !chat.muted)
                    .map(|chat| chat.unread.max(0))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// The desktop shell reports whether the main window is actually in front of
    /// the user. While it is hidden or unloaded to the cold tray the visible
    /// chat must still count incoming messages, otherwise they never reach the
    /// tray badge or the AFK summary.
    pub fn set_window_focused(&self, focused: bool) {
        self.window_focused.store(focused, Ordering::SeqCst);
    }

    /// Clear the badge of the chat open in the UI. Called when the window
    /// regains focus: messages that arrived while it was hidden were counted as
    /// unread because they could not have been shown.
    pub fn mark_active_chat_read(&self) {
        let chat_id = self
            .active_chat
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(chat_id) = chat_id {
            if self.db().mark_read(&chat_id).is_ok() {
                self.mark_chat_read(&chat_id);
                self.emit_chats();
            }
        }
    }

    /// Report this session's presence to the relay. The server aggregates every
    /// live socket, so a desktop that reports `away` keeps the account reachable
    /// (`peer_online` stays true for 0.6.0 peers) and a phone that reports
    /// `offline` while hidden never drags a running PC down with it.
    pub fn set_presence(&self, status: PresenceStatus) {
        self.presence.store(presence_code(status), Ordering::SeqCst);
        let _ = self.send_client_event(ClientEvent::SetPresence { status });
    }

    pub async fn create_chat(&self, peer_username: &str) -> Result<ChatView, EngineError> {
        let chat = match self.post_create_chat(peer_username, None).await {
            Ok(chat) => chat,
            Err(EngineError::Api { code, .. }) if code == "pow_required" => {
                // First contact with a stranger: solve the node's proof of work
                // once and retry. Existing chats never ask for it.
                let params = self.pow_params(peer_username).await?;
                let stamp = solve_pow(params, now_ms()).await?;
                self.post_create_chat(peer_username, Some(stamp)).await?
            }
            Err(error) => return Err(error),
        };
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не сохранился", "Chat was not saved").into())
        })
    }

    async fn post_create_chat(
        &self,
        peer_username: &str,
        pow: Option<PowStamp>,
    ) -> Result<ChatDto, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/chats")))?
            .json(&CreateChatRequest {
                peer_username: peer_username.to_string(),
                pow,
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Exactly which canonical strings a first-contact stamp must hash.
    pub async fn pow_params(&self, handle: &str) -> Result<PowParamsResponse, EngineError> {
        let resp = self
            .authed(self.http.get(self.url(&format!(
                "/api/federation/pow/params?handle={}",
                urlencoding(handle)
            ))))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Cross-node nickname search over the locally verified gossip cache.
    pub async fn directory_search(
        &self,
        query: &str,
    ) -> Result<Vec<DirectorySearchResult>, EngineError> {
        if query.trim().chars().count() < 2 {
            return Ok(Vec::new());
        }
        let resp = self
            .authed(self.http.get(self.url(&format!(
                "/api/federation/directory/search?q={}",
                urlencoding(query.trim())
            ))))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// The owner's directory and direct-message policy.
    pub async fn privacy(&self) -> Result<PrivacySettings, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/profile/privacy")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    pub async fn update_privacy(
        &self,
        discoverable: Option<bool>,
        dm_privacy: Option<&str>,
    ) -> Result<PrivacySettings, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/profile/privacy")))?
            .json(&UpdatePrivacyRequest {
                discoverable,
                dm_privacy: dm_privacy.map(str::to_string),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Server-side fetch of another node's `/api/node/info` for the migration
    /// wizard. The client still verifies the signature and `node_id`.
    pub async fn probe_migration_node(&self, url: &str) -> Result<serde_json::Value, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url("/api/account/migration/probe-node")),
            )?
            .json(&ProbeMigrationNodeRequest {
                url: url.trim().to_string(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Only expose the node profile and guest-link operations to the WebView.
    pub async fn node_management(
        &self,
        method: &str,
        path: &str,
        data: serde_json::Value,
    ) -> Result<serde_json::Value, EngineError> {
        use base64::Engine as _;
        let invalid = || {
            EngineError::Other(
                crate::i18n::text(
                    "Некорректный запрос настроек узла",
                    "Invalid node settings request",
                )
                .into(),
            )
        };
        let valid_id = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        };
        let segments: Vec<_> = path.split('/').collect();
        let allowed = match (method, segments.as_slice()) {
            ("GET" | "PATCH", ["", "api", "admin", "policies" | "branding" | "legal"])
            | ("GET", ["", "api", "admin", "update-check"])
            | ("GET", ["", "api", "node", "info"])
            | ("POST", ["", "api", "federation", "delivery"])
            | ("GET" | "POST" | "DELETE", ["", "api", "admin", "federation", "rules"])
            | ("GET", ["", "api", "admin", "pack", "export"])
            | (
                "POST",
                ["", "api", "admin", "pack", "import"] | ["", "api", "admin", "branding", "logo"],
            ) => true,
            ("POST" | "DELETE", ["", "api", "admin", "users", user_id, "ban"]) => valid_id(user_id),
            ("GET", ["", "api", "admin", query]) => {
                *query == "audit-log"
                    || query.strip_prefix("audit-log?").is_some_and(|q| {
                        q.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'=' | b'&'))
                    })
            }
            ("GET" | "POST", ["", "api", "calls", room, "guest-links"]) => valid_id(room),
            ("DELETE", ["", "api", "calls", room, "guest-links", id]) => {
                valid_id(room) && valid_id(id)
            }
            _ => false,
        };
        if !allowed {
            return Err(invalid());
        }
        let url = self.url(path);
        let request = match method {
            "GET" => self.http.get(url),
            "PATCH" => self.http.patch(url).json(&data),
            "DELETE" => self.http.delete(url).json(&data),
            "POST" if path == "/api/admin/branding/logo" => {
                let mime = data["mime"].as_str().ok_or_else(invalid)?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data["base64"].as_str().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                self.http.post(url).header("content-type", mime).body(bytes)
            }
            "POST" => self.http.post(url).json(&data),
            _ => return Err(invalid()),
        };
        let response = self.authed(request)?.send().await?;
        if response.status().as_u16() == 204 {
            return Ok(serde_json::Value::Null);
        }
        parse_json(response).await
    }

    pub async fn admin_bridge(
        &self,
        action: &str,
        data: serde_json::Value,
    ) -> Result<serde_json::Value, EngineError> {
        let settings = self.url("/api/admin/bridge/settings");
        let nodes = self.url("/api/admin/bridge/nodes");
        let request = match action {
            "network" => self.http.get(self.url("/api/admin/node/network")),
            "settings" => self.http.get(settings),
            "update" => self.http.patch(settings).json(&data),
            "nodes" => self.http.get(nodes),
            "add" => self.http.post(nodes).json(&data),
            "remove" => self.http.delete(nodes).json(&data),
            _ => {
                return Err(EngineError::Other(
                    crate::i18n::text("Неизвестная команда моста", "Unknown bridge command").into(),
                ))
            }
        };
        let response = self.authed(request)?.send().await?;
        if response.status().as_u16() == 204 {
            return Ok(serde_json::Value::Null);
        }
        parse_json(response).await
    }

    pub async fn admin_node_settings(&self) -> Result<NodeSettings, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/admin/node/settings")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// `PATCH /api/admin/node/settings` — takes effect without a restart.
    pub async fn admin_set_node_settings(
        &self,
        directory_public: bool,
    ) -> Result<NodeSettings, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/admin/node/settings")))?
            .json(&UpdateNodeSettingsRequest {
                directory_public: Some(directory_public),
                ..Default::default()
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// `PATCH /api/admin/node/settings` — media retention policy (stage 2D).
    pub async fn admin_set_media_retention(
        &self,
        mode: &str,
        max_disk_gb: Option<u64>,
        ttl_days: Option<i64>,
    ) -> Result<NodeSettings, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/admin/node/settings")))?
            .json(&UpdateNodeSettingsRequest {
                media_retention_mode: Some(mode.to_string()),
                media_max_disk_gb: max_disk_gb,
                media_ttl_days: ttl_days,
                ..Default::default()
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// `GET /api/admin/storage/stats` — bytes used, quota and blob counts.
    pub async fn admin_storage_stats(&self) -> Result<ServerStorageStats, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/admin/storage/stats")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// `POST /api/admin/storage/prune` — run the retention sweep immediately.
    pub async fn admin_storage_prune(&self) -> Result<StoragePruneResult, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/admin/storage/prune")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Accept an incoming federated message request: unlocks media and calls.
    pub async fn accept_chat_request(&self, chat_id: &str) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/accept"))),
            )?
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не сохранился", "Chat was not saved").into())
        })
    }

    /// Declining drops the request locally; `block_user` also blocks the sender.
    pub async fn decline_chat_request(
        &self,
        chat_id: &str,
        block_user: bool,
    ) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/decline"))),
            )?
            .json(&DeclineRequest { block_user })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        self.db().hide_chat(chat_id).ok();
        self.emit_chats();
        Ok(())
    }

    /// Resolve `name` or `name@node` on the home node. A remote handle returns
    /// the shadow user and its device keys, so the caller can immediately open
    /// a chat and encrypt to it; a local one is just a lookup.
    pub async fn resolve_federated_user(
        &self,
        handle: &str,
    ) -> Result<FederatedUserInfo, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/federation/users/resolve")))?
            .json(&ResolveUserRequest {
                handle: handle.to_string(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Create a group chat. The creator becomes the admin immediately; every
    /// id in `invitee_ids` gets a pending invite and joins only after accepting.
    pub async fn create_group_chat(
        &self,
        title: &str,
        description: Option<&str>,
        invitee_ids: &[String],
    ) -> Result<ChatView, EngineError> {
        self.create_group_chat_with_flags(title, description, invitee_ids, false, false)
            .await
    }

    /// Same as `create_group_chat`, but may create a news channel and decide
    /// whether members can comment under feed posts.
    pub async fn create_group_chat_with_flags(
        &self,
        title: &str,
        description: Option<&str>,
        invitee_ids: &[String],
        is_channel: bool,
        comments_enabled: bool,
    ) -> Result<ChatView, EngineError> {
        self.create_group_chat_with_handles(
            title,
            description,
            invitee_ids,
            &[],
            is_channel,
            comments_enabled,
        )
        .await
    }

    /// Create a group that may also contain members of other nodes. Each entry
    /// of `remote_handles` is a `username@node` address; the home node resolves
    /// the peer's device keys and the group becomes federated (Owner-Node model)
    /// without the client ever talking to the foreign node.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_group_chat_with_handles(
        &self,
        title: &str,
        description: Option<&str>,
        invitee_ids: &[String],
        remote_handles: &[String],
        is_channel: bool,
        comments_enabled: bool,
    ) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/chats/group")))?
            .json(&CreateGroupChatRequest {
                title: title.to_string(),
                description: description.map(|d| d.to_string()),
                invitee_ids: invitee_ids.to_vec(),
                members: Vec::new(),
                member_usernames: remote_handles.to_vec(),
                is_channel,
                comments_enabled: comments_enabled && is_channel,
            })
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("группа не сохранилась", "Group was not saved").into(),
            )
        })
    }

    /// Toggle the news-channel flags of a regular group. Only the owner/admin
    /// may call this; the official channel is server-managed.
    pub async fn update_channel_settings(
        &self,
        chat_id: &str,
        is_channel: Option<bool>,
        comments_enabled: Option<bool>,
    ) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(
                self.http
                    .patch(self.url(&format!("/api/chats/{chat_id}/channel"))),
            )?
            .json(&UpdateChannelSettingsRequest {
                is_channel,
                comments_enabled,
            })
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("канал не сохранился", "Channel was not saved").into(),
            )
        })
    }

    /// Passive federation status of a group. A local group answers with
    /// `federated: false`; a federated one names the owner node and reports
    /// whether the last delivery to it succeeded. It never pings the owner, so
    /// a silent peer does not block the UI.
    pub async fn chat_federation_status(
        &self,
        chat_id: &str,
    ) -> Result<GroupFederationStatus, EngineError> {
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/federation-status"))),
            )?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Registered users matching `query` (username or display name).
    pub async fn search_users(
        &self,
        query: &str,
        limit: Option<i64>,
    ) -> Result<Vec<UserSearchResult>, EngineError> {
        let limit = limit.unwrap_or(20).clamp(1, 50).to_string();
        let resp = self
            .authed(self.http.get(self.url("/api/users/search")))?
            .query(&[("q", query), ("limit", limit.as_str())])
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Recent contacts for the empty search field: peers of direct chats and
    /// members of shared groups, freshest chat first.
    pub async fn recent_contacts(
        &self,
        limit: Option<usize>,
    ) -> Result<Vec<UserSearchResult>, EngineError> {
        let me = self.require_me()?;
        let limit = limit.unwrap_or(20).clamp(1, 50);
        let mut out: Vec<UserSearchResult> = Vec::new();
        for chat in self.db().list_chats()? {
            if out.len() >= limit {
                break;
            }
            if !matches!(chat.kind.as_str(), "direct" | "group") {
                continue;
            }
            let resp = self
                .authed(
                    self.http
                        .get(self.url(&format!("/api/chats/{}/members", chat.id))),
                )?
                .send()
                .await?;
            if !resp.status().is_success() {
                continue;
            }
            let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
            for key in keys {
                if key.user_id == me.id || out.iter().any(|c| c.user_id == key.user_id) {
                    continue;
                }
                out.push(UserSearchResult {
                    user_id: key.user_id,
                    username: key.username,
                    display_name: key.display_name,
                    avatar_id: key.avatar_id,
                    avatar_hash: key.avatar_hash,
                    node_id: None,
                    node_name: None,
                    perk_tier: key.perk_tier,
                    perk_expires_at: key.perk_expires_at,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Incoming pending group invitations of the local user.
    pub async fn group_invites(&self) -> Result<Vec<GroupInviteDto>, EngineError> {
        let resp = self
            .authed(self.http.get(self.url("/api/group-invites")))?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Accept an invitation and return the freshly joined chat.
    pub async fn accept_group_invite(&self, invite_id: &str) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/group-invites/{invite_id}/accept"))),
            )?
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("группа не сохранилась", "Group was not saved").into(),
            )
        })
    }

    /// Decline an invitation; returns the remaining incoming invites.
    pub async fn decline_group_invite(
        &self,
        invite_id: &str,
    ) -> Result<Vec<GroupInviteDto>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/group-invites/{invite_id}/decline"))),
            )?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Pending invitations of one group (admins only).
    pub async fn group_chat_invites(
        &self,
        chat_id: &str,
    ) -> Result<Vec<GroupInviteInfo>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/invites"))),
            )?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Invite registered users into an existing group (admins only).
    pub async fn invite_to_group(
        &self,
        chat_id: &str,
        user_ids: &[String],
    ) -> Result<Vec<GroupInviteInfo>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/invites"))),
            )?
            .json(&CreateInvitesRequest {
                user_ids: user_ids.to_vec(),
            })
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Revoke a pending invitation (admins only).
    pub async fn cancel_group_invite(
        &self,
        chat_id: &str,
        invite_id: &str,
    ) -> Result<Vec<GroupInviteInfo>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/chats/{chat_id}/invites/{invite_id}"))),
            )?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Personal “Saved messages” chat. The server keeps exactly one per user.
    pub async fn create_saved_chat(&self) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/chats/saved")))?
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(&chat.id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не сохранился", "Chat was not saved").into())
        })
    }

    /// Mark a chat as read and remember it as the visible one.
    pub fn open_chat(&self, chat_id: &str) -> Result<Vec<MessageView>, EngineError> {
        self.enter_chat(chat_id)?;
        self.messages(chat_id, 500)
    }

    /// The cheap, ordering-sensitive half of `open_chat`: remember the visible
    /// chat and clear its unread badge. Kept separate so the UI can call it on
    /// the IPC thread and read the feed itself on the blocking pool — the
    /// "which chat is visible" state must never be set out of order.
    pub fn enter_chat(&self, chat_id: &str) -> Result<(), EngineError> {
        *self.active_chat.write().unwrap_or_else(|p| p.into_inner()) = Some(chat_id.to_string());
        self.db().mark_read(chat_id)?;
        self.mark_chat_read(chat_id);
        self.emit_chats();
        Ok(())
    }

    /// Open a new “chat switch” generation. Every newer switch invalidates the
    /// background relay work of an older one, so the network reply for chat A
    /// can never overwrite the feed the user is looking at in chat B.
    pub fn begin_chat_switch(&self) -> u64 {
        self.switch_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Whether `generation` is still the newest switch.
    pub fn is_current_chat_switch(&self, generation: u64) -> bool {
        self.switch_gen.load(Ordering::SeqCst) == generation
    }

    /// Report the local read position to the relay (no-op when receipts are off).
    pub fn mark_chat_read(&self, chat_id: &str) {
        if self.db().ensure_legacy(chat_id).is_err() {
            return;
        }
        let enabled = self
            .current_user()
            .map(|u| u.read_receipts_enabled)
            .unwrap_or(false);
        if !enabled {
            return;
        }
        let seq = self.db().last_seq(chat_id).unwrap_or(0);
        if seq > 0 {
            let _ = self.send_client_event(ClientEvent::MarkChatRead {
                chat_id: chat_id.to_string(),
                last_read_seq: seq,
            });
        }
    }

    /// Stop suppressing unread counters (mobile back to the chat list).
    pub fn leave_chat(&self) {
        *self.active_chat.write().unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn messages(&self, chat_id: &str, limit: i64) -> Result<Vec<MessageView>, EngineError> {
        let me = self.require_me()?;
        let mut msgs = self.db().messages(chat_id, limit)?;
        for m in &mut msgs {
            m.is_mine = m.sender_id == me.id;
        }
        Ok(msgs)
    }

    /// The compact tail returned when a chat is opened (newest
    /// [`CHAT_INITIAL_WINDOW`] rows, oldest first). Opening a chat must never
    /// decrypt the entire local history — the rest is loaded on demand.
    pub fn chat_window(&self, chat_id: &str) -> Result<Vec<MessageView>, EngineError> {
        self.messages(chat_id, CHAT_INITIAL_WINDOW)
    }

    /// One page of history older than `before_message_id`, read from the local
    /// database only. The relay already delivered it during catch-up; a scroll
    /// to the top of the feed must not wait for the network.
    pub fn older_messages(
        &self,
        chat_id: &str,
        before_message_id: &str,
        limit: i64,
    ) -> Result<Vec<MessageView>, EngineError> {
        let me = self.require_me()?;
        let mut msgs = self
            .db()
            .older_messages(chat_id, before_message_id, limit)?;
        for m in &mut msgs {
            m.is_mine = m.sender_id == me.id;
        }
        Ok(msgs)
    }

    /// Where one message lives (chat + channel thread root). `None` when the
    /// row is gone (deleted for everyone, expired, never delivered), so the UI
    /// can report “сообщение не найдено” instead of jumping into the void.
    pub fn message_location(
        &self,
        message_id: &str,
    ) -> Result<Option<crate::db::MessageLocation>, EngineError> {
        Ok(self.db().message_location(message_id)?)
    }

    /// Open a chat **at** one message: the regular newest-500 feed is replaced
    /// by a window centred on the target (`before` older rows, `after` newer
    /// ones). Used by search hits, pinned/replied messages and the chat-info
    /// media tabs, where the target may be far older than the live window.
    /// A target outside the feed (a channel comment) falls back to the newest
    /// window — the caller routes those to the comment thread instead.
    pub fn open_chat_at(
        &self,
        chat_id: &str,
        message_id: &str,
    ) -> Result<Vec<MessageView>, EngineError> {
        self.enter_chat(chat_id)?;
        self.messages_at(chat_id, message_id)
    }

    /// The read half of [`Self::open_chat_at`], without touching the visible
    /// chat state, so a command can keep the ordering-sensitive bookkeeping on
    /// the IPC thread and run the SQLite work on the blocking pool.
    pub fn messages_at(
        &self,
        chat_id: &str,
        message_id: &str,
    ) -> Result<Vec<MessageView>, EngineError> {
        let me = self.require_me()?;
        let located = self.db().message_location(message_id)?;
        let mut msgs = match located {
            Some(location) if location.chat_id == chat_id && location.thread_root_id.is_none() => {
                let window = self.db().messages_around(chat_id, message_id, 500, 250)?;
                if window.is_empty() {
                    self.db().messages(chat_id, 500)?
                } else {
                    window
                }
            }
            _ => self.db().messages(chat_id, 500)?,
        };
        for m in &mut msgs {
            m.is_mine = m.sender_id == me.id;
        }
        Ok(msgs)
    }

    // -- calls ------------------------------------------------------------

    /// The room this user is ringing in or joined to (survives a UI reload).
    pub fn active_call(&self) -> Option<CallDto> {
        self.current_call
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Ask the relay to open a room. In a group chat only `invitee_ids` are
    /// invited — the rest of the group never sees the call.
    pub fn start_call(
        &self,
        chat_id: &str,
        kind: CallKind,
        invitee_ids: &[String],
    ) -> Result<(), EngineError> {
        if invitee_ids.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "выберите хотя бы одного участника",
                    "Select at least one participant",
                )
                .into(),
            ));
        }
        // A running mic test holds the microphone in exclusive mode on some
        // Windows drivers, so it has to go before the call opens the device.
        self.audio.stop_mic_test();
        self.send_client_event(ClientEvent::StartCall {
            chat_id: chat_id.to_string(),
            kind,
            invitee_ids: invitee_ids.to_vec(),
        })
    }

    /// Accept an invite. Refuses a second call while already joined to one.
    pub fn accept_call(&self, call_id: &str) -> Result<(), EngineError> {
        let me = self.require_me()?;
        let busy = self
            .current_call
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|call| {
                call.call_id != call_id
                    && call.state_of(&me.id) == Some(messeger_shared::CallParticipantState::Joined)
            })
            .unwrap_or(false);
        if busy {
            let _ = self.send_client_event(ClientEvent::DeclineCall {
                call_id: call_id.to_string(),
            });
            return Err(EngineError::Other(
                crate::i18n::text(
                    "вы уже участвуете в другом звонке",
                    "You are already in another call",
                )
                .into(),
            ));
        }
        self.audio.stop_mic_test();
        self.send_client_event(ClientEvent::AcceptCall {
            call_id: call_id.to_string(),
        })
    }

    pub fn decline_call(&self, call_id: &str) -> Result<(), EngineError> {
        let result = self.send_client_event(ClientEvent::DeclineCall {
            call_id: call_id.to_string(),
        });
        self.forget_call(call_id);
        result
    }

    pub fn leave_call(&self, call_id: &str) -> Result<(), EngineError> {
        let result = self.send_client_event(ClientEvent::LeaveCall {
            call_id: call_id.to_string(),
        });
        self.forget_call(call_id);
        result
    }

    /// Group admin only: close the room for every participant.
    pub fn end_call(&self, call_id: &str) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::EndCall {
            call_id: call_id.to_string(),
        })
    }

    /// Report own mic/camera/screen flags to the relay room.
    pub fn set_call_media_state(
        &self,
        call_id: &str,
        muted: bool,
        camera_on: bool,
        screen_sharing: bool,
    ) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::SetCallMediaState {
            call_id: call_id.to_string(),
            muted,
            camera_on,
            screen_sharing,
        })
    }

    pub fn send_call_signal(
        &self,
        call_id: &str,
        to_user_id: &str,
        signal: CallSignal,
    ) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::CallSignal {
            call_id: call_id.to_string(),
            to_user_id: to_user_id.to_string(),
            signal,
        })
    }

    // -- group calls (SFU) ------------------------------------------------

    /// Current SFU room of a group chat (`GET /api/chats/:id/call`). Lets the UI
    /// discover a running call without waiting for a WS frame.
    pub async fn group_call_info(&self, chat_id: &str) -> Result<GroupCallInfo, EngineError> {
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/call"))),
            )?
            .send()
            .await?;
        parse_json(resp).await
    }

    /// Join the SFU room of a group chat; the SFU answers with an offer.
    pub fn group_call_join(&self, chat_id: &str) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::GroupCallJoin {
            chat_id: chat_id.to_string(),
        })
    }

    /// Join a protected group call only after the WebView has completed its
    /// frame-encryption challenge. The challenge is ephemeral and not logged.
    pub fn group_call_secure_join(
        &self,
        chat_id: &str,
        challenge: &str,
    ) -> Result<(), EngineError> {
        if challenge.is_empty() || challenge.len() > 128 {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "Некорректный ключ проверки звонка",
                    "Invalid call challenge",
                )
                .into(),
            ));
        }
        self.send_client_event(ClientEvent::GroupCallSecureJoin {
            chat_id: chat_id.to_string(),
            challenge: challenge.to_string(),
        })
    }

    pub fn group_call_sdp(&self, chat_id: &str, sdp: &str, kind: &str) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::GroupCallSdp {
            chat_id: chat_id.to_string(),
            sdp: sdp.to_string(),
            kind: kind.to_string(),
        })
    }

    pub fn group_call_ice(&self, chat_id: &str, candidate: &str) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::GroupCallIce {
            chat_id: chat_id.to_string(),
            candidate: candidate.to_string(),
        })
    }

    /// Report own mic/camera/screen flags (and optional mic level) to the SFU.
    pub fn group_call_state(
        &self,
        chat_id: &str,
        muted: Option<bool>,
        camera_on: Option<bool>,
        screen_sharing: Option<bool>,
        audio_level: Option<f32>,
    ) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::GroupCallState {
            chat_id: chat_id.to_string(),
            muted,
            camera_on,
            screen_sharing,
            audio_level,
        })
    }

    pub fn group_call_leave(&self, chat_id: &str) -> Result<(), EngineError> {
        self.send_client_event(ClientEvent::GroupCallLeave {
            chat_id: chat_id.to_string(),
        })
    }

    fn forget_call(&self, call_id: &str) {
        let mut guard = self.current_call.write().unwrap_or_else(|p| p.into_inner());
        if guard
            .as_ref()
            .map(|c| c.call_id == call_id)
            .unwrap_or(false)
        {
            *guard = None;
        }
    }

    fn send_client_event(&self, event: ClientEvent) -> Result<(), EngineError> {
        if self.lan_active.load(Ordering::SeqCst) {
            return Err(EngineError::Other(
                crate::i18n::text("Нужен основной узел", "A primary node is required").into(),
            ));
        }
        let guard = self.ws_tx.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => tx.send(event).map_err(|_| {
                EngineError::Other(
                    crate::i18n::text(
                        "нет соединения с relay — звонок недоступен",
                        "No relay connection; call is unavailable",
                    )
                    .into(),
                )
            }),
            None => Err(EngineError::Other(
                crate::i18n::text(
                    "нет соединения с relay — звонок недоступен",
                    "No relay connection; call is unavailable",
                )
                .into(),
            )),
        }
    }

    pub fn message(&self, id: &str) -> Result<Option<MessageView>, EngineError> {
        let me = self.current_user();
        let mut view = self.db().message(id)?;
        if let Some(v) = &mut view {
            v.is_mine = me.as_ref().map(|u| u.id == v.sender_id).unwrap_or(false);
        }
        Ok(view)
    }

    // -- messaging actions ------------------------------------------------

    /// Edit a message. Encrypted chats re-encrypt the new text for the current
    /// member list and publish a fresh envelope (the relay keeps `body = NULL`).
    /// The official channel is plaintext, so an admin edits any post by sending
    /// the new body directly.
    pub async fn edit_message(
        &self,
        message_id: &str,
        body: &str,
    ) -> Result<MessageView, EngineError> {
        let me = self.require_me()?;
        let body = body.trim();
        if body.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text("пустое сообщение", "Message is empty").into(),
            ));
        }
        let existing = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        self.db().ensure_legacy(&existing.chat_id)?;
        let chat = self.db().chat(&existing.chat_id)?;
        let is_official = chat.as_ref().is_some_and(|c| c.is_channel && c.is_official);
        let is_admin = chat.as_ref().map(|c| c.role.is_admin()).unwrap_or(false);
        if is_official {
            if !is_admin {
                return Err(EngineError::Other(
                    crate::i18n::text(
                        "редактировать посты канала может только администратор",
                        "Only an administrator can edit channel posts",
                    )
                    .into(),
                ));
            }
        } else if existing.sender_id != me.id {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "редактировать можно только свои сообщения",
                    "You can only edit your own messages",
                )
                .into(),
            ));
        }
        if existing.kind != "text" {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "это сообщение нельзя редактировать",
                    "This message cannot be edited",
                )
                .into(),
            ));
        }
        let resp = if is_official {
            self.authed(
                self.http
                    .patch(self.url(&format!("/api/messages/{message_id}"))),
            )?
            .json(&EditMessageRequest {
                envelope: None,
                body: Some(body.to_string()),
            })
            .send()
            .await?
        } else {
            let recipients = self.recipients_for(&existing.chat_id, &me.id).await?;
            let payload = MessagePayload::text(body);
            let envelope = encrypt_message(&payload, &existing.chat_id, &recipients)?;
            self.authed(
                self.http
                    .patch(self.url(&format!("/api/messages/{message_id}"))),
            )?
            .json(&EditMessageRequest {
                envelope: Some(envelope),
                body: None,
            })
            .send()
            .await?
        };
        let dto: MessageDto = parse_json(resp).await?;
        let envelope_json = dto.e2e.as_ref().and_then(|e| serde_json::to_string(e).ok());
        let edited_at = dto.edited_at.unwrap_or_else(now_ms);
        self.db()
            .apply_edit(message_id, body, envelope_json.as_deref(), edited_at)?;
        self.emit_message(message_id);
        self.emit_chats();
        self.message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })
    }

    /// Delete a message. `for_everyone` asks the relay first (author or group
    /// admin only); either way the local row and cached media are purged.
    pub async fn delete_message(
        &self,
        message_id: &str,
        for_everyone: bool,
    ) -> Result<(), EngineError> {
        let me = self.require_me()?;
        let existing = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        if for_everyone {
            self.db().ensure_legacy(&existing.chat_id)?;
            let resp = self
                .authed(
                    self.http
                        .delete(self.url(&format!("/api/messages/{message_id}"))),
                )?
                .send()
                .await?;
            let status = resp.status();
            if !status.is_success() {
                return Err(response_error(resp).await);
            }
        }
        self.cache().remove_for_message(message_id)?;
        // A group admin may wipe someone else's unread message: the badge must
        // drop here, because the echoed tombstone finds no local row to count.
        if existing.sender_id != me.id && existing.thread_root_id.is_none() {
            let _ = self.db().decrement_unread(&existing.chat_id);
        }
        if for_everyone {
            self.db().delete_message_local(message_id)?;
        } else {
            self.db().delete_for_me(message_id)?;
        }
        self.db().recompute_chat_tail(&existing.chat_id)?;
        self.emit(EngineEvent::MessageDeleted {
            chat_id: existing.chat_id,
            message_id: message_id.to_string(),
        });
        self.emit_chats();
        self.emit_storage();
        Ok(())
    }

    /// Toggle one emoji reaction and return the new aggregate.
    pub async fn toggle_reaction(
        &self,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<ReactionDto>, EngineError> {
        if let Some(message) = self.db().message(message_id)? {
            self.db().ensure_legacy(&message.chat_id)?;
        }
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/messages/{message_id}/reactions"))),
            )?
            .json(&SendReactionRequest {
                emoji: emoji.to_string(),
            })
            .send()
            .await?;
        let reactions: Vec<ReactionDto> = parse_json(resp).await?;
        self.db().set_reactions(message_id, &reactions)?;
        self.emit_message(message_id);
        Ok(reactions)
    }

    // -- group management -------------------------------------------------

    pub async fn rename_chat(&self, chat_id: &str, title: &str) -> Result<ChatView, EngineError> {
        self.update_chat(chat_id, Some(title), None).await
    }

    /// Update editable chat metadata. Absent fields stay untouched; an empty
    /// description clears it. In groups the server requires an admin.
    pub async fn update_chat(
        &self,
        chat_id: &str,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<ChatView, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url(&format!("/api/chats/{chat_id}"))))?
            .json(&UpdateChatRequest {
                title: title.map(|s| s.to_string()),
                description: description.map(|s| s.to_string()),
            })
            .send()
            .await?;
        let chat: ChatDto = parse_json(resp).await?;
        self.db().upsert_chat(&chat)?;
        self.emit_chats();
        self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })
    }

    pub async fn update_chat_description(
        &self,
        chat_id: &str,
        description: &str,
    ) -> Result<ChatView, EngineError> {
        self.update_chat(chat_id, None, Some(description)).await
    }

    /// Activate a signed cosmetic token, or reset with an empty string.
    pub async fn set_perk(&self, token: &str) -> Result<UserDto, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/users/me/perk")))?
            .json(&serde_json::json!({"token":token}))
            .send()
            .await?;
        if matches!(resp.status().as_u16(), 404 | 405) {
            return Err(EngineError::Other(format!(
                "HTTP {}",
                resp.status().as_u16()
            )));
        }
        let user: UserDto = parse_json(resp).await?;
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = Some(user.clone());
        Ok(user)
    }

    /// Update the owner's display name and/or bio; returns the fresh profile.
    pub async fn set_profile(
        &self,
        display_name: Option<&str>,
        bio: Option<&str>,
    ) -> Result<UserDto, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/users/me/profile")))?
            .json(&UpdateProfileRequest {
                display_name: display_name.map(|s| s.to_string()),
                bio: bio.map(|s| s.to_string()),
                read_receipts_enabled: None,
                discoverable: None,
                dm_privacy: None,
            })
            .send()
            .await?;
        let user: UserDto = parse_json(resp).await?;
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = Some(user.clone());
        Ok(user)
    }

    /// Privacy toggle: stop/start sharing read receipts. Takes effect on the
    /// next `MarkChatRead`; already shared positions are not erased.
    pub async fn set_read_receipts(&self, enabled: bool) -> Result<UserDto, EngineError> {
        let resp = self
            .authed(self.http.patch(self.url("/api/users/me/profile")))?
            .json(&UpdateProfileRequest {
                display_name: None,
                bio: None,
                read_receipts_enabled: Some(enabled),
                discoverable: None,
                dm_privacy: None,
            })
            .send()
            .await?;
        let user: UserDto = parse_json(resp).await?;
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = Some(user.clone());
        Ok(user)
    }

    /// `POST /api/account/accept-legal` — record the accepted document version.
    /// The server compares it with the current `legal_version`, so a stale UI
    /// gets `409 legal_version_mismatch` instead of silently accepting an
    /// outdated text.
    pub async fn accept_legal(
        &self,
        version: u32,
        checks: messeger_shared::LegalChecks,
    ) -> Result<UserDto, EngineError> {
        let resp = self
            .authed(self.http.post(self.url("/api/account/accept-legal")))?
            .json(&messeger_shared::AcceptLegalRequest { version, checks })
            .send()
            .await?;
        let user: UserDto = parse_json(resp).await?;
        *self.me.write().unwrap_or_else(|p| p.into_inner()) = Some(user.clone());
        Ok(user)
    }

    // -- local PIN lock ----------------------------------------------------

    pub fn pin_enabled(&self) -> Result<bool, EngineError> {
        Ok(self.db().get_setting("pin_hash")?.is_some())
    }

    pub fn set_pin(&self, pin: &str) -> Result<(), EngineError> {
        let (salt, mut hash) = crate::crypto::hash_pin(pin)?;
        let stored = self
            .db()
            .set_setting("pin_salt", &salt)
            .and_then(|_| self.db().set_setting("pin_hash", &hash));
        hash.zeroize();
        stored?;
        Ok(())
    }

    pub fn verify_pin(&self, pin: &str) -> Result<bool, EngineError> {
        let Some(mut hash) = self.db().get_setting("pin_hash")? else {
            return Ok(true);
        };
        let salt = self.db().get_setting("pin_salt")?.unwrap_or_default();
        let verified = crate::crypto::verify_pin(pin, &salt, &hash);
        hash.zeroize();
        Ok(verified)
    }

    /// Remove the PIN lock only after the current code is confirmed.
    pub fn clear_pin(&self, pin: &str) -> Result<bool, EngineError> {
        if !self.verify_pin(pin)? {
            return Ok(false);
        }
        self.db().delete_setting("pin_hash")?;
        self.db().delete_setting("pin_salt")?;
        Ok(true)
    }

    // -- blacklist ---------------------------------------------------------

    pub async fn refresh_blocked_users(&self) -> Result<Vec<BlockedUserDto>, EngineError> {
        let db = self.db();
        let resp = self
            .authed(self.http.get(self.url("/api/users/blocked")))?
            .send()
            .await?;
        let users: Vec<BlockedUserDto> = parse_json(resp).await?;
        db.set_blocked_users(&users)?;
        Ok(users)
    }

    pub async fn block_user(&self, user_id: &str) -> Result<Vec<BlockedUserDto>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/users/{user_id}/block"))),
            )?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        self.refresh_blocked_users().await
    }

    pub async fn unblock_user(&self, user_id: &str) -> Result<Vec<BlockedUserDto>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/users/{user_id}/block"))),
            )?
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        self.refresh_blocked_users().await
    }

    // -- device-to-device history sync --------------------------------------

    /// Encrypt the local history and park it on the relay for 15 minutes so a
    /// second device of the same account can pull it once.
    pub async fn export_sync_bundle(&self, passphrase: &str) -> Result<(), EngineError> {
        let (db, request) = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            (
                self.db(),
                self.authed(self.http.post(self.url("/api/sync/history-bundle")))?,
            )
        };
        let payload = SyncBundleFile {
            version: 1,
            exported_at: now_ms(),
            chats: db.list_chats()?,
            messages: db.all_messages(10_000)?,
        };
        let json = serde_json::to_string(&payload).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("пакет синхронизации", "Sync bundle")
            ))
        })?;
        let bundle = crate::crypto::export_sync_bundle(passphrase, &json)?;
        let resp = request
            .json(&SyncBundleRequest {
                bundle,
                target_device_id: None,
            })
            .send()
            .await?;
        let _: serde_json::Value = parse_json(resp).await?;
        Ok(())
    }

    /// Download the newest bundle from another device and merge it locally.
    /// Returns the number of messages merged.
    pub async fn import_sync_bundle(&self, passphrase: &str) -> Result<usize, EngineError> {
        let (db, request) = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            (
                self.db(),
                self.authed(self.http.get(self.url("/api/sync/history-bundle")))?,
            )
        };
        let resp = request.send().await?;
        let bundle: Option<SyncBundleDto> = parse_json(resp).await?;
        let Some(bundle) = bundle else {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "нет доступного пакета синхронизации (он живёт 15 минут)",
                    "No sync bundle is available (bundles expire after 15 minutes)",
                )
                .into(),
            ));
        };
        let json = crate::crypto::import_sync_bundle(&bundle.bundle, passphrase)?;
        let payload: SyncBundleFile = serde_json::from_str(&json).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("пакет синхронизации", "Sync bundle")
            ))
        })?;
        for chat in &payload.chats {
            db.insert_synced_chat(chat)?;
        }
        let mut imported = 0usize;
        for message in &payload.messages {
            if db.insert_synced_message(message).is_ok() {
                imported += 1;
            }
        }
        self.emit_chats();
        Ok(imported)
    }

    /// Local disappearing-message TTL for one chat.
    pub fn set_disappear_ttl(&self, chat_id: &str, ttl_secs: i64) -> Result<ChatView, EngineError> {
        self.db().set_disappear_ttl(chat_id, ttl_secs)?;
        let chat = self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })?;
        self.emit_chats();
        Ok(chat)
    }

    // -- self-hosted updates ------------------------------------------------

    /// Latest build published for this platform (`None` when the channel is
    /// empty or the server is old and has no releases route).
    pub async fn check_update(&self, platform: &str) -> Result<Option<ReleaseInfo>, EngineError> {
        let resp = self
            .http
            .get(self.url("/api/releases/latest"))
            .query(&[("platform", platform)])
            .send()
            .await?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        let release: Option<ReleaseInfo> = parse_json(resp).await?;
        Ok(release)
    }

    /// Download an installer into `<profile>/updates` and verify its sha256.
    ///
    /// The body is streamed straight to a `.part` file (never buffered whole) so
    /// a 200 MB installer does not balloon the client heap. Progress is
    /// broadcast as [`EngineEvent::UpdateProgress`].
    pub async fn download_update(&self, release: &ReleaseInfo) -> Result<PathBuf, EngineError> {
        let expected_sha256 = update_checksum(&release.sha256)?;
        let filename = release.filename.trim();
        if !Self::safe_update_filename(filename) {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "недопустимое имя файла обновления",
                    "Invalid update filename",
                )
                .into(),
            ));
        }
        let mut resp = self
            .http
            .get(self.url(&format!("/api/releases/download/{filename}")))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(EngineError::Other(crate::i18n::format_text(
                "загрузка обновления: HTTP {}",
                "Update download: HTTP {}",
                &[&resp.status().to_string()],
            )));
        }
        let dir = self.cfg.profile_dir.join("updates");
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(filename);
        let tmp = dir.join(format!("{filename}.part"));
        let total = release.size;
        let mut file = tokio::fs::File::create(&tmp).await?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let _ = self
            .events
            .send(EngineEvent::UpdateProgress { downloaded, total });
        while let Some(chunk) = resp.chunk().await? {
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            let _ = self.events.send(EngineEvent::UpdateProgress {
                downloaded,
                total: if total > 0 { total } else { downloaded },
            });
        }
        file.flush().await?;
        drop(file);
        let digest = hex::encode(hasher.finalize());
        if !digest.eq_ignore_ascii_case(expected_sha256) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(EngineError::Other(
                crate::i18n::text(
                    "контрольная сумма обновления не совпадает",
                    "Update checksum does not match",
                )
                .into(),
            ));
        }
        tokio::fs::rename(&tmp, &path).await?;
        let _ = self.events.send(EngineEvent::UpdateProgress {
            downloaded,
            total: if total > 0 { total } else { downloaded },
        });
        Ok(path)
    }

    /// Download an installer from an **absolute** URL published in the
    /// independent release manifest (`latest.json`), verifying its SHA-256.
    ///
    /// Only `https://` is accepted in release builds; plain `http://` is
    /// limited to a loopback dev host so a local test feed keeps working. The
    /// file name is sanitised because the manifest is not a trusted path source.
    pub async fn download_update_from(
        &self,
        url: &str,
        filename: &str,
        sha256: &str,
    ) -> Result<PathBuf, EngineError> {
        let expected_sha256 = update_checksum(sha256)?;
        let name = filename.trim();
        if !Self::safe_update_filename(name) {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "недопустимое имя файла обновления",
                    "Invalid update filename",
                )
                .into(),
            ));
        }
        let parsed = reqwest::Url::parse(url.trim()).map_err(|_| {
            EngineError::Other(
                crate::i18n::text("недопустимый адрес обновления", "Invalid update URL").into(),
            )
        })?;
        let loopback = matches!(
            parsed.host_str(),
            Some("localhost") | Some("127.0.0.1") | Some("[::1]")
        );
        if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback)) {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "обновления загружаются только по HTTPS",
                    "Updates must be downloaded over HTTPS",
                )
                .into(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(EngineError::Other(
                crate::i18n::text("недопустимый адрес обновления", "Invalid update URL").into(),
            ));
        }
        // Release assets may redirect to a separate HTTPS download host.
        let mut resp = update_client(Duration::from_secs(180))?
            .get(parsed)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(EngineError::Other(crate::i18n::format_text(
                "загрузка обновления: HTTP {}",
                "Update download: HTTP {}",
                &[&resp.status().to_string()],
            )));
        }
        let dir = self.cfg.profile_dir.join("updates");
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(name);
        let tmp = dir.join(format!("{name}.part"));
        let mut file = tokio::fs::File::create(&tmp).await?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let _ = self.events.send(EngineEvent::UpdateProgress {
            downloaded,
            total: 0,
        });
        while let Some(chunk) = resp.chunk().await? {
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as u64;
            let _ = self.events.send(EngineEvent::UpdateProgress {
                downloaded,
                total: 0,
            });
        }
        file.flush().await?;
        drop(file);
        let digest = hex::encode(hasher.finalize());
        if !digest.eq_ignore_ascii_case(expected_sha256) {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(EngineError::Other(
                crate::i18n::text(
                    "контрольная сумма обновления не совпадает",
                    "Update checksum does not match",
                )
                .into(),
            ));
        }
        tokio::fs::rename(&tmp, &path).await?;
        Ok(path)
    }

    /// Fetch the independent release manifest (`latest.json`) without trusting
    /// it: **https only** (plain `http` solely for a loopback dev feed), no
    /// credentials, HTTPS-only redirects and a 512 KiB cap. The returned
    /// text is parsed by `updateFeed.ts`, which also compares versions.
    pub async fn fetch_update_manifest(&self, url: &str) -> Result<String, EngineError> {
        let parsed = reqwest::Url::parse(url.trim()).map_err(|_| {
            EngineError::Other(
                crate::i18n::text(
                    "недопустимый адрес ленты обновлений",
                    "Invalid update feed URL",
                )
                .into(),
            )
        })?;
        let loopback = matches!(
            parsed.host_str(),
            Some("localhost") | Some("127.0.0.1") | Some("[::1]")
        );
        if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && loopback)) {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "лента обновлений должна быть HTTPS",
                    "Update feed must use HTTPS",
                )
                .into(),
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "недопустимый адрес ленты обновлений",
                    "Invalid update feed URL",
                )
                .into(),
            ));
        }
        let client = update_client(Duration::from_secs(15))?;
        // Resolve siblings before redirects: each GitHub asset has its own CDN URL.
        let sibling = |name| {
            parsed.join(name).map_err(|_| {
                EngineError::Other(
                    crate::i18n::text(
                        "недопустимый адрес ленты обновлений",
                        "Invalid update feed URL",
                    )
                    .into(),
                )
            })
        };
        let sums_url = sibling("SHA256SUMS.txt")?;
        let sig_url = sibling("SHA256SUMS.txt.sig")?;
        let (bytes, sums, signature) = tokio::try_join!(
            fetch_release_file(&client, parsed, 512 * 1024),
            fetch_release_file(&client, sums_url, 512 * 1024),
            fetch_release_file(&client, sig_url, 1024),
        )?;
        verify_update_manifest(
            &bytes,
            &sums,
            std::str::from_utf8(&signature).unwrap_or_default(),
            messeger_shared::SERVER_RELEASE_PUBKEY_B64,
        )?;
        let text = String::from_utf8(bytes).map_err(|_| {
            EngineError::Other(
                crate::i18n::text(
                    "манифест обновлений повреждён",
                    "Update manifest is corrupted",
                )
                .into(),
            )
        })?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
            EngineError::Other(
                crate::i18n::text(
                    "манифест обновлений повреждён",
                    "Update manifest is corrupted",
                )
                .into(),
            )
        })?;
        if !value.is_object() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "манифест обновлений повреждён",
                    "Update manifest is corrupted",
                )
                .into(),
            ));
        }
        Ok(text)
    }

    /// Save the installer only inside `<profile>/updates`; the manifest is fed by
    /// the server, so never trust it as a path component.
    fn safe_update_filename(name: &str) -> bool {
        let trimmed = name.trim();
        !trimmed.is_empty()
            && trimmed.len() <= 200
            && !trimmed.contains('/')
            && !trimmed.contains('\\')
            && !trimmed.contains("..")
            && !trimmed.starts_with('.')
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    }

    /// Media messages of one chat bucket, newest first.
    pub fn chat_media(
        &self,
        chat_id: &str,
        category: &str,
    ) -> Result<Vec<MessageView>, EngineError> {
        self.db()
            .list_chat_media(chat_id, category)
            .map_err(EngineError::from)
    }

    pub fn chat_media_counts(&self, chat_id: &str) -> Result<Vec<MediaCategoryCount>, EngineError> {
        self.db()
            .chat_media_counts(chat_id)
            .map_err(EngineError::from)
    }

    pub async fn add_member(
        &self,
        chat_id: &str,
        username: &str,
    ) -> Result<Vec<ChatMemberKey>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/members"))),
            )?
            .json(&AddMemberRequest {
                username: username.to_string(),
            })
            .send()
            .await?;
        let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
        Ok(keys)
    }

    pub async fn kick_member(
        &self,
        chat_id: &str,
        user_id: &str,
    ) -> Result<Vec<ChatMemberKey>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/chats/{chat_id}/members/{user_id}"))),
            )?
            .send()
            .await?;
        let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
        Ok(keys)
    }

    pub async fn set_member_role(
        &self,
        chat_id: &str,
        user_id: &str,
        role: ChatMemberRole,
    ) -> Result<Vec<ChatMemberKey>, EngineError> {
        let resp = self
            .authed(
                self.http
                    .patch(self.url(&format!("/api/chats/{chat_id}/members/{user_id}/role"))),
            )?
            .json(&SetRoleRequest { role })
            .send()
            .await?;
        let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
        Ok(keys)
    }

    /// Leave a group: relay first, then drop the chat and its cached media.
    pub async fn leave_group(&self, chat_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/leave"))),
            )?
            .send()
            .await?;
        parse_json::<serde_json::Value>(resp).await?;
        self.drop_chat_local(chat_id)?;
        Ok(())
    }

    /// Ephemeral typing indicator (never stored).
    pub fn send_typing(&self, chat_id: &str, is_typing: bool) -> Result<(), EngineError> {
        self.db().ensure_legacy(chat_id)?;
        self.send_client_event(ClientEvent::Typing {
            chat_id: chat_id.to_string(),
            is_typing,
        })
    }

    /// On-device plaintext search. `chat_id == None` spans every chat.
    pub fn search_messages(
        &self,
        chat_id: Option<&str>,
        query: &str,
        limit: i64,
    ) -> Result<Vec<SearchHit>, EngineError> {
        Ok(self.db().search_messages(chat_id, query, limit)?)
    }

    /// Decrypted cache bytes for export-to-device (Windows save dialog / Android).
    pub fn cached_media_bytes(
        &self,
        message_id: &str,
    ) -> Result<Option<(Vec<u8>, crate::db::MediaRow)>, EngineError> {
        Ok(self.cache().read_by_message(message_id)?)
    }

    /// A decrypted copy of this attachment, but only while the file still exists
    /// where it was saved. A moved/deleted file silently forgets the row, so the
    /// UI falls back to “Скачать” instead of showing a dead “Открыть” button.
    pub fn downloaded_file(&self, message_id: &str) -> Result<Option<DownloadedFile>, EngineError> {
        let Some(row) = self.db().downloaded_file(message_id)? else {
            return Ok(None);
        };
        if std::path::Path::new(&row.path).exists() {
            Ok(Some(row))
        } else {
            self.db().clear_downloaded_file(message_id)?;
            Ok(None)
        }
    }

    /// Stop an in-flight [`Self::download_file_to`]. The partial `.download`
    /// part stays on disk so pressing «Скачать» again resumes where it stopped.
    pub fn cancel_file_download(&self, message_id: &str) {
        let flag = self
            .download_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(message_id)
            .cloned();
        if let Some(flag) = flag {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Save one attachment into `dir` (desktop `Downloads/Связь`, Android app
    /// files) and stream its progress to the UI.
    ///
    /// This never goes through the WebView: the ciphertext is written to disk,
    /// decrypted frame by frame and only the final path is handed back. A file
    /// already present in `media_cache` (own outgoing message or auto-download)
    /// is copied locally, and a previously saved file is reused untouched — so
    /// “Открыть” can never trigger a second network transfer.
    pub async fn download_file_to(
        &self,
        message_id: &str,
        dir: &std::path::Path,
    ) -> Result<DownloadedFile, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let view = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        let chat_id = view.chat_id.clone();

        if let Some(existing) = self.downloaded_file(message_id)? {
            let size = existing.size_bytes.max(0) as u64;
            emit_file_progress(
                &self.events,
                message_id,
                &chat_id,
                FileProgress {
                    stage: "ready",
                    received: size,
                    total: size,
                    saved: Some((&existing.path, &existing.file_name)),
                    error: None,
                },
            );
            return Ok(existing);
        }

        let media_id = view.media_id.clone().ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("у сообщения нет файла", "Message has no file").into(),
            )
        })?;
        let mime = view
            .media_mime
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "application/octet-stream".into());
        let mut mime = mime;
        let total_hint = view.media_size.unwrap_or(0).max(0) as u64;
        std::fs::create_dir_all(dir)?;
        let mut name = file_name_for(&view, &mime);

        // Own outgoing file (or one auto-downloaded earlier): the plaintext is
        // already on disk, so copy the bytes without pulling them into RAM or
        // asking the relay for the same file again.
        if let Some((source, _row)) = self.cache().live_path_by_message(message_id)? {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            let size = std::io::copy(&mut std::fs::File::open(source)?, tmp.as_file_mut())?;
            let path = publish_download(tmp, dir, &name)
                .map_err(|e| EngineError::Other(blob_save_message(e)))?;
            let _ = self.db().set_message_media_meta(
                message_id,
                &mime,
                size as i64,
                view.media_duration_ms,
                Some(&name),
            );
            return self.finish_downloaded(message_id, &chat_id, &path, size, &mime);
        }

        if view.media_state == "expired" {
            emit_file_progress(
                &self.events,
                message_id,
                &chat_id,
                FileProgress {
                    stage: "failed",
                    received: 0,
                    total: total_hint,
                    saved: None,
                    error: Some(crate::i18n::text(
                        "Срок хранения файла на сервере истёк",
                        "File retention period on the server has expired",
                    )),
                },
            );
            return Err(EngineError::Other(
                crate::i18n::text(
                    "срок хранения файла на сервере истёк",
                    "File retention period on the server has expired",
                )
                .into(),
            ));
        }

        // Unwrap the E2E envelope so the downloader knows the media key. A null
        // envelope means a legacy open blob: the relay body is the file itself.
        let payload = match self.db().message_envelope(message_id)? {
            Some(raw) => {
                let envelope: messeger_shared::E2eEnvelope =
                    serde_json::from_str(&raw).map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("E2E-конверт", "E2E envelope")
                        ))
                    })?;
                let me = self.require_me()?;
                let device_id = self.device_id();
                let bytes =
                    match self
                        .identity()
                        .decrypt(&envelope, &view.chat_id, &me.id, &device_id)
                    {
                        Err(CryptoError::NoWrappedKey) => decrypt_with_escrow(
                            &self.db(),
                            &envelope,
                            &view.chat_id,
                            &me.id,
                            &device_id,
                        )
                        .unwrap_or(Err(CryptoError::NoWrappedKey))?,
                        other => other?,
                    };
                Some(
                    serde_json::from_slice::<MessagePayload>(&bytes).map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("пакет E2E", "E2E payload")
                        ))
                    })?,
                )
            }
            None => None,
        };

        // A deferred file has no name in the local row. Read the original
        // name from the decrypted payload. Use it
        // (and the payload's MIME) before the target path is chosen, otherwise
        // every manual download would be saved as «файл.bin».
        if let Some(payload) = payload.as_ref() {
            if let Some(raw) = payload
                .media_file_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                name = crate::files::sanitize_file_name(raw);
            }
            if let Some(payload_mime) = payload
                .media_mime
                .as_deref()
                .map(str::trim)
                .filter(|mime| !mime.is_empty())
            {
                mime = payload_mime.to_string();
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.download_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(message_id.to_string(), cancel.clone());
        let part = self
            .cache()
            .media_dir()
            .join(format!("{}.download", safe_media_id(&media_id)));
        let (base, token, _) = self.session_parts()?;
        self.check_generation(generation)?;
        let result = save_blob_streaming(
            &self.http,
            &base,
            &token,
            &media_id,
            &part,
            dir,
            &name,
            payload.as_ref(),
            total_hint,
            &cancel,
            &self.events,
            message_id,
            &chat_id,
        )
        .await;
        self.check_generation(generation)?;
        self.download_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(message_id);

        match result {
            Ok((path, size)) => {
                if let Some(payload) = payload.as_ref() {
                    let _ = self.db().set_message_media_meta(
                        message_id,
                        &mime,
                        size as i64,
                        payload.media_duration_ms,
                        Some(&name),
                    );
                }
                self.ack_media(&media_id).await;
                self.finish_downloaded(message_id, &chat_id, &path, size, &mime)
            }
            Err(BlobSaveError::Cancelled) => {
                emit_file_progress(
                    &self.events,
                    message_id,
                    &chat_id,
                    FileProgress {
                        stage: "cancelled",
                        received: 0,
                        total: total_hint,
                        saved: None,
                        error: None,
                    },
                );
                Err(EngineError::Other(
                    crate::i18n::text("скачивание отменено", "Download cancelled").into(),
                ))
            }
            Err(BlobSaveError::Expired) => {
                let _ = self.db().set_media_state_for_message(message_id, "expired");
                emit_file_progress(
                    &self.events,
                    message_id,
                    &chat_id,
                    FileProgress {
                        stage: "failed",
                        received: 0,
                        total: total_hint,
                        saved: None,
                        error: Some(crate::i18n::text(
                            "Срок хранения файла на сервере истёк",
                            "File retention period on the server has expired",
                        )),
                    },
                );
                self.emit_message(message_id);
                Err(EngineError::Other(
                    crate::i18n::text(
                        "срок хранения файла на сервере истёк",
                        "File retention period on the server has expired",
                    )
                    .into(),
                ))
            }
            Err(BlobSaveError::Failed(message)) => {
                emit_file_progress(
                    &self.events,
                    message_id,
                    &chat_id,
                    FileProgress {
                        stage: "failed",
                        received: 0,
                        total: total_hint,
                        saved: None,
                        error: Some(&message),
                    },
                );
                Err(EngineError::Other(message))
            }
        }
    }

    /// Persist the saved-file row and tell the UI the file is ready.
    fn finish_downloaded(
        &self,
        message_id: &str,
        chat_id: &str,
        path: &std::path::Path,
        size: u64,
        mime: &str,
    ) -> Result<DownloadedFile, EngineError> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file")
            .to_string();
        self.db().set_downloaded_file(
            message_id,
            chat_id,
            &path.to_string_lossy(),
            &file_name,
            size as i64,
            mime,
        )?;
        let row = self.db().downloaded_file(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text(
                    "не удалось сохранить запись о файле",
                    "Could not save file record",
                )
                .into(),
            )
        })?;
        emit_file_progress(
            &self.events,
            message_id,
            chat_id,
            FileProgress {
                stage: "ready",
                received: size,
                total: size,
                saved: Some((&row.path, &row.file_name)),
                error: None,
            },
        );
        self.emit_message(message_id);
        Ok(row)
    }

    /// Release the relay copy once this device holds the file (same contract as
    /// an automatic download). Failures are irrelevant: the TTL will clean up.
    async fn ack_media(&self, media_id: &str) {
        let Ok((base, token, _)) = self.session_parts() else {
            return;
        };
        let url = format!("{base}/api/media/{media_id}/delivered");
        match self.http.post(url).bearer_auth(token).send().await {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => warn!("media ack rejected: {}", resp.status()),
            Err(e) => warn!("media ack failed: {e}"),
        }
    }

    fn drop_chat_local(&self, chat_id: &str) -> Result<(), EngineError> {
        self.cache().remove_for_chat(chat_id)?;
        self.db().delete_chat(chat_id)?;
        self.emit(EngineEvent::ChatRemoved {
            chat_id: chat_id.to_string(),
        });
        self.emit_chats();
        self.emit_storage();
        Ok(())
    }

    // -- sending ----------------------------------------------------------

    /// Fetch every chat member's published identity key. The relay only
    /// forwards public keys; wrapping happens entirely on the client.
    async fn recipients_for(
        &self,
        chat_id: &str,
        me_id: &str,
    ) -> Result<Vec<RecipientKey>, EngineError> {
        let db = self.db();
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/members"))),
            )?
            .send()
            .await?;
        let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
        home::cache_keys(&db, chat_id, &keys);
        self.recipient_keys(chat_id, me_id, keys)
    }

    fn recipient_keys(
        &self,
        chat_id: &str,
        me_id: &str,
        keys: Vec<ChatMemberKey>,
    ) -> Result<Vec<RecipientKey>, EngineError> {
        let is_saved = self
            .db()
            .chat(chat_id)?
            .map(|chat| chat.kind == "saved")
            .unwrap_or(false);
        let mut recipients = Vec::with_capacity(keys.len() + 1);
        let mut peer_with_key = false;
        let mut missing_peer_key = false;
        for key in keys {
            let is_me = key.user_id == me_id;
            let before = recipients.len();
            if key.devices.is_empty() {
                // Legacy client that only published an account-level key: keep
                // matching the server's synthetic `legacy:<user>` recipient.
                let public_key = key
                    .public_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty());
                let Some(public_key) = public_key else {
                    missing_peer_key |= !is_me;
                    continue;
                };
                recipients.push(RecipientKey {
                    user_id: key.user_id.clone(),
                    device_id: format!("legacy:{}", key.user_id),
                    public_key: crate::crypto::parse_public_key(public_key)?,
                });
                if !is_me {
                    peer_with_key = true;
                }
                continue;
            }
            for device in key.devices {
                // A device row can exist without a published key (an old or
                // interrupted login, or a service session). It cannot decrypt
                // anything, so skip it instead of failing the whole send.
                let public_key = device
                    .public_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty());
                let Some(public_key) = public_key else {
                    continue;
                };
                recipients.push(RecipientKey {
                    user_id: key.user_id.clone(),
                    device_id: device.device_id,
                    public_key: crate::crypto::parse_public_key(public_key)?,
                });
                if !is_me {
                    peer_with_key = true;
                }
            }
            missing_peer_key |= !is_me && recipients.len() == before;
        }
        // Always keep a copy for our own current device (the relay may lag a
        // just-registered device by one round trip).
        let my_device = self.device_id();
        if !recipients
            .iter()
            .any(|r| r.user_id == me_id && r.device_id == my_device)
        {
            recipients.push(RecipientKey {
                user_id: me_id.to_string(),
                device_id: my_device,
                public_key: self.identity().public_key(),
            });
        }
        // Skip individual stale devices, never an entire recipient.
        if !is_saved && (!peer_with_key || missing_peer_key) {
            return Err(EngineError::Other(
                crate::i18n::text("у получателя нет ни одного устройства с ключом E2E — попросите его войти в приложение", "The recipient has no device with an E2E key; ask them to sign in to the app")
                    .into(),
            ));
        }
        if recipients.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "в чате нет получателей с ключами E2E",
                    "No chat members have E2E keys",
                )
                .into(),
            ));
        }
        Ok(recipients)
    }

    /// Own + peer fingerprints for the `🔒 E2E` header panel.
    pub async fn chat_e2e_info(&self, chat_id: &str) -> Result<ChatE2eInfo, EngineError> {
        let db = self.db();
        let me = self.require_me()?;
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/members"))),
            )?
            .send()
            .await?;
        let keys: Vec<ChatMemberKey> = parse_json(resp).await?;
        home::cache_keys(&db, chat_id, &keys);
        self.prepare_ble(&db, chat_id, &keys).await;
        let my_device = self.device_id();
        let members = keys
            .into_iter()
            .map(|k| {
                let fp = k.public_key.as_deref().map(fingerprint);
                let devices = k
                    .devices
                    .into_iter()
                    .map(|d| E2eDeviceInfo {
                        is_me: k.user_id == me.id && d.device_id == my_device,
                        fingerprint: d.public_key.as_deref().map(fingerprint),
                        device_name: if d.device_name.trim().is_empty() {
                            d.device_id.clone()
                        } else {
                            d.device_name
                        },
                        device_id: d.device_id,
                    })
                    .collect::<Vec<_>>();
                E2eMemberInfo {
                    is_me: k.user_id == me.id,
                    user_id: k.user_id,
                    username: k.username,
                    fingerprint: fp,
                    role: k.role.as_str().to_string(),
                    devices,
                    avatar_id: k.avatar_id,
                    avatar_hash: k.avatar_hash,
                    perk_tier: k.perk_tier,
                    perk_expires_at: k.perk_expires_at,
                }
            })
            .collect::<Vec<_>>();
        let encrypted = members.iter().all(|m| {
            if m.devices.is_empty() {
                m.fingerprint.is_some()
            } else {
                m.devices.iter().all(|d| d.fingerprint.is_some())
            }
        });
        Ok(ChatE2eInfo { encrypted, members })
    }

    pub async fn send_text(
        &self,
        chat_id: &str,
        body: &str,
        reply_to: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_text_inner(chat_id, body, reply_to, MessageKind::Text, None, None, None)
            .await
    }

    /// Comment under a channel feed post. The permission matrix (comments
    /// enabled, root exists) is enforced by the relay; the official channel
    /// stores comments in the public format, user channels keep E2EE.
    pub async fn send_post_comment(
        &self,
        chat_id: &str,
        post_id: &str,
        body: &str,
        reply_to: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_text_inner(
            chat_id,
            body,
            reply_to,
            MessageKind::Text,
            None,
            Some(post_id),
            None,
        )
        .await
    }

    /// Comments of one channel feed post, oldest first. Each fresh row is
    /// ingested (decrypting E2EE user-channel comments, keeping official ones
    /// plaintext) and the local thread is returned.
    pub async fn get_post_comments(
        &self,
        chat_id: &str,
        post_id: &str,
        before_seq: Option<i64>,
    ) -> Result<Vec<MessageView>, EngineError> {
        let (base, token, history) = self.session_parts()?;
        let mut req = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/chats/{chat_id}/posts/{post_id}/comments"))),
            )?
            .query(&[("limit", "200")]);
        if let Some(seq) = before_seq {
            req = req.query(&[("before_seq", seq.to_string())]);
        }
        let resp = req.send().await?;
        let comments: Vec<MessageDto> = parse_json(resp).await?;
        let me = self.require_me()?;
        if !Arc::ptr_eq(&history, &self.history()) {
            return Err(EngineError::NotAuthenticated);
        }
        let device_id = self.device_id();
        let identity = self.identity();
        for dto in &comments {
            let _ = ingest_message(
                &self.http,
                &base,
                &token,
                &history.db,
                &history.cache,
                &self.events,
                &identity,
                &me.id,
                &device_id,
                dto,
            )
            .await;
        }
        let mut rows = self
            .db()
            .thread_messages(chat_id, post_id, before_seq, 200)?;
        for row in &mut rows {
            row.is_mine = row.sender_id == me.id;
        }
        Ok(rows)
    }

    /// Report that this account viewed the given feed posts. The relay counts
    /// unique viewers idempotently and returns fresh totals; local rows are
    /// patched so the UI updates immediately.
    pub async fn mark_channel_views(
        &self,
        chat_id: &str,
        message_ids: &[String],
    ) -> Result<Vec<ChannelViewCount>, EngineError> {
        if message_ids.is_empty() {
            return Ok(Vec::new());
        }
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{chat_id}/views"))),
            )?
            .json(&ChannelViewsRequest {
                message_ids: message_ids.to_vec(),
            })
            .send()
            .await?;
        let updated: ChannelViewsResponse = parse_json(resp).await?;
        let me = self.require_me()?;
        for item in &updated.views {
            let _ = self
                .db()
                .set_views_count(&item.message_id, item.views_count);
            if let Ok(Some(mut view)) = self.db().message(&item.message_id) {
                view.is_mine = view.sender_id == me.id;
                let _ = self.events.send(EngineEvent::Message(Box::new(view)));
            }
        }
        Ok(updated.views)
    }

    /// Call-history card: the JSON is encrypted in the E2E payload, the relay
    /// only sees `kind = "call"`. The message id is derived from `call_id`, so
    /// a retry (or a second session that nonetheless tries) hits the relay's
    /// `client_id` idempotency check instead of adding another card.
    pub async fn send_call_history(
        &self,
        chat_id: &str,
        compact_json: &str,
        call_id: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        let client_id = call_id.map(|id| format!("call-{id}"));
        self.send_text_inner(
            chat_id,
            compact_json,
            None,
            MessageKind::Call,
            None,
            None,
            client_id.as_deref(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_text_inner(
        &self,
        chat_id: &str,
        body: &str,
        reply_to: Option<&str>,
        kind: MessageKind,
        forwarded_from: Option<&str>,
        thread_root_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        self.db().ensure_legacy(chat_id)?;
        let me = self.require_me()?;
        let body = body.trim();
        if body.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text("пустое сообщение", "Message is empty").into(),
            ));
        }
        if self.lan_active.load(Ordering::SeqCst) {
            if kind != MessageKind::Text || thread_root_id.is_some() || forwarded_from.is_some() {
                return Err(home::unavailable());
            }
            return self.send_home(chat_id, body, reply_to, client_id, generation);
        }
        if self.connection_route() == "offline" && self.ble_enabled() {
            if kind != MessageKind::Text
                || reply_to.is_some()
                || forwarded_from.is_some()
                || thread_root_id.is_some()
                || client_id.is_some()
            {
                return Err(EngineError::Other(
                    crate::i18n::text(
                        "Bluetooth поддерживает только простой текст личного чата",
                        "Bluetooth supports only plain text in private chats",
                    )
                    .into(),
                ));
            }
            return self.send_ble(chat_id, body, generation);
        }
        // The built-in «Объявления узла» channel is public by design: posts and
        // comments travel as plaintext, every other chat stays E2EE.
        let is_official = self
            .db()
            .chat(chat_id)?
            .map(|chat| chat.is_channel && chat.is_official)
            .unwrap_or(false);
        let (request_body, request_envelope, local_encrypted) = if is_official {
            (body.to_string(), None, false)
        } else {
            let recipients = self.recipients_for(chat_id, &me.id).await?;
            let mut payload = MessagePayload::text(body);
            payload.forwarded_from = forwarded_from.map(|s| s.to_string());
            let envelope = encrypt_message(&payload, chat_id, &recipients)?;
            (String::new(), Some(envelope), true)
        };

        let id = client_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.check_generation(generation)?;
        self.db().insert_local_text_message_full(
            &id,
            chat_id,
            &me.id,
            body,
            now_ms(),
            reply_to,
            kind,
            forwarded_from,
            thread_root_id,
            local_encrypted,
        )?;
        self.emit_message(&id);
        self.emit_chats();

        let request = SendTextRequest {
            client_id: Some(id.clone()),
            chat_id: chat_id.to_string(),
            body: request_body,
            envelope: request_envelope,
            reply_to_message_id: reply_to.map(|s| s.to_string()),
            kind: Some(kind),
            thread_root_id: thread_root_id.map(|s| s.to_string()),
        };
        let result = async {
            let resp = self
                .authed(self.http.post(self.url("/api/messages")))?
                .json(&request)
                .send()
                .await?;
            let dto: MessageDto = parse_json(resp).await?;
            self.check_generation(generation)?;
            // The server never echoes E2E plaintext; keep our local copy.
            let local = local_encrypted.then_some(body);
            self.db().upsert_message(&dto, &me.id, local, None, false)?;
            Ok::<(), EngineError>(())
        }
        .await;

        match result {
            Ok(()) => {
                self.db().set_message_status(&id, "sent")?;
                self.emit_message(&id);
                Ok(self.message(&id)?.ok_or_else(|| {
                    EngineError::Other(
                        crate::i18n::text("сообщение не найдено", "Message not found").into(),
                    )
                })?)
            }
            Err(e) => {
                self.db().set_message_status(&id, "failed")?;
                self.emit_message(&id);
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_media(
        &self,
        chat_id: &str,
        kind: MediaKind,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_media_with_options(
            chat_id,
            kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption,
            None,
            None,
        )
        .await
    }

    /// Send media with optional album and reply relationships.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_media_with_options(
        &self,
        chat_id: &str,
        kind: MediaKind,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
        album_id: Option<&str>,
        reply_to_message_id: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_media_inner(
            chat_id,
            kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption,
            None,
            None,
            album_id,
            reply_to_message_id,
        )
        .await
    }

    /// Media comment under a channel feed post. Official-channel comments are
    /// public only; their attachments are not supported yet.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_post_comment_media(
        &self,
        chat_id: &str,
        post_id: &str,
        kind: MediaKind,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_post_comment_media_with_album(
            chat_id,
            post_id,
            kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_post_comment_media_with_album(
        &self,
        chat_id: &str,
        post_id: &str,
        kind: MediaKind,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
        album_id: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        self.send_media_inner(
            chat_id,
            kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption,
            None,
            Some(post_id),
            album_id,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_media_inner(
        &self,
        chat_id: &str,
        kind: MediaKind,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
        forwarded_from: Option<&str>,
        thread_root_id: Option<&str>,
        album_id: Option<&str>,
        reply_to_message_id: Option<&str>,
    ) -> Result<MessageView, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let album_id = album_id.filter(|id| {
            matches!(kind, MediaKind::Photo | MediaKind::Video)
                && forwarded_from.is_none()
                && messeger_crypto::valid_album_id(id)
        });
        self.db().ensure_legacy(chat_id)?;
        let (base, token, _) = self.session_parts()?;
        let me = self.require_me()?;
        if bytes.is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text("пустой файл", "File is empty").into(),
            ));
        }
        // The official channel publishes plaintext only; encrypted attachments
        // must never leak into it.
        if thread_root_id.is_some()
            && self
                .db()
                .chat(chat_id)?
                .map(|chat| chat.is_channel && chat.is_official)
                .unwrap_or(false)
        {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "вложения в комментариях официального канала пока недоступны",
                    "Attachments in official-channel comments are not available yet",
                )
                .into(),
            ));
        }
        let message_id = uuid::Uuid::new_v4().to_string();
        let local_media_id = uuid::Uuid::new_v4().to_string();

        // Compression/transcoding is CPU heavy -> keep the async runtime free.
        let work_dir = self.history().dir.join("tmp");
        let kind_for_job = kind;
        let prepare = tokio::task::spawn_blocking(move || {
            prepare_media(kind_for_job, &mime, bytes, &work_dir)
        })
        .await
        .map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("подготовка медиа", "Media preparation")
            ))
        })?;
        let prepared: PreparedMedia = prepare.map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("сжатие", "Compression")
            ))
        })?;

        self.check_generation(generation)?;
        let sha256 = hex::encode(Sha256::digest(&prepared.bytes));
        let size_bytes = prepared.bytes.len() as i64;

        // Stage 2D: a separate encrypted thumbnail survives eviction of the
        // original (both on the node and in the local cache).
        let preview_upload = if kind == MediaKind::Photo {
            match generate_preview(&prepared.bytes).await {
                Some(preview) => {
                    upload_encrypted_preview(&self.http, &base, &token, chat_id, preview)
                        .await
                        .unwrap_or_else(|e| {
                            warn!("[client] preview upload skipped: {e}");
                            None
                        })
                }
                None => None,
            }
        } else {
            None
        };

        self.check_generation(generation)?;
        if prepared.bytes.len() as u64 > MEDIA_CHUNKED_THRESHOLD_BYTES {
            return self
                .send_media_chunked(
                    chat_id,
                    kind,
                    filename,
                    prepared,
                    preview_upload,
                    duration_ms,
                    caption,
                    forwarded_from,
                    thread_root_id,
                    album_id,
                    reply_to_message_id,
                    &me,
                )
                .await;
        }

        self.emit_upload(&message_id, chat_id, "encrypting", 0, size_bytes as u64);
        // Encrypt the blob and wrap its key inside an E2E message envelope.
        let recipients = self.recipients_for(chat_id, &me.id).await?;
        let (ciphertext, media_key, media_nonce) = encrypt_media(&prepared.bytes);
        let payload = MessagePayload {
            body: caption.unwrap_or("").to_string(),
            media_key_b64: Some(crate::crypto::b64_encode(media_key.as_bytes())),
            media_nonce_b64: Some(crate::crypto::b64_encode(&media_nonce)),
            media_mime: Some(prepared.mime.clone()),
            media_plaintext_sha256: Some(sha256.clone()),
            media_plaintext_size: (kind == MediaKind::File).then_some(size_bytes),
            media_duration_ms: duration_ms,
            media_file_name: (kind == MediaKind::File && !filename.is_empty())
                .then(|| filename.clone()),
            preview_media_id: preview_upload.as_ref().map(|p| p.media_id.clone()),
            preview_key_b64: preview_upload.as_ref().map(|p| p.key_b64.clone()),
            preview_nonce_b64: preview_upload.as_ref().map(|p| p.nonce_b64.clone()),
            preview_mime: preview_upload.as_ref().map(|p| p.mime.clone()),
            preview_plaintext_sha256: preview_upload.as_ref().map(|p| p.sha256.clone()),
            preview_width: preview_upload.as_ref().and_then(|p| p.width),
            preview_height: preview_upload.as_ref().and_then(|p| p.height),
            album_id: album_id.map(str::to_string),
            forwarded_from: forwarded_from.map(|s| s.to_string()),
            min_protocol_version: None,
        };
        let envelope = encrypt_message(&payload, chat_id, &recipients)?;
        let envelope_json = serde_json::to_string(&envelope).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("конверт E2E", "E2E envelope")
            ))
        })?;

        // Only the plaintext copy is cached locally; the relay gets ciphertext.
        let outcome: StoreOutcome = self
            .cache()
            .store(
                &local_media_id,
                &message_id,
                chat_id,
                kind,
                &prepared.mime,
                &prepared.bytes,
                &sha256,
                true,
            )
            .map_err(|e| {
                EngineError::Other(format!("{}: {e}", crate::i18n::text("кэш", "Cache")))
            })?;
        if outcome.eviction.over_limit {
            let message = crate::i18n::text(
                "Файл {} больше лимита кэша — оставлен локально без вытеснения. Увеличьте лимит в настройках.",
                "File {} exceeds the cache limit and was kept locally without eviction. Increase the limit in Settings.",
            )
            .replace("{}", &messeger_shared::format_bytes(size_bytes as u64));
            info!("[client] {message}");
            self.emit(EngineEvent::Warning {
                message: message.clone(),
            });
        }

        self.check_generation(generation)?;
        self.db().insert_local_media_message_thread(
            &message_id,
            chat_id,
            &me.id,
            &local_media_id,
            kind.as_str(),
            &prepared.mime,
            size_bytes,
            duration_ms,
            now_ms(),
            (kind == MediaKind::File && !filename.is_empty()).then_some(filename.as_str()),
            caption.filter(|c| !c.trim().is_empty()),
            thread_root_id,
            album_id,
            reply_to_message_id,
            prepared.width,
            prepared.height,
        )?;
        if let Some(author) = forwarded_from {
            self.db()
                .set_message_forwarded_from(&message_id, Some(author))?;
        }
        if let Some(preview) = preview_upload.as_ref() {
            if let Err(e) = cache_preview_locally(&self.cache(), &self.db(), &message_id, preview) {
                warn!("[client] local preview cache: {e}");
            }
        }
        self.emit_message(&message_id);
        self.emit_chats();
        self.emit_storage();

        let cancel = Arc::new(AtomicBool::new(false));
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(message_id.clone(), cancel.clone());
        let total = ciphertext.len() as u64;
        let body = progress_body(
            ciphertext,
            self.events.clone(),
            message_id.clone(),
            chat_id.to_string(),
            cancel.clone(),
        );
        let file_part = crate::http::Part::stream_with_length(body, total)
            .mime_str("application/octet-stream")
            .map_err(|e| {
                EngineError::Other(format!(
                    "{}: {e}",
                    crate::i18n::text("многокомпонентный запрос", "Multipart request")
                ))
            })?;
        let form = crate::http::Form::new()
            .text("chat_id", chat_id.to_string())
            .text("message_id", message_id.clone())
            .text("kind", kind.as_str().to_string())
            .text("width", prepared.width.unwrap_or(0).to_string())
            .text("height", prepared.height.unwrap_or(0).to_string())
            .text("duration_ms", duration_ms.unwrap_or(0).to_string())
            .text("e2e", envelope_json)
            .text("thread_root_id", thread_root_id.unwrap_or("").to_string())
            .text(
                "preview_media_id",
                preview_upload
                    .as_ref()
                    .map(|p| p.media_id.clone())
                    .unwrap_or_default(),
            )
            .part("file", file_part);
        let form = match reply_to_message_id {
            Some(id) => form.text("reply_to_message_id", id.to_string()),
            None => form,
        };
        self.emit_upload(&message_id, chat_id, "uploading", 0, total);

        let result = async {
            let resp = self
                .authed(self.http.post(self.url("/api/media/upload")))?
                .multipart(form)
                .send()
                .await?;
            let dto: MessageDto = parse_json(resp).await?;
            self.check_generation(generation)?;
            if let Some(server_media) = &dto.media {
                // Re-key the local cache row to the server-assigned media id.
                let _ = self
                    .db()
                    .rekey_media(&local_media_id, &server_media.media_id);
                self.db()
                    .set_message_media_id(&message_id, &server_media.media_id)?;
            }
            self.db().upsert_message(&dto, &me.id, None, None, false)?;
            // The relay only knows ciphertext size; keep the real local metadata.
            self.db().set_message_media_meta(
                &message_id,
                &prepared.mime,
                size_bytes,
                duration_ms,
                (kind == MediaKind::File && !filename.is_empty()).then_some(filename.as_str()),
            )?;
            Ok::<(), EngineError>(())
        }
        .await;
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&message_id);

        match result {
            Ok(()) => {
                self.emit_upload(&message_id, chat_id, "done", total, total);
                self.db().set_message_status(&message_id, "sent")?;
                self.emit_message(&message_id);
                self.emit_chats();
                self.emit_storage();
                self.message(&message_id)?.ok_or_else(|| {
                    EngineError::Other(
                        crate::i18n::text("сообщение не найдено", "Message not found").into(),
                    )
                })
            }
            Err(_) if cancel.load(Ordering::SeqCst) => {
                // The user gave up on this upload: drop the local draft row.
                self.emit_upload(&message_id, chat_id, "cancelled", 0, total);
                let _ = self.cache().remove_for_message(&message_id);
                let _ = self.db().delete_message_local(&message_id);
                self.emit(EngineEvent::MessageDeleted {
                    chat_id: chat_id.to_string(),
                    message_id: message_id.clone(),
                });
                self.emit_chats();
                self.emit_storage();
                Err(EngineError::Other(
                    crate::i18n::text("загрузка отменена", "Download cancelled").into(),
                ))
            }
            Err(e) => {
                self.emit_upload(&message_id, chat_id, "failed", 0, total);
                self.db().set_message_status(&message_id, "failed")?;
                self.emit_message(&message_id);
                self.emit_chats();
                Err(e)
            }
        }
    }

    /// Chunked (`SVYZCH01`) send path for files above
    /// `MEDIA_CHUNKED_THRESHOLD_BYTES`: resumable, locally deduplicated, and
    /// restart-safe through the `pending_uploads` table.
    #[allow(clippy::too_many_arguments)]
    async fn send_media_chunked(
        &self,
        chat_id: &str,
        kind: MediaKind,
        filename: String,
        prepared: PreparedMedia,
        preview_upload: Option<PreparedPreview>,
        duration_ms: Option<i64>,
        caption: Option<&str>,
        forwarded_from: Option<&str>,
        thread_root_id: Option<&str>,
        album_id: Option<&str>,
        reply_to_message_id: Option<&str>,
        me: &UserDto,
    ) -> Result<MessageView, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let message_id = uuid::Uuid::new_v4().to_string();
        let local_media_id = uuid::Uuid::new_v4().to_string();
        let sha256 = hex::encode(Sha256::digest(&prepared.bytes));
        let size_bytes = prepared.bytes.len() as i64;
        self.emit_upload(&message_id, chat_id, "encrypting", 0, size_bytes as u64);

        let recipients = self.recipients_for(chat_id, &me.id).await?;
        let (container, media_key, media_nonce) = encrypt_media_chunked(&prepared.bytes)?;
        let payload = MessagePayload {
            body: caption.unwrap_or("").to_string(),
            media_key_b64: Some(crate::crypto::b64_encode(media_key.as_bytes())),
            media_nonce_b64: Some(crate::crypto::b64_encode(&media_nonce)),
            media_mime: Some(prepared.mime.clone()),
            media_plaintext_sha256: Some(sha256.clone()),
            media_plaintext_size: (kind == MediaKind::File).then_some(size_bytes),
            media_duration_ms: duration_ms,
            media_file_name: (kind == MediaKind::File && !filename.is_empty())
                .then(|| filename.clone()),
            preview_media_id: preview_upload.as_ref().map(|p| p.media_id.clone()),
            preview_key_b64: preview_upload.as_ref().map(|p| p.key_b64.clone()),
            preview_nonce_b64: preview_upload.as_ref().map(|p| p.nonce_b64.clone()),
            preview_mime: preview_upload.as_ref().map(|p| p.mime.clone()),
            preview_plaintext_sha256: preview_upload.as_ref().map(|p| p.sha256.clone()),
            preview_width: preview_upload.as_ref().and_then(|p| p.width),
            preview_height: preview_upload.as_ref().and_then(|p| p.height),
            album_id: album_id.map(str::to_string),
            forwarded_from: forwarded_from.map(|s| s.to_string()),
            min_protocol_version: None,
        };
        let envelope = encrypt_message(&payload, chat_id, &recipients)?;
        let envelope_json = serde_json::to_string(&envelope).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("конверт E2E", "E2E envelope")
            ))
        })?;

        // The plaintext copy stays in the normal cache; the relay gets chunks.
        let outcome: StoreOutcome = self
            .cache()
            .store(
                &local_media_id,
                &message_id,
                chat_id,
                kind,
                &prepared.mime,
                &prepared.bytes,
                &sha256,
                true,
            )
            .map_err(|e| {
                EngineError::Other(format!("{}: {e}", crate::i18n::text("кэш", "Cache")))
            })?;
        if outcome.eviction.over_limit {
            let message = crate::i18n::text(
                "Файл {} больше лимита кэша — оставлен локально без вытеснения. Увеличьте лимит в настройках.",
                "File {} exceeds the cache limit and was kept locally without eviction. Increase the limit in Settings.",
            )
            .replace("{}", &messeger_shared::format_bytes(size_bytes as u64));
            info!("[client] {message}");
            self.emit(EngineEvent::Warning { message });
        }

        self.check_generation(generation)?;
        self.db().insert_local_media_message_thread(
            &message_id,
            chat_id,
            &me.id,
            &local_media_id,
            kind.as_str(),
            &prepared.mime,
            size_bytes,
            duration_ms,
            now_ms(),
            (kind == MediaKind::File && !filename.is_empty()).then_some(filename.as_str()),
            caption.filter(|c| !c.trim().is_empty()),
            thread_root_id,
            album_id,
            reply_to_message_id,
            prepared.width,
            prepared.height,
        )?;
        if let Some(author) = forwarded_from {
            self.db()
                .set_message_forwarded_from(&message_id, Some(author))?;
        }
        if let Some(preview) = preview_upload.as_ref() {
            if let Err(e) = cache_preview_locally(&self.cache(), &self.db(), &message_id, preview) {
                warn!("[client] local preview cache: {e}");
            }
        }
        self.emit_message(&message_id);
        self.emit_chats();
        self.emit_storage();

        // Local dedup: identical content-defined chunks are written once.
        match self.cas_pin_message(&message_id, &prepared.bytes) {
            Ok(saved) if saved > 0 => {
                info!(
                    "[client] dedup saved {}",
                    messeger_shared::format_bytes(saved)
                );
            }
            Ok(_) => {}
            Err(e) => warn!("[client] dedup index: {e}"),
        }

        let uploads_dir = self.history().dir.join("uploads");
        std::fs::create_dir_all(&uploads_dir)?;
        let container_path = uploads_dir.join(format!("{message_id}.svyz"));
        std::fs::write(&container_path, &container)?;
        let chunk_count = chunk_frame_ranges(&container)?.len() as i64;
        let now = now_ms();
        let row = PendingUploadRow {
            message_id: message_id.clone(),
            chat_id: chat_id.to_string(),
            upload_id: None,
            kind: kind.as_str().to_string(),
            mime: prepared.mime.clone(),
            file_name: (kind == MediaKind::File && !filename.is_empty()).then(|| filename.clone()),
            duration_ms,
            width: prepared.width,
            height: prepared.height,
            caption: caption.filter(|c| !c.trim().is_empty()).map(str::to_string),
            forwarded_from: forwarded_from.map(str::to_string),
            thread_root_id: thread_root_id.map(str::to_string),
            reply_to_message_id: reply_to_message_id.map(str::to_string),
            album_id: album_id.map(str::to_string),
            plaintext_sha256: sha256,
            ciphertext_sha256: hex::encode(Sha256::digest(&container)),
            ciphertext_blake3: blake3::hash(&container).to_hex().to_string(),
            ciphertext_size: container.len() as i64,
            plaintext_size: size_bytes,
            local_media_id,
            chunk_count,
            container_path: container_path.to_string_lossy().to_string(),
            envelope_json,
            preview_media_id: preview_upload.as_ref().map(|p| p.media_id.clone()),
            state: "uploading".into(),
            attempts: 0,
            created_at: now,
            updated_at: now,
        };
        self.db().upsert_pending_upload(&row)?;

        let cancel = Arc::new(AtomicBool::new(false));
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(message_id.clone(), cancel);
        self.emit_upload_full(
            &message_id,
            chat_id,
            "uploading",
            0,
            container.len() as u64,
            0,
            chunk_count as u32,
            "uploading",
        );
        let result = self.upload_chunked_container(&row).await;
        self.check_generation(generation)?;
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&message_id);
        self.finish_chunked_attempt(&row, result).await
    }

    /// Open (or reopen) the relay upload and push only the missing frames.
    async fn upload_chunked_container(
        &self,
        row: &PendingUploadRow,
    ) -> Result<MessageDto, EngineError> {
        let cancel = self
            .upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&row.message_id)
            .cloned()
            .ok_or_else(upload_cancelled)?;
        let upload_id = cancellable_upload(&cancel, self.upload_frames(row, &cancel)).await?;
        // Serialize the publication decision with cancel_upload. Once the POST
        // is committed to, cancellation can no longer be promised.
        {
            let mut active = self
                .upload_cancels
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if cancel.load(Ordering::SeqCst)
                || !active
                    .get(&row.message_id)
                    .is_some_and(|v| Arc::ptr_eq(v, &cancel))
            {
                return Err(upload_cancelled());
            }
            active.remove(&row.message_id);
        }
        parse_json(
            self.authed(
                self.http
                    .post(self.url(&format!("/api/media/uploads/{upload_id}/complete"))),
            )?
            .send()
            .await?,
        )
        .await
    }

    async fn upload_frames(
        &self,
        row: &PendingUploadRow,
        cancel: &AtomicBool,
    ) -> Result<String, EngineError> {
        let container = std::fs::read(&row.container_path)?;
        let ranges = chunk_frame_ranges(&container)?;
        if ranges.len() as i64 != row.chunk_count {
            return Err(EngineError::Other(
                crate::i18n::text("контейнер медиа изменился", "Media container has changed")
                    .into(),
            ));
        }
        let chunk_count = ranges.len() as u32;
        let bytes_total = container.len() as u64;
        let kind: MediaKind = row.kind.parse().unwrap_or(MediaKind::File);
        let init = MediaUploadInitRequest {
            message_id: row.message_id.clone(),
            chat_id: row.chat_id.clone(),
            kind,
            mime: row.mime.clone(),
            width: row.width,
            height: row.height,
            duration_ms: row.duration_ms,
            size_bytes: row.ciphertext_size,
            chunk_count,
            sha256: Some(row.ciphertext_sha256.clone()),
            blake3: Some(row.ciphertext_blake3.clone()),
            e2e: Some(row.envelope_json.clone()),
            reply_to_message_id: row.reply_to_message_id.clone(),
            thread_root_id: row.thread_root_id.clone(),
            preview_media_id: row.preview_media_id.clone(),
        };
        let resp = self
            .authed(self.http.post(self.url("/api/media/uploads/init")))?
            .json(&init)
            .send()
            .await?;
        let init_resp: MediaUploadInitResponse = parse_json(resp).await?;
        let upload_id = init_resp.upload_id;
        self.db().set_pending_upload_state(
            &row.message_id,
            Some(&upload_id),
            "uploading",
            row.attempts,
        )?;

        let status: MediaUploadStatus = parse_json(
            self.authed(
                self.http
                    .get(self.url(&format!("/api/media/uploads/{upload_id}"))),
            )?
            .send()
            .await?,
        )
        .await?;
        if status.completed {
            // Crashed between `complete` and cleanup: the message already exists.
            return Ok(upload_id);
        }
        let have: HashSet<u32> = status.chunks.iter().copied().collect();
        let chunks_done = have.len() as u32;
        let bytes_sent: u64 = have
            .iter()
            .filter_map(|index| ranges.get(*index as usize))
            .map(|range| (range.end - range.start) as u64)
            .sum();
        self.emit_upload_full(
            &row.message_id,
            &row.chat_id,
            "uploading",
            bytes_sent,
            bytes_total,
            chunks_done,
            chunk_count,
            "uploading",
        );

        let pending: Vec<u32> = (0..chunk_count)
            .filter(|index| !have.contains(index))
            .collect();
        let container = Arc::new(container);
        let ranges = Arc::new(ranges);
        let mut stream = futures_util::stream::iter(pending.into_iter().map(|index| {
            let container = container.clone();
            let ranges = ranges.clone();
            let upload_id = &upload_id;
            let engine = self;
            async move {
                let range = ranges[index as usize].clone();
                let len = (range.end - range.start) as u64;
                let body = container[range].to_vec();
                engine
                    .put_upload_chunk(upload_id, index, body, cancel)
                    .await
                    .map(|status| (index, len, status))
            }
        }))
        .buffer_unordered(3);
        let mut chunks_done = chunks_done;
        let mut bytes_sent = bytes_sent;
        while let Some(item) = stream.next().await {
            let (_, len, _status) = item?;
            chunks_done += 1;
            bytes_sent += len;
            self.emit_upload_full(
                &row.message_id,
                &row.chat_id,
                "uploading",
                bytes_sent.min(bytes_total),
                bytes_total,
                chunks_done,
                chunk_count,
                "uploading",
            );
        }

        drop(stream);
        Ok(upload_id)
    }

    /// PUT one encrypted frame. `X-Chunk-Blake3` lets the relay verify the body
    /// before touching disk; transient failures back off instead of failing the
    /// whole transfer.
    async fn put_upload_chunk(
        &self,
        upload_id: &str,
        index: u32,
        body: Vec<u8>,
        cancel: &AtomicBool,
    ) -> Result<MediaUploadStatus, EngineError> {
        let url = self.url(&format!("/api/media/uploads/{upload_id}/chunks/{index}"));
        let hash = blake3::hash(&body).to_hex().to_string();
        let mut attempt = 0u32;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(upload_cancelled());
            }
            let sent = self
                .authed(self.http.put(url.clone()))?
                .header("X-Chunk-Blake3", hash.as_str())
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(body.clone())
                .send()
                .await;
            match sent {
                Ok(resp) if resp.status().is_success() => return parse_json(resp).await,
                Ok(resp) => {
                    let status = resp.status();
                    let retryable = status.is_server_error()
                        || status == reqwest::StatusCode::TOO_MANY_REQUESTS;
                    if !retryable || attempt >= 2 {
                        return Err(response_error(resp).await);
                    }
                }
                Err(e) => {
                    if attempt >= 2 {
                        return Err(e.into());
                    }
                }
            }
            attempt += 1;
            let delay = 200u64.saturating_mul(3u64.pow(attempt - 1));
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }

    /// Commit a finished (or failed/cancelled) chunked attempt to the UI state.
    async fn finish_chunked_attempt(
        &self,
        row: &PendingUploadRow,
        result: Result<MessageDto, EngineError>,
    ) -> Result<MessageView, EngineError> {
        match result {
            Ok(dto) => {
                let me = self.require_me()?;
                if let Some(server_media) = &dto.media {
                    if !row.local_media_id.is_empty() {
                        let _ = self
                            .db()
                            .rekey_media(&row.local_media_id, &server_media.media_id);
                        self.db()
                            .set_message_media_id(&row.message_id, &server_media.media_id)?;
                    }
                }
                self.db().upsert_message(&dto, &me.id, None, None, false)?;
                self.db().set_message_media_meta(
                    &row.message_id,
                    &row.mime,
                    row.plaintext_size,
                    row.duration_ms,
                    row.file_name.as_deref(),
                )?;
                self.db().set_message_status(&row.message_id, "sent")?;
                self.db().delete_pending_upload(&row.message_id)?;
                let _ = std::fs::remove_file(&row.container_path);
                self.cas_release_message(&row.message_id);
                self.emit_upload_full(
                    &row.message_id,
                    &row.chat_id,
                    "done",
                    row.ciphertext_size as u64,
                    row.ciphertext_size as u64,
                    row.chunk_count as u32,
                    row.chunk_count as u32,
                    "done",
                );
                self.emit_message(&row.message_id);
                self.emit_chats();
                self.emit_storage();
                self.message(&row.message_id)?.ok_or_else(|| {
                    EngineError::Other(
                        crate::i18n::text("сообщение не найдено", "Message not found").into(),
                    )
                })
            }
            Err(e) => {
                let cancelled = is_upload_cancelled(&e);
                self.emit_upload_full(
                    &row.message_id,
                    &row.chat_id,
                    if cancelled { "cancelled" } else { "failed" },
                    0,
                    row.ciphertext_size as u64,
                    0,
                    row.chunk_count as u32,
                    if cancelled { "paused" } else { "failed" },
                );
                if cancelled {
                    self.db().delete_pending_upload(&row.message_id)?;
                    let _ = std::fs::remove_file(&row.container_path);
                    self.cas_release_message(&row.message_id);
                    let _ = self.cache().remove_for_message(&row.message_id);
                    let _ = self.db().delete_message_local(&row.message_id);
                    self.emit(EngineEvent::MessageDeleted {
                        chat_id: row.chat_id.clone(),
                        message_id: row.message_id.clone(),
                    });
                    self.emit_chats();
                    self.emit_storage();
                } else {
                    self.db().set_message_status(&row.message_id, "failed")?;
                    self.db().set_pending_upload_state(
                        &row.message_id,
                        None,
                        "failed",
                        row.attempts + 1,
                    )?;
                    self.emit_message(&row.message_id);
                    self.emit_chats();
                }
                Err(e)
            }
        }
    }

    /// Retry an unfinished chunked upload from the first missing frame.
    pub async fn resume_upload(&self, message_id: &str) -> Result<MessageView, EngineError> {
        let generation = self.generation.load(Ordering::SeqCst);
        let row = self.db().pending_upload(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("нет незавершённой загрузки", "No pending upload").into(),
            )
        })?;
        if !std::path::Path::new(&row.container_path).exists() {
            self.db().delete_pending_upload(message_id)?;
            self.cas_release_message(message_id);
            return Err(EngineError::Other(
                crate::i18n::text(
                    "черновик загрузки потерян — отправьте файл заново",
                    "Upload draft was lost; send the file again",
                )
                .into(),
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(message_id.to_string(), cancel);
        self.emit_upload_full(
            &row.message_id,
            &row.chat_id,
            "uploading",
            0,
            row.ciphertext_size as u64,
            0,
            row.chunk_count as u32,
            "uploading",
        );
        let result = self.upload_chunked_container(&row).await;
        self.check_generation(generation)?;
        self.upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(message_id);
        self.finish_chunked_attempt(&row, result).await
    }

    /// Every unfinished chunked upload, for the “retry” affordance.
    pub fn pending_uploads(&self) -> Result<Vec<PendingUploadRow>, EngineError> {
        Ok(self.db().pending_uploads()?)
    }

    fn cas_pin_message(&self, message_id: &str, bytes: &[u8]) -> Result<u64, EngineError> {
        let report = self.cas().put_plaintext(bytes)?;
        let json = serde_json::to_string(&report.hashes).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("ссылки CAS", "CAS references")
            ))
        })?;
        self.db()
            .set_setting(&format!("cas_refs:{message_id}"), &json)?;
        Ok(report.saved_bytes)
    }

    fn cas_release_message(&self, message_id: &str) {
        let key = format!("cas_refs:{message_id}");
        if let Ok(Some(json)) = self.db().get_setting(&key) {
            if let Ok(hashes) = serde_json::from_str::<Vec<String>>(&json) {
                self.cas().release(&hashes);
            }
            let _ = self.db().delete_setting(&key);
        }
        let _ = self
            .cas()
            .enforce_budget(crate::chunk_cas::CAS_BUDGET_BYTES);
    }

    fn emit_upload(&self, message_id: &str, chat_id: &str, stage: &str, sent: u64, total: u64) {
        self.emit_upload_full(message_id, chat_id, stage, sent, total, 0, 0, stage);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_upload_full(
        &self,
        message_id: &str,
        chat_id: &str,
        stage: &str,
        bytes_sent: u64,
        bytes_total: u64,
        chunks_done: u32,
        chunks_total: u32,
        state: &str,
    ) {
        self.emit(EngineEvent::UploadProgress {
            message_id: message_id.to_string(),
            chat_id: chat_id.to_string(),
            stage: stage.to_string(),
            sent: bytes_sent,
            total: bytes_total,
            bytes_sent,
            bytes_total,
            chunks_done,
            chunks_total,
            state: state.to_string(),
        });
    }

    /// Abort an in-flight media upload. Returns `false` when nothing with this
    /// id is uploading (already finished or never started).
    pub fn cancel_upload(&self, message_id: &str) -> bool {
        match self
            .upload_cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(message_id)
        {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    // -- forwarding -------------------------------------------------------

    /// Re-send a stored message into another chat with a fresh E2E envelope.
    /// `forwarded_from` travels only inside the ciphertext.
    pub async fn forward_message(
        &self,
        message_id: &str,
        target_chat_id: &str,
    ) -> Result<MessageView, EngineError> {
        let me = self.require_me()?;
        let view = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        if view.decrypt_error.is_some() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "нельзя переслать нерасшифрованное сообщение",
                    "Cannot forward an undecrypted message",
                )
                .into(),
            ));
        }
        if view.kind == "call" || view.kind == "system" {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "это сообщение нельзя переслать",
                    "This message cannot be forwarded",
                )
                .into(),
            ));
        }
        let author = match view.forwarded_from.as_deref() {
            Some(name) if !name.is_empty() && name != "Вы" => name.to_owned(),
            _ if view.sender_id == me.id => me.username.clone(),
            _ => {
                self.sender_display_name(&view.chat_id, &view.sender_id)
                    .await
            }
        };

        if view.kind == "media" {
            if view.media_state != "local" {
                return Err(EngineError::Other(
                    crate::i18n::text(
                        "нельзя переслать медиа, которого нет в локальном кэше",
                        "Cannot forward media that is not in the local cache",
                    )
                    .into(),
                ));
            }
            let payload = self.media_payload(message_id)?;
            let b64 = payload.data_b64.ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text("файл недоступен", "File is unavailable").into(),
                )
            })?;
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| {
                    EngineError::Other(format!("{}: {e}", crate::i18n::text("файл", "File")))
                })?;
            let kind: MediaKind = view
                .media_kind
                .as_deref()
                .unwrap_or("file")
                .parse()
                .unwrap_or(MediaKind::File);
            return self
                .send_media_inner(
                    target_chat_id,
                    kind,
                    view.media_name.clone().unwrap_or_default(),
                    payload.mime,
                    bytes,
                    view.media_duration_ms,
                    view.body.as_deref(),
                    Some(&author),
                    None,
                    None,
                    None,
                )
                .await;
        }

        let body = view.body.clone().unwrap_or_default();
        if body.trim().is_empty() {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "сообщение не содержит текста для пересылки",
                    "Message has no text to forward",
                )
                .into(),
            ));
        }
        self.send_text_inner(
            target_chat_id,
            &body,
            None,
            MessageKind::Text,
            Some(&author),
            None,
            None,
        )
        .await
    }

    async fn sender_display_name(&self, chat_id: &str, sender_id: &str) -> String {
        if let Ok(info) = self.chat_e2e_info(chat_id).await {
            if let Some(member) = info.members.into_iter().find(|m| m.user_id == sender_id) {
                return member.username;
            }
        }
        crate::i18n::text("пользователь", "user").to_string()
    }

    // -- avatars / pins ---------------------------------------------------

    fn avatars_dir(&self) -> PathBuf {
        let dir = self.history().dir.join("avatars");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// Fetch an avatar, caching the decoded bytes on disk by content hash so a
    /// re-upload invalidates the old entry automatically.
    pub async fn avatar_bytes(&self, avatar_id: &str, hash: &str) -> Result<Vec<u8>, EngineError> {
        let safe_hash: String = hash
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(40)
            .collect();
        let path = self.avatars_dir().join(format!("{safe_hash}.img"));
        if path.exists() {
            return Ok(std::fs::read(&path)?);
        }
        let resp = self
            .authed(
                self.http
                    .get(self.url(&format!("/api/avatars/{}", urlencoding(avatar_id)))),
            )?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(EngineError::Api {
                code: resp.status().as_u16().to_string(),
                message: crate::i18n::text("не удалось загрузить аватар", "Could not load avatar")
                    .into(),
            });
        }
        let bytes = resp.bytes().await?.to_vec();
        // Best-effort write; if it fails the UI still gets the bytes.
        let _ = std::fs::write(&path, &bytes);
        Ok(bytes)
    }

    /// Avatars are sanitized on the client as well: even when a UI skips its
    /// canvas pipeline, no EXIF/GPS reaches the relay. Falls back to the
    /// original bytes when the payload is not a decodable image.
    fn sanitize_avatar_upload(bytes: Vec<u8>) -> Vec<u8> {
        match messeger_media_sanitize::sanitize_avatar(&bytes) {
            Ok(out) => out.bytes,
            Err(err) => {
                tracing::warn!("avatar sanitize failed ({err}); sending original");
                bytes
            }
        }
    }

    pub async fn upload_my_avatar(
        &self,
        bytes: Vec<u8>,
    ) -> Result<messeger_shared::AvatarUploadResponse, EngineError> {
        let bytes = Self::sanitize_avatar_upload(bytes);
        let resp = self
            .authed(self.http.post(self.url("/api/users/me/avatar")))?
            .header(reqwest::header::CONTENT_TYPE, "image/jpeg")
            .body(bytes)
            .send()
            .await?;
        let out: messeger_shared::AvatarUploadResponse = parse_json(resp).await?;
        self.set_my_avatar_local(Some(out.avatar_id.clone()), Some(out.avatar_hash.clone()));
        self.emit_chats();
        Ok(out)
    }

    pub async fn delete_my_avatar(&self) -> Result<(), EngineError> {
        let resp = self
            .authed(self.http.delete(self.url("/api/users/me/avatar")))?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(EngineError::Api {
                code: resp.status().as_u16().to_string(),
                message: crate::i18n::text("не удалось удалить аватар", "Could not delete avatar")
                    .into(),
            });
        }
        self.set_my_avatar_local(None, None);
        self.emit_chats();
        Ok(())
    }

    /// Keep the cached `me` in sync so the sidebar avatar refreshes without a reload.
    fn set_my_avatar_local(&self, avatar_id: Option<String>, avatar_hash: Option<String>) {
        let updated = {
            let mut guard = self.me.write().unwrap_or_else(|p| p.into_inner());
            guard.as_mut().map(|user| {
                user.avatar_id = avatar_id;
                user.avatar_hash = avatar_hash;
                user.clone()
            })
        };
        if let Some(user) = updated {
            self.emit(EngineEvent::Auth { user });
        }
    }

    pub async fn upload_chat_avatar(
        &self,
        chat_id: &str,
        bytes: Vec<u8>,
    ) -> Result<messeger_shared::AvatarUploadResponse, EngineError> {
        let bytes = Self::sanitize_avatar_upload(bytes);
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{}/avatar", urlencoding(chat_id)))),
            )?
            .header(reqwest::header::CONTENT_TYPE, "image/jpeg")
            .body(bytes)
            .send()
            .await?;
        let out: messeger_shared::AvatarUploadResponse = parse_json(resp).await?;
        // The relay also broadcasts `ChatUpdated`, but updating the local row
        // here makes the new photo appear even before the WS frame is handled
        // (and keeps the list correct if the socket is reconnecting).
        self.db()
            .set_chat_avatar(chat_id, Some(&out.avatar_id), Some(&out.avatar_hash))?;
        self.emit_chats();
        Ok(out)
    }

    pub async fn delete_chat_avatar(&self, chat_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/chats/{}/avatar", urlencoding(chat_id)))),
            )?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(EngineError::Api {
                code: resp.status().as_u16().to_string(),
                message: crate::i18n::text("не удалось удалить аватар", "Could not delete avatar")
                    .into(),
            });
        }
        self.db().set_chat_avatar(chat_id, None, None)?;
        self.emit_chats();
        Ok(())
    }

    pub async fn pin_message(&self, chat_id: &str, message_id: &str) -> Result<(), EngineError> {
        let body = serde_json::json!({ "message_id": message_id });
        let resp = self
            .authed(
                self.http
                    .post(self.url(&format!("/api/chats/{}/pin", urlencoding(chat_id)))),
            )?
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(response_error(resp).await);
        }
        self.db().set_pinned_message(chat_id, Some(message_id))?;
        self.emit_chats();
        Ok(())
    }

    pub async fn unpin_message(&self, chat_id: &str) -> Result<(), EngineError> {
        let resp = self
            .authed(
                self.http
                    .delete(self.url(&format!("/api/chats/{}/pin", urlencoding(chat_id)))),
            )?
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(response_error(resp).await);
        }
        self.db().set_pinned_message(chat_id, None)?;
        self.emit_chats();
        Ok(())
    }

    // -- local mute / drafts ---------------------------------------------

    pub fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<ChatView, EngineError> {
        self.db().set_chat_muted(chat_id, muted)?;
        let chat = self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })?;
        self.emit_chats();
        Ok(chat)
    }

    pub fn set_chat_draft(&self, chat_id: &str, draft: Option<&str>) -> Result<(), EngineError> {
        let cleaned = draft.map(str::trim).filter(|d| !d.is_empty());
        self.db().set_chat_draft(chat_id, cleaned)?;
        Ok(())
    }

    /// Pin/unpin a chat at the top of the sidebar (per device).
    pub fn set_chat_pinned_chat(
        &self,
        chat_id: &str,
        pinned: bool,
    ) -> Result<ChatView, EngineError> {
        self.db().set_chat_pinned_chat(chat_id, pinned)?;
        let chat = self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })?;
        self.emit_chats();
        Ok(chat)
    }

    /// Hide/unhide a chat in the “Archive” filter (per device).
    pub fn set_chat_archived(
        &self,
        chat_id: &str,
        archived: bool,
    ) -> Result<ChatView, EngineError> {
        self.db().set_chat_archived(chat_id, archived)?;
        let chat = self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })?;
        self.emit_chats();
        Ok(chat)
    }

    /// “Пометить как непрочитанное” and its read counterpart. Purely local: the
    /// blue dot is a personal reminder, not a read receipt for the peer.
    pub fn set_chat_marked_unread(
        &self,
        chat_id: &str,
        unread: bool,
    ) -> Result<ChatView, EngineError> {
        self.db().set_chat_marked_unread(chat_id, unread)?;
        let chat = self.db().chat(chat_id)?.ok_or_else(|| {
            EngineError::Other(crate::i18n::text("чат не найден", "Chat not found").into())
        })?;
        self.emit_chats();
        Ok(chat)
    }

    /// “Очистить историю”: drop local rows, cached media and search documents,
    /// but keep the chat and its cursor so catch-up cannot fetch them back. The
    /// effective boundary is mirrored to the account's other devices best-effort;
    /// the local wipe never waits for the relay.
    pub fn clear_chat_history(&self, chat_id: &str) -> Result<(), EngineError> {
        self.cache().remove_for_chat(chat_id)?;
        let boundary = self.db().clear_chat_history(chat_id)?;
        let _ = self.send_client_event(ClientEvent::ClearChatHistory {
            chat_id: chat_id.to_string(),
            cleared_before_seq: boundary,
        });
        self.emit(EngineEvent::ChatHistoryUpdated {
            chat_id: chat_id.to_string(),
        });
        self.emit_chats();
        self.emit_storage();
        Ok(())
    }

    /// Apply a higher “clear history” boundary learned from another device (chat
    /// snapshot or `ChatHistoryCleared`). Monotonic: a lower boundary is ignored,
    /// and newer messages above the boundary survive.
    fn apply_cleared_before_seq(&self, chat_id: &str, boundary: i64) -> Result<bool, EngineError> {
        let current = self
            .db()
            .chat(chat_id)?
            .map(|chat| chat.cleared_before_seq)
            .unwrap_or(0);
        if boundary <= current {
            return Ok(false);
        }
        let removed = self.db().clear_chat_history_until(chat_id, boundary)?;
        for message_id in &removed {
            let _ = self.cache().remove_for_message(message_id);
        }
        self.emit(EngineEvent::ChatHistoryUpdated {
            chat_id: chat_id.to_string(),
        });
        self.emit_chats();
        self.emit_storage();
        Ok(true)
    }

    /// “Удалить чат” in a direct chat: wipe the local history and hide the row.
    /// The relay is untouched; a new incoming message brings the chat back.
    pub fn delete_chat_local(&self, chat_id: &str) -> Result<(), EngineError> {
        self.cache().remove_for_chat(chat_id)?;
        self.db().clear_chat_history(chat_id)?;
        self.db().hide_chat(chat_id)?;
        self.emit(EngineEvent::ChatRemoved {
            chat_id: chat_id.to_string(),
        });
        self.emit_chats();
        self.emit_storage();
        Ok(())
    }

    // -- cache / storage --------------------------------------------------

    pub fn storage_stats(&self) -> Result<StorageStats, EngineError> {
        Ok(self.cache().stats()?)
    }

    pub fn set_cache_limit(&self, requested: u64) -> Result<StorageStats, EngineError> {
        let (limit, report) = self.cache().set_limit(requested)?;
        self.log(crate::i18n::format_text(
            "лимит кэша: {} (вытеснено файлов: {}, освобождено {})",
            "Cache limit: {} ({} files evicted, {} freed)",
            &[
                &messeger_shared::format_bytes(limit),
                &report.evicted.len().to_string(),
                &messeger_shared::format_bytes(report.bytes_freed),
            ],
        ));
        let stats = self.cache().stats()?;
        self.emit(EngineEvent::Storage(stats.clone()));
        Ok(stats)
    }

    pub fn clear_cache(&self) -> Result<StorageStats, EngineError> {
        let ids = self.cache().clear_all()?;
        self.log(crate::i18n::format_text(
            "кэш очищен: {} файлов",
            "Cache cleared: {} files",
            &[&ids.len().to_string()],
        ));
        let stats = self.cache().stats()?;
        self.emit(EngineEvent::Storage(stats.clone()));
        Ok(stats)
    }

    /// Selective cleanup: one chat or all, selected media types, and an explicit
    /// opt-in for protected files.
    pub fn clear_cache_filtered(
        &self,
        chat_id: Option<String>,
        types: Vec<String>,
        include_protected: bool,
    ) -> Result<StorageStats, EngineError> {
        let report = self
            .cache()
            .clear_filtered(chat_id.as_deref(), &types, include_protected)?;
        let protected_status = if include_protected {
            crate::i18n::text("тоже удалены", "also removed")
        } else {
            crate::i18n::text("сохранены", "retained")
        };
        self.log(crate::i18n::format_text(
            "выборочная очистка: {} файлов, {} · защищённые {}",
            "Selective cleanup: {} files, {} · protected files {}",
            &[
                &report.evicted.len().to_string(),
                &messeger_shared::format_bytes(report.bytes_freed),
                protected_status,
            ],
        ));
        let stats = self.cache().stats()?;
        self.emit(EngineEvent::Storage(stats.clone()));
        Ok(stats)
    }

    /// Protect/unprotect the cached file of a message.
    pub fn set_media_protected(
        &self,
        message_id: &str,
        protected: bool,
    ) -> Result<StorageStats, EngineError> {
        let view = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        let media_id = view.media_id.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("у сообщения нет медиа", "Message has no media").into(),
            )
        })?;
        if !self.cache().set_protected(&media_id, protected)? {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "медиа ещё не сохранено в кэше",
                    "Media has not been saved to the cache yet",
                )
                .into(),
            ));
        }
        let stats = self.cache().stats()?;
        self.emit(EngineEvent::Storage(stats.clone()));
        Ok(stats)
    }

    pub fn auto_download_max_bytes(&self) -> u64 {
        self.db()
            .get_setting(SETTING_AUTO_DOWNLOAD)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_AUTO_DOWNLOAD_MAX_BYTES)
    }

    /// `0` means “manual only”. Returns the stored value.
    pub fn set_auto_download_max_bytes(&self, bytes: u64) -> Result<u64, EngineError> {
        let allowed = messeger_shared::AUTO_DOWNLOAD_STEPS.contains(&bytes);
        let value = if allowed {
            bytes
        } else if bytes == 0 {
            0
        } else {
            // Snap to the nearest allowed step below the request.
            messeger_shared::AUTO_DOWNLOAD_STEPS
                .iter()
                .copied()
                .filter(|step| *step <= bytes)
                .max()
                .unwrap_or(0)
        };
        self.db()
            .set_setting(SETTING_AUTO_DOWNLOAD, &value.to_string())?;
        Ok(value)
    }

    /// Manually fetch a blob that was deferred by the auto-download threshold.
    pub async fn download_deferred_media(
        &self,
        message_id: &str,
    ) -> Result<MediaPayload, EngineError> {
        self.download_deferred_media_meta(message_id).await?;
        self.media_payload(message_id)
    }

    /// The shell loads the cached bytes separately over raw IPC.
    pub async fn download_deferred_media_meta(
        &self,
        message_id: &str,
    ) -> Result<MediaPayload, EngineError> {
        let (base, token, history) = self.session_parts()?;
        let view = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        let media_id = view.media_id.clone().ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("у сообщения нет медиа", "Message has no media").into(),
            )
        })?;
        if view.media_state == "local" || view.media_state == "expired" {
            return self.media_payload_meta(message_id);
        }
        let kind: MediaKind = view
            .media_kind
            .as_deref()
            .unwrap_or("file")
            .parse()
            .unwrap_or(MediaKind::File);
        let media = MediaInfo {
            media_id,
            kind,
            mime: view.media_mime.clone().unwrap_or_default(),
            size_bytes: view.media_size.unwrap_or(0),
            sha256: String::new(),
            width: None,
            height: None,
            duration_ms: view.media_duration_ms,
        };
        let me = self.require_me()?;
        let payload = match self.db().message_envelope(message_id)? {
            Some(raw) => {
                let envelope: messeger_shared::E2eEnvelope =
                    serde_json::from_str(&raw).map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("E2E-конверт", "E2E envelope")
                        ))
                    })?;
                let device_id = self.device_id();
                let bytes =
                    match self
                        .identity()
                        .decrypt(&envelope, &view.chat_id, &me.id, &device_id)
                    {
                        Err(CryptoError::NoWrappedKey) => decrypt_with_escrow(
                            &self.db(),
                            &envelope,
                            &view.chat_id,
                            &me.id,
                            &device_id,
                        )
                        .unwrap_or(Err(CryptoError::NoWrappedKey))?,
                        other => other?,
                    };
                Some(
                    serde_json::from_slice::<MessagePayload>(&bytes).map_err(|e| {
                        EngineError::Other(format!(
                            "{}: {e}",
                            crate::i18n::text("пакет E2E", "E2E payload")
                        ))
                    })?,
                )
            }
            None => None,
        };
        let mut last_emit = std::time::Instant::now();
        let mut last_percent = u64::MAX;
        let mut progress = |received: u64, total: u64| {
            let percent = received.saturating_mul(100).checked_div(total).unwrap_or(0);
            if last_emit.elapsed() < Duration::from_millis(100) && percent == last_percent {
                return;
            }
            last_emit = std::time::Instant::now();
            last_percent = percent;
            emit_file_progress(
                &self.events,
                message_id,
                &view.chat_id,
                FileProgress {
                    stage: "downloading",
                    received,
                    total,
                    saved: None,
                    error: None,
                },
            );
        };
        store_incoming(
            &self.http,
            &base,
            &token,
            &history.db,
            &history.cache,
            &self.events,
            &media,
            message_id,
            &view.chat_id,
            payload.as_ref(),
            Some(&mut progress),
        )
        .await?;
        self.emit_message(message_id);
        self.media_payload_meta(message_id)
    }

    /// Status/metadata of a media message without the (potentially huge)
    /// payload. The desktop shell fetches the bytes through [`Self::media_bytes`]
    /// as a raw `ArrayBuffer`, so only the web build still uses base64.
    pub fn media_payload_meta(&self, message_id: &str) -> Result<MediaPayload, EngineError> {
        if let Some(row) = self.cache().meta_by_message(message_id)? {
            return Ok(MediaPayload {
                status: "local".into(),
                mime: row.mime,
                size_bytes: row.size_bytes,
                data_b64: None,
            });
        }
        if let Some(view) = self.db().message(message_id)? {
            let status = match view.media_state.as_str() {
                "evicted" => "evicted",
                "deferred" => "deferred",
                "expired" => "expired",
                _ => "missing",
            };
            return Ok(MediaPayload {
                status: status.into(),
                mime: view.media_mime.unwrap_or_default(),
                size_bytes: view.media_size.unwrap_or(0),
                data_b64: None,
            });
        }
        Ok(MediaPayload {
            status: "missing".into(),
            mime: String::new(),
            size_bytes: 0,
            data_b64: None,
        })
    }

    /// Raw decrypted bytes of a cached file, or `None` when it is not on disk.
    pub fn media_bytes(&self, message_id: &str) -> Result<Option<Vec<u8>>, EngineError> {
        Ok(self
            .cache()
            .read_by_message(message_id)?
            .map(|(bytes, _)| bytes))
    }

    /// Base64 payload kept for the browser engine and older callers.
    pub fn media_payload(&self, message_id: &str) -> Result<MediaPayload, EngineError> {
        let mut payload = self.media_payload_meta(message_id)?;
        if payload.status == "local" {
            match self.media_bytes(message_id)? {
                Some(bytes) => {
                    use base64::Engine as _;
                    payload.data_b64 =
                        Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                }
                None => payload.status = "missing".into(),
            }
        }
        Ok(payload)
    }

    /// Stage 2D: the decrypted thumbnail of a message, when it is on disk.
    ///
    /// Previews live outside the evictable media cache, so they remain readable
    /// after the original was evicted or the cache was cleared.
    pub fn preview_payload(&self, message_id: &str) -> Result<MediaPayload, EngineError> {
        let Some(row) = self.db().media_preview(message_id)? else {
            return Ok(MediaPayload {
                status: "missing".into(),
                mime: String::new(),
                size_bytes: 0,
                data_b64: None,
            });
        };
        let Some(bytes) = self.cache().preview_bytes(&row.preview_media_id, &row.mime) else {
            return Ok(MediaPayload {
                status: "missing".into(),
                mime: row.mime,
                size_bytes: row.size_bytes,
                data_b64: None,
            });
        };
        use base64::Engine as _;
        Ok(MediaPayload {
            status: "local".into(),
            mime: row.mime,
            size_bytes: bytes.len() as i64,
            data_b64: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
        })
    }

    /// Fetch an encrypted preview that is not on this device (lazy repair after
    /// a storage wipe). Old messages without preview fields return `missing`.
    pub async fn download_media_preview(
        &self,
        message_id: &str,
    ) -> Result<MediaPayload, EngineError> {
        let (base, token, history) = self.session_parts()?;
        if let Ok(local) = self.preview_payload(message_id) {
            if local.status == "local" {
                return Ok(local);
            }
        }
        let Some(raw) = self.db().message_envelope(message_id)? else {
            return self.preview_payload(message_id);
        };
        let view = self.db().message(message_id)?.ok_or_else(|| {
            EngineError::Other(
                crate::i18n::text("сообщение не найдено", "Message not found").into(),
            )
        })?;
        let envelope: messeger_shared::E2eEnvelope = serde_json::from_str(&raw).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("E2E-конверт", "E2E envelope")
            ))
        })?;
        let me = self.require_me()?;
        let device_id = self.device_id();
        let bytes = match self
            .identity()
            .decrypt(&envelope, &view.chat_id, &me.id, &device_id)
        {
            Err(CryptoError::NoWrappedKey) => {
                decrypt_with_escrow(&self.db(), &envelope, &view.chat_id, &me.id, &device_id)
                    .unwrap_or(Err(CryptoError::NoWrappedKey))?
            }
            other => other?,
        };
        let payload: MessagePayload = serde_json::from_slice(&bytes).map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("пакет E2E", "E2E payload")
            ))
        })?;
        ensure_preview_cached(
            &self.http,
            &base,
            &token,
            &history.db,
            &history.cache,
            message_id,
            &payload,
        )
        .await?;
        self.preview_payload(message_id)
    }

    /// Fold the SQLite write-ahead log back into the database (tray/exit/idle).
    pub fn checkpoint_db(&self) {
        if let Err(error) = self.db().checkpoint_wal() {
            tracing::warn!("wal checkpoint failed: {error}");
        }
    }

    fn emit_chats(&self) {
        if let Ok(chats) = self.db().list_chats() {
            self.emit(EngineEvent::Chats(chats));
        }
    }

    fn emit_storage(&self) {
        if let Ok(stats) = self.cache().stats() {
            self.emit(EngineEvent::Storage(stats));
        }
    }

    fn emit_message(&self, id: &str) {
        if let Ok(Some(view)) = self.message(id) {
            self.emit(EngineEvent::Message(Box::new(view)));
        }
    }

    // -- websocket --------------------------------------------------------

    /// Snapshot of the live WebSocket status. The UI reads this after
    /// `restore_session` because the `Connection` event may have been emitted
    /// before the freshly rebuilt cold-tray window attached its listener.
    pub fn connection_state(&self) -> ConnectionState {
        if !self.alive.load(Ordering::SeqCst) {
            return ConnectionState::Disconnected;
        }
        ConnectionState::from_u8(self.ws_state.load(Ordering::SeqCst))
    }

    pub fn start_ws(&self) {
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let Some(token) = self.token() else {
            self.stop_ws();
            return;
        };
        let Some(me) = self.current_user() else {
            self.stop_ws();
            return;
        };
        let wanted = WsSessionKey {
            token: token.clone(),
            user_id: me.id.clone(),
            device_id: self.device_id(),
        };
        let existing = self
            .ws_session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let task_finished = match self
            .ws_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            Some(handle) => handle.is_finished(),
            None => true,
        };
        if ws_worker_is_reusable(
            self.alive.load(Ordering::SeqCst),
            task_finished,
            existing.as_ref(),
            &wanted,
        ) {
            debug!("[ws] keeping the live socket for this session");
            // A window rebuilt from the cold tray missed the original
            // `Connection` frame. Replay the current status into the bus.
            let state = self.connection_state();
            let _ = self.events.send(EngineEvent::Connection {
                online: state.is_online(),
            });
            return;
        }

        self.stop_ws();
        self.alive.store(true, Ordering::SeqCst);
        self.ws_state
            .store(ConnectionState::Connecting.as_u8(), Ordering::SeqCst);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *self.ws_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
        let worker = WsWorker {
            root: self.identity_root(),
            lan_active: self.lan_active.clone(),
            prepared: None,
            base: self.server_url(),
            token,
            db: self.db(),
            cache: self.cache(),
            identity: self.identity(),
            http: self.http.clone(),
            events: self.events.clone(),
            me_id: me.id,
            device_id: wanted.device_id.clone(),
            state: self.ws_state.clone(),
            alive: self.alive.clone(),
            active_chat: self.active_chat.clone(),
            window_focused: self.window_focused.clone(),
            presence: self.presence.clone(),
            device_key_published: self.device_key_published.clone(),
            current_call: self.current_call.clone(),
            audio: self.audio.clone(),
            auto_sync_sent: HashSet::new(),
            catch_up: tokio::task::JoinSet::new(),
            rx,
        };
        let handle = tokio::spawn(worker.run());
        *self.ws_task.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
        *self.ws_session.lock().unwrap_or_else(|p| p.into_inner()) = Some(wanted);
    }

    pub fn stop_ws(&self) {
        self.lan_active.store(false, Ordering::SeqCst);
        self.alive.store(false, Ordering::SeqCst);
        *self.ws_session.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *self.ws_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(handle) = self
            .ws_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
        self.ws_state
            .store(ConnectionState::Disconnected.as_u8(), Ordering::SeqCst);
    }

    pub fn shutdown(&self) {
        self.stop_ws();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(task) = self
            .history_pull
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            task.abort();
        }
        self.alive.store(false, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Networking helpers shared by the engine and the WS worker
// ---------------------------------------------------------------------------

async fn read_json_bytes(
    resp: crate::http::Response,
) -> Result<(reqwest::StatusCode, Vec<u8>), EngineError> {
    let status = resp.status();
    let bytes = resp.bytes().await?;
    Ok((status, bytes.to_vec()))
}

/// Build an `EngineError::Api` from an already-read body.
fn api_error_from(bytes: Vec<u8>, status: reqwest::StatusCode) -> EngineError {
    let body = serde_json::from_slice::<ApiErrorBody>(&bytes).ok();
    let code = status.as_u16();
    // The UI localizes the HTTP marker. Never forward a proxy response body.
    let message = body
        .as_ref()
        .filter(|err| !matches!(code, 413 | 502..=504) && !err.message.contains('<'))
        .map_or_else(|| format!("HTTP {code}"), |err| err.message.clone());
    EngineError::Api {
        code: body.map_or_else(|| code.to_string(), |err| err.code),
        message,
    }
}

async fn response_error(resp: crate::http::Response) -> EngineError {
    let status = resp.status();
    api_error_from(resp.bytes().await.unwrap_or_default().to_vec(), status)
}

async fn parse_json<T: serde::de::DeserializeOwned>(
    resp: crate::http::Response,
) -> Result<T, EngineError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json::<T>().await?);
    }
    Err(response_error(resp).await)
}

/// Minimal path-segment encoder (chat/avatar ids are UUIDs in practice).
fn urlencoding(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn endpoint(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

fn update_checksum(value: &str) -> Result<&str, EngineError> {
    let value = value.trim();
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(EngineError::Other(
            crate::i18n::text(
                "недопустимая контрольная сумма обновления",
                "Invalid update checksum",
            )
            .into(),
        ));
    }
    Ok(value)
}

fn release_network_error(error: reqwest::Error) -> EngineError {
    EngineError::Other(if error.is_timeout() {
        crate::i18n::text(
            "истекло время ожидания ответа ленты обновлений",
            "Timed out waiting for the update feed",
        )
        .into()
    } else {
        format!(
            "{}: {}",
            crate::i18n::text(
                "нет связи с лентой обновлений",
                "Could not reach update feed"
            ),
            error.without_url()
        )
    })
}

async fn fetch_release_file(
    client: &reqwest::Client,
    url: reqwest::Url,
    limit: usize,
) -> Result<Vec<u8>, EngineError> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(release_network_error)?;
    if !resp.status().is_success() {
        return Err(EngineError::Other(crate::i18n::format_text(
            "лента обновлений ответила HTTP {}",
            "Update feed returned HTTP {}",
            &[&resp.status().to_string()],
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(release_network_error)? {
        if bytes.len() + chunk.len() > limit {
            return Err(EngineError::Other(
                crate::i18n::text(
                    "файл ленты обновлений слишком большой",
                    "Update feed file is too large",
                )
                .into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn verify_update_manifest(
    manifest: &[u8],
    sums: &[u8],
    signature: &str,
    public_key: &str,
) -> Result<(), EngineError> {
    messeger_crypto::verify_identity_signature(public_key, sums, signature).map_err(|_| {
        EngineError::Other(
            crate::i18n::text(
                "недействительная подпись списка контрольных сумм",
                "Invalid checksum-list signature",
            )
            .into(),
        )
    })?;
    let list = std::str::from_utf8(sums).map_err(|_| {
        EngineError::Other(
            crate::i18n::text(
                "повреждён список контрольных сумм",
                "Checksum list is corrupted",
            )
            .into(),
        )
    })?;
    let mut hashes = list
        .lines()
        .filter_map(|line| line.strip_suffix("  latest.json"));
    let digest = hex::encode(Sha256::digest(manifest));
    if !hashes
        .next()
        .is_some_and(|hash| hash.eq_ignore_ascii_case(&digest))
        || hashes.next().is_some()
    {
        return Err(EngineError::Other(
            crate::i18n::text(
                "контрольная сумма latest.json отсутствует или не совпадает",
                "Checksum for latest.json is missing or does not match",
            )
            .into(),
        ));
    }
    Ok(())
}

fn update_client(timeout: Duration) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() <= 10
                && url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
}

pub(crate) fn ws_base(http_base: &str) -> String {
    let http_base = http_base.trim_end_matches('/');
    if let Some(rest) = http_base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        http_base.to_string()
    }
}

/// Dial the ordinary WSS 443 socket (the fallback and the only web transport).
async fn dial_https_ws(url: &str) -> Result<HttpsWs, EngineError> {
    crate::node_url::transport_url(url, true)?;
    let (socket, _) =
        tokio::time::timeout(WS_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(url))
            .await
            .map_err(|_| {
                EngineError::Other(
                    crate::i18n::text(
                        "истекло время подключения WebSocket",
                        "WebSocket connection timed out",
                    )
                    .into(),
                )
            })?
            .map_err(|error| EngineError::Other(format!("ws connect: {error}")))?;
    Ok(socket)
}

/// Public `/api/server-info` lookup for the login screen (before any token).
pub async fn fetch_server_info(server_url: &str) -> Result<ServerInfoResponse, EngineError> {
    crate::node_url::node_base(server_url)?;
    let http = crate::http::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = http
        .get(format!(
            "{}/api/server-info",
            server_url.trim_end_matches('/')
        ))
        .send()
        .await?;
    parse_json(resp).await
}

/// Brute-force a first-contact stamp on a blocking thread so the UI keeps
/// responding. Difficulty is leading zero bits of BLAKE3 over the canonical
/// `sender|recipient|timestamp|nonce` string (about 0.5–1.5 s at 19 bits).
async fn solve_pow(params: PowParamsResponse, timestamp: i64) -> Result<PowStamp, EngineError> {
    tokio::task::spawn_blocking(move || {
        let required = params.difficulty_bits.clamp(1, 32);
        let mut attempt: u64 = 0;
        loop {
            let nonce = format!("{attempt:x}");
            let payload = PowStamp::payload(&params.sender, &params.recipient, timestamp, &nonce);
            let digest = blake3::hash(payload.as_bytes());
            if leading_zero_bits(digest.as_bytes()) >= required {
                return PowStamp {
                    nonce,
                    difficulty: required,
                    timestamp,
                };
            }
            attempt += 1;
        }
    })
    .await
    .map_err(|error| {
        EngineError::Other(format!(
            "{}: {error}",
            crate::i18n::text("проверка доказательства работы", "Proof-of-work check")
        ))
    })
}

fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0u32;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
            continue;
        }
        bits += byte.leading_zeros();
        break;
    }
    bits
}

/// A message needs a newer build when a peer introduced an unknown kind, a
/// newer E2E envelope version, or explicitly raised `min_protocol_version`
/// inside the (already decrypted) payload.
fn message_requires_update(
    kind: MessageKind,
    e2e_version: Option<u32>,
    payload: Option<&MessagePayload>,
) -> bool {
    kind == MessageKind::Unknown
        || e2e_version.map(|v| v > E2E_VERSION).unwrap_or(false)
        || payload
            .and_then(|p| p.min_protocol_version)
            .map(|v| v > PROTOCOL_VERSION)
            .unwrap_or(false)
}

/// Local settings holding the account's escrowed identity (normal privacy
/// mode). It is only a read-side fallback for old history: this device keeps
/// its own `device_id` and key pair for everything new.
const SETTING_ESCROW_DEVICE_ID: &str = "escrow_device_id";
const SETTING_ESCROW_SECRET: &str = "escrow_identity_secret";
const SETTING_RECOVERY_HISTORY: &str = "recovery_history";

/// Try the escrowed identity. `None` when no usable escrow is stored or it is
/// this very device (nothing new to try).
fn decrypt_with_escrow(
    db: &ClientDb,
    envelope: &messeger_shared::E2eEnvelope,
    chat_id: &str,
    me_id: &str,
    device_id: &str,
) -> Option<Result<Vec<u8>, CryptoError>> {
    let mut candidates = Vec::<RecoveryHistoryDevice>::new();
    if let Ok(Some(id)) = db.get_setting(SETTING_ESCROW_DEVICE_ID) {
        if !id.trim().is_empty() && id != device_id {
            if let Ok(Some(secret)) = db.get_setting(SETTING_ESCROW_SECRET) {
                candidates.push(RecoveryHistoryDevice {
                    device_id: id,
                    identity_secret: secret,
                });
            }
        }
    }
    if let Ok(Some(serialized)) = db.get_setting(SETTING_RECOVERY_HISTORY) {
        if let Ok(history) =
            serde_json::from_str::<Vec<RecoveryHistoryDevice>>(&Zeroizing::new(serialized))
        {
            for item in history {
                if !item.device_id.trim().is_empty()
                    && item.device_id != device_id
                    && !candidates.iter().any(|d| d.device_id == item.device_id)
                {
                    candidates.push(item);
                }
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let mut last = CryptoError::NoWrappedKey;
    for candidate in candidates {
        let identity = crate::crypto::IdentityKeys::from_secret_b64(&candidate.identity_secret);
        let Ok(identity) = identity else { continue };
        match identity.decrypt(envelope, chat_id, me_id, &candidate.device_id) {
            Ok(plaintext) => return Some(Ok(plaintext)),
            Err(CryptoError::NoWrappedKey) => last = CryptoError::NoWrappedKey,
            Err(error) => return Some(Err(error)),
        }
    }
    Some(Err(last))
}

/// Remove one locally stored row because the relay reported a tombstone.
///
/// Returns `true` when a row actually existed, so a repeated frame (the author
/// receives their own live deletion) never double-counts. Unread is only
/// decremented for an unread incoming feed message: channel comments never
/// raised the badge, and the badge never goes below zero.
fn apply_tombstone(
    db: &ClientDb,
    cache: &MediaCache,
    me_id: &str,
    chat_id: &str,
    message_id: &str,
    thread_root_id: Option<&str>,
) -> Result<bool, EngineError> {
    let existing = db.message(message_id)?;
    cache.remove_for_message(message_id)?;
    db.delete_message_local(message_id)?;
    if let Some(view) = &existing {
        let is_comment = thread_root_id.is_some() || view.thread_root_id.is_some();
        if view.sender_id != me_id && !is_comment {
            db.decrement_unread(chat_id)?;
        }
    }
    db.recompute_chat_tail(chat_id)?;
    Ok(existing.is_some())
}

/// Page through `GET /api/chats/:id/deletions?after=<cursor>` and apply every
/// tombstone the relay has, oldest first. Returns how many local rows changed.
#[allow(clippy::too_many_arguments)]
async fn fetch_deletions(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    me_id: &str,
    chat_id: &str,
    cancel: SwitchCancel<'_>,
) -> Result<usize, EngineError> {
    const DELETE_PAGE: i64 = 500;
    let url = format!(
        "{}/api/chats/{}/deletions",
        base.trim_end_matches('/'),
        chat_id
    );
    let mut cursor = db.chat_deleted_cursor(chat_id)?;
    let mut applied = 0usize;
    for _ in 0..SYNC_MAX_PAGES {
        // Stop between pages when the user has already opened another chat.
        if switch_cancelled(cancel) {
            break;
        }
        let resp = http
            .get(&url)
            .bearer_auth(token)
            .query(&[
                ("after", cursor.to_string()),
                ("limit", DELETE_PAGE.to_string()),
            ])
            .send()
            .await?;
        let tombstones: Vec<MessageDeletionDto> = parse_json(resp).await?;
        let page_len = tombstones.len();
        for tombstone in &tombstones {
            cursor = cursor.max(tombstone.deleted_at);
            if apply_tombstone(
                db,
                cache,
                me_id,
                chat_id,
                &tombstone.message_id,
                tombstone.thread_root_id.as_deref(),
            )? {
                applied += 1;
            }
        }
        db.set_chat_deleted_cursor(chat_id, cursor)?;
        if page_len < DELETE_PAGE as usize {
            break;
        }
    }
    Ok(applied)
}

/// Page through `GET /api/messages?after_seq=` until the relay has nothing
/// newer and ingest every message. A single request is capped by the server,
/// so a device that was offline for long would otherwise miss the tail.
/// Returns the number of messages fetched.
#[allow(clippy::too_many_arguments)]
async fn fetch_chat_after(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    events: &broadcast::Sender<EngineEvent>,
    identity: &crate::crypto::IdentityKeys,
    me_id: &str,
    device_id: &str,
    chat_id: &str,
    mut after: i64,
    cancel: SwitchCancel<'_>,
) -> Result<usize, EngineError> {
    let url = format!("{}/api/messages", base.trim_end_matches('/'));
    let mut total = 0usize;
    for _ in 0..SYNC_MAX_PAGES {
        // A newer chat switch makes this catch-up obsolete; leave the remaining
        // pages for the next open instead of writing them into the background.
        if switch_cancelled(cancel) {
            break;
        }
        let resp = http
            .get(&url)
            .bearer_auth(token)
            .query(&[
                ("chat_id", chat_id.to_string()),
                ("after_seq", after.to_string()),
                ("limit", SYNC_PAGE.to_string()),
            ])
            .send()
            .await?;
        let messages: Vec<MessageDto> = parse_json(resp).await?;
        let page_len = messages.len();
        total += page_len;
        for msg in &messages {
            after = after.max(msg.seq);
            ingest_message(
                http, base, token, db, cache, events, identity, me_id, device_id, msg,
            )
            .await?;
        }
        if page_len > 0 {
            db.advance_history_cursor(chat_id, after)?;
        }
        if page_len < SYNC_PAGE as usize {
            break;
        }
    }
    Ok(total)
}

// An unsigned hint can only disable legacy delivery. Only the unlocked vault
// may install a transition after checking every signature and pinned device.
async fn discover_locked_chats(http: &HttpClient, base: &str, token: &str, db: &ClientDb) {
    db.ratchet_sync.notify_one();
    if db
        .ratchet
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .upgrade()
        .is_some()
    {
        return;
    }
    let Ok(response) = http
        .get(format!("{}/api/e2ee/heads", base.trim_end_matches('/')))
        .bearer_auth(token)
        .send()
        .await
    else {
        return;
    };
    if !response.status().is_success() {
        return;
    }
    let Ok(heads) = response
        .json::<std::collections::BTreeMap<String, String>>()
        .await
    else {
        return;
    };
    let conn = db.conn();
    for chat in heads.keys() {
        let _=conn.execute("UPDATE chats SET crypto_mode='ratchet3' WHERE id=? AND kind IN ('direct','group') AND is_official=0 AND is_channel=0",[chat]);
    }
}

/// Reconnect catch-up: refresh the chat list and pull every message the relay
/// stored while the socket was down. `NewMessage` frames are fire-and-forget;
/// without this pass anything sent during a blip (or while a phone slept) only
/// appeared after a full re-login.
#[allow(clippy::too_many_arguments)]
async fn catch_up_all(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    events: &broadcast::Sender<EngineEvent>,
    identity: &crate::crypto::IdentityKeys,
    me_id: &str,
    device_id: &str,
) -> Result<usize, EngineError> {
    let resp = http
        .get(format!("{}/api/chats", base.trim_end_matches('/')))
        .bearer_auth(token)
        .send()
        .await?;
    let chats: Vec<ChatDto> = parse_json(resp).await?;
    for chat in &chats {
        db.upsert_chat(chat)?;
        if chat.cleared_before_seq > 0 {
            let current = db
                .chat(&chat.id)?
                .map(|row| row.cleared_before_seq)
                .unwrap_or(0);
            if chat.cleared_before_seq > current {
                if let Ok(removed) = db.clear_chat_history_until(&chat.id, chat.cleared_before_seq)
                {
                    for message_id in &removed {
                        let _ = cache.remove_for_message(message_id);
                    }
                    let _ = events.send(EngineEvent::ChatHistoryUpdated {
                        chat_id: chat.id.clone(),
                    });
                }
            }
        }
    }
    discover_locked_chats(http, base, token, db).await;
    let mut fetched = 0usize;
    for chat in &chats {
        match fetch_deletions(http, base, token, db, cache, me_id, &chat.id, None).await {
            Ok(0) => {}
            Ok(_) => {
                let _ = events.send(EngineEvent::ChatHistoryUpdated {
                    chat_id: chat.id.clone(),
                });
            }
            Err(e) => debug!("catch-up deletions {} failed: {e}", chat.id),
        }
        let after = db.history_cursor(&chat.id)?;
        match fetch_chat_after(
            http, base, token, db, cache, events, identity, me_id, device_id, &chat.id, after, None,
        )
        .await
        {
            Ok(0) => {}
            Ok(n) => {
                fetched += n;
                let _ = events.send(EngineEvent::ChatHistoryUpdated {
                    chat_id: chat.id.clone(),
                });
            }
            Err(e) => debug!("catch-up {} failed: {e}", chat.id),
        }
    }
    if let Ok(list) = db.list_chats() {
        let _ = events.send(EngineEvent::Chats(list));
    }
    Ok(fetched)
}

#[allow(clippy::too_many_arguments)]
async fn ingest_message(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    events: &broadcast::Sender<EngineEvent>,
    identity: &crate::crypto::IdentityKeys,
    me_id: &str,
    device_id: &str,
    msg: &MessageDto,
) -> Result<(), EngineError> {
    let mut decrypted_body: Option<String> = None;
    let mut decrypt_error: Option<String> = None;
    let mut payload: Option<MessagePayload> = None;

    if let Some(envelope) = &msg.e2e {
        // A newer envelope cannot be decrypted by this build: keep the row so
        // the UI can offer an update instead of reporting tampered data.
        if envelope.e2e_version <= E2E_VERSION {
            let attempt = match identity.decrypt(envelope, &msg.chat_id, me_id, device_id) {
                // A fresh device has no wrapped key for history written before it
                // existed; the account escrow (oldest device identity) may have.
                Err(CryptoError::NoWrappedKey) => {
                    decrypt_with_escrow(db, envelope, &msg.chat_id, me_id, device_id)
                        .unwrap_or(Err(CryptoError::NoWrappedKey))
                }
                other => other,
            };
            match attempt {
                Ok(bytes) => match serde_json::from_slice::<MessagePayload>(&bytes) {
                    Ok(parsed) => {
                        decrypted_body = Some(parsed.body.clone());
                        payload = Some(parsed);
                    }
                    Err(e) => {
                        let message = format!(
                            "{}: {e}",
                            crate::i18n::text("некорректный E2E payload", "Invalid E2E payload")
                        );
                        decrypt_error = Some(message.clone());
                        let _ = events.send(EngineEvent::IntegrityError {
                            message_id: msg.id.clone(),
                            message,
                        });
                    }
                },
                Err(e) => {
                    let message = e.to_string();
                    decrypt_error = Some(message.clone());
                    // A new device of the same account legitimately has no key for
                    // messages written before it existed. That is not tampering:
                    // the silent history sync fills the plaintext in shortly.
                    if !matches!(e, CryptoError::NoWrappedKey) {
                        let _ = events.send(EngineEvent::IntegrityError {
                            message_id: msg.id.clone(),
                            message,
                        });
                    }
                }
            }
        }
    }

    let requires_update = message_requires_update(
        msg.kind,
        msg.e2e.as_ref().map(|envelope| envelope.e2e_version),
        payload.as_ref(),
    );

    if !db.upsert_message_with_payload(
        msg,
        me_id,
        decrypted_body.as_deref(),
        decrypt_error.as_deref(),
        requires_update,
        payload.as_ref(),
    )? {
        return Ok(());
    }
    if let Some(name) = payload.as_ref().and_then(|p| p.forwarded_from.as_deref()) {
        let _ = db.set_message_forwarded_from(&msg.id, Some(name));
    }
    if let Some(payload) = payload.as_ref() {
        if let Err(e) = ensure_preview_cached(http, base, token, db, cache, &msg.id, payload).await
        {
            debug!("preview {} failed: {e}", msg.id);
        }
    }

    if let Some(media) = &msg.media {
        // Encrypted but undecryptable: never download, cache or ack the blob.
        if msg.e2e.is_some() && payload.is_none() {
            return Ok(());
        }
        // The original file name and MIME type come from the encrypted
        // payload we just decrypted. Persist them now: the card can show the
        // file name before the blob is fetched, and a later manual download no
        // longer has to guess.
        if let Some(payload) = payload.as_ref() {
            let mime = payload
                .media_mime
                .as_deref()
                .map(str::trim)
                .filter(|mime| !mime.is_empty())
                .unwrap_or(&media.mime);
            let name = payload
                .media_file_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            let _ = db.set_message_media_meta(
                &msg.id,
                mime,
                payload
                    .media_plaintext_size
                    .filter(|size| {
                        media.kind == MediaKind::File && (0..=media.size_bytes).contains(size)
                    })
                    .unwrap_or(media.size_bytes),
                payload.media_duration_ms,
                name,
            );
        }
        // Auto-download threshold: big blobs stay in the relay until the user
        // explicitly asks for them, so no `MEDIA_DELIVERED` is sent yet.
        if db.media_row_by_message(&msg.id)?.is_none() {
            let threshold = db
                .get_setting(SETTING_AUTO_DOWNLOAD)?
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(DEFAULT_AUTO_DOWNLOAD_MAX_BYTES);
            let size = media.size_bytes.max(0) as u64;
            if threshold == 0 || size > threshold {
                db.set_media_state_for_message(&msg.id, "deferred")?;
                let _ = events.send(EngineEvent::MediaDeferred {
                    message_id: msg.id.clone(),
                    size_bytes: media.size_bytes,
                });
                return Ok(());
            }
        }
        store_incoming(
            http,
            base,
            token,
            db,
            cache,
            events,
            media,
            &msg.id,
            &msg.chat_id,
            payload.as_ref(),
            None,
        )
        .await?;
    }
    Ok(())
}

/// Stage 2D: encrypted thumbnail ready to attach to the outgoing payload.
struct PreparedPreview {
    media_id: String,
    key_b64: String,
    nonce_b64: String,
    mime: String,
    sha256: String,
    width: Option<i64>,
    height: Option<i64>,
    bytes: Vec<u8>,
}

/// Generate the ≈320 px preview off the async runtime. `None` means the source
/// is not a still decodable picture (video, animated GIF, …).
async fn generate_preview(photo: &[u8]) -> Option<PreparedMedia> {
    let source = photo.to_vec();
    tokio::task::spawn_blocking(move || crate::compress::prepare_preview(&source))
        .await
        .ok()
        .flatten()
}

/// Encrypt a preview and upload it as its own blob. A rejection never blocks the
/// message: the original still goes out, just without a thumbnail reference.
async fn upload_encrypted_preview(
    http: &HttpClient,
    base: &str,
    token: &str,
    chat_id: &str,
    preview: PreparedMedia,
) -> Result<Option<PreparedPreview>, EngineError> {
    let sha256 = hex::encode(Sha256::digest(&preview.bytes));
    let (ciphertext, key, nonce) = encrypt_media(&preview.bytes);
    let length = ciphertext.len() as u64;
    let part = crate::http::Part::stream_with_length(ciphertext.into(), length)
        .mime_str("application/octet-stream")
        .map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("многокомпонентный запрос", "Multipart request")
            ))
        })?;
    let form = crate::http::Form::new()
        .text("chat_id", chat_id.to_string())
        .text("kind", MediaKind::Photo.as_str().to_string())
        .text("sha256", sha256.clone())
        .part("file", part);
    let resp = http
        .post(format!("{}/api/media/preview", base.trim_end_matches('/')))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await?;
    if !resp.status().is_success() {
        warn!("preview upload rejected: {}", resp.status());
        return Ok(None);
    }
    let uploaded: PreviewUploadResponse = parse_json(resp).await?;
    Ok(Some(PreparedPreview {
        media_id: uploaded.media_id,
        key_b64: crate::crypto::b64_encode(key.as_bytes()),
        nonce_b64: crate::crypto::b64_encode(&nonce),
        mime: preview.mime,
        sha256,
        width: preview.width,
        height: preview.height,
        bytes: preview.bytes,
    }))
}

/// Keep the decrypted thumbnail locally, outside the evictable media cache.
fn cache_preview_locally(
    cache: &MediaCache,
    db: &ClientDb,
    message_id: &str,
    preview: &PreparedPreview,
) -> Result<(), EngineError> {
    let path = cache
        .store_preview(&preview.media_id, &preview.mime, &preview.bytes)
        .map_err(|e| {
            EngineError::Other(format!(
                "{}: {e}",
                crate::i18n::text("кэш превью", "Preview cache")
            ))
        })?;
    db.upsert_media_preview(&MediaPreviewRow {
        message_id: message_id.to_string(),
        preview_media_id: preview.media_id.clone(),
        local_path: path.to_string_lossy().to_string(),
        mime: preview.mime.clone(),
        size_bytes: preview.bytes.len() as i64,
        width: preview.width,
        height: preview.height,
        sha256: preview.sha256.clone(),
        created_at: now_ms(),
    })
    .map_err(|e| {
        EngineError::Other(format!(
            "{}: {e}",
            crate::i18n::text("кэш превью", "Preview cache")
        ))
    })
}

/// Fetch + decrypt an incoming preview once. Missing/gone previews are silent:
/// an old message without a preview must keep working.
#[allow(clippy::too_many_arguments)]
async fn ensure_preview_cached(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    message_id: &str,
    payload: &MessagePayload,
) -> Result<(), EngineError> {
    let Some(preview_media_id) = payload.preview_media_id.as_deref() else {
        return Ok(());
    };
    if let Some(row) = db.media_preview(message_id)? {
        if std::path::Path::new(&row.local_path).is_file() {
            return Ok(());
        }
    }
    let (Some(key), Some(nonce)) = (
        payload.preview_key_b64.as_deref(),
        payload.preview_nonce_b64.as_deref(),
    ) else {
        return Ok(());
    };
    let url = format!(
        "{}/api/media/{preview_media_id}",
        base.trim_end_matches('/')
    );
    let resp = http.get(url).bearer_auth(token).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status() == reqwest::StatusCode::GONE
    {
        return Ok(());
    }
    if !resp.status().is_success() {
        return Ok(());
    }
    let raw = resp.bytes().await?.to_vec();
    let plaintext = match decrypt_media(&raw, key, nonce) {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!("preview {preview_media_id} not decrypted: {e}");
            return Ok(());
        }
    };
    if let Some(expected) = payload.preview_plaintext_sha256.as_deref() {
        if hex::encode(Sha256::digest(&plaintext)) != expected {
            warn!("preview {preview_media_id} failed the hash check");
            return Ok(());
        }
    }
    let mime = payload
        .preview_mime
        .clone()
        .unwrap_or_else(|| "image/jpeg".to_string());
    let preview = PreparedPreview {
        media_id: preview_media_id.to_string(),
        key_b64: key.to_string(),
        nonce_b64: nonce.to_string(),
        mime,
        sha256: payload
            .preview_plaintext_sha256
            .clone()
            .unwrap_or_else(|| hex::encode(Sha256::digest(&plaintext))),
        width: payload.preview_width,
        height: payload.preview_height,
        bytes: plaintext,
    };
    cache_preview_locally(cache, db, message_id, &preview)
}

#[allow(clippy::too_many_arguments)]
async fn store_incoming(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    cache: &MediaCache,
    events: &broadcast::Sender<EngineEvent>,
    media: &MediaInfo,
    message_id: &str,
    chat_id: &str,
    payload: Option<&MessagePayload>,
    progress: Option<&mut (dyn FnMut(u64, u64) + Send + '_)>,
) -> Result<(), EngineError> {
    if db.media_row_by_message(message_id)?.is_some() {
        return Ok(());
    }
    let report_decrypting = progress.is_some();
    let raw = match download_blob_resumable(
        http,
        base,
        token,
        &media.media_id,
        cache.media_dir(),
        media.size_bytes.max(0) as u64,
        progress,
    )
    .await?
    {
        Some(raw) => raw,
        None => {
            debug!("relay no longer holds media {}", media.media_id);
            db.set_media_state_for_message(message_id, "expired")?;
            let _ = events.send(EngineEvent::Warning {
                message: crate::i18n::text(
                    "Файл больше не доступен на сервере (истёк срок хранения).",
                    "File is no longer available on the server (retention period expired).",
                )
                .into(),
            });
            return Ok(());
        }
    };

    if report_decrypting {
        emit_file_progress(
            events,
            message_id,
            chat_id,
            FileProgress {
                stage: "decrypting",
                received: raw.len() as u64,
                total: raw.len() as u64,
                saved: None,
                error: None,
            },
        );
    }

    let (bytes, mime, sha, duration_ms) = match payload {
        Some(payload) => {
            let key = payload.media_key_b64.as_deref().ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text("E2E payload без media_key", "E2E payload has no media_key")
                        .into(),
                )
            })?;
            let nonce = payload.media_nonce_b64.as_deref().ok_or_else(|| {
                EngineError::Other(
                    crate::i18n::text(
                        "E2E payload без media_nonce",
                        "E2E payload has no media_nonce",
                    )
                    .into(),
                )
            })?;
            let plaintext = match decrypt_media(&raw, key, nonce) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let message = format!(
                        "{}: {e}",
                        crate::i18n::text("медиа не расшифровано", "Media could not be decrypted")
                    );
                    let _ = events.send(EngineEvent::IntegrityError {
                        message_id: message_id.to_string(),
                        message: message.clone(),
                    });
                    return Err(EngineError::Crypto(e));
                }
            };
            let actual = hex::encode(Sha256::digest(&plaintext));
            match payload.media_plaintext_sha256.as_deref() {
                Some(expected) if expected == actual => {}
                Some(_) => {
                    let message = crate::i18n::text(
                        "хеш расшифрованного файла не совпадает",
                        "Decrypted file hash does not match",
                    )
                    .to_string();
                    let _ = events.send(EngineEvent::IntegrityError {
                        message_id: message_id.to_string(),
                        message: message.clone(),
                    });
                    return Err(EngineError::Other(message));
                }
                None => {
                    let message = crate::i18n::text(
                        "в E2E payload нет хеша медиа",
                        "E2E payload has no media hash",
                    )
                    .to_string();
                    let _ = events.send(EngineEvent::IntegrityError {
                        message_id: message_id.to_string(),
                        message: message.clone(),
                    });
                    return Err(EngineError::Other(message));
                }
            }
            (
                plaintext,
                payload
                    .media_mime
                    .clone()
                    .unwrap_or_else(|| media.mime.clone()),
                actual,
                payload.media_duration_ms,
            )
        }
        None => {
            let sha = hex::encode(Sha256::digest(&raw));
            (raw, media.mime.clone(), sha, media.duration_ms)
        }
    };

    let outcome = cache
        .store(
            &media.media_id,
            message_id,
            chat_id,
            media.kind,
            &mime,
            &bytes,
            &sha,
            true,
        )
        .map_err(|e| EngineError::Other(format!("{}: {e}", crate::i18n::text("кэш", "Cache"))))?;
    if payload.is_some() {
        let name = payload.and_then(|p| p.media_file_name.as_deref());
        let _ = db.set_message_media_meta(message_id, &mime, bytes.len() as i64, duration_ms, name);
    }
    if outcome.eviction.over_limit {
        let message = crate::i18n::format_text(
            "Входящий файл {} больше лимита кэша — оставлен локально без вытеснения старых файлов.",
            "Incoming file {} exceeds the cache limit and was kept locally without evicting older files.",
            &[&messeger_shared::format_bytes(bytes.len() as u64)],
        );
        warn!("{message}");
        let _ = events.send(EngineEvent::Warning { message });
    }

    // Every device that stored the blob must acknowledge it, including the
    // sender's other devices (the uploading device never reaches this path).
    {
        let ack_url = format!(
            "{}/api/media/{}/delivered",
            base.trim_end_matches('/'),
            media.media_id
        );
        let mut request = http.post(ack_url).bearer_auth(token);
        if report_decrypting {
            request = request.timeout(Duration::from_secs(5));
        }
        let ack = request.send().await;
        match ack {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => warn!("ack rejected: {}", r.status()),
            Err(e) => warn!("ack failed: {e}"),
        }
    }

    let _ = events.send(EngineEvent::MediaStored {
        message_id: message_id.to_string(),
    });
    if let Ok(stats) = cache.stats() {
        let _ = events.send(EngineEvent::Storage(stats));
    }
    Ok(())
}

/// Download a relay blob with HTTP range resume. The partial body lives in
/// `<media_dir>/<media_id>.download`, so a dropped connection continues from
/// the last received byte instead of restarting a 100 MiB transfer.
async fn download_blob_resumable(
    http: &HttpClient,
    base: &str,
    token: &str,
    media_id: &str,
    media_dir: &std::path::Path,
    total_hint: u64,
    mut progress: Option<&mut (dyn FnMut(u64, u64) + Send + '_)>,
) -> Result<Option<Vec<u8>>, EngineError> {
    use std::io::Write as _;

    let safe: String = media_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let part = media_dir.join(format!("{safe}.download"));
    let url = format!("{}/api/media/{media_id}", base.trim_end_matches('/'));
    let mut start = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let mut retried = false;

    loop {
        let mut req = http.get(&url).bearer_auth(token);
        if start > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={start}-"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            let _ = std::fs::remove_file(&part);
            return Ok(None);
        }
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let total = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.rsplit('/').next())
                .and_then(|value| value.trim().parse::<u64>().ok());
            if start > 0 && total == Some(start) {
                let bytes = std::fs::read(&part)?;
                let _ = std::fs::remove_file(&part);
                return Ok(Some(bytes));
            }
            let _ = std::fs::remove_file(&part);
            start = 0;
            if retried {
                return Err(EngineError::Api {
                    code: status.as_u16().to_string(),
                    message: crate::i18n::text(
                        "не удалось возобновить скачивание",
                        "Could not resume download",
                    )
                    .into(),
                });
            }
            retried = true;
            continue;
        }
        if status == reqwest::StatusCode::OK && progress.is_none() {
            let bytes = resp.bytes().await?.to_vec();
            let _ = std::fs::remove_file(&part);
            return Ok(Some(bytes));
        }
        if status == reqwest::StatusCode::PARTIAL_CONTENT || status == reqwest::StatusCode::OK {
            let range = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok());
            let partial = download_partial(status, range, start)
                .map_err(|err| EngineError::Other(blob_save_message(err)))?;
            let offset = if partial { start } else { 0 };
            let declared = range
                .and_then(|value| value.split_once('/'))
                .and_then(|(_, size)| size.parse::<u64>().ok())
                .or_else(|| resp.content_length().map(|len| offset.saturating_add(len)));
            let total = declared.unwrap_or(total_hint);
            let mut received = offset;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(partial)
                .truncate(!partial)
                .open(&part)?;
            let mut body = resp;
            while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), body.chunk())
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??
            {
                file.write_all(&chunk)?;
                received = received.saturating_add(chunk.len() as u64);
                if let Some(progress) = progress.as_deref_mut() {
                    progress(received, total);
                }
            }
            drop(file);
            if declared.is_some_and(|size| received < size) {
                if received <= start {
                    return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
                }
                start = received;
                continue;
            }
            let bytes = std::fs::read(&part)?;
            let _ = std::fs::remove_file(&part);
            return Ok(Some(bytes));
        }
        return Err(response_error(resp).await);
    }
}

/// Everything the streaming save can report back.
#[derive(Debug)]
enum BlobSaveError {
    /// The relay no longer holds the blob (TTL expired).
    Expired,
    /// The user pressed «Отменить».
    Cancelled,
    Failed(String),
}

fn file_name_for(view: &MessageView, mime: &str) -> String {
    if let Some(raw) = view.media_name.as_deref() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return crate::files::sanitize_file_name(trimmed);
        }
    }
    let ext = crate::cache::ext_for_mime(mime);
    let stem = match view.media_kind.as_deref() {
        Some("audio") => crate::i18n::text("аудио", "audio"),
        Some("video") => crate::i18n::text("видео", "video"),
        Some("photo") => crate::i18n::text("фото", "photo"),
        _ => crate::i18n::text("файл", "file"),
    };
    format!("{stem}.{ext}")
}

fn safe_media_id(media_id: &str) -> String {
    media_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn io_fail(e: std::io::Error) -> BlobSaveError {
    BlobSaveError::Failed(format!("{}: {e}", crate::i18n::text("файл", "File")))
}

/// Human-readable text of a save failure for the engine error channel.
fn blob_save_message(error: BlobSaveError) -> String {
    match error {
        BlobSaveError::Expired => crate::i18n::text(
            "срок хранения файла на сервере истёк",
            "File retention period on the server has expired",
        )
        .into(),
        BlobSaveError::Cancelled => {
            crate::i18n::text("скачивание отменено", "Download cancelled").into()
        }
        BlobSaveError::Failed(message) => message,
    }
}

fn crypto_fail(e: CryptoError) -> BlobSaveError {
    BlobSaveError::Failed(format!(
        "{}: {e}",
        crate::i18n::text("расшифровка", "Decryption")
    ))
}

fn publish_download(
    mut tmp: tempfile::NamedTempFile,
    dir: &std::path::Path,
    name: &str,
) -> Result<PathBuf, BlobSaveError> {
    // The suggested name can be taken between the lookup and publication.
    let mut path = crate::files::unique_target_path(dir, name);
    loop {
        match tmp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                let next = crate::files::unique_target_path(dir, name);
                if next == path {
                    return Err(io_fail(e.error));
                }
                path = next;
                tmp = e.file;
            }
            Err(e) => return Err(io_fail(e.error)),
        }
    }
}

fn download_partial(
    status: reqwest::StatusCode,
    range: Option<&str>,
    start: u64,
) -> Result<bool, BlobSaveError> {
    if status == reqwest::StatusCode::OK {
        return Ok(false);
    }
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        if let Some((span, total)) = range
            .and_then(|v| v.strip_prefix("bytes "))
            .and_then(|v| v.split_once('/'))
        {
            if let Some((first, last)) = span.split_once('-') {
                if let (Ok(first), Ok(last)) = (first.parse::<u64>(), last.parse::<u64>()) {
                    if first == start
                        && last >= first
                        && (total == "*" || total.parse::<u64>().is_ok_and(|n| n > last))
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Err(BlobSaveError::Failed(format!(
        "{}: {status}",
        crate::i18n::text("ответ сервера", "Server response")
    )))
}

/// One progress frame for an attachment download.
struct FileProgress<'a> {
    stage: &'a str,
    received: u64,
    total: u64,
    saved: Option<(&'a str, &'a str)>,
    error: Option<&'a str>,
}

fn emit_file_progress(
    events: &broadcast::Sender<EngineEvent>,
    message_id: &str,
    chat_id: &str,
    frame: FileProgress<'_>,
) {
    let _ = events.send(EngineEvent::FileDownloadProgress {
        message_id: message_id.to_string(),
        chat_id: chat_id.to_string(),
        stage: frame.stage.to_string(),
        received: frame.received,
        total: frame.total,
        saved_path: frame.saved.map(|(path, _)| path.to_string()),
        saved_name: frame.saved.map(|(_, name)| name.to_string()),
        error: frame.error.map(str::to_string),
    });
}

fn verify_plaintext_sha(payload: &MessagePayload, actual: &str) -> Result<(), BlobSaveError> {
    match payload.media_plaintext_sha256.as_deref() {
        Some(expected) if expected == actual => Ok(()),
        Some(_) => Err(BlobSaveError::Failed(
            crate::i18n::text(
                "хеш расшифрованного файла не совпадает",
                "Decrypted file hash does not match",
            )
            .into(),
        )),
        None => Err(BlobSaveError::Failed(
            crate::i18n::text(
                "в E2E payload нет хеша медиа",
                "E2E payload has no media hash",
            )
            .into(),
        )),
    }
}

/// Decrypt `part` into `out`, streaming `SVYZCH01` frames and verifying both the
/// BLAKE3 root and the relay-provided SHA-256.
fn decrypt_part_to_file(
    part: &std::path::Path,
    out: &mut std::fs::File,
    payload: &MessagePayload,
) -> Result<u64, BlobSaveError> {
    use std::io::{BufReader, BufWriter, Read as _, Write as _};

    let key_b64 = payload.media_key_b64.as_deref().ok_or_else(|| {
        BlobSaveError::Failed(
            crate::i18n::text(
                "в E2E payload нет ключа медиа",
                "E2E payload has no media key",
            )
            .into(),
        )
    })?;
    let nonce_b64 = payload.media_nonce_b64.as_deref().ok_or_else(|| {
        BlobSaveError::Failed(
            crate::i18n::text(
                "в E2E payload нет nonce медиа",
                "E2E payload has no media nonce",
            )
            .into(),
        )
    })?;

    // Peek at the magic bytes without holding the file in memory.
    let mut magic = [0u8; 8];
    {
        let mut probe = std::fs::File::open(part).map_err(io_fail)?;
        let got = probe.read(&mut magic).map_err(io_fail)?;
        if got != magic.len() {
            return Err(BlobSaveError::Failed(
                crate::i18n::text("файл на сервере обрезан", "Server file is truncated").into(),
            ));
        }
    }

    if magic == crate::crypto::CHUNK_MAGIC {
        let (key, nonce) =
            crate::crypto::decode_media_key(key_b64, nonce_b64).map_err(crypto_fail)?;
        let mut src = BufReader::new(std::fs::File::open(part).map_err(io_fail)?);
        let header = crate::crypto::read_chunked_header(&mut src).map_err(crypto_fail)?;
        if header.base_nonce != nonce {
            return Err(BlobSaveError::Failed(
                crate::i18n::text(
                    "nonce контейнера не совпадает с сообщением",
                    "Container nonce does not match the message",
                )
                .into(),
            ));
        }
        let mut dst = BufWriter::new(out);
        let mut blake = blake3::Hasher::new();
        let mut sha = Sha256::new();
        let mut size = 0u64;
        for index in 0..header.chunk_count {
            let frame = crate::crypto::read_decrypted_frame(
                &mut src,
                &key,
                &header.base_nonce,
                index,
                header.chunk_count,
            )
            .map_err(crypto_fail)?;
            dst.write_all(&frame).map_err(io_fail)?;
            blake.update(&frame);
            sha.update(&frame);
            size += frame.len() as u64;
        }
        dst.flush().map_err(io_fail)?;
        drop(dst);
        let mut extra = [0u8; 1];
        if src.read(&mut extra).unwrap_or(0) != 0 {
            return Err(BlobSaveError::Failed(
                crate::i18n::text(
                    "лишние байты после фрагментов",
                    "Extra bytes after media chunks",
                )
                .into(),
            ));
        }
        if size != header.plaintext_size {
            return Err(BlobSaveError::Failed(
                crate::i18n::text(
                    "размер после расшифровки не совпадает",
                    "Decrypted size does not match",
                )
                .into(),
            ));
        }
        if blake.finalize().as_bytes() != &header.root {
            return Err(BlobSaveError::Failed(
                crate::i18n::text(
                    "хеш контейнера медиа не совпадает",
                    "Media container hash does not match",
                )
                .into(),
            ));
        }
        verify_plaintext_sha(payload, &hex::encode(sha.finalize()))?;
        Ok(size)
    } else {
        // Legacy single blob: the AEAD frame needs the whole ciphertext at once.
        let raw = std::fs::read(part).map_err(io_fail)?;
        let plain = decrypt_media(&raw, key_b64, nonce_b64).map_err(crypto_fail)?;
        verify_plaintext_sha(payload, &hex::encode(Sha256::digest(&plain)))?;
        let size = plain.len() as u64;
        out.write_all(&plain).map_err(io_fail)?;
        Ok(size)
    }
}

/// Where a relay body is streamed to while it downloads.
struct BlobPart<'a> {
    media_id: &'a str,
    part: &'a std::path::Path,
    total_hint: u64,
}

/// Stream the relay body into `part`, honouring the cancel flag and reporting
/// throttled progress (~100 ms or 1 % steps).
async fn download_blob_to_part(
    http: &HttpClient,
    base: &str,
    token: &str,
    target: BlobPart<'_>,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64, u64),
) -> Result<u64, BlobSaveError> {
    use std::io::Write as _;

    let BlobPart {
        media_id,
        part,
        total_hint,
    } = target;
    let url = format!("{}/api/media/{media_id}", base.trim_end_matches('/'));
    let mut start = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    let mut retried = false;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(BlobSaveError::Cancelled);
        }
        let mut req = http.get(&url).bearer_auth(token);
        if start > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={start}-"));
        }
        let resp = req.send().await.map_err(|e| {
            BlobSaveError::Failed(format!("{}: {e}", crate::i18n::text("сеть", "Network")))
        })?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            let _ = std::fs::remove_file(part);
            return Err(BlobSaveError::Expired);
        }
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let total = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.rsplit('/').next())
                .and_then(|value| value.trim().parse::<u64>().ok());
            if start > 0 && total == Some(start) {
                return Ok(start);
            }
            let _ = std::fs::remove_file(part);
            start = 0;
            if retried {
                return Err(BlobSaveError::Failed(
                    crate::i18n::text(
                        "не удалось возобновить скачивание",
                        "Could not resume download",
                    )
                    .into(),
                ));
            }
            retried = true;
            continue;
        }
        let partial = download_partial(
            status,
            resp.headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            start,
        )?;
        let total = if partial {
            resp.content_length()
                .map(|len| start + len)
                .unwrap_or(total_hint)
        } else {
            resp.content_length().unwrap_or(total_hint)
        };
        let mut file = if partial {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(part)
        } else {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part)
        }
        .map_err(io_fail)?;
        let mut received = if partial { start } else { 0 };
        let mut body = resp;
        while let Some(chunk) = body.chunk().await.map_err(|e| {
            BlobSaveError::Failed(format!("{}: {e}", crate::i18n::text("сеть", "Network")))
        })? {
            if cancel.load(Ordering::SeqCst) {
                let _ = file.flush();
                return Err(BlobSaveError::Cancelled);
            }
            file.write_all(&chunk).map_err(io_fail)?;
            received += chunk.len() as u64;
            progress(received, total.max(received));
        }
        file.flush().map_err(io_fail)?;
        file.sync_all().ok();
        return Ok(received);
    }
}

/// Download, decrypt and save one attachment. Returns the final path and the
/// plaintext size.
#[allow(clippy::too_many_arguments)]
async fn save_blob_streaming(
    http: &HttpClient,
    base: &str,
    token: &str,
    media_id: &str,
    part: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
    payload: Option<&MessagePayload>,
    total_hint: u64,
    cancel: &AtomicBool,
    events: &broadcast::Sender<EngineEvent>,
    message_id: &str,
    chat_id: &str,
) -> Result<(PathBuf, u64), BlobSaveError> {
    let mut last_emit = std::time::Instant::now();
    let mut last_percent = u64::MAX;
    let mut progress = |received: u64, total: u64| {
        let percent = received.saturating_mul(100).checked_div(total).unwrap_or(0);
        if last_emit.elapsed() < Duration::from_millis(100) && percent == last_percent {
            return;
        }
        last_emit = std::time::Instant::now();
        last_percent = percent;
        emit_file_progress(
            events,
            message_id,
            chat_id,
            FileProgress {
                stage: "downloading",
                received,
                total: total.max(received),
                saved: None,
                error: None,
            },
        );
    };

    download_blob_to_part(
        http,
        base,
        token,
        BlobPart {
            media_id,
            part,
            total_hint,
        },
        cancel,
        &mut progress,
    )
    .await?;
    if cancel.load(Ordering::SeqCst) {
        return Err(BlobSaveError::Cancelled);
    }
    emit_file_progress(
        events,
        message_id,
        chat_id,
        FileProgress {
            stage: "decrypting",
            received: total_hint,
            total: total_hint,
            saved: None,
            error: None,
        },
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io_fail)?;
    let size = match payload {
        Some(payload) => decrypt_part_to_file(part, tmp.as_file_mut(), payload)?,
        None => {
            let mut src = std::fs::File::open(part).map_err(io_fail)?;
            std::io::copy(&mut src, tmp.as_file_mut()).map_err(io_fail)?
        }
    };
    let path = publish_download(tmp, dir, name)?;
    let _ = std::fs::remove_file(part);
    Ok((path, size))
}

/// Download one sealed history snapshot addressed to this device, merge it and
/// delete it from the relay. Returns `false` when nothing is waiting yet.
async fn pull_auto_history(
    http: &HttpClient,
    base: &str,
    token: &str,
    db: &ClientDb,
    events: &broadcast::Sender<EngineEvent>,
    identity: &crate::crypto::IdentityKeys,
    device_id: &str,
) -> bool {
    let root = base.trim_end_matches('/');
    let Ok(resp) = http
        .get(format!("{root}/api/sync/history-bundle"))
        .bearer_auth(token)
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(bundle) = resp.json::<Option<SyncBundleDto>>().await else {
        return false;
    };
    let Some(bundle) = bundle else {
        return false;
    };
    // A passphrase-protected bundle from the manual flow is not ours to open.
    let Ok(json) = crate::crypto::open_sealed_for_device(identity, &bundle.bundle) else {
        return true;
    };
    let Ok(payload) = serde_json::from_str::<SyncBundleFile>(&json) else {
        return true;
    };

    for chat in &payload.chats {
        let _ = db.insert_synced_chat(chat);
    }
    let mut merged = 0usize;
    for message in &payload.messages {
        if db.insert_synced_message(message).is_ok() {
            merged += 1;
        }
    }
    let _ = http
        .delete(format!("{root}/api/sync/history-bundle/{}", bundle.id))
        .bearer_auth(token)
        .send()
        .await;
    if merged > 0 {
        let _ = events.send(EngineEvent::Log {
            message: crate::i18n::format_text(
                "история синхронизирована: {} сообщений",
                "History synced: {} messages",
                &[&merged.to_string()],
            ),
        });
        debug!("[sync] merged {merged} messages for device {device_id}");
    }
    if let Ok(chats) = db.list_chats() {
        let _ = events.send(EngineEvent::Chats(chats));
    }
    true
}

/// Compact encoding of [`PresenceStatus`] for the `AtomicU8` shared between the
/// engine and its WebSocket worker.
fn presence_code(status: PresenceStatus) -> u8 {
    match status {
        PresenceStatus::Online => 0,
        PresenceStatus::Away => 1,
        PresenceStatus::Offline => 2,
    }
}

fn presence_from_code(code: u8) -> PresenceStatus {
    match code {
        1 => PresenceStatus::Away,
        2 => PresenceStatus::Offline,
        _ => PresenceStatus::Online,
    }
}

/// Publish this device's E2E public key when the relay does not have it yet.
///
/// `Engine` (login, restore) and the live WebSocket worker (every `Ready`) share
/// this path, so a publication lost during a relay restart is repaired on the
/// next reconnect instead of needing a fresh login (P0-3).
async fn publish_device_key_if_missing(
    http: &HttpClient,
    base: &str,
    token: &str,
    device_id: &str,
    identity: &crate::crypto::IdentityKeys,
) -> Result<bool, EngineError> {
    let resp = http
        .get(format!("{base}/api/auth/devices"))
        .bearer_auth(token)
        .send()
        .await?;
    if !resp.status().is_success() {
        let (status, bytes) = read_json_bytes(resp).await?;
        return Err(api_error_from(bytes, status));
    }
    let devices: Vec<ChatMemberDevice> = parse_json(resp).await?;
    let published = devices
        .iter()
        .find(|device| device.device_id == device_id)
        .and_then(|device| device.public_key.as_deref())
        .map(str::trim)
        .is_some_and(|key| key == identity.public_b64());
    if published {
        return Ok(false);
    }
    let resp = http
        .post(format!("{base}/api/auth/device-key"))
        .bearer_auth(token)
        .json(&PublishDeviceKeyRequest {
            public_key: identity.public_b64(),
        })
        .send()
        .await?;
    if !resp.status().is_success() {
        let (status, bytes) = read_json_bytes(resp).await?;
        return Err(api_error_from(bytes, status));
    }
    Ok(true)
}

/// Run one publication up to `attempts` times with a short backoff.
///
/// A single 502 while the relay restarts used to be swallowed by `let _ = …`,
/// leaving the account able to receive messages that no peer could seal for it.
async fn retry_device_key<F, Fut>(attempts: usize, mut publish: F) -> Result<bool, EngineError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool, EngineError>>,
{
    let attempts = attempts.max(1);
    let mut last = None;
    for attempt in 0..attempts {
        match publish().await {
            Ok(sent) => return Ok(sent),
            Err(e) => {
                last = Some(e);
                if attempt + 1 < attempts {
                    tokio::time::sleep(Duration::from_millis(200 * (attempt as u64 + 1))).await;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| {
        EngineError::Other(
            crate::i18n::text(
                "не удалось опубликовать ключ устройства",
                "Failed to publish device key",
            )
            .into(),
        )
    }))
}

/// Both public routes share a single deadline. Missing or invalid responses
/// leave ordinary network failures on the normal reconnect schedule.
async fn ws_failure_state(http: &HttpClient, base: &str) -> ConnectionState {
    use messeger_shared::CompatibilityStatus;
    let probe = async {
        for path in ["/api/server-info", "/api/health"] {
            let Ok(response) = http.get(endpoint(base, path)).send().await else {
                continue;
            };
            if !response.status().is_success() {
                continue;
            }
            let Ok(serde_json::Value::Object(mut fields)) = response.json().await else {
                continue;
            };
            // Health omits registration and TURN settings. Supply them only
            // here; the actual login response still requires both fields.
            fields.entry("invite_required").or_insert(false.into());
            fields.entry("turn_configured").or_insert(false.into());
            if let Ok(info) = serde_json::from_value::<ServerInfoResponse>(fields.into()) {
                return Some(info.ws_compatibility(PROTOCOL_VERSION, env!("CARGO_PKG_VERSION")));
            }
        }
        None
    };
    match tokio::time::timeout(Duration::from_secs(5), probe).await {
        Ok(Some(CompatibilityStatus::ServerOutdated)) => ConnectionState::ServerOutdated,
        Ok(Some(CompatibilityStatus::ClientOutdated)) => ConnectionState::ClientOutdated,
        _ => ConnectionState::Disconnected,
    }
}

struct WsWorker {
    root: crate::crypto::IdentityRootKey,
    lan_active: Arc<AtomicBool>,
    prepared: Option<TransportWs>,
    base: String,
    token: String,
    db: Arc<ClientDb>,
    cache: Arc<MediaCache>,
    identity: Arc<crate::crypto::IdentityKeys>,
    http: HttpClient,
    events: broadcast::Sender<EngineEvent>,
    me_id: String,
    device_id: String,
    /// Shared live status (`ConnectionState` encoded as `u8`).
    state: Arc<AtomicU8>,
    alive: Arc<AtomicBool>,
    active_chat: Arc<RwLock<Option<String>>>,
    window_focused: Arc<AtomicBool>,
    /// Presence last reported by the shell; replayed on every reconnect.
    presence: Arc<AtomicU8>,
    /// Cleared by a failed publication so every `Ready` retries it (P0-3).
    device_key_published: Arc<AtomicBool>,
    current_call: Arc<RwLock<Option<CallDto>>>,
    /// Shared so a ringing call can stop the mic test before the UI opens the
    /// device for the call.
    audio: Arc<AudioEngine>,
    /// New own devices this socket already pushed a snapshot to (one per device).
    auto_sync_sent: HashSet<String>,
    catch_up: tokio::task::JoinSet<()>,
    rx: tokio::sync::mpsc::UnboundedReceiver<ClientEvent>,
}

impl WsWorker {
    fn identity(&self) -> Arc<crate::crypto::IdentityKeys> {
        self.identity.clone()
    }

    /// Apply a higher “clear history” boundary announced by another device of
    /// this account. Monotonic and best-effort; newer rows above the boundary
    /// survive, and the UI is told to reload the open feed / preview.
    fn apply_cleared_before_seq(&self, chat_id: &str, boundary: i64) {
        let current = self
            .db
            .chat(chat_id)
            .ok()
            .flatten()
            .map(|chat| chat.cleared_before_seq)
            .unwrap_or(0);
        if boundary <= current {
            return;
        }
        let Ok(removed) = self.db.clear_chat_history_until(chat_id, boundary) else {
            return;
        };
        for message_id in &removed {
            let _ = self.cache.remove_for_message(message_id);
        }
        let _ = self.events.send(EngineEvent::ChatHistoryUpdated {
            chat_id: chat_id.to_string(),
        });
        if let Ok(chats) = self.db.list_chats() {
            let _ = self.events.send(EngineEvent::Chats(chats));
        }
        if let Ok(stats) = self.cache.stats() {
            let _ = self.events.send(EngineEvent::Storage(stats));
        }
    }

    /// Whether a live message for `chat_id` is already visible to the user, so it
    /// must not raise the unread count. Only true when the window is in front of
    /// the user **and** the chat is the open one: a minimized or cold-tray window
    /// cannot show anything.
    fn chat_visible_to_user(&self, chat_id: &str) -> bool {
        self.window_focused.load(Ordering::SeqCst)
            && self
                .active_chat
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .as_deref()
                == Some(chat_id)
    }

    fn set_state(&self, state: ConnectionState) {
        self.state.store(state.as_u8(), Ordering::SeqCst);
    }

    /// Another device of this account appeared: seal the recent text history to
    /// its key and park it on the relay. Only plain text, at most 500 messages.
    async fn push_history_to(&mut self, members: &[ChatMemberKey]) {
        let known_raw = self
            .db
            .get_setting(KNOWN_OWN_DEVICES)
            .ok()
            .flatten()
            .unwrap_or_default();
        let known: HashSet<String> = known_raw
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        let own_devices: Vec<ChatMemberDevice> = members
            .iter()
            .find(|m| m.user_id == self.me_id)
            .map(|m| m.devices.clone())
            .unwrap_or_default();
        let all_ids = own_devices
            .iter()
            .map(|d| d.device_id.clone())
            .collect::<Vec<_>>();

        let targets: Vec<(String, String)> = if known.is_empty() {
            // First baseline of this profile: nothing to compare yet.
            Vec::new()
        } else {
            own_devices
                .iter()
                .filter(|d| d.device_id != self.device_id && !known.contains(&d.device_id))
                .filter(|d| !self.auto_sync_sent.contains(&d.device_id))
                .filter_map(|d| {
                    d.public_key
                        .as_deref()
                        .map(|key| (d.device_id.clone(), key.to_string()))
                })
                .collect()
        };

        for (device_id, public_key) in targets {
            self.auto_sync_sent.insert(device_id.clone());
            let chats = self.db.list_chats().unwrap_or_default();
            let messages = self.db.recent_text_messages(500).unwrap_or_default();
            if messages.is_empty() {
                continue;
            }
            let payload = SyncBundleFile {
                version: 1,
                exported_at: now_ms(),
                chats,
                messages,
            };
            let Ok(json) = serde_json::to_string(&payload) else {
                continue;
            };
            let Ok(sealed) = crate::crypto::seal_for_device(&public_key, &json) else {
                continue;
            };
            let request = SyncBundleRequest {
                bundle: sealed,
                target_device_id: Some(device_id.clone()),
            };
            if let Ok(resp) = self
                .http
                .post(format!(
                    "{}/api/sync/history-bundle",
                    self.base.trim_end_matches('/')
                ))
                .bearer_auth(&self.token)
                .json(&request)
                .send()
                .await
            {
                if resp.status().is_success() {
                    debug!("[sync] history snapshot sealed for device {device_id}");
                }
            }
        }

        if !all_ids.is_empty() {
            let _ = self.db.set_setting(KNOWN_OWN_DEVICES, &all_ids.join(","));
        }
    }

    /// Open the signalling socket through the mode's front door. `auto` keeps
    /// the live QUIC connection when there is one, otherwise it tries the
    /// obfuscated handshake and falls back to WSS 443 on any failure.
    async fn open_socket(&self, url: &str) -> Result<TransportWs, EngineError> {
        if self.base.contains("/bridge/") {
            return Ok(TransportWs::Https(Box::new(dial_https_ws(url).await?)));
        }
        let transport = self.http.transport().clone();
        match transport.mode() {
            TransportMode::Https => Ok(TransportWs::Https(Box::new(dial_https_ws(url).await?))),
            TransportMode::DpiQuic => {
                let socket = transport.connect_ws(&self.base).await?;
                transport.note_quic_success();
                transport.mark_active(ActiveTransport::DpiQuic);
                Ok(TransportWs::Quic(Box::new(socket)))
            }
            TransportMode::Auto => {
                if transport.config().is_some() && !transport.backing_off() {
                    match transport.connect_ws(&self.base).await {
                        Ok(socket) => {
                            transport.note_quic_success();
                            transport.mark_active(ActiveTransport::DpiQuic);
                            return Ok(TransportWs::Quic(Box::new(socket)));
                        }
                        Err(error) => {
                            debug!("[ws] adaptive QUIC socket failed: {error}");
                            transport.note_quic_failure();
                        }
                    }
                }
                let socket = dial_https_ws(url).await?;
                transport.mark_active(ActiveTransport::Https);
                Ok(TransportWs::Https(Box::new(socket)))
            }
        }
    }

    async fn run(mut self) {
        let mut attempt: u32 = 0;
        while self.alive.load(Ordering::SeqCst) {
            self.set_state(ConnectionState::Connecting);
            let started = std::time::Instant::now();
            let result = self.connect_once().await;
            self.catch_up.abort_all();
            if let Err(e) = &result {
                debug!("ws error: {e}");
            }
            self.set_state(ConnectionState::Disconnected);
            // A link that stayed up for a while starts the backoff over.
            if started.elapsed() > Duration::from_secs(30) {
                attempt = 0;
            }
            attempt = attempt.saturating_add(1);
            let _ = self.events.send(EngineEvent::Connection { online: false });
            // The relay marks a dropped socket's participant as Left and ends
            // rooms that nobody else occupies; mirror that locally.
            let lost = self
                .current_call
                .write()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(call) = lost {
                let _ = self.events.send(EngineEvent::CallEnded {
                    call_id: call.call_id,
                    chat_id: call.chat_id,
                    reason: "connection_lost".into(),
                });
            }
            if !self.alive.load(Ordering::SeqCst) {
                break;
            }
            let mut delay = reconnect_delay(attempt);
            if result.is_err() || attempt >= 2 {
                let state = ws_failure_state(&self.http, &self.base).await;
                if state != ConnectionState::Disconnected {
                    warn!("[ws] incompatible WebSocket: {state:?}; retrying in 60s");
                    self.set_state(state);
                    let _ = self.events.send(EngineEvent::Connection { online: false });
                    delay = Duration::from_secs(60);
                }
                if home::eligible(state, attempt) && self.try_home().await {
                    attempt = 0;
                    continue;
                }
            }
            tokio::time::sleep(delay).await;
        }
    }

    /// Pull everything the relay stored while this socket was down. Runs in
    /// its own task so call signalling on the fresh socket is not delayed;
    /// `upsert_message` is idempotent, so overlap with live frames is harmless.
    fn spawn_catch_up(&mut self) {
        let http = self.http.clone();
        let base = self.base.clone();
        let token = self.token.clone();
        let db = self.db.clone();
        let cache = self.cache.clone();
        let events = self.events.clone();
        let identity = self.identity();
        let me_id = self.me_id.clone();
        let device_id = self.device_id.clone();
        self.catch_up = tokio::task::JoinSet::new();
        self.resume_home_queue();
        self.catch_up.spawn(async move {
            match catch_up_all(
                &http, &base, &token, &db, &cache, &events, &identity, &me_id, &device_id,
            )
            .await
            {
                Ok(0) => {}
                Ok(n) => {
                    let _ = events.send(EngineEvent::Log {
                        message: crate::i18n::format_text(
                            "догрузка после переподключения: {} сообщений",
                            "Catch-up after reconnect: {} messages",
                            &[&n.to_string()],
                        ),
                    });
                }
                Err(e) => debug!("[ws] catch-up failed: {e}"),
            }
        });
    }

    async fn connect_once(&mut self) -> Result<(), EngineError> {
        let url = format!("{}/ws", ws_base(&self.base));
        let mut socket = match self.prepared.take() {
            Some(socket) => socket,
            None => self.open_socket(&url).await?,
        };
        socket
            .send(tokio_tungstenite::tungstenite::Message::Text(format!(
                "Bearer {}",
                self.token
            )))
            .await
            .map_err(|_| {
                EngineError::Other(
                    crate::i18n::text(
                        "ошибка авторизации WebSocket",
                        "WebSocket authentication failed",
                    )
                    .into(),
                )
            })?;
        let mut authenticated = false;
        let auth_deadline = tokio::time::Instant::now() + WS_CONNECT_TIMEOUT;

        loop {
            let text = tokio::select! {
                // The relay pings every 25 s; total silence means a half-open
                // link (sleeping radio, NAT drop) that would swallow events.
                _ = tokio::time::sleep(WS_SILENCE_TIMEOUT) => {
                    warn!("[ws] no frames for {WS_SILENCE_TIMEOUT:?}, reconnecting");
                    break;
                }
                _ = tokio::time::sleep_until(auth_deadline), if !authenticated => {
                    return Err(EngineError::Other(crate::i18n::text("истекло время авторизации WebSocket", "WebSocket authentication timed out").into()));
                }
                outgoing = self.rx.recv(), if authenticated => {
                    let Some(event) = outgoing else { break };
                    let payload = serde_json::to_string(&event)
                        .map_err(|e| EngineError::Other(format!("{}: {e}", crate::i18n::text("кодирование WebSocket", "WebSocket encoding"))))?;
                    if socket
                        .send(tokio_tungstenite::tungstenite::Message::Text(payload))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
                frame = socket.next() => {
                    let Some(frame) = frame else { break };
                    let frame = frame.map_err(|e| EngineError::Other(format!("{}: {e}", crate::i18n::text("кадр WebSocket", "WebSocket frame"))))?;
                    match frame {
                        tokio_tungstenite::tungstenite::Message::Text(t) => t,
                        tokio_tungstenite::tungstenite::Message::Close(_) => break,
                        _ => continue,
                    }
                }
            };
            let event = ServerEvent::from_json(&text);
            if !authenticated {
                if !matches!(event, ServerEvent::Ready { .. }) {
                    return Err(EngineError::NotAuthenticated);
                }
                authenticated = true;
                self.set_state(ConnectionState::Connected);
                let _ = self.events.send(EngineEvent::Connection { online: true });
                self.db.ratchet_sync.notify_one();
                self.spawn_catch_up();
            }
            match event {
                ServerEvent::Ready { .. } => {
                    // The relay only confirms a key it actually stored. A login
                    // that raced a restart leaves the account able to receive
                    // messages no peer can seal for it, so every reconnect
                    // re-checks the flag (P0-3).
                    if !self.device_key_published.load(Ordering::SeqCst) {
                        let http = self.http.clone();
                        let base = self.base.clone();
                        let token = self.token.clone();
                        let device_id = self.device_id.clone();
                        let identity = self.identity.clone();
                        match retry_device_key(3, || {
                            publish_device_key_if_missing(
                                &http, &base, &token, &device_id, &identity,
                            )
                        })
                        .await
                        {
                            Ok(_) => self.device_key_published.store(true, Ordering::SeqCst),
                            Err(e) => warn!("[ws] device key publication still failing: {e}"),
                        }
                    }
                    // A reconnect builds a fresh server-side socket that starts
                    // as `online`. Replay the last status the shell reported,
                    // otherwise an idle PC would look active until the user
                    // touches the mouse again.
                    let status = presence_from_code(self.presence.load(Ordering::SeqCst));
                    if status != PresenceStatus::Online {
                        if let Ok(payload) =
                            serde_json::to_string(&ClientEvent::SetPresence { status })
                        {
                            if socket
                                .send(tokio_tungstenite::tungstenite::Message::Text(payload))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
                ServerEvent::Pong => {}
                ServerEvent::SessionRevoked { reason } => {
                    warn!("[ws] session revoked: {reason}");
                    let _ = self.db.delete_setting("session_v1");
                    self.alive.store(false, Ordering::SeqCst);
                    let _ = self.events.send(EngineEvent::SessionRevoked { reason });
                    break;
                }
                ServerEvent::Error { code, message } => {
                    // A rejected group-call frame (a channel, a direct chat, a
                    // disabled SFU) must reach the call UI at once: the log
                    // line alone leaves the overlay on «Подключение…» until
                    // its own 15 s timeout fires with a misleading message.
                    if code.starts_with("group_call") {
                        let _ = self.events.send(EngineEvent::GroupCallError {
                            code: code.clone(),
                            message: message.clone(),
                        });
                    } else if is_call_error_code(&code) {
                        // Stage 3B: the peer's node was unreachable, had already
                        // gone, or the DM is still a pending request. Without
                        // this the caller would ring for the full timeout.
                        let _ = self.events.send(EngineEvent::CallError {
                            code: code.clone(),
                            message: message.clone(),
                        });
                    }
                    let _ = self.events.send(EngineEvent::Log {
                        message: format!("{code}: {message}"),
                    });
                }
                ServerEvent::PeerKeyChanged {
                    user_id,
                    username,
                    public_key,
                } => {
                    let message = crate::i18n::format_text(
                        "{} сменил ключ E2E — старые сообщения больше не читаются",
                        "{} changed their E2E key; old messages can no longer be read",
                        &[&username],
                    );
                    let _ = self.events.send(EngineEvent::PeerKeyChanged {
                        user_id,
                        username,
                        fingerprint: fingerprint(&public_key),
                    });
                    let _ = self.events.send(EngineEvent::Warning { message });
                }
                ServerEvent::CallIncoming { call } => {
                    // Release the microphone so the ringing UI can open it for
                    // the call without fighting the level meter.
                    self.audio.stop_mic_test();
                    *self.current_call.write().unwrap_or_else(|p| p.into_inner()) =
                        Some(call.clone());
                    let _ = self.events.send(EngineEvent::CallIncoming { call });
                }
                ServerEvent::CallUpdated { call } => {
                    *self.current_call.write().unwrap_or_else(|p| p.into_inner()) =
                        Some(call.clone());
                    let _ = self.events.send(EngineEvent::CallUpdated { call });
                }
                ServerEvent::CallEnded {
                    call_id,
                    chat_id,
                    reason,
                } => {
                    let mut guard = self.current_call.write().unwrap_or_else(|p| p.into_inner());
                    if guard
                        .as_ref()
                        .map(|c| c.call_id == call_id)
                        .unwrap_or(false)
                    {
                        *guard = None;
                    }
                    drop(guard);
                    let _ = self.events.send(EngineEvent::CallEnded {
                        call_id,
                        chat_id,
                        reason,
                    });
                }
                ServerEvent::CallSignal {
                    call_id,
                    from_user_id,
                    signal,
                } => {
                    let _ = self.events.send(EngineEvent::CallSignal {
                        call_id,
                        from_user_id,
                        signal,
                    });
                }
                ServerEvent::CallMediaState {
                    call_id,
                    user_id,
                    muted,
                    camera_on,
                    screen_sharing,
                } => {
                    {
                        let mut guard =
                            self.current_call.write().unwrap_or_else(|p| p.into_inner());
                        if let Some(call) = guard.as_mut() {
                            if call.call_id == call_id {
                                if let Some(participant) =
                                    call.participants.iter_mut().find(|p| p.user_id == user_id)
                                {
                                    participant.muted = muted;
                                    participant.camera_on = camera_on;
                                    participant.screen_sharing = screen_sharing;
                                }
                            }
                        }
                    }
                    let _ = self.events.send(EngineEvent::CallMediaState {
                        call_id,
                        user_id,
                        muted,
                        camera_on,
                        screen_sharing,
                    });
                }
                ServerEvent::NewMessage { message, chat } => {
                    if let Some(chat) = &chat {
                        let _ = self.db.upsert_chat(chat);
                        if chat.cleared_before_seq > 0 {
                            self.apply_cleared_before_seq(&chat.id, chat.cleared_before_seq);
                        }
                    }
                    let blocked = self.db.is_user_blocked(&message.sender_id).unwrap_or(false);
                    let hidden = message.sender_id != self.me_id
                        && !self.chat_visible_to_user(&message.chat_id);
                    let _ = ingest_message(
                        &self.http,
                        &self.base,
                        &self.token,
                        &self.db,
                        &self.cache,
                        &self.events,
                        &self.identity(),
                        &self.me_id,
                        &self.device_id,
                        &message,
                    )
                    .await;
                    if hidden && !blocked && message.thread_root_id.is_none() {
                        let _ = self.db.bump_unread(&message.chat_id);
                    }
                    // A live message from a peer is proof of activity even when
                    // the chat snapshot attached to the event is missing.
                    if !blocked && message.sender_id != self.me_id && message.created_at > 0 {
                        let _ = self
                            .db
                            .touch_chat_presence(&message.sender_id, message.created_at);
                    }
                    if !blocked {
                        if let Ok(Some(mut view)) = self.db.message(&message.id) {
                            view.is_mine = view.sender_id == self.me_id;
                            let _ = self.events.send(EngineEvent::Message(Box::new(view)));
                        }
                    }
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                }
                ServerEvent::ChatCreated { chat } => {
                    let _ = self.db.upsert_chat(&chat);
                    if chat.cleared_before_seq > 0 {
                        self.apply_cleared_before_seq(&chat.id, chat.cleared_before_seq);
                    }
                    let _ = self.events.send(EngineEvent::Log {
                        message: crate::i18n::format_text(
                            "добавлен в группу «{}»",
                            "Added to group “{}”",
                            &[&chat.title],
                        ),
                    });
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                }
                ServerEvent::ChatUpdated { chat } => {
                    let _ = self.db.upsert_chat(&chat);
                    if chat.cleared_before_seq > 0 {
                        self.apply_cleared_before_seq(&chat.id, chat.cleared_before_seq);
                    }
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                }
                ServerEvent::ChatPinUpdated {
                    chat_id,
                    pinned_message_id,
                } => {
                    let _ = self
                        .db
                        .set_pinned_message(&chat_id, pinned_message_id.as_deref());
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                }
                ServerEvent::ThreadUpdated {
                    root_message_id,
                    comments_count,
                    ..
                } => {
                    let _ = self.db.set_comments_count(&root_message_id, comments_count);
                    if let Ok(Some(mut view)) = self.db.message(&root_message_id) {
                        view.is_mine = view.sender_id == self.me_id;
                        let _ = self.events.send(EngineEvent::Message(Box::new(view)));
                    }
                }
                ServerEvent::ChatMembersUpdated { .. } => {
                    // Only the group-info panel consumes this; the next
                    // `chat_e2e_info` call fetches the authoritative list.
                }
                ServerEvent::GroupInviteReceived { invite } => {
                    let _ = self
                        .events
                        .send(EngineEvent::GroupInviteReceived { invite });
                }
                ServerEvent::GroupInviteUpdated {
                    invite_id,
                    chat_id,
                    status,
                } => {
                    let _ = self.events.send(EngineEvent::GroupInviteUpdated {
                        invite_id,
                        chat_id,
                        status,
                    });
                }
                ServerEvent::ChatRemoved { chat_id } => {
                    if let Ok(Some(chat)) = self.db.chat(&chat_id) {
                        let _ = self.events.send(EngineEvent::Log {
                            message: crate::i18n::format_text(
                                "вы больше не участник «{}»",
                                "You are no longer a member of “{}”",
                                &[&chat.title],
                            ),
                        });
                    }
                    let _ = self.cache.remove_for_chat(&chat_id);
                    let _ = self.db.delete_chat(&chat_id);
                    let _ = self.events.send(EngineEvent::ChatRemoved { chat_id });
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                    if let Ok(stats) = self.cache.stats() {
                        let _ = self.events.send(EngineEvent::Storage(stats));
                    }
                }
                ServerEvent::MessageEdited { message } => {
                    let _ = ingest_message(
                        &self.http,
                        &self.base,
                        &self.token,
                        &self.db,
                        &self.cache,
                        &self.events,
                        &self.identity(),
                        &self.me_id,
                        &self.device_id,
                        &message,
                    )
                    .await;
                    if let Ok(Some(mut view)) = self.db.message(&message.id) {
                        view.is_mine = view.sender_id == self.me_id;
                        let _ = self.events.send(EngineEvent::Message(Box::new(view)));
                    }
                }
                ServerEvent::MessageDeleted {
                    message_id,
                    chat_id,
                    thread_root_id,
                    ..
                } => {
                    apply_tombstone(
                        &self.db,
                        &self.cache,
                        &self.me_id,
                        &chat_id,
                        &message_id,
                        thread_root_id.as_deref(),
                    )?;
                    let _ = self.events.send(EngineEvent::MessageDeleted {
                        chat_id: chat_id.clone(),
                        message_id,
                    });
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                    if let Ok(stats) = self.cache.stats() {
                        let _ = self.events.send(EngineEvent::Storage(stats));
                    }
                }
                ServerEvent::ReactionUpdated {
                    message_id,
                    reactions,
                    ..
                } => {
                    let _ = self.db.set_reactions(&message_id, &reactions);
                    if let Ok(Some(mut view)) = self.db.message(&message_id) {
                        view.is_mine = view.sender_id == self.me_id;
                        let _ = self.events.send(EngineEvent::Message(Box::new(view)));
                    }
                }
                ServerEvent::PresenceUpdated {
                    user_id,
                    online,
                    presence_status,
                    last_seen_at,
                } => {
                    let _ =
                        self.db
                            .set_chat_presence(&user_id, online, last_seen_at, presence_status);
                    let _ = self.events.send(EngineEvent::Presence {
                        user_id,
                        online,
                        presence_status,
                        last_seen_at,
                    });
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                }
                ServerEvent::RatchetWake => self.db.ratchet_sync.notify_one(),
                ServerEvent::RatchetEphemeral { packet, user_id } => {
                    let active = self
                        .db
                        .ratchet
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .upgrade();
                    if let Some(vault) = active {
                        if let Ok((chat_id, is_typing)) = vault.open_typing(&self.db, &packet) {
                            let _ = self.events.send(EngineEvent::Typing {
                                chat_id,
                                user_id,
                                is_typing,
                            });
                        }
                    }
                }
                ServerEvent::Typing {
                    chat_id,
                    user_id,
                    is_typing,
                } => {
                    // Typing comes straight from a live peer socket: mark them
                    // active so the header stops claiming they were last seen
                    // long ago during an active conversation.
                    if is_typing && user_id != self.me_id {
                        let _ = self.db.mark_chat_peer_online(&user_id);
                        if let Ok(chats) = self.db.list_chats() {
                            let _ = self.events.send(EngineEvent::Chats(chats));
                        }
                    }
                    let _ = self.events.send(EngineEvent::Typing {
                        chat_id,
                        user_id,
                        is_typing,
                    });
                }
                ServerEvent::ReadReceiptUpdated {
                    chat_id,
                    user_id,
                    last_read_seq,
                } => {
                    if user_id != self.me_id {
                        // A peer advanced their read position; only `✓✓` moves.
                        let _ = self.db.set_peer_read_seq(&chat_id, last_read_seq);
                        if let Ok(chats) = self.db.list_chats() {
                            let _ = self.events.send(EngineEvent::Chats(chats));
                        }
                    } else {
                        // Another device of this account read the chat (phone →
                        // desktop sync). Clear the local badge only when that
                        // receipt covers everything this device already stored;
                        // a behind receipt must not hide newer unread messages.
                        let local_last = self.db.last_seq(&chat_id).unwrap_or(0);
                        if (local_last == 0 || last_read_seq >= local_last)
                            && self.db.mark_read(&chat_id).is_ok()
                        {
                            if let Ok(chats) = self.db.list_chats() {
                                let _ = self.events.send(EngineEvent::Chats(chats));
                            }
                        }
                    }
                }
                ServerEvent::ChatHistoryCleared {
                    chat_id,
                    cleared_before_seq,
                } => {
                    // Another device of this account cleared the history. Only the
                    // integer arrives; the local wipe is monotonic and keeps rows
                    // newer than the boundary.
                    self.apply_cleared_before_seq(&chat_id, cleared_before_seq);
                }
                ServerEvent::MediaAvailable {
                    media,
                    message_id,
                    chat_id,
                    sender_id,
                    e2e,
                    ..
                } => {
                    let existed = self.db.message(&message_id).ok().flatten().is_some();
                    let hidden =
                        !existed && sender_id != self.me_id && !self.chat_visible_to_user(&chat_id);
                    let dto = MessageDto {
                        id: message_id.clone(),
                        chat_id,
                        sender_id,
                        seq: 0,
                        kind: MessageKind::Media,
                        body: None,
                        created_at: now_ms(),
                        media: Some(media),
                        e2e,
                        reply_to_message_id: None,
                        edited_at: None,
                        deleted: false,
                        reactions: Vec::new(),
                        thread_root_id: None,
                        comments_count: 0,
                        views_count: 0,
                    };
                    let _ = ingest_message(
                        &self.http,
                        &self.base,
                        &self.token,
                        &self.db,
                        &self.cache,
                        &self.events,
                        &self.identity(),
                        &self.me_id,
                        &self.device_id,
                        &dto,
                    )
                    .await;
                    if hidden {
                        let is_comment = self
                            .db
                            .message(&dto.id)
                            .ok()
                            .flatten()
                            .map(|view| view.thread_root_id.is_some())
                            .unwrap_or(false);
                        if !is_comment {
                            let _ = self.db.bump_unread(&dto.chat_id);
                        }
                        if let Ok(chats) = self.db.list_chats() {
                            let _ = self.events.send(EngineEvent::Chats(chats));
                        }
                    }
                    if let Ok(Some(mut view)) = self.db.message(&message_id) {
                        view.is_mine = view.sender_id == self.me_id;
                        let _ = self.events.send(EngineEvent::Message(Box::new(view)));
                    }
                }
                ServerEvent::PendingMedia { items } => {
                    for item in items {
                        let dto = MessageDto {
                            id: item.message_id.clone(),
                            chat_id: item.chat_id,
                            sender_id: item.sender_id,
                            seq: 0,
                            kind: MessageKind::Media,
                            body: None,
                            created_at: now_ms(),
                            media: Some(item.media),
                            e2e: item.e2e,
                            reply_to_message_id: None,
                            edited_at: None,
                            deleted: false,
                            reactions: Vec::new(),
                            thread_root_id: None,
                            comments_count: 0,
                            views_count: 0,
                        };
                        let _ = ingest_message(
                            &self.http,
                            &self.base,
                            &self.token,
                            &self.db,
                            &self.cache,
                            &self.events,
                            &self.identity(),
                            &self.me_id,
                            &self.device_id,
                            &dto,
                        )
                        .await;
                    }
                }
                ServerEvent::HistoryBatch { messages, .. } => {
                    for message in messages {
                        let _ = ingest_message(
                            &self.http,
                            &self.base,
                            &self.token,
                            &self.db,
                            &self.cache,
                            &self.events,
                            &self.identity(),
                            &self.me_id,
                            &self.device_id,
                            &message,
                        )
                        .await;
                    }
                }
                ServerEvent::DeviceKeysUpdated { members, .. } => {
                    // Device keys are fetched fresh before every send, so the
                    // notice itself only needs to reach the UI. It is also the
                    // trigger for the silent history hand-off to a new own device.
                    self.push_history_to(&members).await;
                    let _ = self.events.send(EngineEvent::Log {
                        message: crate::i18n::text(
                            "ключи устройств обновлены",
                            "Device keys updated",
                        )
                        .into(),
                    });
                }
                ServerEvent::AutoHistorySyncReady {
                    bundle_id,
                    target_device_id,
                } => {
                    if target_device_id == self.device_id {
                        debug!("[sync] sealed history bundle {bundle_id} is ready");
                        let _ = pull_auto_history(
                            &self.http,
                            &self.base,
                            &self.token,
                            &self.db,
                            &self.events,
                            &self.identity(),
                            &self.device_id,
                        )
                        .await;
                    }
                }
                ServerEvent::CallHandledElsewhere { call_id, .. } => {
                    let mut guard = self.current_call.write().unwrap_or_else(|p| p.into_inner());
                    if guard.as_ref().map(|c| c.call_id.as_str()) == Some(call_id.as_str()) {
                        *guard = None;
                        let _ = self.events.send(EngineEvent::CallEnded {
                            call_id,
                            chat_id: String::new(),
                            reason: "handled_elsewhere".into(),
                        });
                    }
                }
                ServerEvent::GroupCallParticipants {
                    chat_id,
                    participants,
                } => {
                    let _ = self.events.send(EngineEvent::GroupCallParticipants {
                        chat_id,
                        participants,
                    });
                }
                ServerEvent::GroupCallConfig {
                    chat_id,
                    ice_servers,
                    owner_node_id,
                    owner_node_name,
                } => {
                    let _ = self.events.send(EngineEvent::GroupCallConfig {
                        chat_id,
                        ice_servers,
                        owner_node_id,
                        owner_node_name,
                    });
                }
                ServerEvent::GroupCallSdp { chat_id, sdp, kind } => {
                    let _ = self
                        .events
                        .send(EngineEvent::GroupCallSdp { chat_id, sdp, kind });
                }
                ServerEvent::GroupCallIce { chat_id, candidate } => {
                    let _ = self
                        .events
                        .send(EngineEvent::GroupCallIce { chat_id, candidate });
                }
                ServerEvent::GroupCallEnded { chat_id } => {
                    let _ = self.events.send(EngineEvent::GroupCallEnded { chat_id });
                }
                ServerEvent::ContactMigrated {
                    chat_id,
                    contact_id,
                    old_handle,
                    new_handle,
                    old_node_id,
                    new_node_id,
                    old_node_name,
                    new_node_name,
                    migration_seq,
                } => {
                    let old_username = old_handle
                        .split('@')
                        .next()
                        .unwrap_or(&old_handle)
                        .to_string();
                    let _ = self.db.apply_contact_migrated(
                        &chat_id,
                        &new_node_id,
                        &new_node_name,
                        &new_handle,
                        &old_handle,
                        &old_username,
                    );
                    if let Ok(chats) = self.db.list_chats() {
                        let _ = self.events.send(EngineEvent::Chats(chats));
                    }
                    let _ = self.events.send(EngineEvent::ContactMigrated {
                        chat_id,
                        contact_id,
                        old_handle,
                        new_handle,
                        old_node_id,
                        new_node_id,
                        old_node_name,
                        new_node_name,
                        migration_seq,
                    });
                }
                // A frame from a newer server: keep the socket alive and let the
                // UI simply not offer the feature.
                ServerEvent::Unknown => {}
            }
        }
        if !authenticated {
            return Err(EngineError::NotAuthenticated);
        }
        Ok(())
    }
}

/// Call-related `ServerEvent::Error` codes (stage 3B): these mean no media will
/// ever flow, so the call UI must reset instead of waiting for its own timeout.
fn is_call_error_code(code: &str) -> bool {
    matches!(
        code,
        "remote_node_unreachable"
            | "remote_node_rejected"
            | "request_pending"
            | "recipient_private"
            | "federation_peer_blocked"
            | "federation_error"
    )
}

/// Resolve `--profile <name>` / `MESSENGER_PROFILE` and the profiles root dir.
pub fn resolve_profile() -> (String, PathBuf) {
    let args: Vec<String> = std::env::args().collect();
    let mut profile = std::env::var("MESSENGER_PROFILE").unwrap_or_else(|_| "default".to_string());
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--profile" {
            if let Some(value) = args.get(i + 1) {
                profile = value.clone();
            }
            i += 2;
            continue;
        }
        if let Some(value) = args[i].strip_prefix("--profile=") {
            profile = value.to_string();
        }
        i += 1;
    }
    let sanitized: String = profile
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let profile = if sanitized.is_empty() {
        "default".to_string()
    } else {
        sanitized
    };

    let root = std::env::var_os("MESSENGER_PROFILES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_profiles_root);
    let dir = root.join(&profile);
    (profile, dir)
}

/// Per-user application data root used when `MESSENGER_PROFILES_DIR` is not set.
///
/// The folder is named after the technical id `svyaz-node`, so this build never
/// reads or writes the profile of a locally installed legacy 0.6.x client. The
/// dev scripts still point `MESSENGER_PROFILES_DIR` at the repo and win over
/// this default.
fn default_profiles_root() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(dir).join("svyaz-node");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("svyaz-node");
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(dir).join("svyaz-node");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("svyaz-node");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".local-profiles")
        .join("svyaz-node")
}

/// Accepts a bare code, `svyaz-node://invite/CODE`, the shared
/// `svyaz://invite/CODE`, the legacy `messeger://invite/CODE` or a plain
/// `https://host/invite/CODE` landing link.
fn invite_code_from_input(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if let Some(pos) = lower.find("/invite/") {
        &trimmed[pos + "/invite/".len()..]
    } else {
        trimmed
    };
    candidate
        .split(['?', '#', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase()
}

/// Default server URL. A process env override is for local development only;
/// otherwise the address embedded by the build (`MESSEGER_SERVER_URL`) is used.
pub fn default_server_url() -> String {
    let raw = std::env::var("MESSEGER_DEV_SERVER_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| option_env!("MESSEGER_SERVER_URL").map(|value| value.to_string()))
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", messeger_shared::DEFAULT_PORT));
    raw.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn direct_chat_handle_survives_display_name_and_sync() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::ClientDb::open(dir.path().join("client.db")).unwrap();
        let legacy = crate::db::tests::clear_test_chat("c");
        db.upsert_chat(&legacy).unwrap();
        let old = db.list_chats().unwrap().remove(0);
        assert_eq!(
            super::Engine::direct_chat_handle(&old).as_deref(),
            Some("peer")
        );

        let mut dto = serde_json::to_value(legacy).unwrap();
        dto["title"] = "Анна Петрова".into();
        dto["peer_username"] = "peer".into();
        db.upsert_chat(&serde_json::from_value(dto).unwrap())
            .unwrap();
        let chat = db.list_chats().unwrap().remove(0);
        assert_eq!(chat.title, "Анна Петрова");
        let other = crate::db::ClientDb::open(dir.path().join("other.db")).unwrap();
        other.insert_synced_chat(&chat).unwrap();
        let synced = other.list_chats().unwrap().remove(0);
        assert_eq!(
            super::Engine::direct_chat_handle(&synced).as_deref(),
            Some("peer")
        );
    }

    #[test]
    fn proxy_html_is_not_an_api_message() {
        for code in [413, 422, 502, 503, 504] {
            let status = reqwest::StatusCode::from_u16(code).unwrap();
            let err = super::api_error_from(b"<html><title>nginx</title></html>".to_vec(), status);
            assert!(err.to_string().contains(&format!("HTTP {code}")));
            assert!(!err.to_string().contains('<'));
        }
    }

    #[tokio::test]
    async fn ws_probe_falls_back_to_public_health_without_credentials() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/bridge/id/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for (route, status, body) in [
                ("server-info", "404 Not Found", ""),
                ("health", "200 OK", r#"{"version":"0.6.4","protocol":2}"#),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                assert_eq!(
                    lines.next_line().await.unwrap().unwrap(),
                    format!("GET /bridge/id/api/{route} HTTP/1.1")
                );
                while let Some(line) = lines.next_line().await.unwrap() {
                    if line.is_empty() {
                        break;
                    }
                    assert!(!line.to_lowercase().starts_with("authorization:"));
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let http = HttpClient::builder().build().unwrap();
        assert_eq!(
            ws_failure_state(&http, &base).await,
            ConnectionState::ServerOutdated
        );
        server.await.unwrap();
        for state in [
            ConnectionState::ServerOutdated,
            ConnectionState::ClientOutdated,
        ] {
            assert_eq!(ConnectionState::from_u8(state.as_u8()), state);
            assert!(!state.is_online());
        }
    }

    #[tokio::test]
    async fn update_manifest_network_errors() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/latest.json", listener.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_millis(500))
            .build()
            .unwrap();
        let fetch = || super::fetch_release_file(&client, url.parse().unwrap(), 512 * 1024);
        let (response, ()) = tokio::join!(fetch(), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.readable().await.unwrap();
            let _ = stream.read(&mut [0; 1024]).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        assert!(response.unwrap_err().to_string().contains("404"));
        assert!(fetch()
            .await
            .unwrap_err()
            .to_string()
            .contains("время ожидания"));
        drop(listener);
        let offline = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(8))
            .build()
            .unwrap();
        let result = super::fetch_release_file(&offline, url.parse().unwrap(), 512 * 1024).await;
        assert!(result.unwrap_err().to_string().contains("нет связи"));
    }

    #[test]
    fn signed_update_manifest_binds_exact_bytes_and_filename() {
        let key = messeger_crypto::IdentityRootKey::generate();
        let manifest = br#"{"version":"1.0.0"}"#;
        let hash = hex::encode(super::Sha256::digest(manifest));
        let sums = format!("{hash}  latest.json\n");
        let verify = |data: &[u8], list: &str, signature: &str| {
            super::verify_update_manifest(data, list.as_bytes(), signature, &key.public_b64())
        };
        let signature = key.sign_bytes(sums.as_bytes());
        assert!(verify(manifest, &sums, &signature).is_ok());
        assert!(verify(b"{}", &sums, &signature).is_err());
        assert!(verify(manifest, &sums, "").is_err());
        assert!(verify(manifest, &sums, &key.sign_bytes(b"other")).is_err());
        for bad in [sums.repeat(2), format!("{hash}  other.json\n")] {
            assert!(verify(manifest, &bad, &key.sign_bytes(bad.as_bytes())).is_err());
        }
    }
    #[tokio::test]
    async fn lan_ws_connects_and_public_ws_is_rejected() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio_tungstenite::accept_async(stream).await.unwrap()
        });
        let url = format!("{}/ws", super::ws_base(&format!("http://{address}")));
        let _socket = super::dial_https_ws(&url).await.unwrap();
        let _peer = server.await.unwrap();
        assert!(super::dial_https_ws("ws://example.org/ws").await.is_err());
    }

    #[tokio::test]
    async fn wave4b_last_put() {
        use super::*;
        let cancel = AtomicBool::new(false);
        let result = cancellable_upload(&cancel, async {
            cancel.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
        assert!(is_upload_cancelled(&result.unwrap_err()));
    }

    #[test]
    fn wave4b_resume_status() {
        use reqwest::StatusCode as S;
        for status in [
            S::UNAUTHORIZED,
            S::TOO_MANY_REQUESTS,
            S::INTERNAL_SERVER_ERROR,
        ] {
            assert!(super::download_partial(status, None, 4).is_err());
        }
        assert!(super::download_partial(S::PARTIAL_CONTENT, None, 4).is_err());
        assert!(super::download_partial(S::PARTIAL_CONTENT, Some("bytes 0-7/8"), 4).is_err());
        assert!(super::download_partial(S::PARTIAL_CONTENT, Some("bytes 4-7/8"), 4).unwrap());
        assert!(!super::download_partial(S::OK, None, 4).unwrap());
    }

    #[tokio::test]
    async fn deferred_blob_download_reports_progress_for_full_and_resumed_ranges() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("media.download"), b"abc").unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = [0; 1024];
            let n = stream.read(&mut req).await.unwrap();
            assert!(String::from_utf8_lossy(&req[..n]).contains("range: bytes=3-"));
            stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/6\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndef").await.unwrap();
            drop(stream);
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut req).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabc")
                .await
                .unwrap();
        });
        let http = HttpClient::builder().build().unwrap();
        let mut frames = Vec::new();
        let result = download_blob_resumable(
            &http,
            &base,
            "token",
            "media",
            dir.path(),
            0,
            Some(&mut |received, total| frames.push((received, total))),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap(), b"abcdef");
        assert_eq!(frames.last(), Some(&(6, 6)));
        frames.clear();
        let result = download_blob_resumable(
            &http,
            &base,
            "token",
            "media",
            dir.path(),
            0,
            Some(&mut |received, total| frames.push((received, total))),
        )
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(result.unwrap(), b"abc");
        assert_eq!(frames.last(), Some(&(3, 0)));
    }

    #[test]
    fn wave4b_no_clobber() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("file.part");
        std::fs::write(&part, b"mine").unwrap();
        let mut a = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let mut b = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        a.write_all(b"a").unwrap();
        b.write_all(b"b").unwrap();
        let first = super::publish_download(a, dir.path(), "file").unwrap();
        let second = super::publish_download(b, dir.path(), "file").unwrap();
        assert_eq!(std::fs::read(first).unwrap(), b"a");
        assert_eq!(std::fs::read(second).unwrap(), b"b");
        assert_eq!(std::fs::read(part).unwrap(), b"mine");
    }

    #[test]
    fn bridge_prefix_survives_http_and_ws() {
        for base in [
            "https://vps.example/bridge/id/",
            "https://vps.example/bridge/id",
        ] {
            assert_eq!(
                super::endpoint(base, "/api/media/1"),
                "https://vps.example/bridge/id/api/media/1"
            );
            assert_eq!(super::ws_base(base), "wss://vps.example/bridge/id");
        }
    }
    use super::*;

    fn test_config(dir: &std::path::Path) -> EngineConfig {
        EngineConfig {
            profile: "test".into(),
            profile_dir: dir.to_path_buf(),
            server_url: "http://127.0.0.1:8088".into(),
        }
    }

    #[test]
    fn wave1b_repair_public_keys() {
        use crate::crypto::{load_or_create_identity, load_or_create_identity_root};
        let db = ClientDb::profile(std::path::Path::new(":memory:")).unwrap();
        let device = load_or_create_identity(&db).unwrap().public_b64();
        let root = load_or_create_identity_root(&db).unwrap().public_b64();
        for key in ["identity_public", "identity_root_public"] {
            db.delete_setting(key).unwrap();
        }
        for _ in 0..2 {
            assert_eq!(load_or_create_identity(&db).unwrap().public_b64(), device);
            assert_eq!(
                load_or_create_identity_root(&db).unwrap().public_b64(),
                root
            );
            assert_eq!(db.get_setting("identity_public").unwrap().unwrap(), device);
            assert_eq!(
                db.get_setting("identity_root_public").unwrap().unwrap(),
                root
            );
            db.set_setting("identity_public", "broken").unwrap();
            db.set_setting("identity_root_public", "broken").unwrap();
        }
        db.set_setting("identity_secret", "broken").unwrap();
        db.delete_setting("identity_root_secret").unwrap();
        assert!(load_or_create_identity(&db).is_err());
        assert!(load_or_create_identity_root(&db).is_err());
    }

    #[test]
    fn recovery_rejects_malformed_manifest_and_nested_root() {
        let key = Engine::generate_recovery_key();
        let wrap = |id| {
            crate::crypto::wrap_identity_for_recovery_with_root(&key, id, &[1; 32], Some(&[2; 32]))
                .unwrap()
        };
        assert!(Engine::open_recovery_backup(&key, 2, &wrap("{")).is_err());
        let manifest = crate::crypto::recovery_v2_manifest("current", &[wrap("old")]).unwrap();
        assert!(Engine::open_recovery_backup(&key, 2, &wrap(&manifest)).is_err());
    }

    fn old_device_history(key: &crate::crypto::IdentityKeys) -> String {
        serde_json::to_string(&[RecoveryHistoryDevice {
            device_id: "old-device".into(),
            identity_secret: key.secret_b64(),
        }])
        .unwrap()
    }

    async fn assert_rotation_without_history(engine: &Engine, state: &messeger_server::AppState) {
        let key = Engine::generate_recovery_key();
        engine
            .create_recovery_key("password-123", &key)
            .await
            .unwrap();
        let row = state
            .db
            .security_row(&engine.current_user().unwrap().id)
            .unwrap();
        let (_, devices) =
            Engine::open_recovery_backup(&key, 2, &row.recovery_wrapped.unwrap()).unwrap();
        assert!(devices.is_empty(), "foreign device was exported");
    }

    #[tokio::test]
    async fn audit_current_device_conflict_preserves_history_and_rejects_packaging() {
        let server = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (addr, handle, state) = messeger_server::spawn_test_server_with_state(
            messeger_server::api::default_test_config(server.path()),
        )
        .await
        .unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let user = engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let key = Engine::generate_recovery_key();
        let id = engine.device_id();
        let secret = Zeroizing::new(engine.identity().secret_bytes());
        for bad in [
            crate::crypto::IdentityKeys::generate().secret_b64(),
            "broken".into(),
        ] {
            let history = [RecoveryHistoryDevice {
                device_id: id.clone(),
                identity_secret: bad,
            }];
            let raw = Zeroizing::new(serde_json::to_string(&history).unwrap());
            engine
                .db()
                .set_setting(SETTING_RECOVERY_HISTORY, &raw)
                .unwrap();
            let packed = Engine::pack_recovery_device(&key, &id, &secret, None, &history);
            let rotated = engine.create_recovery_key("password-123", &key).await;
            assert!(packed.is_err() && rotated.is_err());
            assert!(
                engine
                    .db()
                    .get_setting(SETTING_RECOVERY_HISTORY)
                    .unwrap()
                    .as_deref()
                    == Some(raw.as_str())
            );
            assert!(state
                .db
                .security_row(&user.id)
                .unwrap()
                .recovery_wrapped
                .is_none());
        }
        let duplicate = [RecoveryHistoryDevice {
            device_id: id.clone(),
            identity_secret: engine.identity().secret_b64(),
        }];
        engine
            .db()
            .set_setting(
                SETTING_RECOVERY_HISTORY,
                &serde_json::to_string(&duplicate).unwrap(),
            )
            .unwrap();
        assert_rotation_without_history(&engine, &state).await;
        assert!(
            engine
                .db()
                .get_setting(SETTING_RECOVERY_HISTORY)
                .unwrap()
                .as_deref()
                == Some("[]")
        );
        handle.abort();
    }

    #[tokio::test]
    async fn audit_rotation_aborts_on_concurrent_history_or_identity_change() {
        let server = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (addr, handle, state) = messeger_server::spawn_test_server_with_state(
            messeger_server::api::default_test_config(server.path()),
        )
        .await
        .unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let user = engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let backup = crate::crypto::export_backup_with_root(
            "password-123",
            "imported",
            &[7; 32],
            Some(&[9; 32]),
        )
        .unwrap();
        for change in ["history", "root", "import"] {
            let key = Engine::generate_recovery_key();
            let generation = engine.generation.load(Ordering::SeqCst);
            let rotation = engine.create_recovery_key("password-123", &key);
            tokio::pin!(rotation);
            // On the current-thread runtime the first poll sends the GET and
            // suspends before the local server can answer it.
            tokio::select! {
                biased;
                _ = &mut rotation => panic!("rotation finished before network I/O"),
                _ = std::future::ready(()) => {}
            }
            match change {
                "history" => engine
                    .db()
                    .set_setting(
                        SETTING_RECOVERY_HISTORY,
                        &old_device_history(&crate::crypto::IdentityKeys::generate()),
                    )
                    .unwrap(),
                "root" => engine
                    .install_identity_root(crate::crypto::IdentityRootKey::generate())
                    .unwrap(),
                _ => {
                    engine
                        .import_identity_backup(&backup, "password-123")
                        .unwrap();
                    assert_ne!(generation, engine.generation.load(Ordering::SeqCst));
                }
            }
            let raw = engine.db().get_setting(SETTING_RECOVERY_HISTORY).unwrap();
            let id = engine.device_id();
            let public = engine.identity_public_key();
            let root = engine.identity_root_public_key();
            assert!(rotation.await.is_err(), "stale rotation after {change}");
            assert!(engine.db().get_setting(SETTING_RECOVERY_HISTORY).unwrap() == raw);
            assert_eq!(engine.device_id(), id);
            assert_eq!(engine.identity_public_key(), public);
            assert_eq!(engine.identity_root_public_key(), root);
            assert!(state
                .db
                .security_row(&user.id)
                .unwrap()
                .recovery_wrapped
                .is_none());
        }
        handle.abort();
    }

    #[tokio::test]
    async fn recovery_history_follows_account_and_node_across_logout() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        let old = crate::crypto::IdentityKeys::generate();
        let history = old_device_history(&old);
        let mut nodes = Vec::new();
        for server in [&first, &second] {
            let config = messeger_server::api::default_test_config(server.path());
            let (addr, _handle, state) = messeger_server::spawn_test_server_with_state(config)
                .await
                .unwrap();
            nodes.push((format!("http://{addr}"), state));
        }
        engine.set_server_url(&nodes[0].0).unwrap();
        engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        engine
            .db()
            .set_setting(SETTING_RECOVERY_HISTORY, &history)
            .unwrap();
        engine.logout().unwrap();
        for ((url, state), name) in [(&nodes[0], "bob"), (&nodes[1], "alice")] {
            engine.set_server_url(url).unwrap();
            let user = engine
                .register(name, "password-123", None, None)
                .await
                .unwrap();
            // Even a v2 envelope addressed to the old device ID must not open.
            let envelope = encrypt_message(
                &MessagePayload::text("private"),
                "chat",
                &[RecipientKey {
                    user_id: user.id.clone(),
                    device_id: "old-device".into(),
                    public_key: old.public_key(),
                }],
            )
            .unwrap();
            let result = decrypt_with_escrow(
                &engine.db(),
                &envelope,
                "chat",
                &user.id,
                &engine.device_id(),
            );
            assert!(
                !matches!(result, Some(Ok(_))),
                "foreign history decrypted a message"
            );
            assert!(
                engine
                    .db()
                    .get_setting(SETTING_RECOVERY_HISTORY)
                    .unwrap()
                    .as_deref()
                    .unwrap_or("[]")
                    == "[]"
            );
            assert_rotation_without_history(&engine, state).await;
            engine
                .db()
                .delete_setting(SETTING_RECOVERY_HISTORY)
                .unwrap();
        }
        engine.set_server_url(&nodes[0].0).unwrap();
        engine.login("alice", "password-123").await.unwrap();
        assert!(
            engine
                .db()
                .get_setting(SETTING_RECOVERY_HISTORY)
                .unwrap()
                .as_ref()
                == Some(&history)
        );
    }

    #[tokio::test]
    async fn recovery_history_leaves_legacy_profile_out_of_rotated_package() {
        let server = tempfile::tempdir().unwrap();
        let config = messeger_server::api::default_test_config(server.path());
        let (addr, _handle, state) = messeger_server::spawn_test_server_with_state(config)
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        let legacy_key = crate::crypto::IdentityKeys::generate();
        let legacy = old_device_history(&legacy_key);
        ClientDb::profile(&cfg.db_path())
            .unwrap()
            .set_setting(SETTING_RECOVERY_HISTORY, &legacy)
            .unwrap();
        let engine = Engine::new(cfg).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let user = engine
            .register("bob", "password-123", None, None)
            .await
            .unwrap();
        assert!(engine
            .db()
            .get_setting(SETTING_RECOVERY_HISTORY)
            .unwrap()
            .is_none());
        let envelope = encrypt_message(
            &MessagePayload::text("legacy profile key"),
            "chat",
            &[RecipientKey {
                user_id: user.id,
                device_id: "old-device".into(),
                public_key: legacy_key.public_key(),
            }],
        )
        .unwrap();
        let decrypted = decrypt_with_escrow(
            &engine.db(),
            &envelope,
            "chat",
            &engine.current_user().unwrap().id,
            &engine.device_id(),
        );
        assert!(!matches!(decrypted, Some(Ok(_))));
        assert_rotation_without_history(&engine, &state).await;
        engine
            .db()
            .delete_setting(SETTING_RECOVERY_HISTORY)
            .unwrap();
        assert!(
            engine
                .profile
                .get_setting(SETTING_RECOVERY_HISTORY)
                .unwrap()
                .as_ref()
                == Some(&legacy)
        );
    }

    #[tokio::test]
    async fn wave1b_escrow_scope() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        let mut nodes = Vec::new();
        for name in ["alice", "bob"] {
            let server = tempfile::tempdir().unwrap();
            let config = messeger_server::api::default_test_config(server.path());
            let (addr, handle) = messeger_server::spawn_test_server(config).await.unwrap();
            let url = format!("http://{addr}");
            engine.set_server_url(&url).unwrap();
            engine
                .register(name, "password-123", None, None)
                .await
                .unwrap();
            if name == "alice" {
                let key = Engine::generate_recovery_key();
                engine
                    .set_recovery_mode(true, "password-123", Some(&key), true)
                    .await
                    .unwrap();
            } else {
                let resp = engine
                    .authed(engine.http.get(engine.url("/api/account/identity-backup")))
                    .unwrap()
                    .send()
                    .await
                    .unwrap();
                let mut backup: IdentityBackupDto = parse_json(resp).await.unwrap();
                let key =
                    crate::crypto::IdentityKeys::from_secret_b64(&backup.identity_secret).unwrap();
                backup.identity_secret.zeroize();
                assert_eq!(key.public_b64(), engine.identity_public_key());
            }
            nodes.push((
                url,
                engine.identity_public_key(),
                engine.device_id(),
                server,
                handle,
            ));
            engine.logout().unwrap();
        }
        assert_ne!(nodes[0].1, nodes[1].1);
        assert_ne!(nodes[0].2, nodes[1].2);
        engine.set_server_url(&nodes[0].0).unwrap();
        engine.login("alice", "password-123").await.unwrap();
        assert_eq!(engine.identity_public_key(), nodes[0].1);
        assert_eq!(engine.device_id(), nodes[0].2);
        engine.stop_ws();
        drop(engine);
        let mut cfg = test_config(dir.path());
        cfg.server_url = nodes[0].0.clone();
        let cold = Engine::new(cfg).unwrap();
        assert!(cold.restore_session().await.unwrap().is_some());
        assert_eq!(cold.identity_public_key(), nodes[0].1);
        assert_eq!(cold.device_id(), nodes[0].2);
    }

    #[tokio::test]
    async fn wave1b_snapshot_rebind() {
        let server = tempfile::tempdir().unwrap();
        let config = messeger_server::api::default_test_config(server.path());
        let (addr, _handle) = messeger_server::spawn_test_server(config).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let mut snapshot = engine.build_account_snapshot().await.unwrap();
        let saved = engine.create_saved_chat().await.unwrap();
        engine.db().delete_chat(&saved.id).unwrap();
        assert!(engine.db().chat(&saved.id).unwrap().is_none());
        let key = crate::crypto::IdentityKeys::generate();
        snapshot.device_id = uuid::Uuid::new_v4().to_string();
        snapshot.identity_secret = key.secret_b64();
        engine.device_key_published.store(false, Ordering::SeqCst);
        let id = engine
            .apply_account_snapshot(snapshot)
            .await
            .unwrap()
            .device_id
            .clone();
        assert!(engine.device_key_published.load(Ordering::SeqCst));
        assert!(engine.db().chat(&saved.id).unwrap().is_some());
        assert_eq!(
            engine
                .ws_session
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .device_id,
            id
        );
        assert!(engine.my_devices().await.unwrap().iter().any(|d| {
            d.device_id == id && d.public_key.as_deref() == Some(key.public_b64().as_str())
        }));
    }

    #[tokio::test]
    async fn wave1b_snapshot_wrong_root() {
        let server = tempfile::tempdir().unwrap();
        let config = messeger_server::api::default_test_config(server.path());
        let (addr, _handle) = messeger_server::spawn_test_server(config).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        engine
            .install_identity_root(crate::crypto::IdentityRootKey::generate())
            .unwrap();
        assert!(matches!(
            engine.build_account_snapshot().await,
            Err(EngineError::Crypto(CryptoError::BadKey(_)))
        ));
    }

    #[test]
    fn wave1a_cold_token_stays_inactive() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        ClientDb::open(cfg.db_path())
            .unwrap()
            .set_setting("token", "legacy")
            .unwrap();
        let engine = Engine::new(cfg).unwrap();
        assert!(engine.token().is_none());
        assert!(engine
            .authed(engine.http.get(engine.url("/api/me")))
            .is_err());
    }

    #[test]
    fn wave1a_return_to_first_node_clears_session() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        let first = engine.server_url();
        engine.set_server_url("http://localhost:8089").unwrap();
        *engine.token.write().unwrap() = Some("second".into());
        engine.db().set_setting("token", "second").unwrap();
        engine.alive.store(true, Ordering::SeqCst);
        engine.set_server_url(&first).unwrap();
        assert_eq!(engine.profile_info().server_url, first);
        assert!(engine.token().is_none());
        assert!(!engine.alive.load(Ordering::SeqCst));
        assert!(engine.db().get_setting("token").unwrap().is_none());
    }

    #[test]
    fn wave4a_live_delete_keeps_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(ClientDb::open(dir.path().join("client.db")).unwrap());
        let cache = MediaCache::new(db.clone(), dir.path().join("media")).unwrap();
        db.upsert_chat(&crate::db::tests::clear_test_chat("c"))
            .unwrap();
        db.insert_local_text_message("m", "c", "me", "text", 1, None)
            .unwrap();
        assert!(apply_tombstone(&db, &cache, "me", "c", "m", None).unwrap());
        assert!(db.message("m").unwrap().is_none());
        assert_eq!(db.chat_deleted_cursor("c").unwrap(), 0);
    }

    #[tokio::test]
    async fn recovery_pending_is_bound_to_profile_node_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let server = tempfile::tempdir().unwrap();
        let (addr, _handle) = messeger_server::spawn_test_server(
            messeger_server::api::default_test_config(server.path()),
        )
        .await
        .unwrap();
        let url = format!("http://{addr}");
        let client = Engine::new(test_config(dir.path())).unwrap();
        client.set_server_url(&url).unwrap();
        let alice = client
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let recovered = RecoveredDevice {
            id: client.device_id(),
            identity: crate::crypto::IdentityKeys::from_secret_bytes(
                client.identity().secret_bytes(),
            ),
            root: Some(client.identity_root()),
        };
        let root = client.identity_root_public_key();
        let scope = pending_key(&url, "ALICE");
        assert_eq!(scope, pending_key(&url, "alice"));
        assert_ne!(scope, pending_key(&url, "bob"));
        assert_ne!(scope, pending_key("http://localhost:9999", "alice"));
        client.logout().unwrap();
        client
            .save_pending(scope.clone(), Some(alice.id), &recovered, &[])
            .unwrap();
        client
            .install_identity_root(crate::crypto::IdentityRootKey::generate())
            .unwrap();
        client
            .register("bob", "password-123", None, None)
            .await
            .unwrap();
        assert_ne!(client.device_id(), recovered.id);
        assert!(client.profile.get_setting(&scope).unwrap().is_some());
        assert_eq!(
            client
                .db()
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM settings WHERE key=?1",
                    [&scope],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        client.logout().unwrap();
        client.login("alice", "password-123").await.unwrap();
        assert_eq!(client.identity_root_public_key(), root);
        assert!(client.profile.get_setting(&scope).unwrap().is_none());
        client.logout().unwrap();
        client.profile.set_setting(&scope, "{").unwrap();
        client.login("alice", "password-123").await.unwrap();
        assert_eq!(client.device_id(), recovered.id);
        assert!(client.profile.get_setting(&scope).unwrap().is_none());
    }

    #[test]
    fn recovery_device_and_escrow_transactions_abort_together() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        let db = engine.db();
        db.set_setting("device_id", "previous").unwrap();
        db.conn()
            .execute_batch(
                "CREATE TRIGGER reject_setting BEFORE INSERT ON settings
            WHEN NEW.key IN ('recovery_history','escrow_device_id')
            BEGIN SELECT RAISE(ABORT,'storage failure'); END;",
            )
            .unwrap();
        let recovered = RecoveredDevice {
            id: "replacement".into(),
            identity: crate::crypto::IdentityKeys::generate(),
            root: None,
        };
        assert!(RecoveryRollback::install(&engine, &db, &recovered, Vec::new()).is_err());
        assert_eq!(
            db.get_setting("device_id").unwrap().as_deref(),
            Some("previous")
        );
        assert!(db.get_setting("identity_public").unwrap().is_none());
        assert!(db.get_setting("identity_secret").unwrap().is_none());
        assert!(db
            .write_settings(&[
                (SETTING_ESCROW_SECRET, Some("secret")),
                (SETTING_ESCROW_DEVICE_ID, Some("id"))
            ])
            .is_err());
        assert!(db.get_setting(SETTING_ESCROW_SECRET).unwrap().is_none());
    }

    #[tokio::test]
    async fn recovery_invalid_history_or_failed_rebind_preserves_previous_keys() {
        let server = tempfile::tempdir().unwrap();
        let (addr, _handle) = messeger_server::spawn_test_server(
            messeger_server::api::default_test_config(server.path()),
        )
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let user = engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let db = engine.db();
        let original = engine.identity_public_key();
        let root = engine.identity_root_public_key();
        engine.logout().unwrap();
        for history in [
            vec![RecoveryHistoryDevice {
                device_id: "invalid".into(),
                identity_secret: "bad".into(),
            }],
            vec![],
        ] {
            let device = RecoveredDevice {
                id: "replacement".into(),
                identity: crate::crypto::IdentityKeys::generate(),
                root: Some(crate::crypto::IdentityRootKey::generate()),
            };
            let data = LoginResponse {
                user: user.clone(),
                device_id: "temp".into(),
                token: "invalid".into(),
            };
            assert!(engine
                .finish_auth_with_device(
                    data,
                    engine.generation.load(Ordering::SeqCst),
                    Some(device),
                    history
                )
                .await
                .is_err());
            assert_eq!(
                db.get_setting("identity_public").unwrap().as_ref(),
                Some(&original)
            );
            assert_eq!(engine.identity_root_public_key(), root);
            assert!(engine.saved_session().unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn wave3d_failed_login_rolls_back() {
        let server = tempfile::tempdir().unwrap();
        let config = messeger_server::api::default_test_config(server.path());
        let (addr, _handle) = messeger_server::spawn_test_server(config).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let user = engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        engine.logout().unwrap();
        let fresh = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(fresh.path())).unwrap();
        engine.set_server_url(&format!("http://{addr}")).unwrap();
        let mut events = engine.subscribe();
        let data = LoginResponse {
            user,
            device_id: engine.device_id(),
            token: "invalid".into(),
        };
        let generation = engine.generation.load(Ordering::SeqCst);
        assert!(engine.finish_auth(data, generation).await.is_err());
        assert!(engine.current_user().is_none());
        assert!(engine.saved_session().unwrap().is_none());
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, EngineEvent::Auth { .. }));
        }
    }

    #[tokio::test]
    async fn wave1a_restore_checks_signed_node() {
        let server = tempfile::tempdir().unwrap();
        let config = messeger_server::api::default_test_config(server.path());
        let (addr, _handle) = messeger_server::spawn_test_server(config).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let url = format!("http://{addr}");
        let engine = Engine::new(test_config(dir.path())).unwrap();
        engine.set_server_url(&url).unwrap();
        let user = engine
            .register("alice", "password-123", None, None)
            .await
            .unwrap();
        let mut saved = engine.saved_session().unwrap().unwrap();
        engine.stop_ws();
        drop(engine);

        let cold = Engine::new(test_config(dir.path())).unwrap();
        assert!(cold.token().is_none());
        assert!(cold.restore_session().await.unwrap().is_none());
        cold.set_verified_node(&url, &saved.key).unwrap();
        let key = std::mem::replace(&mut saved.key, "wrong".into());
        cold.profile
            .set_setting("session_v1", &serde_json::to_string(&saved).unwrap())
            .unwrap();
        assert!(cold.restore_session().await.unwrap().is_none());
        assert!(cold.token().is_none());
        saved.key = key;
        cold.profile
            .set_setting("session_v1", &serde_json::to_string(&saved).unwrap())
            .unwrap();
        assert_eq!(cold.restore_session().await.unwrap().unwrap().id, user.id);
        let info = cold.set_verified_node(&url, "rotated").unwrap();
        assert!(info.user_id.is_none());
        assert!(cold.saved_session().unwrap().is_none());
        assert!(cold.token().is_none());
    }

    #[test]
    fn server_url_comes_from_config_not_a_saved_setting() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        assert_eq!(engine.server_url(), "http://127.0.0.1:8088");

        // An address saved by an older build must not override the embedded one.
        engine
            .db()
            .set_setting("server_url", "http://192.168.1.5:8088")
            .unwrap();
        drop(engine);

        let reopened = Engine::new(test_config(dir.path())).unwrap();
        assert_eq!(reopened.server_url(), "http://127.0.0.1:8088");
    }

    #[test]
    fn invalid_server_url_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();

        assert!(engine.set_server_url("ftp://example.com").is_err());
        assert!(engine.set_server_url("not a url").is_err());
        assert_eq!(engine.server_url(), "http://127.0.0.1:8088");
    }

    #[test]
    fn native_calls_are_off_by_default_and_the_choice_persists() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        // The native media plane is an experimental opt-in for 0.6.0.
        assert!(!engine.native_calls_enabled());

        assert!(engine.set_native_calls_enabled(true).unwrap());
        assert!(engine.native_calls_enabled());
        drop(engine);

        // The preference lives in the profile's SQLite, not just in memory.
        let reopened = Engine::new(test_config(dir.path())).unwrap();
        assert!(reopened.native_calls_enabled());
        assert!(!reopened.set_native_calls_enabled(false).unwrap());
        assert!(!reopened.native_calls_enabled());
    }

    #[test]
    fn a_healthy_socket_for_the_same_session_is_reused() {
        let key = WsSessionKey {
            token: "token-1".into(),
            user_id: "user-1".into(),
            device_id: "device-1".into(),
        };

        // Cold-tray wake-up: same login, same device, worker still running.
        assert!(ws_worker_is_reusable(true, false, Some(&key), &key));

        // A different token (re-login, recovery, rebind) always redials.
        let other_token = WsSessionKey {
            token: "token-2".into(),
            ..key.clone()
        };
        assert!(!ws_worker_is_reusable(
            true,
            false,
            Some(&key),
            &other_token
        ));

        // Another device or account must not inherit this socket.
        let other_device = WsSessionKey {
            device_id: "device-2".into(),
            ..key.clone()
        };
        assert!(!ws_worker_is_reusable(
            true,
            false,
            Some(&key),
            &other_device
        ));

        // A stopped worker, a finished task and a first start all redial.
        assert!(!ws_worker_is_reusable(false, false, Some(&key), &key));
        assert!(!ws_worker_is_reusable(true, true, Some(&key), &key));
        assert!(!ws_worker_is_reusable(true, false, None, &key));
    }

    #[test]
    fn newer_payload_protocol_requires_update() {
        let payload: MessagePayload =
            serde_json::from_str(r#"{"body":"future","min_protocol_version":99}"#).unwrap();
        assert!(message_requires_update(
            MessageKind::Text,
            Some(E2E_VERSION),
            Some(&payload)
        ));
        // A normal message of today needs nothing.
        assert!(!message_requires_update(
            MessageKind::Text,
            Some(E2E_VERSION),
            Some(&MessagePayload::text("hi"))
        ));
        // Unknown kinds and newer envelopes are flagged too.
        assert!(message_requires_update(
            MessageKind::Unknown,
            Some(E2E_VERSION),
            None
        ));
        assert!(message_requires_update(
            MessageKind::Text,
            Some(E2E_VERSION + 1),
            None
        ));
    }

    #[test]
    fn update_filename_cannot_escape_the_updates_dir() {
        assert!(Engine::safe_update_filename("messeger-setup.exe"));
        assert!(!Engine::safe_update_filename("../server.db"));
        assert!(!Engine::safe_update_filename("sub/app.apk"));
        assert!(!Engine::safe_update_filename(".hidden"));
        assert!(!Engine::safe_update_filename("bad name.exe"));
    }

    /// The cold-tray window is rebuilt while the socket stays alive in Rust.
    /// `start_ws` reuses that worker, so a fresh subscriber must receive the
    /// current `Connected` status and `connection_state()` must report it.
    #[test]
    fn reused_socket_replays_the_live_status_to_a_new_subscriber() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::new(test_config(dir.path())).unwrap();
        let token = "session-token".to_string();
        let user = UserDto {
            id: "user-1".into(),
            username: "alice".into(),
            display_name: "Alice".into(),
            created_at: 0,
            public_key: None,
            is_server_admin: false,
            avatar_id: None,
            avatar_hash: None,
            bio: None,
            read_receipts_enabled: true,
            discoverable: false,
            dm_privacy: messeger_shared::DM_PRIVACY_EVERYONE.to_string(),
            legal_accepted_version: 0,
            legal_accepted_at: None,
            perk_tier: None,
            perk_expires_at: None,
        };
        *engine.token.write().unwrap() = Some(token.clone());
        *engine.me.write().unwrap() = Some(user);

        // Pretend a healthy worker is already dialled for this exact session.
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let task = runtime.spawn(async { std::future::pending::<()>().await });
        *engine.ws_task.lock().unwrap() = Some(task);
        engine.alive.store(true, Ordering::SeqCst);
        *engine.ws_session.lock().unwrap() = Some(WsSessionKey {
            token,
            user_id: "user-1".into(),
            device_id: engine.device_id(),
        });
        engine
            .ws_state
            .store(ConnectionState::Connected.as_u8(), Ordering::SeqCst);

        let mut events = engine.subscribe();
        engine.start_ws();

        match events.try_recv() {
            Ok(EngineEvent::Connection { online }) => assert!(online),
            other => panic!("expected a Connected status, got {other:?}"),
        }
        assert_eq!(engine.connection_state(), ConnectionState::Connected);

        engine.stop_ws();
        assert_eq!(engine.connection_state(), ConnectionState::Disconnected);
    }

    // P0-3: the publication used to be `let _ = …`, so one restart of the relay
    // silently left the account without a usable E2E key for this device.
    #[tokio::test]
    async fn a_device_key_publication_retries_until_it_sticks() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let result = retry_device_key(3, || {
            let attempt = calls.get();
            calls.set(attempt + 1);
            async move {
                if attempt < 2 {
                    Err(EngineError::Other(format!("relay restarted ({attempt})")))
                } else {
                    Ok(true)
                }
            }
        })
        .await;
        assert!(matches!(result, Ok(true)));
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test]
    async fn a_device_key_publication_gives_up_after_three_attempts() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let result = retry_device_key(3, || {
            calls.set(calls.get() + 1);
            async { Err(EngineError::Other("relay is down".into())) }
        })
        .await;
        assert!(
            result.is_err(),
            "a dead relay must surface, not be swallowed"
        );
        assert_eq!(calls.get(), 3);
    }

    #[tokio::test]
    async fn an_already_published_key_is_not_resent() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let result = retry_device_key(3, || {
            calls.set(calls.get() + 1);
            async { Ok(false) }
        })
        .await;
        assert!(matches!(result, Ok(false)));
        assert_eq!(calls.get(), 1);
    }
}
