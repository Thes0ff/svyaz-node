//! Messeger client core — UI-agnostic.
//!
//! * [`db`] — local SQLite (chats / messages / media_cache / settings / outbox)
//! * [`cache`] — `MediaCacheManager` with bounded LRU eviction
//! * [`compress`] — photo compression + `MediaTranscoder` (ffmpeg on Windows)
//! * [`engine`] — auth, sync, relay upload/download, event stream

pub mod cache;
pub mod chunk_cas;
pub mod compress;
pub mod crypto;
pub mod db;
pub mod engine;
pub mod files;
pub mod http;
pub mod i18n;
pub mod lan;
pub mod node_url;
pub mod search;
pub mod transport;

pub use cache::{ext_for_mime, EvictionReport, MediaCache, StoreOutcome, SETTING_CACHE_LIMIT};
pub use chunk_cas::{CasReport, CasStats, ChunkCas, CAS_BUDGET_BYTES};
#[cfg(not(target_os = "android"))]
pub use compress::FfmpegTranscoder;
pub use compress::{
    compress_photo, prepare_media, prepare_preview, MediaTranscoder, PreparedMedia,
};
pub use crypto::{fingerprint, IdentityKeys, MessagePayload};
pub use db::{
    media_category, ChatView, ClientDb, ClientDbError, DownloadedFile, KindUsage,
    MediaCategoryCount, MediaPreviewRow, MediaRow, MessageLocation, MessageView, PendingUploadRow,
    SearchHit, StorageStats, MEDIA_CATEGORIES,
};
pub use engine::{
    default_server_url, fetch_server_info, resolve_profile, ChatE2eInfo, ConnectionState,
    E2eMemberInfo, Engine, EngineConfig, EngineError, EngineEvent, LoginOutcome, MediaPayload,
    ProfileInfo, RecoveryOutcome, CHAT_HISTORY_PAGE, CHAT_INITIAL_WINDOW, SETTING_AUDIO_INPUT,
    SETTING_AUDIO_NATIVE_CALLS, SETTING_AUDIO_NOISE, SETTING_AUDIO_OUTPUT,
};
pub use files::{default_download_dir, sanitize_file_name, unique_target_path};
pub use messeger_audio_engine::{
    AudioDeviceInfo, AudioDevices, AudioLevel, AudioSettings, BackendKind, DeviceKind,
    ErrorCallback, LevelCallback, MicTestState, DEFAULT_DEVICE_ID,
};
pub use messeger_native_call::{
    CallMode, IceServerConfig as NativeIceServerConfig, NativeCallConfig, NativeCallEvent,
    NativeCallSession, NativeIceState, SdpKind, VideoCodec, VideoPacket, VideoSender,
};
pub use search::{SearchDoc, SEARCH_SCHEMA_VERSION};
pub use transport::{
    ActiveTransport, DpiConfig, Transport, TransportMode, TransportSettings, TransportWs,
};
