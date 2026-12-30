// Thin Tauri shell: every business operation is delegated to `messeger-client-core`.
// Shared by the desktop binary (`main.rs`) and the Android library entry point.

use base64::Engine as _;
#[cfg(desktop)]
use messeger_client_core::EngineEvent;
use messeger_client_core::{
    default_server_url, AudioDevices, AudioSettings, CallMode, ChatE2eInfo, ChatView,
    ConnectionState, Engine, EngineConfig, EngineError, ErrorCallback, LevelCallback, LoginOutcome,
    MediaCategoryCount, MediaPayload, MessageView, NativeCallEvent, NativeIceServerConfig,
    NativeIceState, ProfileInfo, SdpKind, SearchHit, StorageStats, TransportMode,
    TransportSettings,
};
#[cfg(desktop)]
use messeger_shared::CallParticipantState;
use messeger_shared::{
    AccountSnapshotData, AdminRecoveryCodeResponse, AdminUserDto, AvatarUploadResponse,
    BackupCodesResponse, BlockedUserDto, CallDto, CallKind, CallSignal, ChatMemberKey,
    ChatMemberRole, DirectorySearchResult, FederatedUserInfo, FeedbackCreated, FeedbackReportDto,
    FeedbackRequest, GroupFederationStatus, GroupInviteDto, GroupInviteInfo, IceConfigResponse,
    IdentityStatus, InviteCodeInfo, InviteValidation, MediaKind, MigrateInResponse,
    MigrateOutResponse, MigrationCert, MigrationPeerHint, NodeSettings, PresenceStatus,
    PrivacySettings, ReactionDto, ReleaseInfo, SecurityStatus, ServerInfoResponse, SessionInfo,
    StoragePruneResult, StorageStats as AdminStorageStats, TotpEnableResponse, TotpSetupResponse,
    UserDto, UserSearchResult, AUTO_DOWNLOAD_STEPS, CACHE_LIMIT_STEPS,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager};

#[cfg(target_os = "android")]
mod android_files;
#[cfg(target_os = "android")]
mod android_native;
pub mod autostart;
mod ble;
#[cfg(desktop)]
mod developer_feedback;
#[cfg(windows)]
mod instance;
mod language;
#[cfg(desktop)]
mod shell_log;
mod ssh;
#[cfg(target_os = "android")]
mod unified_push;
mod window_state;
use window_state::PendingWakeup;
#[cfg(desktop)]
use window_state::{
    close_action, close_decision, exit_action, CloseAction, CloseDecision, ExitAction,
};

#[cfg(desktop)]
mod afk;
#[cfg(desktop)]
mod local_server;
#[cfg(desktop)]
mod unread_indicator;
#[cfg(desktop)]
use unread_indicator::{BadgeRenderer, RgbaIcon};

/// Default independent release feed (the newest GitHub Release). The UI may
/// point at any static host with the same `latest.json` shape.
pub const DEFAULT_UPDATE_FEED_URL: &str =
    "https://github.com/Thes0ff/svyaz-node/releases/latest/download/latest.json";

/// Android/iOS never spawn a node: the same command names exist so the shared
/// handler list compiles, and every call answers with a clear refusal. The UI
/// hides the desktop-only «Запустить на этом ПК» path on mobile anyway.
#[cfg(not(desktop))]
mod local_server {
    use serde_json::Value;

    fn unavailable() -> Result<Value, String> {
        Err(crate::language::text("Local hosting is available only on desktop").to_string())
    }

    #[tauri::command]
    pub async fn local_server_pair() -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_status() -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_start() -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_stop() -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_restart() -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_update_config(_config: Value) -> Result<Value, String> {
        unavailable()
    }

    #[tauri::command]
    pub async fn local_server_pick_data_dir() -> Result<Option<String>, String> {
        Err(crate::language::text("Local hosting is available only on desktop").to_string())
    }
}

struct AppState {
    engine: Arc<Engine>,
    ratchet: Arc<std::sync::Mutex<Option<Arc<messeger_client_core::engine::ratchet::Vault>>>>,
}

/// A `svyaz-node://` link delivered by the Windows protocol handler or the
/// Android `OpenURL` intent. It survives until the React UI asks for it, so a
/// link that starts the app is never lost before the listener exists.
struct DeepLinkState(std::sync::Mutex<Option<String>>);

impl Default for DeepLinkState {
    fn default() -> Self {
        Self(std::sync::Mutex::new(None))
    }
}

/// Schemes `parseSetupLink` accepts on the client (`svyaz://` and `messeger://`
/// stay for backwards-compatible invite links).
fn is_deep_link(raw: &str) -> bool {
    let value = raw.trim().to_ascii_lowercase();
    ["svyaz-node://", "svyaz://", "messeger://"]
        .iter()
        .any(|prefix| value.starts_with(prefix))
}

/// Store the link for the next UI start. Returns `false` for a foreign argument
/// (for example a path or an autostart flag).
fn set_pending_deep_link(app: &tauri::AppHandle, raw: &str) -> bool {
    let url = raw.trim();
    if !is_deep_link(url) {
        return false;
    }
    if let Some(state) = app.try_state::<DeepLinkState>() {
        *state
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(url.to_string());
    }
    true
}

/// A running app receives the link through an event; a cold tray also gets its
/// window back. The pending copy covers a WebView that was not rebuilt yet.
fn remember_deep_link(app: &tauri::AppHandle, raw: &str) {
    if !set_pending_deep_link(app, raw) {
        return;
    }
    #[cfg(desktop)]
    wake_main_window(app);
    if let Err(error) = app.emit_to("main", "deep-link", raw.trim()) {
        tracing::debug!("deep link emit failed: {error}");
    }
}

/// Last geometry of the main window, replayed when the WebView is recreated
/// from the cold tray. Logical pixels, so a DPI change does not shrink it.
#[cfg(desktop)]
#[derive(Clone, Copy)]
struct WindowGeometry {
    width: f64,
    height: f64,
    x: Option<f64>,
    y: Option<f64>,
}

/// Desktop-only shell state: where the WebView2 profile lives and the last
/// window geometry, replayed when cold-tray mode rebuilds the WebView.
#[cfg(desktop)]
struct DesktopShell {
    profile_dir: PathBuf,
    geometry: std::sync::Mutex<Option<WindowGeometry>>,
}

#[cfg(desktop)]
impl DesktopShell {
    fn new(profile_dir: PathBuf) -> Self {
        Self {
            profile_dir,
            geometry: std::sync::Mutex::new(None),
        }
    }

    fn remember_geometry(&self, geometry: WindowGeometry) {
        *self
            .geometry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(geometry);
    }

    fn geometry(&self) -> Option<WindowGeometry> {
        *self
            .geometry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Desktop-only unread + AFK state shared by the engine-event loop, the window
/// event handlers and the tray. Separate locks keep a badge refresh from
/// blocking the idle state machine.
#[cfg(desktop)]
struct DesktopUnread {
    unread: std::sync::atomic::AtomicI64,
    badges: std::sync::Mutex<BadgeRenderer>,
    afk: std::sync::Mutex<afk::AfkTracker>,
    /// A 2 s idle-check thread is alive; prevents one thread per message.
    afk_running: std::sync::atomic::AtomicBool,
}

#[cfg(desktop)]
impl DesktopUnread {
    fn new(base: RgbaIcon) -> Self {
        Self {
            unread: std::sync::atomic::AtomicI64::new(0),
            badges: std::sync::Mutex::new(BadgeRenderer::new(base)),
            afk: std::sync::Mutex::new(afk::AfkTracker::default()),
            afk_running: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn badge(&self, unread: i64) -> RgbaIcon {
        self.badges
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .render(unread)
            .clone()
    }

    fn afk_note(
        &self,
        idle_ms: u64,
        message_id: &str,
        chat_id: &str,
        chat_title: &str,
        direct: bool,
    ) -> bool {
        self.afk
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .note(idle_ms, message_id, chat_id, chat_title, direct)
    }

    fn afk_has_missed(&self) -> bool {
        self.afk
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .has_missed()
    }

    fn afk_take_summary(&self, idle_ms: u64, unread_total: i64) -> Option<afk::AfkSummary> {
        self.afk
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_summary(idle_ms, unread_total)
    }

    fn afk_reset(&self) {
        self.afk
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reset();
    }
}

/// Copy a Tauri icon into a plain RGBA buffer the badge renderer understands.
#[cfg(desktop)]
fn rgba_from_tauri(image: &tauri::image::Image<'_>) -> RgbaIcon {
    RgbaIcon::new(image.width(), image.height(), image.rgba().to_vec())
}

#[cfg(desktop)]
fn tauri_icon(icon: &RgbaIcon) -> tauri::image::Image<'static> {
    tauri::image::Image::new_owned(icon.rgba.clone(), icon.width, icon.height)
}

/// Bundled window icon, decoded once at startup as the badge background.
#[cfg(desktop)]
fn base_desktop_icon(app: &tauri::AppHandle) -> RgbaIcon {
    if let Some(image) = app.default_window_icon() {
        return rgba_from_tauri(image);
    }
    if let Ok(image) = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png")) {
        return rgba_from_tauri(&image);
    }
    // Never leave the tray without an icon, even on an exotic bundle setup.
    RgbaIcon::solid(32, 32, [0x2F, 0x66, 0xE6, 0xFF])
}

/// Tray badge + tooltip, taskbar overlay and taskbar attention, all driven by
/// the one non-muted unread total.
#[cfg(desktop)]
fn set_desktop_unread(app: &tauri::AppHandle, unread: i64) {
    use std::sync::atomic::Ordering;
    let Some(state) = app.try_state::<DesktopUnread>() else {
        return;
    };
    let unread = unread.max(0);
    let previous = state.unread.swap(unread, Ordering::SeqCst);
    let badge = state.badge(unread);

    if let Some(tray) = app.tray_by_id("messeger-tray") {
        let _ = tray.set_icon(Some(tauri_icon(&badge)));
        let _ = tray.set_tooltip(Some(&unread_indicator::tray_tooltip(unread)));
    }

    if unread == 0 {
        // Reading everything (here or on the phone) ends a pending AFK streak.
        state.afk_reset();
    }

    let Some(window) = app.get_webview_window("main") else {
        return;
    };

    // The taskbar overlay is a Windows shell feature; other desktops only get
    // the tray badge above.
    #[cfg(windows)]
    {
        let overlay = if unread > 0 {
            Some(tauri_icon(&badge))
        } else {
            None
        };
        let _ = window.set_overlay_icon(overlay);
    }

    if unread > previous {
        let focused = main_window_state(app.clone()).focused;
        let minimized = window.is_minimized().unwrap_or(false);
        if !focused || minimized {
            // Informational keeps the taskbar button highlighted until the user
            // clicks it — exactly the “you missed something” affordance.
            let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
    }
}

/// Recompute the badge from the local database (startup, login, window wake).
/// The SQLite read runs on a worker thread: this function is called from tray
/// clicks and window events, where one slow `list_chats` would freeze input.
#[cfg(desktop)]
fn refresh_desktop_unread(app: &tauri::AppHandle) {
    let engine = app.state::<AppState>().engine.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let unread = engine.unread_total();
        let dispatch = handle.clone();
        let _ = handle.run_on_main_thread(move || set_desktop_unread(&dispatch, unread));
    });
}

#[cfg(desktop)]
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Feed one incoming engine message to the AFK state machine. Only an
/// unfocused/hidden window and a non-muted chat can contribute: a message the
/// user can see is not “missed”.
#[cfg(desktop)]
fn note_afk_message(app: &tauri::AppHandle, engine: &Engine, message: &MessageView) {
    if message.is_mine || matches!(message.kind.as_str(), "system" | "call") {
        return;
    }
    if main_window_state(app.clone()).focused {
        return;
    }
    if message.created_at > 0 && now_ms() - message.created_at > 5 * 60 * 1000 {
        // A catch-up replay of an old row, not a message missed right now.
        return;
    }
    let Ok(Some(chat)) = engine.db().chat(&message.chat_id) else {
        return;
    };
    if chat.muted {
        return;
    }
    let Some(idle) = afk::system_idle_ms() else {
        return;
    };
    let state = app.state::<DesktopUnread>();
    if state.afk_note(
        idle,
        &message.id,
        &chat.id,
        &chat.title,
        chat.kind == "direct",
    ) {
        ensure_afk_watch(app);
    }
}

/// Start the 2 s idle probe for the current streak. It exits as soon as the
/// tracker is empty, so a desktop with nothing missed spins no timer at all.
#[cfg(desktop)]
fn ensure_afk_watch(app: &tauri::AppHandle) {
    use std::sync::atomic::Ordering;
    // Polling is pointless where the OS does not expose idle time.
    if afk::system_idle_ms().is_none() {
        return;
    }
    let Some(state) = app.try_state::<DesktopUnread>() else {
        return;
    };
    if !state.afk_has_missed() {
        return;
    }
    if state.afk_running.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let Some(state) = app.try_state::<DesktopUnread>() else {
                break;
            };
            if !state.afk_has_missed() {
                break;
            }
            let Some(idle) = afk::system_idle_ms() else {
                break;
            };
            let unread = state.unread.load(Ordering::SeqCst);
            match state.afk_take_summary(idle, unread) {
                Some(summary) => {
                    // A click on the app is handled by `Focused(true)`, which
                    // already cleared the streak; stay quiet then.
                    if !main_window_state(app.clone()).focused {
                        notify_afk_summary(&app, &summary);
                    }
                    break;
                }
                None => {
                    if !state.afk_has_missed() {
                        break;
                    }
                }
            }
        }
        if let Some(state) = app.try_state::<DesktopUnread>() {
            state.afk_running.store(false, Ordering::SeqCst);
            // A message may have arrived between the last check and the return;
            // start a fresh streak instead of leaving it unobserved.
            if state.afk_has_missed() {
                ensure_afk_watch(&app);
            }
        }
    });
}

/// Single “while you were away” notification. The chat id rides in the payload,
/// so a click on it reopens the right conversation from the cold tray too.
#[cfg(desktop)]
fn notify_afk_summary(app: &tauri::AppHandle, summary: &afk::AfkSummary) {
    let engine = app.state::<AppState>().engine.clone();
    let preview = notify_preview_enabled(&engine);
    let phrase = unread_indicator::unread_message_phrase(summary.count as i64);
    let text = format!("{} {}", summary.count, phrase);
    let body = if preview && summary.chats == 1 {
        match (&summary.chat_title, summary.direct) {
            (Some(title), true) => crate::language::localized!("{text} from {title}", text, title),
            (Some(title), false) => crate::language::localized!("{text} in “{title}”", text, title),
            _ => text,
        }
    } else {
        // Privacy mode never names the sender; the count alone is safe.
        text
    };

    use tauri_plugin_notification::NotificationExt;
    let mut builder = app
        .notification()
        .builder()
        .title(crate::language::text("While you were away"))
        .body(&body);
    if let Some(chat_id) = &summary.chat_id {
        builder = builder.extra("chat_id", chat_id);
    }
    if let Err(error) = builder.show() {
        tracing::debug!("afk summary notification failed: {error}");
    }
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Run SQLite, file and decrypt work on the blocking pool. A synchronous Tauri
/// command executes on the window event-loop thread, so a 500-message feed read
/// or a media decrypt there freezes painting and input for its whole duration.
/// The UI awaits the same promise it always did, so call sites do not change.
async fn blocking<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    match tauri::async_runtime::spawn_blocking(f).await {
        Ok(result) => result,
        Err(e) => Err(format!("blocking task: {e}")),
    }
}

fn decode_payload(data_b64: &str) -> Result<Vec<u8>, String> {
    let raw = match data_b64.find("base64,") {
        Some(idx) => &data_b64[idx + "base64,".len()..],
        None => data_b64,
    };
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|e| format!("base64: {e}"))
}

// -- queries ----------------------------------------------------------------

#[tauri::command]
fn engine_info(state: tauri::State<'_, AppState>) -> ProfileInfo {
    state.engine.profile_info()
}

#[tauri::command]
fn cache_limit_options() -> Vec<u64> {
    CACHE_LIMIT_STEPS.to_vec()
}

#[tauri::command]
fn auto_download_options() -> Vec<u64> {
    AUTO_DOWNLOAD_STEPS.to_vec()
}

#[tauri::command]
async fn restore_session(state: tauri::State<'_, AppState>) -> Result<Option<UserDto>, String> {
    let engine = state.engine.clone();
    engine.restore_session().await.map_err(err)
}

/// Live socket status for a UI that was rebuilt while the worker kept running
/// (Windows cold tray). `restore_session` may have emitted `Connection` before
/// the fresh window attached its listener.
#[tauri::command]
fn connection_state(state: tauri::State<'_, AppState>) -> ConnectionState {
    state.engine.connection_state()
}

#[tauri::command]
fn connection_route(state: tauri::State<'_, AppState>) -> &'static str {
    state.engine.connection_route()
}

#[tauri::command]
async fn lan_pair_start(
    state: tauri::State<'_, AppState>,
    code: String,
) -> Result<messeger_client_core::engine::PairView, String> {
    let engine = state.engine.clone();
    blocking(move || tauri::async_runtime::block_on(engine.lan_pair_start(&code)).map_err(err))
        .await
}

#[tauri::command]
async fn lan_pair_poll(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<messeger_client_core::engine::PairView, String> {
    let engine = state.engine.clone();
    blocking(move || tauri::async_runtime::block_on(engine.lan_pair_poll(&id)).map_err(err)).await
}

#[tauri::command]
async fn lan_pair_cancel(state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine.lan_pair_cancel(&id);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn lan_settings(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    blocking(move || {
        let user=engine.current_user().ok_or(crate::language::text("Sign in to your account"))?;
        let nodes=engine.db().lan_nodes().map_err(err)?;
        Ok(serde_json::json!({"nodes":nodes,"binding":format!("{}:{}",user.id,engine.identity_root_public_key())}))
    }).await
}

#[tauri::command]
async fn lan_probe(url: String) -> Result<messeger_shared::NodeInfoResponse, String> {
    messeger_client_core::lan::verify_trusted_node(&url, None)
        .await
        .map_err(err)
}

#[tauri::command]
async fn lan_add(
    state: tauri::State<'_, AppState>,
    url: String,
    public_key: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || tauri::async_runtime::block_on(engine.add_lan(&url, &public_key)).map_err(err))
        .await
}

#[tauri::command]
async fn lan_update(
    state: tauri::State<'_, AppState>,
    node_id: String,
    enabled: Option<bool>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.db().update_lan(&node_id, enabled).map_err(err)).await
}

/// Transport selector state for «Сеть и транспорт».
#[tauri::command]
async fn get_transport_settings(
    state: tauri::State<'_, AppState>,
) -> Result<TransportSettings, String> {
    let engine = state.engine.clone();
    Ok(engine.get_transport_settings().await)
}

#[tauri::command]
async fn set_transport_mode(
    state: tauri::State<'_, AppState>,
    mode: TransportMode,
) -> Result<TransportSettings, String> {
    let engine = state.engine.clone();
    engine.set_transport_mode(mode).await.map_err(err)
}

#[tauri::command]
async fn list_chats(state: tauri::State<'_, AppState>) -> Result<Vec<ChatView>, String> {
    let engine = state.engine.clone();
    blocking(move || engine.list_chats().map_err(err)).await
}

#[tauri::command]
async fn open_chat(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<Vec<MessageView>, String> {
    let engine = state.engine.clone();
    // Cheap bookkeeping stays on the IPC thread so "which chat is visible" is
    // never assigned out of order when the user switches chats quickly. A new
    // generation also stops the relay refresh of the previous chat.
    let generation = engine.begin_chat_switch();
    engine.enter_chat(&chat_id).map_err(err)?;
    // The relay pass (deletions + catch-up) runs *after* the local tail is on
    // its way to the UI: a click must never wait for the network. It is
    // cancelled at the next page boundary once another chat is opened.
    let background = engine.clone();
    let background_chat = chat_id.clone();
    tauri::async_runtime::spawn(async move {
        background
            .refresh_chat_in_background(background_chat, generation)
            .await;
    });
    blocking(move || engine.chat_window(&chat_id).map_err(err)).await
}

#[tauri::command]
fn leave_chat(state: tauri::State<'_, AppState>) {
    state.engine.leave_chat();
}

/// Resolve where a message lives so “jump to message” can route a channel
/// comment to its `ChannelComments` thread and a feed post to the timeline.
#[tauri::command]
async fn message_location(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<Option<messeger_client_core::MessageLocation>, String> {
    let engine = state.engine.clone();
    blocking(move || engine.message_location(&message_id).map_err(err)).await
}

/// Open a chat at a specific message: the feed window is centred on the target
/// so it is present even when it is older than the newest 500 rows.
#[tauri::command]
async fn open_chat_at(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    message_id: String,
) -> Result<Vec<MessageView>, String> {
    let engine = state.engine.clone();
    let generation = engine.begin_chat_switch();
    engine.enter_chat(&chat_id).map_err(err)?;
    let background = engine.clone();
    let background_chat = chat_id.clone();
    tauri::async_runtime::spawn(async move {
        background
            .refresh_chat_in_background(background_chat, generation)
            .await;
    });
    blocking(move || engine.messages_at(&chat_id, &message_id).map_err(err)).await
}

/// One page of local history above the first visible bubble. Reads SQLite only:
/// the relay delivered it during catch-up, so scrolling up never hits the
/// network and never re-decrypts the whole chat.
#[tauri::command]
async fn older_messages(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    before_id: String,
    limit: Option<i64>,
) -> Result<Vec<MessageView>, String> {
    let engine = state.engine.clone();
    let limit = limit.unwrap_or(messeger_client_core::CHAT_HISTORY_PAGE);
    blocking(move || {
        engine
            .older_messages(&chat_id, &before_id, limit)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn get_setting(
    state: tauri::State<'_, AppState>,
    key: String,
) -> Result<Option<String>, String> {
    // SQLite lives behind one mutex shared with catch-up and the search writer;
    // a synchronous read here would stall the window event loop behind them.
    let engine = state.engine.clone();
    blocking(move || engine.db().get_setting(&key).map_err(err)).await
}

#[tauri::command]
async fn set_setting(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    key: String,
    value: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let db_key = key.clone();
    let db_value = value.clone();
    blocking(move || engine.db().set_setting(&db_key, &db_value).map_err(err)).await?;
    // Window/tray handlers read these two flags from atomics on the main thread.
    #[cfg(desktop)]
    if let Some(settings) = app.try_state::<ShellSettings>() {
        settings.apply(&key, &value);
    }
    #[cfg(not(desktop))]
    let _ = (&app, &key, &value);
    Ok(())
}

#[cfg(desktop)]
struct TrayLabels(Vec<(tauri::menu::MenuItem<tauri::Wry>, &'static str)>);

#[tauri::command]
async fn set_ui_language(
    app: tauri::AppHandle,
    locale: String,
    automatic: Option<bool>,
) -> Result<(), String> {
    language::set(locale == "ru");
    #[cfg(target_os = "android")]
    android_native::set_language(
        &app,
        if automatic == Some(true) {
            "auto"
        } else {
            &locale
        },
    )
    .await?;
    #[cfg(not(target_os = "android"))]
    let _ = automatic;
    #[cfg(desktop)]
    blocking(move || {
        if let Some(labels) = app.try_state::<TrayLabels>() {
            for (item, label) in &labels.0 {
                let _ = item.set_text(language::text(label));
            }
        }
        local_server::refresh_tray(&app);
        let unread = app
            .state::<DesktopUnread>()
            .unread
            .load(std::sync::atomic::Ordering::SeqCst);
        if let Some(tray) = app.tray_by_id("messeger-tray") {
            let _ = tray.set_tooltip(Some(&unread_indicator::tray_tooltip(unread)));
        }
        let profile = app.state::<AppState>().engine.profile_info().profile;
        update_window_title(app, unread, profile);
        Ok(())
    })
    .await?;
    #[cfg(not(desktop))]
    let _ = app;
    Ok(())
}

/// Desktop window title shows the total unread counter: `(2) Связь — профиль alice`.
#[tauri::command]
fn update_window_title(app: tauri::AppHandle, unread: i64, profile: String) {
    #[cfg(desktop)]
    {
        if let Some(window) = app.get_webview_window("main") {
            let title = if unread > 0 {
                crate::language::localized!("({unread}) Svyaz — profile {profile}", unread, profile)
            } else {
                crate::language::localized!("Svyaz — profile {profile}", profile)
            };
            let _ = window.set_title(&title);
        }
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, unread, profile);
    }
}

#[tauri::command]
async fn storage_stats(state: tauri::State<'_, AppState>) -> Result<StorageStats, String> {
    // Walks the media cache on disk; off the window event loop.
    let engine = state.engine.clone();
    blocking(move || engine.storage_stats().map_err(err)).await
}

#[tauri::command]
async fn chat_e2e_info(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<ChatE2eInfo, String> {
    let engine = state.engine.clone();
    engine.chat_e2e_info(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn chat_federation_status(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<GroupFederationStatus, String> {
    let engine = state.engine.clone();
    engine.chat_federation_status(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn media_payload(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MediaPayload, String> {
    let engine = state.engine.clone();
    blocking(move || engine.media_payload(&message_id).map_err(err)).await
}

/// Status/mime/size only. The bytes travel through [`media_bytes`] as a raw
/// response instead of a base64 string inside JSON.
#[tauri::command]
async fn media_payload_meta(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MediaPayload, String> {
    let engine = state.engine.clone();
    blocking(move || engine.media_payload_meta(&message_id).map_err(err)).await
}

/// Raw decrypted media bytes. Tauri turns this into an `ArrayBuffer` on the JS
/// side, so a 40 MiB video no longer costs a 54 MiB base64 string plus a UTF-8
/// copy through the IPC bridge. An empty body means "not on disk"; the caller
/// relies on `media_payload_meta.status` for the reason.
#[tauri::command]
async fn media_bytes(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<tauri::ipc::Response, String> {
    let engine = state.engine.clone();
    let bytes = blocking(move || engine.media_bytes(&message_id).map_err(err)).await?;
    Ok(tauri::ipc::Response::new(bytes.unwrap_or_default()))
}

/// Stage 2D: the locally cached encrypted-preview thumbnail (base64, ≤ 50 KiB).
#[tauri::command]
async fn media_preview_payload(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MediaPayload, String> {
    let engine = state.engine.clone();
    blocking(move || engine.preview_payload(&message_id).map_err(err)).await
}

/// Stage 2D: repair a preview that is not on this device (storage wipe).
#[tauri::command]
async fn download_media_preview(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MediaPayload, String> {
    let engine = state.engine.clone();
    engine
        .download_media_preview(&message_id)
        .await
        .map_err(err)
}

// -- mutations --------------------------------------------------------------

#[tauri::command]
async fn login(
    state: tauri::State<'_, AppState>,
    username: String,
    password: String,
) -> Result<LoginResult, String> {
    let engine = state.engine.clone();
    let outcome = engine.login(&username, &password).await.map_err(err)?;
    Ok(match outcome {
        LoginOutcome::Done(user) => LoginResult::Done { user },
        LoginOutcome::TwoFactor { challenge_token } => LoginResult::TwoFactor { challenge_token },
    })
}

/// Login reply for the UI: a finished session or a pending second factor.
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum LoginResult {
    Done { user: Box<UserDto> },
    TwoFactor { challenge_token: String },
}

/// Serialisable result of a password recovery.
#[derive(serde::Serialize)]
struct RecoveryResultUi {
    user: UserDto,
    strict: bool,
    restored_identity: bool,
    new_recovery_key: Option<String>,
}

#[tauri::command]
async fn login_two_factor(
    state: tauri::State<'_, AppState>,
    challenge_token: String,
    code: String,
) -> Result<UserDto, String> {
    let engine = state.engine.clone();
    engine
        .login_two_factor(&challenge_token, &code)
        .await
        .map_err(err)
}

#[tauri::command]
async fn recover_with_admin_code(
    state: tauri::State<'_, AppState>,
    username: String,
    code: String,
    new_password: String,
) -> Result<RecoveryResultUi, String> {
    let engine = state.engine.clone();
    let outcome = engine
        .recover_with_admin_code(&username, &code, &new_password)
        .await
        .map_err(err)?;
    Ok(RecoveryResultUi {
        user: outcome.user,
        strict: outcome.strict,
        restored_identity: outcome.restored_identity,
        new_recovery_key: outcome.new_recovery_key,
    })
}

#[tauri::command]
async fn recover_with_key(
    state: tauri::State<'_, AppState>,
    saved_key: String,
    username: String,
    recovery_key: String,
    new_password: String,
    second_factor: String,
) -> Result<RecoveryResultUi, String> {
    let engine = state.engine.clone();
    let outcome = engine
        .recover_with_key(
            &saved_key,
            &username,
            &recovery_key,
            &new_password,
            &second_factor,
        )
        .await
        .map_err(err)?;
    Ok(RecoveryResultUi {
        user: outcome.user,
        strict: outcome.strict,
        restored_identity: outcome.restored_identity,
        new_recovery_key: outcome.new_recovery_key,
    })
}

#[tauri::command]
async fn security_status(state: tauri::State<'_, AppState>) -> Result<SecurityStatus, String> {
    let engine = state.engine.clone();
    engine.security_status().await.map_err(err)
}

#[tauri::command]
async fn totp_setup(
    state: tauri::State<'_, AppState>,
    current_password: String,
) -> Result<TotpSetupResponse, String> {
    let engine = state.engine.clone();
    engine.totp_setup(&current_password).await.map_err(err)
}

#[tauri::command]
async fn totp_enable(
    state: tauri::State<'_, AppState>,
    code: String,
) -> Result<TotpEnableResponse, String> {
    let engine = state.engine.clone();
    engine.totp_enable(&code).await.map_err(err)
}

#[tauri::command]
async fn totp_disable(
    state: tauri::State<'_, AppState>,
    current_password: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.totp_disable(&current_password).await.map_err(err)
}

#[tauri::command]
async fn regenerate_backup_codes(
    state: tauri::State<'_, AppState>,
    current_password: String,
) -> Result<BackupCodesResponse, String> {
    let engine = state.engine.clone();
    engine
        .regenerate_backup_codes(&current_password)
        .await
        .map_err(err)
}

#[tauri::command]
async fn create_recovery_key(
    state: tauri::State<'_, AppState>,
    current_password: String,
    saved_key: String,
) -> Result<String, String> {
    let engine = state.engine.clone();
    engine
        .create_recovery_key(&current_password, &saved_key)
        .await
        .map_err(err)
}

/// Generate a key for UI confirmation only; this command never sends it.
#[tauri::command]
fn generate_recovery_key() -> String {
    Engine::generate_recovery_key()
}

#[tauri::command]
async fn set_recovery_mode(
    state: tauri::State<'_, AppState>,
    strict: bool,
    current_password: String,
    saved_key: Option<String>,
    consent: bool,
) -> Result<SecurityStatus, String> {
    let engine = state.engine.clone();
    engine
        .set_recovery_mode(strict, &current_password, saved_key.as_deref(), consent)
        .await
        .map_err(err)
}

#[tauri::command]
async fn delete_recovery_key(
    state: tauri::State<'_, AppState>,
    current_password: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .delete_recovery_key(&current_password)
        .await
        .map_err(err)
}

#[tauri::command]
async fn admin_issue_recovery_code(
    state: tauri::State<'_, AppState>,
    user_id: String,
) -> Result<AdminRecoveryCodeResponse, String> {
    let engine = state.engine.clone();
    engine
        .admin_issue_recovery_code(&user_id)
        .await
        .map_err(err)
}

#[tauri::command]
async fn admin_revoke_recovery_codes(
    state: tauri::State<'_, AppState>,
    user_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .admin_revoke_recovery_codes(&user_id)
        .await
        .map_err(err)
}

#[tauri::command]
async fn admin_reset_totp(
    state: tauri::State<'_, AppState>,
    user_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.admin_reset_totp(&user_id).await.map_err(err)
}

#[tauri::command]
async fn restore_identity_from_escrow(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let engine = state.engine.clone();
    engine.restore_identity_from_escrow().await.map_err(err)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)] // Flat IPC fields shared with the web dispatcher.
async fn register(
    state: tauri::State<'_, AppState>,
    saved_key: String,
    username: String,
    password: String,
    display_name: Option<String>,
    invite_code: Option<String>,
    accepted_legal_version: Option<u32>,
    checks: messeger_shared::LegalChecks,
) -> Result<UserDto, String> {
    let engine = state.engine.clone();
    engine
        .register_with_recovery(
            &username,
            &password,
            display_name.as_deref(),
            invite_code.as_deref(),
            accepted_legal_version,
            checks,
            &saved_key,
        )
        .await
        .map_err(err)
}

#[tauri::command]
async fn accept_legal(
    state: tauri::State<'_, AppState>,
    version: u32,
    checks: messeger_shared::LegalChecks,
) -> Result<UserDto, String> {
    let engine = state.engine.clone();
    engine.accept_legal(version, checks).await.map_err(err)
}

/// Reply of `POST /api/setup/claim` for the first-admin wizard. A failure is a
/// value, not a rejected promise, because the UI needs the HTTP status to tell
/// an expired link from a used one and from an already configured node.
#[derive(serde::Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum SetupClaimResult {
    Ok { user: Box<UserDto> },
    Failed { http_status: u16, message: String },
}

#[tauri::command]
async fn setup_claim(
    state: tauri::State<'_, AppState>,
    saved_key: String,
    setup_token: String,
    username: String,
    password: String,
    display_name: Option<String>,
) -> Result<SetupClaimResult, String> {
    let engine = state.engine.clone();
    let outcome = engine
        .setup_claim_with_recovery(
            &setup_token,
            &username,
            &password,
            display_name.as_deref(),
            &saved_key,
        )
        .await;
    Ok(match outcome {
        Ok(user) => SetupClaimResult::Ok {
            user: Box::new(user),
        },
        Err(EngineError::SetupClaim { status, message }) => SetupClaimResult::Failed {
            http_status: status,
            message,
        },
        Err(error) => SetupClaimResult::Failed {
            http_status: 0,
            message: error.to_string(),
        },
    })
}

/// Hand a startup deep link to the login screen once and forget it.
#[tauri::command]
fn take_pending_deep_link(state: tauri::State<'_, DeepLinkState>) -> Option<String> {
    state
        .0
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[tauri::command]
async fn logout(app: tauri::AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    #[cfg(desktop)]
    state.engine.developer_inbox.clear();
    state
        .ratchet
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let engine = state.engine.clone();
    #[cfg(target_os = "android")]
    unified_push::forget(&app).await;
    let result = engine.logout_remote().await.map_err(err);
    #[cfg(target_os = "android")]
    android_native::sync(&app, None).await;
    // A stale call flag would keep the next profile in “call” mode and pin the
    // cold tray forever. Logout is the one place that owns the reset.
    engine.stop_native_call();
    set_native_call_active(false);
    // The login screen must not inherit the previous profile's badge or an
    // “пока вас не было” summary.
    #[cfg(desktop)]
    if result.is_ok() {
        set_desktop_unread(&app, 0);
        if let Some(state) = app.try_state::<DesktopUnread>() {
            state.afk_reset();
        }
    }
    #[cfg(not(desktop))]
    let _ = app;
    result
}

/// Password-protected identity backup (Stage 7.1). The returned JSON contains
/// only ciphertext, so it can be copied to a new installation verbatim.
#[tauri::command]
async fn export_identity_backup(
    state: tauri::State<'_, AppState>,
    password: String,
) -> Result<String, String> {
    // Argon2id deliberately burns CPU for ~0.5 s: never on the UI thread.
    let engine = state.engine.clone();
    blocking(move || engine.export_identity_backup(&password).map_err(err)).await
}

#[tauri::command]
async fn import_identity_backup(
    state: tauri::State<'_, AppState>,
    backup: String,
    password: String,
) -> Result<String, String> {
    // Same Argon2id cost as the export path.
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .import_identity_backup(&backup, &password)
            .map_err(err)
    })
    .await
}

/// Local public root key/fingerprint/id, independent of the network. Stage 4A.
#[derive(serde::Serialize)]
struct PortableIdentityRoot {
    public_key: String,
    fingerprint: String,
    identity_id: String,
}

#[tauri::command]
async fn portable_identity_root(
    state: tauri::State<'_, AppState>,
) -> Result<PortableIdentityRoot, String> {
    let engine = state.engine.clone();
    blocking(move || {
        Ok(PortableIdentityRoot {
            public_key: engine.identity_root_public_key(),
            fingerprint: engine.identity_root_fingerprint(),
            identity_id: engine.identity_root_id(),
        })
    })
    .await
}

#[tauri::command]
async fn identity_status(state: tauri::State<'_, AppState>) -> Result<IdentityStatus, String> {
    let engine = state.engine.clone();
    engine.identity_status().await.map_err(err)
}

#[tauri::command]
async fn bind_identity(state: tauri::State<'_, AppState>) -> Result<IdentityStatus, String> {
    let engine = state.engine.clone();
    engine.bind_identity().await.map_err(err)
}

/// Portable encrypted account snapshot (Argon2id + XChaCha20). Stage 4A.
#[tauri::command]
async fn export_account_snapshot(
    state: tauri::State<'_, AppState>,
    password: String,
) -> Result<String, String> {
    let engine = state.engine.clone();
    let snapshot = engine.build_account_snapshot().await.map_err(err)?;
    // Argon2id deliberately burns CPU for ~0.5 s: never on the UI thread.
    blocking(move || {
        messeger_client_core::crypto::encrypt_account_snapshot(&password, &snapshot).map_err(err)
    })
    .await
}

#[tauri::command]
async fn export_account_snapshot_with_recovery_key(
    state: tauri::State<'_, AppState>,
    recovery_key: String,
) -> Result<String, String> {
    let engine = state.engine.clone();
    let snapshot = engine.build_account_snapshot().await.map_err(err)?;
    blocking(move || {
        messeger_client_core::crypto::encrypt_account_snapshot_with_recovery_key(
            &recovery_key,
            &snapshot,
        )
        .map_err(err)
    })
    .await
}

#[tauri::command]
async fn import_account_snapshot(
    state: tauri::State<'_, AppState>,
    file: String,
    password: String,
) -> Result<AccountSnapshotData, String> {
    let engine = state.engine.clone();
    blocking(move || {
        tauri::async_runtime::block_on(engine.import_account_snapshot(&file, &password))
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn import_account_snapshot_with_recovery_key(
    state: tauri::State<'_, AppState>,
    file: String,
    recovery_key: String,
) -> Result<AccountSnapshotData, String> {
    let engine = state.engine.clone();
    blocking(move || {
        tauri::async_runtime::block_on(
            engine.import_account_snapshot_with_recovery_key(&file, &recovery_key),
        )
        .map_err(err)
    })
    .await
}

#[tauri::command]
async fn migration_peer_hints(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<MigrationPeerHint>, String> {
    let engine = state.engine.clone();
    blocking(move || Ok(engine.migration_peer_hints())).await
}

#[tauri::command]
async fn issue_migration_cert(
    state: tauri::State<'_, AppState>,
    new_username: String,
    new_node_id: String,
    new_node_url: String,
) -> Result<MigrationCert, String> {
    let engine = state.engine.clone();
    engine
        .issue_migration_cert(&new_username, &new_node_id, &new_node_url)
        .await
        .map_err(err)
}

#[tauri::command]
async fn account_migrate_out(
    state: tauri::State<'_, AppState>,
    cert: MigrationCert,
) -> Result<MigrateOutResponse, String> {
    let engine = state.engine.clone();
    engine.migrate_out(&cert).await.map_err(err)
}

#[tauri::command]
async fn account_migrate_in(
    state: tauri::State<'_, AppState>,
    cert: MigrationCert,
    peers: Option<Vec<MigrationPeerHint>>,
) -> Result<MigrateInResponse, String> {
    let engine = state.engine.clone();
    match peers {
        Some(peers) => engine.migrate_in(&cert, peers).await.map_err(err),
        None => engine.migrate_in_with_hints(&cert).await.map_err(err),
    }
}

#[tauri::command]
async fn server_info(state: tauri::State<'_, AppState>) -> Result<ServerInfoResponse, String> {
    let engine = state.engine.clone();
    engine.server_info().await.map_err(err)
}

#[tauri::command]
async fn validate_invite(
    state: tauri::State<'_, AppState>,
    code: String,
) -> Result<InviteValidation, String> {
    let engine = state.engine.clone();
    engine.validate_invite(&code).await.map_err(err)
}

#[tauri::command]
async fn revoke_invite(state: tauri::State<'_, AppState>, code: String) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.revoke_invite(&code).await.map_err(err)
}

#[tauri::command]
async fn admin_users(state: tauri::State<'_, AppState>) -> Result<Vec<AdminUserDto>, String> {
    let engine = state.engine.clone();
    engine.admin_users().await.map_err(err)
}

#[tauri::command]
async fn developer_feedback_config_status(
    state: tauri::State<'_, AppState>,
) -> Result<messeger_client_core::engine::feedback_sender::FeedbackStatus, String> {
    state
        .engine
        .developer_feedback_config_status()
        .await
        .map_err(String::from)
}

#[tauri::command]
async fn submit_developer_feedback(
    state: tauri::State<'_, AppState>,
    payload: messeger_shared::DeveloperFeedbackPayload,
) -> Result<(), String> {
    state
        .engine
        .submit_developer_feedback(payload)
        .await
        .map_err(String::from)
}

#[tauri::command]
async fn submit_feedback(
    state: tauri::State<'_, AppState>,
    request: FeedbackRequest,
) -> Result<FeedbackCreated, String> {
    let engine = state.engine.clone();
    engine.submit_feedback(request).await.map_err(err)
}

#[tauri::command]
async fn admin_feedback(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<FeedbackReportDto>, String> {
    let engine = state.engine.clone();
    engine.admin_feedback().await.map_err(err)
}

#[tauri::command]
async fn admin_set_feedback_status(
    state: tauri::State<'_, AppState>,
    id: String,
    status: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .admin_set_feedback_status(&id, &status)
        .await
        .map_err(err)
}

#[tauri::command]
async fn list_sessions(state: tauri::State<'_, AppState>) -> Result<Vec<SessionInfo>, String> {
    let engine = state.engine.clone();
    engine.list_sessions().await.map_err(err)
}

#[tauri::command]
async fn revoke_session(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.revoke_session(&session_id).await.map_err(err)
}

#[tauri::command]
async fn change_password(
    state: tauri::State<'_, AppState>,
    current_password: String,
    new_password: String,
    revoke_other_sessions: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .change_password(&current_password, &new_password, revoke_other_sessions)
        .await
        .map_err(err)
}

#[tauri::command]
async fn create_invite(
    state: tauri::State<'_, AppState>,
    max_uses: Option<i64>,
    ttl_hours: Option<i64>,
    label: Option<String>,
) -> Result<InviteCodeInfo, String> {
    let engine = state.engine.clone();
    engine
        .create_invite(max_uses, ttl_hours, label.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
async fn list_invites(state: tauri::State<'_, AppState>) -> Result<Vec<InviteCodeInfo>, String> {
    let engine = state.engine.clone();
    engine.list_invites().await.map_err(err)
}

#[tauri::command]
async fn ice_config(state: tauri::State<'_, AppState>) -> Result<IceConfigResponse, String> {
    let engine = state.engine.clone();
    engine.ice_config().await.map_err(err)
}

/// No generic fetch proxy: only the two public onboarding documents, no redirects.
#[tauri::command]
async fn fetch_node_document(
    url: String,
    document: String,
    timeout_ms: u64,
) -> Result<(u16, String), String> {
    messeger_client_core::node_url::node_base(&url).map_err(err)?;
    if !matches!(document.as_str(), "info" | "legal") {
        return Err(crate::language::text("Unknown node document").into());
    }
    let failed = |_| crate::language::text("Node unavailable").to_string();
    let mut response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_millis(timeout_ms.clamp(1, 15000)))
        .build()
        .map_err(failed)?
        .get(format!("{}/api/node/{document}", url.trim_end_matches('/')))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(failed)?;
    let status = response.status();
    let mut bytes = Vec::new();
    if status.is_success() {
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err(crate::language::text("Node response too large").into());
            }
            bytes.extend_from_slice(&chunk);
        }
    }
    Ok((
        status.as_u16(),
        String::from_utf8(bytes).map_err(|_| crate::language::text("Invalid node response"))?,
    ))
}

#[tauri::command]
async fn verify_node_signature(public_key: [u8; 32], signature: Vec<u8>, payload: Vec<u8>) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let (Ok(key), Ok(sig)) = (
        VerifyingKey::from_bytes(&public_key),
        Signature::from_slice(&signature),
    ) else {
        return false;
    };
    key.verify_strict(&payload, &sig).is_ok()
}

#[cfg(test)]
mod node_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn lan_probe_stops_at_redirect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /api/node/info "));
            stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://example.org/\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        });
        assert_eq!(
            fetch_node_document(url, "info".into(), 3000)
                .await
                .unwrap()
                .0,
            307
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn lan_signature_rejects_tampering() {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let sig = key.sign(b"node").to_bytes().to_vec();
        assert!(verify_node_signature(public, sig.clone(), b"node".to_vec()).await);
        assert!(!verify_node_signature(public, sig, b"other".to_vec()).await);
    }
}

/// Persist the relay address (kept for tooling; the consumer UI never shows it).
#[tauri::command]
async fn set_server_url(
    state: tauri::State<'_, AppState>,
    url: String,
    public_key: String,
) -> Result<ProfileInfo, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_verified_node(&url, &public_key).map_err(err)).await
}

#[tauri::command]
async fn create_chat(
    state: tauri::State<'_, AppState>,
    peer_username: String,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine.create_chat(&peer_username).await.map_err(err)
}

/// Resolve `name` or `name@node` on the home node; remote peers come back with
/// their device keys so the normal E2E send path works unchanged.
#[tauri::command]
async fn resolve_federated_user(
    state: tauri::State<'_, AppState>,
    handle: String,
) -> Result<FederatedUserInfo, String> {
    let engine = state.engine.clone();
    engine.resolve_federated_user(&handle).await.map_err(err)
}

/// Stage 2C: search the verified cross-node nickname directory.
#[tauri::command]
async fn directory_search(
    state: tauri::State<'_, AppState>,
    query: String,
) -> Result<Vec<DirectorySearchResult>, String> {
    let engine = state.engine.clone();
    engine.directory_search(&query).await.map_err(err)
}

#[tauri::command]
async fn get_privacy(state: tauri::State<'_, AppState>) -> Result<PrivacySettings, String> {
    let engine = state.engine.clone();
    engine.privacy().await.map_err(err)
}

#[tauri::command]
async fn update_privacy(
    state: tauri::State<'_, AppState>,
    discoverable: Option<bool>,
    dm_privacy: Option<String>,
) -> Result<PrivacySettings, String> {
    let engine = state.engine.clone();
    engine
        .update_privacy(discoverable, dm_privacy.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
async fn accept_chat_request(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine.accept_chat_request(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn decline_chat_request(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    block_user: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .decline_chat_request(&chat_id, block_user)
        .await
        .map_err(err)
}

#[tauri::command]
async fn node_management(
    state: tauri::State<'_, AppState>,
    method: String,
    path: String,
    data: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    blocking(move || {
        tauri::async_runtime::block_on(engine.node_management(
            &method,
            &path,
            data.unwrap_or_default(),
        ))
        .map_err(err)
    })
    .await
}

#[tauri::command]
async fn probe_migration_node(
    state: tauri::State<'_, AppState>,
    url: String,
) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    blocking(move || tauri::async_runtime::block_on(engine.probe_migration_node(&url)).map_err(err))
        .await
}

#[tauri::command]
async fn admin_bridge(
    state: tauri::State<'_, AppState>,
    action: String,
    data: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    blocking(move || {
        tauri::async_runtime::block_on(engine.admin_bridge(&action, data.unwrap_or_default()))
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn admin_node_settings(state: tauri::State<'_, AppState>) -> Result<NodeSettings, String> {
    let engine = state.engine.clone();
    engine.admin_node_settings().await.map_err(err)
}

#[tauri::command]
async fn admin_set_node_settings(
    state: tauri::State<'_, AppState>,
    directory_public: bool,
) -> Result<NodeSettings, String> {
    let engine = state.engine.clone();
    engine
        .admin_set_node_settings(directory_public)
        .await
        .map_err(err)
}

/// Stage 2D: change the media retention mode without touching the directory.
#[tauri::command]
async fn admin_set_media_retention(
    state: tauri::State<'_, AppState>,
    mode: String,
    max_disk_gb: Option<u64>,
    ttl_days: Option<i64>,
) -> Result<NodeSettings, String> {
    let engine = state.engine.clone();
    engine
        .admin_set_media_retention(&mode, max_disk_gb, ttl_days)
        .await
        .map_err(err)
}

#[tauri::command]
async fn admin_storage_stats(
    state: tauri::State<'_, AppState>,
) -> Result<AdminStorageStats, String> {
    let engine = state.engine.clone();
    engine.admin_storage_stats().await.map_err(err)
}

#[tauri::command]
async fn admin_storage_prune(
    state: tauri::State<'_, AppState>,
) -> Result<StoragePruneResult, String> {
    let engine = state.engine.clone();
    engine.admin_storage_prune().await.map_err(err)
}

#[tauri::command]
async fn create_group_chat(
    state: tauri::State<'_, AppState>,
    title: String,
    description: Option<String>,
    invitee_ids: Vec<String>,
    member_handles: Option<Vec<String>>,
    is_channel: Option<bool>,
    comments_enabled: Option<bool>,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine
        .create_group_chat_with_handles(
            &title,
            description.as_deref(),
            &invitee_ids,
            &member_handles.unwrap_or_default(),
            is_channel.unwrap_or(false),
            comments_enabled.unwrap_or(false),
        )
        .await
        .map_err(err)
}

#[tauri::command]
async fn update_channel_settings(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    is_channel: Option<bool>,
    comments_enabled: Option<bool>,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine
        .update_channel_settings(&chat_id, is_channel, comments_enabled)
        .await
        .map_err(err)
}

#[tauri::command]
async fn get_post_comments(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    post_id: String,
    before_seq: Option<i64>,
) -> Result<Vec<MessageView>, String> {
    let engine = state.engine.clone();
    engine
        .get_post_comments(&chat_id, &post_id, before_seq)
        .await
        .map_err(err)
}

#[tauri::command]
async fn send_post_comment(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    post_id: String,
    body: String,
    reply_to_message_id: Option<String>,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine
        .send_post_comment(&chat_id, &post_id, &body, reply_to_message_id.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn send_post_comment_media(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    post_id: String,
    kind: String,
    filename: String,
    mime: String,
    data_b64: String,
    duration_ms: Option<i64>,
    caption: Option<String>,
    album_id: Option<String>,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    let media_kind: MediaKind = kind.parse().map_err(err)?;
    let bytes = decode_payload(&data_b64)?;
    engine
        .send_post_comment_media_with_album(
            &chat_id,
            &post_id,
            media_kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption.as_deref(),
            album_id.as_deref(),
        )
        .await
        .map_err(err)
}

#[tauri::command]
async fn mark_channel_views(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    message_ids: Vec<String>,
) -> Result<Vec<messeger_shared::ChannelViewCount>, String> {
    let engine = state.engine.clone();
    engine
        .mark_channel_views(&chat_id, &message_ids)
        .await
        .map_err(err)
}

#[tauri::command]
async fn search_users(
    state: tauri::State<'_, AppState>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<UserSearchResult>, String> {
    let engine = state.engine.clone();
    engine.search_users(&query, limit).await.map_err(err)
}

#[tauri::command]
async fn recent_contacts(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<UserSearchResult>, String> {
    let engine = state.engine.clone();
    engine.recent_contacts(None).await.map_err(err)
}

#[tauri::command]
async fn list_group_invites(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<GroupInviteDto>, String> {
    let engine = state.engine.clone();
    engine.group_invites().await.map_err(err)
}

#[tauri::command]
async fn accept_group_invite(
    state: tauri::State<'_, AppState>,
    invite_id: String,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine.accept_group_invite(&invite_id).await.map_err(err)
}

#[tauri::command]
async fn decline_group_invite(
    state: tauri::State<'_, AppState>,
    invite_id: String,
) -> Result<Vec<GroupInviteDto>, String> {
    let engine = state.engine.clone();
    engine.decline_group_invite(&invite_id).await.map_err(err)
}

#[tauri::command]
async fn group_chat_invites(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<Vec<GroupInviteInfo>, String> {
    let engine = state.engine.clone();
    engine.group_chat_invites(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn invite_to_group(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    user_ids: Vec<String>,
) -> Result<Vec<GroupInviteInfo>, String> {
    let engine = state.engine.clone();
    engine
        .invite_to_group(&chat_id, &user_ids)
        .await
        .map_err(err)
}

#[tauri::command]
async fn cancel_group_invite(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    invite_id: String,
) -> Result<Vec<GroupInviteInfo>, String> {
    let engine = state.engine.clone();
    engine
        .cancel_group_invite(&chat_id, &invite_id)
        .await
        .map_err(err)
}

#[tauri::command]
async fn create_saved_chat(state: tauri::State<'_, AppState>) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine.create_saved_chat().await.map_err(err)
}

#[tauri::command]
async fn ratchet_action(
    state: tauri::State<'_, AppState>,
    action: String,
    chat_id: String,
    value: Option<String>,
) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    let slot = state.ratchet.clone();
    let value = zeroize::Zeroizing::new(value.unwrap_or_default());
    blocking(move || tauri::async_runtime::block_on(async move {
        use serde_json::json;
        let failed=||crate::language::text("Could not verify keys or transition chain. Check the connection and v3/fed3 support.").to_string();
        if action=="unlock" {
            let v=engine.unlock_ratchet(&value).await.map_err(|_|crate::language::text("Check your local password and node support for v3").to_string())?;
            *slot.lock().unwrap_or_else(|e|e.into_inner())=Some(v);
            return Ok(json!({"status":"available"}));
        }
        if action=="lock" {slot.lock().unwrap_or_else(|e|e.into_inner()).take();engine.lock_ratchet().map_err(|_|failed())?;return Ok(json!({"status":"locked"}));}
        let active=slot.lock().unwrap_or_else(|e|e.into_inner()).clone();
        let Some(v)=active else{return Ok(json!({"status":if engine.protected_chat(&chat_id){"locked"}else{"legacy"}}))};
        match action.as_str(){
            "preview"|"approve"=>return v.vote(&engine,&chat_id,(action=="approve").then_some(value.as_str())).await.map_err(|_|failed()),
            "send"=>{
                if engine.connection_route()=="lan_fallback" || (engine.ble_enabled() && engine.connection_route()=="offline"){return Err(crate::language::text("BLE/LAN offline routing is unavailable for chats with upgraded encryption").into());}
                v.send_body(&engine,&chat_id,&value).await.map_err(|_|failed())?;
            }
            "status"=>{},
            _=>return Err(failed()),
        }
        v.view(&engine,&chat_id).map_err(|_|crate::language::text("Session expired. Unlock storage and check device keys.").to_string())
    })).await
}

#[tauri::command]
async fn group_call_crypto(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    action: String,
    data: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let engine = state.engine.clone();
    let vault = state
        .ratchet
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| crate::language::text("Secure E2EE storage locked").to_string())?;
    blocking(move || {
        tauri::async_runtime::block_on(async move {
            use serde_json::json;
            let failed = || crate::language::text("Could not verify secure call").to_string();
            if action == "init" {
                return vault.call_init(&engine, &chat_id).map_err(|_| failed());
            }
            let head = data
                .get("head")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(failed)?
                .to_string();
            match action.as_str() {
                "exchange" => {
                    let request = data.get("request").cloned().ok_or_else(failed)?;
                    vault
                        .call_exchange(&engine, &chat_id, &head, request)
                        .await
                        .map_err(|_| failed())
                }
                "open" => {
                    let packet = data
                        .get("packet")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(failed)?;
                    vault
                        .call_open(&engine, &chat_id, &head, packet)
                        .map_err(|_| failed())
                }
                "seal" => {
                    let target = data
                        .get("target")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(failed)?;
                    let event = data.get("event").cloned().ok_or_else(failed)?;
                    let packet = vault
                        .call_seal(&engine, &chat_id, &head, target, event)
                        .await
                        .map_err(|_| failed())?;
                    Ok(json!(packet))
                }
                _ => Err(failed()),
            }
        })
    })
    .await
}

#[tauri::command]
async fn send_text(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    body: String,
    reply_to_message_id: Option<String>,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine
        .send_text(&chat_id, &body, reply_to_message_id.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
async fn edit_message(
    state: tauri::State<'_, AppState>,
    message_id: String,
    body: String,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine.edit_message(&message_id, &body).await.map_err(err)
}

#[tauri::command]
async fn delete_message(
    state: tauri::State<'_, AppState>,
    message_id: String,
    for_everyone: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .delete_message(&message_id, for_everyone)
        .await
        .map_err(err)
}

#[tauri::command]
async fn toggle_reaction(
    state: tauri::State<'_, AppState>,
    message_id: String,
    emoji: String,
) -> Result<Vec<ReactionDto>, String> {
    let engine = state.engine.clone();
    engine
        .toggle_reaction(&message_id, &emoji)
        .await
        .map_err(err)
}

#[tauri::command]
async fn search_messages(
    state: tauri::State<'_, AppState>,
    chat_id: Option<String>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<SearchHit>, String> {
    let engine = state.engine.clone();
    let limit = limit.unwrap_or(200);
    blocking(move || {
        engine
            .search_messages(chat_id.as_deref(), &query, limit)
            .map_err(err)
    })
    .await
}

#[tauri::command]
fn send_typing(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    is_typing: bool,
) -> Result<(), String> {
    state.engine.send_typing(&chat_id, is_typing).map_err(err)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn send_media(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    kind: String,
    filename: String,
    mime: String,
    data_b64: String,
    duration_ms: Option<i64>,
    caption: Option<String>,
    album_id: Option<String>,
    reply_to: Option<String>,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    let media_kind: MediaKind = kind.parse().map_err(err)?;
    let bytes = decode_payload(&data_b64)?;
    engine
        .send_media_with_options(
            &chat_id,
            media_kind,
            filename,
            mime,
            bytes,
            duration_ms,
            caption.as_deref(),
            album_id.as_deref(),
            reply_to.as_deref(),
        )
        .await
        .map_err(err)
}

#[tauri::command]
fn cancel_upload(state: tauri::State<'_, AppState>, message_id: String) -> bool {
    state.engine.cancel_upload(&message_id)
}

#[tauri::command]
async fn resume_upload(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine.resume_upload(&message_id).await.map_err(err)
}

#[tauri::command]
async fn pending_uploads(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<messeger_client_core::PendingUploadRow>, String> {
    let engine = state.engine.clone();
    blocking(move || engine.pending_uploads().map_err(err)).await
}

#[tauri::command]
async fn forward_message(
    state: tauri::State<'_, AppState>,
    message_id: String,
    target_chat_id: String,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine
        .forward_message(&message_id, &target_chat_id)
        .await
        .map_err(err)
}

#[tauri::command]
async fn send_call_history(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    payload: String,
    call_id: Option<String>,
) -> Result<MessageView, String> {
    let engine = state.engine.clone();
    engine
        .send_call_history(&chat_id, &payload, call_id.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
async fn pin_message(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    message_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.pin_message(&chat_id, &message_id).await.map_err(err)
}

#[tauri::command]
async fn unpin_message(state: tauri::State<'_, AppState>, chat_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.unpin_message(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn set_chat_muted(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    muted: bool,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_chat_muted(&chat_id, muted).map_err(err)).await
}

#[tauri::command]
async fn set_chat_pinned(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    pinned: bool,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_chat_pinned_chat(&chat_id, pinned).map_err(err)).await
}

#[tauri::command]
async fn set_chat_archived(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    archived: bool,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_chat_archived(&chat_id, archived).map_err(err)).await
}

#[tauri::command]
async fn mark_chat_read(state: tauri::State<'_, AppState>, chat_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine.mark_chat_read(&chat_id);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn set_chat_marked_unread(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    unread: bool,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_chat_marked_unread(&chat_id, unread).map_err(err)).await
}

/// “Очистить историю”: local rows, cached media and search documents.
#[tauri::command]
async fn clear_chat_history(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.clear_chat_history(&chat_id).map_err(err)).await
}

/// “Удалить чат” in a direct chat: wipe locally and hide the row until a new
/// message arrives. The relay copy is never touched.
#[tauri::command]
async fn delete_chat(state: tauri::State<'_, AppState>, chat_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.delete_chat_local(&chat_id).map_err(err)).await
}

#[tauri::command]
async fn set_disappear_ttl(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    ttl_secs: i64,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_disappear_ttl(&chat_id, ttl_secs).map_err(err)).await
}

#[tauri::command]
async fn pin_status(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let engine = state.engine.clone();
    blocking(move || engine.pin_enabled().map_err(err)).await
}

#[tauri::command]
async fn set_pin(state: tauri::State<'_, AppState>, pin: String) -> Result<(), String> {
    // Argon2 hashing is deliberately slow; never on the window event loop.
    let engine = state.engine.clone();
    blocking(move || engine.set_pin(&pin).map_err(err)).await
}

#[tauri::command]
async fn verify_pin(state: tauri::State<'_, AppState>, pin: String) -> Result<bool, String> {
    let engine = state.engine.clone();
    blocking(move || engine.verify_pin(&pin).map_err(err)).await
}

#[tauri::command]
async fn clear_pin(state: tauri::State<'_, AppState>, pin: String) -> Result<bool, String> {
    let engine = state.engine.clone();
    blocking(move || engine.clear_pin(&pin).map_err(err)).await
}

#[tauri::command]
async fn list_blocked_users(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<BlockedUserDto>, String> {
    let engine = state.engine.clone();
    engine.refresh_blocked_users().await.map_err(err)
}

#[tauri::command]
async fn block_user(
    state: tauri::State<'_, AppState>,
    user_id: String,
) -> Result<Vec<BlockedUserDto>, String> {
    let engine = state.engine.clone();
    engine.block_user(&user_id).await.map_err(err)
}

#[tauri::command]
async fn unblock_user(
    state: tauri::State<'_, AppState>,
    user_id: String,
) -> Result<Vec<BlockedUserDto>, String> {
    let engine = state.engine.clone();
    engine.unblock_user(&user_id).await.map_err(err)
}

#[tauri::command]
fn current_platform() -> String {
    std::env::consts::OS.to_string()
}

/// Presence reported by the mobile shell: `online` when the app is in front of
/// the user, `offline` as soon as the WebView goes to the background. Desktop
/// never calls this (its status comes from the Rust idle watchdog) and older
/// UIs simply do not invoke it.
#[tauri::command]
fn set_presence(state: tauri::State<'_, AppState>, status: String) {
    if let Some(status) = PresenceStatus::parse(&status) {
        state.engine.set_presence(status);
    }
}

/// Version of this build; the UI compares it with the newest published release.
#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
async fn check_update(
    state: tauri::State<'_, AppState>,
    platform: String,
) -> Result<Option<ReleaseInfo>, String> {
    let engine = state.engine.clone();
    engine.check_update(&platform).await.map_err(err)
}

#[tauri::command]
async fn download_update(
    state: tauri::State<'_, AppState>,
    release: ReleaseInfo,
) -> Result<String, String> {
    let engine = state.engine.clone();
    let path = engine.download_update(&release).await.map_err(err)?;
    Ok(path.to_string_lossy().to_string())
}

/// Fetch the independent release manifest (`latest.json`).
///
/// The shell performs the request so the WebView never needs a CORS exception
/// for an arbitrary operator feed, and so the URL rules stay in one place
/// (`Engine::fetch_update_manifest`): **https only**, no credentials, plain
/// `http` solely for a loopback dev host, 512 KiB cap. The version and platform
/// decision happens in `updateFeed.ts`, which the Node tests cover.
#[tauri::command]
async fn check_app_update(
    state: tauri::State<'_, AppState>,
    feed_url: Option<String>,
) -> Result<String, String> {
    let raw = feed_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(crate::DEFAULT_UPDATE_FEED_URL)
        .to_string();
    let engine = state.engine.clone();
    engine.fetch_update_manifest(&raw).await.map_err(err)
}
/// Download an installer from the independent manifest into the profile and
/// verify its SHA-256 before the UI offers to launch it.
#[tauri::command]
async fn download_app_update(
    state: tauri::State<'_, AppState>,
    url: String,
    filename: String,
    sha256: Option<String>,
) -> Result<String, String> {
    let engine = state.engine.clone();
    let path = engine
        .download_update_from(&url, &filename, sha256.as_deref().unwrap_or(""))
        .await
        .map_err(err)?;
    Ok(path.to_string_lossy().to_string())
}

/// Legacy fallback for platforms without a signed desktop installer.
#[tauri::command]
async fn install_update(path: String) -> Result<(), String> {
    if cfg!(any(target_os = "windows", target_os = "linux")) {
        return Err(crate::language::text("Use the signed update in Settings").into());
    }
    blocking(move || {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(crate::language::text("empty update path").into());
        }
        if !std::path::Path::new(trimmed).exists() {
            return Err(crate::language::text("update file not found").into());
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(trimmed)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "linux"))
        ))]
        {
            std::process::Command::new("xdg-open")
                .arg(trimmed)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
}

/// Desktop: seamless signed update through `tauri-plugin-updater`.
///
/// The frontend shows the progress bar from the `desktop-update-progress`
/// events. Everything the NSIS installer has to replace is released before
/// installation: the WebSocket worker, the tantivy writer (the Windows updater
/// calls `std::process::exit`, which skips `Drop`) and the tray icon. User data
/// stays in the profile directory and is never touched.
#[tauri::command]
async fn install_desktop_update(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    feed_url: String,
    version: String,
    sha256: String,
) -> Result<(), String> {
    #[cfg(desktop)]
    {
        static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = INSTALL
            .try_lock()
            .map_err(|_| crate::language::text("Update already in progress"))?;
        install_desktop_update_inner(app, state.engine.clone(), feed_url, version, sha256).await
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, feed_url, version, sha256);
        Err(crate::language::text("automatic updates are available only on desktop").into())
    }
}

#[cfg(desktop)]
fn desktop_updater<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    target: &str,
) -> tauri_plugin_updater::UpdaterBuilder {
    use tauri_plugin_updater::UpdaterExt;
    // The updater uses reqwest 0.13 with rustls-no-provider. The core's
    // reqwest 0.12 client does not register a process-wide provider.
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Same pure-Rust build policy as the transport crate (no aws-lc/CMake).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    app.updater_builder()
        .target(target)
        .restart_after_install(true)
        .configure_client(|client| {
            client
                .https_only(true)
                .connect_timeout(std::time::Duration::from_secs(15))
                .read_timeout(std::time::Duration::from_secs(60))
                .timeout(std::time::Duration::from_secs(900))
        })
}

#[cfg(desktop)]
async fn install_desktop_update_inner(
    app: tauri::AppHandle,
    engine: Arc<Engine>,
    feed_url: String,
    expected_version: String,
    expected_sha: String,
) -> Result<(), String> {
    let _ = app.emit(
        "desktop-update-progress",
        serde_json::json!({ "phase": "checking" }),
    );

    #[cfg(target_os = "linux")]
    if app.env().appimage.is_none() {
        return Err(crate::language::text("Linux automatic updates require AppImage").into());
    }
    // Revalidate the signed, size-limited feed. Never trust a WebView-supplied digest
    // or let the plugin fetch a second, possibly different, manifest.
    let text = engine.fetch_update_manifest(&feed_url).await.map_err(err)?;
    let manifest: serde_json::Value = serde_json::from_str(&text).map_err(err)?;
    let target = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let asset = &manifest["platforms"][&target];
    let sha = asset["sha256"]
        .as_str()
        .ok_or(crate::language::text("No SHA-256 for this platform"))?
        .to_ascii_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(crate::language::text("Invalid installer SHA-256").into());
    }
    if sha != expected_sha || manifest["version"] != expected_version {
        return Err(crate::language::text("Release changed. Check for updates again.").into());
    }
    let builder = desktop_updater(&app, &target);
    #[cfg(windows)]
    let builder = {
        let handle = app.clone();
        // ShellExecute can still fail after this hook. Tauri's default cleanup
        // hides every window and clears IPC resources, preventing retry.
        builder.on_before_exit(move || prepare_update_exit(&handle))
    };
    let updater = builder.build().map_err(err)?;
    let update = updater
        .restore_update(manifest)
        .map_err(err)?
        .ok_or(crate::language::text("No new versions found"))?;
    let url = &update.download_url;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(
            crate::language::text("Enter an HTTPS installer URL without credentials").into(),
        );
    }

    let version = update.version.clone();
    tracing::info!("desktop update {version}: downloading");

    let progress_app = app.clone();
    let progress_version = version.clone();
    let mut downloaded: u64 = 0;
    let bytes = update
        .download(
            move |chunk, total| {
                downloaded += chunk as u64;
                let _ = progress_app.emit(
                    "desktop-update-progress",
                    serde_json::json!({
                        "phase": "downloading",
                        "downloaded": downloaded,
                        "total": total.unwrap_or(0),
                        "version": progress_version,
                    }),
                );
            },
            || {
                let _ = app.emit(
                    "desktop-update-progress",
                    serde_json::json!({"phase":"verifying"}),
                );
            },
        )
        .await
        .map_err(|e| {
            use tauri_plugin_updater::Error as UpdaterError;
            match e {
                UpdaterError::Minisign(_)
                | UpdaterError::Base64(_)
                | UpdaterError::SignatureUtf8(_)
                | UpdaterError::SignedVersionMismatch { .. }
                | UpdaterError::MissingSignedVersion => {
                    crate::language::localized!("Minisign signature error: {e}", e)
                }
                UpdaterError::ReleaseNotFound
                | UpdaterError::TargetNotFound(_)
                | UpdaterError::TargetsNotFound(_) => {
                    crate::language::text("The server does not yet offer an update for this version. Download the installer manually.")
                        .to_string()
                }
                UpdaterError::Reqwest(e) if e.is_timeout() => {
                    crate::language::text("Download timed out").into()
                }
                UpdaterError::Reqwest(e) => crate::language::localized!("Network error: {}", e.without_url()),
                _ => crate::language::localized!("Download failed: {e}", e),
            }
        })?;

    blocking(move || {
        verify_installer_sha(&bytes, &sha)?;
        if engine.has_native_call()
            || engine.active_call().is_some()
            || engine.audio_mic_test_running()
        {
            return Err(crate::language::text(
                "End the call or microphone test and retry installation",
            )
            .into());
        }
        let _ = app.emit(
            "desktop-update-progress",
            serde_json::json!({ "phase": "installing", "version": version }),
        );

        if let Err(e) = update.install(&bytes) {
            #[cfg(windows)]
            if IS_QUITTING.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let _ = setup_tray(&app);
                local_server::spawn_autostart(app.clone());
                engine.start_ws();
            }
            return Err(crate::language::localized!("Installation failed: {e}", e));
        }

        // Windows exits inside `install()` after launching the NSIS installer in
        // passive mode. macOS/Linux keep running and are restarted here.
        #[cfg(not(target_os = "windows"))]
        {
            prepare_update_exit(&app);
            let _ = app.emit(
                "desktop-update-progress",
                serde_json::json!({ "phase": "restarting", "version": version }),
            );
            app.restart();
        }
        #[cfg(target_os = "windows")]
        Ok(())
    })
    .await
}

#[cfg(desktop)]
fn verify_installer_sha(bytes: &[u8], expected: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    if hex::encode(Sha256::digest(bytes)) != expected {
        return Err(crate::language::text("Installer SHA-256 does not match the manifest").into());
    }
    Ok(())
}

#[cfg(all(test, desktop))]
#[test]
fn updater_rejects_modified_installer() {
    let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(verify_installer_sha(b"abc", sha).is_ok());
    assert!(verify_installer_sha(b"abd", sha).is_err());
}

#[cfg(all(test, desktop))]
mod updater_tests {
    use super::*;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    fn updater(target: &str) -> tauri_plugin_updater::Updater {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let mut context = mock_context(noop_assets());
        context.config_mut().plugins = serde_json::from_value(config["plugins"].clone()).unwrap();
        let app = mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().build())
            .build(context)
            .unwrap();
        desktop_updater(app.handle(), target).build().unwrap()
    }

    #[test]
    fn updater_rejects_invalid_minisign() {
        let manifest = serde_json::json!({"version":"1.0.0", "platforms":{
            "windows-x86_64":{"url":"https://example.org/setup.exe", "signature":"bad!", "sha256":"00"}
        }});
        let update = updater("windows-x86_64")
            .restore_update(manifest)
            .unwrap()
            .unwrap();
        assert!(matches!(
            update.verify(b"abc"),
            Err(tauri_plugin_updater::Error::Base64(_))
        ));
    }

    #[test]
    #[ignore = "downloads both published desktop packages; never installs them"]
    fn updater_verify_published_release() {
        tauri::async_runtime::block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let engine = Engine::new(EngineConfig {
                profile: "updater".into(),
                profile_dir: dir.path().to_owned(),
                server_url: "http://127.0.0.1:8088".into(),
            })
            .unwrap();
            let url = DEFAULT_UPDATE_FEED_URL.replace("latest/download/", "download/v1.0.0/");
            let manifest: serde_json::Value =
                serde_json::from_str(&engine.fetch_update_manifest(&url).await.unwrap()).unwrap();
            for target in ["windows-x86_64", "linux-x86_64"] {
                let update = updater(target)
                    .restore_update(manifest.clone())
                    .unwrap()
                    .unwrap();
                let mut bytes = update.download(|_, _| {}, || {}).await.unwrap();
                let sha = manifest["platforms"][target]["sha256"].as_str().unwrap();
                verify_installer_sha(&bytes, sha).unwrap();
                bytes[0] ^= 1;
                assert!(update.verify(&bytes).is_err());
                assert!(verify_installer_sha(&bytes, sha).is_err());
            }
        });
    }
}

#[cfg(desktop)]
fn prepare_update_exit(app: &tauri::AppHandle) {
    IS_QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
    drop(app.remove_tray_by_id("messeger-tray"));
    if let Some(toast) = app.get_webview_window("toast") {
        let _ = toast.destroy();
    }
    // Keep ownership of SQLite and the profile mutex until process exit so a
    // second launch cannot race the checkpoint. Bound cleanup before NSIS.
    let engine = app.state::<AppState>().engine.clone();
    let (done, wait) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("update-client".into())
        .spawn(move || {
            engine.stop_ws();
            engine.stop_audio_mic_test();
            engine.stop_native_call();
            engine.db().flush_search_index();
            engine.checkpoint_db();
            let _ = done.send(());
        });
    local_server::stop_for_update(app, QUIT_NODE_GRACE);
    let _ = wait.recv_timeout(QUIT_SHUTDOWN_BUDGET);
}

#[tauri::command]
async fn export_sync_bundle(
    state: tauri::State<'_, AppState>,
    passphrase: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.export_sync_bundle(&passphrase).await.map_err(err)
}

#[tauri::command]
async fn import_sync_bundle(
    state: tauri::State<'_, AppState>,
    passphrase: String,
) -> Result<usize, String> {
    let engine = state.engine.clone();
    engine.import_sync_bundle(&passphrase).await.map_err(err)
}

#[tauri::command]
async fn save_chat_draft(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    draft: Option<String>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .set_chat_draft(&chat_id, draft.as_deref())
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn notify(app: tauri::AppHandle, title: String, body: String) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|e| e.to_string())
}

/// Open a web link in the system browser. Only http(s) URLs are accepted so a
/// crafted message body cannot launch arbitrary handlers on the host.
#[tauri::command]
async fn open_external(url: String) -> Result<(), String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(crate::language::text("only HTTP(S) links allowed").into());
    }
    #[cfg(target_os = "android")]
    android_files::open_url(url)?;
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "android", target_os = "ios"))
    ))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tokio::test]
async fn open_external_rejects_non_web_handlers() {
    for url in [
        "intent://update",
        "file:///update.apk",
        "javascript:void(0)",
    ] {
        assert!(open_external(url.to_owned()).await.is_err());
    }
}

#[tauri::command]
async fn upload_my_avatar(
    state: tauri::State<'_, AppState>,
    data_b64: String,
) -> Result<AvatarUploadResponse, String> {
    let engine = state.engine.clone();
    let bytes = decode_payload(&data_b64)?;
    engine.upload_my_avatar(bytes).await.map_err(err)
}

#[tauri::command]
async fn delete_my_avatar(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.delete_my_avatar().await.map_err(err)
}

#[tauri::command]
async fn upload_chat_avatar(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    data_b64: String,
) -> Result<AvatarUploadResponse, String> {
    let engine = state.engine.clone();
    let bytes = decode_payload(&data_b64)?;
    engine
        .upload_chat_avatar(&chat_id, bytes)
        .await
        .map_err(err)
}

#[tauri::command]
async fn delete_chat_avatar(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.delete_chat_avatar(&chat_id).await.map_err(err)
}

#[tauri::command]
async fn avatar_data(
    state: tauri::State<'_, AppState>,
    avatar_id: String,
    hash: String,
) -> Result<String, String> {
    let engine = state.engine.clone();
    let bytes = engine.avatar_bytes(&avatar_id, &hash).await.map_err(err)?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[tauri::command]
async fn set_cache_limit(
    state: tauri::State<'_, AppState>,
    bytes: u64,
) -> Result<StorageStats, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_cache_limit(bytes).map_err(err)).await
}

#[tauri::command]
async fn clear_cache(state: tauri::State<'_, AppState>) -> Result<StorageStats, String> {
    // Deleting the cache touches thousands of files and rows.
    let engine = state.engine.clone();
    blocking(move || engine.clear_cache().map_err(err)).await
}

#[tauri::command]
async fn clear_cache_filtered(
    state: tauri::State<'_, AppState>,
    chat_id: Option<String>,
    types: Vec<String>,
    include_protected: bool,
) -> Result<StorageStats, String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .clear_cache_filtered(chat_id, types, include_protected)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn set_media_protected(
    state: tauri::State<'_, AppState>,
    message_id: String,
    protected: bool,
) -> Result<StorageStats, String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .set_media_protected(&message_id, protected)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn auto_download_max_bytes(state: tauri::State<'_, AppState>) -> Result<u64, String> {
    let engine = state.engine.clone();
    blocking(move || Ok(engine.auto_download_max_bytes())).await
}

#[tauri::command]
async fn set_auto_download_max_bytes(
    state: tauri::State<'_, AppState>,
    bytes: u64,
) -> Result<u64, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_auto_download_max_bytes(bytes).map_err(err)).await
}

#[tauri::command]
async fn download_deferred_media(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<MediaPayload, String> {
    let engine = state.engine.clone();
    engine
        .download_deferred_media_meta(&message_id)
        .await
        .map_err(err)
}

/// Save one attachment into the user download folder with real byte progress.
///
/// The ciphertext is streamed to disk, decrypted frame by frame and written
/// there; only progress events and the final path reach the UI, so a 200 MiB
/// file never crosses the IPC bridge.
#[tauri::command]
async fn download_file_with_progress(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<messeger_client_core::DownloadedFile, String> {
    let engine = state.engine.clone();
    let dir = file_download_dir(&app)?;
    engine
        .download_file_to(&message_id, &dir)
        .await
        .map_err(err)
}

/// Stop an in-flight save. The `.download` part stays on disk, so pressing
/// «Скачать» again resumes from the byte it reached.
#[tauri::command]
fn cancel_file_download(state: tauri::State<'_, AppState>, message_id: String) {
    state.engine.cancel_file_download(&message_id);
}

/// Open a file that is already on this device. Never downloads: a missing file
/// returns an error and the UI switches back to «Скачать».
#[tauri::command]
async fn open_downloaded_file(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let file = blocking(move || engine.downloaded_file(&message_id).map_err(err)).await?;
    let file = file.ok_or_else(|| crate::language::text("file not downloaded yet").to_string())?;
    open_saved_path(Path::new(&file.path), &file.mime)
}

/// Show the saved file in the OS file manager (Windows: Explorer with the file
/// selected). A no-op on Android, where the share sheet is the useful action.
#[tauri::command]
async fn reveal_downloaded_file(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let file = blocking(move || engine.downloaded_file(&message_id).map_err(err)).await?;
    let file = file.ok_or_else(|| crate::language::text("file not downloaded yet").to_string())?;
    reveal_saved_path(Path::new(&file.path))
}

/// Android: offer the saved file through the share sheet (`ACTION_SEND`).
#[tauri::command]
async fn share_downloaded_file(
    state: tauri::State<'_, AppState>,
    message_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let file = blocking(move || engine.downloaded_file(&message_id).map_err(err)).await?;
    let file = file.ok_or_else(|| crate::language::text("file not downloaded yet").to_string())?;
    #[cfg(target_os = "android")]
    {
        android_files::share_file(Path::new(&file.path), &file.mime)
    }
    #[cfg(not(target_os = "android"))]
    {
        open_saved_path(Path::new(&file.path), &file.mime)
    }
}

/// Downloads folder for attachments: `Downloads/Связь` on desktop and the
/// app-specific external `Download/Связь` on Android (covered by the manifest
/// `FileProvider` paths).
fn file_download_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    #[cfg(desktop)]
    {
        let _ = app;
        messeger_client_core::default_download_dir()
            .ok_or_else(|| crate::language::text("could not locate downloads folder").to_string())
    }
    #[cfg(mobile)]
    {
        if let Ok(dir) = app.path().download_dir() {
            return Ok(dir.join("Связь"));
        }
        app.path()
            .app_data_dir()
            .map(|dir| dir.join("downloads"))
            .map_err(|e| crate::language::localized!("downloads folder: {e}", e))
    }
}

fn open_saved_path(path: &Path, mime: &str) -> Result<(), String> {
    if !path.exists() {
        return Err(crate::language::text("file not found on device").into());
    }
    #[cfg(target_os = "android")]
    {
        android_files::open_file(path, mime)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = mime;
        // Explorer on a file path opens it with the registered handler and
        // quotes spaces itself, unlike `cmd /C start`. Its exit code is
        // meaningless, so only a spawn failure is reported.
        std::process::Command::new("explorer")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open file: {e}", e))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = mime;
        return std::process::Command::new("open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open file: {e}", e));
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        let _ = mime;
        return std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open file: {e}", e));
    }
    #[cfg(target_os = "ios")]
    {
        let _ = (path, mime);
        Err(crate::language::text("opening files is unavailable on this device").into())
    }
}

fn reveal_saved_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(crate::language::text("file not found on device").into());
    }
    #[cfg(target_os = "windows")]
    {
        // `explorer /select,<path>` opens the folder with the file highlighted.
        let arg = format!("/select,{}", path.display());
        std::process::Command::new("explorer")
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open folder: {e}", e))
    }
    #[cfg(target_os = "macos")]
    {
        return std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open folder: {e}", e));
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
    {
        let parent = path.parent().unwrap_or(path);
        return std::process::Command::new("xdg-open")
            .arg(parent)
            .spawn()
            .map(|_| ())
            .map_err(|e| crate::language::localized!("could not open folder: {e}", e));
    }
    #[cfg(target_os = "android")]
    {
        // Android has no user-facing file manager path into app storage; the
        // UI offers “Поделиться” instead, so this stays a harmless no-op.
        let _ = path;
        Ok(())
    }
    #[cfg(target_os = "ios")]
    {
        let _ = path;
        Err(crate::language::text("this device cannot show a file in its folder").into())
    }
}

// -- group management -------------------------------------------------------

#[tauri::command]
async fn rename_chat(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    title: String,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine.rename_chat(&chat_id, &title).await.map_err(err)
}

#[tauri::command]
async fn update_chat_description(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    description: String,
) -> Result<ChatView, String> {
    let engine = state.engine.clone();
    engine
        .update_chat_description(&chat_id, &description)
        .await
        .map_err(err)
}

#[tauri::command]
async fn set_perk(state: tauri::State<'_, AppState>, token: String) -> Result<UserDto, String> {
    state.engine.clone().set_perk(&token).await.map_err(err)
}

#[tauri::command]
async fn set_profile(
    state: tauri::State<'_, AppState>,
    display_name: Option<String>,
    bio: Option<String>,
) -> Result<UserDto, String> {
    let engine = state.engine.clone();
    engine
        .set_profile(display_name.as_deref(), bio.as_deref())
        .await
        .map_err(err)
}

#[tauri::command]
async fn set_read_receipts(
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<UserDto, String> {
    let engine = state.engine.clone();
    engine.set_read_receipts(enabled).await.map_err(err)
}

#[tauri::command]
async fn list_chat_media(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    category: String,
) -> Result<Vec<MessageView>, String> {
    // A media feed is a paginated SQLite query plus blob decryption.
    let engine = state.engine.clone();
    blocking(move || engine.chat_media(&chat_id, &category).map_err(err)).await
}

#[tauri::command]
async fn chat_media_counts(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<Vec<MediaCategoryCount>, String> {
    let engine = state.engine.clone();
    blocking(move || engine.chat_media_counts(&chat_id).map_err(err)).await
}

#[tauri::command]
async fn add_member(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    username: String,
) -> Result<Vec<ChatMemberKey>, String> {
    let engine = state.engine.clone();
    engine.add_member(&chat_id, &username).await.map_err(err)
}

#[tauri::command]
async fn kick_member(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    user_id: String,
) -> Result<Vec<ChatMemberKey>, String> {
    let engine = state.engine.clone();
    engine.kick_member(&chat_id, &user_id).await.map_err(err)
}

#[tauri::command]
async fn set_member_role(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    user_id: String,
    role: String,
) -> Result<Vec<ChatMemberKey>, String> {
    let role = ChatMemberRole::from_str_opt(&role)
        .ok_or_else(|| crate::language::localized!("unknown role: {role}", role))?;
    let engine = state.engine.clone();
    engine
        .set_member_role(&chat_id, &user_id, role)
        .await
        .map_err(err)
}

#[tauri::command]
async fn leave_group(state: tauri::State<'_, AppState>, chat_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.leave_group(&chat_id).await.map_err(err)
}

// -- export -----------------------------------------------------------------

/// Copy the decrypted cached file to the device (Downloads/Связь).
/// Returns the absolute path that was written.
#[tauri::command]
async fn export_cached_media(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    message_id: String,
    suggested_name: String,
) -> Result<String, String> {
    // Decrypting the cached blob and writing the target file are both disk-bound.
    let base = export_dir(&app)?;
    let engine = state.engine.clone();
    blocking(move || {
        let Some((bytes, row)) = engine.cached_media_bytes(&message_id).map_err(err)? else {
            return Err(crate::language::text("file missing from local cache").into());
        };
        std::fs::create_dir_all(&base)
            .map_err(|e| crate::language::localized!("create folder: {e}", e))?;
        let name = if suggested_name.trim().is_empty() {
            let ext = messeger_client_core::ext_for_mime(&row.mime);
            format!("svyaz-{}.{}", short_id(&message_id), ext)
        } else {
            sanitize_file_name(&suggested_name)
        };
        let mut target = base.join(&name);
        if target.exists() {
            let stem = Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let ext = Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            for n in 1..1000 {
                let candidate = base.join(format!("{stem} ({n}){ext}"));
                if !candidate.exists() {
                    target = candidate;
                    break;
                }
            }
        }
        std::fs::write(&target, &bytes)
            .map_err(|e| crate::language::localized!("write file: {e}", e))?;
        Ok(target.to_string_lossy().to_string())
    })
    .await
}

fn short_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect()
}

fn sanitize_file_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "svyaz-file".to_string()
    } else {
        trimmed.chars().take(180).collect()
    }
}

/// Downloads folder for this platform.
fn export_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    #[cfg(desktop)]
    {
        let _ = app;
        if let Some(home) = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        {
            return Ok(home.join("Downloads").join("Связь"));
        }
    }
    #[cfg(mobile)]
    {
        if let Ok(dir) = app.path().download_dir() {
            return Ok(dir.join("Связь"));
        }
        if let Ok(dir) = app.path().app_data_dir() {
            return Ok(dir.join("exports"));
        }
    }
    Err(crate::language::text("could not locate downloads folder").into())
}

// -- calls ------------------------------------------------------------------

// Call commands write the call row and open audio devices: both can wait on
// SQLite or WASAPI, so they never run on the window event loop.

#[tauri::command]
async fn start_call(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    kind: String,
    invitee_ids: Vec<String>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let kind: CallKind = kind.parse().map_err(err)?;
    blocking(move || engine.start_call(&chat_id, kind, &invitee_ids).map_err(err)).await
}

#[tauri::command]
async fn accept_call(state: tauri::State<'_, AppState>, call_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.accept_call(&call_id).map_err(err)).await
}

#[tauri::command]
async fn decline_call(
    _app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    call_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let result = blocking(move || engine.decline_call(&call_id).map_err(err)).await;
    #[cfg(target_os = "android")]
    android_native::sync(&_app, Some(&state.engine)).await;
    result
}

#[tauri::command]
async fn leave_call(
    _app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    call_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let result = blocking(move || engine.leave_call(&call_id).map_err(err)).await;
    #[cfg(target_os = "android")]
    android_native::sync(&_app, Some(&state.engine)).await;
    result
}

#[tauri::command]
async fn end_call(state: tauri::State<'_, AppState>, call_id: String) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.end_call(&call_id).map_err(err)).await
}

#[tauri::command]
async fn set_call_media_state(
    state: tauri::State<'_, AppState>,
    call_id: String,
    muted: bool,
    camera_on: bool,
    screen_sharing: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .set_call_media_state(&call_id, muted, camera_on, screen_sharing)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn send_call_signal(
    state: tauri::State<'_, AppState>,
    call_id: String,
    to_user_id: String,
    signal: CallSignal,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .send_call_signal(&call_id, &to_user_id, signal)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn get_active_call(state: tauri::State<'_, AppState>) -> Result<Option<CallDto>, String> {
    let engine = state.engine.clone();
    blocking(move || Ok(engine.active_call())).await
}

// -- group calls (SFU) --------------------------------------------------------

#[tauri::command]
async fn get_group_call(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<messeger_shared::GroupCallInfo, String> {
    let engine = state.engine.clone();
    let mut info = engine.group_call_info(&chat_id).await.map_err(err)?;
    info.requires_frame_e2ee |= blocking(move || Ok(engine.protected_chat(&chat_id))).await?;
    Ok(info)
}

#[tauri::command]
async fn group_call_join(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    challenge: Option<String>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        if let Some(challenge) = challenge {
            engine
                .group_call_secure_join(&chat_id, &challenge)
                .map_err(err)
        } else if engine.protected_chat(&chat_id) {
            Err(crate::language::text("Secure calls require end-to-end frame encryption").into())
        } else {
            engine.group_call_join(&chat_id).map_err(err)
        }
    })
    .await
}

#[tauri::command]
async fn group_call_sdp(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    sdp: String,
    kind: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.group_call_sdp(&chat_id, &sdp, &kind).map_err(err)).await
}

#[tauri::command]
async fn group_call_ice(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    candidate: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.group_call_ice(&chat_id, &candidate).map_err(err)).await
}

#[tauri::command]
async fn group_call_state(
    state: tauri::State<'_, AppState>,
    chat_id: String,
    muted: Option<bool>,
    video: Option<bool>,
    screen: Option<bool>,
    audio_level: Option<f32>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine
            .group_call_state(&chat_id, muted, video, screen, audio_level)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn group_call_leave(
    state: tauri::State<'_, AppState>,
    chat_id: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.group_call_leave(&chat_id).map_err(err)).await
}

// -- native voice engine (stage 3A) -----------------------------------------
//
// The audio threads own their state, so these commands are thin. Opening a
// device can take a few hundred milliseconds (WASAPI exclusive mode, a USB
// headset waking up), so the mutating ones go to the blocking pool instead of
// stalling the window event loop.

#[tauri::command]
async fn audio_list_devices(state: tauri::State<'_, AppState>) -> Result<AudioDevices, String> {
    // WASAPI/COM enumerates on the UI STA thread if left synchronous, which can
    // deadlock when a device is being plugged in; use the blocking pool.
    let engine = state.engine.clone();
    blocking(move || engine.audio_devices().map_err(err)).await
}

#[tauri::command]
fn audio_get_settings(state: tauri::State<'_, AppState>) -> AudioSettings {
    state.engine.audio_settings()
}

#[tauri::command]
async fn audio_set_settings(
    state: tauri::State<'_, AppState>,
    settings: AudioSettings,
) -> Result<AudioSettings, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_audio_settings(settings).map_err(err)).await
}

/// Start the “проверить микрофон” test. Levels are pushed as an `audio_level`
/// event at ~18 Hz; the callback runs on the capture thread, so it only emits.
#[tauri::command]
async fn audio_start_mic_test(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    loopback: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    let level_app = app.clone();
    let error_app = app.clone();
    let on_level: LevelCallback = Arc::new(move |level: messeger_client_core::AudioLevel| {
        let _ = level_app.emit("audio_level", level);
    });
    let on_error: ErrorCallback = Arc::new(move |message: String| {
        let _ = error_app.emit("audio_error", message);
    });
    blocking(move || {
        engine
            .start_audio_mic_test(loopback, on_level, on_error)
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn audio_stop_mic_test(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine.stop_audio_mic_test();
        Ok(())
    })
    .await
}

// -- native call session (stage 3Б-2) ----------------------------------------
//
// The UI keeps driving signalling through the same WebSocket as before; only
// the media plane moves into `messeger-native-call`. Every command is a thin
// wrapper over `Engine`, and events leave as `native_call_event` with a flat
// tagged JSON shape (`{ "type": "local_sdp", ... }`).

/// One `stun:`/`turn:` entry from `/api/calls/ice-config` as the UI passes it.
///
/// The browser `RTCIceServer` shape allows both `urls: "stun:..."` and
/// `urls: ["stun:..."]`; the frontend forwards it untouched, so accept both.
#[derive(Debug, Clone, serde::Deserialize)]
struct NativeIceServerDto {
    urls: StringOrVec,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(url) => vec![url],
            Self::Many(urls) => urls,
        }
    }
}

/// Flat, tagged payload of the `native_call_event` Tauri event.
#[derive(Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NativeCallUiEvent {
    LocalSdp {
        kind: &'static str,
        sdp: String,
    },
    LocalIce {
        candidate: String,
    },
    IceState {
        state: &'static str,
    },
    AudioLevel {
        rms: f32,
        peak: f32,
        vad: f32,
        denoised: bool,
    },
    Error {
        message: String,
    },
}

impl NativeCallUiEvent {
    fn from_event(event: NativeCallEvent) -> Self {
        match event {
            NativeCallEvent::LocalSdp { kind, sdp } => Self::LocalSdp {
                kind: match kind {
                    SdpKind::Offer => "offer",
                    SdpKind::Answer => "answer",
                },
                sdp,
            },
            NativeCallEvent::LocalIce { candidate } => Self::LocalIce { candidate },
            NativeCallEvent::IceState(state) => Self::IceState {
                state: match state {
                    NativeIceState::New => "new",
                    NativeIceState::Checking => "checking",
                    NativeIceState::Connected => "connected",
                    NativeIceState::Completed => "completed",
                    NativeIceState::Disconnected => "disconnected",
                    NativeIceState::Closed => "closed",
                },
            },
            NativeCallEvent::AudioLevel(level) => Self::AudioLevel {
                rms: level.rms,
                peak: level.peak,
                vad: level.vad,
                denoised: level.denoised,
            },
            NativeCallEvent::Error(message) => Self::Error { message },
        }
    }
}

/// Envelope of every `native_call_event`: the monotonic `session_id` lets the
/// UI drop late events from a call that has already been stopped and replaced.
#[derive(Clone, serde::Serialize)]
struct NativeCallEnvelope {
    session_id: u64,
    #[serde(flatten)]
    event: NativeCallUiEvent,
}

/// Mirror the frontend call flag without duplicating the `set_call_active`
/// command: the native session pins the cold tray exactly like a WebRTC call.
fn set_native_call_active(active: bool) {
    #[cfg(desktop)]
    CALL_ACTIVE.store(active, std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(desktop))]
    let _ = active;
}

#[tauri::command]
async fn native_call_get_enabled(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let engine = state.engine.clone();
    blocking(move || Ok(engine.native_calls_enabled())).await
}

#[tauri::command]
async fn native_call_set_enabled(
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    let engine = state.engine.clone();
    blocking(move || engine.set_native_calls_enabled(enabled).map_err(err)).await
}

#[tauri::command]
async fn native_call_start(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    mode: String,
    ice_servers: Vec<NativeIceServerDto>,
) -> Result<u64, String> {
    let mode = match mode.as_str() {
        "peer_offerer" => CallMode::PeerOfferer,
        "peer_answerer" => CallMode::PeerAnswerer,
        "sfu" => CallMode::SfuParticipant,
        other => {
            return Err(crate::language::localized!(
                "unknown call mode: {other}",
                other
            ))
        }
    };
    let ice_servers: Vec<NativeIceServerConfig> = ice_servers
        .into_iter()
        .map(|server| NativeIceServerConfig {
            urls: server.urls.into_vec(),
            username: server.username,
            credential: server.credential,
        })
        .collect();
    // Monotonic per process: the UI compares it strictly instead of relying on
    // event arrival order.
    let session_id = NATIVE_CALL_SESSION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let engine = state.engine.clone();
    let event_app = app.clone();
    let on_event: Arc<dyn Fn(NativeCallEvent) + Send + Sync + 'static> =
        Arc::new(move |event: NativeCallEvent| {
            let _ = event_app.emit(
                "native_call_event",
                NativeCallEnvelope {
                    session_id,
                    event: NativeCallUiEvent::from_event(event),
                },
            );
        });
    blocking(move || {
        engine
            .start_native_call(mode, ice_servers, on_event)
            .map_err(err)
    })
    .await?;
    // Never touch the shared `CALL_ACTIVE` here: the UI already keeps it set
    // while a WebRTC room is on screen, and a native fallback must not pin the
    // cold tray on its own (N1).
    Ok(session_id)
}

#[tauri::command]
async fn native_call_apply_sdp(
    state: tauri::State<'_, AppState>,
    kind: String,
    sdp: String,
) -> Result<(), String> {
    let kind = match kind.as_str() {
        "offer" => SdpKind::Offer,
        "answer" => SdpKind::Answer,
        other => {
            return Err(crate::language::localized!(
                "unknown SDP type: {other}",
                other
            ))
        }
    };
    let engine = state.engine.clone();
    blocking(move || engine.native_call_apply_sdp(kind, sdp).map_err(err)).await
}

#[tauri::command]
async fn native_call_add_ice(
    state: tauri::State<'_, AppState>,
    candidate: String,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || engine.native_call_add_ice(candidate).map_err(err)).await
}

#[tauri::command]
async fn native_call_set_volume(
    state: tauri::State<'_, AppState>,
    session_id: u64,
    peer: Option<u64>,
    percent: u8,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        if NATIVE_CALL_SESSION_ID.load(std::sync::atomic::Ordering::Relaxed) == session_id {
            engine.native_call_set_volume(peer, percent);
        }
        Ok(())
    })
    .await
}

#[tauri::command]
async fn native_call_set_muted(
    state: tauri::State<'_, AppState>,
    muted: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine.native_call_set_muted(muted);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn native_call_stop(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.clone();
    blocking(move || {
        engine.stop_native_call();
        Ok(())
    })
    .await?;
    // A native stop is also the first half of a fallback to WebRTC. Clearing
    // `CALL_ACTIVE` here would let the next close unload the WebView while the
    // WebRTC call is still running (N1); the UI owns that flag.
    Ok(())
}

/// The UI reports whether a call room is on screen (ringing or joined). The
/// cold tray never unloads the WebView while this is true, otherwise a close
/// during a call would tear down WebRTC.
#[tauri::command]
fn set_call_active(active: bool) {
    #[cfg(desktop)]
    CALL_ACTIVE.store(active, std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(desktop))]
    let _ = active;
}

/// Drain events produced while the main WebView did not exist (cold tray).
/// The UI calls this once after mounting its `engine-event` listener.
#[tauri::command]
fn take_pending_wakeup(state: tauri::State<'_, PendingWakeup>) -> Vec<serde_json::Value> {
    let count = state.len();
    let events = state.drain();
    if count > 0 {
        tracing::info!("cold tray: replaying {count} buffered UI events");
    }
    events
}

/// Desktop: profile comes from `--profile` / `MESSENGER_PROFILE`.
/// Android: there is no CLI, so use the app's private data directory.
fn profile_location(app: &tauri::App) -> Result<(String, PathBuf), String> {
    #[cfg(desktop)]
    {
        let _ = app;
        Ok(messeger_client_core::resolve_profile())
    }
    #[cfg(mobile)]
    {
        let raw = std::env::var("MESSENGER_PROFILE").unwrap_or_else(|_| "default".to_string());
        let profile: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let profile = if profile.is_empty() {
            "default".to_string()
        } else {
            profile
        };
        let base = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app data dir: {e}"))?;
        Ok((profile.clone(), base.join("profiles").join(profile)))
    }
}

/// Monotonic id for the `native_call_event` stream. A new `native_call_start`
/// always gets a larger value, so the UI can ignore events that arrive after
/// its call has been stopped.
static NATIVE_CALL_SESSION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Set once a real quit starts (tray “Выйти”, a close with “close to tray”
/// off, or the updater). While it is set the window event handler must never
/// call `prevent_close`, or `app.exit(0)` is cancelled and the process keeps
/// running as an invisible zombie with a dead tray icon.
#[cfg(desktop)]
static IS_QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set once the tao event loop has started handling events. The single-instance
/// guard only demands a main-thread acknowledgement after this point: during
/// engine startup the loop is not running yet, and a timeout there would be a
/// false “not responding” report.
#[cfg(desktop)]
static UI_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hard ceiling for the whole shutdown. Best-effort work (WAL checkpoint, the
/// embedded node) may finish earlier; a wedged step must not hang «Выйти».
#[cfg(desktop)]
const QUIT_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(5);
/// How much of the watchdog budget the graceful steps may use before the exit
/// request is sent anyway.
#[cfg(desktop)]
const QUIT_SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_millis(3_500);
/// Grace for the embedded node during quit (shorter than the Unix default so
/// the watchdog still fires with the child already gone).
#[cfg(desktop)]
const QUIT_NODE_GRACE: std::time::Duration = std::time::Duration::from_millis(1_500);

#[cfg(desktop)]
fn shutdown_workers(stop_node: impl FnOnce(), stop_client: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        let client = std::thread::Builder::new()
            .name("quit-client".into())
            .spawn_scoped(scope, stop_client);
        stop_node();
        if let Ok(worker) = client {
            let _ = worker.join();
        }
    });
}

#[cfg(all(test, desktop))]
#[test]
fn wave4b_node_shutdown() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut stopped = false;
    let result = &mut stopped;
    shutdown_workers(
        move || {
            let _ = tx.send(());
        },
        move || *result = rx.recv_timeout(std::time::Duration::from_secs(1)).is_ok(),
    );
    assert!(stopped);
}

/// Mirrors the UI: true from the moment a call room appears (ringing or joined)
/// until it ends. Cold-tray destruction is disabled while this is set.
#[cfg(desktop)]
static CALL_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Shell flags that window/tray event handlers need on the **main thread**.
/// Reading them from SQLite inside `CloseRequested` could block the event loop
/// behind a catch-up transaction, freezing input until the DB mutex is free.
/// They are loaded once at startup and kept current by the `set_setting`
/// command.
#[cfg(desktop)]
struct ShellSettings {
    cold_tray: std::sync::atomic::AtomicBool,
    close_to_tray: std::sync::atomic::AtomicBool,
}

#[cfg(desktop)]
impl ShellSettings {
    fn load(engine: &Engine) -> Self {
        Self {
            cold_tray: std::sync::atomic::AtomicBool::new(setting_flag(engine, "cold_tray", true)),
            close_to_tray: std::sync::atomic::AtomicBool::new(setting_flag(
                engine,
                "close_to_tray",
                true,
            )),
        }
    }

    fn apply(&self, key: &str, value: &str) {
        let on = value != "0";
        match key {
            "cold_tray" => self
                .cold_tray
                .store(on, std::sync::atomic::Ordering::SeqCst),
            "close_to_tray" => self
                .close_to_tray
                .store(on, std::sync::atomic::Ordering::SeqCst),
            _ => {}
        }
    }

    fn cold_tray(&self) -> bool {
        self.cold_tray.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn close_to_tray(&self) -> bool {
        self.close_to_tray.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `true` unless the setting is explicitly `"0"` (all shell flags default on).
#[cfg(desktop)]
fn setting_flag(engine: &Engine, key: &str, default: bool) -> bool {
    engine
        .db()
        .get_setting(key)
        .ok()
        .flatten()
        .map(|value| value != "0")
        .unwrap_or(default)
}

/// Notification previews are off when privacy mode is off **or** a PIN lock is
/// configured (the lock screen has not been unlocked, so the tray must not leak
/// message text).
#[cfg(desktop)]
fn notify_preview_enabled(engine: &Engine) -> bool {
    let setting = match engine
        .db()
        .get_setting("notify_show_preview")
        .ok()
        .flatten()
    {
        Some(value) => value,
        None => engine
            .db()
            .get_setting("notify_show_text")
            .ok()
            .flatten()
            .unwrap_or_else(|| "1".to_string()),
    };
    let pin_configured = engine
        .db()
        .get_setting("pin_hash")
        .ok()
        .flatten()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    setting == "1" && !pin_configured
}

#[cfg(desktop)]
fn message_preview(message: &MessageView) -> String {
    if let Some(body) = message
        .body
        .as_deref()
        .map(|body| body.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|body| !body.is_empty())
    {
        return body.chars().take(140).collect();
    }
    match message.media_kind.as_deref() {
        Some("photo") => crate::language::text("📷 Photo").to_string(),
        Some("video") => crate::language::text("🎥 Video").to_string(),
        Some("video_note") => crate::language::text("⭕ Video message").to_string(),
        Some("voice") => crate::language::text("🎤 Voice message").to_string(),
        Some("audio") => crate::language::text("🎵 Audio").to_string(),
        Some("file") => crate::language::text("📎 File").to_string(),
        _ => crate::language::text("New message").to_string(),
    }
}

/// Native Windows notification used when the main WebView does not exist.
/// The in-app corner cards are driven by React; with no WebView alive this is
/// the only surface left, so it has to respect mute, privacy mode and the PIN.
#[cfg(desktop)]
fn notify_without_window(app: &tauri::AppHandle, engine: &Engine, message: &MessageView) {
    if message.is_mine || matches!(message.kind.as_str(), "system" | "call") {
        return;
    }
    let chats = match engine.list_chats() {
        Ok(chats) => chats,
        Err(error) => {
            tracing::debug!("hidden notify: list_chats failed: {error}");
            return;
        }
    };
    let Some(chat) = chats.into_iter().find(|chat| chat.id == message.chat_id) else {
        return;
    };
    if chat.muted {
        return;
    }

    let (title, body) = if notify_preview_enabled(engine) {
        (chat.title, message_preview(message))
    } else {
        (
            crate::language::text("Svyaz").to_string(),
            crate::language::text("New message").to_string(),
        )
    };
    // The chat id travels inside the notification payload: Windows gives the
    // click handler the notification data back, so a late click still opens
    // the chat it belongs to even if newer messages arrived meanwhile.
    use tauri_plugin_notification::NotificationExt;
    if let Err(error) = app
        .notification()
        .builder()
        .title(&title)
        .body(&body)
        .extra("chat_id", &message.chat_id)
        .show()
    {
        tracing::debug!("hidden notify failed: {error}");
    }
}

// -- desktop toast overlay --------------------------------------------------

// Overlay geometry/helpers exist only where the overlay window does; on
// Android they would be dead code (and `-D warnings` fails the mobile build).
#[cfg(desktop)]
const TOAST_WIDTH: f64 = 360.0;
#[cfg(desktop)]
const TOAST_MARGIN: f64 = 14.0;

/// One card queued in the separate `toast` window. Contents are produced on the
/// main window (avatar bytes included) and never leave the machine.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToastPayload {
    id: String,
    chat_id: String,
    title: String,
    body: String,
    avatar_data_url: Option<String>,
    kind: String,
    call_id: Option<String>,
    is_video: Option<bool>,
}

#[derive(Default)]
struct ToastQueue {
    items: std::sync::Mutex<Vec<ToastPayload>>,
}

fn toast_items(state: &ToastQueue) -> Vec<ToastPayload> {
    state
        .items
        .lock()
        .map(|items| items.clone())
        .unwrap_or_default()
}

/// Rough native height until the toast WebView reports its measured stack.
#[cfg(desktop)]
fn toast_estimate(items: &[ToastPayload]) -> f64 {
    if items.is_empty() {
        return 0.0;
    }
    let cards: f64 = items
        .iter()
        .map(|item| if item.kind == "call" { 116.0 } else { 74.0 })
        .sum();
    16.0 + cards + 8.0 * (items.len().saturating_sub(1)) as f64
}

/// Rebuild the main WebView from scratch after cold-tray destruction. Called on
/// the main thread only; `Engine`, WS and SQLite already live in `AppState`.
#[cfg(desktop)]
fn create_main_window(app: &tauri::AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let shell = app.state::<DesktopShell>();
    let profile = app.state::<AppState>().engine.profile_info().profile;
    let webview_dir = shell.profile_dir.join("webview2");
    std::fs::create_dir_all(&webview_dir)?;

    let mut builder = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
        // Let the chat receive DOM File objects and CSS coordinates, also after tray wake.
        .disable_drag_drop_handler()
        .title(crate::language::localized!(
            "Svyaz — profile {profile}",
            profile
        ))
        .min_inner_size(940.0, 620.0)
        .resizable(true)
        // Custom minimal header (Telegram-style): the WebView paints the whole
        // window, so the native frame is off. The shadow is kept for the drop
        // shadow and rounded corners on Windows 11. This builder is the only
        // place the main window is created, so a cold-tray wake gets the same
        // chrome instead of the standard OS frame.
        .decorations(false)
        .shadow(true)
        // Paint the native surface in the app's background colour: WebView2's
        // default is white, which flashed for a frame on every cold-tray wake
        // before the bundle and CSS were ready (very visible in dark mode).
        .background_color(tauri::window::Color(11, 14, 20, 255))
        .data_directory(webview_dir);

    // A recreated window must keep the taskbar/Alt-Tab icon of the original.
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon)?;
    }
    builder = match shell.geometry() {
        Some(geometry) => {
            let builder = builder.inner_size(geometry.width, geometry.height);
            match (geometry.x, geometry.y) {
                (Some(x), Some(y)) => builder.position(x, y),
                _ => builder.center(),
            }
        }
        None => builder.inner_size(1200.0, 800.0).center(),
    };

    builder.build()
}

/// Save the current window rectangle before it is destroyed, so the recreated
/// WebView appears exactly where the user left it.
#[cfg(desktop)]
fn remember_window_geometry(window: &tauri::WebviewWindow) {
    let app = window.app_handle();
    let Some(shell) = app.try_state::<DesktopShell>() else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let Ok(size) = window.inner_size() else {
        return;
    };
    let position = window.outer_position().ok().and_then(|position| {
        // A minimized window reports the classic -32000 sentinel; keep the
        // previous position instead of restoring off screen.
        if position.x <= -30_000 || position.y <= -30_000 {
            None
        } else {
            Some((position.x as f64 / scale, position.y as f64 / scale))
        }
    });
    shell.remember_geometry(WindowGeometry {
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
        x: position.map(|(x, _)| x),
        y: position.map(|(_, y)| y),
    });
}

/// Close button / tray “Свернуть в трей”: unload the WebView in cold-tray mode
/// outside a call, otherwise just hide it.
#[cfg(desktop)]
fn collapse_main_window(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let engine = app.state::<AppState>().engine.clone();
    let cold_tray = app
        .try_state::<ShellSettings>()
        .map(|settings| settings.cold_tray())
        .unwrap_or(true);
    // The WebRTC flag can be reset by a late event while the Rust media plane
    // still owns the microphone; the session itself is the stronger signal.
    let call_active =
        CALL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) || engine.has_native_call();
    // A hidden window cannot show anything, so live messages for the open chat
    // must count as unread and reach the tray badge.
    engine.set_window_focused(false);
    let action = close_action(cold_tray, call_active);
    match action {
        CloseAction::DestroyWindow => {
            remember_window_geometry(&window);
            // Hide first so a failed destroy still leaves the app in the tray
            // instead of a zombie window. `destroy` only queues an event, so it
            // is safe from inside the close handler.
            let _ = window.hide();
            if let Err(error) = window.destroy() {
                tracing::warn!("destroy main window failed: {error}");
            }
        }
        CloseAction::HideWindow => {
            let _ = window.hide();
        }
    }
    shell_log::event(
        "hide_to_tray",
        &format!("action={action:?} cold_tray={cold_tray} call_active={call_active}"),
    );
    if action.unloads_overlay() {
        unload_toast_window(app);
    }
    // Fold the write-ahead log back into `client.db` while the app is idle in
    // the tray. Runs off the UI thread: a checkpoint fsyncs and must not stall
    // the close handler.
    let engine = app.state::<AppState>().engine.clone();
    std::thread::spawn(move || engine.checkpoint_db());
}

/// Drop the corner-card overlay and its queued cards. One living WebView2
/// window keeps the `msedgewebview2.exe` renderers resident in RAM, so cold
/// tray unloads both; stale cards must not resurface minutes later when the
/// overlay is rebuilt on demand.
#[cfg(desktop)]
fn unload_toast_window(app: &tauri::AppHandle) {
    if let Some(toast) = app.get_webview_window("toast") {
        // `hide_toast` also does the raw Win32 hide: the overlay was revealed
        // with `ShowWindow(SW_SHOWNOACTIVATE)`, which tao does not track.
        hide_toast(&toast);
        if let Err(error) = toast.destroy() {
            tracing::warn!("destroy toast window failed: {error}");
        }
    }
    if let Some(queue) = app.try_state::<ToastQueue>() {
        queue
            .items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

/// Clear the corner-card queue and hide its overlay without destroying it.
///
/// Called when the main window gains focus: the user is already looking at the
/// app, and an always-on-top transparent WebView left over the window would
/// silently swallow clicks (the classic “the UI stopped responding” report).
#[cfg(desktop)]
fn dismiss_toast_cards(app: &tauri::AppHandle) {
    if let Some(queue) = app.try_state::<ToastQueue>() {
        queue
            .items
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
    if let Some(toast) = app.get_webview_window("toast") {
        // Drop the cards in the WebView too: hiding the window does not unmount
        // them, and a stale card would flash on top of the next notification.
        let _ = app.emit_to("toast", "desktop-toast-clear", ());
        hide_toast(&toast);
    }
}

/// Bring the main window back from the tray / taskbar, recreating the WebView
/// when cold-tray mode destroyed it. Must run on the main thread.
#[cfg(desktop)]
fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let visible = window.is_visible().unwrap_or(false);
        let minimized = window.is_minimized().unwrap_or(false);
        // A tray left-click on an already visible window used to run the whole
        // show→unminimize→set_focus chain again. On Windows that produced an
        // extra Focused(false)/Focused(true) pair (badge churn, and WebView2 can
        // drop the first click after a synthetic focus change). Only touch the
        // window when its state actually needs it.
        if visible && !minimized {
            if !main_window_state(app.clone()).focused {
                let _ = window.set_focus();
            }
            refresh_desktop_unread(app);
            return;
        }
        if minimized {
            let _ = window.unminimize();
        }
        if !visible {
            let _ = window.show();
        }
        let _ = window.set_focus();
        shell_log::event("restore_from_tray", "window=existing");
        // The overlay icon does not survive a hidden window on every shell
        // build; re-apply the current badge while the window is back.
        refresh_desktop_unread(app);
        return;
    }
    match create_main_window(app) {
        Ok(window) => {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            shell_log::event("restore_from_tray", "window=recreated");
            // A recreated taskbar button starts without the overlay badge.
            refresh_desktop_unread(app);
            tracing::info!("main WebView recreated from the cold tray");
        }
        Err(error) => tracing::warn!("recreate main window failed: {error}"),
    }
}

/// Queue `show_main_window` onto the main thread (engine event loop and Tauri
/// commands may run elsewhere).
#[cfg(desktop)]
fn wake_main_window(app: &tauri::AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || show_main_window(&handle));
}

/// Track the call state from the engine itself, independently of the UI. A
/// close request while this user is ringing or joined must never unload the
/// WebView (WebRTC would drop), even if the frontend flag arrived late.
#[cfg(desktop)]
fn track_call_event(engine: &Engine, event: &EngineEvent) {
    use std::sync::atomic::Ordering;
    match event {
        EngineEvent::CallIncoming { call } | EngineEvent::CallUpdated { call } => {
            let mine = engine.current_user().and_then(|me| call.state_of(&me.id));
            let active = matches!(
                mine,
                Some(CallParticipantState::Ringing) | Some(CallParticipantState::Joined)
            );
            CALL_ACTIVE.store(active, Ordering::SeqCst);
        }
        EngineEvent::CallEnded { .. } => {
            CALL_ACTIVE.store(false, Ordering::SeqCst);
        }
        _ => {}
    }
}

/// Cold tray: the WebView is gone, so the event is stored for the recreated
/// frontend before the window is brought back.
#[cfg(desktop)]
fn wake_main_window_with_event(app: &tauri::AppHandle, event: &EngineEvent) {
    if let Ok(value) = serde_json::to_value(event) {
        app.state::<PendingWakeup>().push(value);
    }
    wake_main_window(app);
}

/// Show the window and make it open `chat_id` once the UI is ready. An existing
/// window gets the usual event; a recreated one receives it through the pending
/// wakeup queue after login.
#[cfg(desktop)]
fn wake_main_window_for_chat(app: &tauri::AppHandle, chat_id: String) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let had_window = handle.get_webview_window("main").is_some();
        show_main_window(&handle);
        if had_window {
            let _ = handle.emit_to(
                "main",
                "desktop_toast_open_chat",
                serde_json::json!({ "chat_id": chat_id }),
            );
        } else {
            handle.state::<PendingWakeup>().push_open_chat(&chat_id);
        }
    });
}

/// Position/resize the overlay in the primary monitor work area (above the
/// Windows taskbar) and show it without stealing focus.
#[cfg(desktop)]
fn place_toast(app: &tauri::AppHandle, height: f64) {
    let Some(window) = app.get_webview_window("toast") else {
        return;
    };
    if height <= 1.0 {
        hide_toast(&window);
        return;
    }
    let monitor = app
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| window.current_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let scale = monitor.scale_factor();
    let work = monitor.work_area();
    let width = (TOAST_WIDTH * scale).round() as i32;
    let height_px = (height * scale).round() as i32;
    let margin = (TOAST_MARGIN * scale).round() as i32;
    let x = work.position.x + work.size.width as i32 - width - margin;
    let y = work.position.y + work.size.height as i32 - height_px - margin;

    #[cfg(windows)]
    win32_show_toast(&window, x, y, width, height_px);

    #[cfg(not(windows))]
    {
        let _ = window.set_size(tauri::LogicalSize::new(TOAST_WIDTH, height));
        let _ = window.set_position(tauri::LogicalPosition::new(
            x as f64 / scale,
            y as f64 / scale,
        ));
        let _ = window.show();
    }
}

/// Raw Win32 hide for symmetry with `win32_show_toast`: the window was revealed
/// with `ShowWindow(SW_SHOWNOACTIVATE)`, which tao does not track, so
/// `window.hide()` would early-return while tao still believes it is hidden.
#[cfg(windows)]
fn win32_hide_toast(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    if let Ok(hwnd) = window.hwnd() {
        unsafe {
            ShowWindow(hwnd.0, SW_HIDE);
        }
    }
}

#[cfg(desktop)]
fn hide_toast(window: &tauri::WebviewWindow) {
    #[cfg(windows)]
    win32_hide_toast(window);
    let _ = window.hide();
}

/// `SW_SHOWNOACTIVATE` + topmost, so an active game or editor keeps the focus.
#[cfg(windows)]
fn win32_show_toast(window: &tauri::WebviewWindow, x: i32, y: i32, width: i32, height: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW,
        SW_SHOWNOACTIVATE,
    };
    if let Ok(hwnd) = window.hwnd() {
        unsafe {
            SetWindowPos(
                hwnd.0,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
            ShowWindow(hwnd.0, SW_SHOWNOACTIVATE);
        }
    }
}

/// Recompute and emit the current stack height after a queue change.
#[cfg(desktop)]
fn refresh_toast_height(app: &tauri::AppHandle, items: &[ToastPayload]) {
    place_toast(app, toast_estimate(items));
}

#[cfg(desktop)]
fn emit_toast<T: serde::Serialize + Clone>(app: &tauri::AppHandle, event: &str, payload: T) {
    if let Some(window) = app.get_webview_window("toast") {
        let _ = window.emit(event, payload);
    }
}

#[tauri::command]
fn show_desktop_toast(
    app: tauri::AppHandle,
    state: tauri::State<'_, ToastQueue>,
    payload: ToastPayload,
) {
    #[cfg(desktop)]
    {
        let mut items = match state.items.lock() {
            Ok(items) => items,
            Err(_) => return,
        };
        // Replace a card for the same entity, then keep at most three cards.
        items.retain(|item| item.id != payload.id);
        let mut dropped: Option<ToastPayload> = None;
        if items.len() >= 3 {
            dropped = Some(items.remove(0));
        }
        items.push(payload.clone());
        let snapshot = items.clone();
        drop(items);
        // Cold tray unloaded the overlay with the main window; the first card
        // after wake-up has to bring it back.
        let _ = ensure_toast_window(&app);
        if let Some(old) = dropped {
            emit_toast(
                &app,
                "desktop-toast-dismiss",
                serde_json::json!({ "id": old.id }),
            );
        }
        emit_toast(&app, "desktop-toast", payload);
        refresh_toast_height(&app, &snapshot);
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, payload);
    }
}

#[tauri::command]
fn dismiss_desktop_toast(app: tauri::AppHandle, state: tauri::State<'_, ToastQueue>, id: String) {
    #[cfg(desktop)]
    {
        let snapshot = {
            let mut items = match state.items.lock() {
                Ok(items) => items,
                Err(_) => return,
            };
            items.retain(|item| item.id != id);
            items.clone()
        };
        emit_toast(
            &app,
            "desktop-toast-dismiss",
            serde_json::json!({ "id": id }),
        );
        refresh_toast_height(&app, &snapshot);
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, id);
    }
}

#[tauri::command]
fn dismiss_desktop_toast_chat(
    app: tauri::AppHandle,
    state: tauri::State<'_, ToastQueue>,
    chat_id: String,
) {
    #[cfg(desktop)]
    {
        let snapshot = {
            let mut items = match state.items.lock() {
                Ok(items) => items,
                Err(_) => return,
            };
            items.retain(|item| item.chat_id != chat_id);
            items.clone()
        };
        emit_toast(
            &app,
            "desktop-toast-dismiss-chat",
            serde_json::json!({ "chatId": chat_id }),
        );
        refresh_toast_height(&app, &snapshot);
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, chat_id);
    }
}

#[tauri::command]
fn dismiss_desktop_toast_call(
    app: tauri::AppHandle,
    state: tauri::State<'_, ToastQueue>,
    call_id: String,
) {
    #[cfg(desktop)]
    {
        let snapshot = {
            let mut items = match state.items.lock() {
                Ok(items) => items,
                Err(_) => return,
            };
            items.retain(|item| item.call_id.as_deref() != Some(call_id.as_str()));
            items.clone()
        };
        emit_toast(
            &app,
            "desktop-toast-dismiss-call",
            serde_json::json!({ "callId": call_id }),
        );
        refresh_toast_height(&app, &snapshot);
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, call_id);
    }
}

#[tauri::command]
fn set_desktop_toast_height(
    app: tauri::AppHandle,
    state: tauri::State<'_, ToastQueue>,
    height: f64,
) {
    #[cfg(desktop)]
    {
        // The overlay must never be visible without cards: a stale WebView height
        // report can arrive after the queue has already been emptied (for example
        // right after the card was clicked), so the queue is authoritative.
        if height > 1.0 && !toast_items(&state).is_empty() {
            place_toast(&app, height);
        } else {
            place_toast(&app, 0.0);
        }
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, height);
    }
}

#[tauri::command]
fn toast_sync_toasts(state: tauri::State<'_, ToastQueue>) -> Vec<ToastPayload> {
    toast_items(&state)
}

#[tauri::command]
fn toast_open_chat(app: tauri::AppHandle, state: tauri::State<'_, ToastQueue>, chat_id: String) {
    #[cfg(desktop)]
    {
        let snapshot = {
            let mut items = match state.items.lock() {
                Ok(items) => items,
                Err(_) => return,
            };
            items.retain(|item| item.chat_id != chat_id);
            items.clone()
        };
        emit_toast(
            &app,
            "desktop-toast-dismiss-chat",
            serde_json::json!({ "chatId": chat_id }),
        );
        refresh_toast_height(&app, &snapshot);
        // Also works from the cold tray: the recreated window drains the queued
        // chat after mounting instead of losing the emit.
        wake_main_window_for_chat(&app, chat_id);
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, chat_id);
    }
}

#[tauri::command]
fn toast_call_action(
    app: tauri::AppHandle,
    state: tauri::State<'_, ToastQueue>,
    call_id: String,
    chat_id: String,
    action: String,
) {
    #[cfg(desktop)]
    {
        let snapshot = {
            let mut items = match state.items.lock() {
                Ok(items) => items,
                Err(_) => return,
            };
            items.retain(|item| {
                item.call_id.as_deref() != Some(call_id.as_str()) && item.chat_id != chat_id
            });
            items.clone()
        };
        emit_toast(
            &app,
            "desktop-toast-dismiss-call",
            serde_json::json!({ "callId": call_id }),
        );
        refresh_toast_height(&app, &snapshot);
        if app.get_webview_window("main").is_some() {
            // Accepting must surface the call UI; declining stays in the
            // background.
            if action == "accept" {
                show_main_window(&app);
            }
            let _ = app.emit_to(
                "main",
                "desktop_toast_call_action",
                serde_json::json!({ "call_id": call_id, "chat_id": chat_id, "action": action }),
            );
        } else {
            // The UI is unloaded: queue the decision for the recreated frontend.
            app.state::<PendingWakeup>()
                .push_call_action(&call_id, &chat_id, &action);
            wake_main_window(&app);
        }
    }
    #[cfg(not(desktop))]
    {
        let _ = (app, state, call_id, chat_id, action);
    }
}

/// Whether the main window is actually on screen and focused. WebView2 keeps
/// reporting `document.visibilityState === "visible"` while the native window is
/// hidden to the tray on Windows, so corner cards must ask the OS instead.
#[derive(serde::Serialize)]
struct MainWindowState {
    visible: bool,
    focused: bool,
}

#[tauri::command]
fn main_window_state(app: tauri::AppHandle) -> MainWindowState {
    let Some(window) = app.get_webview_window("main") else {
        return MainWindowState {
            visible: false,
            focused: false,
        };
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible};
        if let Ok(hwnd) = window.hwnd() {
            let visible = unsafe { IsWindowVisible(hwnd.0) } != 0;
            let focused = unsafe { GetForegroundWindow() == hwnd.0 };
            return MainWindowState { visible, focused };
        }
    }
    MainWindowState {
        visible: window.is_visible().unwrap_or(false),
        focused: window.is_focused().unwrap_or(false),
    }
}

/// Hidden, transparent, always-on-top overlay window. Cold tray unloads it with
/// the main window, so it is also rebuilt on demand (`ensure_toast_window`).
#[cfg(desktop)]
fn setup_toast_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    let webview_dir = app.state::<DesktopShell>().profile_dir.join("webview2");
    let _ = std::fs::create_dir_all(&webview_dir);
    tauri::WebviewWindowBuilder::new(
        app,
        "toast",
        tauri::WebviewUrl::App("index.html?window=toast".into()),
    )
    .title(crate::language::text("Svyaz"))
    .inner_size(TOAST_WIDTH, 120.0)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .visible(false)
    .data_directory(webview_dir)
    .build()?;
    Ok(())
}

/// Return the overlay, building it if cold tray unloaded it. The queue is the
/// source of truth for the cards, so a fresh `ToastApp` picks up whatever was
/// pushed here through `toast_sync_toasts`.
#[cfg(desktop)]
fn ensure_toast_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(window) = app.get_webview_window("toast") {
        return Some(window);
    }
    match setup_toast_window(app) {
        Ok(()) => app.get_webview_window("toast"),
        Err(error) => {
            tracing::warn!("rebuild toast window failed: {error}");
            None
        }
    }
}

/// Windows/Linux/macOS tray icon with “open” and “quit”. Android has no tray.
#[cfg(desktop)]
fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let open = MenuItem::with_id(
        app,
        "tray_open",
        crate::language::text("Open Svyaz"),
        true,
        None::<&str>,
    )?;
    // Disabled row: a status line, not a command. `local_server` updates it.
    let node = MenuItem::with_id(
        app,
        "tray_node_status",
        crate::language::text("My server: —"),
        false,
        None::<&str>,
    )?;
    local_server::register_tray_item(node.clone());
    let node_start = MenuItem::with_id(
        app,
        "tray_node_start",
        crate::language::text("Start my server"),
        true,
        None::<&str>,
    )?;
    let node_restart = MenuItem::with_id(
        app,
        "tray_node_restart",
        crate::language::text("Restart my server"),
        true,
        None::<&str>,
    )?;
    let collapse = MenuItem::with_id(
        app,
        "tray_collapse",
        crate::language::text("Minimize to tray"),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(
        app,
        "tray_quit",
        crate::language::text("Quit"),
        true,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[&open, &node, &node_start, &node_restart, &collapse, &quit],
    )?;
    app.manage(TrayLabels(vec![
        (open, "Open Svyaz"),
        (node_start, "Start my server"),
        (node_restart, "Restart my server"),
        (collapse, "Minimize to tray"),
        (quit, "Quit"),
    ]));

    let mut builder = TrayIconBuilder::with_id("messeger-tray")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip(crate::language::text("Svyaz"))
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray_open" => show_main_window(app),
            "tray_node_start" => local_server::spawn_tray_start(app.clone()),
            "tray_node_restart" => local_server::spawn_tray_restart(app.clone()),
            "tray_collapse" => collapse_main_window(app),
            "tray_quit" => {
                // `begin_quit` removes the tray icon and guarantees the exit
                // with a watchdog; the menu handler stays non-blocking.
                begin_quit(app, true);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    } else {
        let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png"))?;
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

/// Start a real quit. Returns immediately so the tray/menu/window handler never
/// blocks, then guarantees the process ends:
///
/// 1. the tray icon is removed first, so it disappears instantly instead of
///    lingering as a ghost until Explorer notices the dead process;
/// 2. the overlay is unloaded and the main window hidden;
/// 3. a worker stops audio, the socket and the embedded node, checkpoints the
///    WAL and asks Tauri to exit;
/// 4. a watchdog calls `std::process::exit(0)` after [`QUIT_WATCHDOG`] in case
///    any of the steps above hangs in a driver or a wedged child process.
#[cfg(desktop)]
fn begin_quit(app: &tauri::AppHandle, hide_main: bool) {
    use std::sync::atomic::Ordering;

    // The second call (a repeated click, or a close request racing the menu)
    // must not spawn a second watchdog/shutdown pair.
    if IS_QUITTING.swap(true, Ordering::SeqCst) {
        return;
    }
    shell_log::event(
        "tray_quit_start",
        if hide_main {
            "from=tray"
        } else {
            "from=window_close"
        },
    );

    // The shell caches tray icons; only an explicit remove + drop sends
    // NIM_DELETE. `app.exit()` alone would leave the icon in the notification
    // area until the user hovers over it.
    if let Some(tray) = app.remove_tray_by_id("messeger-tray") {
        drop(tray);
    }
    unload_toast_window(app);
    if hide_main {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.hide();
        }
    }

    let watchdog = std::thread::Builder::new()
        .name("quit-watchdog".into())
        .spawn(move || {
            std::thread::sleep(QUIT_WATCHDOG);
            shell_log::event("tray_quit_watchdog", "forcing process exit");
            tracing::warn!("quit watchdog: forcing process exit");
            std::process::exit(0);
        });
    if watchdog.is_err() {
        // Without a watchdog the only safe guarantee is the exit itself.
        tracing::error!("quit watchdog thread could not start");
        std::process::exit(0);
    }

    let shutdown = {
        let handle = app.clone();
        std::thread::Builder::new()
            .name("quit-shutdown".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                shutdown_workers(
                    || local_server::stop_on_exit_bounded(&handle, QUIT_NODE_GRACE),
                    || {
                        let Some(state) = handle.try_state::<AppState>() else {
                            return;
                        };
                        let engine = state.engine.clone();
                        engine.stop_audio_mic_test();
                        engine.stop_native_call();
                        engine.stop_ws();
                        if started.elapsed() < QUIT_SHUTDOWN_BUDGET {
                            engine.checkpoint_db();
                        }
                    },
                );
                shell_log::event(
                    "tray_quit_done",
                    &format!("elapsed_ms={}", started.elapsed().as_millis()),
                );
                handle.exit(0);
            })
    };
    if shutdown.is_err() {
        tracing::error!("quit shutdown thread could not start; exiting now");
        app.exit(0);
    }
}

/// Real registry state of the per-user autostart entry. Off Windows the shell
/// has no `Run` key, so the answer is a plain `false`.
#[tauri::command]
fn get_autostart_enabled() -> Result<bool, String> {
    autostart::is_enabled()
}

/// Add or remove the per-user autostart entry and return the resulting state,
/// so the settings switch never displays an optimistic value.
#[tauri::command]
fn set_autostart_enabled(enabled: bool) -> Result<bool, String> {
    autostart::set_enabled(enabled)
}

/// Desktop notification permission (`granted`/`denied`/`prompt`). Android
/// answers through the Kotlin `MessegerNotify` bridge instead.
#[tauri::command]
fn notification_permission(app: tauri::AppHandle) -> String {
    use tauri_plugin_notification::NotificationExt;
    permission_label(app.notification().permission_state())
}

#[tauri::command]
fn request_notification_permission(app: tauri::AppHandle) -> String {
    use tauri_plugin_notification::NotificationExt;
    permission_label(app.notification().request_permission())
}

fn permission_label(
    state: Result<tauri_plugin_notification::PermissionState, tauri_plugin_notification::Error>,
) -> String {
    match state {
        Ok(tauri_plugin_notification::PermissionState::Granted) => "granted",
        Ok(tauri_plugin_notification::PermissionState::Denied) => "denied",
        _ => "prompt",
    }
    .to_string()
}

#[tauri::command]
async fn register_push_token(
    state: tauri::State<'_, AppState>,
    platform: String,
    token: String,
    sandbox: bool,
) -> Result<(), String> {
    let engine = state.engine.clone();
    engine
        .register_push_token(&platform, &token, sandbox)
        .await
        .map_err(err)
}

#[tauri::command]
async fn unregister_push_token(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.clone();
    engine.unregister_push_token().await.map_err(err)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    language::set(std::env::var("LANG").is_ok_and(|s| s.starts_with("ru")));
    // WebView2 hides local ICE host candidates behind mDNS names by default. On a
    // LAN / Android-emulator mesh that mDNS lookup does not resolve, so P2P never
    // connects. Expose real host candidates instead; the relay still never sees
    // any media, and this only changes what peers can reach locally.
    #[cfg(windows)]
    {
        const MDNS_FLAG: &str = "--disable-features=WebRtcHideLocalIpsWithMdns";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !existing.contains("WebRtcHideLocalIpsWithMdns") {
            let combined = if existing.trim().is_empty() {
                MDNS_FLAG.to_string()
            } else {
                format!("{} {}", existing.trim(), MDNS_FLAG)
            };
            std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", combined);
        }
    }

    tracing_subscriber::fmt()
        .with_target(false)
        .with_ansi(true)
        .init();

    let builder = tauri::Builder::default();
    #[cfg(target_os = "android")]
    let builder = unified_push::install(ble::android::install(android_native::install(builder)));
    // Per-profile single-instance guard (see `instance.rs`). It runs inside
    // `setup`, before the engine opens SQLite and before any WebView2 window is
    // created, so a duplicate launch can never touch the profile on disk.
    // A `svyaz-node://` link clicked in a browser starts a second process that
    // forwards its argv to the running app instead of opening a second engine.
    let builder = builder.plugin(tauri_plugin_notification::init());
    // Updater/process are desktop-only dependencies: Android updates through the
    // APK bridge and iOS through TestFlight, so mobile never compiles them.
    #[cfg(desktop)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init());
    let app_builder = builder
        .on_window_event(|window, event| {
            // `window` is only touched on desktop; mobile has no tray to hide into.
            #[cfg(not(desktop))]
            let _ = (window, event);
            #[cfg(desktop)]
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let quitting = IS_QUITTING.load(std::sync::atomic::Ordering::SeqCst);
                    // Only the main window of a *running* app may be given to
                    // the tray. During a quit every close must pass through,
                    // otherwise `prevent_close()` cancels `app.exit(0)` and the
                    // process survives as a zombie with a dead tray icon.
                    if close_decision(window.label() == "main", quitting)
                        == CloseDecision::PassThrough
                    {
                        return;
                    }
                    let app = window.app_handle();
                    let engine = app.state::<AppState>().engine.clone();
                    // A microphone test must never outlive the window: the
                    // cold tray unloads the WebView but keeps the engine, so a
                    // forgotten level meter would hold the device forever.
                    let mic_engine = engine.clone();
                    std::thread::spawn(move || mic_engine.stop_audio_mic_test());
                    // Closing the window with “close to tray” off is a real quit:
                    // let the process finish instead of leaving it invisible in
                    // the tray. The toast WebView must go too or it keeps the
                    // event loop alive.
                    let close_to_tray = app
                        .try_state::<ShellSettings>()
                        .map(|settings| settings.close_to_tray())
                        .unwrap_or(true);
                    if !close_to_tray {
                        // The close request itself is the quit: hide nothing,
                        // but remove the tray icon and checkpoint off-thread.
                        begin_quit(app, false);
                        return;
                    }
                    api.prevent_close();
                    collapse_main_window(app);
                }
                tauri::WindowEvent::Focused(focused) => {
                    if window.label() != "main" {
                        return;
                    }
                    let app = window.app_handle();
                    let engine = app.state::<AppState>().engine.clone();
                    engine.set_window_focused(*focused);
                    if *focused {
                        // The user is back: the taskbar no longer needs
                        // attention and nothing that arrived while the window
                        // was hidden is still “missed”.
                        let _ = window.request_user_attention(None);
                        if let Some(state) = app.try_state::<DesktopUnread>() {
                            state.afk_reset();
                        }
                        // Corner cards are obsolete and an always-on-top
                        // overlay left over the window would eat clicks.
                        dismiss_toast_cards(app);
                        // The open chat was counted unread while it could not be
                        // shown; now it is on screen. SQLite work stays off the
                        // window event loop.
                        let read_engine = engine.clone();
                        std::thread::spawn(move || read_engine.mark_active_chat_read());
                    }
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let (profile, profile_dir) =
                profile_location(app).map_err(|e| format!("profile: {e}"))?;

            #[cfg(desktop)]
            shell_log::init(&profile_dir);

            // One process per profile, and this must be decided before the
            // engine opens SQLite or a WebView2 folder: a duplicate that started
            // would corrupt the WAL / WebView2 cache of the running client.
            #[cfg(windows)]
            {
                let key = instance::profile_key(&profile_dir);
                let forward_handle = app.handle().clone();
                let outcome = instance::acquire(&key, move |argv| {
                    // The receiver thread answers cheaply, so the second process
                    // would leave silently even when the running UI is frozen.
                    // Hand the work to the main thread and wait for it: a wedged
                    // window then produces a clear error instead of a no-op.
                    let (done_tx, done_rx) = std::sync::mpsc::channel();
                    let main_handle = forward_handle.clone();
                    let queued = forward_handle.run_on_main_thread(move || {
                        match argv.iter().find(|arg| is_deep_link(arg)) {
                            Some(link) => remember_deep_link(&main_handle, link),
                            None => wake_main_window(&main_handle),
                        }
                        let _ = done_tx.send(());
                    });
                    if queued.is_err() {
                        return false;
                    }
                    if !UI_READY.load(std::sync::atomic::Ordering::SeqCst) {
                        // Still starting up: the window appears on its own.
                        return true;
                    }
                    done_rx
                        .recv_timeout(std::time::Duration::from_millis(2_000))
                        .is_ok()
                });
                match outcome {
                    instance::Acquire::Owner(guard) => {
                        app.manage(guard);
                    }
                    instance::Acquire::Forwarded => {
                        tracing::info!("second launch: forwarded to the running client");
                        std::process::exit(0);
                    }
                    instance::Acquire::Unresponsive => {
                        tracing::warn!("second launch: owner does not answer; refusing to start");
                        instance::report_unresponsive(&profile);
                        std::process::exit(1);
                    }
                }
            }

            let config = EngineConfig {
                profile: profile.clone(),
                profile_dir: profile_dir.clone(),
                server_url: default_server_url(),
            };
            tracing::info!(
                "Svyaz client: profile={} dir={} server={}",
                config.profile,
                config.profile_dir.display(),
                config.server_url
            );

            let engine = tauri::async_runtime::block_on(async move { Engine::new(config) })
                .map_err(|e| format!("failed to initialise client engine: {e}"))?;
            let engine = Arc::new(engine);
            app.manage(AppState {
                engine: engine.clone(),
                ratchet: Default::default(),
            });
            #[cfg(desktop)]
            app.manage(ShellSettings::load(&engine));
            app.manage(ToastQueue::default());
            app.manage(PendingWakeup::default());
            app.manage(DeepLinkState::default());
            app.manage(ssh::Jobs::default());

            // Windows starts a protocol link as `svyaz-node.exe <url>`; keep it
            // until the React UI mounts (it asks once through the command).
            #[cfg(desktop)]
            if let Some(link) = std::env::args().skip(1).find(|arg| is_deep_link(arg)) {
                set_pending_deep_link(app.handle(), link.as_str());
            }

            // Desktop: keep the WebView2 profile next to the client profile; Tauri
            // otherwise defaults to %LOCALAPPDATA% on C:, which has almost no space.
            // Android has a single system webview, configured by tauri.android.conf.json.
            #[cfg(desktop)]
            {
                // Remember where the WebView2 profile lives so the window can be
                // rebuilt after a cold-tray destroy without touching C:.
                app.manage(DesktopShell::new(profile_dir.clone()));
                // Stage 1C: supervisor for the optional embedded node.
                app.manage(local_server::LocalServerState::new(profile_dir.clone()));
                // Badge/AFK state lives in Rust so a cold tray (no WebView) still
                // keeps the tray icon and tooltip current.
                app.manage(DesktopUnread::new(base_desktop_icon(app.handle())));

                // Presence watchdog. The Win32 idle query must live in Rust:
                // the cold tray destroys the WebView, and a PC that is merely
                // minimized is still online, not offline. `away` after five
                // idle minutes (or MESSEGER_IDLE_AWAY_SECS); the next tick with
                // any mouse/keyboard input reports `online` again. A 5 s poll
                // is a single GetLastInputInfo call — effectively free.
                let idle_engine = engine.clone();
                std::thread::Builder::new()
                    .name("presence-idle".into())
                    .spawn(move || {
                        let away_after_ms = afk::away_after_secs(
                            std::env::var("MESSEGER_IDLE_AWAY_SECS").ok().as_deref(),
                        ) * 1_000;
                        let mut last = PresenceStatus::Online;
                        loop {
                            std::thread::sleep(std::time::Duration::from_secs(5));
                            let idle = afk::system_idle_ms().unwrap_or(0);
                            let next = afk::presence_for_idle(idle, away_after_ms);
                            if next != last {
                                idle_engine.set_presence(next);
                                last = next;
                            }
                        }
                    })
                    .map_err(|e| format!("presence watchdog: {e}"))?;

                // Login autostart (`HKCU\...\Run` → `--autostart`) must not flash
                // a window: the process starts exactly like a cold tray — tray
                // icon, engine, WebSocket and native notifications only. The
                // WebView (main and the corner-card overlay) is built on demand
                // by a tray click, a notification click or an incoming call.
                if autostart::is_autostart_start(std::env::args().skip(1)) {
                    tracing::info!("autostart: starting in the tray without a window");
                    // No window exists, so nothing is on screen: incoming messages
                    // for the active chat must count as unread.
                    engine.set_window_focused(false);
                } else {
                    create_main_window(app.handle())?;

                    // Hidden corner-card overlay; shares the same WebView2 profile
                    // so nothing is written to C: and it never steals focus from
                    // games.
                    setup_toast_window(app.handle())?;
                }

                setup_tray(app.handle())?;
                // The tray was just created, so the initial badge/tooltip from the
                // saved profile can be applied now.
                refresh_desktop_unread(app.handle());
                // The embedded node is a background service: start it again when
                // the user left it on, then show its state in the tray tooltip.
                local_server::spawn_autostart(app.handle().clone());
                local_server::refresh_tray(app.handle());

                // Clicking a system notification brings a hidden/tray window back;
                // when the notification was about a chat, open it once the UI is
                // ready (the chat id is kept by the Rust side).
                use tauri_plugin_notification::NotificationExt;
                let handle = app.handle().clone();
                let _ = app.notification().on_action(move |action| {
                    let target = handle.clone();
                    let chat = action
                        .notification()
                        .and_then(|notification| notification.extra().get("chat_id"))
                        .and_then(|value| value.as_str())
                        .map(str::to_owned);
                    match chat {
                        Some(chat_id) => wake_main_window_for_chat(&target, chat_id),
                        None => wake_main_window(&target),
                    }
                });
            }

            // Forward every engine event to the thin UI. In cold-tray mode the
            // WebView is destroyed, so nobody listens: messages become native
            // notifications and an incoming call resurrects the window with the
            // event queued for the fresh frontend.
            let handle = app.handle().clone();
            #[cfg(target_os = "android")]
            android_native::watch(handle.clone(), engine.clone());
            #[cfg(target_os = "android")]
            unified_push::watch(handle.clone(), engine.clone());
            #[cfg(desktop)]
            let engine_events = engine.clone();
            let mut rx = engine.subscribe();
            tauri::async_runtime::spawn(async move {
                while let Ok(event) = rx.recv().await {
                    #[cfg(desktop)]
                    {
                        track_call_event(&engine_events, &event);
                        match &event {
                            // The engine re-emits this list after every unread
                            // mutation (new message, read here, read on the phone,
                            // mute, logout), so it is the canonical badge source.
                            EngineEvent::Chats(chats) => {
                                let unread: i64 = chats
                                    .iter()
                                    .filter(|chat| !chat.muted)
                                    .map(|chat| chat.unread.max(0))
                                    .sum();
                                set_desktop_unread(&handle, unread);
                            }
                            EngineEvent::Message(message) => {
                                note_afk_message(&handle, &engine_events, message);
                            }
                            EngineEvent::SessionRevoked { .. } => {
                                set_desktop_unread(&handle, 0);
                            }
                            EngineEvent::Auth { .. } => refresh_desktop_unread(&handle),
                            _ => {}
                        }
                        if handle.get_webview_window("main").is_none() {
                            match &event {
                                EngineEvent::Message(message) => {
                                    notify_without_window(&handle, &engine_events, message);
                                }
                                EngineEvent::CallIncoming { .. } => {
                                    wake_main_window_with_event(&handle, &event);
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Err(e) = handle.emit("engine-event", &event) {
                        tracing::debug!("emit failed: {e}");
                    }
                }
            });

            // App verifies the pinned node before requesting session restoration.
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ssh::ssh_probe,
            ssh::ssh_install,
            ssh::ssh_cancel,
            #[cfg(target_os = "android")]
            android_native::get_permissions_status,
            #[cfg(target_os = "android")]
            android_native::request_permission,
            #[cfg(target_os = "android")]
            android_native::open_permission_settings,
            #[cfg(target_os = "android")]
            android_native::take_call_action,
            #[cfg(target_os = "android")]
            unified_push::unified_push,
            engine_info,
            cache_limit_options,
            auto_download_options,
            restore_session,
            connection_state,
            connection_route,
            lan_settings,
            lan_pair_start,
            ble::ble_status,
            ble::ble_set_enabled,
            lan_pair_poll,
            lan_pair_cancel,
            lan_probe,
            lan_add,
            lan_update,
            get_transport_settings,
            set_transport_mode,
            audio_list_devices,
            audio_get_settings,
            audio_set_settings,
            audio_start_mic_test,
            audio_stop_mic_test,
            native_call_get_enabled,
            native_call_set_enabled,
            native_call_start,
            native_call_apply_sdp,
            native_call_add_ice,
            native_call_set_muted,
            native_call_set_volume,
            native_call_stop,
            list_chats,
            open_chat,
            open_chat_at,
            older_messages,
            message_location,
            storage_stats,
            chat_e2e_info,
            chat_federation_status,
            media_payload,
            media_payload_meta,
            media_bytes,
            media_preview_payload,
            download_media_preview,
            login,
            login_two_factor,
            recover_with_admin_code,
            recover_with_key,
            security_status,
            totp_setup,
            totp_enable,
            totp_disable,
            regenerate_backup_codes,
            create_recovery_key,
            generate_recovery_key,
            set_recovery_mode,
            delete_recovery_key,
            restore_identity_from_escrow,
            admin_issue_recovery_code,
            admin_revoke_recovery_codes,
            admin_reset_totp,
            register,
            accept_legal,
            setup_claim,
            take_pending_deep_link,
            logout,
            ratchet_action,
            export_identity_backup,
            import_identity_backup,
            portable_identity_root,
            identity_status,
            bind_identity,
            export_account_snapshot,
            export_account_snapshot_with_recovery_key,
            import_account_snapshot,
            import_account_snapshot_with_recovery_key,
            migration_peer_hints,
            issue_migration_cert,
            account_migrate_out,
            account_migrate_in,
            server_info,
            validate_invite,
            revoke_invite,
            admin_users,
            probe_migration_node,
            submit_feedback,
            developer_feedback_config_status,
            submit_developer_feedback,
            admin_feedback,
            admin_set_feedback_status,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_access,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_load_key_file,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_clear_key,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_key_status,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_list,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_set_status,
            #[cfg(desktop)]
            developer_feedback::developer_feedback_delete,
            list_sessions,
            revoke_session,
            change_password,
            create_invite,
            list_invites,
            ice_config,
            fetch_node_document,
            verify_node_signature,
            set_server_url,
            create_chat,
            resolve_federated_user,
            directory_search,
            get_privacy,
            update_privacy,
            accept_chat_request,
            decline_chat_request,
            admin_node_settings,
            admin_bridge,
            node_management,
            admin_set_node_settings,
            admin_set_media_retention,
            admin_storage_stats,
            admin_storage_prune,
            create_saved_chat,
            create_group_chat,
            search_users,
            recent_contacts,
            list_group_invites,
            accept_group_invite,
            decline_group_invite,
            group_chat_invites,
            invite_to_group,
            cancel_group_invite,
            update_channel_settings,
            get_post_comments,
            send_post_comment,
            send_post_comment_media,
            mark_channel_views,
            send_text,
            send_media,
            cancel_upload,
            resume_upload,
            pending_uploads,
            forward_message,
            send_call_history,
            pin_message,
            unpin_message,
            set_chat_muted,
            set_chat_pinned,
            set_chat_archived,
            mark_chat_read,
            set_chat_marked_unread,
            clear_chat_history,
            delete_chat,
            set_disappear_ttl,
            pin_status,
            set_pin,
            verify_pin,
            clear_pin,
            list_blocked_users,
            block_user,
            unblock_user,
            export_sync_bundle,
            import_sync_bundle,
            current_platform,
            set_presence,
            app_version,
            check_update,
            check_app_update,
            download_app_update,
            download_update,
            install_update,
            install_desktop_update,
            get_autostart_enabled,
            set_autostart_enabled,
            local_server::local_server_status,
            local_server::local_server_pair,
            local_server::local_server_start,
            local_server::local_server_stop,
            local_server::local_server_restart,
            local_server::local_server_update_config,
            local_server::local_server_pick_data_dir,
            notification_permission,
            request_notification_permission,
            show_desktop_toast,
            dismiss_desktop_toast,
            dismiss_desktop_toast_chat,
            dismiss_desktop_toast_call,
            set_desktop_toast_height,
            toast_sync_toasts,
            toast_open_chat,
            toast_call_action,
            main_window_state,
            register_push_token,
            unregister_push_token,
            set_read_receipts,
            save_chat_draft,
            upload_my_avatar,
            delete_my_avatar,
            upload_chat_avatar,
            delete_chat_avatar,
            avatar_data,
            notify,
            open_external,
            edit_message,
            delete_message,
            toggle_reaction,
            search_messages,
            send_typing,
            rename_chat,
            update_chat_description,
            set_profile,
            set_perk,
            list_chat_media,
            chat_media_counts,
            add_member,
            kick_member,
            set_member_role,
            leave_group,
            export_cached_media,
            set_cache_limit,
            clear_cache,
            clear_cache_filtered,
            set_media_protected,
            auto_download_max_bytes,
            set_auto_download_max_bytes,
            download_deferred_media,
            download_file_with_progress,
            cancel_file_download,
            open_downloaded_file,
            reveal_downloaded_file,
            share_downloaded_file,
            leave_chat,
            get_setting,
            set_setting,
            update_window_title,
            set_ui_language,
            start_call,
            accept_call,
            decline_call,
            leave_call,
            end_call,
            set_call_media_state,
            send_call_signal,
            get_active_call,
            get_group_call,
            group_call_join,
            group_call_crypto,
            group_call_sdp,
            group_call_ice,
            group_call_state,
            group_call_leave,
            set_call_active,
            take_pending_wakeup,
        ]);

    // Destroying the last WebView must not end the process: the engine keeps the
    // WebSocket and notifications alive in the tray. Only “Выйти” sets the flag.
    #[cfg(desktop)]
    {
        let app = app_builder
            .build(tauri::tauri_build_context!())
            .expect("error while building Svyaz");
        app.run(|app_handle, event| match event {
            tauri::RunEvent::Ready => {
                UI_READY.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            tauri::RunEvent::ExitRequested { api, .. } => {
                if exit_action(IS_QUITTING.load(std::sync::atomic::Ordering::SeqCst))
                    == ExitAction::PreventExit
                {
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    state.engine.stop_native_call();
                    // The quit path already checkpointed off-thread. This event
                    // then only fires for an OS log-off/forced exit, where the
                    // process is about to die anyway: checkpoint synchronously so
                    // the write-ahead log is not left behind.
                    if !IS_QUITTING.load(std::sync::atomic::Ordering::SeqCst) {
                        state.engine.checkpoint_db();
                    }
                }
                // Also covers a crash/OS log-off path that skips «Выйти».
                local_server::stop_on_exit_bounded(app_handle, std::time::Duration::from_secs(2));
            }
            _ => {}
        });
    }
    #[cfg(not(desktop))]
    app_builder
        .build(tauri::tauri_build_context!())
        .expect("error while building Svyaz")
        .run(|app_handle, event| {
            // Android delivers `svyaz-node://setup?...` here from the
            // `VIEW`/`BROWSABLE` intent filter declared in the APK manifest.
            match event {
                tauri::RunEvent::Opened { urls } => {
                    for url in urls {
                        remember_deep_link(app_handle, url.as_str());
                    }
                }
                // Android/iOS can kill the process without a clean window close,
                // so release the microphone/speakers from the exit hook as well.
                tauri::RunEvent::Exit => {
                    if let Some(state) = app_handle.try_state::<AppState>() {
                        state.engine.stop_native_call();
                    }
                }
                _ => {}
            }
        });
}
