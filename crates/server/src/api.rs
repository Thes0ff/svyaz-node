//! HTTP API + WebSocket endpoint.

use crate::apns::PushKind;
pub(crate) mod language;
mod recovery;
use crate::auth::{client_ip, human_retry, valid_account_username, validate_password, AttemptKind};
use crate::call::CallError;
use crate::db::{
    DbError, DbResult, FederationPeer, MediaUploadRow, SecondFactorProof, TwoFactorLogin,
};
use crate::fed_calls::RemoteDevice;
use crate::federation::{
    self, CallAnswerPayload, CallEndPayload, CallMediaStatePayload, CallOfferPayload,
    CallRingingPayload, CallSignalPayload, DmMessagePayload, DmReceiptPayload,
    DmRequestDecisionPayload, FederatedMediaRef, FederationAddPeerRequest, FederationEventEnvelope,
    FederationMode, GroupActionPayload, GroupCallConfigPayload, GroupCallEvictPayload,
    GroupCallIcePayload, GroupCallJoinPayload, GroupCallLeavePayload, GroupCallSdpPayload,
    GroupCallSnapshotPayload, GroupCallStatePayload, GroupFanoutPayload, GroupLeavePayload,
    GroupMemberUpdatedPayload, GroupStatePayload, GroupSubmitPayload, IdentityChatRebindPayload,
    IdentityMigratedPayload,
};
use crate::relay::{AcceptMedia, AcceptPreview, ByteRange, RetentionMode};
use crate::security;
use crate::{policies, setup, AppState, ServerConfig};
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, OriginalUri, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use messeger_media_sfu::sfu::{Admission, SdpKind, SfuCommand, SfuHandle};
use messeger_shared::{
    now_ms, AddMemberRequest, AdminRecoveryCodeResponse, AdminUserDto, ApiErrorBody,
    AvatarUploadResponse, BackupCodesResponse, BindIdentityRequest, BlockedUserDto, CallKind,
    CallParticipantDto, CallParticipantState, CallSignal, ChangePasswordRequest, ChannelViewCount,
    ChannelViewsRequest, ChannelViewsResponse, ChatDto, ChatKind, ChatMemberDevice, ChatMemberKey,
    ChatMemberRole, ClearChatHistoryRequest, ClientEvent, CreateChatRequest,
    CreateGroupChatRequest, CreateInviteRequest, CreateInvitesRequest, DataDirDiskStats,
    DeclineRequest, DeliveredResponse, DirectoryEntry, DirectorySearchResult, DirectoryStatus,
    E2eEnvelope, EditMessageRequest, EditOfficialNewsRequest, FederatedUserInfo, FederatedUserKeys,
    FeedbackCreated, FeedbackReportDto, FeedbackRequest, FeedbackStatusRequest, GroupCallInfo,
    GroupFederationStatus, GroupInviteDto, GroupInviteInfo, GroupInviteStatus, IceConfigResponse,
    IceServerConfig, IdentityBackupDto, IdentityBackupRequest, IdentityStatus, InviteCodeInfo,
    InviteValidation, LoginChallenge, LoginRequest, LoginResponse, LoginTwoFactorRequest,
    MediaInfo, MediaKind, MediaUploadInitRequest, MediaUploadInitResponse, MediaUploadStatus,
    MessageDeletionDto, MessageDto, MessageKind, MigrateInRequest, MigrateInResponse,
    MigrateOutRequest, MigrateOutResponse, MigrationCert, MigrationNodeStatus, NodeCapabilities,
    NodeInfoResponse, NodeSettings, OfficialNewsRequest, OfficialNewsResponse,
    PasswordConfirmRequest, PinMessageRequest, PowParamsResponse, PowStamp, PresenceStatus,
    PreviewUploadResponse, PrivacySettings, ProbeMigrationNodeRequest, PublishDeviceKeyRequest,
    PushTokenRequest, RebindDeviceRequest, RecoverWithAdminCodeRequest, RecoverWithKeyRequest,
    RecoveryKeyInfo, RecoveryMode, RecoveryModeRequest, RecoveryResult, Registration, ReleaseInfo,
    ResolveUserRequest, SecurityStatus, SendReactionRequest, SendTextRequest, ServerEvent,
    ServerInfoResponse, SessionInfo, SetRecoveryKeyRequest, SetRoleRequest, SetupClaimRequest,
    StoragePruneResult, StorageStats, SyncBundleDto, SyncBundleRequest, TotpEnableRequest,
    TotpEnableResponse, TotpSetupResponse, TransportInfo, UpdateChannelSettingsRequest,
    UpdateChatRequest, UpdateNodeSettingsRequest, UpdatePrivacyRequest, UpdateProfileRequest,
    UserDto, UserSearchResult, VapidPublicKeyResponse, WebPushSubscribeRequest,
    WebPushSubscribeResponse, DM_PRIVACY_CONTACTS_ONLY, DM_PRIVACY_TRUSTED_NODES,
    FEEDBACK_MAX_CONTACT, FEEDBACK_MAX_LOGS, FEEDBACK_MAX_META, FEEDBACK_MAX_TEXT, MAX_MEDIA_BYTES,
    MEDIA_UPLOAD_TTL_MS, QUICK_REACTIONS, REQUEST_STATE_INCOMING, REQUEST_STATE_NONE,
    REQUEST_STATE_OUTGOING, SERVER_VERSION, TURN_TTL_SECS,
};
use serde::Deserialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tracing::info;

pub(crate) mod call_keys;
mod developer_feedback;
pub(crate) use developer_feedback::origin as developer_feedback_origin;
mod e2ee;
pub(crate) mod guests;
mod lan;
mod pack;
pub mod pairing;

pub fn router(state: Arc<AppState>) -> Router {
    let json_limit = state.config.json_body_limit_bytes.max(64 * 1024);
    let big_limit = (MAX_MEDIA_BYTES as usize) + 2 * 1024 * 1024;
    Router::new()
        .route("/api/health", get(health))
        .route("/api/node/active-calls", get(active_calls))
        .route("/api/server-info", get(server_info))
        .route("/api/node/info", get(node_info))
        .merge(e2ee::routes())
        .route("/api/node/local-network", get(node_local_network))
        .route("/api/node/legal", get(node_legal))
        .route("/api/federation/v1/ping", post(federation_ping))
        .route("/api/federation/v1/events", post(federation_events))
        .route("/api/federation/v1/calls", post(federation_calls))
        .route(
            "/api/federation/v1/users/{username}/keys",
            get(federation_user_keys),
        )
        .route("/api/federation/v1/blobs/{media_id}", get(federation_blob))
        .route(
            "/api/federation/v1/blobs/{media_id}/ack",
            post(federation_blob_ack),
        )
        .route("/api/federation/v1/directory", get(federation_directory))
        .route(
            "/api/federation/users/resolve",
            post(federation_resolve_user),
        )
        .route("/api/federation/directory/search", get(directory_search))
        .route("/api/federation/delivery", post(federation_delivery))
        .route("/api/federation/directory/status", get(directory_status))
        .route("/api/federation/pow/params", get(pow_params))
        .route(
            "/api/profile/privacy",
            get(get_privacy).patch(update_privacy),
        )
        .route("/api/admin/federation/status", get(admin_federation_status))
        .route(
            "/api/admin/federation/peers",
            get(admin_list_federation_peers).post(admin_add_federation_peer),
        )
        .route(
            "/api/admin/federation/peers/{node_id}",
            delete(admin_delete_federation_peer),
        )
        .route(
            "/api/admin/federation/peers/{node_id}/block",
            post(admin_block_federation_peer),
        )
        .route(
            "/api/admin/federation/peers/{node_id}/ping",
            post(admin_ping_federation_peer),
        )
        .route(
            "/api/admin/federation/peers/{node_id}/test-event",
            post(admin_test_federation_event),
        )
        .route(
            "/api/admin/federation/directory/sync",
            post(admin_directory_sync),
        )
        .route(
            "/api/admin/node/settings",
            get(admin_node_settings).patch(update_admin_node_settings),
        )
        .route("/api/admin/node/network", get(admin_node_network))
        .route("/api/admin/storage/stats", get(admin_storage_stats))
        .route("/api/admin/storage/prune", post(admin_storage_prune))
        .route("/api/setup/claim", post(setup_claim))
        .route("/api/setup/claim-v2", post(setup_claim_v2))
        .route("/api/transport", get(transport_info))
        .route("/api/auth/register", post(register))
        .route("/api/auth/register-v2", post(register_v2))
        .route("/api/auth/login", post(login))
        .route("/api/auth/login/2fa", post(login_two_factor))
        .route("/api/auth/rebind-device", post(rebind_device))
        .route("/api/auth/recover/admin", post(recover_with_admin_code))
        .route("/api/auth/recover/key", post(recover_with_key))
        .route("/api/auth/recover/prepare", post(recovery::prepare))
        .route("/api/auth/recover/exchange", post(recovery::exchange))
        .route("/api/account/recovery-state", get(recovery::snapshot))
        .route("/api/account/recovery-change", post(recovery::change))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/devices", get(list_my_devices))
        .route("/api/auth/device-key", post(publish_device_key))
        .route("/api/auth/sessions/{session_id}", delete(revoke_session))
        .route("/api/auth/change-password", post(change_password))
        .route("/api/security/status", get(security_status))
        .route("/api/security/2fa/setup", post(totp_setup))
        .route("/api/security/2fa/enable", post(totp_enable))
        .route("/api/security/2fa/disable", post(totp_disable))
        .route("/api/security/2fa/backup-codes", post(totp_backup_codes))
        .route(
            "/api/account/identity-backup",
            get(get_identity_backup).put(put_identity_backup),
        )
        .route("/api/account/identity/status", get(account_identity_status))
        .route("/api/account/identity/bind", post(bind_account_identity))
        .route("/api/account/migrate-out", post(account_migrate_out))
        .route("/api/account/migrate-in", post(account_migrate_in))
        .route(
            "/api/account/migration/probe-node",
            post(account_probe_migration_node),
        )
        .route("/api/account/recovery-mode", post(set_recovery_mode))
        .route("/api/account/accept-legal", post(accept_legal))
        .route(
            "/api/account/recovery-key",
            axum::routing::put(set_recovery_key).delete(delete_recovery_key),
        )
        .route(
            "/api/devices/push-token",
            post(set_push_token).delete(delete_push_token),
        )
        .route("/api/push/vapid-public-key", get(vapid_public_key))
        .route("/api/push/test", post(web_push_test))
        .route(
            "/api/push/web-subscribe",
            post(web_push_subscribe).delete(web_push_unsubscribe),
        )
        .route("/api/admin/invites", get(list_invites).post(create_invite))
        .route("/api/admin/invites/{code}", delete(revoke_invite))
        .route("/api/admin/users", get(list_admin_users))
        .route(
            "/api/admin/users/{user_id}/ban",
            post(admin_ban_user).delete(admin_unban_user),
        )
        .route(
            "/api/admin/users/{user_id}/recovery-code",
            post(admin_issue_recovery_code).delete(admin_revoke_recovery_code),
        )
        .route("/api/admin/users/{user_id}/2fa", delete(admin_reset_totp))
        .route("/api/feedback", post(submit_feedback))
        .route("/api/admin/feedback", get(list_feedback))
        .route("/api/admin/feedback/{id}", patch(update_feedback))
        .merge(developer_feedback::reader_routes(state.clone()))
        .route("/api/invites/validate/{code}", get(validate_invite))
        .route("/invite/{code}", get(invite_page))
        .route("/download", get(download_page))
        .route("/apps", get(apps_redirect))
        .route("/api/calls/ice-config", get(ice_config))
        .route("/api/me", get(me))
        .route("/api/users/me/profile", patch(update_profile))
        .route("/api/users/me/perk", patch(set_perk))
        .route("/api/users/search", get(search_users))
        .route("/api/users/blocked", get(list_blocked_users))
        .route(
            "/api/users/{user_id}/block",
            post(block_user).delete(unblock_user),
        )
        .route(
            "/api/sync/history-bundle",
            get(fetch_sync_bundle).post(store_sync_bundle),
        )
        .route(
            "/api/sync/history-bundle/{bundle_id}",
            get(fetch_sync_bundle_by_id).delete(delete_sync_bundle),
        )
        .route("/api/releases/latest", get(latest_release))
        // Tauri v2 updater endpoint for the Windows channel (signed latest.json).
        .route(
            "/api/releases/windows/latest.json",
            get(latest_desktop_manifest),
        )
        .route("/api/releases/download/{filename}", get(download_release))
        .route(
            "/api/admin/releases",
            post(upload_release).layer(DefaultBodyLimit::max(big_limit)),
        )
        .route(
            "/api/users/me/avatar",
            post(upload_my_avatar).delete(delete_my_avatar),
        )
        .route("/api/avatars/{avatar_id}", get(get_avatar))
        .route("/api/chats", get(list_chats).post(create_chat))
        .route("/api/chats/saved", post(create_saved_chat))
        .route("/api/chats/group", post(create_group_chat))
        .route("/api/group-invites", get(list_group_invites))
        .route(
            "/api/group-invites/{invite_id}/accept",
            post(accept_group_invite),
        )
        .route(
            "/api/group-invites/{invite_id}/decline",
            post(decline_group_invite),
        )
        .route("/api/chats/{chat_id}", patch(update_chat))
        .route(
            "/api/chats/{chat_id}/channel",
            patch(update_channel_settings),
        )
        .route("/api/chats/{chat_id}/views", post(mark_channel_views))
        .route(
            "/api/chats/{chat_id}/posts/{post_id}/comments",
            get(list_post_comments),
        )
        .route("/api/admin/official-news", post(publish_official_news))
        .route(
            "/api/admin/official-news/{message_id}",
            patch(edit_official_news),
        )
        .route(
            "/api/chats/{chat_id}/members",
            get(chat_member_keys).post(add_member),
        )
        .route(
            "/api/chats/{chat_id}/members/{user_id}",
            delete(kick_member),
        )
        .route(
            "/api/chats/{chat_id}/members/{user_id}/role",
            patch(set_member_role),
        )
        .route(
            "/api/chats/{chat_id}/invites",
            get(list_chat_invites).post(invite_members),
        )
        .route(
            "/api/chats/{chat_id}/invites/{invite_id}",
            delete(cancel_group_invite),
        )
        .route("/api/chats/{chat_id}/leave", post(leave_chat))
        .route("/api/chats/{chat_id}/accept", post(accept_chat_request))
        .route("/api/chats/{chat_id}/decline", post(decline_chat_request))
        .route(
            "/api/chats/{chat_id}/avatar",
            post(upload_chat_avatar).delete(delete_chat_avatar),
        )
        .route("/api/chats/{chat_id}/deletions", get(list_deletions))
        .route(
            "/api/chats/{chat_id}/federation-status",
            get(chat_federation_status),
        )
        .route("/api/chats/{chat_id}/clear", post(clear_chat_history))
        .route("/api/chats/{chat_id}/call", get(group_call_info))
        .route(
            "/api/chats/{chat_id}/pin",
            post(pin_message).delete(unpin_message),
        )
        .route("/api/messages", get(list_messages).post(send_text))
        .route(
            "/api/messages/{message_id}",
            patch(edit_message).delete(delete_message),
        )
        .route(
            "/api/messages/{message_id}/reactions",
            post(toggle_reaction),
        )
        .route(
            "/api/media/upload",
            post(upload_media).layer(DefaultBodyLimit::max(big_limit)),
        )
        .route(
            "/api/media/preview",
            post(upload_preview).layer(DefaultBodyLimit::max(big_limit)),
        )
        .route("/api/media/uploads/init", post(media_upload_init))
        .route("/api/media/uploads/{upload_id}", get(media_upload_status))
        .route(
            "/api/media/uploads/{upload_id}/chunks/{index}",
            put(media_upload_chunk).layer(DefaultBodyLimit::max(
                messeger_shared::MEDIA_CHUNK_MAX_BYTES as usize + 64 * 1024,
            )),
        )
        .route(
            "/api/media/uploads/{upload_id}/complete",
            post(media_upload_complete),
        )
        .route("/api/media/{media_id}", get(download_media))
        .route("/api/media/{media_id}/delivered", post(media_delivered))
        .route("/ws", get(ws_upgrade).connect(ws_upgrade))
        .route("/api/lan/ws", get(lan::ws_upgrade))
        .route(
            "/api/lan/pair/hello",
            post(pairing::hello).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/lan/pair/claim",
            post(pairing::claim).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/lan/pair/status",
            post(pairing::status).layer(DefaultBodyLimit::max(2048)),
        )
        .merge(crate::bridge::routes())
        .merge(pack::routes())
        .merge(guests::routes())
        .fallback(serve_web)
        .layer(middleware::from_fn(guests::isolate))
        .layer(DefaultBodyLimit::max(json_limit))
        .layer(cors_layer())
        // Only this public route bypasses bearer isolation and the normal CORS layer.
        .merge(developer_feedback::public_routes())
        .layer(middleware::from_fn_with_state(
            state
                .config
                .developer_feedback_url
                .as_deref()
                .and_then(developer_feedback::origin),
            security_headers,
        ))
        .layer(middleware::from_fn(client_ip_middleware))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::SERVICE_UNAVAILABLE,
            Duration::from_secs(600),
        ))
        .with_state(state)
}

/// `X-Real-IP` is trusted only when the TCP peer is loopback (nginx on the same
/// box). Every rate-limited handler reads [`ClientIp`] from the request.
#[derive(Debug, Clone)]
pub struct ClientIp(pub String);

async fn client_ip_middleware(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    req.extensions_mut()
        .insert(ClientIp(client_ip(&headers, peer)));
    next.run(req).await
}

/// Baseline hardening headers for every response (JSON and the invite page).
async fn security_headers(
    State(feedback_origin): State<Option<String>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let is_invite_page = path.starts_with("/invite/") || path == "/download";
    // Everything outside the API, the socket and the invite landing page is the
    // bundled PWA and needs a normal app CSP (WASM, blob media, same-origin WS).
    let is_web_app = !path.starts_with("/api/")
        && !(path.starts_with("/bridge/") && path.contains("/api/"))
        && path != "/ws"
        && path != "/download"
        && path != "/apps"
        && !path.starts_with("/invite/");
    let ru = language::preference(req.headers())
        .map_or_else(setup::language_is_russian, |lang| lang == "ru");
    let mut response = language::RUSSIAN.scope(ru, next.run(req)).await;
    let headers = response.headers_mut();
    if is_invite_page || path == "/" || path.starts_with("/api/") {
        headers.append(header::VARY, HeaderValue::from_static("Accept-Language"));
    }
    // JSON is UTF-8 by definition, but Windows PowerShell 5.1 and some proxies
    // fall back to CP1252/Latin-1 unless the charset is explicit (Cyrillic node
    // names then arrive as mojibake).
    if path == "/api/node/info"
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("application/json"))
    {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
    }
    if path.contains("/join/") || path.contains("/api/guest/") || path.contains("/guest-links") {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    let csp = if path == "/download" {
        // Self-contained page: inline style/script, own icons (favicon / touch icon).
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    } else if is_invite_page {
        // The invite landing page is the only inline-script HTML we render; it
        // needs one inline script (copy button) and inline styles, nothing else.
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    } else if is_web_app {
        // PWA: hashed assets and the WASM crypto module from the same origin,
        // blob/data URLs for local media previews, and the same-origin socket.
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self' ws: wss: https://api.github.com/repos/Thes0ff/svyaz-node/releases/latest; worker-src 'self' blob:; manifest-src 'self'; object-src 'none'; base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
    } else {
        "default-src 'none'; frame-ancestors 'none'; base-uri 'none'"
    };
    let policy = feedback_origin
        .filter(|_| is_web_app)
        .and_then(|origin| {
            HeaderValue::from_str(&csp.replace(
                "connect-src 'self'",
                &format!("connect-src 'self' {origin}"),
            ))
            .ok()
        })
        .unwrap_or_else(|| HeaderValue::from_static(csp));
    headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    response
}

/// Origins the embedded UI can use:
/// * `http://tauri.localhost` (Windows WebView2 custom protocol),
/// * `https://tauri.localhost` / `tauri://localhost` (other Tauri backends),
/// * local Vite / HTTP origins for `tauri dev` and manual testing.
pub fn is_allowed_origin(origin: &str) -> bool {
    matches!(
        origin,
        "http://tauri.localhost"
            | "https://tauri.localhost"
            | "tauri://localhost"
            | "http://localhost:5179"
            | "http://127.0.0.1:5179"
            | "http://localhost:8088"
            | "http://127.0.0.1:8088"
            | "https://localhost:8443"
            | "https://127.0.0.1:8443"
    )
}

/// CORS that explicitly accepts the Tauri custom-protocol origin.
///
/// The bundled React UI talks to Rust over IPC, so this mainly protects against
/// regressions if the webview ever calls the relay API directly.
fn cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            origin.to_str().map(is_allowed_origin).unwrap_or(false)
        }))
        .allow_methods(Any)
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
        ])
        .allow_private_network(true)
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    retry_after: Option<u64>,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        let message = language::message(code, message.into());
        Self {
            status,
            code,
            message,
            retry_after: None,
        }
    }
    fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", msg)
    }
    fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", msg)
    }
    fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", msg)
    }
    fn conflict(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", msg)
    }
    fn not_found(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", msg)
    }
    fn gone(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, "gone", msg)
    }
    fn internal(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", msg)
    }
    fn rate_limited(retry_after: u64) -> Self {
        let wait = human_retry(retry_after.max(1));
        let mut err = Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            if language::russian() {
                format!("Слишком много попыток. Повторите через {wait}")
            } else {
                format!("Too many attempts. Try again in {} s", retry_after.max(1))
            },
        );
        err.retry_after = Some(retry_after.max(1));
        err
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ApiErrorBody {
            code: self.code.to_string(),
            message: self.message,
        };
        let mut response = (self.status, Json(body)).into_response();
        if let Some(secs) = self.retry_after {
            if let Ok(value) = HeaderValue::from_str(&secs.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        response
    }
}

impl From<DbError> for ApiError {
    fn from(e: DbError) -> Self {
        match e {
            DbError::NotFound(m) => ApiError::not_found(m),
            // A blob that retention policy or a delete-for-everyone removed is
            // not “missing”: the client must tell the user it is really gone.
            DbError::Gone(m) => ApiError::new(StatusCode::GONE, "media_expired", m),
            other => ApiError::internal(other.to_string()),
        }
    }
}

/// Run filesystem/SQLite work on the blocking pool. Every relay blob operation
/// goes through here so a slow disk cannot stall the async runtime.
async fn blocking<T, F>(f: F) -> Result<T, ApiError>
where
    F: FnOnce() -> DbResult<T> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(ApiError::from(e)),
        Err(e) => Err(ApiError::internal(format!("blocking task: {e}"))),
    }
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| ApiError::unauthorized("missing bearer token"))
}

/// Resolve the caller and the session backing the request.
fn require_auth(state: &AppState, headers: &HeaderMap) -> Result<(UserDto, String), ApiError> {
    require_auth_device(state, headers).map(|(user, session_id, _)| (user, session_id))
}

/// Resolve the caller, its session and the device bound to that session.
fn require_auth_device(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(UserDto, String, String), ApiError> {
    let token = bearer_token(headers)?;
    let (user_id, session_id, device_id) = state
        .db
        .session_identity(token)?
        .ok_or_else(|| ApiError::unauthorized("invalid or expired token"))?;
    let user = state
        .db
        .user_by_id(&user_id)?
        .ok_or_else(|| ApiError::unauthorized("invalid or expired token"))?;
    if state.db.is_admin_banned(&user_id)? {
        return Err(ApiError::forbidden("account_banned"));
    }
    let device_id = if device_id.trim().is_empty() {
        legacy_device_id(&user.id)
    } else {
        device_id
    };
    Ok((user, session_id, device_id))
}

/// Synthetic ack identity for sessions created before multi-device support.
fn legacy_device_id(user_id: &str) -> String {
    format!("legacy:{user_id}")
}

pub(crate) fn require_user(state: &AppState, headers: &HeaderMap) -> Result<UserDto, ApiError> {
    require_auth(state, headers).map(|(user, _)| user)
}

pub(crate) fn require_server_admin(user: &UserDto) -> Result<(), ApiError> {
    if user.is_server_admin {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "требуются права администратора сервера",
        ))
    }
}

fn valid_username(raw: &str) -> Option<String> {
    let name = raw.trim();
    if !(2..=32).contains(&name.chars().count()) {
        return None;
    }
    let ok = name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
    ok.then(|| name.to_string())
}

// ---------------------------------------------------------------------------
// Chat snapshots / membership fan-out
// ---------------------------------------------------------------------------

/// Fill the direct-chat presence fields from the live hub + users table.
fn decorate_chat(state: &AppState, chat: &mut ChatDto) {
    if chat.kind == ChatKind::Direct {
        if let Some(peer_id) = chat.peer_id.clone() {
            let status = state.hub.presence(&peer_id);
            chat.peer_online = status.is_online();
            chat.peer_presence_status = Some(status);
            if let Ok(Some(seen)) = state.db.last_seen_at(&peer_id) {
                chat.peer_last_seen_at = Some(seen);
            }
        }
    }
    // A federated group owned by this very node has no `federation_peers` row
    // to read a name from, so fill it from the node config.
    if chat.owner_node_id.as_deref() == Some(state.node.node_id().as_str())
        && chat.owner_node_name.is_none()
    {
        chat.owner_node_name = Some(state.config.node_name.clone());
    }
}

/// Personal snapshot of one chat (direct chats are titled after the peer).
pub(crate) fn chat_snapshot_for(state: &AppState, chat_id: &str, user_id: &str) -> Option<ChatDto> {
    let mut chat = state
        .db
        .chats_for_user(user_id)
        .ok()?
        .into_iter()
        .find(|c| c.id == chat_id)?;
    decorate_chat(state, &mut chat);
    Some(chat)
}

/// Push the new title/role snapshot and member-key list to every current member.
fn broadcast_chat_state(state: &AppState, chat_id: &str) {
    let members = state.db.chat_member_ids(chat_id).unwrap_or_default();
    let keys = state.db.chat_member_keys(chat_id).unwrap_or_default();
    for member in &members {
        if let Some(chat) = chat_snapshot_for(state, chat_id, member) {
            state.hub.send(member, &ServerEvent::ChatUpdated { chat });
        }
        state.hub.send(
            member,
            &ServerEvent::ChatMembersUpdated {
                chat_id: chat_id.to_string(),
                members: keys.clone(),
            },
        );
    }
}

/// Deliver one server-generated system line to every current member.
fn broadcast_system(state: &AppState, chat_id: &str, message: &MessageDto) {
    for member in state.db.chat_member_ids(chat_id).unwrap_or_default() {
        state.hub.send(
            &member,
            &ServerEvent::NewMessage {
                message: message.clone(),
                chat: None,
            },
        );
    }
    // The owner is the only node allowed to invent system lines in a federated
    // group; member nodes relay nothing of their own.
    fanout_group_system(state, chat_id, message);
}

/// `true` when this node merely mirrors a group whose owner lives elsewhere.
fn is_foreign_group(state: &AppState, chat_id: &str) -> bool {
    matches!(state.db.chat_owner_node(chat_id), Ok(Some(owner)) if owner != state.node.node_id())
}

/// Deliver a chat tombstone to one user (kicked / left).
fn send_chat_removed(state: &AppState, chat_id: &str, user_id: &str) {
    state.hub.send(
        user_id,
        &ServerEvent::ChatRemoved {
            chat_id: chat_id.to_string(),
        },
    );
}

/// Tell every direct-chat peer that `user_id` changed the aggregated presence.
/// `offline` also stamps `last_seen_at`; `online` deliberately does not (the
/// connect path does it right before calling this). The `online` boolean stays
/// `true` for `away` so 0.6.0 clients still draw a dot.
fn broadcast_presence(state: &AppState, user_id: &str, status: PresenceStatus) {
    let seen = now_ms();
    if status == PresenceStatus::Offline {
        let _ = state.db.set_last_seen(user_id, seen);
    }
    let peers = state
        .db
        .direct_chat_peers_for_user(user_id)
        .unwrap_or_default();
    for peer in peers {
        state.hub.send(
            &peer,
            &ServerEvent::PresenceUpdated {
                user_id: user_id.to_string(),
                online: status.is_online(),
                presence_status: Some(status),
                last_seen_at: seen,
            },
        );
    }
}

/// Real activity (a message, an upload, a typing frame) proves the account is
/// alive even between connect/disconnect events. Peers already showing
/// “online” need no refresh, but when the hub has no socket for this user the
/// fresh `last_seen_at` keeps “был(а) в сети … назад” honest.
fn touch_presence(state: &AppState, user_id: &str) {
    let seen = now_ms();
    let _ = state.db.set_last_seen(user_id, seen);
    if state.hub.presence(user_id).is_online() {
        return;
    }
    let peers = state
        .db
        .direct_chat_peers_for_user(user_id)
        .unwrap_or_default();
    for peer in peers {
        state.hub.send(
            &peer,
            &ServerEvent::PresenceUpdated {
                user_id: user_id.to_string(),
                online: false,
                presence_status: Some(PresenceStatus::Offline),
                last_seen_at: seen,
            },
        );
    }
}

/// A fresh socket must not wait for an unrelated event to learn that a peer is
/// online: replay the current presence of every direct-chat peer right after
/// `Ready`. Without this a reconnected client (cold tray wake, mobile resume)
/// keeps showing a stale “был(а) в сети … назад” until someone types.
async fn send_presence_snapshot(state: &AppState, socket: &mut SessionSocket, user_id: &str) {
    let peers = state
        .db
        .direct_chat_peers_for_user(user_id)
        .unwrap_or_default();
    for peer in peers {
        if socket.failed {
            break;
        }
        let status = state.hub.presence(&peer);
        let last_seen_at = state.db.last_seen_at(&peer).ok().flatten().unwrap_or(0);
        let _ = send_event(
            socket,
            &ServerEvent::PresenceUpdated {
                user_id: peer,
                online: status.is_online(),
                presence_status: Some(status),
                last_seen_at,
            },
        )
        .await;
    }
}

/// Membership guard for read paths. A pending invitee learns that the chat
/// exists (403 “accept the invite first”) instead of a misleading 404, while a
/// total stranger still gets 404 so chat ids cannot be probed.
fn ensure_chat_member(state: &AppState, chat_id: &str, user_id: &str) -> Result<(), ApiError> {
    if state.db.is_member(chat_id, user_id)? {
        return Ok(());
    }
    if state.db.has_pending_group_invite(chat_id, user_id)? {
        return Err(ApiError::forbidden("сначала примите приглашение в группу"));
    }
    Err(ApiError::not_found("chat not found"))
}

fn ensure_call_group(state: &AppState, chat_id: &str) -> Result<(), ApiError> {
    if state.db.chat_kind(chat_id)? != Some(ChatKind::Group)
        || !matches!(
            state.db.chat_channel_flags(chat_id)?,
            Some((false, _, false))
        )
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "group_call_unavailable",
            "групповые звонки доступны только в группах, кроме каналов",
        ));
    }
    Ok(())
}

/// Resolve the SFU handle for a group-call WS frame.
///
/// Enforces membership and the group kind *before* anything reaches the worker,
/// so a direct chat or a stranger can never open a media m-line. Errors are the
/// `(code, message)` pair sent back as `ServerEvent::Error`.
fn group_call_handle(
    state: &AppState,
    chat_id: &str,
    user_id: &str,
) -> Result<SfuHandle, (String, String)> {
    if !state.db.is_member(chat_id, user_id).unwrap_or(false) {
        return Err((
            "group_call_forbidden".into(),
            "нет доступа к этой группе".into(),
        ));
    }
    ensure_call_group(state, chat_id).map_err(|e| (e.code.to_string(), e.message))?;
    match state.media.as_ref().and_then(|media| media.sfu()) {
        Some(sfu) => Ok(sfu.clone()),
        None => Err((
            "group_calls_disabled".into(),
            "групповые звонки отключены на сервере".into(),
        )),
    }
}

/// Admin-only guard for group mutations.
fn require_group_admin(
    state: &AppState,
    chat_id: &str,
    me: &UserDto,
) -> Result<ChatKind, ApiError> {
    let kind = state
        .db
        .chat_kind(chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    if kind != ChatKind::Group {
        return Err(ApiError::bad_request("действие доступно только в группе"));
    }
    if !state
        .db
        .chat_member_role(chat_id, &me.id)?
        .map(|r| r.is_admin())
        .unwrap_or(false)
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "только администратор группы может это сделать",
        ));
    }
    Ok(kind)
}

/// What a send is targeting inside a chat. Channels split the feed (top-level
/// posts by admins) from threads (comments by any member).
#[derive(Debug, Clone)]
enum SendTarget {
    /// Ordinary message in a regular chat/direct chat.
    Normal,
    /// Top-level feed post in a channel (admins only).
    Post,
    /// Comment under one feed post.
    Comment { root_id: String },
}

/// Enforce the channel permission matrix for text and media alike.
///
/// * every non-official chat requires E2E, including Saved, posts and comments;
/// * community news is read-only regardless of encryption;
/// * non-channel: a `thread_root_id` is rejected (old clients never send one);
/// * channel post: only the owner/admin may publish;
/// * channel comment: comments must be enabled, the root must be a live
///   top-level post of the same chat, and any member may comment;
/// * official channel: messages are public, so an E2E envelope is refused.
fn resolve_send_target(
    state: &AppState,
    chat_id: &str,
    me: &UserDto,
    thread_root_id: Option<&str>,
    encrypted: bool,
) -> Result<SendTarget, ApiError> {
    let Some((is_channel, comments_enabled, is_official)) = state.db.chat_channel_flags(chat_id)?
    else {
        return Err(ApiError::not_found("chat not found"));
    };
    if chat_id == crate::community::CHAT {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Новости Связи доступны только для чтения",
        ));
    }
    crate::db::check_message_encryption(is_official, encrypted).map_err(ApiError::bad_request)?;
    if !is_channel {
        if thread_root_id.is_some() {
            return Err(ApiError::bad_request(
                "комментарии доступны только в каналах",
            ));
        }
        return Ok(SendTarget::Normal);
    }
    let is_admin = state
        .db
        .chat_member_role(chat_id, &me.id)?
        .map(|role| role.is_admin())
        .unwrap_or(false);
    match thread_root_id {
        None => {
            if !is_admin {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "публиковать в канале может только владелец или администратор",
                ));
            }
            Ok(SendTarget::Post)
        }
        Some(root_id) => {
            if !comments_enabled {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "forbidden",
                    "комментарии в этом канале отключены",
                ));
            }
            match state.db.message_thread(chat_id, root_id)? {
                Some((None, false)) => Ok(SendTarget::Comment {
                    root_id: root_id.to_string(),
                }),
                Some((_, true)) | None => {
                    Err(ApiError::bad_request("пост для комментария не найден"))
                }
                Some((Some(_), _)) => Err(ApiError::bad_request(
                    "комментировать можно только пост канала",
                )),
            }
        }
    }
}

/// Push the fresh comment count of one post to every member after a comment was
/// created or deleted. The feed post itself is not re-sent: clients patch the
/// counter and the open thread refreshes from the comments endpoint.
fn broadcast_thread_update(state: &AppState, chat_id: &str, root_message_id: &str, count: i64) {
    for member in state.db.chat_member_ids(chat_id).unwrap_or_default() {
        state.hub.send(
            &member,
            &ServerEvent::ThreadUpdated {
                chat_id: chat_id.to_string(),
                root_message_id: root_message_id.to_string(),
                comments_count: count,
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn direct_loopback(peer: SocketAddr, headers: &HeaderMap) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};
    // Bridge requests carry a synthetic ConnectInfo with port zero.
    peer.port() != 0
        && (peer.ip() == Ipv4Addr::LOCALHOST || peer.ip() == Ipv6Addr::LOCALHOST)
        && !headers.keys().any(|name| {
            let name = name.as_str();
            name.starts_with("x-forwarded")
                || matches!(name, "forwarded" | "via" | "x-real-ip" | "cf-connecting-ip")
        })
}

async fn active_calls(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, StatusCode> {
    if !direct_loopback(peer, &headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    let rooms = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .map_or(0, |sfu| sfu.active_room_count());
    Ok(Json(serde_json::json!({
        "active_calls": state.calls.active_count() + rooms + state.federated_calls.active_room_count()
    })))
}

#[test]
fn active_calls_loopback_only() {
    let mut headers = HeaderMap::new();
    let local = "127.0.0.1:1234".parse().unwrap();
    assert!(direct_loopback(local, &headers));
    assert!(!direct_loopback("127.0.0.1:0".parse().unwrap(), &headers));
    assert!(direct_loopback("[::1]:1".parse().unwrap(), &headers));
    assert!(!direct_loopback("127.0.0.2:1".parse().unwrap(), &headers));
    assert!(!direct_loopback("192.0.2.1:1".parse().unwrap(), &headers));
    for name in ["x-forwarded-for", "forwarded", "x-real-ip", "via"] {
        headers.clear();
        headers.insert(name, HeaderValue::from_static("127.0.0.1"));
        assert!(!direct_loopback(local, &headers));
    }
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let gc = state.config.clone();
    Json(serde_json::json!({
        "ok": true,
        "protocol": messeger_shared::PROTOCOL_VERSION,
        "min_protocol_version": messeger_shared::MIN_PROTOCOL_VERSION,
        "ws_auth": messeger_shared::WS_AUTH_FIRST_FRAME,
        "min_client_version": messeger_shared::MIN_WS_CLIENT_VERSION,
        "version": SERVER_VERSION,
        "ttl_secs": gc.ttl_secs,
        "relay_dir": state.relay.tmp_dir().to_string_lossy(),
    }))
}

/// Public adaptive QUIC configuration. Old clients ignore the extra route;
/// when the listener is off it is just `{"enabled": false}`.
async fn transport_info(State(state): State<Arc<AppState>>) -> Json<TransportInfo> {
    Json(
        state
            .dpi
            .as_ref()
            .map(|dpi| dpi.info())
            .unwrap_or_else(TransportInfo::disabled),
    )
}

fn turn_is_configured(state: &AppState) -> bool {
    let file_secret = state
        .media
        .as_ref()
        .is_some_and(|media| media.external_turn_secret.is_some());
    let external = !state.config.turn_urls.is_empty()
        && (file_secret
            || state.config.turn_secret.is_some()
            || (state.config.turn_username.is_some() && state.config.turn_password.is_some()));
    external
        || state
            .media
            .as_ref()
            .map(|media| media.turn_enabled())
            .unwrap_or(false)
}

async fn server_info(State(state): State<Arc<AppState>>) -> Json<ServerInfoResponse> {
    let bootstrap_open =
        state.config.test_open_bootstrap && state.db.count_users().unwrap_or(0) == 0;
    Json(ServerInfoResponse {
        invite_required: crate::policies::load(&state.db, &state.config)
            .map(|p| p.registration_mode == "invite_only")
            .unwrap_or(true)
            && !bootstrap_open,
        bootstrap_open,
        turn_configured: turn_is_configured(&state),
        version: SERVER_VERSION.to_string(),
        protocol_version: messeger_shared::PROTOCOL_VERSION,
        min_protocol_version: messeger_shared::MIN_PROTOCOL_VERSION,
        ws_auth: Some(messeger_shared::WS_AUTH_FIRST_FRAME.into()),
        min_client_version: Some(messeger_shared::MIN_WS_CLIENT_VERSION.into()),
    })
}

/// Build the signed node identity answer (also used by the tests).
fn build_node_info(
    state: &AppState,
    policies: &crate::policies::Policies,
) -> Result<NodeInfoResponse, ApiError> {
    let mut info = NodeInfoResponse {
        node_id: state.node.node_id(),
        public_key: state.node.public_key_b64(),
        fingerprint: state.node.fingerprint(),
        node_name: state.config.node_name.clone(),
        version: SERVER_VERSION.to_string(),
        registration_mode: policies.registration_mode.clone(),
        federation_mode: match policies.federation_policy.as_str() {
            "disabled" => "off",
            "allowlist" => "allowlist",
            _ => "open",
        }
        .into(),
        capabilities: NodeCapabilities {
            sfu: state.media.as_ref().and_then(|media| media.sfu()).is_some(),
            turn: turn_is_configured(state),
            quic: state.dpi.is_some(),
            announcements: state.config.official_channel,
        },
        setup_required: !state.db.has_server_admin()?,
        timestamp: now_ms(),
        signature: String::new(),
    };
    // The signature covers every field above, including the public key and the
    // timestamp, so a client can pin the node on first contact and detect a
    // spoofed answer later.
    state.node.sign_info(&mut info);
    Ok(info)
}

/// `GET /api/node/info` — public node identity, capabilities and setup state.
async fn node_info(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let policy = crate::policies::load(&state.db, &state.config)?;
    let info = build_node_info(&state, &policy)?;
    let mut response = serde_json::json!(info);
    let public = serde_json::json!({
        "registration_mode": policy.registration_mode,
        "guest_calls_enabled": policy.guest_calls_enabled,
        "official_news_enabled": policy.official_news_enabled,
        "developer_feedback_enabled": policy.developer_feedback_enabled,
        "max_upload_mb": policy.max_upload_mb,
        "federation_policy": policy.federation_policy,
    });
    let branding = serde_json::json!(crate::policies::branding(&state.db)?);
    let legal = serde_json::json!(crate::policies::legal(&state.db)?.summary());
    // Keep the v1 signature verifiable by existing nodes. Bind the two flat
    // objects to this exact signed answer with a second, domain-separated proof.
    let sorted = |value: &serde_json::Value| -> Result<String, ApiError> {
        let fields = value
            .as_object()
            .ok_or_else(|| ApiError::internal("node profile"))?;
        serde_json::to_string(&fields.iter().collect::<std::collections::BTreeMap<_, _>>())
            .map_err(|_| ApiError::internal("node profile"))
    };
    let payload = format!(
        "svyaz-node-profile-v1\n{}\n{}\n{}\n{}",
        info.signature,
        sorted(&public)?,
        sorted(&branding)?,
        sorted(&legal)?
    );
    response["profile_signature"] = state.node.sign(&payload).into();
    response["policies"] = public;
    let supporters = if policy.official_news_enabled {
        state
            .db
            .node_setting("community_supporters")?
            .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    response["supporters"] = serde_json::json!(supporters);
    response["branding"] = branding;
    response["legal"] = legal;
    Ok(Json(response))
}

/// `GET /api/node/legal` — public Terms of Use and Privacy Policy. Shown before
/// login/registration and on the guest call page; no session is required.
async fn node_legal(
    State(state): State<Arc<AppState>>,
) -> Result<Json<messeger_shared::LegalDocuments>, ApiError> {
    Ok(Json(crate::policies::legal(&state.db)?.documents()))
}

/// `GET /api/node/local-network` — LAN/UPnP reachability for the desktop
/// sidecar, readable only from the same machine (loopback TCP peer).
///
/// The admin endpoint needs a session, but the sidecar control panel shows the
/// LAN address and QR code *before* the first administrator exists. Answering
/// only loopback peers keeps the topology off the LAN; everybody else gets the
/// same 404 as an unknown route.
async fn node_local_network(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Json<crate::network::NetworkStatus>, ApiError> {
    if !peer.ip().is_loopback() {
        return Err(ApiError::not_found("not found"));
    }
    state.network.refresh_lan(state.config.port);
    let mut status = state.network.snapshot();
    status.node_id = state.node.node_id();
    Ok(Json(status))
}

// ---------------------------------------------------------------------------
// Federation (stage 2A): S2S endpoints and admin controls
// ---------------------------------------------------------------------------

/// Map an internal federation error to a stable HTTP code. The receiver side
/// answers with explicit codes (`federation_disabled`, `federation_replay`, …)
/// so the sending node can tell a policy refusal from a network hiccup and
/// either give up or retry appropriately.
fn federation_api_error(error: federation::FederationError) -> ApiError {
    use federation::FederationError as F;
    let (status, code): (StatusCode, &'static str) = match &error {
        F::Disabled => (StatusCode::FORBIDDEN, "federation_disabled"),
        F::Blocked(_) => (StatusCode::FORBIDDEN, "federation_peer_blocked"),
        F::PolicyBlocked(_) => (StatusCode::FORBIDDEN, "federation_blocked"),
        F::NotAllowed(_) => (StatusCode::FORBIDDEN, "federation_not_allowed"),
        F::UnknownPeer(_) => (StatusCode::FORBIDDEN, "federation_unknown_peer"),
        F::PeerNotFound(_) => (StatusCode::NOT_FOUND, "federation_peer_not_found"),
        F::BadSignature | F::NodeIdMismatch | F::KeyChanged { .. } => {
            (StatusCode::FORBIDDEN, "federation_bad_signature")
        }
        F::IdentityMismatch | F::IdentityUnconfirmed => {
            (StatusCode::FORBIDDEN, "identity_mismatch")
        }
        F::IdentityNotPinned => (StatusCode::CONFLICT, "identity_not_pinned"),
        F::MigrationReplayed => (StatusCode::CONFLICT, "migration_replayed"),
        F::SpoofedSender(_) => (StatusCode::FORBIDDEN, "federation_spoofed_sender"),
        F::SpoofedOwner(_) => (StatusCode::FORBIDDEN, "federation_spoofed_owner"),
        F::GroupOwnerRequired => (StatusCode::FORBIDDEN, "group_owner_required"),
        F::NotGroupMember(_) => (StatusCode::FORBIDDEN, "group_member_required"),
        F::PowRequired => (StatusCode::FORBIDDEN, "pow_required"),
        F::PowInvalid(_) => (StatusCode::FORBIDDEN, "pow_invalid"),
        F::RecipientPrivate => (StatusCode::FORBIDDEN, "recipient_private"),
        F::RequestPending => (StatusCode::FORBIDDEN, "request_pending"),
        F::UserNotFound(_) => (StatusCode::NOT_FOUND, "federation_user_not_found"),
        F::BadHeader(_) => (StatusCode::BAD_REQUEST, "federation_bad_request"),
        F::StaleTimestamp(_) => (StatusCode::FORBIDDEN, "federation_stale_request"),
        F::Replayed => (StatusCode::FORBIDDEN, "federation_replay"),
        F::UnsupportedEvent(_) => (StatusCode::BAD_REQUEST, "federation_unsupported_event"),
        F::InvalidUrl(_) => (StatusCode::BAD_REQUEST, "federation_invalid_url"),
        F::PrivateAddress(_) => (StatusCode::BAD_REQUEST, "federation_private_address"),
        F::Network(_) | F::BadStatus { .. } | F::TemporaryStatus { .. } => {
            (StatusCode::BAD_GATEWAY, "federation_unreachable")
        }
        F::RemoteUnreachable(_) => (StatusCode::BAD_GATEWAY, "remote_node_unreachable"),
        F::RemoteRejected { .. } => (StatusCode::BAD_GATEWAY, "remote_node_rejected"),
        F::InvalidNodeInfo(_)
        | F::ClockSkew
        | F::FederationOff(_)
        | F::InvalidFederationMode(_) => (StatusCode::BAD_GATEWAY, "federation_invalid_node_info"),
        F::Internal(_) | F::Db(_) => (StatusCode::INTERNAL_SERVER_ERROR, "federation_internal"),
    };
    ApiError::new(status, code, error.to_string())
}

/// Client-facing resolve errors carry actionable codes the UI can translate:
/// federation is off, the peer is not in the allowlist, the user does not
/// exist, or the node key changed and needs an explicit decision.
fn federation_resolve_error(error: federation::FederationError) -> ApiError {
    use federation::FederationError as F;
    match &error {
        F::Disabled => ApiError::new(
            StatusCode::FORBIDDEN,
            "federation_disabled",
            error.to_string(),
        ),
        F::Blocked(_) => ApiError::new(
            StatusCode::FORBIDDEN,
            "federation_peer_blocked",
            error.to_string(),
        ),
        F::NotAllowed(_) => ApiError::new(
            StatusCode::FORBIDDEN,
            "federation_not_allowed",
            error.to_string(),
        ),
        F::KeyChanged { .. } => ApiError::new(
            StatusCode::CONFLICT,
            "federation_key_changed",
            error.to_string(),
        ),
        F::IdentityMismatch | F::IdentityUnconfirmed => ApiError::new(
            StatusCode::FORBIDDEN,
            "identity_mismatch",
            error.to_string(),
        ),
        F::IdentityNotPinned => ApiError::new(
            StatusCode::CONFLICT,
            "identity_not_pinned",
            error.to_string(),
        ),
        F::MigrationReplayed => ApiError::new(
            StatusCode::CONFLICT,
            "migration_replayed",
            error.to_string(),
        ),
        F::UserNotFound(_) => ApiError::new(
            StatusCode::NOT_FOUND,
            "federation_user_not_found",
            "пользователь с таким никнеймом не найден на узле".to_string(),
        ),
        F::PeerNotFound(_) => ApiError::not_found("узел не найден в списке пиров"),
        _ => federation_api_error(error),
    }
}

/// The exact `path?query` the sender signed. `OriginalUri` keeps the bytes the
/// client sent, which is what the canonical `svyaz-s2s-v1` payload covers.
fn signed_path_and_query(uri: &axum::http::Uri) -> String {
    uri.path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| uri.path().to_string())
}

/// `POST /api/federation/v1/ping` — liveness and identity of this node.
async fn federation_ping(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    federation::verify_s2s_request(&state, &headers, "POST", &path_and_query, &body)
        .await
        .map_err(federation_api_error)?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "node_id": state.node.node_id(),
        "fingerprint": state.node.fingerprint(),
        "timestamp": now_ms(),
    })))
}

/// `POST /api/federation/v1/events` — one signed, idempotent event envelope.
async fn federation_events(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    let sender = federation::verify_s2s_request(&state, &headers, "POST", &path_and_query, &body)
        .await
        .map_err(federation_api_error)?;
    let envelope: FederationEventEnvelope = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("некорректный конверт: {e}")))?;
    if matches!(
        envelope.event_type.as_str(),
        federation::EVENT_DM_MESSAGE | federation::EVENT_GROUP_FANOUT
    ) {
        if envelope.event_id.trim().is_empty() {
            return Err(federation_api_error(
                federation::FederationError::BadHeader("event_id"),
            ));
        }
        if state
            .db
            .federation_event_seen(&sender.node_id, &envelope.event_id)?
        {
            return Ok(Json(serde_json::json!({"ok": true, "status": "duplicate"})));
        }
    }
    match envelope.event_type.as_str() {
        kind if kind.starts_with("e2ee.") => {
            e2ee::incoming(&state, &sender.node_id, &envelope).await
        }
        "federation.ping" | "federation.echo" => {
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_DM_MESSAGE => {
            let payload: DmMessagePayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("dm.message: {e}")))?;
            // Anti-spoof: the payload may not claim another origin than the one
            // the Ed25519 signature just proved.
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            // A real account name is plain: a canonical `name@node` here would
            // forge a shadow identity of a third node.
            if valid_username(&payload.sender_username).is_none() {
                return Err(ApiError::bad_request("некорректный никнейм отправителя"));
            }
            let recipient = state
                .db
                .find_user_by_username(&payload.recipient_username)?
                .ok_or_else(|| {
                    federation_api_error(federation::FederationError::UserNotFound(
                        payload.recipient_username.clone(),
                    ))
                })?;
            // `dm.message` is addressed to a local account, never to another
            // node's shadow user this node happens to cache.
            if state.db.remote_node_id_for_user(&recipient.id)?.is_some() {
                return Err(federation_api_error(
                    federation::FederationError::UserNotFound(payload.recipient_username.clone()),
                ));
            }
            let expected_chat = federation::federated_chat_id(
                &format!("{}@{}", payload.sender_username, sender.node_id),
                &format!("{}@{}", recipient.username, state.node.node_id()),
            );
            if payload.chat_id != expected_chat {
                return Err(ApiError::bad_request(
                    "chat_id не совпадает с каноническим id переписки".to_string(),
                ));
            }
            // Privacy, proof of work and the one-message rule are checked
            // *before* the event enters the inbox: a rejected request must give
            // the sender a real 403 code, not an accepted-but-dropped event.
            validate_federated_envelope(&envelope, &payload.e2e)?;
            validate_incoming_dm(&state, &sender, &payload, &recipient)?;
            let inserted = handle_incoming_dm(&state, &sender, &envelope, &payload, &recipient)?;
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_DM_RECEIPT => {
            let payload: DmReceiptPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("dm.receipt: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_incoming_receipt(&state, &sender.node_id, &payload) {
                    tracing::warn!(
                        "[federation] dm.receipt dropped: {} ({})",
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_DM_REQUEST_DECISION => {
            let payload: DmRequestDecisionPayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("dm.request_decision: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_incoming_decision(&state, &sender.node_id, &payload) {
                    tracing::warn!(
                        "[federation] dm.request_decision dropped: {} ({})",
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_INVITE | federation::EVENT_GROUP_STATE_SYNC => {
            let payload: GroupStatePayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group.state: {e}")))?;
            if payload.owner_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedOwner(payload.owner_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                let hint = envelope.event_type == federation::EVENT_GROUP_INVITE;
                if let Err(e) = handle_group_state_event(&state, &payload, hint) {
                    tracing::warn!(
                        "[federation] group state {} dropped: {} ({})",
                        payload.chat_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_MEMBER_UPDATED => {
            let payload: GroupMemberUpdatedPayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("group.member_updated: {e}")))?;
            let from_owner = payload.state.owner_node_id == sender.node_id;
            // A non-owner may only send a membership *request*, and only to the
            // node that actually owns the group.
            if !from_owner && payload.state.owner_node_id != state.node.node_id() {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedOwner(payload.state.owner_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                let result = if from_owner {
                    handle_group_state_event(&state, &payload.state, false)
                } else {
                    handle_group_member_request(&state, &sender, &payload)
                };
                if let Err(e) = result {
                    tracing::warn!(
                        "[federation] group.member_updated {} dropped: {} ({})",
                        payload.state.chat_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_KEY_DISTRIBUTION => {
            let payload: GroupStatePayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group.key_distribution: {e}")))?;
            if payload.owner_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedOwner(payload.owner_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_group_state_event(&state, &payload, false) {
                    tracing::warn!(
                        "[federation] group.key_distribution {} dropped: {} ({})",
                        payload.chat_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_SUBMIT => {
            let payload: GroupSubmitPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group.submit: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            // Membership and ownership are checked *before* the inbox so a
            // forged or stale submit gets a real 403 instead of a silent drop,
            // and so the owner's canonical `seq` is assigned exactly once.
            validate_federated_envelope(&envelope, &payload.e2e)?;
            handle_group_submit(&state, &sender, &payload)?;
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_FANOUT => {
            let payload: GroupFanoutPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group.fanout: {e}")))?;
            if payload.owner_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedOwner(payload.owner_node_id),
                ));
            }
            let inserted = handle_group_fanout(&state, &sender, &envelope, &payload)?;
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_LEAVE => {
            let payload: GroupLeavePayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group.leave: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_group_leave(&state, &sender, &payload) {
                    tracing::warn!(
                        "[federation] group.leave {} dropped: {} ({})",
                        payload.chat_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_GROUP_EDIT
        | federation::EVENT_GROUP_DELETE
        | federation::EVENT_GROUP_REACTION
        | federation::EVENT_GROUP_READ_RECEIPT => {
            let payload: GroupActionPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group action: {e}")))?;
            verify_group_action_route(&state, &sender, &payload)?;
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_group_action(&state, &sender, &payload) {
                    tracing::warn!(
                        "[federation] group action {} dropped: {} ({})",
                        payload.action,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_IDENTITY_MIGRATED => {
            let payload: IdentityMigratedPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("identity.migrated: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            // Outbox retries reuse the same event_id; a replay with a fresh id
            // must still pass every certificate check below.
            if state
                .db
                .federation_event_seen(&sender.node_id, &envelope.event_id)?
            {
                return Ok(Json(serde_json::json!({
                    "ok": true,
                    "status": "duplicate",
                })));
            }
            let cert = &payload.cert;
            // Only the old home node or the new home node may announce a
            // migration; an unrelated peer cannot relay a certificate.
            if cert.old_node_id != sender.node_id && cert.new_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::IdentityMismatch,
                ));
            }
            if cert.old_node_id == cert.new_node_id {
                return Err(federation_api_error(
                    federation::FederationError::BadSignature,
                ));
            }
            federation::verify_migration_cert(cert).map_err(federation_api_error)?;
            let own_node = state.node.node_id();
            if cert.old_node_id == own_node {
                // The migrated account used to be local on this very node:
                // verify the local pin/sequence and rebind its local contacts.
                if sender.node_id != cert.new_node_id {
                    return Err(federation_api_error(
                        federation::FederationError::IdentityMismatch,
                    ));
                }
                let old_user = match state.db.find_user_by_username(&cert.old_username)? {
                    Some(user) if state.db.remote_node_id_for_user(&user.id)?.is_none() => user,
                    _ => {
                        return Err(federation_api_error(
                            federation::FederationError::IdentityNotPinned,
                        ));
                    }
                };
                let identity = state.db.user_identity(&old_user.id)?;
                let Some(pinned) = identity
                    .as_ref()
                    .and_then(|row| row.identity_pubkey.as_deref())
                    .filter(|value| !value.is_empty())
                else {
                    return Err(federation_api_error(
                        federation::FederationError::IdentityNotPinned,
                    ));
                };
                if pinned != cert.identity_pubkey {
                    return Err(federation_api_error(
                        federation::FederationError::IdentityMismatch,
                    ));
                }
                let current_seq = identity.as_ref().map(|row| row.migration_seq).unwrap_or(0);
                let target = cert.canonical_new_handle();
                let recorded_same = identity.as_ref().and_then(|row| row.migrated_to.as_deref())
                    == Some(target.as_str())
                    && cert.migration_seq as i64 == current_seq;
                if (cert.migration_seq as i64) < current_seq
                    || (cert.migration_seq as i64 == current_seq && !recorded_same)
                {
                    return Err(federation_api_error(
                        federation::FederationError::MigrationReplayed,
                    ));
                }
                let owner = confirm_migration_new_owner(&state, cert).await?;
                apply_local_contact_migration(&state, cert, &old_user, &owner)?;
                let cert_json = serde_json::to_string(cert)
                    .map_err(|e| ApiError::internal(format!("migration cert: {e}")))?;
                state.db.set_user_migrated_out(
                    &old_user.id,
                    &target,
                    cert.migration_seq as i64,
                    &cert_json,
                )?;
                let inserted =
                    federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                        .map_err(federation_api_error)?;
                return Ok(Json(serde_json::json!({
                    "ok": true,
                    "status": if inserted { "accepted" } else { "duplicate" },
                })));
            }
            let shadow = match state.db.remote_user_by_identity(&cert.identity_pubkey)? {
                Some(row) => Some(row),
                None => match state
                    .db
                    .remote_user_by_handle(&cert.old_node_id, &cert.old_username)?
                {
                    Some(row) => Some(row),
                    None => state
                        .db
                        .remote_user_by_handle(&cert.new_node_id, &cert.new_username)?,
                },
            };
            let Some(shadow) = shadow else {
                return Err(federation_api_error(
                    federation::FederationError::IdentityNotPinned,
                ));
            };
            let Some(pinned) = shadow
                .identity_pubkey
                .as_deref()
                .filter(|value| !value.is_empty())
            else {
                // No previously pinned identity: never auto-switch a contact,
                // the user must confirm the new address explicitly.
                return Err(federation_api_error(
                    federation::FederationError::IdentityNotPinned,
                ));
            };
            if pinned != cert.identity_pubkey {
                return Err(federation_api_error(
                    federation::FederationError::IdentityMismatch,
                ));
            }
            let matches_old =
                shadow.node_id == cert.old_node_id && shadow.username == cert.old_username;
            let matches_new =
                shadow.node_id == cert.new_node_id && shadow.username == cert.new_username;
            if !matches_old && !matches_new {
                return Err(federation_api_error(
                    federation::FederationError::IdentityMismatch,
                ));
            }
            if cert.migration_seq as i64 <= shadow.migration_seq {
                let same_target = shadow.node_id == cert.new_node_id
                    && shadow.username == cert.new_username
                    && cert.migration_seq as i64 == shadow.migration_seq
                    && accepted_migration_from_other_announcer(&state, &sender.node_id, cert);
                if same_target {
                    // The old and new home nodes both fan out the same signed
                    // certificate. A second copy from the other announcer is
                    // an idempotent duplicate, not a replay.
                    let inserted =
                        federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                            .map_err(federation_api_error)?;
                    return Ok(Json(serde_json::json!({
                        "ok": true,
                        "status": if inserted { "accepted" } else { "duplicate" },
                    })));
                }
                return Err(federation_api_error(
                    federation::FederationError::MigrationReplayed,
                ));
            }
            let owner = confirm_migration_new_owner(&state, cert).await?;
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) = handle_identity_migrated(&state, cert, &shadow, owner) {
                    tracing::warn!(
                        "[federation] identity.migrated {} dropped: {} ({})",
                        envelope.event_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        federation::EVENT_IDENTITY_CHAT_REBIND => {
            let payload: IdentityChatRebindPayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("identity.chat_rebind: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            let cert = &payload.cert;
            if cert.new_node_id != state.node.node_id() || cert.old_node_id == cert.new_node_id {
                return Err(federation_api_error(
                    federation::FederationError::IdentityMismatch,
                ));
            }
            federation::verify_migration_cert(cert).map_err(federation_api_error)?;
            if valid_username(&payload.contact_username).is_none() {
                return Err(ApiError::bad_request("некорректный никнейм контакта"));
            }
            let migrated = local_user_by_username(&state, &cert.new_username).map_err(|_| {
                federation_api_error(federation::FederationError::IdentityUnconfirmed)
            })?;
            let bound = state
                .db
                .user_identity(&migrated.id)?
                .and_then(|row| row.identity_pubkey);
            if bound.as_deref() != Some(cert.identity_pubkey.as_str()) {
                return Err(federation_api_error(
                    federation::FederationError::IdentityUnconfirmed,
                ));
            }
            let inserted = federation::accept_event(&state, &sender.node_id, &envelope, now_ms())
                .map_err(federation_api_error)?;
            if inserted {
                if let Err(e) =
                    handle_identity_chat_rebind(&state, &sender.node_id, &payload, &migrated)
                {
                    tracing::warn!(
                        "[federation] identity.chat_rebind {} dropped: {} ({})",
                        envelope.event_id,
                        e.message,
                        e.code
                    );
                }
            }
            Ok(Json(serde_json::json!({
                "ok": true,
                "status": if inserted { "accepted" } else { "duplicate" },
            })))
        }
        other => Err(federation_api_error(
            federation::FederationError::UnsupportedEvent(other.to_string()),
        )),
    }
}

// ---------------------------------------------------------------------------
// Stage 4A — portable identity, encrypted account export and node migration
// ---------------------------------------------------------------------------

/// Clock-skew window for a client-signed identity-bind proof.
const IDENTITY_BIND_WINDOW_MS: i64 = 10 * 60 * 1000;

fn identity_bind_invalid() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "identity_bind_invalid",
        "подпись ключа личности недействительна или устарела".to_string(),
    )
}

/// Verify a client-signed identity-bind proof before any account is created or
/// loaded, so garbage is rejected cheaply and with a clear 403.
fn precheck_identity_bind(
    state: &AppState,
    username: &str,
    public_key: Option<&str>,
    timestamp: Option<i64>,
    signature: Option<&str>,
) -> Result<(), ApiError> {
    let Some(pubkey) = public_key.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let timestamp = timestamp.ok_or_else(identity_bind_invalid)?;
    let signature = signature
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(identity_bind_invalid)?;
    if (now_ms() - timestamp).abs() > IDENTITY_BIND_WINDOW_MS {
        return Err(identity_bind_invalid());
    }
    if !federation::verify_identity_bind_signature(
        pubkey,
        username,
        &state.node.node_id(),
        timestamp,
        signature,
    ) {
        return Err(identity_bind_invalid());
    }
    Ok(())
}

/// Verify and apply an optional portable-identity binding sent with register,
/// login or 2FA. A missing block is fine (old clients); a forged one is a 403.
fn apply_identity_bind(
    state: &AppState,
    user: &UserDto,
    username: &str,
    public_key: Option<&str>,
    timestamp: Option<i64>,
    signature: Option<&str>,
) -> Result<(), ApiError> {
    let Some(pubkey) = public_key.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    precheck_identity_bind(state, username, Some(pubkey), timestamp, signature)?;
    state
        .db
        .bind_user_identity(&user.id, pubkey)
        .map_err(|e| match e {
            DbError::Invalid(ref code) if code == "identity_already_bound" => ApiError::new(
                StatusCode::CONFLICT,
                "identity_already_bound",
                "к аккаунту уже привязан другой ключ личности".to_string(),
            ),
            other => ApiError::from(other),
        })?;
    Ok(())
}

fn identity_status_for(state: &AppState, user_id: &str) -> Result<IdentityStatus, ApiError> {
    let row = state.db.user_identity(user_id)?;
    let Some(row) = row else {
        return Ok(IdentityStatus {
            identity_pubkey: None,
            migration_seq: 0,
            migrated_to: None,
            migration_cert: None,
        });
    };
    let migration_cert = row
        .migration_cert_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<MigrationCert>(raw).ok());
    Ok(IdentityStatus {
        identity_pubkey: row.identity_pubkey,
        migration_seq: row.migration_seq,
        migrated_to: row.migrated_to,
        migration_cert,
    })
}

/// `GET /api/account/identity/status` — the account's bound portable identity.
async fn account_identity_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<IdentityStatus>, ApiError> {
    let me = require_user(&state, &headers)?;
    Ok(Json(identity_status_for(&state, &me.id)?))
}

/// `POST /api/account/identity/bind` — bind a portable identity root key to the
/// authenticated account, proving possession with an Ed25519 signature.
async fn bind_account_identity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<BindIdentityRequest>,
) -> Result<Json<IdentityStatus>, ApiError> {
    let me = require_user(&state, &headers)?;
    apply_identity_bind(
        &state,
        &me,
        &me.username,
        Some(&req.identity_pubkey),
        Some(req.timestamp),
        Some(&req.signature),
    )?;
    Ok(Json(identity_status_for(&state, &me.id)?))
}

/// Map a `federation_identity_changed` DB error to the stable resolve code and
/// keep other database failures as internal errors.
fn map_remote_identity_error(error: DbError) -> ApiError {
    match error {
        DbError::Invalid(ref code) if code == "federation_identity_changed" => ApiError::new(
            StatusCode::CONFLICT,
            "federation_identity_changed",
            "ключ личности собеседника изменился — требуется подтверждение".to_string(),
        ),
        other => ApiError::from(other),
    }
}

/// Resolve a migration peer hint: an already pinned peer wins; otherwise an
/// advertised base URL may be discovered under the current federation policy.
async fn resolve_migration_peer(
    state: &Arc<AppState>,
    node_id: &str,
    base_url: &str,
) -> Option<FederationPeer> {
    if node_id == state.node.node_id() {
        return None;
    }
    if let Ok(Some(peer)) = state.db.federation_peer_by_node_id(node_id) {
        if peer.trust_state != federation::TRUST_BLOCKED {
            return Some(peer);
        }
        return None;
    }
    if base_url.trim().is_empty() {
        return None;
    }
    match resolve_peer(state, base_url).await {
        Ok(peer) if peer.node_id == node_id => Some(peer),
        _ => None,
    }
}

/// Peer nodes that must hear about a user's migration: every remote member of
/// a direct chat plus every foreign owner of a federated group.
fn migration_target_nodes(state: &AppState, user_id: &str) -> Result<Vec<String>, ApiError> {
    let own = state.node.node_id();
    let mut out: Vec<String> = Vec::new();
    for chat in state.db.chats_for_user(user_id)? {
        if let Some((_, node_id)) = state.db.chat_remote_member(&chat.id)? {
            if node_id != own && !out.contains(&node_id) {
                out.push(node_id);
            }
        }
        if let Some(owner) = state.db.chat_owner_node(&chat.id)? {
            if owner != own && !out.contains(&owner) {
                out.push(owner);
            }
        }
    }
    Ok(out)
}

/// Queue one `identity.migrated` event and try to deliver it immediately so the
/// migration wizard can report `confirmed` versus `queued` accurately.
async fn notify_identity_migrated(
    state: &Arc<AppState>,
    target_node_id: &str,
    cert: &MigrationCert,
) -> Result<MigrationNodeStatus, ApiError> {
    let peer = state.db.federation_peer_by_node_id(target_node_id)?;
    let node_name = peer
        .as_ref()
        .map(|peer| peer.node_name.clone())
        .unwrap_or_default();
    let payload = IdentityMigratedPayload {
        sender_node_id: state.node.node_id(),
        cert: cert.clone(),
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ApiError::internal(format!("identity.migrated: {e}")))?;
    let event_id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    state.db.enqueue_federation_event(
        &event_id,
        target_node_id,
        federation::EVENT_IDENTITY_MIGRATED,
        &payload_json,
        now,
        now,
    )?;
    let mut status = "queued".to_string();
    let mut message: Option<String> = None;
    if peer.is_some() {
        let row = crate::db::FederationOutboxRow {
            event_id: event_id.clone(),
            target_node_id: target_node_id.to_string(),
            event_type: federation::EVENT_IDENTITY_MIGRATED.to_string(),
            payload_json,
            status: "pending".to_string(),
            attempts: 0,
            next_retry_at: now,
            last_error: None,
            created_at: now,
            delivered_at: None,
        };
        match federation::deliver_outbox_event(state, &row).await {
            Ok(()) => {
                let at = now_ms();
                state
                    .db
                    .mark_federation_outbox_delivered(&event_id, target_node_id, at)?;
                let _ = state.db.touch_federation_peer(target_node_id, at, None);
                status = "confirmed".to_string();
            }
            Err(error) => {
                // 4xx (including 409 identity_not_pinned / migration_replayed)
                // is a real rejection: never report it as confirmed/delivered.
                let detail = error.to_string();
                let rejected = matches!(
                    &error,
                    federation::FederationError::BadStatus { status: code, .. }
                        if (400..500).contains(code)
                );
                let at = now_ms();
                if rejected {
                    let _ =
                        state
                            .db
                            .mark_federation_outbox_dead(&event_id, target_node_id, 1, &detail);
                    status = "rejected".to_string();
                } else {
                    let next_retry =
                        at + state.config.federation_outbox_retry_base_ms.max(100) as i64;
                    let _ = state.db.mark_federation_outbox_failed(
                        &event_id,
                        target_node_id,
                        1,
                        next_retry,
                        &detail,
                    );
                    status = "failed".to_string();
                }
                let _ = state
                    .db
                    .touch_federation_peer(target_node_id, at, Some(&detail));
                message = Some(detail);
            }
        }
    }
    Ok(MigrationNodeStatus {
        node_id: target_node_id.to_string(),
        node_name,
        status,
        message,
    })
}

/// `POST /api/account/migrate-out` — old node verifies the user's signed
/// certificate, records `migrated_to` and broadcasts the proof to contacts.
async fn account_migrate_out(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<MigrateOutRequest>,
) -> Result<Json<MigrateOutResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    let cert = &req.cert;
    if cert.old_username != me.username
        || cert.old_node_id != state.node.node_id()
        || cert.new_node_id == state.node.node_id()
    {
        return Err(ApiError::bad_request(
            "сертификат миграции не относится к этому аккаунту или узлу".to_string(),
        ));
    }
    federation::verify_migration_cert(cert).map_err(federation_api_error)?;
    let identity = state.db.user_identity(&me.id)?;
    let Some(bound) = identity
        .as_ref()
        .and_then(|row| row.identity_pubkey.as_deref())
        .filter(|value| !value.is_empty())
    else {
        return Err(federation_api_error(
            federation::FederationError::IdentityNotPinned,
        ));
    };
    if bound != cert.identity_pubkey {
        return Err(federation_api_error(
            federation::FederationError::IdentityMismatch,
        ));
    }
    let current_seq = identity.map(|row| row.migration_seq).unwrap_or(0);
    if cert.migration_seq as i64 <= current_seq {
        return Err(federation_api_error(
            federation::FederationError::MigrationReplayed,
        ));
    }
    let cert_json = serde_json::to_string(cert)
        .map_err(|e| ApiError::internal(format!("migration cert: {e}")))?;
    state.db.set_user_migrated_out(
        &me.id,
        &cert.canonical_new_handle(),
        cert.migration_seq as i64,
        &cert_json,
    )?;
    let target_ids = migration_target_nodes(&state, &me.id)?;
    // Local contacts live on this very node and are not in the peer list.
    // Confirm the new home account first; if it is not created yet (the PWA
    // wizard runs this step before setup on the new node), the S2S
    // identity.migrated from the new node will apply the rebind later.
    if let Ok(owner) = confirm_migration_new_owner(&state, cert).await {
        if let Err(error) = apply_local_contact_migration(&state, cert, &me, &owner) {
            tracing::warn!(
                "[migration] local contact rebind for {} failed: {} ({})",
                &me.username,
                error.message,
                error.code
            );
        }
    }
    let mut notified_nodes = Vec::new();
    for target in target_ids {
        match state.db.federation_peer_by_node_id(&target)? {
            Some(peer) if peer.trust_state != federation::TRUST_BLOCKED => {
                let status = notify_identity_migrated(&state, &target, cert).await?;
                notified_nodes.push(status);
            }
            _ => {}
        }
    }
    Ok(Json(MigrateOutResponse {
        migrated_to: cert.canonical_new_handle(),
        migration_seq: cert.migration_seq as i64,
        notified_nodes,
    }))
}

/// `POST /api/account/migration/probe-node` — server-side fetch of another
/// node's `/api/node/info` for the migration wizard. The proxy only applies the
/// federation URL/SSRF rules and returns the raw JSON; signature and `node_id`
/// verification stays on the client (`nodeSetup.ts`).
async fn account_probe_migration_node(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ProbeMigrationNodeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _me = require_user(&state, &headers)?;
    let base = federation::normalize_base_url(&req.url).map_err(federation_api_error)?;
    let url = reqwest::Url::parse(&format!("{base}/api/node/info"))
        .map_err(|error| ApiError::bad_request(format!("Некорректный адрес узла: {error}")))?;
    federation::ensure_public_address(&url, state.config.federation_allow_private_net)
        .await
        .map_err(federation_api_error)?;
    let client = federation::http_client().map_err(|_| ApiError::internal("HTTP-клиент"))?;
    let response = client.get(url).send().await.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "migration_probe_failed",
            "Не удалось связаться с узлом",
        )
    })?;
    if !response.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "migration_probe_failed",
            format!("Узел ответил ошибкой {}", response.status().as_u16()),
        ));
    }
    let bytes = response.bytes().await.map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "migration_probe_failed",
            "Не удалось прочитать ответ узла",
        )
    })?;
    if bytes.len() > 256 * 1024 {
        return Err(ApiError::bad_request("Ответ узла слишком большой"));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "migration_probe_failed",
            "Узел вернул некорректный JSON",
        )
    })?;
    if !value.is_object() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "migration_probe_failed",
            "Узел вернул некорректный ответ",
        ));
    }
    Ok(Json(value))
}

/// `POST /api/account/migrate-in` — new node verifies the certificate against
/// the account's already bound identity key, stores it and broadcasts directly
/// to the hinted peers. The old node does not need to be online.
async fn account_migrate_in(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<MigrateInRequest>,
) -> Result<Json<MigrateInResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    let cert = &req.cert;
    if cert.new_username != me.username || cert.new_node_id != state.node.node_id() {
        return Err(ApiError::bad_request(
            "сертификат миграции не относится к этому аккаунту или узлу".to_string(),
        ));
    }
    federation::verify_migration_cert(cert).map_err(federation_api_error)?;
    let identity = state.db.user_identity(&me.id)?;
    let Some(bound) = identity
        .as_ref()
        .and_then(|row| row.identity_pubkey.as_deref())
        .filter(|value| !value.is_empty())
    else {
        return Err(federation_api_error(
            federation::FederationError::IdentityNotPinned,
        ));
    };
    if bound != cert.identity_pubkey {
        return Err(federation_api_error(
            federation::FederationError::IdentityMismatch,
        ));
    }
    let current_seq = identity.map(|row| row.migration_seq).unwrap_or(0);
    if cert.migration_seq as i64 <= current_seq {
        return Err(federation_api_error(
            federation::FederationError::MigrationReplayed,
        ));
    }
    let cert_json = serde_json::to_string(cert)
        .map_err(|e| ApiError::internal(format!("migration cert: {e}")))?;
    state.db.record_migration_in(
        &me.id,
        &cert.identity_pubkey,
        cert.migration_seq as i64,
        &cert_json,
    )?;
    let own = state.node.node_id();
    let mut targets: Vec<(String, String)> = Vec::new();
    for hint in &req.peers {
        let id = hint.node_id.trim();
        if id.is_empty() || id == own {
            continue;
        }
        if !targets.iter().any(|(existing, _)| existing == id) {
            targets.push((id.to_string(), hint.base_url.clone()));
        }
    }
    for id in migration_target_nodes(&state, &me.id)? {
        if id != own && !targets.iter().any(|(existing, _)| existing == &id) {
            targets.push((id, String::new()));
        }
    }
    let mut notified_nodes = Vec::new();
    for (target, base_url) in targets {
        if resolve_migration_peer(&state, &target, &base_url)
            .await
            .is_some()
        {
            let status = notify_identity_migrated(&state, &target, cert).await?;
            notified_nodes.push(status);
        }
    }
    Ok(Json(MigrateInResponse {
        migration_seq: cert.migration_seq as i64,
        notified_nodes,
    }))
}

/// What a verified migration certificate says about the new owner account.
struct ConfirmedMigrationOwner {
    display_name: String,
    avatar_hash: Option<String>,
    node_name: String,
    base_url: String,
    devices: Vec<ChatMemberDevice>,
}

/// `true` when this exact migration certificate was already accepted from the
/// other legitimate announcer (the old node announced it, now the new node
/// does, or vice versa). Repeating a certificate from the same sender is still
/// a replay and is rejected separately.
fn accepted_migration_from_other_announcer(
    state: &AppState,
    sender_node_id: &str,
    cert: &MigrationCert,
) -> bool {
    let other = if sender_node_id == cert.new_node_id {
        cert.old_node_id.as_str()
    } else if sender_node_id == cert.old_node_id {
        cert.new_node_id.as_str()
    } else {
        return false;
    };
    let Ok(rows) = state
        .db
        .federation_inbox_payloads(federation::EVENT_IDENTITY_MIGRATED)
    else {
        return false;
    };
    rows.into_iter().any(|(node_id, payload_json)| {
        node_id == other
            && serde_json::from_str::<IdentityMigratedPayload>(&payload_json)
                .map(|payload| payload.cert == *cert)
                .unwrap_or(false)
    })
}

/// Carry an established direct chat over to the migrated user's new home node.
fn enqueue_identity_chat_rebind(
    state: &Arc<AppState>,
    cert: &MigrationCert,
    local_contact: &UserDto,
    chat_id: &str,
    now: i64,
) -> Result<(), ApiError> {
    let payload = IdentityChatRebindPayload {
        sender_node_id: state.node.node_id(),
        cert: cert.clone(),
        contact_username: local_contact.username.clone(),
        contact_display_name: local_contact.display_name.clone(),
        contact_avatar_hash: local_contact.avatar_hash.clone(),
        contact_identity_pubkey: state
            .db
            .user_identity(&local_contact.id)?
            .and_then(|row| row.identity_pubkey),
        contact_devices: state.db.devices_for_user(&local_contact.id)?,
        local_chat_id: Some(chat_id.to_string()),
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ApiError::internal(format!("identity.chat_rebind: {e}")))?;
    state.db.enqueue_federation_event(
        &uuid::Uuid::new_v4().to_string(),
        &cert.new_node_id,
        federation::EVENT_IDENTITY_CHAT_REBIND,
        &payload_json,
        now,
        now,
    )?;
    Ok(())
}

/// Update an owned federated group after one of its members migrated: bump the
/// key epoch, broadcast the canonical member list with the new devices and
/// refresh local member clients.
fn apply_owned_group_member_migration(
    state: &Arc<AppState>,
    chat_id: &str,
    updated: &UserDto,
    cert: &MigrationCert,
) -> Result<(), ApiError> {
    let own_node = state.node.node_id();
    let _ = state.db.bump_chat_key_epoch(chat_id);
    let member = member_payload_for_user(state, chat_id, updated).ok();
    let mut extra_nodes = Vec::new();
    if cert.old_node_id != own_node {
        extra_nodes.push(cert.old_node_id.clone());
    }
    if let Err(error) = broadcast_group_state(
        state,
        chat_id,
        &cert.new_username,
        "member_migrated",
        member,
        &extra_nodes,
    ) {
        tracing::warn!(
            "[federation] group member migration {} failed: {}",
            chat_id,
            error.message
        );
    }
    let keys = state.db.chat_member_keys(chat_id).unwrap_or_default();
    for member in state.db.chat_member_ids(chat_id).unwrap_or_default() {
        if state.db.remote_node_id_for_user(&member)?.is_some() {
            continue;
        }
        state.hub.send(
            &member,
            &ServerEvent::ChatMembersUpdated {
                chat_id: chat_id.to_string(),
                members: keys.clone(),
            },
        );
        state.hub.send(
            &member,
            &ServerEvent::DeviceKeysUpdated {
                chat_id: chat_id.to_string(),
                members: keys.clone(),
            },
        );
    }
    broadcast_chat_state(state, chat_id);
    Ok(())
}

/// Old-node side of a migration where the account used to be a local user:
/// create/refresh the shadow of `new_username@new_node`, move the user's
/// memberships in active local direct chats and federated groups onto that
/// shadow (preserving local chat ids and history), alias the new canonical
/// fed chat ids, notify local contacts with `ContactMigrated` and carry every
/// established DM over to the new node via `identity.chat_rebind`.
fn apply_local_contact_migration(
    state: &Arc<AppState>,
    cert: &MigrationCert,
    old_user: &UserDto,
    owner: &ConfirmedMigrationOwner,
) -> Result<(), ApiError> {
    let now = now_ms();
    let own_node = state.node.node_id();
    let existing_before = state.db.remote_user_by_identity(&cert.identity_pubkey)?;
    let already_applied = existing_before.as_ref().is_some_and(|row| {
        row.node_id == cert.new_node_id
            && row.username == cert.new_username
            && row.migration_seq >= cert.migration_seq as i64
    });
    let shadow = state
        .db
        .ensure_remote_user_with_identity(
            &cert.new_node_id,
            &cert.new_username,
            &owner.display_name,
            owner.avatar_hash.as_deref(),
            &owner.node_name,
            &owner.base_url,
            now,
            Some(&cert.identity_pubkey),
            cert.migration_seq as i64,
        )
        .map_err(map_remote_identity_error)?;
    if shadow.id == old_user.id {
        return Err(ApiError::internal(
            "shadow identity collides with the migrated local account",
        ));
    }
    state.db.clear_devices_for_user(&shadow.id)?;
    for device in &owner.devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &shadow.id,
                &cert.new_node_id,
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    let old_handle = cert.canonical_old_handle();
    let new_handle = cert.canonical_new_handle();
    let contacts = state.db.active_local_direct_chats(&old_user.id)?;
    for (chat_id, local_peer_id) in contacts {
        let moved = state
            .db
            .transfer_chat_member(&chat_id, &old_user.id, &shadow.id)?;
        if let Some(local_handle) = state.db.canonical_user_handle(&local_peer_id, &own_node)? {
            let canonical = federation::federated_chat_id(&local_handle, &new_handle);
            state
                .db
                .set_federated_chat_alias(&canonical, &chat_id, now)?;
        }
        state
            .db
            .set_request_state(&chat_id, &shadow.id, REQUEST_STATE_NONE)?;
        state
            .db
            .set_request_state(&chat_id, &local_peer_id, REQUEST_STATE_NONE)?;
        state.db.set_chat_request_pow(&chat_id, None)?;
        if moved {
            state.hub.send(
                &local_peer_id,
                &ServerEvent::ContactMigrated {
                    chat_id: chat_id.clone(),
                    contact_id: shadow.id.clone(),
                    old_handle: old_handle.clone(),
                    new_handle: new_handle.clone(),
                    old_node_id: cert.old_node_id.clone(),
                    new_node_id: cert.new_node_id.clone(),
                    old_node_name: state.config.node_name.clone(),
                    new_node_name: owner.node_name.clone(),
                    migration_seq: cert.migration_seq,
                },
            );
            broadcast_chat_state(state, &chat_id);
        }
        if moved || !already_applied {
            if let Some(local_user) = state.db.user_by_id(&local_peer_id)? {
                if let Err(error) =
                    enqueue_identity_chat_rebind(state, cert, &local_user, &chat_id, now)
                {
                    tracing::warn!(
                        "[federation] chat rebind enqueue for {} failed: {} ({})",
                        cert.new_node_id,
                        error.message,
                        error.code
                    );
                }
            }
        }
    }
    let groups = state.db.federated_group_chats_for_user(&old_user.id)?;
    let updated = state.db.user_by_id(&shadow.id)?;
    for chat_id in groups {
        let moved = state
            .db
            .transfer_chat_member(&chat_id, &old_user.id, &shadow.id)?;
        if !moved {
            continue;
        }
        let owner_is_self =
            state.db.chat_owner_node(&chat_id)?.as_deref() == Some(own_node.as_str());
        if owner_is_self {
            if let Some(user) = updated.as_ref() {
                apply_owned_group_member_migration(state, &chat_id, user, cert)?;
            }
        } else {
            broadcast_chat_state(state, &chat_id);
        }
    }
    Ok(())
}

/// Confirm that the new node really hosts `new_username` with the very same
/// `identity_pubkey`. A local account is checked directly; a remote one is
/// re-fetched over S2S via its signed `/users/:username/keys` endpoint.
async fn confirm_migration_new_owner(
    state: &Arc<AppState>,
    cert: &MigrationCert,
) -> Result<ConfirmedMigrationOwner, ApiError> {
    let unconfirmed = || federation_api_error(federation::FederationError::IdentityUnconfirmed);
    if cert.new_node_id == state.node.node_id() {
        let user = local_user_by_username(state, &cert.new_username).map_err(|_| unconfirmed())?;
        let bound = state
            .db
            .user_identity(&user.id)?
            .and_then(|row| row.identity_pubkey);
        if bound.as_deref() != Some(cert.identity_pubkey.as_str()) {
            return Err(unconfirmed());
        }
        let devices = state
            .db
            .devices_for_user(&user.id)?
            .into_iter()
            .filter(|device| {
                device
                    .public_key
                    .as_deref()
                    .is_some_and(|key| !key.trim().is_empty())
            })
            .collect();
        return Ok(ConfirmedMigrationOwner {
            display_name: user.display_name,
            avatar_hash: user.avatar_hash,
            node_name: state.config.node_name.clone(),
            base_url: state.advertised_url(),
            devices,
        });
    }
    let peer = match state.db.federation_peer_by_node_id(&cert.new_node_id)? {
        Some(peer) => peer,
        None => resolve_migration_peer(state, &cert.new_node_id, &cert.new_node_url)
            .await
            .ok_or_else(unconfirmed)?,
    };
    if peer.trust_state == federation::TRUST_BLOCKED {
        return Err(unconfirmed());
    }
    let keys = federation::fetch_user_keys(state, &peer, &cert.new_username)
        .await
        .map_err(|_| unconfirmed())?;
    if keys.identity_pubkey.as_deref() != Some(cert.identity_pubkey.as_str()) {
        return Err(unconfirmed());
    }
    let devices = keys
        .devices
        .iter()
        .filter(|device| {
            device
                .public_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        })
        .cloned()
        .collect();
    Ok(ConfirmedMigrationOwner {
        display_name: keys.display_name,
        avatar_hash: keys.avatar_hash,
        node_name: peer.node_name,
        base_url: peer.base_url,
        devices,
    })
}

/// Apply a verified `identity.migrated` certificate to the local shadow row:
/// preserves history and E2EE chat ids via aliases, swaps device keys, emits
/// `ContactMigrated` and updates owned federated groups.
fn handle_identity_migrated(
    state: &Arc<AppState>,
    cert: &MigrationCert,
    shadow: &crate::db::RemoteUserRow,
    owner: ConfirmedMigrationOwner,
) -> Result<(), ApiError> {
    let now = now_ms();
    let old_node_name = state
        .db
        .federation_peer_by_node_id(&cert.old_node_id)?
        .map(|peer| peer.node_name)
        .unwrap_or_default();
    state.db.rebind_remote_identity(
        &shadow.user_id,
        &cert.new_node_id,
        &cert.new_username,
        Some(&owner.display_name),
        owner.avatar_hash.as_deref(),
        &owner.node_name,
        &owner.base_url,
        &cert.identity_pubkey,
        cert.migration_seq as i64,
        now,
    )?;
    state.db.clear_devices_for_user(&shadow.user_id)?;
    for device in &owner.devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &shadow.user_id,
                &cert.new_node_id,
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    let own_node = state.node.node_id();
    let updated = state.db.user_by_id(&shadow.user_id)?;
    let chats = state.db.chats_for_user(&shadow.user_id)?;
    for chat in &chats {
        let members = state.db.chat_member_ids(&chat.id)?;
        if !members.iter().any(|member| member == &shadow.user_id) {
            continue;
        }
        if chat.kind == ChatKind::Direct {
            let local_member = members.iter().find(|member| {
                state
                    .db
                    .remote_node_id_for_user(member)
                    .ok()
                    .flatten()
                    .is_none()
            });
            if let Some(local_member) = local_member {
                if let Some(local_handle) =
                    state.db.canonical_user_handle(local_member, &own_node)?
                {
                    let canonical =
                        federation::federated_chat_id(&local_handle, &cert.canonical_new_handle());
                    state
                        .db
                        .set_federated_chat_alias(&canonical, &chat.id, now)?;
                }
                state
                    .db
                    .set_request_state(&chat.id, local_member, REQUEST_STATE_NONE)?;
                state.db.set_chat_request_pow(&chat.id, None)?;
            }
            for member in &members {
                if state.db.remote_node_id_for_user(member)?.is_some() {
                    continue;
                }
                state.hub.send(
                    member,
                    &ServerEvent::ContactMigrated {
                        chat_id: chat.id.clone(),
                        contact_id: shadow.user_id.clone(),
                        old_handle: cert.canonical_old_handle(),
                        new_handle: cert.canonical_new_handle(),
                        old_node_id: cert.old_node_id.clone(),
                        new_node_id: cert.new_node_id.clone(),
                        old_node_name: old_node_name.clone(),
                        new_node_name: owner.node_name.clone(),
                        migration_seq: cert.migration_seq,
                    },
                );
            }
            broadcast_chat_state(state, &chat.id);
            // Carry the established chat over to the new home node so it
            // accepts messages without «Запросы» or PoW.
            if cert.new_node_id != own_node {
                if let Some(local_member) = members.iter().find(|member| {
                    state
                        .db
                        .remote_node_id_for_user(member)
                        .ok()
                        .flatten()
                        .is_none()
                }) {
                    if let Some(local_user) = state.db.user_by_id(local_member)? {
                        if let Err(error) =
                            enqueue_identity_chat_rebind(state, cert, &local_user, &chat.id, now)
                        {
                            tracing::warn!(
                                "[federation] chat rebind enqueue for {} failed: {} ({})",
                                cert.new_node_id,
                                error.message,
                                error.code
                            );
                        }
                    }
                }
            }
        } else if chat.owner_node_id.as_deref() == Some(own_node.as_str()) {
            if let Some(user) = updated.as_ref() {
                apply_owned_group_member_migration(state, &chat.id, user, cert)?;
            }
        }
    }
    Ok(())
}

/// Move an established direct chat onto the migrated user's new home node.
/// Idempotent: repeated deliveries reuse the canonical chat and aliases.
fn handle_identity_chat_rebind(
    state: &Arc<AppState>,
    contact_node_id: &str,
    payload: &IdentityChatRebindPayload,
    migrated: &UserDto,
) -> Result<(), ApiError> {
    let now = now_ms();
    let peer = state.db.federation_peer_by_node_id(contact_node_id)?;
    let (node_name, base_url) = match peer {
        Some(peer) => (peer.node_name, peer.base_url),
        None => (String::new(), String::new()),
    };
    let shadow = state
        .db
        .ensure_remote_user_with_identity(
            contact_node_id,
            &payload.contact_username,
            &payload.contact_display_name,
            payload.contact_avatar_hash.as_deref(),
            &node_name,
            &base_url,
            now,
            payload.contact_identity_pubkey.as_deref(),
            0,
        )
        .map_err(map_remote_identity_error)?;
    for device in &payload.contact_devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &shadow.id,
                contact_node_id,
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    let own_node = state.node.node_id();
    let contact_handle = format!("{}@{}", payload.contact_username, contact_node_id);
    let migrated_handle = format!("{}@{}", migrated.username, own_node);
    let canonical = federation::federated_chat_id(&contact_handle, &migrated_handle);
    let old_canonical =
        federation::federated_chat_id(&contact_handle, &payload.cert.canonical_old_handle());
    // E2EE binds the message key to the chat id. The peer keeps the original
    // chat row (and therefore the original chat id) after migration, so the
    // new home node adopts that very id and maps the new canonical id to it.
    // For local-local DMs the original id is a random UUID, not the canonical
    // fed id, so the old node passes it explicitly in `local_chat_id`.
    let hinted_id = payload
        .local_chat_id
        .as_deref()
        .map(str::trim)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && !value
                    .chars()
                    .any(|ch| ch.is_control() || ch.is_whitespace())
        })
        .map(str::to_string);
    let mut hinted_valid = None;
    if let Some(hint) = hinted_id {
        match state.db.chat_kind(&hint)? {
            None => hinted_valid = Some(hint),
            Some(ChatKind::Direct) => {
                if state
                    .db
                    .direct_chat_between(&shadow.id, &migrated.id)?
                    .as_deref()
                    == Some(hint.as_str())
                {
                    hinted_valid = Some(hint);
                }
            }
            Some(_) => {}
        }
    }
    let preferred = hinted_valid
        .or(state.db.local_chat_for_alias(&canonical)?)
        .or(state.db.local_chat_for_alias(&old_canonical)?)
        .unwrap_or_else(|| old_canonical.clone());
    let existed = state.db.chat_kind(&preferred)?.is_some();
    let chat_id =
        state
            .db
            .get_or_create_direct_chat_with_id(&preferred, &shadow.id, &migrated.id)?;
    let existed = existed || state.db.chat_kind(&chat_id)?.is_some() && chat_id != preferred;
    state
        .db
        .set_request_state(&chat_id, &migrated.id, REQUEST_STATE_NONE)?;
    state
        .db
        .set_request_state(&chat_id, &shadow.id, REQUEST_STATE_NONE)?;
    state.db.set_chat_request_pow(&chat_id, None)?;
    state
        .db
        .set_federated_chat_alias(&canonical, &chat_id, now)?;
    state
        .db
        .set_federated_chat_alias(&old_canonical, &chat_id, now)?;
    if !existed {
        if let Some(chat) = chat_snapshot_for(state, &chat_id, &migrated.id) {
            state
                .hub
                .send(&migrated.id, &ServerEvent::ChatCreated { chat });
        }
    } else {
        broadcast_chat_state(state, &chat_id);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage 3B — federated calls (fast lane, no outbox)
// ---------------------------------------------------------------------------

/// A real account on this node. A shadow `name@node` row is never a local user,
/// even though it sits in the same `users` table.
fn local_user_by_username(state: &AppState, username: &str) -> Result<UserDto, ApiError> {
    let user = state.db.find_user_by_username(username)?.ok_or_else(|| {
        federation_api_error(federation::FederationError::UserNotFound(
            username.to_string(),
        ))
    })?;
    if state.db.remote_node_id_for_user(&user.id)?.is_some() {
        return Err(federation_api_error(
            federation::FederationError::UserNotFound(username.to_string()),
        ));
    }
    Ok(user)
}

fn federated_shadow(state: &AppState, node_id: &str, username: &str) -> Result<UserDto, ApiError> {
    let row = state
        .db
        .remote_user_by_handle(node_id, username)?
        .ok_or_else(|| {
            federation_api_error(federation::FederationError::UserNotFound(format!(
                "{username}@{node_id}"
            )))
        })?;
    state.db.user_by_id(&row.user_id)?.ok_or_else(|| {
        federation_api_error(federation::FederationError::UserNotFound(row.username))
    })
}

/// Create/refresh the shadow identity of a signature-proven remote caller.
fn ensure_remote_caller(
    state: &AppState,
    sender: &federation::VerifiedSender,
    username: &str,
    display_name: &str,
) -> Result<UserDto, ApiError> {
    let peer = state.db.federation_peer_by_node_id(&sender.node_id)?;
    let node_name = peer
        .as_ref()
        .map(|p| p.node_name.clone())
        .unwrap_or_default();
    let base_url = peer
        .as_ref()
        .map(|p| p.base_url.clone())
        .unwrap_or_default();
    Ok(state.db.ensure_remote_user(
        &sender.node_id,
        username,
        display_name,
        None,
        &node_name,
        &base_url,
        now_ms(),
    )?)
}

/// Resolve a canonical federated direct-chat id to the local chat row that
/// carries its history. After a contact migration the canonical id changes
/// while the old chat row (and its history) stays in place under an alias.
fn local_federated_chat_id(state: &AppState, canonical_chat_id: &str) -> Result<String, ApiError> {
    Ok(state
        .db
        .local_chat_for_alias(canonical_chat_id)?
        .unwrap_or_else(|| canonical_chat_id.to_string()))
}

/// Canonical wire id of a federated direct chat between a local account and a
/// shadow peer, derived from their current canonical handles.
fn canonical_dm_chat_id(
    state: &AppState,
    local_username: &str,
    remote: &crate::db::RemoteUserRow,
) -> String {
    federation::federated_chat_id(
        &format!("{local_username}@{}", state.node.node_id()),
        &format!("{}@{}", remote.username, remote.node_id),
    )
}

/// The chat must be the canonical federated DM between these two identities.
fn check_federated_dm_chat(
    state: &AppState,
    chat_id: &str,
    remote_node: &str,
    remote_username: &str,
    local_username: &str,
) -> Result<(), ApiError> {
    let expected = federation::federated_chat_id(
        &format!("{remote_username}@{remote_node}"),
        &format!("{local_username}@{}", state.node.node_id()),
    );
    if expected != chat_id {
        return Err(ApiError::bad_request(
            "chat_id не совпадает с каноническим id переписки".to_string(),
        ));
    }
    let local = local_federated_chat_id(state, chat_id)?;
    if state.db.chat_kind(&local)?.is_none() {
        return Err(ApiError::not_found("chat not found"));
    }
    if state.db.chat_remote_node(&local)?.as_deref() != Some(remote_node) {
        return Err(ApiError::forbidden("переписка принадлежит другому узлу"));
    }
    Ok(())
}

/// Shadow peer of a direct federated chat: `(shadow, node_id, plain remote
/// username, node name)`. `None` for a local direct chat or a group.
fn federated_dm_peer(state: &AppState, chat_id: &str) -> Option<(UserDto, String, String, String)> {
    let (shadow_id, node_id) = state.db.chat_remote_member(chat_id).ok().flatten()?;
    let shadow = state.db.user_by_id(&shadow_id).ok().flatten()?;
    let row = state.db.remote_user_row(&shadow_id).ok().flatten()?;
    Some((shadow, node_id, row.username, row.node_name))
}

/// Owner node of a group owned elsewhere; `None` for local groups and for the
/// node that owns the group.
fn foreign_group_owner(state: &AppState, chat_id: &str) -> Option<String> {
    let own = state.node.node_id();
    state
        .db
        .chat_owner_node(chat_id)
        .ok()
        .flatten()
        .filter(|owner| owner != &own)
}

fn call_ice_entries(state: &AppState, call_id: &str) -> Vec<IceServerConfig> {
    state
        .media
        .as_ref()
        .map(|media| media.call_turn_entries(call_id))
        .unwrap_or_default()
}

/// `true` when `chat_id` belongs to a direct chat with a shadow peer, so any
/// Forward a `group_call.*` request of a member device to the owner node.
async fn forward_group_call<T: serde::Serialize>(
    state: &Arc<AppState>,
    owner: &str,
    event_type: &str,
    payload: &T,
) -> Result<serde_json::Value, (String, String)> {
    federation::post_call_event(state, owner, event_type, payload)
        .await
        .map_err(|error| {
            use federation::FederationError as F;
            let code = match &error {
                F::RemoteUnreachable(_) | F::Network(_) | F::BadStatus { .. } => {
                    "remote_node_unreachable"
                }
                F::RemoteRejected { code, .. } => code.as_str(),
                _ => "federation_error",
            };
            (code.to_string(), error.to_string())
        })
}

/// `POST /api/federation/v1/calls` — the low-latency call lane. Unlike
/// `/events` it is not stored in `federation_inbox`: a call signal is worthless
/// after a few seconds, and `group_call.state`/`call.answer` bodies carry
/// credentials straight back to the caller.
async fn federation_calls(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    let sender = federation::verify_s2s_request(&state, &headers, "POST", &path_and_query, &body)
        .await
        .map_err(federation_api_error)?;
    let envelope: FederationEventEnvelope = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("некорректный конверт: {e}")))?;
    match envelope.event_type.as_str() {
        federation::EVENT_CALL_OFFER => {
            let payload: CallOfferPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("call.offer: {e}")))?;
            calls_handle_offer(&state, &sender, &payload).await?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_CALL_RINGING => {
            let payload: CallRingingPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("call.ringing: {e}")))?;
            if payload.sender_node_id != sender.node_id {
                return Err(federation_api_error(
                    federation::FederationError::SpoofedSender(payload.sender_node_id),
                ));
            }
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_CALL_ANSWER => {
            let payload: CallAnswerPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("call.answer: {e}")))?;
            calls_handle_answer(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_CALL_SIGNAL => {
            let payload: CallSignalPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("call.ice: {e}")))?;
            calls_handle_signal(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_CALL_MEDIA_STATE => {
            let payload: CallMediaStatePayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("call.media_state: {e}")))?;
            calls_handle_media_state(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_CALL_REJECT
        | federation::EVENT_CALL_BUSY
        | federation::EVENT_CALL_HANGUP => {
            let payload: CallEndPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("call end: {e}")))?;
            calls_handle_end(&state, &sender, &envelope.event_type, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_CONFIG => {
            let payload: GroupCallConfigPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group_call.config: {e}")))?;
            let body = group_call_handle_config(&state, &sender, &payload)?;
            Ok(Json(body))
        }
        federation::EVENT_GROUP_CALL_JOIN => {
            let payload: GroupCallJoinPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group_call.join: {e}")))?;
            let body = group_call_handle_join(&state, &sender, &payload)?;
            Ok(Json(body))
        }
        federation::EVENT_GROUP_CALL_SDP | federation::EVENT_GROUP_CALL_RENEGOTIATE => {
            let payload: GroupCallSdpPayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group_call.sdp: {e}")))?;
            // SDP is bidirectional: a member sends its answer to the owner, the
            // owner sends the SFU offer to a member. Route by who hosts the SFU.
            if payload.owner_node_id == state.node.node_id() {
                group_call_handle_sdp(&state, &sender, &payload)?;
            } else {
                group_call_handle_remote_sdp(&state, &sender, &payload)?;
            }
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_ICE => {
            let payload: GroupCallIcePayload = serde_json::from_value(envelope.payload.clone())
                .map_err(|e| ApiError::bad_request(format!("group_call.ice: {e}")))?;
            if payload.owner_node_id == state.node.node_id() {
                group_call_handle_ice(&state, &sender, &payload)?;
            } else {
                group_call_handle_remote_ice(&state, &sender, &payload)?;
            }
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_MEDIA_STATE => {
            let payload: GroupCallStatePayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("group_call.media_state: {e}")))?;
            group_call_handle_media_state(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_LEAVE => {
            let payload: GroupCallLeavePayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("group_call.leave: {e}")))?;
            group_call_handle_leave(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_STATE => {
            let payload: GroupCallSnapshotPayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("group_call.state: {e}")))?;
            group_call_handle_snapshot(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        federation::EVENT_GROUP_CALL_EVICT => {
            let payload: GroupCallEvictPayload =
                serde_json::from_value(envelope.payload.clone())
                    .map_err(|e| ApiError::bad_request(format!("group_call.evict: {e}")))?;
            group_call_handle_evict(&state, &sender, &payload)?;
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        other => Err(federation_api_error(
            federation::FederationError::UnsupportedEvent(other.to_string()),
        )),
    }
}

async fn calls_handle_offer(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &CallOfferPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id || payload.caller_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.caller_node_id.clone()),
        ));
    }
    let callee = local_user_by_username(state, &payload.callee_username)?;
    let caller = ensure_remote_caller(
        state,
        sender,
        &payload.caller_username,
        &payload.caller_display_name,
    )?;
    check_federated_dm_chat(
        state,
        &payload.chat_id,
        &sender.node_id,
        &payload.caller_username,
        &callee.username,
    )?;
    if state.db.is_blocked(&callee.id, &caller.id)? {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "recipient_blocked",
            "получатель заблокировал звонящего".to_string(),
        ));
    }
    if chat_request_pending(state, &payload.chat_id, &callee.id) {
        return Err(request_pending_error());
    }
    let role = state
        .db
        .chat_member_role(&payload.chat_id, &callee.id)?
        .unwrap_or(ChatMemberRole::Member);
    let node_name = state
        .db
        .federation_peer_by_node_id(&sender.node_id)?
        .map(|peer| peer.node_name)
        .unwrap_or_default();
    let participants = vec![
        CallParticipantDto {
            user_id: caller.id.clone(),
            username: caller.username.clone(),
            state: CallParticipantState::Joined,
            role: ChatMemberRole::Member,
            muted: false,
            camera_on: payload.kind == CallKind::Video,
            screen_sharing: false,
        },
        CallParticipantDto {
            user_id: callee.id.clone(),
            username: callee.username.clone(),
            state: CallParticipantState::Ringing,
            role,
            muted: false,
            camera_on: false,
            screen_sharing: false,
        },
    ];
    match state.calls.start_prepared(
        &state.hub,
        &payload.call_id,
        &payload.chat_id,
        payload.kind,
        participants,
        false,
        payload.ice_servers.clone(),
        Some(sender.node_id.clone()),
        Some(node_name),
    ) {
        Ok(_) => {}
        Err(CallError::Busy | CallError::ChatBusy) => {
            // The callee already sits in another call: close the offer politely
            // instead of leaving the caller ringing until the timeout.
            let end = CallEndPayload {
                sender_node_id: state.node.node_id(),
                call_id: payload.call_id.clone(),
                chat_id: payload.chat_id.clone(),
                username: callee.username.clone(),
                node_id: state.node.node_id(),
                reason: "busy".to_string(),
            };
            let _ = federation::post_call_event(
                state,
                &sender.node_id,
                federation::EVENT_CALL_BUSY,
                &end,
            )
            .await;
            return Ok(());
        }
        Err(error) => return Err(ApiError::bad_request(error.to_string())),
    }
    // Tell the caller's node that the offer was delivered and devices are
    // ringing. A failure here is harmless: the caller still rings locally.
    let ringing = CallRingingPayload {
        sender_node_id: state.node.node_id(),
        call_id: payload.call_id.clone(),
        chat_id: payload.chat_id.clone(),
        callee_username: callee.username.clone(),
        callee_node_id: state.node.node_id(),
    };
    if let Err(error) = federation::post_call_event(
        state,
        &sender.node_id,
        federation::EVENT_CALL_RINGING,
        &ringing,
    )
    .await
    {
        tracing::warn!("[federation] call.ringing {}: {error}", payload.call_id);
    }
    Ok(())
}

fn calls_handle_answer(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &CallAnswerPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id || payload.callee_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.callee_node_id.clone()),
        ));
    }
    let caller = local_user_by_username(state, &payload.caller_username)?;
    check_federated_dm_chat(
        state,
        &payload.chat_id,
        &sender.node_id,
        &payload.callee_username,
        &caller.username,
    )?;
    let callee = federated_shadow(state, &sender.node_id, &payload.callee_username)?;
    match state.calls.remote_transition(
        &state.hub,
        &payload.call_id,
        &callee.id,
        CallParticipantState::Joined,
    ) {
        Ok(_) => {}
        Err(CallError::NotFound | CallError::NotInvited) => return Ok(()),
        Err(error) => return Err(ApiError::bad_request(error.to_string())),
    }
    let node_name = state
        .db
        .federation_peer_by_node_id(&sender.node_id)?
        .map(|peer| peer.node_name)
        .unwrap_or_default();
    state.calls.enrich(
        &state.hub,
        &payload.call_id,
        payload.ice_servers.clone(),
        Some((sender.node_id.clone(), node_name)),
    );
    Ok(())
}

fn calls_handle_signal(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &CallSignalPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id || payload.from_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.from_node_id.clone()),
        ));
    }
    if payload.to_node_id != state.node.node_id() {
        return Err(ApiError::bad_request("сигнал адресован другому узлу"));
    }
    let to = local_user_by_username(state, &payload.to_username)?;
    let from = federated_shadow(state, &sender.node_id, &payload.from_username)?;
    match state
        .calls
        .signal(&payload.call_id, &from.id, &to.id, &payload.signal)
    {
        Ok(signal) => {
            if let CallSignal::MediaState {
                audio_enabled,
                video_enabled,
            } = signal
            {
                let _ = state.calls.set_media(
                    &state.hub,
                    &payload.call_id,
                    &from.id,
                    !audio_enabled,
                    video_enabled,
                    false,
                );
            } else {
                state.hub.send(
                    &to.id,
                    &ServerEvent::CallSignal {
                        call_id: payload.call_id.clone(),
                        from_user_id: from.id.clone(),
                        signal,
                    },
                );
            }
            Ok(())
        }
        Err(CallError::NotFound | CallError::NotInCall | CallError::NotInvited) => Ok(()),
        Err(error) => Err(ApiError::bad_request(error.to_string())),
    }
}

fn calls_handle_media_state(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &CallMediaStatePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id || payload.from_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.from_node_id.clone()),
        ));
    }
    if payload.to_node_id != state.node.node_id() {
        return Ok(());
    }
    let from = federated_shadow(state, &sender.node_id, &payload.from_username)?;
    let _ = state.calls.set_media(
        &state.hub,
        &payload.call_id,
        &from.id,
        payload.muted,
        payload.camera_on,
        payload.screen_sharing,
    );
    Ok(())
}

fn calls_handle_end(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    event_type: &str,
    payload: &CallEndPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id || payload.node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.node_id.clone()),
        ));
    }
    let Ok(from) = federated_shadow(state, &sender.node_id, &payload.username) else {
        return Ok(());
    };
    let result = match event_type {
        federation::EVENT_CALL_REJECT | federation::EVENT_CALL_BUSY => {
            state.calls.decline(&state.hub, &payload.call_id, &from.id)
        }
        _ => state.calls.leave(&state.hub, &payload.call_id, &from.id),
    };
    match result {
        Ok(_) | Err(CallError::NotFound | CallError::NotInvited) => Ok(()),
        Err(error) => Err(ApiError::bad_request(error.to_string())),
    }
}

/// Owner-node guard for a `group_call.*` request from a member node.
fn group_call_owner_member(
    state: &AppState,
    sender_node: &str,
    chat_id: &str,
    owner_node_id: &str,
    username: &str,
) -> Result<UserDto, ApiError> {
    let owner = state
        .db
        .chat_owner_node(chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    if owner != state.node.node_id() || owner_node_id != state.node.node_id() {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    ensure_call_group(state, chat_id)?;
    let shadow = federated_shadow(state, sender_node, username)?;
    if !state.db.is_member(chat_id, &shadow.id)? {
        return Err(federation_api_error(
            federation::FederationError::NotGroupMember(username.to_string()),
        ));
    }
    if state.media.as_ref().and_then(|media| media.sfu()).is_none() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "group_calls_disabled",
            "групповые звонки отключены на сервере".to_string(),
        ));
    }
    Ok(shadow)
}

fn group_call_handle_config(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallConfigPayload,
) -> Result<serde_json::Value, ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    // Config only needs membership; the SFU handle is not required (the owner
    // may still be starting it, and TURN creds are independent of the SFU).
    let owner = state
        .db
        .chat_owner_node(&payload.chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    if owner != state.node.node_id() || payload.owner_node_id != state.node.node_id() {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    ensure_call_group(state, &payload.chat_id)?;
    let shadow = federated_shadow(state, &sender.node_id, &payload.username)?;
    if !state.db.is_member(&payload.chat_id, &shadow.id)? {
        return Err(federation_api_error(
            federation::FederationError::NotGroupMember(payload.username.clone()),
        ));
    }
    let ice_servers = state
        .media
        .as_ref()
        .map(|media| media.call_turn_entries(&format!("group-{}", payload.chat_id)))
        .unwrap_or_default();
    let participants = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .map(|sfu| sfu.participants(&payload.chat_id))
        .unwrap_or_default();
    Ok(serde_json::json!({
        "ok": true,
        "ice_servers": ice_servers,
        "owner_node_id": state.node.node_id(),
        "owner_node_name": state.config.node_name,
        "participants": participants,
    }))
}

fn group_call_handle_join(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallJoinPayload,
) -> Result<serde_json::Value, ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    let shadow = group_call_owner_member(
        state,
        &sender.node_id,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.username,
    )?;
    let sfu = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .expect("checked");
    let session = federation::fed_session_id(&sender.node_id, &payload.device_id);
    if state.db.chat_crypto_mode(&payload.chat_id)?.as_deref() != Some("legacy") {
        return Err(ApiError::conflict("protected_call_required"));
    }
    state.federated_calls.register_remote(
        &payload.chat_id,
        &shadow.id,
        RemoteDevice {
            node_id: sender.node_id.clone(),
            username: shadow.username.clone(),
            device_id: payload.device_id.clone(),
        },
    );
    let display_name = if payload.display_name.trim().is_empty() {
        shadow.display_name.clone()
    } else {
        payload.display_name.clone()
    };
    sfu.send(SfuCommand::Join {
        admission: Admission::Compatible,
        chat_id: payload.chat_id.clone(),
        session_id: session,
        user_id: shadow.id.clone(),
        device_id: payload.device_id.clone(),
        display_name,
    });
    let participants = sfu.participants(&payload.chat_id);
    let ice_servers = state
        .media
        .as_ref()
        .map(|media| media.call_turn_entries(&format!("group-{}", payload.chat_id)))
        .unwrap_or_default();
    // The room exists as soon as the Join command is queued.
    Ok(serde_json::json!({
        "ok": true,
        "chat_id": payload.chat_id,
        "owner_node_id": state.node.node_id(),
        "owner_node_name": state.config.node_name,
        "device_id": payload.device_id,
        "ice_servers": ice_servers,
        "participants": participants,
    }))
}

fn group_call_handle_sdp(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallSdpPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    let Some(kind) = SdpKind::parse(&payload.kind) else {
        return Err(ApiError::bad_request("ожидался kind = offer|answer"));
    };
    let _shadow = group_call_owner_member(
        state,
        &sender.node_id,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.username,
    )?;
    let sfu = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "group_calls_disabled",
                "групповые звонки отключены".to_string(),
            )
        })?;
    sfu.send(SfuCommand::Sdp {
        chat_id: payload.chat_id.clone(),
        session_id: federation::fed_session_id(&sender.node_id, &payload.device_id),
        kind,
        sdp: payload.sdp.clone(),
    });
    Ok(())
}

/// A member node receiving an SFU offer/answer from the group's owner node.
fn group_call_handle_remote_sdp(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallSdpPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    group_call_member_owner(
        state,
        sender,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.sender_node_id,
    )?;
    let Some(session) = state
        .federated_calls
        .session_for(&payload.chat_id, &payload.device_id)
    else {
        // The device left between the owner's send and this delivery.
        return Ok(());
    };
    state.hub.send_to_session(
        &session,
        &ServerEvent::GroupCallSdp {
            chat_id: payload.chat_id.clone(),
            sdp: payload.sdp.clone(),
            kind: payload.kind.clone(),
        },
    );
    Ok(())
}

/// A member node receiving an SFU ICE candidate from the group's owner node.
fn group_call_handle_remote_ice(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallIcePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    group_call_member_owner(
        state,
        sender,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.sender_node_id,
    )?;
    let Some(session) = state
        .federated_calls
        .session_for(&payload.chat_id, &payload.device_id)
    else {
        return Ok(());
    };
    state.hub.send_to_session(
        &session,
        &ServerEvent::GroupCallIce {
            chat_id: payload.chat_id.clone(),
            candidate: payload.candidate.clone(),
        },
    );
    Ok(())
}

fn group_call_handle_ice(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallIcePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    let _shadow = group_call_owner_member(
        state,
        &sender.node_id,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.username,
    )?;
    let sfu = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "group_calls_disabled",
                "групповые звонки отключены".to_string(),
            )
        })?;
    sfu.send(SfuCommand::Ice {
        chat_id: payload.chat_id.clone(),
        session_id: federation::fed_session_id(&sender.node_id, &payload.device_id),
        candidate: payload.candidate.clone(),
    });
    Ok(())
}

fn group_call_handle_media_state(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallStatePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    let _shadow = group_call_owner_member(
        state,
        &sender.node_id,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.username,
    )?;
    let sfu = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "group_calls_disabled",
                "групповые звонки отключены".to_string(),
            )
        })?;
    sfu.send(SfuCommand::State {
        chat_id: payload.chat_id.clone(),
        session_id: federation::fed_session_id(&sender.node_id, &payload.device_id),
        muted: payload.muted,
        camera_on: payload.camera_on,
        screen_sharing: payload.screen_sharing,
        audio_level: payload.audio_level,
    });
    Ok(())
}

fn group_call_handle_leave(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallLeavePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    let _shadow = group_call_owner_member(
        state,
        &sender.node_id,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.username,
    )?;
    let sfu = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "group_calls_disabled",
                "групповые звонки отключены".to_string(),
            )
        })?;
    sfu.send(SfuCommand::Leave {
        chat_id: payload.chat_id.clone(),
        session_id: federation::fed_session_id(&sender.node_id, &payload.device_id),
    });
    state
        .federated_calls
        .remove_remote(&payload.chat_id, &payload.device_id);
    Ok(())
}

/// Verify an owner→member event: the sender must be the group's owner node.
fn group_call_member_owner(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    chat_id: &str,
    owner_node_id: &str,
    sender_node_id: &str,
) -> Result<(String, String), ApiError> {
    let owner = state
        .db
        .chat_owner_node(chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    if sender_node_id != sender.node_id || owner_node_id != owner || sender.node_id != owner {
        return Err(federation_api_error(
            federation::FederationError::SpoofedOwner(owner_node_id.to_string()),
        ));
    }
    if owner == state.node.node_id() {
        return Err(ApiError::bad_request("событие владельца на узле-владельце"));
    }
    let owner_name = state
        .db
        .federation_peer_by_node_id(&owner)?
        .map(|peer| peer.node_name)
        .unwrap_or_default();
    Ok((owner, owner_name))
}

fn group_call_handle_snapshot(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallSnapshotPayload,
) -> Result<(), ApiError> {
    let (owner, owner_name) = group_call_member_owner(
        state,
        sender,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.sender_node_id,
    )?;
    state
        .federated_calls
        .set_owner(&payload.chat_id, &owner, &owner_name);
    state
        .federated_calls
        .set_participants(&payload.chat_id, payload.participants.clone());
    if payload.participants.is_empty() {
        for session in state.federated_calls.sessions_for_chat(&payload.chat_id) {
            state.hub.send_to_session(
                &session,
                &ServerEvent::GroupCallEnded {
                    chat_id: payload.chat_id.clone(),
                },
            );
        }
        state.federated_calls.clear(&payload.chat_id);
        return Ok(());
    }
    // Banner for every local member, plus the live snapshot for joined devices.
    let local_members: Vec<String> = state
        .db
        .chat_member_ids(&payload.chat_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|id| !matches!(state.db.remote_node_id_for_user(id), Ok(Some(_))))
        .collect();
    let event = ServerEvent::GroupCallParticipants {
        chat_id: payload.chat_id.clone(),
        participants: payload.participants.clone(),
    };
    for member in local_members {
        state.hub.send(&member, &event);
    }
    Ok(())
}

fn group_call_handle_evict(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupCallEvictPayload,
) -> Result<(), ApiError> {
    group_call_member_owner(
        state,
        sender,
        &payload.chat_id,
        &payload.owner_node_id,
        &payload.sender_node_id,
    )?;
    let Some(session) = state
        .federated_calls
        .remove(&payload.chat_id, &payload.device_id)
    else {
        return Ok(());
    };
    state.hub.send_to_session(
        &session,
        &ServerEvent::GroupCallEnded {
            chat_id: payload.chat_id.clone(),
        },
    );
    if !payload.reason.trim().is_empty() {
        state.hub.send_to_session(
            &session,
            &ServerEvent::Error {
                code: "group_call_evicted".to_string(),
                message: payload.reason.clone(),
            },
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Stage 3A — federated E2EE groups (Owner-Node model)
// ---------------------------------------------------------------------------

/// Distinct remote nodes that currently have an active member in the chat.
fn group_remote_nodes(state: &AppState, chat_id: &str) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for member in state.db.chat_member_ids(chat_id)? {
        if let Some(node_id) = state.db.remote_node_id_for_user(&member)? {
            if !out.contains(&node_id) {
                out.push(node_id);
            }
        }
    }
    Ok(out)
}

fn group_local_members(state: &AppState, chat_id: &str) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::new();
    for member in state.db.chat_member_ids(chat_id)? {
        if state.db.remote_node_id_for_user(&member)?.is_none() {
            out.push(member);
        }
    }
    Ok(out)
}

/// One canonical member of a federated group as this node sees it. Local users
/// keep their plain name; shadow users are unwrapped from `<name>@<node>`.
fn group_member_payloads(
    state: &AppState,
    chat_id: &str,
) -> Result<Vec<federation::GroupMemberPayload>, ApiError> {
    let mut out = Vec::new();
    for key in state.db.chat_member_keys(chat_id)? {
        let remote = state.db.remote_user_row(&key.user_id)?;
        let (node_id, username, display_name, avatar_hash) = match remote {
            Some(row) => (
                row.node_id,
                row.username,
                row.display_name,
                row.avatar_hash.or(key.avatar_hash),
            ),
            None => (
                state.node.node_id(),
                key.username,
                key.display_name,
                key.avatar_hash,
            ),
        };
        let identity_pubkey = match state.db.remote_user_row(&key.user_id)? {
            Some(row) => row.identity_pubkey,
            None => state
                .db
                .user_identity(&key.user_id)?
                .and_then(|row| row.identity_pubkey),
        };
        out.push(federation::GroupMemberPayload {
            node_id,
            username,
            display_name,
            avatar_hash,
            role: key.role.as_str().to_string(),
            devices: key.devices,
            identity_pubkey,
        });
    }
    Ok(out)
}

/// Full canonical state of a federated group, ready for `group.invite`,
/// `group.state_sync`, `group.member_updated` and `group.key_distribution`.
fn group_state_payload(
    state: &AppState,
    chat_id: &str,
    actor_username: &str,
) -> Result<GroupStatePayload, ApiError> {
    let _snapshot = state
        .db
        .group_snapshots
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let row = state
        .db
        .federated_chat_row(chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    let owner_node_id = row
        .owner_node_id
        .clone()
        .unwrap_or_else(|| state.node.node_id());
    let owner_node_name = if owner_node_id == state.node.node_id() {
        state.config.node_name.clone()
    } else {
        state
            .db
            .federation_peer_by_node_id(&owner_node_id)?
            .map(|peer| peer.node_name)
            .unwrap_or_default()
    };
    Ok(GroupStatePayload {
        revision: if owner_node_id == state.node.node_id() {
            state.db.next_group_revision(chat_id, &owner_node_id)?
        } else {
            0 // An admin request carries no authoritative revision.
        },
        chat_id: row.id,
        owner_node_id,
        owner_node_name,
        title: row.title,
        description: row.description.unwrap_or_default(),
        is_channel: row.is_channel,
        comments_enabled: row.comments_enabled,
        created_at: row.created_at,
        key_epoch: row.key_epoch,
        actor_username: actor_username.to_string(),
        members: group_member_payloads(state, chat_id)?,
    })
}

fn enqueue_group_event<T: serde::Serialize>(
    state: &AppState,
    target_node_id: &str,
    event_type: &str,
    payload: &T,
) -> Result<(), ApiError> {
    let payload_json = serde_json::to_string(payload)
        .map_err(|e| ApiError::internal(format!("{event_type}: {e}")))?;
    let now = now_ms();
    state.db.enqueue_federation_event(
        &uuid::Uuid::new_v4().to_string(),
        target_node_id,
        event_type,
        &payload_json,
        now,
        now,
    )?;
    Ok(())
}

/// Resolve `name@node` for a group membership change: policy, profile, device
/// keys and the recipient's first-contact privacy all have to agree before a
/// pending chat is even created.
async fn resolve_remote_group_member(
    state: &Arc<AppState>,
    name: &str,
    node_ref: &str,
) -> Result<(FederationPeer, FederatedUserKeys), ApiError> {
    let peer = resolve_peer(state, node_ref)
        .await
        .map_err(federation_resolve_error)?;
    let keys = federation::lookup_user_keys(state, &peer, name)
        .await
        .map_err(federation_resolve_error)?;
    // A group invitation is a first contact too: honour the recipient's policy
    // instead of giving every node a spam channel into someone's chat list.
    match keys.dm_privacy.as_str() {
        DM_PRIVACY_CONTACTS_ONLY => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "recipient_private",
                "получатель принимает приглашения только от контактов".to_string(),
            ));
        }
        DM_PRIVACY_TRUSTED_NODES if peer.trust_state != federation::TRUST_ALLOWED => {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "recipient_private",
                "получатель принимает приглашения только с доверенных узлов".to_string(),
            ));
        }
        _ => {}
    }
    let remote_seq = keys
        .migration_cert
        .as_ref()
        .map(|cert| cert.migration_seq as i64)
        .unwrap_or(0);
    let shadow = state
        .db
        .ensure_remote_user_with_identity(
            &peer.node_id,
            &keys.username,
            &keys.display_name,
            keys.avatar_hash.as_deref(),
            &peer.node_name,
            &peer.base_url,
            now_ms(),
            keys.identity_pubkey.as_deref(),
            remote_seq,
        )
        .map_err(map_remote_identity_error)?;
    for device in &keys.devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &shadow.id,
                &peer.node_id,
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    Ok((peer, keys))
}

/// Resolve a real or shadow user without changing membership or roles.
fn resolve_group_user(
    state: &AppState,
    member: &federation::GroupMemberPayload,
) -> Result<String, ApiError> {
    let user_id = if member.node_id == state.node.node_id() {
        let user = state
            .db
            .find_user_by_username(&member.username)?
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "group_member_unknown",
                    format!("пользователь {} не найден на этом узле", member.username),
                )
            })?;
        if state.db.remote_node_id_for_user(&user.id)?.is_some() {
            return Err(ApiError::bad_request("некорректный участник группы"));
        }
        user.id
    } else {
        let peer = state.db.federation_peer_by_node_id(&member.node_id)?;
        let (node_name, base_url) = match peer {
            Some(peer) => (peer.node_name, peer.base_url),
            None => (String::new(), String::new()),
        };
        let shadow = state
            .db
            .ensure_remote_user_with_identity(
                &member.node_id,
                &member.username,
                &member.display_name,
                member.avatar_hash.as_deref(),
                &node_name,
                &base_url,
                now_ms(),
                member.identity_pubkey.as_deref(),
                0,
            )
            .map_err(map_remote_identity_error)?;
        for device in &member.devices {
            if let Some(key) = device.public_key.as_deref() {
                state.db.upsert_remote_device(
                    &shadow.id,
                    &member.node_id,
                    &device.device_id,
                    &device.device_name,
                    key,
                )?;
            }
        }
        shadow.id
    };
    Ok(user_id)
}

/// Apply the owner's canonical group state on a member node. Idempotent: the
/// same state may arrive as `group.invite`, `group.state_sync`,
/// `group.member_updated` or `group.key_distribution`.
fn apply_group_state(
    state: &Arc<AppState>,
    payload: &GroupStatePayload,
    new_chat_hint: bool,
) -> Result<(), ApiError> {
    let _snapshot = state
        .db
        .group_snapshots
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let current = state.db.federated_chat_row(&payload.chat_id)?;
    let existed = current.is_some();
    if current
        .as_ref()
        .is_some_and(|row| row.owner_node_id.as_deref() != Some(payload.owner_node_id.as_str()))
    {
        return Err(ApiError::forbidden("группа принадлежит другому узлу"));
    }
    if current
        .as_ref()
        .is_some_and(|row| payload.key_epoch < row.key_epoch)
    {
        return Ok(());
    }
    if let Some((revision, epoch)) = state
        .db
        .group_revision(&payload.chat_id, &payload.owner_node_id)?
    {
        // Legacy owners only advance the epoch. Never downgrade a versioned stream.
        if payload.key_epoch < epoch
            || (revision > 0 && payload.revision <= revision)
            || (payload.revision == 0 && payload.key_epoch <= epoch)
        {
            return Ok(());
        }
    }
    if payload.revision < 0 {
        return Err(ApiError::bad_request("некорректная ревизия группы"));
    }
    if !existed {
        state.db.create_federated_group_chat(
            &payload.chat_id,
            &payload.title,
            payload.is_channel,
            payload.comments_enabled,
            &payload.owner_node_id,
        )?;
    }
    state.db.apply_federated_chat_meta(
        &payload.chat_id,
        &payload.title,
        Some(payload.description.as_str()),
        payload.is_channel,
        payload.comments_enabled,
        payload.key_epoch,
    )?;

    let mut wanted: Vec<String> = Vec::new();
    for member in &payload.members {
        let id = resolve_group_user(state, member)?;
        let role = ChatMemberRole::from_str_opt(&member.role).unwrap_or_default();
        if state.db.is_member(&payload.chat_id, &id)? {
            state.db.set_chat_member_role(&payload.chat_id, &id, role)?;
        } else {
            state
                .db
                .add_chat_member_with_role(&payload.chat_id, &id, role)?;
        }
        if !wanted.contains(&id) {
            wanted.push(id);
        }
    }
    // Anything the owner no longer lists is gone. A local user gets a real
    // `ChatRemoved`; a shadow row is simply dropped.
    for existing in state.db.chat_member_ids(&payload.chat_id)? {
        if !wanted.contains(&existing) {
            state.db.remove_chat_member(&payload.chat_id, &existing)?;
            if state.db.remote_node_id_for_user(&existing)?.is_none() {
                send_chat_removed(state, &payload.chat_id, &existing);
            }
        }
    }

    let local = group_local_members(state, &payload.chat_id)?;
    state.db.finish_group_snapshot(
        &payload.chat_id,
        &payload.owner_node_id,
        payload.revision,
        payload.key_epoch,
        local.is_empty(),
    )?;
    if local.is_empty() {
        return Ok(());
    }

    let keys = state
        .db
        .chat_member_keys(&payload.chat_id)
        .unwrap_or_default();
    for member in &local {
        let Some(chat) = chat_snapshot_for(state, &payload.chat_id, member) else {
            continue;
        };
        let event = if existed || !new_chat_hint {
            ServerEvent::ChatUpdated { chat }
        } else {
            ServerEvent::ChatCreated { chat }
        };
        state.hub.send(member, &event);
        state.hub.send(
            member,
            &ServerEvent::ChatMembersUpdated {
                chat_id: payload.chat_id.clone(),
                members: keys.clone(),
            },
        );
        state.hub.send(
            member,
            &ServerEvent::DeviceKeysUpdated {
                chat_id: payload.chat_id.clone(),
                members: keys.clone(),
            },
        );
    }
    Ok(())
}

/// Recipient-side check of the `dm_privacy` policy for a group invitation.
fn group_invite_privacy_allows(
    state: &AppState,
    user: &UserDto,
    owner_node_id: &str,
) -> Result<(), ApiError> {
    match user.dm_privacy.as_str() {
        DM_PRIVACY_CONTACTS_ONLY => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "recipient_private",
            "получатель принимает приглашения только от контактов".to_string(),
        )),
        DM_PRIVACY_TRUSTED_NODES if owner_node_id != state.node.node_id() => {
            let allowed = state
                .db
                .federation_peer_by_node_id(owner_node_id)?
                .map(|peer| peer.trust_state == federation::TRUST_ALLOWED)
                .unwrap_or(false);
            if allowed {
                Ok(())
            } else {
                Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "recipient_private",
                    "получатель принимает приглашения только с доверенных узлов".to_string(),
                ))
            }
        }
        _ => Ok(()),
    }
}

/// Receiver-side gate for owner state: a local user who is not a member yet is
/// never added against their `dm_privacy`, so a federated group cannot become a
/// spam channel into someone's chat list.
fn handle_group_state_event(
    state: &Arc<AppState>,
    payload: &GroupStatePayload,
    new_chat_hint: bool,
) -> Result<(), ApiError> {
    let existing = state
        .db
        .chat_member_ids(&payload.chat_id)
        .unwrap_or_default();
    for member in &payload.members {
        if member.node_id != state.node.node_id() {
            continue;
        }
        let Some(user) = state.db.find_user_by_username(&member.username)? else {
            continue;
        };
        if existing.contains(&user.id) {
            continue;
        }
        group_invite_privacy_allows(state, &user, &payload.owner_node_id)?;
    }
    apply_group_state(state, payload, new_chat_hint)
}

/// Owner-side `group.leave`: a member's home node asks to remove one local user.
/// The sender may only remove its own user, and the membership generation is
/// bumped so every remaining member re-wraps future keys.
fn handle_group_leave(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupLeavePayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    if payload.owner_node_id != state.node.node_id()
        || state.db.chat_owner_node(&payload.chat_id)?.as_deref()
            != Some(state.node.node_id().as_str())
    {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    let handle = format!("{}@{}", payload.username, sender.node_id);
    let Some(user) = state.db.find_user_by_username(&handle)? else {
        return Ok(());
    };
    if state.db.remote_node_id_for_user(&user.id)?.as_deref() != Some(sender.node_id.as_str()) {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.username.clone()),
        ));
    }
    if !state.db.is_member(&payload.chat_id, &user.id)? {
        return Ok(());
    }
    remove_call_member(state, &payload.chat_id, &user.id)?;
    state.db.bump_chat_key_epoch(&payload.chat_id)?;
    broadcast_group_state(
        state,
        &payload.chat_id,
        &payload.username,
        "removed",
        None,
        &[],
    )?;
    Ok(())
}

/// Build and fan one owner message out to every member node and every local
/// member. `seq` must already be canonical on the owner.
fn fanout_group_message(
    state: &Arc<AppState>,
    chat_id: &str,
    message: &MessageDto,
    media: Option<FederatedMediaRef>,
    media_origin_node_id: Option<String>,
    media_origin_id: Option<String>,
    notify_local: bool,
) -> Result<(), ApiError> {
    let owner = state.node.node_id();
    let sender = state
        .db
        .user_by_id(&message.sender_id)?
        .ok_or_else(|| ApiError::internal("sender vanished"))?;
    let (sender_username, sender_node_id, sender_display_name, sender_avatar_hash) =
        match state.db.remote_user_row(&message.sender_id)? {
            Some(row) => (row.username, row.node_id, row.display_name, row.avatar_hash),
            None => (
                sender.username.clone(),
                owner.clone(),
                sender.display_name.clone(),
                sender.avatar_hash.clone(),
            ),
        };
    let payload = GroupFanoutPayload {
        chat_id: chat_id.to_string(),
        owner_node_id: owner,
        seq: message.seq,
        message_id: message.id.clone(),
        sender_node_id,
        sender_username,
        sender_display_name: sender_display_name.clone(),
        sender_avatar_hash,
        kind: message.kind.as_str().to_string(),
        created_at: message.created_at,
        e2e: message.e2e.clone(),
        body: message.body.clone(),
        reply_to_message_id: message.reply_to_message_id.clone(),
        thread_root_id: message.thread_root_id.clone(),
        media,
        media_origin_node_id,
        media_origin_id,
    };
    for node in group_remote_nodes(state, chat_id)? {
        enqueue_group_event(state, &node, federation::EVENT_GROUP_FANOUT, &payload)?;
    }
    if notify_local {
        notify_group_message(state, chat_id, message, &sender_display_name)?;
    }
    Ok(())
}

fn notify_group_message(
    state: &Arc<AppState>,
    chat_id: &str,
    message: &MessageDto,
    sender_display_name: &str,
) -> Result<(), ApiError> {
    for member in group_local_members(state, chat_id)? {
        state.hub.send(
            &member,
            &ServerEvent::NewMessage {
                message: message.clone(),
                chat: chat_session_chat(state, chat_id, &member),
            },
        );
        if message.kind != MessageKind::System {
            push_offline(
                state,
                &member,
                PushKind::Message,
                chat_id,
                sender_display_name,
            );
            push_web_offline(state, &member, "message", chat_id);
        }
    }
    Ok(())
}

/// A chat snapshot for one local member, or `None` when the chat vanished.
fn chat_session_chat(state: &AppState, chat_id: &str, user_id: &str) -> Option<ChatDto> {
    chat_snapshot_for(state, chat_id, user_id)
}

/// A message sent by a local user in a federated group. The owner assigns the
/// canonical `seq`; a member node queues `group.submit` and stores a local copy
/// that is resequenced when the owner's fanout returns.
fn dispatch_group_message(
    state: &Arc<AppState>,
    chat_id: &str,
    message: &MessageDto,
    notify_local: bool,
) -> Result<(), ApiError> {
    let Some(owner) = state.db.chat_owner_node(chat_id)? else {
        return Ok(());
    };
    let me = state
        .db
        .user_by_id(&message.sender_id)?
        .ok_or_else(|| ApiError::internal("sender vanished"))?;
    let media = match &message.media {
        Some(info) => Some(FederatedMediaRef {
            media_id: info.media_id.clone(),
            kind: info.kind,
            mime: info.mime.clone(),
            size_bytes: info.size_bytes,
            sha256: info.sha256.clone(),
            blake3: state.db.media_blake3(&info.media_id)?,
            width: info.width,
            height: info.height,
            duration_ms: info.duration_ms,
        }),
        None => None,
    };
    if owner == state.node.node_id() {
        // HTTP and local WS already use the sequence assigned at insertion.
        let origin_id = message.media.as_ref().map(|m| m.media_id.clone());
        return fanout_group_message(
            state,
            chat_id,
            message,
            media,
            None,
            origin_id,
            notify_local,
        );
    }
    let envelope = message
        .e2e
        .clone()
        .ok_or_else(|| ApiError::bad_request("группа между узлами требует E2E"))?;
    let devices = state
        .db
        .devices_for_user(&me.id)?
        .into_iter()
        .filter(|device| {
            device
                .public_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        })
        .collect();
    let payload = GroupSubmitPayload {
        chat_id: chat_id.to_string(),
        owner_node_id: owner.clone(),
        sender_node_id: state.node.node_id(),
        sender_username: me.username,
        message_id: message.id.clone(),
        kind: message.kind.as_str().to_string(),
        created_at: message.created_at,
        e2e: envelope,
        reply_to_message_id: message.reply_to_message_id.clone(),
        thread_root_id: message.thread_root_id.clone(),
        devices,
        media: media.clone(),
        media_origin_node_id: Some(state.node.node_id()),
        media_origin_id: media.map(|media| media.media_id),
    };
    enqueue_group_event(state, &owner, federation::EVENT_GROUP_SUBMIT, &payload)
}

/// Owner-side handling of one submitted message: verify the member, assign the
/// canonical seq and fan out. A non-member or a spoofed origin is refused before
/// anything touches the database.
fn handle_group_submit(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupSubmitPayload,
) -> Result<(), ApiError> {
    if payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    if payload.owner_node_id != state.node.node_id() {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    if state.db.chat_owner_node(&payload.chat_id)?.as_deref()
        != Some(payload.owner_node_id.as_str())
    {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    if state.db.chat_crypto_mode(&payload.chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    let handle = format!("{}@{}", payload.sender_username, sender.node_id);
    let member = state.db.find_user_by_username(&handle)?.ok_or_else(|| {
        federation_api_error(federation::FederationError::NotGroupMember(
            payload.sender_username.clone(),
        ))
    })?;
    if state.db.remote_node_id_for_user(&member.id)?.as_deref() != Some(sender.node_id.as_str()) {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    if !state.db.is_member(&payload.chat_id, &member.id)? {
        return Err(federation_api_error(
            federation::FederationError::NotGroupMember(payload.sender_username.clone()),
        ));
    }
    for device in &payload.devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &member.id,
                sender.node_id.as_str(),
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    if state.db.message_by_id(&payload.message_id)?.is_some() {
        return Ok(());
    }
    let kind = MessageKind::from_str_opt(&payload.kind).unwrap_or(MessageKind::Text);
    if !matches!(
        kind,
        MessageKind::Text | MessageKind::Media | MessageKind::Call
    ) {
        return Err(ApiError::bad_request("неподдерживаемый тип сообщения"));
    }
    // A quote may only point inside this group.
    if let Some(reply) = payload.reply_to_message_id.as_deref() {
        match state.db.message_by_id(reply)? {
            Some(row) if row.chat_id == payload.chat_id => {}
            _ => return Err(ApiError::bad_request("цитата вне группы")),
        }
    }
    let remote = state
        .db
        .remote_user_row(&member.id)?
        .ok_or_else(|| ApiError::internal("sender vanished"))?;
    let fanout = GroupFanoutPayload {
        chat_id: payload.chat_id.clone(),
        owner_node_id: payload.owner_node_id.clone(),
        seq: 0, // assigned inside the transaction
        message_id: payload.message_id.clone(),
        sender_node_id: remote.node_id,
        sender_username: remote.username,
        sender_display_name: remote.display_name,
        sender_avatar_hash: remote.avatar_hash,
        kind: kind.as_str().to_string(),
        created_at: payload.created_at,
        e2e: Some(payload.e2e.clone()),
        body: None,
        reply_to_message_id: payload.reply_to_message_id.clone(),
        thread_root_id: payload.thread_root_id.clone(),
        media: payload.media.clone(),
        media_origin_node_id: payload
            .media_origin_node_id
            .clone()
            .or_else(|| Some(sender.node_id.clone())),
        media_origin_id: payload.media_origin_id.clone(),
    };
    if !state
        .db
        .commit_group_submit(&member.id, &fanout, now_ms())?
    {
        return Ok(());
    }
    let message = state
        .db
        .message_by_id(&payload.message_id)?
        .ok_or_else(|| ApiError::internal("сообщение исчезло после вставки"))?;
    notify_group_message(
        state,
        &payload.chat_id,
        &message,
        &fanout.sender_display_name,
    )
}

/// The inbox persists the original JSON, including fields ignored by typed DTOs.
fn validate_federated_envelope(
    event: &FederationEventEnvelope,
    env: &E2eEnvelope,
) -> Result<(), ApiError> {
    if !event.payload["body"].is_null() {
        return Err(ApiError::bad_request(
            "unexpected plaintext in federated message",
        ));
    }
    crate::db::validate_e2e_envelope(env).map_err(ApiError::bad_request)
}

/// Member-side handling of the owner's fanout. `seq` is stored verbatim.
fn handle_group_fanout(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    envelope: &FederationEventEnvelope,
    payload: &GroupFanoutPayload,
) -> Result<bool, ApiError> {
    if payload.owner_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedOwner(payload.owner_node_id.clone()),
        ));
    }
    if state.db.chat_owner_node(&payload.chat_id)?.as_deref()
        != Some(payload.owner_node_id.as_str())
    {
        return Err(ApiError::not_found("группа не найдена"));
    }
    let kind = MessageKind::from_str_opt(&payload.kind)
        .ok_or_else(|| ApiError::bad_request("unsupported message kind"))?;
    if kind == MessageKind::System {
        if payload.media.is_some() || payload.e2e.is_some() {
            return Err(ApiError::bad_request("invalid system event"));
        }
    } else {
        let env = payload
            .e2e
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("нужен e2e-конверт"))?;
        validate_federated_envelope(envelope, env)?;
    }
    let e2e = payload
        .e2e
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| ApiError::bad_request(format!("e2e envelope: {e}")))?;
    let shadow = if payload.sender_node_id == state.node.node_id() {
        state
            .db
            .find_user_by_username(&payload.sender_username)?
            .ok_or_else(|| ApiError::not_found("отправитель не найден"))?
    } else {
        let peer = state
            .db
            .federation_peer_by_node_id(&payload.sender_node_id)?;
        let (node_name, base_url) = match peer {
            Some(peer) => (peer.node_name, peer.base_url),
            None => (String::new(), String::new()),
        };
        state.db.ensure_remote_user(
            &payload.sender_node_id,
            &payload.sender_username,
            &payload.sender_display_name,
            payload.sender_avatar_hash.as_deref(),
            &node_name,
            &base_url,
            now_ms(),
        )?
    };
    if state.db.message_by_id(&payload.message_id)?.is_some() {
        // The origin stored the row before submitting: move it onto the
        // canonical seq and finish.
        return Ok(state.db.insert_incoming_message(
            &sender.node_id,
            envelope,
            &payload.message_id,
            &payload.chat_id,
            &shadow.id,
            kind,
            payload.body.as_deref(),
            None,
            e2e.as_deref(),
            payload.created_at,
            payload.reply_to_message_id.as_deref(),
            payload.thread_root_id.as_deref(),
            Some(payload.seq),
        )?);
    }
    let local_media_id = match (&payload.media, &payload.media_origin_id) {
        (Some(media), Some(origin_id)) => {
            let origin_node = match payload.media_origin_node_id.as_deref() {
                Some(node) => node.to_string(),
                None => sender.node_id.clone(),
            };
            if origin_node == state.node.node_id() {
                // The bytes already exist locally under the origin id.
                state
                    .db
                    .media_id_by_remote(&origin_node, origin_id)
                    .ok()
                    .flatten()
                    .or_else(|| Some(origin_id.clone()))
            } else {
                let media_id = uuid::Uuid::new_v4().to_string();
                let info = MediaInfo {
                    media_id: media_id.clone(),
                    kind: media.kind,
                    mime: media.mime.clone(),
                    size_bytes: media.size_bytes,
                    sha256: media.sha256.clone(),
                    width: media.width,
                    height: media.height,
                    duration_ms: media.duration_ms,
                };
                state.db.insert_remote_media_blob(
                    &info,
                    &payload.message_id,
                    &payload.chat_id,
                    &shadow.id,
                    &origin_node,
                    origin_id,
                    media.blake3.as_deref(),
                    payload.created_at,
                )?;
                Some(media_id)
            }
        }
        _ => None,
    };
    if !state.db.insert_incoming_message(
        &sender.node_id,
        envelope,
        &payload.message_id,
        &payload.chat_id,
        &shadow.id,
        kind,
        payload.body.as_deref(),
        local_media_id.as_deref(),
        e2e.as_deref(),
        payload.created_at,
        payload.reply_to_message_id.as_deref(),
        payload.thread_root_id.as_deref(),
        Some(payload.seq),
    )? {
        return Ok(false);
    }
    let message = state
        .db
        .message_by_id(&payload.message_id)?
        .ok_or_else(|| ApiError::internal("сообщение исчезло после вставки"))?;
    for member in group_local_members(state, &payload.chat_id)? {
        state.hub.send(
            &member,
            &ServerEvent::NewMessage {
                message: message.clone(),
                chat: chat_snapshot_for(state, &payload.chat_id, &member),
            },
        );
        if kind != MessageKind::System {
            push_offline(
                state,
                &member,
                PushKind::Message,
                &payload.chat_id,
                &payload.sender_display_name,
            );
            push_web_offline(state, &member, "message", &payload.chat_id);
        }
    }
    Ok(true)
}

/// Notify every member node about a membership/metadata change. The full owner
/// state travels with every event, so a node that missed one still converges.
fn broadcast_group_state(
    state: &Arc<AppState>,
    chat_id: &str,
    actor_username: &str,
    action: &str,
    member: Option<federation::GroupMemberPayload>,
    extra_nodes: &[String],
) -> Result<(), ApiError> {
    let state_payload = group_state_payload(state, chat_id, actor_username)?;
    let mut nodes = group_remote_nodes(state, chat_id)?;
    for node in extra_nodes {
        if !nodes.contains(node) {
            nodes.push(node.clone());
        }
    }
    let update = federation::GroupMemberUpdatedPayload {
        state: state_payload.clone(),
        action: action.to_string(),
        member,
        role: None,
    };
    for node in &nodes {
        enqueue_group_event(state, node, federation::EVENT_GROUP_MEMBER_UPDATED, &update)?;
        enqueue_group_event(
            state,
            node,
            federation::EVENT_GROUP_KEY_DISTRIBUTION,
            &state_payload,
        )?;
    }
    Ok(())
}

/// A system line inside a federated group, generated by the owner, fanned out to
/// every member node. Member nodes never invent system lines of their own.
fn fanout_group_system(state: &AppState, chat_id: &str, message: &MessageDto) {
    let Ok(Some(owner)) = state.db.chat_owner_node(chat_id) else {
        return;
    };
    if owner != state.node.node_id() {
        return;
    }
    let payload = GroupFanoutPayload {
        chat_id: chat_id.to_string(),
        owner_node_id: owner,
        seq: message.seq,
        message_id: message.id.clone(),
        sender_node_id: state.node.node_id(),
        sender_username: state.config.node_name.clone(),
        sender_display_name: String::new(),
        sender_avatar_hash: None,
        kind: MessageKind::System.as_str().to_string(),
        created_at: message.created_at,
        e2e: None,
        body: message.body.clone(),
        reply_to_message_id: None,
        thread_root_id: None,
        media: None,
        media_origin_node_id: None,
        media_origin_id: None,
    };
    if let Ok(nodes) = group_remote_nodes(state, chat_id) {
        for node in nodes {
            let _ = enqueue_group_event(state, &node, federation::EVENT_GROUP_FANOUT, &payload);
        }
    }
}

/// Apply one message-lifecycle action broadcast by the owner.
fn apply_group_action(
    state: &Arc<AppState>,
    payload: &GroupActionPayload,
    actor_user_id: &str,
) -> Result<(), ApiError> {
    let Some(message_id) = payload.message_id.as_deref() else {
        return Ok(());
    };
    match payload.action.as_str() {
        "edit" => {
            let Some(envelope) = payload.e2e.as_ref() else {
                return Ok(());
            };
            crate::db::validate_e2e_envelope(envelope).map_err(ApiError::bad_request)?;
            let json = serde_json::to_string(envelope)
                .map_err(|e| ApiError::bad_request(format!("e2e envelope: {e}")))?;
            state
                .db
                .edit_message(message_id, &json, payload.edited_at.unwrap_or_else(now_ms))?;
            let message = state
                .db
                .message_by_id(message_id)?
                .ok_or_else(|| ApiError::internal("message vanished after edit"))?;
            for member in group_local_members(state, &payload.chat_id)? {
                state.hub.send(
                    &member,
                    &ServerEvent::MessageEdited {
                        message: message.clone(),
                    },
                );
            }
        }
        "delete" => {
            let deleted_at = state.db.delete_message_for_all(message_id)?;
            let relay = state.relay.clone();
            let stale = message_id.to_string();
            tokio::spawn(async move {
                let _ = tokio::task::spawn_blocking(move || relay.delete_blobs_for_message(&stale))
                    .await;
            });
            for member in group_local_members(state, &payload.chat_id)? {
                state.hub.send(
                    &member,
                    &ServerEvent::MessageDeleted {
                        message_id: message_id.to_string(),
                        chat_id: payload.chat_id.clone(),
                        deleted_by: actor_user_id.to_string(),
                        deleted_at,
                        thread_root_id: None,
                    },
                );
            }
        }
        "reaction" => {
            let Some(emoji) = payload.emoji.as_deref() else {
                return Ok(());
            };
            if !QUICK_REACTIONS.contains(&emoji) {
                return Ok(());
            }
            let reactions = state.db.toggle_reaction(message_id, actor_user_id, emoji)?;
            for member in group_local_members(state, &payload.chat_id)? {
                state.hub.send(
                    &member,
                    &ServerEvent::ReactionUpdated {
                        chat_id: payload.chat_id.clone(),
                        message_id: message_id.to_string(),
                        reactions: reactions.clone(),
                    },
                );
            }
        }
        "read" => {
            let Some(seq) = payload.read_seq else {
                return Ok(());
            };
            if state
                .db
                .mark_chat_read(&payload.chat_id, actor_user_id, seq)?
            {
                for member in group_local_members(state, &payload.chat_id)? {
                    state.hub.send(
                        &member,
                        &ServerEvent::ReadReceiptUpdated {
                            chat_id: payload.chat_id.clone(),
                            user_id: actor_user_id.to_string(),
                            last_read_seq: seq,
                        },
                    );
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Resolve the canonical member a lifecycle action is attributed to, creating a
/// shadow row for a remote actor when necessary.
fn resolve_group_actor(
    state: &AppState,
    chat_id: &str,
    node_id: &str,
    username: &str,
) -> Result<String, ApiError> {
    if state.db.chat_crypto_mode(chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    if node_id == state.node.node_id() {
        let user = state
            .db
            .find_user_by_username(username)?
            .ok_or_else(|| ApiError::not_found("пользователь не найден"))?;
        if !state.db.is_member(chat_id, &user.id)? {
            return Err(federation_api_error(
                federation::FederationError::NotGroupMember(username.to_string()),
            ));
        }
        return Ok(user.id);
    }
    let handle = format!("{username}@{node_id}");
    let user = state.db.find_user_by_username(&handle)?.ok_or_else(|| {
        federation_api_error(federation::FederationError::NotGroupMember(
            username.to_string(),
        ))
    })?;
    if !state.db.is_member(chat_id, &user.id)? {
        return Err(federation_api_error(
            federation::FederationError::NotGroupMember(username.to_string()),
        ));
    }
    Ok(user.id)
}

/// Forward one local lifecycle action to the group owner (member node) or
/// broadcast it to every member node (owner).
fn dispatch_group_action(
    state: &Arc<AppState>,
    payload: GroupActionPayload,
) -> Result<(), ApiError> {
    let Some(owner) = state.db.chat_owner_node(&payload.chat_id)? else {
        return Ok(());
    };
    if owner == state.node.node_id() {
        for node in group_remote_nodes(state, &payload.chat_id)? {
            enqueue_group_event(state, &node, group_action_event(&payload.action), &payload)?;
        }
        Ok(())
    } else {
        enqueue_group_event(state, &owner, group_action_event(&payload.action), &payload)
    }
}

fn group_action_event(action: &str) -> &'static str {
    match action {
        "edit" => federation::EVENT_GROUP_EDIT,
        "delete" => federation::EVENT_GROUP_DELETE,
        "reaction" => federation::EVENT_GROUP_REACTION,
        _ => federation::EVENT_GROUP_READ_RECEIPT,
    }
}

/// Member node → owner: ask for a membership change. The full local state
/// travels along, the owner re-validates the actor before applying the delta.
fn enqueue_group_member_request(
    state: &AppState,
    chat_id: &str,
    me: &UserDto,
    action: &str,
    member: Option<federation::GroupMemberPayload>,
    role: Option<String>,
) -> Result<(), ApiError> {
    let owner = state
        .db
        .chat_owner_node(chat_id)?
        .ok_or_else(|| ApiError::bad_request("это не федеративная группа"))?;
    if owner == state.node.node_id() {
        return Err(ApiError::internal("membership request on the owner node"));
    }
    let state_payload = group_state_payload(state, chat_id, &me.username)?;
    let update = GroupMemberUpdatedPayload {
        state: state_payload,
        action: action.to_string(),
        member,
        role,
    };
    enqueue_group_event(
        state,
        &owner,
        federation::EVENT_GROUP_MEMBER_UPDATED,
        &update,
    )
}

/// Owner-side handling of a member node's membership request. The requester
/// must be an admin of the group on their home node; the owner then performs
/// the change and broadcasts the canonical state to everyone.
fn handle_group_member_request(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupMemberUpdatedPayload,
) -> Result<(), ApiError> {
    let chat_id = payload.state.chat_id.as_str();
    if payload.state.owner_node_id != state.node.node_id()
        || state.db.chat_owner_node(chat_id)?.as_deref() != Some(state.node.node_id().as_str())
    {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    let actor = resolve_group_actor(
        state,
        chat_id,
        &sender.node_id,
        &payload.state.actor_username,
    )?;
    if !state
        .db
        .chat_member_role(chat_id, &actor)?
        .map(|role| role.is_admin())
        .unwrap_or(false)
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "только администратор группы может это сделать".to_string(),
        ));
    }
    match payload.action.as_str() {
        "request_add" => {
            let member = payload
                .member
                .as_ref()
                .ok_or_else(|| ApiError::bad_request("нет участника для добавления"))?;
            let user_id = resolve_group_user(state, member)?;
            if state.db.is_member(chat_id, &user_id)? {
                return Ok(());
            }
            state
                .db
                .add_chat_member_with_role(chat_id, &user_id, ChatMemberRole::Member)?;
            broadcast_chat_state(state, chat_id);
            broadcast_group_state(
                state,
                chat_id,
                &payload.state.actor_username,
                "added",
                Some(member.clone()),
                std::slice::from_ref(&sender.node_id),
            )?;
        }
        "request_remove" => {
            let member = payload
                .member
                .as_ref()
                .ok_or_else(|| ApiError::bad_request("нет участника для удаления"))?;
            let Some(user_id) = resolve_group_member_id(state, member)? else {
                return Ok(());
            };
            if !state.db.is_member(chat_id, &user_id)? {
                return Ok(());
            }
            remove_call_member(state, chat_id, &user_id)?;
            state.db.bump_chat_key_epoch(chat_id)?;
            if state.db.remote_node_id_for_user(&user_id)?.is_none() {
                send_chat_removed(state, chat_id, &user_id);
            }
            broadcast_group_state(
                state,
                chat_id,
                &payload.state.actor_username,
                "removed",
                Some(member.clone()),
                &[sender.node_id.clone(), member.node_id.clone()],
            )?;
        }
        "request_role" => {
            let member = payload
                .member
                .as_ref()
                .ok_or_else(|| ApiError::bad_request("нет участника для смены роли"))?;
            let new_role = payload
                .role
                .as_deref()
                .and_then(ChatMemberRole::from_str_opt)
                .ok_or_else(|| ApiError::bad_request("некорректная роль"))?;
            let Some(user_id) = resolve_group_member_id(state, member)? else {
                return Ok(());
            };
            if !state.db.is_member(chat_id, &user_id)? {
                return Ok(());
            }
            state.db.set_chat_member_role(chat_id, &user_id, new_role)?;
            broadcast_group_state(
                state,
                chat_id,
                &payload.state.actor_username,
                "role",
                Some(member.clone()),
                std::slice::from_ref(&sender.node_id),
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// Canonical member payload of a locally known user (real or shadow).
fn member_payload_for_user(
    state: &AppState,
    chat_id: &str,
    user: &UserDto,
) -> Result<federation::GroupMemberPayload, ApiError> {
    let (node_id, username, identity_pubkey) = match state.db.remote_user_row(&user.id)? {
        Some(row) => (row.node_id, row.username, row.identity_pubkey),
        None => (
            state.node.node_id(),
            user.username.clone(),
            state
                .db
                .user_identity(&user.id)?
                .and_then(|row| row.identity_pubkey),
        ),
    };
    let role = state
        .db
        .chat_member_role(chat_id, &user.id)?
        .unwrap_or_default();
    Ok(federation::GroupMemberPayload {
        node_id,
        username,
        display_name: user.display_name.clone(),
        avatar_hash: user.avatar_hash.clone(),
        role: role.as_str().to_string(),
        devices: state.db.devices_for_user(&user.id)?,
        identity_pubkey,
    })
}

/// Local user id of a canonical member payload, or `None` when neither a real
/// nor a shadow row exists yet.
fn resolve_group_member_id(
    state: &AppState,
    member: &federation::GroupMemberPayload,
) -> Result<Option<String>, ApiError> {
    let name = if member.node_id == state.node.node_id() {
        member.username.clone()
    } else {
        format!("{}@{}", member.username, member.node_id)
    };
    Ok(state.db.find_user_by_username(&name)?.map(|user| user.id))
}

/// Handle a `group.<action>` event. The owner's own broadcasts are applied; a
/// member request is validated and then re-broadcast by the owner.
fn verify_group_action_route(
    state: &AppState,
    sender: &federation::VerifiedSender,
    payload: &GroupActionPayload,
) -> Result<(), ApiError> {
    // The author signs a submission; only the stored owner signs a relay.
    if sender.node_id != payload.owner_node_id && payload.sender_node_id != sender.node_id {
        return Err(federation_api_error(
            federation::FederationError::SpoofedSender(payload.sender_node_id.clone()),
        ));
    }
    if (sender.node_id != payload.owner_node_id && state.node.node_id() != payload.owner_node_id)
        || state.db.chat_owner_node(&payload.chat_id)?.as_deref()
            != Some(payload.owner_node_id.as_str())
    {
        return Err(federation_api_error(
            federation::FederationError::GroupOwnerRequired,
        ));
    }
    Ok(())
}

fn handle_group_action(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    payload: &GroupActionPayload,
) -> Result<(), ApiError> {
    // The origin already applied its own action; do not toggle it twice.
    if sender.node_id == payload.owner_node_id && payload.sender_node_id == state.node.node_id() {
        return Ok(());
    }
    let actor = resolve_group_actor(
        state,
        &payload.chat_id,
        &payload.sender_node_id,
        &payload.sender_username,
    )?;
    apply_group_action(state, payload, &actor)?;
    if sender.node_id == payload.owner_node_id {
        return Ok(());
    }
    for node in group_remote_nodes(state, &payload.chat_id)? {
        enqueue_group_event(state, &node, group_action_event(&payload.action), payload)?;
    }
    Ok(())
}

/// Build a lifecycle action from a local client operation and route it. The
/// caller has already applied the action locally.
#[allow(clippy::too_many_arguments)]
fn dispatch_group_action_event(
    state: &Arc<AppState>,
    me: &UserDto,
    chat_id: &str,
    action: &str,
    message_id: Option<&str>,
    e2e: Option<E2eEnvelope>,
    emoji: Option<&str>,
    read_seq: Option<i64>,
) {
    let Ok(Some(owner)) = state.db.chat_owner_node(chat_id) else {
        return;
    };
    let payload = GroupActionPayload {
        chat_id: chat_id.to_string(),
        owner_node_id: owner,
        sender_node_id: state.node.node_id(),
        sender_username: me.username.clone(),
        action: action.to_string(),
        message_id: message_id.map(str::to_string),
        e2e,
        emoji: emoji.map(str::to_string),
        edited_at: Some(now_ms()),
        read_at: Some(now_ms()),
        read_seq,
    };
    if let Err(e) = dispatch_group_action(state, payload) {
        tracing::warn!("[group] dispatch {action} failed: {}", e.message);
    }
}

/// Split `<username>@<node>` into the plain username and the node reference
/// (domain, base URL or canonical `node_id`). Usernames never contain `@`, so
/// the first one is always the separator.
fn split_remote_handle(raw: &str) -> Option<(String, String)> {
    let raw = crate::db::search_input(raw);
    let (name, node) = raw.split_once('@')?;
    let name = valid_username(name)?;
    let node = node.trim().trim_end_matches('/');
    let node = if node.len() == 32 && node.to_ascii_lowercase().starts_with("svyaz1") {
        node.to_ascii_lowercase()
    } else {
        node.to_owned()
    };
    (!node.is_empty()).then_some((name, node))
}

/// `true` when a node reference points back at this very node, so the caller
/// treats the handle as a local account instead of a peer.
fn node_ref_is_self(state: &AppState, node_ref: &str) -> bool {
    if node_ref == state.node.node_id() {
        return true;
    }
    let Ok(candidate) = federation::normalize_base_url(node_ref) else {
        return false;
    };
    federation::normalize_base_url(&state.advertised_url())
        .map(|own| own == candidate)
        .unwrap_or(false)
}

/// Outbound trust check of an already known peer. `allowlist` only admits
/// explicitly approved nodes; `open` admits `tofu` as well; `blocked` is final.
fn check_peer_trust(
    mode: FederationMode,
    peer: &FederationPeer,
    policy: &federation::FederationPolicy,
) -> Result<(), federation::FederationError> {
    use federation::FederationError as F;
    if peer.trust_state == federation::TRUST_BLOCKED {
        return Err(F::Blocked(peer.node_id.clone()));
    }
    if policy.matches_rule(&peer.node_id, Some(&peer.base_url), "block")
        || (policy.explicitly_configured
            && policy.policy == "allowlist"
            && !policy.matches_rule(&peer.node_id, Some(&peer.base_url), "allow"))
    {
        return Err(F::PolicyBlocked(peer.node_id.clone()));
    }
    match mode {
        FederationMode::Off => Err(F::Disabled),
        FederationMode::Allowlist
            if peer.trust_state != federation::TRUST_ALLOWED
                && !(policy.explicitly_configured
                    && policy.matches_rule(&peer.node_id, Some(&peer.base_url), "allow")) =>
        {
            Err(F::NotAllowed(peer.node_id.clone()))
        }
        _ => Ok(()),
    }
}

/// Resolve a node reference to a pinned peer, discovering it on demand only in
/// `open` mode (the same policy the S2S receiver applies).
async fn resolve_peer(
    state: &Arc<AppState>,
    node_ref: &str,
) -> Result<FederationPeer, federation::FederationError> {
    use federation::FederationError as F;
    let policy = federation::load_policy(state)?;
    let mode = policy.mode(state.config.federation_mode);
    if !mode.enabled() {
        return Err(policy.disabled_error());
    }
    if node_ref.starts_with("svyaz1") {
        let peer = match state.db.federation_peer_by_node_id(node_ref)? {
            Some(peer) => peer,
            // Nothing to discover from a bare node id: the caller must supply
            // the address. In `allowlist` the honest answer is “not approved”.
            None if mode == FederationMode::Allowlist && !policy.explicitly_configured => {
                return Err(F::NotAllowed(node_ref.to_string()));
            }
            None => return Err(F::PeerNotFound(node_ref.to_string())),
        };
        check_peer_trust(mode, &peer, &policy)?;
        return Ok(peer);
    }
    let base_url = federation::normalize_base_url(node_ref)?;
    if let Some(peer) = state.db.federation_peer_by_base_url(&base_url)? {
        check_peer_trust(mode, &peer, &policy)?;
        return Ok(peer);
    }
    match mode {
        FederationMode::Off => Err(F::Disabled),
        FederationMode::Allowlist
            if policy.explicitly_configured
                && policy.matches_rule("", Some(&base_url), "allow") =>
        {
            let discovered = federation::discover(
                &state.federation.http,
                &base_url,
                state.config.federation_allow_private_net,
            )
            .await?;
            if policy.matches_rule(&discovered.node_id, Some(&base_url), "block") {
                return Err(F::PolicyBlocked(discovered.node_id));
            }
            // An allowlisted alias cannot move an existing pin or turn a
            // previously blocked identity back into an approved peer.
            if let Some(pinned) = state.db.federation_peer_by_node_id(&discovered.node_id)? {
                check_peer_trust(mode, &pinned, &policy)?;
                return Ok(pinned);
            }
            let peer = federation::remember_discovered_peer(
                &state.db,
                &discovered,
                federation::TRUST_TOFU,
                now_ms(),
            )?;
            check_peer_trust(mode, &peer, &policy)?;
            Ok(peer)
        }
        FederationMode::Allowlist if policy.explicitly_configured => {
            Err(F::PolicyBlocked(base_url))
        }
        FederationMode::Allowlist => Err(F::NotAllowed(base_url)),
        FederationMode::Open => {
            if policy.matches_rule("", Some(&base_url), "block") {
                return Err(F::PolicyBlocked(base_url));
            }
            let discovered = federation::discover(
                &state.federation.http,
                &base_url,
                state.config.federation_allow_private_net,
            )
            .await?;
            Ok(federation::remember_discovered_peer(
                &state.db,
                &discovered,
                federation::TRUST_TOFU,
                now_ms(),
            )?)
        }
    }
}

/// `GET /api/federation/v1/users/:username/keys` — public profile and E2E
/// keys of one local account, for a verified peer node.
async fn federation_user_keys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(username): Path<String>,
) -> Result<Json<FederatedUserKeys>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    federation::verify_s2s_request(&state, &headers, "GET", &path_and_query, b"")
        .await
        .map_err(federation_api_error)?;
    // Signed opt-in keeps older peers and identity migration on exact lookup.
    let user = if uri.query() == Some("lookup=1") {
        state.db.lookup_local_recipient(&username)?
    } else {
        state.db.find_user_by_username(&username)?
    }
    .ok_or_else(|| {
        federation_api_error(federation::FederationError::UserNotFound(username.clone()))
    })?;
    if state.db.remote_node_id_for_user(&user.id)?.is_some() {
        return Err(federation_api_error(
            federation::FederationError::UserNotFound(username),
        ));
    }
    let devices = state
        .db
        .devices_for_user(&user.id)?
        .into_iter()
        .filter(|device| {
            device
                .public_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        })
        .collect();
    let identity = state.db.user_identity(&user.id)?;
    let identity_pubkey = identity
        .as_ref()
        .and_then(|row| row.identity_pubkey.clone());
    let migration_cert = identity
        .as_ref()
        .and_then(|row| row.migration_cert_json.as_deref())
        .and_then(|raw| serde_json::from_str::<MigrationCert>(raw).ok());
    Ok(Json(FederatedUserKeys {
        node_id: state.node.node_id(),
        node_name: state.config.node_name.clone(),
        username: user.username,
        display_name: user.display_name,
        avatar_hash: user.avatar_hash,
        public_key: user.public_key,
        dm_privacy: user.dm_privacy,
        devices,
        identity_pubkey,
        migration_cert,
    }))
}

/// `GET /api/federation/v1/blobs/:media_id` — bytes of a relay blob that a
/// verified peer needs for a direct chat the two nodes share.
async fn federation_blob(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(media_id): Path<String>,
) -> Result<Response, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    let sender = federation::verify_s2s_request(&state, &headers, "GET", &path_and_query, b"")
        .await
        .map_err(federation_api_error)?;
    let relay = state.relay.clone();
    let node_id = sender.node_id.clone();
    let media = media_id.clone();
    let (bytes, hash) = blocking(move || relay.read_blob_for_node(&media, &node_id)).await?;
    let mut response = (StatusCode::OK, bytes).into_response();
    let out = response.headers_mut();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&hash) {
        out.insert(axum::http::HeaderName::from_static("x-media-blake3"), value);
    }
    Ok(response)
}

/// `POST /api/federation/v1/blobs/:media_id/ack` — the peer stored the blob,
/// so record delivery. The node's retention policy controls removal.
async fn federation_blob_ack(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(media_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    let sender = federation::verify_s2s_request(&state, &headers, "POST", &path_and_query, b"")
        .await
        .map_err(federation_api_error)?;
    let relay = state.relay.clone();
    let node_id = sender.node_id.clone();
    let media = media_id.clone();
    let outcome = blocking(move || relay.ack_node(&media, &node_id)).await?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "deleted": outcome.deleted,
        "remaining": outcome.remaining,
    })))
}

/// `POST /api/federation/users/resolve` — turn `username` or
/// `username@node` into a user this node can chat with, plus its device keys.
async fn federation_resolve_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ResolveUserRequest>,
) -> Result<Json<FederatedUserInfo>, ApiError> {
    let _me = require_user(&state, &headers)?;
    let raw = crate::db::search_input(&req.handle);
    if raw.is_empty() {
        return Err(ApiError::bad_request("укажите никнейм или никнейм@узел"));
    }
    if let Some((name, node_ref)) = split_remote_handle(raw) {
        if !node_ref_is_self(&state, &node_ref) {
            let peer = resolve_peer(&state, &node_ref)
                .await
                .map_err(federation_resolve_error)?;
            let keys = federation::lookup_user_keys(&state, &peer, &name)
                .await
                .map_err(federation_resolve_error)?;
            let name = keys.username.clone();
            let remote_seq = keys
                .migration_cert
                .as_ref()
                .map(|cert| cert.migration_seq as i64)
                .unwrap_or(0);
            let user = state
                .db
                .ensure_remote_user_with_identity(
                    &peer.node_id,
                    &name,
                    &keys.display_name,
                    keys.avatar_hash.as_deref(),
                    &peer.node_name,
                    &peer.base_url,
                    now_ms(),
                    keys.identity_pubkey.as_deref(),
                    remote_seq,
                )
                .map_err(map_remote_identity_error)?;
            for device in &keys.devices {
                if let Some(key) = device.public_key.as_deref() {
                    state.db.upsert_remote_device(
                        &user.id,
                        &peer.node_id,
                        &device.device_id,
                        &device.device_name,
                        key,
                    )?;
                }
            }
            let canonical = format!("{name}@{}", peer.node_id);
            let remote = state.db.remote_user_by_handle(&peer.node_id, &name)?;
            let pinned = remote.as_ref().and_then(|row| row.identity_pubkey.clone());
            let remote_seq = remote.map(|row| row.migration_seq).unwrap_or(0);
            return Ok(Json(FederatedUserInfo {
                local: false,
                user,
                node_id: peer.node_id,
                node_name: peer.node_name,
                base_url: peer.base_url,
                canonical_handle: canonical,
                devices: keys.devices,
                identity_pubkey: pinned.or(keys.identity_pubkey),
                migration_cert: keys.migration_cert,
                migration_seq: remote_seq,
            }));
        }
    }
    // Plain local username (`alice` or `alice@<this node>`).
    let name = split_remote_handle(raw)
        .map(|(name, _)| name)
        .or_else(|| valid_username(raw))
        .ok_or_else(|| ApiError::bad_request("некорректный никнейм"))?;
    let user = state
        .db
        .lookup_local_recipient(&name)?
        .ok_or_else(|| ApiError::not_found(format!("пользователь {name} ещё не входил")))?;
    if state.db.remote_node_id_for_user(&user.id)?.is_some() {
        return Err(ApiError::not_found(format!(
            "пользователь {name} ещё не входил"
        )));
    }
    let devices = state.db.devices_for_user(&user.id)?;
    let node_id = state.node.node_id();
    let canonical = format!("{}@{node_id}", user.username);
    let identity = state.db.user_identity(&user.id)?;
    let identity_pubkey = identity
        .as_ref()
        .and_then(|row| row.identity_pubkey.clone());
    let migration_seq = identity.as_ref().map(|row| row.migration_seq).unwrap_or(0);
    let migration_cert = identity
        .as_ref()
        .and_then(|row| row.migration_cert_json.as_deref())
        .and_then(|raw| serde_json::from_str::<MigrationCert>(raw).ok());
    Ok(Json(FederatedUserInfo {
        local: true,
        user,
        node_id: node_id.clone(),
        node_name: state.config.node_name.clone(),
        base_url: state.advertised_url(),
        canonical_handle: canonical,
        devices,
        identity_pubkey,
        migration_cert,
        migration_seq,
    }))
}

// ---------------------------------------------------------------------------
// Stage 2C: nickname directory, privacy and message requests
// ---------------------------------------------------------------------------

/// Envelope ceiling of the single first-contact message. 400 characters of
/// Cyrillic fit several times over even with per-device wrapped keys.
const REQUEST_ENVELOPE_MAX_BYTES: usize = 16 * 1024;

/// Runtime `directory_public` switch: the value an administrator saved in
/// `node_settings` wins over the environment seed.
fn directory_public(state: &AppState) -> DbResult<bool> {
    // A settings read failure must not produce a signed empty directory.
    Ok(match state.db.node_setting("directory_public")? {
        Some(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => state.config.directory_public,
    })
}

fn request_pending_error() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "request_pending",
        "пока запрос не принят, можно отправить только одно короткое сообщение без медиа и звонков"
            .to_string(),
    )
}

fn recipient_private_error() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "recipient_private",
        "пользователь принимает сообщения только от контактов или доверенных узлов".to_string(),
    )
}

/// `true` while this user's chat is still a message request.
fn chat_request_pending(state: &AppState, chat_id: &str, user_id: &str) -> bool {
    state
        .db
        .request_state(chat_id, user_id)
        .ok()
        .flatten()
        .is_some_and(|current| current != REQUEST_STATE_NONE)
}

/// Enforce the request restrictions on a send attempt.
fn request_send_guard(state: &AppState, chat_id: &str, me: &UserDto) -> Result<(), ApiError> {
    let Some(current) = state.db.request_state(chat_id, &me.id)? else {
        return Ok(());
    };
    match current.as_str() {
        // The recipient may not answer before accepting: that would let a
        // stranger turn a request into a full conversation.
        REQUEST_STATE_INCOMING => Err(request_pending_error()),
        // The initiator gets exactly one introduction.
        REQUEST_STATE_OUTGOING => {
            if state.db.count_chat_messages(chat_id)? > 0 {
                Err(request_pending_error())
            } else {
                Ok(())
            }
        }
        _ => Ok(()),
    }
}

/// The remote account's own policy, checked by the sender's node before a chat
/// is created so the initiator gets a real `recipient_private` error.
fn peer_privacy_allows(
    state: &AppState,
    me: &UserDto,
    peer: &FederationPeer,
    peer_privacy: &str,
    shadow_id: &str,
) -> Result<(), ApiError> {
    match peer_privacy {
        DM_PRIVACY_CONTACTS_ONLY => {
            if state.db.direct_contact_exists(&me.id, shadow_id)? {
                Ok(())
            } else {
                Err(recipient_private_error())
            }
        }
        DM_PRIVACY_TRUSTED_NODES => {
            let trusted = peer.trust_state == federation::TRUST_ALLOWED;
            if trusted || state.db.direct_contact_exists(&me.id, shadow_id)? {
                Ok(())
            } else {
                Err(recipient_private_error())
            }
        }
        _ => Ok(()),
    }
}

/// The recipient's policy, re-checked on the first incoming message so a
/// misbehaving sender cannot bypass it by skipping the client flow.
fn incoming_privacy_allows(
    state: &AppState,
    recipient: &UserDto,
    sender_node_id: &str,
    sender_username: &str,
) -> Result<(), ApiError> {
    if recipient.dm_privacy == DM_PRIVACY_TRUSTED_NODES
        || recipient.dm_privacy == DM_PRIVACY_CONTACTS_ONLY
    {
        let contact = match state
            .db
            .remote_user_by_handle(sender_node_id, sender_username)?
        {
            Some(shadow) => state
                .db
                .direct_contact_exists(&recipient.id, &shadow.user_id)?,
            None => false,
        };
        if contact {
            return Ok(());
        }
        if recipient.dm_privacy == DM_PRIVACY_TRUSTED_NODES {
            let trusted = state
                .db
                .federation_peer_by_node_id(sender_node_id)?
                .map(|peer| peer.trust_state == federation::TRUST_ALLOWED)
                .unwrap_or(false);
            if trusted {
                return Ok(());
            }
        }
        return Err(recipient_private_error());
    }
    Ok(())
}

fn envelope_len(payload: &DmMessagePayload) -> usize {
    serde_json::to_string(&payload.e2e)
        .map(|json| json.len())
        .unwrap_or(usize::MAX)
}

/// Everything a node must reject *before* the event enters the inbox: a
/// duplicate shortcut, the recipient's privacy, first-contact proof of work and
/// the one-message rule. Returning an error here gives the sender a real 403
/// instead of a silently dropped message.
fn validate_incoming_dm(
    state: &AppState,
    sender: &federation::VerifiedSender,
    payload: &DmMessagePayload,
    recipient: &UserDto,
) -> Result<(), ApiError> {
    if state.db.message_by_id(&payload.message_id)?.is_some() {
        return Ok(());
    }
    let kind = MessageKind::from_str_opt(&payload.kind).unwrap_or(MessageKind::Text);
    let sender_handle = format!("{}@{}", payload.sender_username, sender.node_id);
    let recipient_handle = format!("{}@{}", recipient.username, state.node.node_id());
    let canonical_chat_id = federation::federated_chat_id(&sender_handle, &recipient_handle);
    let chat_id = local_federated_chat_id(state, &canonical_chat_id)?;
    let exists = state.db.chat_kind(&chat_id)?.is_some();
    if !exists {
        incoming_privacy_allows(state, recipient, &sender.node_id, &payload.sender_username)?;
        let stamp = payload.pow.as_ref().ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "pow_required",
                "первое сообщение незнакомому собеседнику требует proof-of-work".to_string(),
            )
        })?;
        federation::verify_pow(state, &sender_handle, &recipient_handle, stamp).map_err(
            |error| {
                let reason = match error {
                    federation::FederationError::PowInvalid(reason) => reason,
                    other => other.to_string(),
                };
                ApiError::new(
                    StatusCode::FORBIDDEN,
                    "pow_invalid",
                    format!("proof-of-work отклонён: {reason}"),
                )
            },
        )?;
        // A stranger's first-contact message is a text introduction, never a
        // file or a call card.
        if kind != MessageKind::Text || payload.media.is_some() {
            return Err(request_pending_error());
        }
        if envelope_len(payload) > REQUEST_ENVELOPE_MAX_BYTES {
            return Err(request_pending_error());
        }
        return Ok(());
    }
    if state.db.request_state(&chat_id, &recipient.id)?.as_deref() == Some(REQUEST_STATE_INCOMING) {
        if kind != MessageKind::Text || payload.media.is_some() {
            return Err(request_pending_error());
        }
        if state.db.count_chat_messages(&chat_id)? > 0 {
            return Err(request_pending_error());
        }
        if envelope_len(payload) > REQUEST_ENVELOPE_MAX_BYTES {
            return Err(request_pending_error());
        }
    }
    Ok(())
}

/// `GET /api/federation/v1/directory` — own discoverable accounts (only when
/// this node publishes them) plus every fresh, signature-checked record it has
/// gossiped from peers.
async fn federation_directory(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Result<Json<federation::DirectoryWire>, ApiError> {
    let path_and_query = signed_path_and_query(&uri);
    federation::verify_s2s_request(&state, &headers, "GET", &path_and_query, b"")
        .await
        .map_err(federation_api_error)?;
    let now = now_ms();
    let mut entries: Vec<DirectoryEntry> = Vec::new();
    let mut snapshot_complete = true;
    if directory_public(&state)? {
        let mut users = state.db.discoverable_users(10_001)?;
        snapshot_complete = users.len() <= 10_000;
        users.truncate(10_000);
        for user in users {
            entries.push(federation::directory_entry_for(&state, &user, now));
        }
    }
    for row in state
        .db
        .directory_entries(now, state.config.directory_cache_max.max(1))?
    {
        let migration_cert = row
            .migration_cert
            .as_deref()
            .and_then(|raw| serde_json::from_str::<MigrationCert>(raw).ok());
        entries.push(DirectoryEntry {
            node_id: row.node_id,
            node_name: row.node_name,
            node_public_key: row.node_public_key,
            username: row.username,
            display_name: row.display_name,
            avatar_hash: row.avatar_hash,
            endpoints: row.endpoints,
            updated_at: row.updated_at,
            expires_at: row.expires_at,
            signature: row.signature,
            identity_pubkey: row.identity_pubkey,
            migration_cert,
        });
    }
    let nonce = headers
        .get(federation::HEADER_NONCE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("nonce"))?;
    let snapshot = snapshot_complete.then(|| federation::DirectorySnapshot {
        updated_at: now,
        signature: state.node.sign(&federation::directory_snapshot_payload(
            &entries, now, nonce,
        )),
    });
    Ok(Json(federation::DirectoryWire {
        node_id: state.node.node_id(),
        entries,
        snapshot,
    }))
}

#[derive(Debug, Deserialize)]
struct DirectorySearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/federation/directory/search?q=` — local discoverable accounts and
/// the verified cross-node cache. Two characters minimum, blocked people and
/// blocked nodes never appear.
async fn directory_search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<DirectorySearchQuery>,
) -> Result<Json<Vec<DirectorySearchResult>>, ApiError> {
    let me = require_user(&state, &headers)?;
    let needle = crate::db::search_input(&q.q);
    if needle.chars().count() < 2 {
        return Ok(Json(Vec::new()));
    }
    let limit = q.limit.unwrap_or(20).clamp(1, 50);
    let now = now_ms();
    let _ = state
        .db
        .purge_directory_cache(now, state.config.directory_cache_max);
    let mut out: Vec<DirectorySearchResult> = Vec::new();
    let own_node = state.node.node_id();
    // Use only known peer bindings. Directory searches never contact a typed host.
    let mut local_query = needle.to_owned();
    let mut remote_query = needle.to_owned();
    if let Some((name, node)) = split_remote_handle(needle) {
        if node_ref_is_self(&state, &node) {
            local_query = name;
        } else if let Ok(url) = federation::normalize_base_url(&node) {
            if let Some(peer) = state.db.federation_peer_by_base_url(&url)? {
                remote_query = format!("{name}@{}", peer.node_id);
            }
        }
    }
    for user in state
        .db
        .search_discoverable_users(&local_query, &me.id, limit)?
    {
        out.push(DirectorySearchResult {
            canonical_address: format!("{}@{own_node}", user.username),
            username: user.username,
            display_name: user.display_name,
            node_id: own_node.clone(),
            node_name: state.config.node_name.clone(),
            node_fingerprint: state.node.fingerprint(),
            avatar_hash: user.avatar_hash,
        });
    }
    if federation::enabled(&state) {
        for row in state.db.search_directory(&remote_query, now, limit)? {
            if out
                .iter()
                .any(|entry| entry.canonical_address == row.canonical_address)
            {
                continue;
            }
            if let Ok(Some(peer)) = state.db.federation_peer_by_node_id(&row.node_id) {
                if peer.trust_state == federation::TRUST_BLOCKED {
                    continue;
                }
            }
            if let Ok(Some(shadow)) = state.db.remote_user_by_handle(&row.node_id, &row.username) {
                if state.db.is_blocked(&me.id, &shadow.user_id)?
                    || state.db.is_blocked(&shadow.user_id, &me.id)?
                {
                    continue;
                }
            }
            out.push(DirectorySearchResult {
                username: row.username,
                display_name: row.display_name,
                node_id: row.node_id,
                node_name: row.node_name,
                node_fingerprint: row.node_fingerprint,
                canonical_address: row.canonical_address,
                avatar_hash: row.avatar_hash,
            });
            if out.len() >= limit as usize {
                break;
            }
        }
    }
    Ok(Json(out))
}

/// `GET /api/federation/directory/status` — does this node publish accounts and
/// how many verified peer records are cached.
async fn directory_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<DirectoryStatus>, ApiError> {
    let _me = require_user(&state, &headers)?;
    let enabled = federation::enabled(&state);
    Ok(Json(DirectoryStatus {
        enabled: enabled && directory_public(&state)?,
        cached_entries: if enabled {
            state.db.directory_cache_count(now_ms())?
        } else {
            0
        },
    }))
}

#[derive(Debug, Deserialize)]
struct PowParamsQuery {
    #[serde(default)]
    handle: String,
}

/// `GET /api/federation/pow/params?handle=name@node` — exactly which canonical
/// strings the client must hash and how many zero bits are required.
async fn pow_params(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<PowParamsQuery>,
) -> Result<Json<PowParamsResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    let Some((name, node_ref)) = split_remote_handle(&q.handle) else {
        return Err(ApiError::bad_request(
            "укажите никнейм в виде имя@узел".to_string(),
        ));
    };
    if node_ref_is_self(&state, &node_ref) {
        return Err(ApiError::bad_request(
            "локальному собеседнику proof-of-work не нужен".to_string(),
        ));
    }
    let peer = resolve_peer(&state, &node_ref)
        .await
        .map_err(federation_resolve_error)?;
    let keys = federation::lookup_user_keys(&state, &peer, &name)
        .await
        .map_err(federation_resolve_error)?;
    let sender = state
        .db
        .canonical_user_handle(&me.id, &state.node.node_id())?
        .ok_or_else(|| ApiError::internal("own handle missing"))?;
    Ok(Json(PowParamsResponse {
        sender,
        recipient: format!("{}@{}", keys.username, peer.node_id),
        difficulty_bits: state.config.pow_difficulty_bits,
    }))
}

/// `GET /api/profile/privacy` — the owner's directory and DM policy.
async fn get_privacy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<PrivacySettings>, ApiError> {
    let me = require_user(&state, &headers)?;
    Ok(Json(PrivacySettings {
        discoverable: me.discoverable,
        dm_privacy: me.dm_privacy,
    }))
}

/// `PATCH /api/profile/privacy`.
async fn update_privacy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdatePrivacyRequest>,
) -> Result<Json<PrivacySettings>, ApiError> {
    let me = require_user(&state, &headers)?;
    let dm_privacy = match req.dm_privacy.as_deref() {
        Some(raw) => Some(
            messeger_shared::parse_dm_privacy(raw)
                .ok_or_else(|| ApiError::bad_request("неизвестный режим приёма сообщений"))?,
        ),
        None => None,
    };
    let user = state
        .db
        .update_user_privacy(&me.id, req.discoverable, dm_privacy)?;
    Ok(Json(PrivacySettings {
        discoverable: user.discoverable,
        dm_privacy: user.dm_privacy,
    }))
}

/// Stage 2D: effective media retention (env defaults + `node_settings`).
fn media_retention(state: &AppState) -> Result<crate::relay::RetentionPolicy, ApiError> {
    Ok(state.relay.retention()?)
}

/// `GET /api/admin/node/settings`.
async fn admin_node_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<NodeSettings>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let retention = media_retention(&state)?;
    Ok(Json(NodeSettings {
        directory_public: directory_public(&state)?,
        media_retention_mode: retention.mode.as_str().to_string(),
        media_max_disk_gb: retention.max_disk_gb,
        media_ttl_days: retention.ttl_days,
    }))
}

/// `PATCH /api/admin/node/settings` — toggles take effect immediately.
async fn update_admin_node_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<serde_json::Value>,
) -> Result<Json<NodeSettings>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    policies::validate_limits(
        &data,
        &[
            (
                "media_max_disk_gb",
                1_000_000,
                "Максимум хранилища: целое число от 1 до 1000000 ГБ",
            ),
            (
                "media_ttl_days",
                3650,
                "Срок хранения: от 1 до 3650 целых дней",
            ),
        ],
    )
    .map_err(ApiError::bad_request)?;
    let req: UpdateNodeSettingsRequest = serde_json::from_value(data)
        .map_err(|_| ApiError::bad_request("Некорректные настройки хранилища"))?;
    let mode = req
        .media_retention_mode
        .as_deref()
        .map(|raw| {
            RetentionMode::parse(raw).ok_or_else(|| {
                ApiError::bad_request("Режим хранения: выберите max_disk_gb, ttl_days или forever")
            })
        })
        .transpose()?;
    let now = now_ms();
    if let Some(value) = req.directory_public {
        state
            .db
            .set_node_setting("directory_public", if value { "1" } else { "0" }, now)?;
    }
    if let Some(mode) = mode {
        state
            .db
            .set_node_setting("media_retention_mode", mode.as_str(), now)?;
    }
    if let Some(value) = req.media_max_disk_gb {
        state
            .db
            .set_node_setting("media_max_disk_gb", &value.to_string(), now)?;
    }
    if let Some(value) = req.media_ttl_days {
        state
            .db
            .set_node_setting("media_ttl_days", &value.to_string(), now)?;
    }
    let retention = media_retention(&state)?;
    Ok(Json(NodeSettings {
        directory_public: directory_public(&state)?,
        media_retention_mode: retention.mode.as_str().to_string(),
        media_max_disk_gb: retention.max_disk_gb,
        media_ttl_days: retention.ttl_days,
    }))
}

/// `GET /api/admin/node/network` — honest LAN/UPnP reachability of this node.
///
/// A home node behind a router cannot be reached from mobile data without a
/// port mapping; the admin panel shows exactly that instead of promising a
/// public address it does not have.
async fn admin_node_network(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<crate::network::NetworkStatus>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    state.network.refresh_lan(state.config.port);
    let mut status = state.network.snapshot();
    status.node_id = state.node.node_id();
    Ok(Json(status))
}

/// `GET /api/admin/storage/stats` — how much of the disk the media store uses.
async fn admin_storage_stats(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<StorageStats>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let relay = state.relay.clone();
    let data_dir = state.config.data_dir.clone();
    blocking(move || {
        let mut stats = relay.storage_stats()?;
        stats.data_dir = data_dir_disk_stats(&data_dir);
        Ok(Json(stats))
    })
    .await
}

fn data_dir_disk_stats(path: &FsPath) -> Option<DataDirDiskStats> {
    let fs = fs4::statvfs(path).ok()?;
    disk_space(fs.total_space(), fs.available_space())
}

fn disk_space(total_bytes: u64, free_bytes: u64) -> Option<DataDirDiskStats> {
    if total_bytes == 0 || free_bytes > total_bytes {
        return None;
    }
    let scaled = u128::from(free_bytes) * 100;
    Some(DataDirDiskStats {
        total_bytes,
        free_bytes,
        used_bytes: total_bytes - free_bytes,
        low_space: free_bytes < 2 * 1024 * 1024 * 1024 || scaled < u128::from(total_bytes) * 10,
        critical_space: free_bytes < 512 * 1024 * 1024 || scaled < u128::from(total_bytes) * 5,
    })
}

/// `POST /api/admin/storage/prune` — run one retention sweep right now and
/// report what it removed. The same sweep runs on a timer in the background.
async fn admin_storage_prune(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<StoragePruneResult>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let relay = state.relay.clone();
    let data_dir = state.config.data_dir.clone();
    let (report, stats) = blocking(move || {
        let report = relay.gc()?;
        let mut stats = relay.storage_stats()?;
        stats.data_dir = data_dir_disk_stats(&data_dir);
        Ok((report, stats))
    })
    .await?;
    Ok(Json(StoragePruneResult {
        stats,
        removed_originals: report.evicted_originals as u64,
        removed_previews: report.evicted_previews as u64,
        freed_bytes: report.freed_bytes,
    }))
}

#[cfg(test)]
mod storage_disk_tests {
    use super::disk_space;

    #[test]
    fn storage_disk_thresholds_are_strict_and_use_either_limit() {
        const GB: u64 = 1 << 30;
        for (total, free, low, critical) in [
            (100 * GB, 10 * GB, false, false),
            (100 * GB, 10 * GB - 1, true, false),
            (100 * GB, 5 * GB, true, false),
            (100 * GB, 5 * GB - 1, true, true),
            (4 * GB, 2 * GB, false, false),
            (4 * GB, 2 * GB - 1, true, false),
            (4 * GB, GB / 2, true, false),
            (4 * GB, GB / 2 - 1, true, true),
            (GB, 0, true, true),
        ] {
            let disk = disk_space(total, free).unwrap();
            assert_eq!(disk.used_bytes, total - free);
            assert_eq!((disk.low_space, disk.critical_space), (low, critical));
        }
        assert!(disk_space(0, 0).is_none());
        assert!(disk_space(1, 2).is_none());
    }
}

/// `POST /api/admin/federation/directory/sync` — one manual gossip pass.
async fn admin_directory_sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<federation::DirectorySyncReport>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let federation_policy = federation::load_policy(&state).map_err(federation_api_error)?;
    if !federation_policy
        .mode(state.config.federation_mode)
        .enabled()
    {
        return Err(federation_api_error(federation::FederationError::Disabled));
    }
    Ok(Json(federation::sync_directory(&state).await))
}

/// `POST /api/chats/:id/accept` — leave the «Запросы» folder and unlock the chat
/// for media, calls and unlimited messages.
async fn accept_chat_request(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    if state.db.request_state(&chat_id, &me.id)?.as_deref() != Some(REQUEST_STATE_INCOMING) {
        return Err(ApiError::not_found("chat not found"));
    }
    let Some((shadow_id, _node_id)) = state.db.chat_remote_member(&chat_id)? else {
        return Err(ApiError::bad_request(
            "принять можно только запрос из другого узла".to_string(),
        ));
    };
    state
        .db
        .set_request_state(&chat_id, &me.id, REQUEST_STATE_NONE)?;
    state
        .db
        .set_request_state(&chat_id, &shadow_id, REQUEST_STATE_NONE)?;
    state.db.set_chat_request_pow(&chat_id, None)?;
    if let Some(remote) = state.db.remote_user_row(&shadow_id)? {
        enqueue_dm_decision(
            &state,
            &remote.node_id,
            &me.username,
            &remote.username,
            &chat_id,
            federation::REQUEST_DECISION_ACCEPTED,
        )?;
    }
    broadcast_chat_state(&state, &chat_id);
    let mut chat = chat_snapshot_for(&state, &chat_id, &me.id)
        .ok_or_else(|| ApiError::internal("chat not found after accept"))?;
    decorate_chat(&state, &mut chat);
    Ok(Json(chat))
}

/// `POST /api/chats/:id/decline` — drop the request (optionally block the
/// sender) and tell the initiator's node.
async fn decline_chat_request(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<DeclineRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    if state.db.request_state(&chat_id, &me.id)?.as_deref() != Some(REQUEST_STATE_INCOMING) {
        return Err(ApiError::not_found("chat not found"));
    }
    let Some((shadow_id, _node_id)) = state.db.chat_remote_member(&chat_id)? else {
        return Err(ApiError::bad_request(
            "отклонить можно только запрос из другого узла".to_string(),
        ));
    };
    let remote = state.db.remote_user_row(&shadow_id)?;
    if req.block_user {
        state.db.block_user(&me.id, &shadow_id)?;
    }
    if let Some(remote) = &remote {
        enqueue_dm_decision(
            &state,
            &remote.node_id,
            &me.username,
            &remote.username,
            &chat_id,
            federation::REQUEST_DECISION_DECLINED,
        )?;
    }
    state.db.delete_chat(&chat_id)?;
    send_chat_removed(&state, &chat_id, &me.id);
    Ok(Json(serde_json::json!({
        "ok": true,
        "blocked": req.block_user,
    })))
}

/// Queue one `dm.request_decision` for the initiator's node.
fn enqueue_dm_decision(
    state: &Arc<AppState>,
    target_node_id: &str,
    decider_username: &str,
    initiator_username: &str,
    chat_id: &str,
    decision: &str,
) -> Result<(), ApiError> {
    let payload = DmRequestDecisionPayload {
        sender_node_id: state.node.node_id(),
        sender_username: decider_username.to_string(),
        recipient_username: initiator_username.to_string(),
        chat_id: chat_id.to_string(),
        decision: decision.to_string(),
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ApiError::internal(format!("dm.request_decision: {e}")))?;
    let now = now_ms();
    state.db.enqueue_federation_event(
        &uuid::Uuid::new_v4().to_string(),
        target_node_id,
        federation::EVENT_DM_REQUEST_DECISION,
        &payload_json,
        now,
        now,
    )?;
    Ok(())
}

/// Apply a peer's accept/decline decision on the initiator's node.
fn handle_incoming_decision(
    state: &Arc<AppState>,
    sender_node_id: &str,
    payload: &DmRequestDecisionPayload,
) -> Result<(), ApiError> {
    let Some(initiator) = state
        .db
        .find_user_by_username(&payload.recipient_username)?
    else {
        return Ok(());
    };
    if state.db.remote_node_id_for_user(&initiator.id)?.is_some() {
        return Ok(());
    }
    if state
        .db
        .remote_user_by_handle(sender_node_id, &payload.sender_username)?
        .is_none()
    {
        return Ok(());
    }
    let canonical_chat_id = federation::federated_chat_id(
        &format!("{}@{sender_node_id}", payload.sender_username),
        &format!("{}@{}", payload.recipient_username, state.node.node_id()),
    );
    if payload.chat_id != canonical_chat_id {
        return Ok(());
    }
    let chat_id = local_federated_chat_id(state, &canonical_chat_id)?;
    if state.db.chat_kind(&chat_id)?.is_none() {
        return Ok(());
    }
    match payload.decision.as_str() {
        federation::REQUEST_DECISION_ACCEPTED => {
            if let Some((shadow_id, _)) = state.db.chat_remote_member(&chat_id)? {
                state
                    .db
                    .set_request_state(&chat_id, &shadow_id, REQUEST_STATE_NONE)?;
            }
            state
                .db
                .set_request_state(&chat_id, &initiator.id, REQUEST_STATE_NONE)?;
            state.db.set_chat_request_pow(&chat_id, None)?;
            broadcast_chat_state(state, &chat_id);
        }
        federation::REQUEST_DECISION_DECLINED => {
            state.db.delete_chat(&chat_id)?;
            send_chat_removed(state, &chat_id, &initiator.id);
        }
        _ => {}
    }
    Ok(())
}

/// Bind an incoming `dm.message` to this node: shadow sender + devices, a
/// deterministic shared direct chat, the opaque row itself and live delivery.
fn handle_incoming_dm(
    state: &Arc<AppState>,
    sender: &federation::VerifiedSender,
    envelope: &FederationEventEnvelope,
    payload: &DmMessagePayload,
    recipient: &UserDto,
) -> Result<bool, ApiError> {
    let now = now_ms();
    let kind = MessageKind::from_str_opt(&payload.kind).unwrap_or(MessageKind::Text);
    if !matches!(
        kind,
        MessageKind::Text | MessageKind::Media | MessageKind::Call
    ) {
        return Err(ApiError::bad_request("неподдерживаемый тип сообщения"));
    }
    let peer = state.db.federation_peer_by_node_id(&sender.node_id)?;
    let node_name = peer
        .as_ref()
        .map(|peer| peer.node_name.clone())
        .unwrap_or_default();
    let base_url = peer
        .as_ref()
        .map(|peer| peer.base_url.clone())
        .unwrap_or_default();
    let shadow = state
        .db
        .ensure_remote_user_with_identity(
            &sender.node_id,
            &payload.sender_username,
            &payload.sender_display_name,
            payload.sender_avatar_hash.as_deref(),
            &node_name,
            &base_url,
            now,
            payload.sender_identity_pubkey.as_deref(),
            0,
        )
        .map_err(map_remote_identity_error)?;
    for device in &payload.devices {
        if let Some(key) = device.public_key.as_deref() {
            state.db.upsert_remote_device(
                &shadow.id,
                &sender.node_id,
                &device.device_id,
                &device.device_name,
                key,
            )?;
        }
    }
    let canonical_chat_id = federation::federated_chat_id(
        &format!("{}@{}", payload.sender_username, sender.node_id),
        &format!("{}@{}", recipient.username, state.node.node_id()),
    );
    let chat_id = local_federated_chat_id(state, &canonical_chat_id)?;
    let chat_existed = state.db.chat_kind(&chat_id)?.is_some();
    if state.db.chat_crypto_mode(&chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    state
        .db
        .get_or_create_direct_chat_with_id(&chat_id, &shadow.id, &recipient.id)?;
    // A chat that already exists must still point at this very peer.
    if state.db.chat_remote_node(&chat_id)?.as_deref() != Some(sender.node_id.as_str()) {
        return Err(ApiError::forbidden("переписка принадлежит другому узлу"));
    }
    if state.db.message_by_id(&payload.message_id)?.is_some() {
        return federation::accept_event(state, &sender.node_id, envelope, now_ms())
            .map_err(federation_api_error);
    }
    // First contact: a validated proof of work put the stranger's chat into the
    // recipient's «Запросы» folder with exactly one introduction inside.
    if !chat_existed {
        state
            .db
            .set_request_state(&chat_id, &recipient.id, REQUEST_STATE_INCOMING)?;
        state
            .db
            .set_request_state(&chat_id, &shadow.id, REQUEST_STATE_OUTGOING)?;
    } else if state.db.request_state(&chat_id, &recipient.id)?.as_deref()
        == Some(REQUEST_STATE_OUTGOING)
    {
        // The peer answered the request we sent: their reply is the decision.
        state
            .db
            .set_request_state(&chat_id, &recipient.id, REQUEST_STATE_NONE)?;
        state
            .db
            .set_request_state(&chat_id, &shadow.id, REQUEST_STATE_NONE)?;
        state.db.set_chat_request_pow(&chat_id, None)?;
    }
    let request_pending =
        state.db.request_state(&chat_id, &recipient.id)?.as_deref() == Some(REQUEST_STATE_INCOMING);
    let e2e_json = serde_json::to_string(&payload.e2e)
        .map_err(|e| ApiError::bad_request(format!("e2e envelope: {e}")))?;
    let media_id = match &payload.media {
        Some(media) => {
            let media_id = uuid::Uuid::new_v4().to_string();
            let info = MediaInfo {
                media_id: media_id.clone(),
                kind: media.kind,
                mime: media.mime.clone(),
                size_bytes: media.size_bytes,
                sha256: media.sha256.clone(),
                width: media.width,
                height: media.height,
                duration_ms: media.duration_ms,
            };
            state.db.insert_remote_media_blob(
                &info,
                &payload.message_id,
                &chat_id,
                &shadow.id,
                &sender.node_id,
                &media.media_id,
                media.blake3.as_deref(),
                payload.created_at,
            )?;
            Some(media_id)
        }
        None => None,
    };
    // A quote may only point inside this very chat: never trust a peer to
    // reference a message of another conversation.
    let reply_to = match payload.reply_to_message_id.as_deref() {
        Some(id) => match state.db.message_by_id(id)? {
            Some(row) if row.chat_id == chat_id => Some(id),
            _ => None,
        },
        None => None,
    };
    if !state.db.insert_incoming_message(
        &sender.node_id,
        envelope,
        &payload.message_id,
        &chat_id,
        &shadow.id,
        kind,
        None,
        media_id.as_deref(),
        Some(&e2e_json),
        payload.created_at,
        reply_to,
        None,
        None,
    )? {
        return Ok(false);
    }
    let message = state
        .db
        .message_by_id(&payload.message_id)?
        .ok_or_else(|| ApiError::internal("сообщение исчезло после вставки"))?;
    let chat = chat_snapshot_for(state, &chat_id, &recipient.id);
    state.hub.send(
        &recipient.id,
        &ServerEvent::NewMessage {
            message: message.clone(),
            chat,
        },
    );
    // A message request stays quiet: the chat badge updates over the live
    // socket, but no push, toast or ringtone interrupts the recipient.
    if !request_pending {
        push_offline(
            state,
            &recipient.id,
            PushKind::Message,
            &chat_id,
            &payload.sender_display_name,
        );
        push_web_offline(state, &recipient.id, "message", &chat_id);
    }
    // Delivery receipt back to the sender's node: it proves the message is no
    // longer only in flight (the outbox marks itself delivered anyway).
    enqueue_dm_receipt(
        state,
        &sender.node_id,
        &recipient.username,
        &payload.sender_username,
        &canonical_chat_id,
        "delivered",
        Some(&payload.message_id),
        None,
    )?;
    Ok(true)
}

/// Apply a `dm.receipt` from a peer: `read` moves the shadow member's read
/// position, which is what the peer sees as `✓✓`.
fn handle_incoming_receipt(
    state: &Arc<AppState>,
    sender_node_id: &str,
    payload: &DmReceiptPayload,
) -> Result<(), ApiError> {
    if payload.status != "read" {
        return Ok(());
    }
    let Some(message_id) = payload.message_id.as_deref() else {
        return Ok(());
    };
    let Some(row) = state
        .db
        .remote_user_by_handle(sender_node_id, &payload.sender_username)?
    else {
        return Ok(());
    };
    let Some(recipient) = state
        .db
        .find_user_by_username(&payload.recipient_username)?
    else {
        return Ok(());
    };
    if state.db.remote_node_id_for_user(&recipient.id)?.is_some() {
        return Ok(());
    }
    let canonical_chat_id = federation::federated_chat_id(
        &format!("{}@{sender_node_id}", payload.sender_username),
        &format!("{}@{}", recipient.username, state.node.node_id()),
    );
    if payload.chat_id != canonical_chat_id {
        return Ok(());
    }
    let chat_id = local_federated_chat_id(state, &canonical_chat_id)?;
    let Some(seq) = state.db.message_seq(&chat_id, message_id)? else {
        return Ok(());
    };
    if state.db.mark_chat_read(&chat_id, &row.user_id, seq)? {
        state.hub.send(
            &recipient.id,
            &ServerEvent::ReadReceiptUpdated {
                chat_id,
                user_id: row.user_id,
                last_read_seq: seq,
            },
        );
    }
    Ok(())
}

/// Queue one `dm.receipt` for the node that hosts the other side of the chat.
#[allow(clippy::too_many_arguments)]
fn enqueue_dm_receipt(
    state: &Arc<AppState>,
    target_node_id: &str,
    sender_username: &str,
    recipient_username: &str,
    chat_id: &str,
    status: &str,
    message_id: Option<&str>,
    read_at: Option<i64>,
) -> Result<(), ApiError> {
    let payload = DmReceiptPayload {
        sender_node_id: state.node.node_id(),
        sender_username: sender_username.to_string(),
        recipient_username: recipient_username.to_string(),
        chat_id: chat_id.to_string(),
        status: status.to_string(),
        message_id: message_id.map(str::to_string),
        read_at,
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ApiError::internal(format!("dm.receipt: {e}")))?;
    state.db.enqueue_federation_event(
        &uuid::Uuid::new_v4().to_string(),
        target_node_id,
        federation::EVENT_DM_RECEIPT,
        &payload_json,
        now_ms(),
        now_ms(),
    )?;
    Ok(())
}

/// Build and queue one `dm.message` for the remote side of a federated chat.
/// The server never inspects or rewrites the E2E envelope: it is forwarded
/// byte for byte, and only routing metadata is added.
fn enqueue_dm_message(
    state: &Arc<AppState>,
    me: &UserDto,
    chat_id: &str,
    message: &MessageDto,
    remote: &crate::db::RemoteUserRow,
) -> Result<(), ApiError> {
    let Some(envelope) = message.e2e.clone() else {
        return Err(ApiError::bad_request(
            "переписка с другим узлом требует сквозного шифрования",
        ));
    };
    let devices = state
        .db
        .devices_for_user(&me.id)?
        .into_iter()
        .filter(|device| {
            device
                .public_key
                .as_deref()
                .is_some_and(|key| !key.trim().is_empty())
        })
        .collect();
    let media = match &message.media {
        Some(info) => Some(FederatedMediaRef {
            media_id: info.media_id.clone(),
            kind: info.kind,
            mime: info.mime.clone(),
            size_bytes: info.size_bytes,
            sha256: info.sha256.clone(),
            blake3: state.db.media_blake3(&info.media_id)?,
            width: info.width,
            height: info.height,
            duration_ms: info.duration_ms,
        }),
        None => None,
    };
    let pow = state
        .db
        .chat_request_pow(chat_id)?
        .and_then(|raw| serde_json::from_str::<PowStamp>(&raw).ok());
    let canonical_chat_id = canonical_dm_chat_id(state, &me.username, remote);
    let sender_identity_pubkey = state
        .db
        .user_identity(&me.id)?
        .and_then(|row| row.identity_pubkey);
    let payload = DmMessagePayload {
        sender_node_id: state.node.node_id(),
        sender_username: me.username.clone(),
        sender_display_name: me.display_name.clone(),
        sender_avatar_hash: me.avatar_hash.clone(),
        sender_identity_pubkey,
        recipient_username: remote.username.clone(),
        chat_id: canonical_chat_id,
        message_id: message.id.clone(),
        kind: message.kind.as_str().to_string(),
        created_at: message.created_at,
        e2e: envelope,
        reply_to_message_id: message.reply_to_message_id.clone(),
        devices,
        media,
        pow,
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ApiError::internal(format!("dm.message: {e}")))?;
    state.db.enqueue_federation_event(
        &uuid::Uuid::new_v4().to_string(),
        &remote.node_id,
        federation::EVENT_DM_MESSAGE,
        &payload_json,
        now_ms(),
        now_ms(),
    )?;
    Ok(())
}

#[derive(Deserialize)]
struct DeliveryQuery {
    chat_id: String,
    message_ids: Vec<String>,
}

/// Local sender-only view of the message outbox. No payload, peer errors or
/// administrative details cross the API boundary. No row means unconfirmed.
async fn federation_delivery(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(query): Json<DeliveryQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &query.chat_id, &me.id)?;
    if query.message_ids.len() > 500 {
        return Err(ApiError::bad_request("message_ids: max 500"));
    }
    let states = state
        .db
        .federation_delivery_states(&me.id, &query.chat_id, &query.message_ids)?;
    Ok(Json(
        serde_json::json!({"off": !federation::enabled(&state), "states": states}),
    ))
}

/// `GET /api/admin/federation/status` — policy, own identity and queue depth.
async fn admin_federation_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<federation::FederationStatusResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let outbox = state.db.federation_outbox_stats()?;
    Ok(Json(federation::FederationStatusResponse {
        federation_mode: federation::load_policy(&state)
            .map_err(federation_api_error)?
            .mode(state.config.federation_mode)
            .as_str()
            .to_string(),
        node_id: state.node.node_id(),
        fingerprint: state.node.fingerprint(),
        node_name: state.config.node_name.clone(),
        public_url: state.advertised_url(),
        allow_private_net: state.config.federation_allow_private_net,
        outbox: federation::FederationOutboxStats {
            pending: outbox.pending,
            delivered: outbox.delivered,
            dead: outbox.dead,
        },
    }))
}

/// `GET /api/admin/federation/peers` — every known peer with its trust state.
async fn admin_list_federation_peers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<federation::FederationPeerDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let peers = state.db.federation_peers()?;
    Ok(Json(
        peers
            .iter()
            .map(federation::FederationPeerDto::from)
            .collect(),
    ))
}

/// `POST /api/admin/federation/peers` — discover, verify and approve a peer.
async fn admin_add_federation_peer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<FederationAddPeerRequest>,
) -> Result<Json<federation::FederationPeerDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let federation_policy = federation::load_policy(&state).map_err(federation_api_error)?;
    if !federation_policy
        .mode(state.config.federation_mode)
        .enabled()
    {
        return Err(federation_api_error(federation::FederationError::Disabled));
    }
    let peer = federation::approve_peer(
        &state.db,
        &state.federation.http,
        state.config.federation_allow_private_net,
        &req,
        now_ms(),
    )
    .await
    .map_err(federation_api_error)?;
    info!(
        "[federation] peer {} ({}) approved by {}",
        peer.node_id, peer.fingerprint, me.username
    );
    Ok(Json(federation::FederationPeerDto::from(&peer)))
}

/// `POST /api/admin/federation/peers/:node_id/block` — hard deny.
async fn admin_block_federation_peer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<federation::FederationPeerDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    if !state
        .db
        .set_federation_peer_trust(&node_id, federation::TRUST_BLOCKED, now_ms())?
    {
        return Err(ApiError::not_found("пир не найден"));
    }
    policies::audit(&state.db, &me.id, "federation.peer.block", &node_id)?;
    let peer = state
        .db
        .federation_peer_by_node_id(&node_id)?
        .ok_or_else(|| ApiError::not_found("пир не найден"))?;
    info!("[federation] peer {node_id} blocked by {}", me.username);
    Ok(Json(federation::FederationPeerDto::from(&peer)))
}

/// `DELETE /api/admin/federation/peers/:node_id` — forget the peer entirely.
async fn admin_delete_federation_peer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    if !state.db.delete_federation_peer(&node_id)? {
        return Err(ApiError::not_found("пир не найден"));
    }
    policies::audit(&state.db, &me.id, "federation.peer.remove", &node_id)?;
    info!("[federation] peer {node_id} removed by {}", me.username);
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// `POST /api/admin/federation/peers/:node_id/ping` — live signed round trip.
async fn admin_ping_federation_peer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<federation::FederationPingResult>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let peer = state
        .db
        .federation_peer_by_node_id(&node_id)?
        .ok_or_else(|| ApiError::not_found("пир не найден"))?;
    let result = federation::ping_peer(&state, &peer)
        .await
        .map_err(federation_api_error)?;
    Ok(Json(result))
}

/// `POST /api/admin/federation/peers/:node_id/test-event` — queue `federation.echo`.
async fn admin_test_federation_event(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<federation::FederationQueuedEvent>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let peer = state
        .db
        .federation_peer_by_node_id(&node_id)?
        .ok_or_else(|| ApiError::not_found("пир не найден"))?;
    let queued = federation::queue_test_event(&state, &peer).map_err(federation_api_error)?;
    Ok(Json(queued))
}

/// `POST /api/setup/claim` — redeem the first-run bootstrap token and create the
/// node administrator.
///
/// Closed as soon as an administrator exists: the token is burned atomically
/// together with the account, so a leaked link cannot create a second
/// administrator. Errors are stable: 403 for an unknown/expired token, 410 for
/// an already used one, 409 once the node has an administrator.
async fn setup_claim(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<SetupClaimRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: для настройки узла требуется защищённый протокол v2",
        ));
    }
    setup_claim_impl(state, ip, req, None).await
}

#[derive(serde::Deserialize)]
struct SetupClaimV2Request {
    #[serde(flatten)]
    setup: SetupClaimRequest,
    recovery: recovery::ConfirmedKey,
}

async fn setup_claim_v2(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<SetupClaimV2Request>,
) -> Result<Json<LoginResponse>, ApiError> {
    setup_claim_impl(state, ip, req.setup, Some(req.recovery)).await
}

async fn setup_claim_impl(
    state: Arc<AppState>,
    ip: String,
    req: SetupClaimRequest,
    recovery: Option<recovery::ConfirmedKey>,
) -> Result<Json<LoginResponse>, ApiError> {
    let username = valid_account_username(&req.username)
        .ok_or_else(|| ApiError::bad_request("никнейм: 3–32 символа, латиница/цифры/_-."))?;
    validate_password(&req.password)
        .ok_or_else(|| ApiError::bad_request("пароль должен содержать минимум 8 символов"))?;
    let now = now_ms();
    for key in [format!("setup:ip:{ip}"), "setup:global".to_string()] {
        if let Some(retry) = state.rate.hit(&key, now) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    let token = req.setup_token.trim();
    if token.is_empty() {
        return Err(ApiError::bad_request("нужен токен настройки"));
    }
    // Check the token before spending an Argon2 hash on garbage. The order
    // matters: a reused link answers 410 even after the node is set up, while a
    // fresh token on a configured node answers 409.
    let token_hash = security::sha256_hex(token);
    match state.db.setup_token_problem(&token_hash, now)? {
        Some("setup_token_used") => {
            return Err(ApiError::gone("ссылка настройки уже использована"));
        }
        Some("setup_token_expired") => {
            return Err(ApiError::forbidden("срок действия ссылки настройки истёк"));
        }
        Some(_) => return Err(ApiError::forbidden("ссылка настройки недействительна")),
        None if state.db.has_server_admin()? => {
            return Err(ApiError::conflict("узел уже настроен"));
        }
        None => {}
    }
    if state.db.find_user_by_username(&username)?.is_some() {
        return Err(ApiError::conflict("этот никнейм уже занят"));
    }
    // Validate the optional portable-identity proof before spending an Argon2
    // hash on a malformed request.
    precheck_identity_bind(
        &state,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let recovery = match recovery {
        Some(confirmed) => Some(confirmed.validate(&state).await?),
        None => None,
    };
    let password_hash = state
        .argon
        .hash(req.password)
        .await
        .map_err(ApiError::internal)?;
    let user = state
        .db
        .claim_setup_with_recovery(
            &token_hash,
            &username,
            req.display_name.as_deref(),
            &password_hash,
            req.public_key.as_deref(),
            now_ms(),
            recovery
                .as_ref()
                .map(|(auth_hash, wrapped)| (auth_hash.as_str(), wrapped.as_str())),
        )
        .map_err(|e| match e {
            DbError::Invalid(ref code) => match code.as_str() {
                "already_setup" => ApiError::conflict("узел уже настроен"),
                "username_taken" => ApiError::conflict("этот никнейм уже занят"),
                "setup_token_used" => ApiError::gone("ссылка настройки уже использована"),
                "setup_token_expired" => {
                    ApiError::forbidden("срок действия ссылки настройки истёк")
                }
                _ => ApiError::forbidden("ссылка настройки недействительна"),
            },
            other => ApiError::internal(other.to_string()),
        })?;
    apply_identity_bind(
        &state,
        &user,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let device_name = req.device_name.as_deref().unwrap_or_default();
    let login = start_session(
        &state,
        user,
        req.public_key.as_deref(),
        device_name,
        req.device_id.as_deref().unwrap_or_default(),
        false,
    )?;
    info!(
        "[setup] node claimed by user={} device={} token={}…",
        login.user.username,
        login.device_id,
        &token[..token.len().min(4)]
    );
    // The bootstrap token is burned: rewrite the machine-readable file without
    // it so the desktop wizard cannot offer a dead link. The node itself keeps
    // running, so this is a best-effort refresh, not a reason to fail the claim.
    if let Err(error) = setup::refresh_setup_info_file(&state.config, &state.node, None) {
        tracing::warn!("[setup] cannot refresh setup info file: {error}");
    }
    Ok(Json(login))
}

/// Notify every shared chat that a device was added or revoked. The payload is
/// the fresh member/device snapshot so peers can wrap the next message without
/// an extra request.
fn broadcast_device_keys(state: &AppState, user_id: &str) {
    let chats = state.db.chats_for_user(user_id).unwrap_or_default();
    for chat in chats {
        let members = state.db.chat_member_keys(&chat.id).unwrap_or_default();
        let peers = state.db.chat_member_ids(&chat.id).unwrap_or_default();
        let event = ServerEvent::DeviceKeysUpdated {
            chat_id: chat.id.clone(),
            members,
        };
        for peer in peers {
            state.hub.send(&peer, &event);
        }
    }
}

async fn register(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<Registration>,
) -> Result<Json<LoginResponse>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: для регистрации требуется защищённый протокол v2",
        ));
    }
    register_impl(state, ip, req, None).await
}

#[derive(serde::Deserialize)]
struct RegisterV2Request {
    #[serde(flatten)]
    registration: Registration,
    recovery: recovery::ConfirmedKey,
}

async fn register_v2(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<RegisterV2Request>,
) -> Result<Json<LoginResponse>, ApiError> {
    register_impl(state, ip, req.registration, Some(req.recovery)).await
}

async fn register_impl(
    state: Arc<AppState>,
    ip: String,
    Registration {
        account: req,
        checks,
    }: Registration,
    recovery: Option<recovery::ConfirmedKey>,
) -> Result<Json<LoginResponse>, ApiError> {
    let policies = crate::policies::load(&state.db, &state.config)?;
    if policies.registration_mode == "closed" {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "registration_closed",
            "регистрация на узле закрыта",
        ));
    }
    let username = valid_account_username(&req.username)
        .ok_or_else(|| ApiError::bad_request("никнейм: 3–32 символа, латиница/цифры/_-."))?;
    validate_password(&req.password)
        .ok_or_else(|| ApiError::bad_request("пароль должен содержать минимум 8 символов"))?;
    let legal = crate::policies::legal(&state.db)?;
    let accepted = legal.version > 0
        && req.accepted_legal_version == Some(legal.version)
        && checks == legal.required_checks();
    if legal.require_acceptance && !accepted {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "legal_acceptance_required",
            "подтвердите каждый документ текущей редакции узла; при необходимости обновите клиент",
        ));
    }
    let accepted_legal_version = if accepted { legal.version } else { 0 };
    precheck_identity_bind(
        &state,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let now = now_ms();
    for key in [
        format!("register:user:{}", username.to_ascii_lowercase()),
        format!("register:ip:{ip}"),
    ] {
        if let Some(retry) = state.rate.hit(&key, now) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    if state.db.find_user_by_username(&username)?.is_some() {
        return Err(ApiError::conflict("этот никнейм уже занят"));
    }

    let existing = state.db.count_users()?;
    if !state.config.test_open_bootstrap && (existing == 0 || !state.db.has_server_admin()?) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "setup_required",
            "Сначала создайте администратора по одноразовой ссылке настройки",
        ));
    }
    let bootstrap_open = state.config.test_open_bootstrap && existing == 0;
    if policies
        .max_users
        .is_some_and(|max| existing >= i64::from(max))
    {
        return Err(ApiError::forbidden("достигнут лимит пользователей узла"));
    }
    let invite_required = policies.registration_mode == "invite_only" && !bootstrap_open;
    if policies
        .max_users
        .is_some_and(|max| existing >= i64::from(max))
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "max_users_reached",
            "достигнут лимит пользователей узла",
        ));
    }
    let code = req
        .invite_code
        .as_deref()
        .map(extract_invite_code)
        .filter(|code| !code.is_empty());
    if invite_required {
        let Some(code) = code.as_ref() else {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "invite_required",
                "для регистрации нужен код приглашения",
            ));
        };
        if state.db.invite_problem(code, now_ms())?.is_some() {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "invite_required",
                "код приглашения недействителен, истёк или уже использован",
            ));
        }
    }
    let recovery = match recovery {
        Some(confirmed) => Some(confirmed.validate(&state).await?),
        None => None,
    };
    let mut redeemed_code: Option<String> = None;
    if invite_required {
        let Some(code) = code else {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "invite_required",
                "для регистрации нужен код приглашения",
            ));
        };
        if !state.db.redeem_invite(&code, now_ms())? {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "invite_required",
                "код приглашения недействителен, истёк или уже использован",
            ));
        }
        redeemed_code = Some(code.to_string());
    } else if let Some(code) = code {
        // A voluntarily supplied code still consumes a use.
        if state.db.redeem_invite(&code, now_ms())? {
            redeemed_code = Some(code.to_string());
        }
    }

    let password_hash = state
        .argon
        .hash(req.password)
        .await
        .map_err(ApiError::internal)?;
    let user = state
        .db
        .register_user_limited_with_recovery(
            &username,
            req.display_name.as_deref(),
            &password_hash,
            req.public_key.as_deref(),
            redeemed_code.as_deref(),
            policies.max_users,
            Some(accepted_legal_version),
            state.config.test_open_bootstrap,
            recovery
                .as_ref()
                .map(|(auth_hash, wrapped)| (auth_hash.as_str(), wrapped.as_str())),
        )
        .map_err(|e| match e {
            DbError::Invalid(ref msg) if msg == "setup_required" => {
                ApiError::forbidden("Для первого администратора нужна ссылка настройки")
            }
            DbError::Invalid(ref msg) if msg == "legal_version_mismatch" => {
                ApiError::conflict("обновите документы узла")
            }
            DbError::Invalid(ref msg) if msg == "username_taken" => {
                ApiError::conflict("этот никнейм уже занят")
            }
            DbError::Invalid(ref msg) if msg == "max_users_reached" => ApiError::new(
                StatusCode::FORBIDDEN,
                "max_users_reached",
                "достигнут лимит пользователей узла",
            ),
            other => ApiError::internal(other.to_string()),
        })?;
    apply_identity_bind(
        &state,
        &user,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let device_name = req.device_name.as_deref().unwrap_or_default();
    let login = start_session(
        &state,
        user,
        req.public_key.as_deref(),
        device_name,
        req.device_id.as_deref().unwrap_or_default(),
        false,
    )?;
    // Every fresh account joins the built-in «Объявления узла» feed immediately.
    if state.config.official_channel {
        if let Err(e) = state.db.enroll_in_official_channel(&login.user.id) {
            tracing::warn!(
                "[announcements] enroll failed user={}: {e}",
                login.user.username
            );
        }
        // `OFFICIAL_CHANNEL_ADMINS` is usually configured before the named
        // account exists, so honour it on registration too.
        if state
            .config
            .official_channel_admins
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&login.user.username))
        {
            if let Err(e) = state
                .db
                .grant_official_channel_admins(std::slice::from_ref(&login.user.username))
            {
                tracing::warn!(
                    "[announcements] admin grant failed user={}: {e}",
                    login.user.username
                );
            }
        }
    }
    info!(
        "[auth] register user={} admin={} device={} token={}…",
        login.user.username,
        login.user.is_server_admin,
        login.device_id,
        &login.token[..8]
    );
    Ok(Json(login))
}

/// Create the session, publish the device key and wake peers when a device is
/// new. Shared by password login, 2FA login and both recovery flows.
fn start_session(
    state: &AppState,
    mut user: UserDto,
    public_key: Option<&str>,
    device_name: &str,
    device_id: &str,
    no_device: bool,
) -> Result<LoginResponse, ApiError> {
    if user.public_key.is_none() {
        if let Some(key) = public_key.map(str::trim).filter(|k| !k.is_empty()) {
            state.db.update_public_key(&user.id, key)?;
            user.public_key = Some(key.to_string());
        }
    }
    let (token, session_id) = state.db.create_session(&user.id, device_id, device_name)?;
    let device_id = state
        .db
        .session_device(&session_id)?
        .unwrap_or_else(|| legacy_device_id(&user.id));
    // A service/CLI login is a session without a chat device: it must not show
    // up in `user_devices`, because a device row without a published E2E key
    // would otherwise block every message to users who share a chat with it.
    if !no_device {
        let new_device =
            state
                .db
                .upsert_device(&user.id, &device_id, &session_id, device_name, public_key)?;
        if new_device {
            broadcast_device_keys(state, &user.id);
        }
    }
    enroll_official_channel_admin(state, &user);
    Ok(LoginResponse {
        token,
        user,
        device_id,
    })
}

fn enroll_official_channel_admin(state: &AppState, user: &UserDto) {
    // The node administrator owns the built-in «Объявления узла» channel: it is
    // enrolled and promoted on every entry point (claim, registration, password
    // login, 2FA, recovery), not only on server start.
    let channel_admin = state.config.official_channel
        && (user.is_server_admin || state.config.is_super_admin_username(&user.username));
    if channel_admin {
        if let Err(e) = state.db.enroll_in_official_channel(&user.id) {
            tracing::warn!(
                "[announcements] admin enroll failed user={}: {e}",
                user.username
            );
        }
        if let Err(e) = state
            .db
            .grant_official_channel_admins(std::slice::from_ref(&user.username))
        {
            tracing::warn!(
                "[announcements] admin grant failed user={}: {e}",
                user.username
            );
        }
    }
}

async fn login(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    const WRONG: &str = "Неверный логин или пароль";
    let Some(username) = valid_account_username(&req.username) else {
        // Still burn one Argon2 hash: a malformed nickname must not answer faster
        // than a real one.
        state.argon.dummy_verify(req.password).await;
        return Err(ApiError::unauthorized(WRONG));
    };
    let ip_key = format!("ip:login:{ip}");
    let user_key = format!("user:login:{}", username.to_ascii_lowercase());
    let now = now_ms();
    if let Some(retry) = state
        .attempts
        .blocked(&ip_key, now)
        .or_else(|| state.attempts.blocked(&user_key, now))
    {
        return Err(ApiError::rate_limited(retry));
    }

    let account = state.db.find_account_by_username(&username)?;
    let Some((user, password_hash)) = account else {
        state.argon.dummy_verify(req.password).await;
        return Err(record_login_failure(&state, &ip_key, &user_key, WRONG));
    };
    let Some(password_hash) = password_hash else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "legacy_password_unset",
            "для этого аккаунта ещё не задан пароль — зарегистрируйтесь заново или обратитесь к администратору",
        ));
    };
    let ok = state
        .argon
        .verify(req.password, password_hash)
        .await
        .map_err(ApiError::internal)?;
    if !ok {
        return Err(record_login_failure(&state, &ip_key, &user_key, WRONG));
    }
    if state.db.is_admin_banned(&user.id)? {
        return Err(ApiError::forbidden("account_banned"));
    }
    state.attempts.success(&ip_key);
    state.attempts.success(&user_key);
    precheck_identity_bind(
        &state,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;

    let security = state.db.security_row(&user.id)?;
    if security.totp_enabled {
        let token = security::random_token(32);
        let hash = security::sha256_hex(&token);
        state.db.create_challenge(
            &hash,
            &user.id,
            req.device_name.as_deref().unwrap_or_default(),
            req.device_id.as_deref().unwrap_or_default(),
            req.public_key.as_deref(),
            security::CHALLENGE_TTL_MS,
        )?;
        info!(
            "[auth] login 2fa required user={} device={}",
            user.username,
            req.device_id.as_deref().unwrap_or_default()
        );
        return Ok(Json(
            serde_json::to_value(LoginChallenge {
                requires_2fa: true,
                challenge_token: token,
            })
            .map_err(|e| ApiError::internal(e.to_string()))?,
        ));
    }

    apply_identity_bind(
        &state,
        &user,
        &username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let login = start_session(
        &state,
        user,
        req.public_key.as_deref(),
        req.device_name.as_deref().unwrap_or_default(),
        req.device_id.as_deref().unwrap_or_default(),
        req.no_device,
    )?;
    info!(
        "[auth] login user={} device={} token={}…",
        login.user.username,
        login.device_id,
        &login.token[..8]
    );
    Ok(Json(
        serde_json::to_value(login).map_err(|e| ApiError::internal(e.to_string()))?,
    ))
}

/// Count one failed password check on both ladders and answer 429 when the
/// failure tripped a cooldown (otherwise a generic 401).
fn record_login_failure(state: &AppState, ip_key: &str, user_key: &str, message: &str) -> ApiError {
    let now = now_ms();
    let ip_retry = state.attempts.failure(ip_key, now, AttemptKind::Password);
    let user_retry = state.attempts.failure(user_key, now, AttemptKind::Password);
    match ip_retry.max(user_retry) {
        Some(retry) => ApiError::rate_limited(retry),
        None => ApiError::unauthorized(message),
    }
}

/// Second step of a 2FA login: six-digit TOTP or one of the one-time backup
/// codes. The challenge token is single-use and expires after five minutes.
async fn login_two_factor(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<LoginTwoFactorRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let now = now_ms();
    if let Some(retry) = state.rate.hit(&format!("ip:2fa:{ip}"), now) {
        return Err(ApiError::rate_limited(retry));
    }
    let hash = security::sha256_hex(req.challenge_token.trim());
    let Some(challenge) = state.db.challenge(&hash, now)? else {
        return Err(ApiError::unauthorized(
            "Сессия входа истекла. Войдите заново",
        ));
    };
    let code_key = format!("2fa:{}", challenge.user_id);
    if let Some(retry) = state.attempts.blocked(&code_key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let login_user = state
        .db
        .user_by_id(&challenge.user_id)?
        .ok_or_else(|| ApiError::unauthorized("Аккаунт не найден"))?;

    let factor = match verify_second_factor(&state, &login_user.id, &req.code, now) {
        Ok(factor) => factor,
        Err(reason) => {
            let attempts = state.db.bump_challenge_attempts(&hash)?;
            if attempts >= 5 {
                // Do not let a stolen challenge be ground down: drop it entirely.
                state.db.delete_challenge(&hash)?;
            }
            if let Some(retry) = state.attempts.failure(&code_key, now, AttemptKind::Code) {
                return Err(ApiError::rate_limited(retry));
            }
            return Err(ApiError::unauthorized(reason));
        }
    };
    state.attempts.success(&code_key);
    precheck_identity_bind(
        &state,
        &login_user.username,
        req.identity_pubkey.as_deref(),
        req.identity_bind_timestamp,
        req.identity_bind_signature.as_deref(),
    )?;
    let public_key = req
        .public_key
        .as_deref()
        .or(challenge.public_key.as_deref());
    let device_name = if req.device_name.as_deref().unwrap_or_default().is_empty() {
        challenge.device_name.as_str()
    } else {
        req.device_name.as_deref().unwrap_or_default()
    };
    let device_id = if req.device_id.as_deref().unwrap_or_default().is_empty() {
        challenge.device_id.as_str()
    } else {
        req.device_id.as_deref().unwrap_or_default()
    };
    let session = state
        .db
        .complete_two_factor_login(TwoFactorLogin {
            token_hash: &hash,
            user_id: &login_user.id,
            now,
            second_factor: factor,
            identity_pubkey: req.identity_pubkey.as_deref(),
            public_key,
            device_name,
            device_id,
            no_device: req.no_device,
        })
        .map_err(|error| match error {
            DbError::Invalid(ref msg) if msg == "identity_already_bound" => ApiError::new(
                StatusCode::CONFLICT,
                "identity_already_bound",
                "к аккаунту уже привязан другой ключ личности".to_string(),
            ),
            DbError::Invalid(ref msg) if msg == "challenge_consumed" => {
                ApiError::unauthorized("Сессия входа истекла. Войдите заново")
            }
            DbError::Invalid(ref msg) if msg == "second_factor_used" => {
                ApiError::unauthorized("Этот код уже был использован")
            }
            other => ApiError::from(other),
        })?;
    let mut user = login_user;
    if session.public_key_updated {
        if let Some(key) = public_key.map(str::trim).filter(|key| !key.is_empty()) {
            user.public_key = Some(key.to_string());
        }
    }
    if session.new_device {
        broadcast_device_keys(&state, &user.id);
    }
    enroll_official_channel_admin(&state, &user);
    let login = LoginResponse {
        token: session.token,
        user,
        device_id: session.device_id,
    };
    info!(
        "[auth] login 2fa ok user={} device={} token={}…",
        login.user.username,
        login.device_id,
        &login.token[..8]
    );
    Ok(Json(
        serde_json::to_value(login).map_err(|e| ApiError::internal(e.to_string()))?,
    ))
}

/// Password recovery creates a throwaway device identity; once the client has
/// restored the original one from the escrow (or its personal recovery key) it
/// rebinds the session here so the relay and every peer use the real key.
async fn rebind_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RebindDeviceRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session_id, _current) = require_auth_device(&state, &headers)?;
    let device_id = req.device_id.trim();
    if device_id.is_empty() || device_id.len() > 128 {
        return Err(ApiError::bad_request(
            "некорректный идентификатор устройства",
        ));
    }
    let public_key = req.public_key.trim();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(public_key)
        .map_err(|_| ApiError::bad_request("некорректный ключ устройства"))?;
    if decoded.len() != 32 {
        return Err(ApiError::bad_request("некорректный ключ устройства"));
    }
    let device_name = if req.device_name.trim().is_empty() {
        "Устройство".to_string()
    } else {
        req.device_name.trim().to_string()
    };
    state
        .db
        .rebind_session_device(&user.id, &session_id, device_id, &device_name, public_key)
        .map_err(|e| match e {
            DbError::Invalid(ref msg) if msg == "device belongs to another user" => {
                ApiError::forbidden("это устройство принадлежит другому аккаунту")
            }
            other => ApiError::from(other),
        })?;
    broadcast_device_keys(&state, &user.id);
    info!(
        "[auth] session rebound user={} device={}",
        user.username, device_id
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Verify a TOTP or backup code without spending it. The caller commits the
/// returned proof together with the challenge and the new session.
fn verify_second_factor(
    state: &AppState,
    user_id: &str,
    code: &str,
    now: i64,
) -> Result<SecondFactorProof, &'static str> {
    let security = state
        .db
        .security_row(user_id)
        .map_err(|_| "Ошибка сервера")?;
    if !security.totp_enabled {
        return Err("Двухфакторная защита не включена");
    }
    let digits: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) {
        let sealed = security.totp_secret.as_deref().ok_or("Код неверен")?;
        let raw = state.secrets.open(sealed).ok_or("Код неверен")?;
        let step = security::verify_totp(&raw, &digits, now).ok_or("Код неверен или истёк")?;
        // Anti-replay: a code may be used only once, even inside its window.
        if security.totp_last_step >= step {
            return Err("Этот код уже был использован");
        }
        return Ok(SecondFactorProof::Totp(step));
    }
    let normalized = security::normalize_backup_code(code);
    if normalized.len() < 6 {
        return Err("Код неверен");
    }
    let hash = security::sha256_hex(&normalized);
    if state
        .db
        .has_unused_backup_code(user_id, &hash)
        .map_err(|_| "Ошибка сервера")?
    {
        Ok(SecondFactorProof::BackupCode(hash))
    } else {
        Err("Резервный код неверен или уже использован")
    }
}

/// Verify and spend a second factor for flows that do not issue a session here.
fn check_second_factor(
    state: &AppState,
    user_id: &str,
    code: &str,
    now: i64,
) -> Result<(), &'static str> {
    match verify_second_factor(state, user_id, code, now)? {
        SecondFactorProof::Totp(step) => {
            if state
                .db
                .consume_totp_step(user_id, step)
                .map_err(|_| "Ошибка сервера")?
            {
                Ok(())
            } else {
                Err("Этот код уже был использован")
            }
        }
        SecondFactorProof::BackupCode(hash) => {
            match state.db.take_backup_code(user_id, &hash, now) {
                Ok(true) => Ok(()),
                _ => Err("Резервный код неверен или уже использован"),
            }
        }
    }
}

/// Revoke one session: close its socket, drop the device's pending media acks
/// (unlinking blobs that lose their last recipient) and forget the device key.
fn close_session(state: &AppState, user_id: &str, session_id: &str, reason: &str) -> bool {
    let device = state.db.session_device(session_id).ok().flatten();
    let revoked = state
        .db
        .revoke_session(user_id, session_id)
        .ok()
        .flatten()
        .is_some();
    cleanup_closed_session(state, user_id, session_id, device, reason);
    revoked
}

fn cleanup_closed_session(
    state: &AppState,
    user_id: &str,
    session_id: &str,
    device: Option<String>,
    reason: &str,
) {
    state.hub.revoke_session(
        session_id,
        &ServerEvent::SessionRevoked {
            reason: reason.to_string(),
        },
    );
    if let Some(device) = device.filter(|d| !d.trim().is_empty()) {
        // The installation is leaving: its push token must not outlive the
        // session, otherwise a revoked phone would keep receiving alerts.
        let _ = state.db.delete_push_token(&device);
        // Same for browser push subscriptions of this installation.
        let _ = state.db.delete_web_push_for_device(&device);
        if let Err(e) = state.relay.revoke_device(&device) {
            tracing::warn!("[relay] revoke cleanup failed device={device}: {e}");
        }
        let remaining = state.db.sessions_for_device(&device).unwrap_or(0);
        if remaining == 0 && state.db.remove_device(&device).unwrap_or(false) {
            broadcast_device_keys(state, user_id);
        }
    }
}

async fn logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session_id) = require_auth(&state, &headers)?;
    close_session(&state, &user.id, &session_id, "logout");
    info!(
        "[auth] logout user={} session={}",
        user.username, session_id
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn list_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<SessionInfo>>, ApiError> {
    let (user, session_id) = require_auth(&state, &headers)?;
    Ok(Json(state.db.list_sessions(&user.id, &session_id)?))
}

async fn revoke_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, _) = require_auth(&state, &headers)?;
    if !close_session(&state, &user.id, &session_id, "session_revoked") {
        return Err(ApiError::not_found("сессия не найдена"));
    }
    info!(
        "[auth] revoke session user={} session={session_id}",
        user.username
    );
    Ok(Json(serde_json::json!({ "revoked": session_id })))
}

/// Register the opaque push token of the current installation.
async fn set_push_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PushTokenRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (me, _session, device_id) = require_auth_device(&state, &headers)?;
    let platform = req.platform.trim().to_ascii_lowercase();
    let platform = match platform.as_str() {
        "ios" => "ios".to_string(),
        // `fcm` is the Firebase registration token of an Android install.
        "android" | "fcm" => "android".to_string(),
        _ => {
            return Err(ApiError::bad_request(
                "platform must be ios, android or fcm",
            ));
        }
    };
    let token = req.token.trim();
    if token.is_empty() || token.len() > 4096 {
        return Err(ApiError::bad_request("invalid push token"));
    }
    if device_id.trim().is_empty() {
        return Err(ApiError::internal("session has no device id"));
    }
    state.db.set_push_token_with_language(
        &device_id,
        &me.id,
        &platform,
        token,
        req.sandbox,
        language::preference(&headers),
    )?;
    info!(
        "[push] registered user={} device={} platform={} sandbox={}",
        me.username, device_id, platform, req.sandbox
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Forget this installation's token (also done when its session is revoked).
async fn delete_push_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_me, _session, device_id) = require_auth_device(&state, &headers)?;
    let deleted = state.db.delete_push_token(&device_id)?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

/// Send a blind push to every offline iOS device of one user. Online users
/// already have a live socket, so this only covers the “app is closed” case.
fn push_offline(
    state: &Arc<AppState>,
    user_id: &str,
    kind: PushKind,
    chat_id: &str,
    sender_name: &str,
) {
    let Ok(tokens) = state.db.push_tokens_for_user(user_id) else {
        return;
    };
    // FCM is disabled without a service account. Events omit message bodies
    // but may include IDs and sender or caller names. `callpush` handles calls.
    if kind == PushKind::Message && state.fcm.is_enabled() {
        let android: Vec<_> = tokens
            .iter()
            .filter(|token| token.platform == "android")
            .filter(|token| match token.session_id.as_deref() {
                Some(session) => !state.hub.is_session_online(session),
                None => true,
            })
            .cloned()
            .collect();
        if !android.is_empty() {
            let state = state.clone();
            let data = crate::fcm::message_new_data(chat_id, sender_name, now_ms());
            tokio::spawn(async move {
                let dead = state
                    .fcm
                    .notify_devices(&android, &data, crate::fcm::MESSAGE_TTL_SECS)
                    .await;
                for (device_id, token) in dead {
                    let _ = state.db.delete_push_token_if(&device_id, &token);
                }
            });
        }
    }
    // A user may have several devices; only the ones without a live socket need
    // a push. Online devices already receive the normal WebSocket event.
    let targets: Vec<_> = tokens
        .into_iter()
        .filter(|token| token.platform == "ios")
        .filter(|token| match token.session_id.as_deref() {
            Some(session) => !state.hub.is_session_online(session),
            None => true,
        })
        .collect();
    if targets.is_empty() {
        return;
    }
    let apns = state.apns.clone();
    let chat_id = chat_id.to_string();
    tokio::spawn(async move {
        apns.notify(&targets, kind, &chat_id).await;
    });
}

/// The `applicationServerKey` a browser must pass to `PushManager.subscribe`.
/// Public by design; `enabled = false` means the operator turned Web Push off.
async fn vapid_public_key(State(state): State<Arc<AppState>>) -> Json<VapidPublicKeyResponse> {
    Json(VapidPublicKeyResponse {
        public_key: state.webpush.public_key().unwrap_or_default(),
        enabled: state.webpush.enabled(),
        wake_only: true,
    })
}

/// Store the browser subscription of the current installation. The payload is
/// opaque key material: no text, no filenames, no user identity beyond the
/// authenticated session.
async fn web_push_subscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<WebPushSubscribeRequest>,
) -> Result<Json<WebPushSubscribeResponse>, ApiError> {
    let (me, _session, device_id) = require_auth_device(&state, &headers)?;
    if !state.webpush.enabled() {
        return Err(ApiError::bad_request("Web Push отключён на сервере"));
    }
    let endpoint = req.endpoint.trim();
    if endpoint.len() < 12 || endpoint.len() > 4096 {
        return Err(ApiError::bad_request("invalid push endpoint"));
    }
    let p256dh = req.p256dh.trim();
    let auth = req.auth.trim();
    if !crate::webpush::valid_subscription_keys(p256dh, auth) {
        return Err(ApiError::bad_request("invalid push key material"));
    }
    if device_id.trim().is_empty() {
        return Err(ApiError::internal("session has no device id"));
    }
    if !state.webpush.endpoint_dns_allowed(endpoint).await {
        return Err(ApiError::bad_request("invalid push endpoint"));
    }
    let id = state.db.upsert_web_push_subscription(
        &me.id,
        &device_id,
        endpoint,
        p256dh,
        auth,
        req.wake_only,
    )?;
    info!(
        "[push] web subscription user={} device={} id={}",
        me.username, device_id, id
    );
    Ok(Json(WebPushSubscribeResponse { id }))
}

/// Send a metadata-free wake probe to the current installation's wake-only endpoint.
async fn web_push_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (me, _session, device_id) = require_auth_device(&state, &headers)?;
    if let Some(retry) = state.rate.hit(&format!("push-test:{}", me.id), now_ms()) {
        return Err(ApiError::rate_limited(retry));
    }
    let Some(sub) = state.db.wake_web_push_for_device(&me.id, &device_id)? else {
        return Err(ApiError::bad_request(
            "wake-only Web Push is not registered",
        ));
    };
    let result = state
        .webpush
        .send_wake(&state.db, &sub, crate::webpush::WakeKind::Probe)
        .await;
    if result == crate::webpush::PushOutcome::Gone {
        let _ = state.db.delete_web_push_by_endpoint(&sub.endpoint);
    }
    Ok(Json(
        serde_json::json!({"sent": result == crate::webpush::PushOutcome::Delivered}),
    ))
}

#[derive(Deserialize)]
struct UnsubscribeQuery {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    wake_only: bool,
}

/// Remove one subscription by id, or every subscription of this installation
/// when no id is given (logout / “disable notifications”). Foreign ids look
/// like a missing row, so they cannot be probed.
async fn web_push_unsubscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<UnsubscribeQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (me, _session, device_id) = require_auth_device(&state, &headers)?;
    let deleted = if query.wake_only {
        state
            .db
            .delete_wake_web_push_for_device(&me.id, &device_id)?
    } else {
        match query
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => state.db.delete_web_push_subscription(id, &me.id)?,
            None => {
                state.db.delete_web_push_for_device(&device_id)?;
                true
            }
        }
    };
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

/// Blind Web Push to every browser of one user whose tab has no live socket.
/// Runs detached: a slow push service must never delay the WebSocket echo.
fn push_web_offline(state: &Arc<AppState>, user_id: &str, kind: &str, chat_id: &str) {
    if !state.webpush.enabled() {
        return;
    }
    let Ok(rows) = state.db.web_push_for_user(user_id) else {
        return;
    };
    for row in rows {
        if let Some(session) = row.session_id.as_deref() {
            if state.hub.is_session_online(session) {
                continue;
            }
        }
        let sub = crate::webpush::WebPushSubscription {
            id: row.id,
            endpoint: row.endpoint,
            p256dh: row.p256dh,
            auth: row.auth,
        };
        let payload =
            (!row.wake_only).then(|| crate::webpush::BlindPushPayload::blind(kind, chat_id));
        let state = state.clone();
        tokio::spawn(async move {
            let result = match payload {
                Some(payload) => {
                    state
                        .webpush
                        .send_with(
                            &state.db,
                            &sub,
                            &payload,
                            crate::webpush::SendOptions::MESSAGE,
                        )
                        .await
                }
                None => {
                    state
                        .webpush
                        .send_wake(&state.db, &sub, crate::webpush::WakeKind::Message)
                        .await
                }
            };
            if result == crate::webpush::PushOutcome::Gone {
                let _ = state.db.delete_web_push_by_endpoint(&sub.endpoint);
            }
        });
    }
}

async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    const WRONG: &str = "Неверный текущий пароль";
    let (user, session_id) = require_auth(&state, &headers)?;
    validate_password(&req.new_password)
        .ok_or_else(|| ApiError::bad_request("новый пароль должен содержать минимум 8 символов"))?;
    let now = now_ms();
    let check_key = format!("pw:{}", user.id);
    if let Some(retry) = state.attempts.blocked(&check_key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let Some((_, password_hash)) = state.db.find_account_by_username(&user.username)? else {
        return Err(ApiError::internal("account disappeared"));
    };
    let Some(password_hash) = password_hash else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "legacy_password_unset",
            "для этого аккаунта ещё не задан пароль",
        ));
    };
    let ok = state
        .argon
        .verify(req.current_password, password_hash)
        .await
        .map_err(ApiError::internal)?;
    if !ok {
        if let Some(retry) = state
            .attempts
            .failure(&check_key, now, AttemptKind::Password)
        {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(WRONG));
    }
    state.attempts.success(&check_key);
    let new_hash = state
        .argon
        .hash(req.new_password)
        .await
        .map_err(ApiError::internal)?;
    state.db.set_password_hash(&user.id, &new_hash)?;
    let mut closed = 0usize;
    if req.revoke_other_sessions {
        let ids = state.db.other_session_ids(&user.id, &session_id)?;
        for id in ids {
            if close_session(&state, &user.id, &id, "password_changed") {
                closed += 1;
            }
        }
    }
    info!(
        "[auth] change_password user={} revoked_others={closed}",
        user.username
    );
    Ok(Json(
        serde_json::json!({ "ok": true, "revoked_sessions": closed }),
    ))
}

/// Revoke every session of an account (password reset / recovery).
fn revoke_all_sessions(state: &AppState, user_id: &str) -> usize {
    let ids = state.db.other_session_ids(user_id, "").unwrap_or_default();
    let mut closed = 0;
    for id in ids {
        if close_session(state, user_id, &id, "password_reset") {
            closed += 1;
        }
    }
    closed
}

/// Confirm the caller's current password for a sensitive change.
async fn verify_current_password(
    state: &AppState,
    user: &UserDto,
    password: String,
) -> Result<(), ApiError> {
    const WRONG: &str = "Неверный пароль";
    let key = format!("pw:{}", user.id);
    let now = now_ms();
    if let Some(retry) = state.attempts.blocked(&key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let Some((_, Some(hash))) = state.db.find_account_by_username(&user.username)? else {
        return Err(ApiError::internal("account disappeared"));
    };
    let ok = state
        .argon
        .verify(password, hash)
        .await
        .map_err(ApiError::internal)?;
    if !ok {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Password) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(WRONG));
    }
    state.attempts.success(&key);
    Ok(())
}

// -- password recovery ---------------------------------------------------

/// “An administrator gave me a one-time reset code.” In normal mode the escrowed
/// device identity is still on the server, so the recovered account can read the
/// whole history even on a clean device.
async fn recover_with_admin_code(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<RecoverWithAdminCodeRequest>,
) -> Result<Json<RecoveryResult>, ApiError> {
    const BAD: &str = "Код восстановления недействителен или истёк";
    let now = now_ms();
    if let Some(retry) = state.rate.hit(&format!("ip:recover:{ip}"), now) {
        return Err(ApiError::rate_limited(retry));
    }
    let username = valid_account_username(&req.username)
        .ok_or_else(|| ApiError::bad_request("неверный никнейм"))?;
    validate_password(&req.new_password)
        .ok_or_else(|| ApiError::bad_request("пароль должен содержать минимум 8 символов"))?;
    let key = format!("recover:{}", username.to_ascii_lowercase());
    if let Some(retry) = state.attempts.blocked(&key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let code = security::normalize_recovery_code(&req.code);
    let Some(user) = state.db.find_user_by_username(&username)? else {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(BAD));
    };
    let code_hash = security::sha256_hex(&code);
    if !state.db.take_recovery_code(&user.id, &code_hash, now)? {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(BAD));
    }
    state.attempts.success(&key);

    let new_hash = state
        .argon
        .hash(req.new_password)
        .await
        .map_err(ApiError::internal)?;
    state.db.set_password_hash(&user.id, &new_hash)?;
    let revoked = revoke_all_sessions(&state, &user.id);
    state.db.revoke_recovery_codes(&user.id)?;

    let security = state.db.security_row(&user.id)?;
    let strict = security.backup_mode == RecoveryMode::Strict;
    let identity_backup = if strict {
        None
    } else {
        security
            .identity_backup
            .as_deref()
            .and_then(|sealed| state.secrets.open(sealed))
            .and_then(|raw| serde_json::from_slice::<IdentityBackupDto>(&raw).ok())
    };
    let server_backup_available = identity_backup.is_some();
    let session = start_session(
        &state,
        user.clone(),
        None,
        req.device_name.as_deref().unwrap_or_default(),
        req.device_id.as_deref().unwrap_or_default(),
        // The throwaway identity exists only until `/api/auth/rebind-device`
        // restores the real key; publishing it would briefly block peer sends.
        true,
    )?;
    info!(
        "[auth] recovery by admin code user={} revoked_sessions={revoked} strict={strict}",
        user.username
    );
    Ok(Json(RecoveryResult {
        session,
        wrapped_backup: None,
        identity_backup,
        server_backup_available,
        strict,
    }))
}

/// “I still have my personal recovery key.” The server verifies the key with an
/// Argon2 hash and keeps the ciphertext until the recovering session rebinds.
async fn recover_with_key(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(req): Json<RecoverWithKeyRequest>,
) -> Result<Json<RecoveryResult>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: старый протокол восстановления отключён",
        ));
    }
    const BAD: &str = "Ключ восстановления не подходит";
    let now = now_ms();
    if let Some(retry) = state.rate.hit(&format!("ip:recover-key:{ip}"), now) {
        return Err(ApiError::rate_limited(retry));
    }
    let username = valid_account_username(&req.username)
        .ok_or_else(|| ApiError::bad_request("неверный никнейм"))?;
    validate_password(&req.new_password)
        .ok_or_else(|| ApiError::bad_request("пароль должен содержать минимум 8 символов"))?;
    let key = format!("recover-key:{}", username.to_ascii_lowercase());
    if let Some(retry) = state.attempts.blocked(&key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let Some(user) = state.db.find_user_by_username(&username)? else {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(BAD));
    };
    let security = state.db.security_row(&user.id)?;
    let Some(auth_hash) = security.recovery_auth_hash.clone() else {
        return Err(ApiError::bad_request(
            "для этого аккаунта не выпущен ключ восстановления",
        ));
    };
    let verifier = req.recovery_key_verifier.trim().to_string();
    if verifier.is_empty() || verifier.len() > 512 {
        return Err(ApiError::bad_request("некорректный ключ"));
    }
    let ok = state
        .argon
        .verify(verifier, auth_hash.clone())
        .await
        .map_err(ApiError::internal)?;
    if !ok {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(BAD));
    }
    let previous = security.recovery_session_id.as_deref();
    let password_hash = if previous.is_some() {
        let Some((_, Some(hash))) = state.db.find_account_by_username(&username)? else {
            return Err(ApiError::bad_request(BAD));
        };
        if !state
            .argon
            .verify(req.new_password, hash.clone())
            .await
            .map_err(ApiError::internal)?
        {
            if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Password) {
                return Err(ApiError::rate_limited(retry));
            }
            return Err(ApiError::bad_request(BAD));
        }
        hash
    } else {
        state
            .argon
            .hash(req.new_password)
            .await
            .map_err(ApiError::internal)?
    };
    let attempt = state
        .db
        .begin_key_recovery(&user.id, &auth_hash, previous, &password_hash)?;
    state.attempts.success(&key);
    let revoked = revoke_all_sessions(&state, &user.id);

    let session = start_session(
        &state,
        user.clone(),
        None,
        req.device_name.as_deref().unwrap_or_default(),
        req.device_id.as_deref().unwrap_or_default(),
        // The throwaway identity exists only until `/api/auth/rebind-device`
        // restores the real key; publishing it would briefly block peer sends.
        true,
    )?;
    state
        .db
        .bind_key_recovery(&user.id, &attempt, &session.token)?;
    info!(
        "[auth] recovery by personal key user={} revoked_sessions={revoked}",
        user.username
    );
    Ok(Json(RecoveryResult {
        session,
        wrapped_backup: security.recovery_wrapped,
        identity_backup: None,
        server_backup_available: false,
        strict: security.backup_mode == RecoveryMode::Strict,
    }))
}

// -- 2FA and recovery management ----------------------------------------

async fn security_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<SecurityStatus>, ApiError> {
    let me = require_user(&state, &headers)?;
    let row = state.db.security_row(&me.id)?;
    Ok(Json(SecurityStatus {
        totp_enabled: row.totp_enabled,
        backup_mode: row.backup_mode,
        has_recovery_key: row.recovery_auth_hash.is_some(),
        recovery_key_created_at: row.recovery_created_at,
        backup_codes_left: row.backup_codes_left,
    }))
}

async fn totp_setup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PasswordConfirmRequest>,
) -> Result<Json<TotpSetupResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    let mut raw = [0u8; 20];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
    let secret_base32 = security::base32_encode(&raw);
    // Seal the raw key bytes, not the Base32 text: authenticator apps decode the
    // Base32 secret from the QR code and HMAC the decoded bytes (RFC 6238).
    let sealed = state.secrets.seal(&raw);
    state.db.set_totp_secret(&me.id, &sealed)?;
    info!("[auth] 2fa setup started user={}", me.username);
    Ok(Json(TotpSetupResponse {
        otpauth_url: security::otpauth_url(&secret_base32, &me.username),
        secret_base32,
    }))
}

async fn totp_enable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TotpEnableRequest>,
) -> Result<Json<TotpEnableResponse>, ApiError> {
    const BAD: &str = "Код неверен или истёк. Проверьте время на устройстве";
    let me = require_user(&state, &headers)?;
    let now = now_ms();
    let key = format!("2fa-enable:{}", me.id);
    if let Some(retry) = state.attempts.blocked(&key, now) {
        return Err(ApiError::rate_limited(retry));
    }
    let row = state.db.security_row(&me.id)?;
    let Some(sealed) = row.pending_totp_secret else {
        return Err(ApiError::bad_request("сначала начните настройку 2FA"));
    };
    let raw = state
        .secrets
        .open(&sealed)
        .ok_or_else(|| ApiError::internal("cannot open totp secret"))?;
    let Some(step) = security::verify_totp(&raw, &req.code, now) else {
        if let Some(retry) = state.attempts.failure(&key, now, AttemptKind::Code) {
            return Err(ApiError::rate_limited(retry));
        }
        return Err(ApiError::unauthorized(BAD));
    };
    state.attempts.success(&key);
    let codes: Vec<String> = (0..security::BACKUP_CODE_COUNT)
        .map(|_| security::generate_backup_code())
        .collect();
    let hashes: Vec<String> = codes
        .iter()
        .map(|code| security::sha256_hex(&security::normalize_backup_code(code)))
        .collect();
    if !state.db.enable_totp(&me.id, &sealed, step, &hashes)? {
        return Err(ApiError::bad_request("настройка 2FA изменилась"));
    }
    info!("[auth] 2fa enabled user={}", me.username);
    Ok(Json(TotpEnableResponse {
        backup_codes: codes,
    }))
}

async fn totp_disable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PasswordConfirmRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    state.db.disable_totp(&me.id)?;
    info!("[auth] 2fa disabled user={}", me.username);
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn totp_backup_codes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PasswordConfirmRequest>,
) -> Result<Json<BackupCodesResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    if !state.db.security_row(&me.id)?.totp_enabled {
        return Err(ApiError::bad_request("2FA не включена"));
    }
    let codes: Vec<String> = (0..security::BACKUP_CODE_COUNT)
        .map(|_| security::generate_backup_code())
        .collect();
    let hashes: Vec<String> = codes
        .iter()
        .map(|code| security::sha256_hex(&security::normalize_backup_code(code)))
        .collect();
    state.db.replace_backup_codes(&me.id, &hashes)?;
    info!("[auth] 2fa backup codes regenerated user={}", me.username);
    Ok(Json(BackupCodesResponse {
        backup_codes: codes,
    }))
}

/// Normal mode: hand the escrowed device identity back to a freshly recovered
/// session. Strict mode always answers `null`.
async fn get_identity_backup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Option<IdentityBackupDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    let row = state.db.security_row(&me.id)?;
    if row.backup_mode == RecoveryMode::Strict {
        return Ok(Json(None));
    }
    let Some(sealed) = row.identity_backup else {
        return Ok(Json(None));
    };
    let raw = state.secrets.open(&sealed).unwrap_or_default();
    Ok(Json(serde_json::from_slice(&raw).ok()))
}

/// Normal mode: the first device of an account registers the escrow. Later
/// devices never overwrite it — the oldest identity is the one that unlocks the
/// history that existed before those devices were added.
async fn put_identity_backup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<IdentityBackupRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    let row = state.db.security_row(&me.id)?;
    if row.backup_mode == RecoveryMode::Strict {
        return Err(ApiError::forbidden(
            "включён режим максимальной приватности: серверная копия отключена",
        ));
    }
    if row.identity_backup.is_some() {
        return Ok(Json(
            serde_json::json!({ "stored": false, "existing": true }),
        ));
    }
    let secret = req.identity_secret.trim();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(secret)
        .map_err(|_| ApiError::bad_request("некорректный ключ устройства"))?;
    if decoded.len() != 32 {
        return Err(ApiError::bad_request("некорректный ключ устройства"));
    }
    if req.device_id.trim().is_empty() || req.device_id.len() > 128 {
        return Err(ApiError::bad_request(
            "некорректный идентификатор устройства",
        ));
    }
    let payload = serde_json::json!({
        "device_id": req.device_id.trim(),
        "identity_secret": secret,
    });
    let sealed = state.secrets.seal(payload.to_string().as_bytes());
    if !state.db.set_identity_backup(&me.id, &sealed)? {
        if state.db.security_row(&me.id)?.backup_mode == RecoveryMode::Strict {
            return Err(ApiError::forbidden("серверная копия отключена"));
        }
        return Ok(Json(
            serde_json::json!({ "stored": false, "existing": true }),
        ));
    }
    info!("[auth] identity escrow stored user={}", me.username);
    Ok(Json(
        serde_json::json!({ "stored": true, "existing": false }),
    ))
}

async fn accept_legal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<messeger_shared::AcceptLegalRequest>,
) -> Result<Json<messeger_shared::UserDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let legal = crate::policies::legal(&state.db)?;
    if legal.version == 0 {
        return Err(ApiError::bad_request("на узле нет правовых документов"));
    }
    if req.version != legal.version {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "legal_version_mismatch",
            "версия документов изменилась, обновите страницу",
        ));
    }
    if req.checks != legal.required_checks() {
        return Err(ApiError::bad_request("подтвердите каждый документ узла"));
    }
    if !state.db.accept_legal(&me.id, legal.version)? {
        return Err(ApiError::conflict("обновите документы узла"));
    }
    let updated = state.db.find_user_by_username(&me.username)?.unwrap_or(me);
    Ok(Json(updated))
}

async fn set_recovery_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RecoveryModeRequest>,
) -> Result<Json<SecurityStatus>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: изменение режима восстановления требует защищённый протокол v2",
        ));
    }
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    let mode = if req.strict {
        RecoveryMode::Strict
    } else {
        RecoveryMode::Server
    };
    if req.strict {
        // Turning the server copy off is irreversible for existing data, so it
        // is only allowed once the user holds a working personal recovery key.
        let row = state.db.security_row(&me.id)?;
        if row.recovery_auth_hash.is_none() {
            return Err(ApiError::bad_request(
                "сначала создайте и сохраните ключ восстановления",
            ));
        }
    }
    state.db.set_backup_mode(&me.id, mode)?;
    info!(
        "[auth] backup mode user={} strict={}",
        me.username, req.strict
    );
    security_status(State(state), headers).await
}

async fn set_recovery_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetRecoveryKeyRequest>,
) -> Result<Json<RecoveryKeyInfo>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: ключ восстановления требует защищённый протокол v2",
        ));
    }
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    let verifier = req.auth_verifier.trim();
    let wrapped = req.wrapped_backup.trim();
    if verifier.len() < 16 || verifier.len() > 512 {
        return Err(ApiError::bad_request("некорректный ключ восстановления"));
    }
    if wrapped.is_empty() || wrapped.len() > 1024 * 1024 {
        return Err(ApiError::bad_request("некорректный пакет восстановления"));
    }
    // Hash the client-derived verifier; the raw recovery key never reaches us.
    let auth_hash = state
        .argon
        .hash(verifier.to_string())
        .await
        .map_err(ApiError::internal)?;
    let now = now_ms();
    state
        .db
        .set_recovery_key(&me.id, &auth_hash, wrapped, now)?;
    info!("[auth] recovery key set user={}", me.username);
    Ok(Json(RecoveryKeyInfo { created_at: now }))
}

async fn delete_recovery_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PasswordConfirmRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !state.config.test_open_bootstrap {
        return Err(ApiError::new(
            StatusCode::UPGRADE_REQUIRED,
            "client_update_required",
            "Обновите клиент: ключ восстановления требует защищённый протокол v2",
        ));
    }
    let me = require_user(&state, &headers)?;
    verify_current_password(&state, &me, req.current_password).await?;
    // Deleting the last recovery material while “maximum privacy” is on would
    // make the account permanently unrecoverable, so require the normal mode.
    if state.db.security_row(&me.id)?.backup_mode == RecoveryMode::Strict {
        return Err(ApiError::bad_request(
            "сначала верните обычный режим восстановления",
        ));
    }
    state.db.clear_recovery_key(&me.id)?;
    info!("[auth] recovery key removed user={}", me.username);
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn admin_issue_recovery_code(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<AdminRecoveryCodeResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    if state.db.user_by_id(&user_id)?.is_none() {
        return Err(ApiError::not_found("пользователь не найден"));
    }
    let code = format!(
        "{}-{}",
        security::generate_backup_code(),
        security::generate_backup_code()
    );
    let hash = security::sha256_hex(&security::normalize_recovery_code(&code));
    let expires_at =
        state
            .db
            .create_recovery_code(&user_id, &hash, &me.id, security::RECOVERY_CODE_TTL_MS)?;
    info!(
        "[auth] admin recovery code issued by={} user_id={user_id}",
        me.username
    );
    Ok(Json(AdminRecoveryCodeResponse { code, expires_at }))
}

async fn admin_revoke_recovery_code(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let revoked = state.db.revoke_recovery_codes(&user_id)?;
    info!(
        "[auth] admin recovery codes revoked by={} user_id={user_id} count={revoked}",
        me.username
    );
    Ok(Json(serde_json::json!({ "revoked": revoked })))
}

async fn admin_reset_totp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    if state.db.user_by_id(&user_id)?.is_none() {
        return Err(ApiError::not_found("пользователь не найден"));
    }
    state.db.disable_totp(&user_id)?;
    info!(
        "[auth] admin 2fa reset by={} user_id={user_id}",
        me.username
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Accepts a bare code, `svyaz-node://invite/CODE`, the shared
/// `svyaz://invite/CODE`, the legacy `messeger://invite/CODE` or a plain
/// `https://host/invite/CODE` landing link. Every form contains `/invite/`, so
/// one substring cut covers them all.
fn extract_invite_code(raw: &str) -> String {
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

/// Fill the shareable browser link and app deep link for an invite.
fn fill_invite_links(state: &AppState, invite: &mut InviteCodeInfo) {
    let base = state.advertised_url();
    invite.invite_url = format!("{base}/invite/{}", invite.code);
    invite.deep_link = format!(
        "{}://invite/{}",
        messeger_shared::DEEP_LINK_SCHEME,
        invite.code
    );
    if base.contains("/bridge/") {
        invite.deep_link.push_str("?url=");
        invite.deep_link.push_str(&base);
    }
}

fn html_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn create_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateInviteRequest>,
) -> Result<Json<InviteCodeInfo>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let max_uses = req.max_uses.unwrap_or(1).clamp(1, 1000);
    let expires_at = req
        .ttl_hours
        .filter(|hours| *hours > 0)
        .map(|hours| now_ms() + hours.saturating_mul(3_600_000));
    let label = req.label.as_deref().unwrap_or("").trim().to_string();
    let mut code = String::new();
    for _ in 0..8 {
        let candidate = uuid::Uuid::new_v4().simple().to_string()[..8].to_uppercase();
        if state
            .db
            .list_invites()?
            .iter()
            .all(|invite| invite.code != candidate)
        {
            code = candidate;
            break;
        }
    }
    if code.is_empty() {
        return Err(ApiError::internal("не удалось сгенерировать код"));
    }
    let mut invite = state
        .db
        .create_invite(&code, Some(&me.id), max_uses, expires_at, &label)?;
    fill_invite_links(&state, &mut invite);
    info!("[auth] invite created by={}", me.username);
    policies::audit(&state.db, &me.id, "invite.create", "invite")?;
    Ok(Json(invite))
}

async fn list_invites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<InviteCodeInfo>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let mut invites = state.db.list_invites()?;
    for invite in &mut invites {
        fill_invite_links(&state, invite);
    }
    Ok(Json(invites))
}

async fn revoke_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let code = extract_invite_code(&code);
    if !state.db.revoke_invite(&code)? {
        return Err(ApiError::not_found("приглашение не найдено"));
    }
    policies::audit(&state.db, &me.id, "invite.revoke", "invite")?;
    info!("[auth] invite revoked by={} code={code}", me.username);
    Ok(Json(serde_json::json!({ "revoked": true })))
}

async fn list_my_devices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<messeger_shared::ChatMemberDevice>>, ApiError> {
    let me = require_user(&state, &headers)?;
    // Settings must see every device, including old/service rows that never
    // published an E2E key (they are marked in the UI and can be removed there).
    // Chat recipients use `chat_member_keys`, which filters keyless rows out.
    Ok(Json(state.db.devices_for_user(&me.id)?))
}

/// Repair a device key that failed to publish during login/restore. The server
/// trusts the session's device id; the key must still be a real X25519 point.
async fn publish_device_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PublishDeviceKeyRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session_id, device_id) = require_auth_device(&state, &headers)?;
    let public_key = req.public_key.trim();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(public_key)
        .map_err(|_| ApiError::bad_request("некорректный ключ устройства"))?;
    if decoded.len() != 32 {
        return Err(ApiError::bad_request("некорректный ключ устройства"));
    }
    let device_name = state
        .db
        .session_device_name(&session_id)?
        .unwrap_or_default();
    let changed =
        state
            .db
            .publish_device_key(&user.id, &device_id, &session_id, &device_name, public_key)?;
    if user.public_key.is_none() {
        state.db.update_public_key(&user.id, public_key)?;
    }
    if changed {
        broadcast_device_keys(&state, &user.id);
    }
    info!(
        "[auth] device key published user={} device={device_id} repaired={changed}",
        user.username
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn list_admin_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<AdminUserDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    Ok(Json(state.db.admin_users()?))
}

async fn admin_ban_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = require_user(&state, &headers)?;
    require_server_admin(&actor)?;
    if actor.id == user_id {
        return Err(ApiError::bad_request("cannot ban the active administrator"));
    }
    if !state.db.admin_ban_user(&user_id, &actor.id, now_ms())? {
        return Err(ApiError::not_found("user not found"));
    }
    state.hub.revoke_user_except(
        &user_id,
        "",
        &ServerEvent::SessionRevoked {
            reason: "user_banned".into(),
        },
    );
    policies::audit(&state.db, &actor.id, "user.ban", &user_id)?;
    Ok(Json(serde_json::json!({"banned": user_id})))
}

async fn admin_unban_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let actor = require_user(&state, &headers)?;
    require_server_admin(&actor)?;
    if !state.db.admin_unban_user(&user_id)? {
        return Err(ApiError::not_found("ban not found"));
    }
    policies::audit(&state.db, &actor.id, "user.unban", &user_id)?;
    Ok(Json(serde_json::json!({"unbanned": user_id})))
}

// ---------------------------------------------------------------------------
// «Жалобы и предложения»
// ---------------------------------------------------------------------------

fn clip_optional(value: Option<String>, max_chars: usize) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|v| v.chars().take(max_chars).collect())
}

/// Keep the newest part of a long log (the end is what explains the bug).
fn clip_logs(value: Option<String>) -> Option<String> {
    let logs = value.filter(|v| !v.trim().is_empty())?;
    if logs.len() <= FEEDBACK_MAX_LOGS {
        return Some(logs);
    }
    let mut start = logs.len() - FEEDBACK_MAX_LOGS;
    while !logs.is_char_boundary(start) {
        start += 1;
    }
    Some(logs[start..].to_string())
}

/// Works signed in and anonymously (login screen). A stale/invalid token is
/// treated as anonymous rather than rejected: the user may be locked out.
async fn submit_feedback(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    headers: HeaderMap,
    Json(req): Json<FeedbackRequest>,
) -> Result<Json<FeedbackCreated>, ApiError> {
    let user = if headers.contains_key(header::AUTHORIZATION) {
        require_user(&state, &headers).ok()
    } else {
        None
    };
    let now = now_ms();
    let mut keys = vec![format!("feedback-ip:{ip}")];
    if let Some(user) = &user {
        keys.push(format!("feedback-user:{}", user.id));
    }
    for key in keys {
        if let Some(retry) = state.feedback_rate.hit(&key, now) {
            return Err(ApiError::rate_limited(retry));
        }
    }

    let text = req.text.trim().to_string();
    if text.is_empty() {
        return Err(ApiError::bad_request("Опишите проблему или предложение"));
    }
    if text.chars().count() > FEEDBACK_MAX_TEXT {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            format!("Текст слишком длинный (максимум {FEEDBACK_MAX_TEXT} символов)"),
        ));
    }
    let clean = FeedbackRequest {
        kind: req.kind,
        text,
        contact: clip_optional(req.contact, FEEDBACK_MAX_CONTACT),
        logs: clip_logs(req.logs),
        platform: clip_optional(req.platform, FEEDBACK_MAX_META),
        app_version: clip_optional(req.app_version, 64),
    };
    let id = uuid::Uuid::new_v4().to_string();
    let user_id = user.as_ref().map(|u| u.id.clone());
    let db = state.db.clone();
    let ip_text = ip.to_string();
    let row_id = id.clone();
    blocking(move || db.insert_feedback(&row_id, user_id.as_deref(), &clean, &ip_text, now))
        .await?;
    info!(
        "[feedback] report id={id} kind={} user={}",
        req.kind.as_str(),
        user.as_ref().map(|u| u.username.as_str()).unwrap_or("-")
    );
    Ok(Json(FeedbackCreated { id }))
}

#[derive(Deserialize)]
struct FeedbackListQuery {
    limit: Option<i64>,
}

async fn list_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<FeedbackListQuery>,
) -> Result<Json<Vec<FeedbackReportDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let db = state.db.clone();
    Ok(Json(blocking(move || db.list_feedback(limit)).await?))
}

async fn update_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<FeedbackStatusRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let status = req.status.trim();
    if status != "new" && status != "resolved" {
        return Err(ApiError::bad_request("статус: new или resolved"));
    }
    let status = status.to_string();
    let db = state.db.clone();
    let row_id = id.clone();
    let changed = blocking(move || db.set_feedback_status(&row_id, &status, now_ms())).await?;
    if !changed {
        return Err(ApiError::not_found("обращение не найдено"));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Public, rate-limited: the registration form checks a link before sending it.
async fn validate_invite(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path(code): Path<String>,
) -> Result<Json<InviteValidation>, ApiError> {
    let code = extract_invite_code(&code);
    if code.is_empty() {
        return Ok(Json(InviteValidation {
            valid: false,
            reason: Some("Введите ссылку-приглашение".into()),
        }));
    }
    let now = now_ms();
    for key in [
        format!("invite-validate:{code}"),
        format!("invite-validate-ip:{ip}"),
    ] {
        if let Some(retry) = state.rate.hit(&key, now) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    Ok(Json(match state.db.invite_problem(&code, now_ms())? {
        None => InviteValidation {
            valid: true,
            reason: None,
        },
        Some(reason) => InviteValidation {
            valid: false,
            reason: Some(reason),
        },
    }))
}

/// Public landing page opened by the browser link. Deliberately plain: a card,
/// an app deep link, a copy button and (when published) an APK download.
fn web_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Not found",
    )
        .into_response()
}

/// Minimal, self-contained landing page for a server without a configured PWA.
fn node_landing_page(node_name: &str) -> Response {
    use language::label;
    let lang = label("ru", "en");
    let title = label("Узел Связь работает", "Svyaz node is running");
    let name = label("Имя узла", "Node name");
    let version_label = label("Версия", "Version");
    let instruction = label("Чтобы войти и начать переписку, откройте приложение «Связь» на Android или ПК и укажите адрес из строки браузера. На телефоне можно отсканировать QR-код из настроек приложения на ПК.", "Open Svyaz on Android or desktop and enter the address from your browser. On your phone you can also scan the QR code in desktop settings.");
    let security = label("Локальный HTTP не обеспечивает защищённое соединение для веб-чата. Чтобы открыть чат в браузере, подключитесь по HTTPS через узел-мост.", "Local HTTP does not provide a secure connection for web chat. To chat in a browser, connect over HTTPS through a bridge node.");
    let download = label("Скачать приложение «Связь»", "Download Svyaz");
    let node_name = html_escape(node_name);
    let version = env!("CARGO_PKG_VERSION");
    let html = format!(
        r#"<!doctype html>
<html lang="{lang}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="color-scheme" content="light dark">
  <title>{title}</title>
  <style>
    :root {{ color-scheme: light dark; font-family: system-ui, sans-serif; }}
    body {{ margin: 0; min-height: 100vh; display: grid; place-items: center; background: #f3f5f8; color: #17202b; }}
    main {{ box-sizing: border-box; width: min(42rem, calc(100% - 2rem)); padding: 2rem; border-radius: 1.25rem; background: #fff; box-shadow: 0 1rem 3rem #17202b1a; line-height: 1.6; }}
    h1 {{ line-height: 1.2; }}
    strong {{ overflow-wrap: anywhere; }}
    a {{ color: #345be5; }}
    .muted {{ color: #596575; }}
    @media (prefers-color-scheme: dark) {{ body {{ background: #111820; color: #e7edf5; }} main {{ background: #1b2632; box-shadow: 0 1rem 3rem #0005; }} a {{ color: #a9bbff; }} .muted {{ color: #b4c0ce; }} }}
  </style>
</head>
<body><main>
  <h1>{title}</h1>
  <p>{name}: <strong>{node_name}</strong><br><span class="muted">{version_label} {version}</span></p>
  <p>{instruction}</p>
  <p>{security}</p>
  <p><a href="https://github.com/Thes0ff/svyaz-node/releases/latest">{download}</a></p>
</main></body>
</html>"#
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

fn web_cache_control(rel: &str) -> &'static str {
    if rel.starts_with("assets/") {
        // Vite emits content-hashed names: safe to pin forever.
        "public, max-age=31536000, immutable"
    } else if rel.is_empty()
        || rel == "index.html"
        || rel == "sw.js"
        || rel == "manifest.webmanifest"
    {
        "no-cache"
    } else {
        "public, max-age=86400"
    }
}

fn web_content_type(path: &FsPath) -> String {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("wasm") => "application/wasm".to_string(),
        Some("webmanifest") => "application/manifest+json".to_string(),
        _ => mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string(),
    }
}

async fn serve_web_file(path: &FsPath, rel: &str, head_only: bool) -> Response {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return web_not_found();
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, web_content_type(path)),
            (header::CACHE_CONTROL, web_cache_control(rel).to_string()),
        ],
        bytes,
    )
        .into_response();
    if head_only {
        *response.body_mut() = Body::empty();
    }
    response
}

/// Static PWA (`MESSEGER_WEB_DIR`). Hashed assets are served as-is, unknown
/// application paths fall back to `index.html`, and API/socket/invite paths are
/// never shadowed. Without `MESSEGER_WEB_DIR` only GET / has a landing page.
pub(crate) async fn serve_web(
    State(state): State<Arc<AppState>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
) -> Response {
    let Some(dir) = state.config.web_dir.clone() else {
        if uri.path() == "/" && method == axum::http::Method::GET {
            return node_landing_page(&state.config.node_name);
        }
        return web_not_found();
    };
    let head_only = method == axum::http::Method::HEAD;
    if method != axum::http::Method::GET && !head_only {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let raw_path = uri.path();
    if raw_path == "/api"
        || raw_path.starts_with("/api/")
        || raw_path == "/ws"
        || raw_path.starts_with("/ws/")
        || raw_path.starts_with("/invite/")
        || raw_path == "/download"
        || raw_path == "/apps"
        || raw_path.starts_with("/releases/")
    {
        return web_not_found();
    }

    let rel = raw_path.trim_start_matches('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        // Reject traversal and Windows separators outright.
        if segment == ".." || segment.contains('\\') || segment.contains('\0') {
            return web_not_found();
        }
        segments.push(segment);
    }

    if segments.is_empty() {
        return serve_web_file(&dir.join("index.html"), "index.html", head_only).await;
    }
    let candidate = segments
        .iter()
        .fold(dir.clone(), |acc, segment| acc.join(segment));
    if tokio::fs::metadata(&candidate)
        .await
        .map(|meta| meta.is_file())
        .unwrap_or(false)
    {
        return serve_web_file(&candidate, rel, head_only).await;
    }
    // A missing file with an extension is a real 404; a route-looking path is
    // handled by the SPA router in the browser.
    if segments
        .last()
        .map(|segment| segment.contains('.'))
        .unwrap_or(false)
    {
        return web_not_found();
    }
    serve_web_file(&dir.join("index.html"), "index.html", head_only).await
}

async fn invite_page(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Path(code): Path<String>,
) -> Response {
    let code = extract_invite_code(&code);
    // Random invite URLs are cheap to probe: cap them per IP as well.
    if state
        .rate
        .hit(&format!("invite-page:{ip}"), now_ms())
        .is_some()
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [
                (header::RETRY_AFTER, "60"),
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            ],
            language::label(
                "Слишком много запросов. Повторите через минуту.",
                "Too many requests. Try again in a minute.",
            ),
        )
            .into_response();
    }
    let problem = state.db.invite_problem(&code, now_ms()).ok().flatten();
    let base = state.advertised_url();
    let invite_url = html_escape(&format!("{base}/invite/{code}"));
    let deep_link = html_escape(&format!(
        "{}://invite/{code}",
        messeger_shared::DEEP_LINK_SCHEME
    ));
    let valid = problem.is_none();
    use language::label;
    let lang = label("ru", "en");
    let brand = label("Связь", "Svyaz");
    let copy_label = label("Скопировать ссылку-приглашение", "Copy invitation link");
    let copied = label("Скопировано", "Copied");
    let open = label("Открыть в приложении", "Open in app");
    let download_label = label("Скачать приложение", "Download app");
    let flight_label = label("Открыть в TestFlight", "Open in TestFlight");

    let download = if valid {
        load_manifest(&state)
            .await
            .into_iter()
            .filter(|release| release.platform.eq_ignore_ascii_case("android"))
            .max_by_key(|release| release.uploaded_at)
            .map(|release| {
                format!(
                    "<a class=\"btn ghost\" href=\"/api/releases/download/{}\">{download_label}</a>",
                    html_escape(&release.filename)
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    // iOS builds live in TestFlight only, so the landing page links there instead
    // of offering a download.
    let testflight = if valid {
        load_manifest(&state)
            .await
            .into_iter()
            .filter(|release| release.platform.eq_ignore_ascii_case("ios"))
            .filter_map(|release| release.testflight_url)
            .max()
            .map(|url| {
                format!(
                    "<a class=\"btn ghost\" href=\"{}\">{flight_label}</a>",
                    html_escape(&url)
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    // A browser build can be used without installing anything: the button
    // carries the invite code into the PWA, which asks for it after login.
    let web_app = if valid && state.config.web_dir.is_some() {
        let ios = label(
            "Открыть «Связь» на iPhone (веб-приложение)",
            "Open Svyaz on iPhone (web app)",
        );
        let hint = label("На iPhone откройте ссылку в Safari и добавьте «Связь» на экран «Домой» — приложение будет работать как обычное.", "On iPhone, open the link in Safari and add Svyaz to your Home Screen.");
        format!("<a class=\"btn\" href=\"/?invite={code}\">{ios}</a><p class=\"hint\">{hint}</p>")
    } else {
        String::new()
    };

    let (headline, hint, actions) = if valid {
        (
            label("Вас пригласили в Связь", "You’re invited to Svyaz").to_string(),
            label("Надёжный мессенджер без рекламы. Откройте приглашение в приложении или скопируйте ссылку.", "Reliable ad-free messaging. Open the invitation in the app or copy the link.").to_string(),
            format!(
                "<a class=\"btn\" href=\"{deep_link}\">{open}</a>\
                 <button class=\"btn ghost\" id=\"copy\" data-copy=\"{invite_url}\">{copy_label}</button>\
                 {download}\n                 {testflight}\n                 {web_app}"
            ),
        )
    } else {
        (
            label("Приглашение недействительно", "Invalid invitation").to_string(),
            language::message(
                "gone",
                problem.unwrap_or_else(|| "Ссылка больше не работает".into()),
            ),
            String::new(),
        )
    };

    let html = format!(
        r#"<!doctype html>
<html lang="{lang}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{brand}</title>
<style>
  :root {{ color-scheme: dark; }}
  * {{ box-sizing: border-box; }}
  body {{ margin:0; min-height:100vh; display:flex; align-items:center; justify-content:center;
         background:#0f1115; color:#e7ebf3; font-family:-apple-system,Segoe UI,Roboto,sans-serif; padding:24px; }}
  .card {{ width:100%; max-width:420px; background:#161a21; border:1px solid #252b36; border-radius:20px;
          padding:28px; box-shadow:0 18px 50px rgba(0,0,0,.55); }}
  .logo {{ width:52px; height:52px; border-radius:14px; background:#4f7cff; display:flex; align-items:center;
          justify-content:center; font-size:26px; margin-bottom:18px; }}
  h1 {{ font-size:20px; margin:0 0 10px; }}
  p {{ color:#8b95a7; line-height:1.5; margin:0 0 20px; }}
  .btn {{ display:block; text-align:center; text-decoration:none; border:0; cursor:pointer; width:100%;
         padding:12px 16px; border-radius:12px; background:#4f7cff; color:#fff; font-size:15px; margin-bottom:10px; }}
  .btn.ghost {{ background:transparent; color:#e7ebf3; border:1px solid #354052; }}
  .btn:active {{ transform:scale(.99); }}
  .hint {{ color:#8b95a7; font-size:13px; line-height:1.45; margin:10px 0 0; }}
  .code {{ font-family:ui-monospace,monospace; color:#8b95a7; font-size:13px; margin-top:8px; word-break:break-all; }}
</style></head>
<body><main class="card">
  <div class="logo">💬</div>
  <h1>{headline}</h1>
  <p>{hint}</p>
  {actions}
  <div class="code">{invite_url}</div>
</main>
<script>
  const copy = document.getElementById('copy');
  if (copy) copy.addEventListener('click', async () => {{
    try {{ await navigator.clipboard.writeText(copy.dataset.copy); copy.textContent = '{copied}'; }}
    catch (e) {{ copy.textContent = copy.dataset.copy; }}
  }});
</script>
</body></html>"#,
        headline = html_escape(&headline),
        hint = html_escape(&hint),
        actions = actions,
        invite_url = invite_url,
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

/// `/apps` is the short link people paste into chats; it lands on `/download`.
async fn apps_redirect() -> Response {
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, "/download"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct DownloadQuery {
    /// Optional `android|windows|ios` override for the highlighted card.
    p: Option<String>,
}

/// Public download landing page: always rendered from the current release
/// manifest, never cached, independent of the SPA bundle.
async fn download_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<DownloadQuery>,
) -> Response {
    use crate::download_page::{render_download_page, Platform};
    let detected = query
        .p
        .as_deref()
        .and_then(Platform::from_hint)
        .unwrap_or_else(|| {
            Platform::from_user_agent(
                headers
                    .get(header::USER_AGENT)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or(""),
            )
        });
    let releases = load_manifest(&state).await;
    let html = render_download_page(
        &releases,
        detected,
        &state.advertised_url(),
        env!("CARGO_PKG_VERSION"),
    );
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::VARY, "User-Agent"),
        ],
        html,
    )
        .into_response()
}
fn build_ice_config(state: &AppState, user: &UserDto) -> IceConfigResponse {
    let mut ice_servers = Vec::new();
    if !state.config.stun_urls.is_empty() {
        ice_servers.push(IceServerConfig {
            urls: state.config.stun_urls.clone(),
            username: None,
            credential: None,
        });
    }
    let mut turn_enabled = false;
    // Embedded TCP/UDP relay is preferred; coturn remains a final fallback.
    if let Some(media) = state.media.as_ref() {
        let entries = media.turn_entries(&user.id);
        if !entries.is_empty() {
            turn_enabled = true;
            ice_servers.extend(entries);
        }
    }
    let external_secret = state
        .media
        .as_ref()
        .and_then(|media| media.external_turn_secret.as_deref())
        .or(state.config.turn_secret.as_deref());
    let external_turn = !state.config.turn_urls.is_empty()
        && (external_secret.is_some()
            || (state.config.turn_username.is_some() && state.config.turn_password.is_some()));
    if external_turn {
        turn_enabled = true;
        let (username, credential) = if let Some(secret) = external_secret {
            let expiry = now_ms() / 1000 + TURN_TTL_SECS;
            let username = format!("{expiry}:{}", user.id);
            type HmacSha1 = Hmac<Sha1>;
            let mut mac = HmacSha1::new_from_slice(secret.as_bytes())
                .expect("HMAC accepts keys of any length");
            mac.update(username.as_bytes());
            let credential =
                base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
            (Some(username), Some(credential))
        } else {
            (
                state.config.turn_username.clone(),
                state.config.turn_password.clone(),
            )
        };
        ice_servers.push(IceServerConfig {
            urls: state.config.turn_urls.clone(),
            username,
            credential,
        });
    }
    IceConfigResponse {
        ice_servers,
        ttl_seconds: TURN_TTL_SECS,
        turn_enabled,
    }
}

async fn ice_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<IceConfigResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    Ok(Json(build_ice_config(&state, &me)))
}

/// Current SFU room of a group chat. Only members can read it; every member can
/// list participants, which is what the call UI needs to show the join button.
async fn group_call_info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<GroupCallInfo>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    ensure_call_group(&state, &chat_id)?;
    let owner = state.db.chat_owner_node(&chat_id)?;
    let max_participants = state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .map(|sfu| sfu.max_participants())
        .unwrap_or_else(|| state.config.sfu_max_participants.max(2));
    if let Some(owner) = owner
        .as_ref()
        .filter(|owner| **owner != state.node.node_id())
    {
        // The SFU lives on the owner node: ask it for ephemeral TURN creds and
        // the room snapshot. When it is unreachable the mirrored banner is
        // still returned, so the UI can explain that the call is waiting.
        let payload = GroupCallConfigPayload {
            chat_id: chat_id.clone(),
            owner_node_id: owner.clone(),
            sender_node_id: state.node.node_id().to_string(),
            username: me.username.clone(),
        };
        let owner_name = state
            .db
            .federation_peer_by_node_id(owner)?
            .map(|peer| peer.node_name)
            .unwrap_or_default();
        state
            .federated_calls
            .set_owner(&chat_id, owner, &owner_name);
        let (participants, ice_servers, owner_name) = match federation::post_call_event(
            &state,
            owner,
            federation::EVENT_GROUP_CALL_CONFIG,
            &payload,
        )
        .await
        {
            Ok(body) => {
                let participants = body
                    .get("participants")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_else(|| state.federated_calls.participants(&chat_id));
                let ice_servers = body
                    .get("ice_servers")
                    .cloned()
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default();
                let name = body
                    .get("owner_node_name")
                    .and_then(|value| value.as_str())
                    .unwrap_or(&owner_name)
                    .to_string();
                state
                    .federated_calls
                    .set_participants(&chat_id, participants.clone());
                state.federated_calls.set_owner(&chat_id, owner, &name);
                (participants, ice_servers, name)
            }
            Err(error) => {
                tracing::warn!("[group_call] config {chat_id} -> {owner}: {error}");
                (
                    state.federated_calls.participants(&chat_id),
                    Vec::new(),
                    owner_name,
                )
            }
        };
        return Ok(Json(GroupCallInfo {
            requires_frame_e2ee: false,
            chat_id,
            active: !participants.is_empty(),
            max_participants,
            participants,
            ice_servers,
            owner_node_id: Some(owner.clone()),
            owner_node_name: Some(owner_name),
        }));
    }
    let (participants, ice_servers) = match state.media.as_ref().and_then(|m| m.sfu()) {
        Some(sfu) => (
            sfu.participants(&chat_id),
            state
                .media
                .as_ref()
                .map(|media| media.call_turn_entries(&format!("group-{chat_id}")))
                .unwrap_or_default(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let (owner_node_id, owner_node_name) = match owner {
        Some(owner) => (Some(owner), Some(state.config.node_name.clone())),
        None => (None, None),
    };
    Ok(Json(GroupCallInfo {
        requires_frame_e2ee: state.db.chat_crypto_mode(&chat_id)?.as_deref() != Some("legacy"),
        chat_id,
        active: !participants.is_empty(),
        max_participants,
        participants,
        ice_servers,
        owner_node_id,
        owner_node_name,
    }))
}

#[derive(serde::Serialize)]
struct CurrentUser {
    #[serde(flatten)]
    user: UserDto,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    can_read_developer_feedback: bool,
}

async fn me(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<CurrentUser>, ApiError> {
    let user = require_user(&state, &headers)?;
    Ok(Json(CurrentUser {
        can_read_developer_feedback: state
            .config
            .developer_feedback_reader_user_ids
            .contains(&user.id),
        user,
    }))
}

#[derive(Deserialize)]
struct PerkRequest {
    /// An explicit empty string resets the badge, even without a configured key.
    token: String,
}

async fn set_perk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PerkRequest>,
) -> Result<Json<UserDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let perk = if req.token.is_empty() {
        None
    } else {
        Some(crate::perk::activate(&req.token, &me.id).map_err(ApiError::bad_request)?)
    };
    Ok(Json(state.db.set_perk(&me.id, perk)?))
}

/// Update the caller's display name and/or bio (PATCH semantics: absent fields
/// are left untouched, an empty string clears the bio).
async fn update_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateProfileRequest>,
) -> Result<Json<UserDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let display_name = match req.display_name.as_deref() {
        Some(raw) => {
            let name = raw.trim();
            if name.is_empty() {
                return Err(ApiError::bad_request("имя не может быть пустым"));
            }
            if name.chars().count() > 64 {
                return Err(ApiError::bad_request("имя длиннее 64 символов"));
            }
            Some(name)
        }
        None => None,
    };
    if let Some(bio) = req.bio.as_deref() {
        if bio.chars().count() > 300 {
            return Err(ApiError::bad_request("описание длиннее 300 символов"));
        }
    }
    let dm_privacy = match req.dm_privacy.as_deref() {
        Some(raw) => Some(
            messeger_shared::parse_dm_privacy(raw)
                .ok_or_else(|| ApiError::bad_request("неизвестный режим приёма сообщений"))?,
        ),
        None => None,
    };
    state.db.update_user_profile(
        &me.id,
        display_name,
        req.bio.as_deref(),
        req.read_receipts_enabled,
    )?;
    let updated = state
        .db
        .update_user_privacy(&me.id, req.discoverable, dm_privacy)?;
    Ok(Json(updated))
}

/// The caller's blacklist (only ids/usernames, never message content).
async fn list_blocked_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<BlockedUserDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    Ok(Json(state.db.blocked_users(&me.id)?))
}

async fn block_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    if state.db.user_by_id(&user_id)?.is_none() {
        return Err(ApiError::bad_request("пользователь не найден"));
    }
    state.db.block_user(&me.id, &user_id)?;
    Ok(Json(serde_json::json!({ "blocked": user_id })))
}

async fn unblock_user(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    state.db.unblock_user(&me.id, &user_id)?;
    Ok(Json(serde_json::json!({ "unblocked": user_id })))
}

/// Store an encrypted history bundle for this user's other devices (15 min).
async fn store_sync_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SyncBundleRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (me, _session_id, device_id) = require_auth_device(&state, &headers)?;
    if req.bundle.trim().is_empty() || req.bundle.len() > 8 * 1024 * 1024 {
        return Err(ApiError::bad_request("некорректный размер пакета"));
    }
    let target = req
        .target_device_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if let Some(target) = target {
        if !state.db.device_belongs_to(&me.id, target)? {
            return Err(ApiError::bad_request("неизвестное устройство"));
        }
    }
    let bundle_id = state
        .db
        .store_sync_bundle(&me.id, &device_id, req.bundle.trim(), target)?;
    if let Some(target) = target {
        state.hub.send(
            &me.id,
            &ServerEvent::AutoHistorySyncReady {
                bundle_id: bundle_id.clone(),
                target_device_id: target.to_string(),
            },
        );
    }
    Ok(Json(serde_json::json!({ "stored": true, "id": bundle_id })))
}

/// Newest live bundle from another device of the same user (`null` if none).
async fn fetch_sync_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Option<SyncBundleDto>>, ApiError> {
    let (me, _session_id, device_id) = require_auth_device(&state, &headers)?;
    Ok(Json(state.db.latest_sync_bundle(&me.id, &device_id)?))
}

/// Consume one sealed bundle addressed to this device.
async fn fetch_sync_bundle_by_id(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(bundle_id): Path<String>,
) -> Result<Json<Option<SyncBundleDto>>, ApiError> {
    let (me, _session_id, device_id) = require_auth_device(&state, &headers)?;
    Ok(Json(
        state.db.take_sync_bundle(&me.id, &device_id, &bundle_id)?,
    ))
}

async fn delete_sync_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(bundle_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    let deleted = state.db.delete_sync_bundle(&me.id, &bundle_id)?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

// -- self-hosted update channel -----------------------------------------

/// Hard cap for one published installer (matches the relay media cap).
const MAX_RELEASE_BYTES: u64 = 200 * 1024 * 1024;

fn manifest_path(state: &AppState) -> std::path::PathBuf {
    state.config.releases_dir.join("manifest.json")
}

fn read_manifest(path: &std::path::Path) -> Vec<ReleaseInfo> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<ReleaseInfo>>(&raw).ok())
        .unwrap_or_default()
}

fn write_manifest(path: &std::path::Path, releases: &[ReleaseInfo]) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(releases).map_err(|e| format!("manifest: {e}"))?;
    std::fs::write(path, raw).map_err(|e| format!("manifest write: {e}"))
}

/// Manifest I/O runs on the blocking pool: a file read must never stall the async
/// runtime (on a 1 vCPU relay that also freezes `/api/health` and the GC).
async fn load_manifest(state: &AppState) -> Vec<ReleaseInfo> {
    let path = manifest_path(state);
    tokio::task::spawn_blocking(move || read_manifest(&path))
        .await
        .unwrap_or_default()
}

async fn save_manifest(state: &AppState, releases: Vec<ReleaseInfo>) -> Result<(), ApiError> {
    let path = manifest_path(state);
    tokio::task::spawn_blocking(move || write_manifest(&path, &releases))
        .await
        .map_err(|e| ApiError::internal(format!("manifest task: {e}")))?
        .map_err(ApiError::internal)
}

/// Reject anything that could escape the releases directory.
fn safe_release_filename(name: &str) -> bool {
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

/// Validate and atomically replace `<releases>/latest.json` (Tauri v2 updater).
///
/// The payload is uploaded by the node operator (the release pipeline is not
/// part of stage 0). Validation keeps a malformed manifest from breaking the
/// channel, and every referenced URL must point at an installer that was
/// really uploaded to this relay.
fn write_latest_manifest(
    dir: &std::path::Path,
    raw: &str,
    expected_version: &str,
) -> Result<(), String> {
    const MAX_LATEST_JSON: usize = 128 * 1024;
    if raw.len() > MAX_LATEST_JSON {
        return Err("latest.json слишком большой".into());
    }
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("latest.json: {e}"))?;
    let version = value
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or_default();
    if version.is_empty() || version != expected_version.trim() {
        return Err("latest.json: версия не совпадает с опубликованным релизом".into());
    }
    let platforms = value
        .get("platforms")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "latest.json: нет platforms".to_string())?;
    for (target, entry) in platforms {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("latest.json: платформа {target} не объект"))?;
        let signature = entry
            .get("signature")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or_default();
        if signature.is_empty() {
            return Err(format!("latest.json: нет подписи для {target}"));
        }
        let url = entry
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or_default();
        if !url.starts_with("https://") {
            return Err(format!("latest.json: {target} должен ссылаться на https"));
        }
        if url.contains("/api/releases/download/") {
            let name = url.rsplit('/').next().unwrap_or_default();
            if !safe_release_filename(name) || !dir.join(name).exists() {
                return Err(format!("latest.json: файл {name} не опубликован"));
            }
        }
    }
    let part = dir.join(format!(".latest-{}.part", uuid::Uuid::new_v4()));
    std::fs::write(&part, raw.as_bytes()).map_err(|e| format!("latest.json write: {e}"))?;
    std::fs::rename(&part, dir.join("latest.json"))
        .map_err(|e| format!("latest.json rename: {e}"))?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct ReleaseQuery {
    platform: Option<String>,
}

/// Newest published build for a platform (`null` when the channel is empty).
async fn latest_release(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ReleaseQuery>,
) -> Json<Option<ReleaseInfo>> {
    let mut releases = load_manifest(&state).await;
    if let Some(platform) = query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        releases.retain(|release| release.platform.eq_ignore_ascii_case(platform));
    }
    releases.sort_by_key(|release| release.uploaded_at);
    Json(releases.pop())
}

async fn download_release(
    State(state): State<Arc<AppState>>,
    Path(filename): Path<String>,
) -> Result<Response, ApiError> {
    if !safe_release_filename(&filename) {
        return Err(ApiError::bad_request("недопустимое имя файла"));
    }
    let path = state.config.releases_dir.join(&filename);
    // Stream the file: a 200 MB installer must not be buffered in RAM, and the
    // open/stat has to stay off the async worker.
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::not_found("релиз не найден"))?;
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let body = Body::from_stream(ReaderStream::new(file));
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).unwrap_or(HeaderValue::from_static("0")),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .unwrap_or(HeaderValue::from_static("attachment")),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Tauri v2 updater manifest for the Windows channel.
///
/// The manifest is uploaded by the node operator and lives next to the
/// installers. While nothing has been published the route answers `204` so an
/// old client can fall back to a manual installer download instead of caching a
/// broken JSON document.
async fn latest_desktop_manifest(State(state): State<Arc<AppState>>) -> Response {
    let path = state.config.releases_dir.join("latest.json");
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut response = Response::new(Body::from(bytes));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(_) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NO_CONTENT;
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
    }
}

/// Drop the in-progress upload when validation fails after the file arrived.
fn cleanup_upload(uploaded: &Option<(std::path::PathBuf, String, u64)>) {
    if let Some((path, _, _)) = uploaded {
        let _ = std::fs::remove_file(path);
    }
}

/// Admin-only: publish a binary into the self-hosted update channel.
///
/// `multipart/form-data` with the fields `platform`, `version`, `notes`,
/// `filename`, optional `testflight_url` and a streamed `file` part. The bytes
/// are written to a temporary file while sha256 is computed, then atomically
/// renamed into place — a 200 MB installer never sits in server memory.
async fn upload_release(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<ReleaseInfo>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;

    let mut platform = String::new();
    let mut version = String::new();
    let mut notes = String::new();
    let mut filename = String::new();
    let mut testflight_url: Option<String> = None;
    // Optional Tauri v2 updater manifest for the Windows channel. Sent in the
    // same multipart request as the installer so the two land together.
    let mut latest_json: Option<String> = None;
    let mut uploaded: Option<(std::path::PathBuf, String, u64)> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("multipart: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            if uploaded.is_some() {
                return Err(ApiError::bad_request("ожидался один файл"));
            }
            let part = state
                .config
                .releases_dir
                .join(format!(".upload-{}.part", uuid::Uuid::new_v4()));
            let mut out = tokio::fs::File::create(&part)
                .await
                .map_err(|e| ApiError::internal(format!("release temp: {e}")))?;
            let mut hasher = Sha256::new();
            let mut size: u64 = 0;
            let mut field = field;
            loop {
                let chunk = match field.chunk().await {
                    Ok(chunk) => chunk,
                    Err(e) => {
                        drop(out);
                        let _ = std::fs::remove_file(&part);
                        return Err(ApiError::bad_request(format!("file read: {e}")));
                    }
                };
                let Some(chunk) = chunk else { break };
                size += chunk.len() as u64;
                if size > MAX_RELEASE_BYTES {
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    return Err(ApiError::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "too_large",
                        format!(
                            "релиз больше {}",
                            messeger_shared::format_bytes(MAX_RELEASE_BYTES)
                        ),
                    ));
                }
                hasher.update(&chunk);
                if let Err(e) = out.write_all(&chunk).await {
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    return Err(ApiError::internal(format!("release write: {e}")));
                }
            }
            if let Err(e) = out.flush().await {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(ApiError::internal(format!("release flush: {e}")));
            }
            drop(out);
            uploaded = Some((part, hex::encode(hasher.finalize()), size));
            continue;
        }
        let value = field
            .text()
            .await
            .map_err(|e| ApiError::bad_request(format!("field {name}: {e}")))?;
        match name.as_str() {
            "platform" => platform = value,
            "version" => version = value,
            "notes" => notes = value,
            "filename" => filename = value,
            "latest_json" => {
                if !value.trim().is_empty() {
                    latest_json = Some(value);
                }
            }
            "testflight_url" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    testflight_url = Some(trimmed.to_string());
                }
            }
            _ => {}
        }
    }

    let platform = platform.trim().to_ascii_lowercase();
    if platform.is_empty() || version.trim().is_empty() {
        cleanup_upload(&uploaded);
        return Err(ApiError::bad_request("нужны платформа и версия"));
    }
    let filename = filename.trim().to_string();
    // iOS builds are distributed through TestFlight: registering them needs no
    // binary, just the public invitation URL.
    let fileless_ios = uploaded.is_none() && platform == "ios" && testflight_url.is_some();
    if !fileless_ios && !safe_release_filename(&filename) {
        cleanup_upload(&uploaded);
        return Err(ApiError::bad_request("недопустимое имя файла"));
    }
    if let Some(url) = &testflight_url {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            cleanup_upload(&uploaded);
            return Err(ApiError::bad_request("testflight_url должен быть http(s)"));
        }
    }
    let (tmp, sha256, size) = match uploaded {
        Some(upload) => upload,
        None if fileless_ios => (std::path::PathBuf::new(), String::new(), 0),
        None => return Err(ApiError::bad_request("missing file")),
    };
    if size == 0 && !fileless_ios {
        let _ = std::fs::remove_file(&tmp);
        return Err(ApiError::bad_request("пустой файл релиза"));
    }
    if !fileless_ios {
        let target = state.config.releases_dir.join(&filename);
        std::fs::rename(&tmp, &target)
            .map_err(|e| ApiError::internal(format!("release rename: {e}")))?;
    }

    let info = ReleaseInfo {
        platform,
        version: version.trim().to_string(),
        notes: notes.trim().to_string(),
        filename,
        sha256,
        size,
        uploaded_at: now_ms(),
        testflight_url,
    };
    let mut releases = load_manifest(&state).await;
    releases.retain(|release| {
        !(release.platform == info.platform && release.filename == info.filename)
    });
    releases.push(info.clone());
    save_manifest(&state, releases).await?;

    // Windows auto-update: store `latest.json` atomically only after the
    // installer itself is in place, and only if it references a real artifact.
    if info.platform == "windows" {
        if let Some(raw) = latest_json {
            let dir = state.config.releases_dir.clone();
            let expected = info.version.clone();
            tokio::task::spawn_blocking(move || write_latest_manifest(&dir, &raw, &expected))
                .await
                .map_err(|e| ApiError::internal(format!("latest manifest task: {e}")))?
                .map_err(ApiError::bad_request)?;
        }
    }

    info!(
        "release published: {} {} ({})",
        info.platform, info.version, info.filename
    );
    Ok(Json(info))
}

async fn list_chats(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<ChatDto>>, ApiError> {
    let user = require_user(&state, &headers)?;
    let mut chats = state.db.chats_for_user(&user.id)?;
    for chat in &mut chats {
        decorate_chat(&state, chat);
    }
    Ok(Json(chats))
}

/// Personal “Saved messages” chat. Idempotent: every user has exactly one.
async fn create_saved_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let chat_id = state.db.get_or_create_saved_chat(&me.id)?;
    let mut chat = state
        .db
        .chats_for_user(&me.id)?
        .into_iter()
        .find(|c| c.id == chat_id)
        .ok_or_else(|| ApiError::internal("saved chat not found after creation"))?;
    decorate_chat(&state, &mut chat);
    Ok(Json(chat))
}

async fn create_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateChatRequest>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let raw = crate::db::search_input(&req.peer_username);
    // `name@node` opens (or reuses) a direct chat with a user of another node.
    if let Some((name, node_ref)) = split_remote_handle(raw) {
        if !node_ref_is_self(&state, &node_ref) {
            let peer = resolve_peer(&state, &node_ref)
                .await
                .map_err(federation_resolve_error)?;
            let keys = federation::lookup_user_keys(&state, &peer, &name)
                .await
                .map_err(federation_resolve_error)?;
            let name = keys.username.clone();
            let remote_seq = keys
                .migration_cert
                .as_ref()
                .map(|cert| cert.migration_seq as i64)
                .unwrap_or(0);
            let shadow = state
                .db
                .ensure_remote_user_with_identity(
                    &peer.node_id,
                    &name,
                    &keys.display_name,
                    keys.avatar_hash.as_deref(),
                    &peer.node_name,
                    &peer.base_url,
                    now_ms(),
                    keys.identity_pubkey.as_deref(),
                    remote_seq,
                )
                .map_err(map_remote_identity_error)?;
            for device in &keys.devices {
                if let Some(key) = device.public_key.as_deref() {
                    state.db.upsert_remote_device(
                        &shadow.id,
                        &peer.node_id,
                        &device.device_id,
                        &device.device_name,
                        key,
                    )?;
                }
            }
            if shadow.id == me.id {
                return Err(ApiError::bad_request("нельзя создать чат с самим собой"));
            }
            let my_handle = state
                .db
                .canonical_user_handle(&me.id, &state.node.node_id())?
                .ok_or_else(|| ApiError::internal("own handle missing"))?;
            let remote_handle = format!("{}@{}", name, peer.node_id);
            let canonical_chat_id = federation::federated_chat_id(&my_handle, &remote_handle);
            let chat_id = local_federated_chat_id(&state, &canonical_chat_id)?;
            let is_new = state.db.chat_kind(&chat_id)?.is_none();
            if is_new {
                // The remote account's own policy is checked here so the UI
                // can show a real `recipient_private` instead of a failed send.
                peer_privacy_allows(&state, &me, &peer, &keys.dm_privacy, &shadow.id)?;
            }
            let refresh = !is_new
                && req.pow.is_some()
                && state.db.request_state(&chat_id, &me.id)?.as_deref()
                    == Some(REQUEST_STATE_OUTGOING);
            if is_new || refresh {
                let stamp = req.pow.as_ref().ok_or_else(|| {
                    ApiError::new(
                        StatusCode::FORBIDDEN,
                        "pow_required",
                        "для первого сообщения незнакомому собеседнику нужен proof-of-work"
                            .to_string(),
                    )
                })?;
                federation::verify_pow(&state, &my_handle, &remote_handle, stamp).map_err(
                    |error| {
                        let reason = match error {
                            federation::FederationError::PowInvalid(reason) => reason,
                            other => other.to_string(),
                        };
                        ApiError::new(
                            StatusCode::FORBIDDEN,
                            "pow_invalid",
                            format!("proof-of-work отклонён: {reason}"),
                        )
                    },
                )?;
            }
            state
                .db
                .get_or_create_direct_chat_with_id(&chat_id, &me.id, &shadow.id)?;
            if is_new {
                // The initiator sees «запрос отправлен», the peer's reply (or
                // explicit decision) is what opens the chat.
                state
                    .db
                    .set_request_state(&chat_id, &me.id, REQUEST_STATE_OUTGOING)?;
                state
                    .db
                    .set_request_state(&chat_id, &shadow.id, REQUEST_STATE_INCOMING)?;
            }
            if is_new || refresh {
                if let Some(stamp) = &req.pow {
                    if let Ok(raw) = serde_json::to_string(stamp) {
                        state.db.set_chat_request_pow(&chat_id, Some(&raw))?;
                    }
                }
            }
            let mut chat = state
                .db
                .chats_for_user(&me.id)?
                .into_iter()
                .find(|c| c.id == chat_id)
                .ok_or_else(|| ApiError::internal("chat not found after creation"))?;
            decorate_chat(&state, &mut chat);
            return Ok(Json(chat));
        }
    }
    let peer_name = split_remote_handle(raw)
        .map(|(name, _)| name)
        .or_else(|| valid_username(raw))
        .ok_or_else(|| ApiError::bad_request("некорректный никнейм собеседника"))?;
    let peer = state
        .db
        .lookup_local_recipient(&peer_name)?
        .filter(|peer| {
            state
                .db
                .remote_node_id_for_user(&peer.id)
                .ok()
                .flatten()
                .is_none()
        })
        .ok_or_else(|| ApiError::not_found(format!("пользователь {peer_name} ещё не входил")))?;
    if peer.id == me.id {
        return Err(ApiError::bad_request("нельзя создать чат с самим собой"));
    }
    let chat_id = state.db.get_or_create_direct_chat(&me.id, &peer.id)?;
    let mut chat = state
        .db
        .chats_for_user(&me.id)?
        .into_iter()
        .find(|c| c.id == chat_id)
        .ok_or_else(|| ApiError::internal("chat not found after creation"))?;
    decorate_chat(&state, &mut chat);
    Ok(Json(chat))
}

#[derive(Debug, Deserialize)]
struct UserSearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/users/search?q=&limit=` — registered users the caller may invite.
async fn search_users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<UserSearchQuery>,
) -> Result<Json<Vec<UserSearchResult>>, ApiError> {
    let me = require_user(&state, &headers)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 50);
    Ok(Json(state.db.search_users(&q.q, &me.id, limit)?))
}

/// Resolve a mixed list of user ids and legacy nicknames into unique ids.
/// Unknown ids or nicknames fail the whole request, so a group is never created
/// with a silently missing invitee.
fn resolve_invitees(
    state: &AppState,
    me: &UserDto,
    ids: &[String],
    usernames: &[String],
) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        let Some(user) = state.db.user_by_id(id)? else {
            return Err(ApiError::not_found("пользователь не найден"));
        };
        if user.id == me.id {
            continue;
        }
        if !out.contains(&user.id) {
            out.push(user.id);
        }
    }
    let mut missing = Vec::new();
    for raw in usernames {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let name = valid_username(crate::db::search_input(raw))
            .ok_or_else(|| ApiError::bad_request(format!("некорректный никнейм: {raw}")))?;
        match state.db.lookup_local_recipient(&name)? {
            Some(user) if user.id == me.id => continue,
            Some(user) => {
                if !out.contains(&user.id) {
                    out.push(user.id);
                }
            }
            None => missing.push(name),
        }
    }
    if !missing.is_empty() {
        return Err(ApiError::not_found(format!(
            "пользователи не найдены: {}",
            missing.join(", ")
        )));
    }
    Ok(out)
}

/// A pending invite may never reach someone with a block in either direction.
fn invites_blocked(state: &AppState, a: &str, b: &str) -> DbResult<bool> {
    Ok(state.db.is_blocked(a, b)? || state.db.is_blocked(b, a)?)
}

/// Push one fresh invitation to every active device of the invitee.
fn send_group_invite(state: &AppState, invite_id: &str) {
    let Ok(Some((_, _, _, invitee_id, GroupInviteStatus::Pending))) =
        state.db.group_invite(invite_id)
    else {
        return;
    };
    if let Ok(Some(invite)) = state.db.group_invite_dto(invite_id) {
        state
            .hub
            .send(&invitee_id, &ServerEvent::GroupInviteReceived { invite });
    }
}

/// Tell one user (all of their devices) that an invitation is no longer live.
fn send_group_invite_status(
    state: &AppState,
    user_id: &str,
    invite_id: &str,
    chat_id: &str,
    status: GroupInviteStatus,
) {
    state.hub.send(
        user_id,
        &ServerEvent::GroupInviteUpdated {
            invite_id: invite_id.to_string(),
            chat_id: chat_id.to_string(),
            status,
        },
    );
}

async fn create_group_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateGroupChatRequest>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > 64 {
        return Err(ApiError::bad_request("название группы: 1–64 символа"));
    }
    let description = req.description.as_deref().map(str::trim).unwrap_or("");
    if description.chars().count() > 500 {
        return Err(ApiError::bad_request("описание длиннее 500 символов"));
    }

    let mut legacy_names = req.members.clone();
    legacy_names.extend(req.member_usernames.iter().cloned());
    // `name@node` invitees make the group federated: membership becomes
    // authoritative on this node and every remote member is added directly
    // (there is no cross-node “accept” round trip for a group invite).
    let mut remote_handles: Vec<(String, String)> = Vec::new();
    let mut local_names: Vec<String> = Vec::new();
    for raw in &legacy_names {
        match split_remote_handle(raw) {
            Some((name, node)) if node_ref_is_self(&state, &node) => local_names.push(name),
            Some((name, node)) => {
                if !remote_handles.iter().any(|(n, d)| *n == name && *d == node) {
                    remote_handles.push((name, node));
                }
            }
            None => local_names.push(raw.clone()),
        }
    }
    let invitees = resolve_invitees(&state, &me, &req.invitee_ids, &local_names)?;
    // Resolve every remote member *before* creating anything: an unreachable
    // node, a blocked peer or a recipient who accepts no invitations must not
    // leave a half-created group behind.
    let mut remote_members: Vec<(FederationPeer, FederatedUserKeys)> = Vec::new();
    for (name, node) in &remote_handles {
        let (peer, keys) = resolve_remote_group_member(&state, name, node).await?;
        if !remote_members
            .iter()
            .any(|(p, k)| p.node_id == peer.node_id && k.username == keys.username)
        {
            remote_members.push((peer, keys));
        }
    }
    let federated = !remote_members.is_empty();

    let is_channel = req.is_channel;
    let chat_id = if federated {
        let id = format!("fedgrp-{}", uuid::Uuid::new_v4());
        state.db.create_federated_group_chat(
            &id,
            title,
            is_channel,
            req.comments_enabled && is_channel,
            &state.node.node_id(),
        )?;
        id
    } else {
        state.db.create_group_chat_with_flags(
            title,
            is_channel,
            req.comments_enabled && is_channel,
        )?
    };
    state
        .db
        .add_chat_member_with_role(&chat_id, &me.id, ChatMemberRole::Admin)?;
    if !description.is_empty() {
        state
            .db
            .update_chat_description(&chat_id, Some(description))?;
    }

    // Remote members join immediately; they receive the canonical state below.
    for (peer, keys) in &remote_members {
        let remote_seq = keys
            .migration_cert
            .as_ref()
            .map(|cert| cert.migration_seq as i64)
            .unwrap_or(0);
        let shadow = state
            .db
            .ensure_remote_user_with_identity(
                &peer.node_id,
                &keys.username,
                &keys.display_name,
                keys.avatar_hash.as_deref(),
                &peer.node_name,
                &peer.base_url,
                now_ms(),
                keys.identity_pubkey.as_deref(),
                remote_seq,
            )
            .map_err(map_remote_identity_error)?;
        for device in &keys.devices {
            if let Some(key) = device.public_key.as_deref() {
                state.db.upsert_remote_device(
                    &shadow.id,
                    &peer.node_id,
                    &device.device_id,
                    &device.device_name,
                    key,
                )?;
            }
        }
        state.db.add_chat_member(&chat_id, &shadow.id)?;
    }

    // The creator may start a group alone; everyone here gets a pending invite.
    let mut invited = 0;
    for invitee in &invitees {
        if invites_blocked(&state, &me.id, invitee)? {
            continue;
        }
        if let Some(invite_id) =
            state
                .db
                .create_group_invite(&chat_id, &me.id, invitee, now_ms())?
        {
            send_group_invite(&state, &invite_id);
            invited += 1;
        }
    }

    if federated {
        let state_payload = group_state_payload(&state, &chat_id, &me.username)?;
        for (peer, _) in &remote_members {
            enqueue_group_event(
                &state,
                &peer.node_id,
                federation::EVENT_GROUP_INVITE,
                &state_payload,
            )?;
        }
    }

    let mut chat = state
        .db
        .chats_for_user(&me.id)?
        .into_iter()
        .find(|c| c.id == chat_id)
        .ok_or_else(|| ApiError::internal("group chat not found after creation"))?;
    // The owner node has no `federation_peers` row for itself, so the label is
    // filled from the node config before the client first renders the group.
    decorate_chat(&state, &mut chat);
    info!(
        "[chats] group created id={} title={} invited={}",
        chat_id, title, invited
    );
    Ok(Json(chat))
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    chat_id: String,
    #[serde(default)]
    after_seq: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

async fn list_messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<MessagesQuery>,
) -> Result<Json<Vec<MessageDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &q.chat_id, &me.id)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 1000);
    // Cleared history stays hidden even if the device asks from seq 0.
    let floor = state
        .db
        .cleared_before_seq(&q.chat_id, &me.id)?
        .max(q.after_seq.unwrap_or(0));
    Ok(Json(state.db.messages_after(&q.chat_id, floor, limit)?))
}

#[derive(Debug, Deserialize)]
struct DeletionsQuery {
    #[serde(default)]
    after: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/chats/:id/deletions?after=<deleted_at>` — tombstones of a chat.
///
/// `messages?after_seq=` only ever returns live rows, so a device that missed a
/// `MessageDeleted` frame had no way to learn about it. This cursor is
/// independent of `seq` and survives arbitrarily long offline periods.
async fn list_deletions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Query(q): Query<DeletionsQuery>,
) -> Result<Json<Vec<MessageDeletionDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 2000);
    Ok(Json(state.db.deletions_since(
        &chat_id,
        q.after.unwrap_or(0),
        limit,
    )?))
}

/// `POST /api/chats/:id/clear` — remember this account's “Очистить историю”
/// boundary. The relay stores only the integer and mirrors it to the same
/// user's other sessions; the peer's history is never touched.
async fn clear_chat_history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<ClearChatHistoryRequest>,
) -> Result<Json<ChatDto>, ApiError> {
    let (me, session_id) = require_auth(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    let boundary = state
        .db
        .set_cleared_before_seq(&chat_id, &me.id, req.cleared_before_seq)?;
    if boundary.1 {
        state.hub.send_except_session(
            &me.id,
            &session_id,
            &ServerEvent::ChatHistoryCleared {
                chat_id: chat_id.clone(),
                cleared_before_seq: boundary.0,
            },
        );
    }
    chat_snapshot_for(&state, &chat_id, &me.id)
        .map(Json)
        .ok_or_else(|| ApiError::internal("chat vanished after clear"))
}

async fn chat_federation_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<GroupFederationStatus>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    let Some(owner) = state.db.chat_owner_node(&chat_id)? else {
        return Ok(Json(GroupFederationStatus {
            federated: false,
            owner_node_id: None,
            owner_node_name: None,
            owner_node_url: None,
            reachable: true,
            pending_events: 0,
            last_error: None,
        }));
    };
    // A local chat is owned by this very node: everything answers immediately.
    if owner == state.node.node_id() {
        return Ok(Json(GroupFederationStatus {
            federated: true,
            owner_node_id: Some(owner),
            owner_node_name: Some(state.config.node_name.clone()),
            owner_node_url: Some(state.advertised_url()),
            reachable: true,
            pending_events: 0,
            last_error: None,
        }));
    }
    // Passive check only: a silent owner shows as `reachable: false` when the
    // last outbox delivery to it failed, without pinging it from a GET.
    let peer = state.db.federation_peer_by_node_id(&owner)?;
    let owner_node_name = peer.as_ref().map(|peer| peer.node_name.clone());
    let owner_node_url = peer
        .as_ref()
        .map(|peer| peer.base_url.clone())
        .filter(|url| !url.trim().is_empty());
    let (reachable, last_error) = match peer {
        Some(peer) => (
            peer.trust_state != federation::TRUST_BLOCKED && peer.last_error.is_none(),
            peer.last_error,
        ),
        None => (true, None),
    };
    Ok(Json(GroupFederationStatus {
        federated: true,
        owner_node_id: Some(owner.clone()),
        owner_node_name,
        owner_node_url,
        reachable,
        pending_events: state.db.federation_outbox_pending_for(&owner)?,
        last_error,
    }))
}

async fn chat_member_keys(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<Vec<ChatMemberKey>>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    Ok(Json(state.db.chat_member_keys(&chat_id)?))
}

async fn update_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<UpdateChatRequest>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    if req.title.is_none() && req.description.is_none() {
        return Err(ApiError::bad_request("нечего обновлять"));
    }

    let kind = state
        .db
        .chat_kind(&chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;

    if kind == ChatKind::Group && is_foreign_group(&state, &chat_id) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "group_owner_required",
            "настройки федеративной группы меняет узел-владелец".to_string(),
        ));
    }

    if let Some(raw_title) = req.title.as_deref() {
        // Renaming is reserved for group admins.
        require_group_admin(&state, &chat_id, &me)?;
        let title = raw_title.trim();
        if title.is_empty() {
            return Err(ApiError::bad_request("название не может быть пустым"));
        }
        if title.chars().count() > 64 {
            return Err(ApiError::bad_request("название длиннее 64 символов"));
        }
        state.db.update_chat_title(&chat_id, title)?;
        let line = if setup::language_is_russian() {
            format!("{} изменил(а) название на «{}»", me.username, title)
        } else {
            format!("{} changed the group name to ‘{}’", me.username, title)
        };
        let msg = state
            .db
            .insert_system_message(&chat_id, &me.id, &line, now_ms())?;
        broadcast_system(&state, &chat_id, &msg);
    }

    if let Some(raw_description) = req.description.as_deref() {
        // In a group only an admin may edit the description; in a direct chat
        // either participant can.
        if kind == ChatKind::Group {
            require_group_admin(&state, &chat_id, &me)?;
        }
        let trimmed = raw_description.trim();
        if trimmed.chars().count() > 500 {
            return Err(ApiError::bad_request("описание длиннее 500 символов"));
        }
        let value = (!trimmed.is_empty()).then_some(trimmed);
        state.db.update_chat_description(&chat_id, value)?;
    }

    broadcast_chat_state(&state, &chat_id);
    chat_snapshot_for(&state, &chat_id, &me.id)
        .map(Json)
        .ok_or_else(|| ApiError::internal("chat vanished after update"))
}

/// `PATCH /api/chats/:id/channel` — owner/admin of a regular group toggles the
/// news-channel flags. The official channel is managed by the server itself.
async fn update_channel_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<UpdateChannelSettingsRequest>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    let Some((_, _, is_official)) = state.db.chat_channel_flags(&chat_id)? else {
        return Err(ApiError::not_found("chat not found"));
    };
    if is_official {
        return Err(ApiError::forbidden(
            "официальный канал настраивается только администратором сервера",
        ));
    }
    require_group_admin(&state, &chat_id, &me)?;
    if req.is_channel.is_none() && req.comments_enabled.is_none() {
        return Err(ApiError::bad_request("нечего обновлять"));
    }
    state
        .db
        .set_channel_settings(&chat_id, req.is_channel, req.comments_enabled)?;
    broadcast_chat_state(&state, &chat_id);
    chat_snapshot_for(&state, &chat_id, &me.id)
        .map(Json)
        .ok_or_else(|| ApiError::internal("chat vanished after channel update"))
}

#[derive(Debug, Deserialize)]
struct CommentsQuery {
    #[serde(default)]
    before_seq: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `GET /api/chats/:id/posts/:post_id/comments` — history-style pagination of
/// one channel thread, oldest last (clients reverse for rendering).
async fn list_post_comments(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((chat_id, post_id)): Path<(String, String)>,
    Query(q): Query<CommentsQuery>,
) -> Result<Json<Vec<MessageDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    let Some((is_channel, _, _)) = state.db.chat_channel_flags(&chat_id)? else {
        return Err(ApiError::not_found("chat not found"));
    };
    if !is_channel {
        return Err(ApiError::bad_request("это не канал"));
    }
    match state.db.message_thread(&chat_id, &post_id)? {
        Some((None, false)) => {}
        _ => return Err(ApiError::not_found("пост не найден")),
    }
    // A cleared boundary also hides older comments; never page below it.
    let boundary = state.db.cleared_before_seq(&chat_id, &me.id)?;
    if q.before_seq.is_some_and(|before| before <= boundary) {
        return Ok(Json(Vec::new()));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    Ok(Json(state.db.comments_for_post(
        &chat_id,
        &post_id,
        q.before_seq,
        limit,
    )?))
}

/// `POST /api/chats/:id/views` — idempotent unique-viewer accounting for feed
/// posts. Foreign ids are silently skipped.
async fn mark_channel_views(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<ChannelViewsRequest>,
) -> Result<Json<ChannelViewsResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_chat_member(&state, &chat_id, &me.id)?;
    if state.db.chat_crypto_mode(&chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    let Some((is_channel, _, _)) = state.db.chat_channel_flags(&chat_id)? else {
        return Err(ApiError::not_found("chat not found"));
    };
    if !is_channel {
        return Err(ApiError::bad_request("это не канал"));
    }
    if req.message_ids.len() > 500 {
        return Err(ApiError::bad_request("слишком много сообщений за раз"));
    }
    let ids: Vec<String> = req
        .message_ids
        .into_iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    let counts = state.db.record_message_views(&chat_id, &ids, &me.id)?;
    Ok(Json(ChannelViewsResponse {
        views: counts
            .into_iter()
            .map(|(message_id, views_count)| ChannelViewCount {
                message_id,
                views_count,
            })
            .collect(),
    }))
}

/// Render the optional bold headline above the body without adding a column:
/// the client's safe rich-text parser renders the leading `**…**` line.
fn official_post_body(text: &str, title: Option<&str>) -> String {
    match title.map(str::trim).filter(|title| !title.is_empty()) {
        Some(title) => format!("**{title}**\n{text}"),
        None => text.to_string(),
    }
}

/// `POST /api/admin/official-news` — node administrator publishes a plaintext
/// post to the built-in «Объявления узла» channel for every current and future
/// account.
async fn publish_official_news(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<OfficialNewsRequest>,
) -> Result<Json<OfficialNewsResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let chat_id = state
        .db
        .official_channel_id()?
        .ok_or_else(|| ApiError::not_found("канал объявлений не настроен"))?;
    let text = req.text.trim();
    if text.is_empty() {
        return Err(ApiError::bad_request("пустой текст объявления"));
    }
    if text.chars().count() > 4000 {
        return Err(ApiError::bad_request("объявление длиннее 4000 символов"));
    }
    let body = official_post_body(text, req.title.as_deref());
    let message_id = uuid::Uuid::new_v4().to_string();
    let seq = state.db.insert_thread_message(
        &message_id,
        &chat_id,
        &me.id,
        MessageKind::Text,
        Some(&body),
        None,
        None,
        now_ms(),
        None,
        None,
    )?;
    let message = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::internal("news post vanished after insert"))?;
    for member in state.db.chat_member_ids(&chat_id)? {
        let recipient_chat = chat_snapshot_for(&state, &chat_id, &member);
        state.hub.send(
            &member,
            &ServerEvent::NewMessage {
                message: message.clone(),
                chat: recipient_chat,
            },
        );
        if member != me.id {
            push_offline(
                &state,
                &member,
                PushKind::Message,
                &chat_id,
                &me.display_name,
            );
            push_web_offline(&state, &member, "message", &chat_id);
        }
    }
    if req.pin {
        state.db.set_pinned_message(&chat_id, Some(&message_id))?;
        broadcast_pin(&state, &chat_id, Some(&message_id));
    }
    info!(
        "[announcements] published id={} chat={} by={}",
        message_id, chat_id, me.username
    );
    Ok(Json(OfficialNewsResponse {
        chat_id,
        message_id,
        seq,
    }))
}

/// `PATCH /api/admin/official-news/:message_id` — edit an already published
/// announcement in place.
async fn edit_official_news(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(message_id): Path<String>,
    Json(req): Json<EditOfficialNewsRequest>,
) -> Result<Json<MessageDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_server_admin(&me)?;
    let chat_id = state
        .db
        .official_channel_id()?
        .ok_or_else(|| ApiError::not_found("канал объявлений не настроен"))?;
    let existing = state
        .db
        .message_by_id(&message_id)?
        .filter(|message| message.chat_id == chat_id && message.thread_root_id.is_none())
        .filter(|message| !message.deleted && message.kind == MessageKind::Text)
        .ok_or_else(|| ApiError::not_found("объявление не найдено"))?;
    let text = req.text.trim();
    if text.is_empty() {
        return Err(ApiError::bad_request("пустой текст объявления"));
    }
    if text.chars().count() > 4000 {
        return Err(ApiError::bad_request("объявление длиннее 4000 символов"));
    }
    let body = official_post_body(text, req.title.as_deref());
    state
        .db
        .set_message_body(&existing.id, Some(&body), now_ms())?;
    let message = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::internal("news post vanished after edit"))?;
    for member in state.db.chat_member_ids(&chat_id)? {
        state.hub.send(
            &member,
            &ServerEvent::MessageEdited {
                message: message.clone(),
            },
        );
    }
    Ok(Json(message))
}

async fn add_member(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<AddMemberRequest>,
) -> Result<Json<Vec<ChatMemberKey>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    let username = crate::db::search_input(&req.username);
    let handle = split_remote_handle(username);
    if let Some((name, node_ref)) = handle
        .as_ref()
        .filter(|(_, node)| !node_ref_is_self(&state, node))
    {
        let (peer, keys) = resolve_remote_group_member(&state, name, node_ref).await?;
        let member = federation::GroupMemberPayload {
            node_id: peer.node_id.clone(),
            username: keys.username.clone(),
            display_name: keys.display_name.clone(),
            avatar_hash: keys.avatar_hash.clone(),
            role: ChatMemberRole::Member.as_str().to_string(),
            devices: keys.devices.clone(),
            identity_pubkey: keys.identity_pubkey.clone(),
        };
        if is_foreign_group(&state, &chat_id) {
            // A member node only relays the request; the owner decides.
            enqueue_group_member_request(&state, &chat_id, &me, "request_add", Some(member), None)?;
            return Ok(Json(state.db.chat_member_keys(&chat_id)?));
        }
        let remote_seq = keys
            .migration_cert
            .as_ref()
            .map(|cert| cert.migration_seq as i64)
            .unwrap_or(0);
        let shadow = state
            .db
            .ensure_remote_user_with_identity(
                &peer.node_id,
                &keys.username,
                &keys.display_name,
                keys.avatar_hash.as_deref(),
                &peer.node_name,
                &peer.base_url,
                now_ms(),
                keys.identity_pubkey.as_deref(),
                remote_seq,
            )
            .map_err(map_remote_identity_error)?;
        if state.db.is_member(&chat_id, &shadow.id)? {
            return Err(ApiError::bad_request("пользователь уже в группе"));
        }
        for device in &keys.devices {
            if let Some(key) = device.public_key.as_deref() {
                state.db.upsert_remote_device(
                    &shadow.id,
                    &peer.node_id,
                    &device.device_id,
                    &device.device_name,
                    key,
                )?;
            }
        }
        state
            .db
            .add_owned_remote_member(&chat_id, &state.node.node_id(), &shadow.id)?;
        broadcast_group_state(
            &state,
            &chat_id,
            &me.username,
            "added",
            Some(member),
            std::slice::from_ref(&peer.node_id),
        )?;
        return Ok(Json(state.db.chat_member_keys(&chat_id)?));
    }
    let username = handle.as_ref().map_or(username, |(name, _)| name);
    let Some(user) = state.db.lookup_local_recipient(username)? else {
        return Err(ApiError::not_found("пользователь не найден"));
    };
    if is_foreign_group(&state, &chat_id) {
        let member = federation::GroupMemberPayload {
            node_id: state.node.node_id(),
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            avatar_hash: user.avatar_hash.clone(),
            role: ChatMemberRole::Member.as_str().to_string(),
            devices: state.db.devices_for_user(&user.id)?,
            identity_pubkey: state
                .db
                .user_identity(&user.id)?
                .and_then(|row| row.identity_pubkey),
        };
        enqueue_group_member_request(&state, &chat_id, &me, "request_add", Some(member), None)?;
        return Ok(Json(state.db.chat_member_keys(&chat_id)?));
    }
    if state.db.is_member(&chat_id, &user.id)? {
        return Err(ApiError::bad_request("пользователь уже в группе"));
    }
    if state.db.has_pending_group_invite(&chat_id, &user.id)? {
        return Err(ApiError::bad_request("приглашение уже отправлено"));
    }
    if invites_blocked(&state, &me.id, &user.id)? {
        return Err(ApiError::bad_request("пользователь недоступен"));
    }
    let invite_id = state
        .db
        .create_group_invite(&chat_id, &me.id, &user.id, now_ms())?
        .ok_or_else(|| ApiError::bad_request("приглашение уже отправлено"))?;
    send_group_invite(&state, &invite_id);
    // Legacy endpoint: membership still only changes when the invitee accepts.
    Ok(Json(state.db.chat_member_keys(&chat_id)?))
}

/// `POST /api/chats/:id/invites` — admin invites registered users by id.
async fn invite_members(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<CreateInvitesRequest>,
) -> Result<Json<Vec<GroupInviteInfo>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    for raw in &req.user_ids {
        let user_id = raw.trim();
        if user_id.is_empty() || user_id == me.id {
            continue;
        }
        let Some(user) = state.db.user_by_id(user_id)? else {
            continue;
        };
        if state.db.is_member(&chat_id, &user.id)? {
            continue;
        }
        if state.db.has_pending_group_invite(&chat_id, &user.id)? {
            continue;
        }
        if invites_blocked(&state, &me.id, &user.id)? {
            continue;
        }
        if let Some(invite_id) =
            state
                .db
                .create_group_invite(&chat_id, &me.id, &user.id, now_ms())?
        {
            send_group_invite(&state, &invite_id);
        }
    }
    Ok(Json(state.db.pending_group_invites(&chat_id)?))
}

/// `GET /api/chats/:id/invites` — admin: pending invites of this group.
async fn list_chat_invites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<Vec<GroupInviteInfo>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    Ok(Json(state.db.pending_group_invites(&chat_id)?))
}

/// `DELETE /api/chats/:id/invites/:invite_id` — admin revokes a pending invite.
async fn cancel_group_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((chat_id, invite_id)): Path<(String, String)>,
) -> Result<Json<Vec<GroupInviteInfo>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    let Some((_, invite_chat, _, invitee_id, status)) = state.db.group_invite(&invite_id)? else {
        return Err(ApiError::not_found("приглашение не найдено"));
    };
    if invite_chat != chat_id {
        return Err(ApiError::not_found("приглашение не найдено"));
    }
    if status != GroupInviteStatus::Pending {
        return Err(ApiError::bad_request("приглашение уже не активно"));
    }
    if !state
        .db
        .finish_group_invite(&invite_id, None, GroupInviteStatus::Cancelled, now_ms())?
    {
        return Err(ApiError::bad_request("приглашение уже не активно"));
    }
    send_group_invite_status(
        &state,
        &invitee_id,
        &invite_id,
        &chat_id,
        GroupInviteStatus::Cancelled,
    );
    Ok(Json(state.db.pending_group_invites(&chat_id)?))
}

/// `GET /api/group-invites` — incoming pending invites of the caller.
async fn list_group_invites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<messeger_shared::GroupInviteDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    Ok(Json(state.db.incoming_group_invites(&me.id)?))
}

fn invite_destination(is_channel: bool) -> &'static str {
    if is_channel {
        "в канал"
    } else {
        "в группу"
    }
}

#[test]
fn qa063_invite_text() {
    assert_eq!(invite_destination(true), "в канал");
    assert_eq!(invite_destination(false), "в группу");
}

/// `POST /api/group-invites/:id/accept` — the invitee joins the group.
async fn accept_group_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(invite_id): Path<String>,
) -> Result<Json<ChatDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let Some((_, chat_id, _, invitee_id, status)) = state.db.group_invite(&invite_id)? else {
        return Err(ApiError::not_found("приглашение не найдено"));
    };
    if invitee_id != me.id {
        // Do not leak someone else's invite.
        return Err(ApiError::not_found("приглашение не найдено"));
    }
    if status != GroupInviteStatus::Pending {
        return Err(ApiError::bad_request("приглашение уже обработано"));
    }
    if state.db.chat_kind(&chat_id)? != Some(ChatKind::Group) {
        let _ = state.db.finish_group_invite(
            &invite_id,
            Some(&me.id),
            GroupInviteStatus::Cancelled,
            now_ms(),
        );
        return Err(ApiError::not_found("группа больше не существует"));
    }
    let Some(chat_id) =
        state
            .db
            .accept_group_invite(&invite_id, &me.id, ChatMemberRole::Member, now_ms())?
    else {
        return Err(ApiError::bad_request("приглашение уже обработано"));
    };

    let channel = matches!(
        state.db.chat_channel_flags(&chat_id)?,
        Some((true, _, _) | (_, _, true))
    );
    let line = if setup::language_is_russian() {
        let destination = invite_destination(channel);
        format!("{} принял(а) приглашение {}", me.username, destination)
    } else {
        let destination = if channel { "the channel" } else { "the group" };
        format!(
            "{} joined via an invitation to {}",
            me.username, destination
        )
    };
    let msg = state
        .db
        .insert_system_message(&chat_id, &me.id, &line, now_ms())?;
    broadcast_system(&state, &chat_id, &msg);

    // The new member's devices need the chat before the next message arrives.
    if let Some(chat) = chat_snapshot_for(&state, &chat_id, &me.id) {
        state.hub.send(&me.id, &ServerEvent::ChatCreated { chat });
    }
    let keys = state.db.chat_member_keys(&chat_id).unwrap_or_default();
    for member in state.db.chat_member_ids(&chat_id).unwrap_or_default() {
        state.hub.send(
            &member,
            &ServerEvent::ChatMembersUpdated {
                chat_id: chat_id.clone(),
                members: keys.clone(),
            },
        );
        state.hub.send(
            &member,
            &ServerEvent::DeviceKeysUpdated {
                chat_id: chat_id.clone(),
                members: keys.clone(),
            },
        );
    }
    send_group_invite_status(
        &state,
        &me.id,
        &invite_id,
        &chat_id,
        GroupInviteStatus::Accepted,
    );
    // In a federated group the owner re-broadcasts the canonical membership so
    // every member node learns about the accepted invite and re-wraps keys.
    if state.db.chat_owner_node(&chat_id)?.as_deref() == Some(state.node.node_id().as_str()) {
        let member = member_payload_for_user(&state, &chat_id, &me)?;
        broadcast_group_state(&state, &chat_id, &me.username, "added", Some(member), &[])?;
    }
    let inviter_id = state
        .db
        .group_invite(&invite_id)?
        .map(|(_, _, inviter, _, _)| inviter)
        .unwrap_or_default();
    if !inviter_id.is_empty() && inviter_id != me.id {
        send_group_invite_status(
            &state,
            &inviter_id,
            &invite_id,
            &chat_id,
            GroupInviteStatus::Accepted,
        );
    }

    chat_snapshot_for(&state, &chat_id, &me.id)
        .map(Json)
        .ok_or_else(|| ApiError::internal("chat vanished after accepting the invite"))
}

/// `POST /api/group-invites/:id/decline` — the invitee refuses the invite.
async fn decline_group_invite(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(invite_id): Path<String>,
) -> Result<Json<Vec<GroupInviteDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    let Some((_, chat_id, inviter_id, invitee_id, status)) = state.db.group_invite(&invite_id)?
    else {
        return Err(ApiError::not_found("приглашение не найдено"));
    };
    if invitee_id != me.id {
        return Err(ApiError::not_found("приглашение не найдено"));
    }
    if status != GroupInviteStatus::Pending {
        return Err(ApiError::bad_request("приглашение уже обработано"));
    }
    if !state.db.finish_group_invite(
        &invite_id,
        Some(&me.id),
        GroupInviteStatus::Declined,
        now_ms(),
    )? {
        return Err(ApiError::bad_request("приглашение уже обработано"));
    }
    send_group_invite_status(
        &state,
        &me.id,
        &invite_id,
        &chat_id,
        GroupInviteStatus::Declined,
    );
    if inviter_id != me.id {
        send_group_invite_status(
            &state,
            &inviter_id,
            &invite_id,
            &chat_id,
            GroupInviteStatus::Declined,
        );
    }
    Ok(Json(state.db.incoming_group_invites(&me.id)?))
}

fn remove_call_member(state: &Arc<AppState>, chat_id: &str, user_id: &str) -> Result<(), ApiError> {
    state.db.remove_chat_member(chat_id, user_id)?;
    for device in state.federated_calls.remotes_for_user(chat_id, user_id) {
        crate::media::evict_device(
            state,
            chat_id,
            &device.node_id,
            &device.device_id,
            "участник покинул группу",
        );
    }
    if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
        sfu.kick_user(chat_id, user_id);
    }
    Ok(())
}

async fn kick_member(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((chat_id, user_id)): Path<(String, String)>,
) -> Result<Json<Vec<ChatMemberKey>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    if user_id == me.id {
        return Err(ApiError::bad_request(
            "чтобы выйти самому, используйте «Выйти из группы»",
        ));
    }
    let Some(target) = state.db.user_by_id(&user_id)? else {
        return Err(ApiError::not_found("пользователь не найден"));
    };
    if !state.db.is_member(&chat_id, &user_id)? {
        return Err(ApiError::not_found("пользователь не в группе"));
    }
    if is_foreign_group(&state, &chat_id) {
        let member = member_payload_for_user(&state, &chat_id, &target)?;
        enqueue_group_member_request(&state, &chat_id, &me, "request_remove", Some(member), None)?;
        return Ok(Json(state.db.chat_member_keys(&chat_id)?));
    }
    let target_is_admin = state
        .db
        .chat_member_role(&chat_id, &user_id)?
        .map(|r| r.is_admin())
        .unwrap_or(false);
    if target_is_admin && state.db.admin_count(&chat_id)? <= 1 {
        return Err(ApiError::bad_request(
            "нельзя исключить последнего администратора",
        ));
    }
    remove_call_member(&state, &chat_id, &user_id)?;
    send_chat_removed(&state, &chat_id, &user_id);
    let member = member_payload_for_user(&state, &chat_id, &target)?;
    let line = if setup::language_is_russian() {
        format!("{} исключил(а) {}", me.username, target.username)
    } else {
        format!("{} removed {} from the group", me.username, target.username)
    };
    let msg = state
        .db
        .insert_system_message(&chat_id, &me.id, &line, now_ms())?;
    broadcast_system(&state, &chat_id, &msg);
    broadcast_chat_state(&state, &chat_id);
    if state.db.chat_owner_node(&chat_id)?.is_some() {
        state.db.bump_chat_key_epoch(&chat_id)?;
        // The kicked node is no longer in `group_remote_nodes`, yet it must learn
        // that its user is gone — otherwise it keeps a ghost group.
        let extra: Vec<String> = state
            .db
            .remote_node_id_for_user(&user_id)?
            .into_iter()
            .collect();
        broadcast_group_state(
            &state,
            &chat_id,
            &me.username,
            "removed",
            Some(member),
            &extra,
        )?;
    }
    Ok(Json(state.db.chat_member_keys(&chat_id)?))
}

async fn set_member_role(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((chat_id, user_id)): Path<(String, String)>,
    Json(req): Json<SetRoleRequest>,
) -> Result<Json<Vec<ChatMemberKey>>, ApiError> {
    let me = require_user(&state, &headers)?;
    require_group_admin(&state, &chat_id, &me)?;
    let Some(target) = state.db.user_by_id(&user_id)? else {
        return Err(ApiError::not_found("пользователь не найден"));
    };
    let current = state
        .db
        .chat_member_role(&chat_id, &user_id)?
        .ok_or_else(|| ApiError::not_found("пользователь не в группе"))?;
    if current == req.role {
        return Ok(Json(state.db.chat_member_keys(&chat_id)?));
    }
    if is_foreign_group(&state, &chat_id) {
        let member = member_payload_for_user(&state, &chat_id, &target)?;
        enqueue_group_member_request(
            &state,
            &chat_id,
            &me,
            "request_role",
            Some(member),
            Some(req.role.as_str().to_string()),
        )?;
        return Ok(Json(state.db.chat_member_keys(&chat_id)?));
    }
    if current.is_admin() && !req.role.is_admin() && state.db.admin_count(&chat_id)? <= 1 {
        return Err(ApiError::bad_request(
            "нельзя снять права с последнего администратора",
        ));
    }
    state
        .db
        .set_chat_member_role(&chat_id, &user_id, req.role)?;
    let ru = setup::language_is_russian();
    let line = if req.role.is_admin() {
        if ru {
            format!(
                "{} назначил(а) {} администратором",
                me.username, target.username
            )
        } else {
            format!("{} made {} an administrator", me.username, target.username)
        }
    } else {
        if ru {
            format!(
                "{} снял(а) права администратора с {}",
                me.username, target.username
            )
        } else {
            format!(
                "{} removed {}'s administrator role",
                me.username, target.username
            )
        }
    };
    let msg = state
        .db
        .insert_system_message(&chat_id, &me.id, &line, now_ms())?;
    broadcast_system(&state, &chat_id, &msg);
    broadcast_chat_state(&state, &chat_id);
    if state.db.chat_owner_node(&chat_id)?.is_some() {
        let member = member_payload_for_user(&state, &chat_id, &target)?;
        broadcast_group_state(&state, &chat_id, &me.username, "role", Some(member), &[])?;
    }
    Ok(Json(state.db.chat_member_keys(&chat_id)?))
}

async fn leave_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let me = require_user(&state, &headers)?;
    let kind = state
        .db
        .chat_kind(&chat_id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    if kind != ChatKind::Group {
        return Err(ApiError::bad_request("выйти можно только из группы"));
    }
    let role = state
        .db
        .chat_member_role(&chat_id, &me.id)?
        .ok_or_else(|| ApiError::not_found("chat not found"))?;
    let was_last_admin = role.is_admin() && state.db.admin_count(&chat_id)? <= 1;
    let foreign = is_foreign_group(&state, &chat_id);
    let leaving_member = if foreign {
        None
    } else {
        Some(member_payload_for_user(&state, &chat_id, &me)?)
    };
    if foreign {
        if let Some(owner) = state.db.chat_owner_node(&chat_id)? {
            let leave = GroupLeavePayload {
                chat_id: chat_id.clone(),
                owner_node_id: owner.clone(),
                sender_node_id: state.node.node_id(),
                username: me.username.clone(),
            };
            enqueue_group_event(&state, &owner, federation::EVENT_GROUP_LEAVE, &leave)?;
        }
    }
    let _snapshot = foreign.then(|| {
        state
            .db
            .group_snapshots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    });
    state.db.remove_chat_member(&chat_id, &me.id)?;
    if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
        sfu.kick_user(&chat_id, &me.id);
    }
    send_chat_removed(&state, &chat_id, &me.id);

    if foreign {
        if !group_local_members(&state, &chat_id)?.is_empty() {
            broadcast_chat_state(&state, &chat_id);
            return Ok(Json(serde_json::json!({ "closed": false })));
        }
        state.db.delete_chat(&chat_id)?;
        if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
            sfu.leave_chat(&chat_id);
        }
        return Ok(Json(serde_json::json!({ "closed": false })));
    }

    let remaining = state.db.member_count(&chat_id)?;
    // Keep the feed and its revision history even if every reader leaves.
    if remaining == 0 && chat_id == crate::community::CHAT {
        return Ok(Json(serde_json::json!({ "closed": false })));
    }
    if remaining == 0 {
        // Nobody left: the owner first tells every remaining member node that
        // the group is gone (an empty member list makes their projection vanish
        // too), then closes locally.
        if state.db.chat_owner_node(&chat_id)?.as_deref() == Some(state.node.node_id().as_str()) {
            if let Ok(payload) = group_state_payload(&state, &chat_id, &me.username) {
                for node in group_remote_nodes(&state, &chat_id).unwrap_or_default() {
                    let update = federation::GroupMemberUpdatedPayload {
                        state: payload.clone(),
                        action: "closed".to_string(),
                        member: None,
                        role: None,
                    };
                    let _ = enqueue_group_event(
                        &state,
                        &node,
                        federation::EVENT_GROUP_MEMBER_UPDATED,
                        &update,
                    );
                }
            }
        }
        state.db.delete_chat(&chat_id)?;
        if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
            sfu.leave_chat(&chat_id);
        }
        return Ok(Json(serde_json::json!({ "closed": true })));
    }
    if was_last_admin {
        // Keep the group manageable: hand admin to the earliest member.
        if let Some(next) = state.db.earliest_member(&chat_id)? {
            state
                .db
                .set_chat_member_role(&chat_id, &next, ChatMemberRole::Admin)?;
        }
    }
    let line = if setup::language_is_russian() {
        format!("{} вышел(ла) из группы", me.username)
    } else {
        format!("{} left the group", me.username)
    };
    let msg = state
        .db
        .insert_system_message(&chat_id, &me.id, &line, now_ms())?;
    broadcast_system(&state, &chat_id, &msg);
    broadcast_chat_state(&state, &chat_id);
    if state.db.chat_owner_node(&chat_id)?.is_some() {
        state.db.bump_chat_key_epoch(&chat_id)?;
        broadcast_group_state(
            &state,
            &chat_id,
            &me.username,
            "removed",
            leaving_member,
            &[],
        )?;
    }
    Ok(Json(serde_json::json!({ "closed": false })))
}

async fn edit_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(message_id): Path<String>,
    Json(req): Json<EditMessageRequest>,
) -> Result<Json<MessageDto>, ApiError> {
    let me = require_user(&state, &headers)?;
    let existing = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::not_found("сообщение не найдено"))?;
    if !state.db.is_member(&existing.chat_id, &me.id)? {
        return Err(ApiError::not_found("сообщение не найдено"));
    }
    if state.db.chat_crypto_mode(&existing.chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    if existing.kind != MessageKind::Text || existing.deleted {
        return Err(ApiError::bad_request("это сообщение нельзя редактировать"));
    }
    let is_official = state
        .db
        .chat_channel_flags(&existing.chat_id)?
        .map(|(_is_channel, _comments_enabled, is_official)| is_official)
        .unwrap_or(false);
    if is_official {
        // The official channel is plaintext and server-managed: any admin may
        // edit any post (including one authored by another admin or a system
        // account). Ordinary members never reach here.
        let is_admin = state
            .db
            .chat_member_role(&existing.chat_id, &me.id)?
            .map(|role| role.is_admin())
            .unwrap_or(false);
        if !is_admin {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "редактировать посты канала может только администратор",
            ));
        }
        if req.envelope.is_some() {
            return Err(ApiError::bad_request(
                "официальный канал публикует открытые сообщения",
            ));
        }
        let body = req
            .body
            .as_deref()
            .map(str::trim)
            .filter(|body| !body.is_empty())
            .ok_or_else(|| ApiError::bad_request("пустой текст поста"))?;
        state
            .db
            .set_message_body(&message_id, Some(body), now_ms())?;
    } else {
        if existing.sender_id != me.id {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "редактировать можно только свои сообщения",
            ));
        }
        let envelope = req
            .envelope
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("нужен e2e-конверт"))?;
        crate::db::validate_e2e_envelope(envelope).map_err(ApiError::bad_request)?;
        let envelope_json = serde_json::to_string(envelope)
            .map_err(|e| ApiError::bad_request(format!("e2e envelope: {e}")))?;
        state
            .db
            .edit_message(&message_id, &envelope_json, now_ms())?;
    }
    let message = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::internal("message vanished after edit"))?;
    // Send to every session of every member, including the editor's own other
    // devices: a channel admin editing a post authored by someone else must not
    // leave stale copies behind. The event is idempotent.
    for member in state.db.chat_member_ids(&existing.chat_id)? {
        state.hub.send(
            &member,
            &ServerEvent::MessageEdited {
                message: message.clone(),
            },
        );
    }
    info!(
        "[messages] edited id={} chat={} by={} official={is_official}",
        message_id, existing.chat_id, me.username
    );
    if state.db.chat_owner_node(&existing.chat_id)?.is_some() {
        dispatch_group_action_event(
            &state,
            &me,
            &existing.chat_id,
            "edit",
            Some(&message_id),
            req.envelope.clone(),
            None,
            None,
        );
    }
    Ok(Json(message))
}

async fn delete_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(message_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let me = require_user(&state, &headers)?;
    let existing = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::not_found("сообщение не найдено"))?;
    if !state.db.is_member(&existing.chat_id, &me.id)? {
        return Err(ApiError::not_found("сообщение не найдено"));
    }
    if state.db.chat_crypto_mode(&existing.chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    let kind = state
        .db
        .chat_kind(&existing.chat_id)?
        .unwrap_or(ChatKind::Direct);
    let is_author = existing.sender_id == me.id;
    let is_group_admin = kind == ChatKind::Group
        && state
            .db
            .chat_member_role(&existing.chat_id, &me.id)?
            .map(|r| r.is_admin())
            .unwrap_or(false);
    if !is_author && !is_group_admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "удалить для всех может только автор или администратор",
        ));
    }
    let was_pinned =
        state.db.pinned_message_id(&existing.chat_id)?.as_deref() == Some(message_id.as_str());
    let deleted_at = state.db.delete_message_for_all(&message_id)?;
    // Unlink relay blobs immediately; nobody needs them any more.
    let relay = state.relay.clone();
    let stale = message_id.clone();
    let _ = tokio::task::spawn_blocking(move || relay.delete_blobs_for_message(&stale)).await;
    // Every session of every member, including the other devices of the author
    // and the author's own current connection. `send_except_session` used to
    // skip the whole author account, so a second device kept the bubble forever.
    for member in state.db.chat_member_ids(&existing.chat_id)? {
        state.hub.send(
            &member,
            &ServerEvent::MessageDeleted {
                message_id: message_id.clone(),
                chat_id: existing.chat_id.clone(),
                deleted_by: me.id.clone(),
                deleted_at,
                thread_root_id: existing.thread_root_id.clone(),
            },
        );
    }
    if was_pinned {
        broadcast_pin(&state, &existing.chat_id, None);
    }
    info!(
        "[messages] deleted-for-all id={} chat={} by={} admin={}",
        message_id,
        existing.chat_id,
        me.username,
        is_group_admin && !is_author
    );
    if state.db.chat_owner_node(&existing.chat_id)?.is_some() {
        dispatch_group_action_event(
            &state,
            &me,
            &existing.chat_id,
            "delete",
            Some(&message_id),
            None,
            None,
            None,
        );
    }
    if let Some(root_id) = existing.thread_root_id.clone() {
        let count = state.db.comments_count(&existing.chat_id, &root_id)?;
        broadcast_thread_update(&state, &existing.chat_id, &root_id, count);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn toggle_reaction(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(message_id): Path<String>,
    Json(req): Json<SendReactionRequest>,
) -> Result<Json<Vec<messeger_shared::ReactionDto>>, ApiError> {
    let me = require_user(&state, &headers)?;
    let emoji = req.emoji.trim();
    if !QUICK_REACTIONS.contains(&emoji) {
        return Err(ApiError::bad_request("неподдерживаемая реакция"));
    }
    let existing = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::not_found("сообщение не найдено"))?;
    if !state.db.is_member(&existing.chat_id, &me.id)? {
        return Err(ApiError::not_found("сообщение не найдено"));
    }
    if state.db.chat_crypto_mode(&existing.chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    if existing.deleted {
        return Err(ApiError::bad_request("сообщение удалено"));
    }
    if is_foreign_group(&state, &existing.chat_id) {
        // Reactions are owner-ordered too: the owner applies the toggle and
        // broadcasts the canonical list back, so nothing is toggled twice.
        dispatch_group_action_event(
            &state,
            &me,
            &existing.chat_id,
            "reaction",
            Some(&message_id),
            None,
            Some(emoji),
            None,
        );
        return Ok(Json(existing.reactions.clone()));
    }
    let reactions = state.db.toggle_reaction(&message_id, &me.id, emoji)?;
    for member in state.db.chat_member_ids(&existing.chat_id)? {
        if member == me.id {
            continue;
        }
        state.hub.send(
            &member,
            &ServerEvent::ReactionUpdated {
                chat_id: existing.chat_id.clone(),
                message_id: message_id.clone(),
                reactions: reactions.clone(),
            },
        );
    }
    Ok(Json(reactions))
}

// -- avatars / pins ---------------------------------------------------------

const MAX_AVATAR_BYTES: usize = 128 * 1024;

fn avatar_mime(headers: &HeaderMap) -> &'static str {
    match headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => "image/png",
        "image/webp" => "image/webp",
        _ => "image/jpeg",
    }
}

fn store_avatar(
    state: &AppState,
    owner_kind: &str,
    owner_id: &str,
    headers: &HeaderMap,
    bytes: &[u8],
) -> Result<AvatarUploadResponse, ApiError> {
    if bytes.is_empty() {
        return Err(ApiError::bad_request("пустой файл аватара"));
    }
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err(ApiError::bad_request("аватар больше 128 КБ"));
    }
    let hash = hex::encode(Sha256::digest(bytes));
    let avatar_id = uuid::Uuid::new_v4().to_string();
    state.db.set_avatar(
        owner_kind,
        owner_id,
        &avatar_id,
        bytes,
        avatar_mime(headers),
        &hash,
    )?;
    Ok(AvatarUploadResponse {
        avatar_id,
        avatar_hash: hash,
    })
}

async fn upload_my_avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<AvatarUploadResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    let resp = store_avatar(&state, "user", &me.id, &headers, &bytes)?;
    // Every chat where this user appears gets a fresh ChatDto with the new avatar.
    for chat in state.db.chats_for_user(&me.id).unwrap_or_default() {
        broadcast_chat_state(&state, &chat.id);
    }
    Ok(Json(resp))
}

async fn delete_my_avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let me = require_user(&state, &headers)?;
    state.db.clear_avatar("user", &me.id)?;
    for chat in state.db.chats_for_user(&me.id).unwrap_or_default() {
        broadcast_chat_state(&state, &chat.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn upload_chat_avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    bytes: Bytes,
) -> Result<Json<AvatarUploadResponse>, ApiError> {
    let me = require_user(&state, &headers)?;
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    let role = state
        .db
        .chat_member_role(&chat_id, &me.id)?
        .unwrap_or_default();
    if role != ChatMemberRole::Admin {
        return Err(ApiError::forbidden("аватар группы меняет только админ"));
    }
    let resp = store_avatar(&state, "chat", &chat_id, &headers, &bytes)?;
    broadcast_chat_state(&state, &chat_id);
    Ok(Json(resp))
}

async fn delete_chat_avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let me = require_user(&state, &headers)?;
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    let role = state
        .db
        .chat_member_role(&chat_id, &me.id)?
        .unwrap_or_default();
    if role != ChatMemberRole::Admin {
        return Err(ApiError::forbidden("аватар группы меняет только админ"));
    }
    state.db.clear_avatar("chat", &chat_id)?;
    broadcast_chat_state(&state, &chat_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn get_avatar(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(avatar_id): Path<String>,
) -> Result<Response, ApiError> {
    let _ = require_user(&state, &headers)?;
    let (bytes, mime, hash) = state
        .db
        .avatar(&avatar_id)?
        .ok_or_else(|| ApiError::not_found("avatar not found"))?;
    let mut out = HeaderMap::new();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("image/jpeg")),
    );
    out.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{hash}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("\"\"")),
    );
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok((StatusCode::OK, out, bytes).into_response())
}

fn broadcast_pin(state: &AppState, chat_id: &str, pinned: Option<&str>) {
    for member in state.db.chat_member_ids(chat_id).unwrap_or_default() {
        if let Some(mut chat) = chat_snapshot_for(state, chat_id, &member) {
            chat.pinned_message_id = pinned.map(|id| id.to_string());
            state.hub.send(&member, &ServerEvent::ChatUpdated { chat });
        }
        state.hub.send(
            &member,
            &ServerEvent::ChatPinUpdated {
                chat_id: chat_id.to_string(),
                pinned_message_id: pinned.map(|id| id.to_string()),
            },
        );
    }
}

async fn pin_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(req): Json<PinMessageRequest>,
) -> Result<StatusCode, ApiError> {
    let me = require_user(&state, &headers)?;
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    let role = state
        .db
        .chat_member_role(&chat_id, &me.id)?
        .unwrap_or_default();
    // Direct chats: both participants may pin; groups: admins only.
    let is_direct = matches!(state.db.chat_kind(&chat_id)?, Some(ChatKind::Direct));
    if !is_direct && role != ChatMemberRole::Admin {
        return Err(ApiError::forbidden("закреплять может только админ группы"));
    }
    state
        .db
        .set_pinned_message(&chat_id, Some(&req.message_id))?;
    broadcast_pin(&state, &chat_id, Some(&req.message_id));
    Ok(StatusCode::NO_CONTENT)
}

async fn unpin_message(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let me = require_user(&state, &headers)?;
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    let role = state
        .db
        .chat_member_role(&chat_id, &me.id)?
        .unwrap_or_default();
    let is_direct = matches!(state.db.chat_kind(&chat_id)?, Some(ChatKind::Direct));
    if !is_direct && role != ChatMemberRole::Admin {
        return Err(ApiError::forbidden("откреплять может только админ группы"));
    }
    state.db.set_pinned_message(&chat_id, None)?;
    broadcast_pin(&state, &chat_id, None);
    Ok(StatusCode::NO_CONTENT)
}

async fn send_text(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SendTextRequest>,
) -> Result<Json<MessageDto>, ApiError> {
    let (me, session_id) = require_auth(&state, &headers)?;
    if !state.db.is_member(&req.chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    if state.db.chat_crypto_mode(&req.chat_id)?.as_deref() == Some("ratchet3") {
        return Err(ApiError::conflict("ratchet_event_required"));
    }
    // A pending message request carries exactly one introduction and nothing
    // else; the recipient may not answer before accepting.
    if let Some(id) = req.client_id.as_deref() {
        if state.db.request_state(&req.chat_id, &me.id)?.as_deref() == Some(REQUEST_STATE_OUTGOING)
        {
            if let Some(existing) = state.db.message_by_id(id)? {
                if existing.chat_id != req.chat_id || existing.sender_id != me.id {
                    return Err(request_pending_error());
                }
                let env = req
                    .envelope
                    .as_ref()
                    .ok_or_else(|| ApiError::bad_request("нужен e2e-конверт"))?;
                crate::db::validate_e2e_envelope(env).map_err(ApiError::bad_request)?;
                state.db.retry_intro(&req.chat_id, id, now_ms())?;
                return Ok(Json(existing));
            }
        }
    }
    request_send_guard(&state, &req.chat_id, &me)?;
    let target = resolve_send_target(
        &state,
        &req.chat_id,
        &me,
        req.thread_root_id.as_deref(),
        req.envelope.is_some(),
    )?;
    let remote_member = state.db.chat_remote_member(&req.chat_id)?;
    let federated_group = state.db.chat_owner_node(&req.chat_id)?.is_some();
    let thread_root_id = match &target {
        SendTarget::Comment { root_id } => Some(root_id.as_str()),
        _ => None,
    };

    // Discard any body sent alongside an envelope, even on mixed requests.
    let envelope_json = match &req.envelope {
        Some(env) => {
            crate::db::validate_e2e_envelope(env).map_err(ApiError::bad_request)?;
            Some(
                serde_json::to_string(env)
                    .map_err(|e| ApiError::bad_request(format!("e2e envelope: {e}")))?,
            )
        }
        None => None,
    };

    let stored_body = if envelope_json.is_some() {
        None
    } else {
        let body = req.body.trim();
        if body.is_empty() {
            return Err(ApiError::bad_request("пустое сообщение"));
        }
        if body.chars().count() > 4000 {
            return Err(ApiError::bad_request("сообщение длиннее 4000 символов"));
        }
        Some(body)
    };
    let kind = req.kind.unwrap_or(MessageKind::Text);
    match kind {
        MessageKind::Text => {}
        // A call-history card is always E2E: the server must not see its JSON.
        MessageKind::Call if envelope_json.is_some() => {}
        MessageKind::Call => return Err(ApiError::bad_request("call message must be E2E")),
        _ => return Err(ApiError::bad_request("unsupported message kind")),
    }
    let message_id = req
        .client_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // Idempotent retry: same client_id returns the stored message.
    if let Some(existing) = state.db.message_by_id(&message_id)? {
        return Ok(Json(existing));
    }

    let encrypted = envelope_json.is_some();
    if let Some(reply_id) = req.reply_to_message_id.as_deref() {
        match state.db.message_by_id(reply_id)? {
            Some(target) if target.chat_id == req.chat_id => {}
            _ => return Err(ApiError::bad_request("цитируемое сообщение не найдено")),
        }
    }
    state.db.insert_thread_message(
        &message_id,
        &req.chat_id,
        &me.id,
        req.kind.unwrap_or(MessageKind::Text),
        stored_body,
        None,
        envelope_json.as_deref(),
        now_ms(),
        req.reply_to_message_id.as_deref(),
        thread_root_id,
    )?;
    info!(
        "[messages] stored id={} chat={} sender={} encrypted={} body_len={}",
        message_id,
        req.chat_id,
        me.username,
        encrypted,
        stored_body.map(|b| b.chars().count()).unwrap_or(0)
    );
    let msg = state
        .db
        .message_by_id(&message_id)?
        .ok_or_else(|| ApiError::internal("message vanished after insert"))?;
    // Sending is real activity: refresh presence even if the socket died mid-way.
    touch_presence(&state, &me.id);
    if let Some(root_id) = thread_root_id {
        let count = state.db.comments_count(&req.chat_id, root_id)?;
        broadcast_thread_update(&state, &req.chat_id, root_id, count);
    }
    let members = state.db.chat_member_ids(&req.chat_id)?;
    for member in &members {
        // Decorate: a raw `chats_for_user` row always says `peer_online: false`,
        // so every delivered message used to overwrite the peer's live presence
        // in the recipient's list — “wrote a message → immediately offline”.
        let recipient_chat = chat_snapshot_for(&state, &req.chat_id, member);
        let event = ServerEvent::NewMessage {
            message: msg.clone(),
            chat: recipient_chat,
        };
        if member == &me.id {
            // Mirror to the sender's other devices, but never back to the
            // device that sent it.
            state.hub.send_except_session(member, &session_id, &event);
        } else {
            state.hub.send(member, &event);
            push_offline(
                &state,
                member,
                PushKind::Message,
                &req.chat_id,
                &me.display_name,
            );
            push_web_offline(&state, member, "message", &req.chat_id);
        }
    }
    if !federated_group {
        if let Some((shadow_id, _node)) = &remote_member {
            if let Some(remote) = state.db.remote_user_row(shadow_id)? {
                enqueue_dm_message(&state, &me, &req.chat_id, &msg, &remote)?;
            }
        }
    }
    if federated_group {
        // The loop above already delivered the live frame to every local
        // member, so the fanout path must not repeat it.
        dispatch_group_message(&state, &req.chat_id, &msg, false)?;
    }
    Ok(Json(msg))
}

async fn upload_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<MessageDto>, ApiError> {
    let (me, session_id) = require_auth(&state, &headers)?;
    // Multipart buffers the entire field; larger containers use uploads/init.
    let upload_limit = (u64::from(policies::load(&state.db, &state.config)?.max_upload_mb) << 20)
        .min(MAX_MEDIA_BYTES);
    let sender_device_id = state
        .db
        .session_device(&session_id)?
        .unwrap_or_else(|| legacy_device_id(&me.id));

    let mut chat_id: Option<String> = None;
    let mut kind: Option<MediaKind> = None;
    let mut message_id: Option<String> = None;
    let mut mime: Option<String> = None;
    let mut width: Option<i64> = None;
    let mut height: Option<i64> = None;
    let mut duration_ms: Option<i64> = None;
    let mut e2e_raw: Option<String> = None;
    let mut reply_to_message_id: Option<String> = None;
    let mut thread_root_id: Option<String> = None;
    let mut preview_media_id: Option<String> = None;
    let mut file: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("multipart: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            let content_type = field.content_type().map(|s| s.to_string());
            let data = field
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request(format!("file read: {e}")))?;
            if data.len() as u64 > upload_limit {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "too_large",
                    format!(
                        "файл больше {}",
                        messeger_shared::format_bytes(upload_limit)
                    ),
                ));
            }
            if let Some(ct) = content_type {
                mime.get_or_insert(ct);
            }
            file = Some(data.to_vec());
            continue;
        }
        let value = field
            .text()
            .await
            .map_err(|e| ApiError::bad_request(format!("field {name}: {e}")))?;
        match name.as_str() {
            "chat_id" => chat_id = Some(value),
            "message_id" => message_id = Some(value),
            "kind" => {
                kind = Some(
                    value
                        .parse::<MediaKind>()
                        .map_err(|e| ApiError::bad_request(e.to_string()))?,
                )
            }
            "mime" => mime = Some(value),
            "width" => width = value.parse().ok(),
            "height" => height = value.parse().ok(),
            "duration_ms" => duration_ms = value.parse().ok(),
            "e2e" => e2e_raw = Some(value),
            "reply_to_message_id" => {
                let v = value.trim();
                if !v.is_empty() {
                    reply_to_message_id = Some(v.to_string());
                }
            }
            "thread_root_id" => {
                let v = value.trim();
                if !v.is_empty() {
                    thread_root_id = Some(v.to_string());
                }
            }
            "preview_media_id" => {
                let v = value.trim();
                if !v.is_empty() {
                    preview_media_id = Some(v.to_string());
                }
            }
            _ => {}
        }
    }

    let chat_id = chat_id.ok_or_else(|| ApiError::bad_request("missing chat_id"))?;
    let kind = kind.ok_or_else(|| ApiError::bad_request("missing kind"))?;
    let bytes = file.ok_or_else(|| ApiError::bad_request("missing file"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("пустой файл"));
    }
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    let target = resolve_send_target(
        &state,
        &chat_id,
        &me,
        thread_root_id.as_deref(),
        e2e_raw.is_some(),
    )?;
    let thread_root_id = match &target {
        SendTarget::Comment { root_id } => Some(root_id.clone()),
        _ => None,
    };

    let message_id = message_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // Parse and validate the envelope, but keep the blob opaque. The server must
    // never know the original MIME type or filename.
    state
        .db
        .require_media_e2e(&chat_id, e2e_raw.as_deref())
        .map_err(media_envelope_error)?;
    let e2e_envelope = e2e_raw;
    let encrypted = e2e_envelope.is_some();
    let mime = if encrypted {
        "application/octet-stream".to_string()
    } else {
        mime.unwrap_or_else(|| kind.default_mime().to_string())
    };

    let relay = state.relay.clone();
    let move_message_id = message_id.clone();
    let move_chat_id = chat_id.clone();
    let move_sender_id = me.id.clone();
    let accepted = blocking(move || {
        relay.accept(AcceptMedia {
            message_id: move_message_id.clone(),
            chat_id: move_chat_id.clone(),
            sender_id: move_sender_id.clone(),
            sender_device_id,
            kind,
            mime,
            width,
            height,
            duration_ms,
            bytes,
            blake3: None,
            e2e_envelope,
            reply_to_message_id,
            thread_root_id,
            preview_media_id,
        })
    })
    .await?;

    let message = publish_accepted_media(&state, &me, &session_id, &chat_id, accepted).await?;
    Ok(Json(message))
}

/// Largest encrypted preview the node will accept. A thumbnail is expected to be
/// tens of kilobytes; the ceiling only stops abuse.
const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;

/// `POST /api/media/preview` — store an encrypted thumbnail as a standalone
/// blob. The original upload then sends its id as `preview_media_id`, so the
/// preview can be fetched even when the full original was evicted.
async fn upload_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<PreviewUploadResponse>, ApiError> {
    let (me, _session_id) = require_auth(&state, &headers)?;
    let upload_limit =
        (policies::load(&state.db, &state.config)?.max_upload_mb as u64 * 1024 * 1024)
            .min(MAX_PREVIEW_BYTES);
    let mut chat_id: Option<String> = None;
    let mut kind: Option<MediaKind> = None;
    let mut sha256: Option<String> = None;
    let mut file: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("multipart: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            let data = field
                .bytes()
                .await
                .map_err(|e| ApiError::bad_request(format!("file read: {e}")))?;
            if data.len() as u64 > upload_limit {
                return Err(ApiError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "too_large",
                    format!(
                        "превью больше {}",
                        messeger_shared::format_bytes(MAX_PREVIEW_BYTES)
                    ),
                ));
            }
            file = Some(data.to_vec());
            continue;
        }
        let value = field
            .text()
            .await
            .map_err(|e| ApiError::bad_request(format!("field {name}: {e}")))?;
        match name.as_str() {
            "chat_id" => chat_id = Some(value),
            "kind" => {
                kind = Some(
                    value
                        .parse::<MediaKind>()
                        .map_err(|e| ApiError::bad_request(e.to_string()))?,
                )
            }
            "sha256" => sha256 = Some(value.trim().to_ascii_lowercase()),
            _ => {}
        }
    }

    let chat_id = chat_id.ok_or_else(|| ApiError::bad_request("missing chat_id"))?;
    let bytes = file.ok_or_else(|| ApiError::bad_request("missing file"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("пустой файл"));
    }
    if !state.db.is_member(&chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    if chat_request_pending(&state, &chat_id, &me.id) {
        return Err(request_pending_error());
    }
    let sha256 = match sha256.filter(|value| is_hex64(value)) {
        Some(value) => value,
        None => hex::encode(sha2::Sha256::digest(&bytes)),
    };
    let preview = AcceptPreview {
        chat_id: chat_id.clone(),
        sender_id: me.id.clone(),
        kind: kind.unwrap_or(MediaKind::Photo),
        bytes,
        sha256: sha256.clone(),
    };
    let relay = state.relay.clone();
    let media = blocking(move || relay.accept_preview(preview)).await?;
    Ok(Json(PreviewUploadResponse {
        media_id: media.media_id,
        size_bytes: media.size_bytes,
        sha256,
    }))
}

// ---------------------------------------------------------------------------
// Resumable chunked media uploads
// ---------------------------------------------------------------------------

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn upload_status(db: &crate::db::Db, row: &MediaUploadRow) -> Result<MediaUploadStatus, ApiError> {
    let chunks = db.media_upload_chunks(&row.upload_id)?;
    let received: i64 = chunks.iter().map(|(_, size)| *size).sum();
    Ok(MediaUploadStatus {
        upload_id: row.upload_id.clone(),
        message_id: row.message_id.clone(),
        chat_id: row.chat_id.clone(),
        chunk_count: row.chunk_count,
        size_bytes: row.size_bytes,
        chunks: chunks.into_iter().map(|(index, _)| index).collect(),
        received_bytes: received,
        completed: row.completed_media_id.is_some(),
        media_id: row.completed_media_id.clone(),
    })
}

/// Open a resumable upload. All metadata is fixed here, so a chunk PUT is a
/// tiny opaque body the relay can hash without parsing anything else.
async fn media_upload_init(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<MediaUploadInitRequest>,
) -> Result<Json<MediaUploadInitResponse>, ApiError> {
    let (me, session_id, device_id) = require_auth_device(&state, &headers)?;
    let upload_limit = policies::load(&state.db, &state.config)?.max_upload_mb as u64 * 1024 * 1024;
    if !state.db.is_member(&req.chat_id, &me.id)? {
        return Err(ApiError::not_found("chat not found"));
    }
    // No media of any kind inside a message request.
    if chat_request_pending(&state, &req.chat_id, &me.id) {
        return Err(request_pending_error());
    }
    if req.size_bytes <= 0 || req.chunk_count == 0 {
        return Err(ApiError::bad_request("пустой файл"));
    }
    // Bound the status/missing-index lists even for an inconsistent declaration.
    // SVYZCH01 has at most four full frames per MiB plus a final fragment.
    if req.chunk_count > messeger_shared::MAX_UPLOAD_MIB * 4 + 1 {
        return Err(ApiError::bad_request("Слишком много фрагментов файла"));
    }
    if req.size_bytes as u64 > upload_limit {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            format!(
                "файл больше {}",
                messeger_shared::format_bytes(upload_limit)
            ),
        ));
    }
    let message_id = req.message_id.trim().to_string();
    if message_id.is_empty() {
        return Err(ApiError::bad_request("missing message_id"));
    }
    let target = resolve_send_target(
        &state,
        &req.chat_id,
        &me,
        req.thread_root_id.as_deref(),
        req.e2e.is_some(),
    )?;
    let thread_root_id = match &target {
        SendTarget::Comment { root_id } => Some(root_id.clone()),
        _ => None,
    };

    let e2e_envelope = req.e2e;
    state
        .db
        .require_media_e2e(&req.chat_id, e2e_envelope.as_deref())
        .map_err(media_envelope_error)?;
    // A crashed client retries the same message id: keep its staging directory
    // so already-uploaded chunks are not sent twice.
    if let Some(existing) = state.db.media_upload_for_message(&me.id, &message_id)? {
        if existing.chat_id == req.chat_id
            && existing.size_bytes == req.size_bytes
            && existing.chunk_count == req.chunk_count
            && existing.e2e_envelope.is_some() == e2e_envelope.is_some()
            && existing.thread_root_id.as_deref() == thread_root_id.as_deref()
        {
            return Ok(Json(MediaUploadInitResponse {
                chunk_count: existing.chunk_count,
                upload_id: existing.upload_id,
            }));
        }
        state.db.delete_media_upload(&existing.upload_id)?;
        state.relay.cleanup_upload(&existing.upload_id);
    }

    let mime = if e2e_envelope.is_some() {
        "application/octet-stream".to_string()
    } else if req.mime.trim().is_empty() {
        req.kind.default_mime().to_string()
    } else {
        req.mime.trim().to_string()
    };
    let now = now_ms();
    let upload_id = uuid::Uuid::new_v4().to_string();
    let row = MediaUploadRow {
        upload_id: upload_id.clone(),
        user_id: me.id.clone(),
        session_id: Some(session_id),
        device_id: Some(device_id),
        message_id,
        chat_id: req.chat_id.clone(),
        kind: req.kind,
        mime,
        width: req.width,
        height: req.height,
        duration_ms: req.duration_ms,
        size_bytes: req.size_bytes,
        chunk_count: req.chunk_count,
        sha256: req.sha256.filter(|value| is_hex64(value)),
        blake3: req.blake3.filter(|value| is_hex64(value)),
        e2e_envelope,
        reply_to_message_id: req
            .reply_to_message_id
            .filter(|value| !value.trim().is_empty()),
        thread_root_id,
        preview_media_id: req
            .preview_media_id
            .filter(|value| !value.trim().is_empty()),
        created_at: now,
        expires_at: now + MEDIA_UPLOAD_TTL_MS,
        completed_media_id: None,
    };
    let chunk_count = row.chunk_count;
    state.db.create_media_upload(&row)?;
    let relay = state.relay.clone();
    let dir_id = upload_id.clone();
    blocking(move || relay.ensure_upload_dir(&dir_id)).await?;
    Ok(Json(MediaUploadInitResponse {
        upload_id,
        chunk_count,
    }))
}

/// Which chunks the relay already holds, so a client resumes from the first gap.
async fn media_upload_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(upload_id): Path<String>,
) -> Result<Json<MediaUploadStatus>, ApiError> {
    let (me, _session_id, _device_id) = require_auth_device(&state, &headers)?;
    let row = state
        .db
        .media_upload(&upload_id)?
        .filter(|row| row.user_id == me.id)
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    let upload_limit = policies::load(&state.db, &state.config)?.max_upload_mb as u64 * 1024 * 1024;
    if row.size_bytes <= 0 || row.size_bytes as u64 > upload_limit {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "файл превышает лимит узла",
        ));
    }
    Ok(Json(upload_status(&state.db, &row)?))
}

/// Store one encrypted frame. `X-Chunk-Blake3` must match the body, and a retry
/// of an already-stored frame is a no-op instead of a duplicate write.
async fn media_upload_chunk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((upload_id, index)): Path<(String, u32)>,
    body: Bytes,
) -> Result<Json<MediaUploadStatus>, ApiError> {
    let (me, _session_id, _device_id) = require_auth_device(&state, &headers)?;
    let row = state
        .db
        .media_upload(&upload_id)?
        .filter(|row| row.user_id == me.id)
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    let upload_limit = policies::load(&state.db, &state.config)?.max_upload_mb as u64 * 1024 * 1024;
    if row.size_bytes <= 0 || row.size_bytes as u64 > upload_limit {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "файл превышает лимит узла",
        ));
    }
    if row.completed_media_id.is_some() {
        return Err(ApiError::conflict("загрузка уже завершена"));
    }
    if index >= row.chunk_count {
        return Err(ApiError::bad_request("неверный номер фрагмента"));
    }
    if body.is_empty() {
        return Err(ApiError::bad_request("пустой фрагмент"));
    }
    if body.len() > messeger_shared::MEDIA_CHUNK_MAX_BYTES as usize + 64 * 1024 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "фрагмент слишком большой",
        ));
    }
    let expected = headers
        .get("x-chunk-blake3")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| is_hex64(value))
        .ok_or_else(|| ApiError::bad_request("missing or invalid X-Chunk-Blake3"))?
        .to_ascii_lowercase();
    let actual = blake3::hash(&body).to_hex().to_string();
    if actual != expected {
        return Err(ApiError::bad_request("blake3 фрагмента не совпадает"));
    }
    let stored = state.db.media_upload_chunk_blake3(&row.upload_id, index)?;
    if stored.as_deref() == Some(actual.as_str())
        && state
            .relay
            .upload_chunk_path(&row.upload_id, index)
            .exists()
    {
        return Ok(Json(upload_status(&state.db, &row)?));
    }

    let relay = state.relay.clone();
    let dir_id = row.upload_id.clone();
    let data = body.to_vec();
    let size = data.len() as i64;
    blocking(move || {
        relay.ensure_upload_dir(&dir_id)?;
        let path = relay.upload_chunk_path(&dir_id, index);
        let part = path.with_extension("part");
        std::fs::write(&part, &data)
            .map_err(|e| DbError::Invalid(format!("write {part:?}: {e}")))?;
        std::fs::rename(&part, &path)
            .map_err(|e| DbError::Invalid(format!("rename {part:?}: {e}")))?;
        Ok(())
    })
    .await?;
    state
        .db
        .put_media_upload_chunk(&row.upload_id, index, size, &actual)?;
    Ok(Json(upload_status(&state.db, &row)?))
}

/// Concatenate the chunks, verify size/sha256/blake3 and publish a normal
/// media message. Idempotent: a second call returns the stored message.
async fn media_upload_complete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(upload_id): Path<String>,
) -> Result<Json<MessageDto>, ApiError> {
    let (me, session_id, _device_id) = require_auth_device(&state, &headers)?;
    let row = state
        .db
        .media_upload(&upload_id)?
        .filter(|row| row.user_id == me.id)
        .ok_or_else(|| ApiError::not_found("upload not found"))?;
    let upload_limit = policies::load(&state.db, &state.config)?.max_upload_mb as u64 * 1024 * 1024;
    if row.size_bytes <= 0 || row.size_bytes as u64 > upload_limit {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "файл превышает лимит узла",
        ));
    }
    state
        .db
        .require_media_e2e(&row.chat_id, row.e2e_envelope.as_deref())
        .map_err(media_envelope_error)?;
    if row.completed_media_id.is_some() {
        return state
            .db
            .message_by_id(&row.message_id)?
            .map(Json)
            .ok_or_else(|| ApiError::not_found("upload already completed"));
    }

    let chunks = state.db.media_upload_chunks(&row.upload_id)?;
    if chunks.len() != row.chunk_count as usize {
        let have: HashSet<u32> = chunks.iter().map(|(index, _)| *index).collect();
        let missing: Vec<String> = (0..row.chunk_count)
            .filter(|index| !have.contains(index))
            .map(|index| index.to_string())
            .collect();
        return Err(ApiError::bad_request(format!(
            "не хватает фрагментов: {}",
            missing.join(", ")
        )));
    }

    let relay = state.relay.clone();
    let dir_id = row.upload_id.clone();
    let chunk_count = row.chunk_count;
    let size_bytes = row.size_bytes;
    let sha256 = row.sha256.clone();
    let blake3_root = row.blake3.clone();
    let assembled = match blocking(move || {
        relay.assemble_upload(
            &dir_id,
            chunk_count,
            size_bytes,
            sha256.as_deref(),
            blake3_root.as_deref(),
        )
    })
    .await
    {
        Ok(path) => path,
        Err(e) => {
            // The stored bytes cannot produce the declared file: start fresh.
            state.db.delete_media_upload(&row.upload_id)?;
            state.relay.cleanup_upload(&row.upload_id);
            return Err(e);
        }
    };

    let accept = AcceptMedia {
        message_id: row.message_id.clone(),
        chat_id: row.chat_id.clone(),
        sender_id: me.id.clone(),
        sender_device_id: row
            .device_id
            .clone()
            .unwrap_or_else(|| legacy_device_id(&me.id)),
        kind: row.kind,
        mime: row.mime.clone(),
        width: row.width,
        height: row.height,
        duration_ms: row.duration_ms,
        bytes: Vec::new(),
        blake3: row.blake3.clone(),
        e2e_envelope: row.e2e_envelope.clone(),
        reply_to_message_id: row.reply_to_message_id.clone(),
        thread_root_id: row.thread_root_id.clone(),
        preview_media_id: row.preview_media_id.clone(),
    };
    let relay = state.relay.clone();
    let source = assembled.clone();
    let accepted = match blocking(move || relay.accept_path(accept, source)).await {
        Ok(accepted) => accepted,
        Err(e) => {
            state.db.delete_media_upload(&row.upload_id)?;
            state.relay.cleanup_upload(&row.upload_id);
            return Err(e);
        }
    };
    state
        .db
        .complete_media_upload(&row.upload_id, &accepted.media.media_id)?;
    state.relay.cleanup_upload(&row.upload_id);
    let message = publish_accepted_media(&state, &me, &session_id, &row.chat_id, accepted).await?;
    Ok(Json(message))
}

/// Parse a single `Range: bytes=...` header. Anything the relay does not
/// support (multiple ranges, garbage) is ignored and the full blob is served.
fn parse_byte_range(value: &str) -> Option<ByteRange> {
    let spec = value.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let start = start.trim();
    let end = end.trim();
    if start.is_empty() {
        let suffix: u64 = end.parse().ok()?;
        (suffix > 0).then_some(ByteRange::Suffix(suffix))
    } else {
        let start: u64 = start.parse().ok()?;
        let end = if end.is_empty() {
            None
        } else {
            Some(end.parse::<u64>().ok()?)
        };
        if matches!(end, Some(end) if end < start) {
            return None;
        }
        Some(ByteRange::FromTo(start, end))
    }
}

fn media_envelope_error(error: DbError) -> ApiError {
    match error {
        DbError::Invalid(message) => ApiError::bad_request(message),
        other => other.into(),
    }
}

/// Fan a freshly accepted media message out to every member and their devices.
async fn publish_accepted_media(
    state: &Arc<AppState>,
    me: &UserDto,
    session_id: &str,
    chat_id: &str,
    accepted: crate::relay::AcceptResult,
) -> Result<MessageDto, ApiError> {
    let message_id = accepted.message.id.clone();
    let remote_member = state.db.chat_remote_member(chat_id)?;
    let federated_group = state.db.chat_owner_node(chat_id)?.is_some();
    touch_presence(state, &me.id);
    if let Some(root_id) = accepted.message.thread_root_id.clone() {
        let count = state.db.comments_count(chat_id, &root_id)?;
        broadcast_thread_update(state, chat_id, &root_id, count);
    }
    let members = state.db.chat_member_ids(chat_id)?;
    for member in &members {
        // Same decoration rule as text messages: never ship the bare DB row
        // whose `peer_online` is always false.
        let recipient_chat = chat_snapshot_for(state, chat_id, member);
        let event = ServerEvent::NewMessage {
            message: accepted.message.clone(),
            chat: recipient_chat,
        };
        if member == &me.id {
            // Mirror the upload to the sender's other devices, but not back to
            // the device that just uploaded it.
            state.hub.send_except_session(member, session_id, &event);
        } else {
            state.hub.send(member, &event);
            push_offline(state, member, PushKind::Message, chat_id, &me.display_name);
            push_web_offline(state, member, "message", chat_id);
        }
    }

    let pending = accepted.recipients.len() as i64;
    let mut notified: HashSet<String> = HashSet::new();
    for (_, recipient) in &accepted.recipients {
        if !notified.insert(recipient.clone()) {
            continue;
        }
        let event = ServerEvent::MediaAvailable {
            media: accepted.media.clone(),
            message_id: message_id.clone(),
            chat_id: chat_id.to_string(),
            sender_id: me.id.clone(),
            pending,
            e2e: accepted.message.e2e.clone(),
        };
        if recipient == &me.id {
            state.hub.send_except_session(recipient, session_id, &event);
        } else {
            state.hub.send(recipient, &event);
        }
    }
    if !federated_group {
        if let Some((shadow_id, _node)) = &remote_member {
            if let Some(remote) = state.db.remote_user_row(shadow_id)? {
                enqueue_dm_message(state, me, chat_id, &accepted.message, &remote)?;
            }
        }
    }
    if federated_group {
        // Local members already received the frame above; only remote nodes
        // need the fanout, so the local notify step is skipped.
        dispatch_group_message(state, chat_id, &accepted.message, false)?;
    }
    Ok(accepted.message)
}

/// A blob that still lives on the sender's node is fetched over S2S on the
/// first local download, verified against the advertised BLAKE3 root and only
/// then cached in the local relay. The client never talks to the foreign node.
async fn ensure_remote_blob_cached(
    state: &Arc<AppState>,
    media_id: &str,
    user_id: &str,
) -> Result<(), ApiError> {
    let Some(row) = state.db.remote_media(media_id)? else {
        return Ok(());
    };
    if row.status != "remote" {
        return Ok(());
    }
    let Some((_, _, chat_id)) = state.db.media_location(media_id)? else {
        return Ok(());
    };
    if !state.db.is_member(&chat_id, user_id)? {
        return Err(ApiError::not_found("медиа не найдено"));
    }
    let peer = state
        .db
        .federation_peer_by_node_id(&row.remote_node_id)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "federation_peer_missing",
                "узел-источник медиа недоступен",
            )
        })?;
    let (file, actual, advertised) = federation::fetch_blob(state, &peer, &row.remote_media_id)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "federation_blob_failed",
                e.to_string(),
            )
        })?;
    // The stream was size-limited and hashed before publication.
    for expected in [row.remote_blake3.as_deref(), advertised.as_deref()]
        .into_iter()
        .flatten()
    {
        if !expected.eq_ignore_ascii_case(&actual) {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "federation_blob_corrupt",
                "полученный файл не совпал по контрольной сумме",
            ));
        }
    }
    let members = state.db.chat_member_ids(&chat_id)?;
    let mut recipients = Vec::new();
    for member in members {
        if state.db.remote_node_id_for_user(&member)?.is_some() {
            continue;
        }
        for device in state.db.devices_for_user(&member)? {
            recipients.push((device.device_id, member.clone()));
        }
    }
    let relay = state.relay.clone();
    let media = media_id.to_string();
    blocking(move || relay.cache_remote_blob(&media, &file, &recipients)).await?;
    state.db.set_media_blake3(media_id, &actual)?;
    // Let the owning node record delivery after local storage succeeds.
    let owner = state.clone();
    let owner_peer = peer.clone();
    let remote_media = row.remote_media_id.clone();
    tokio::spawn(async move {
        if let Err(e) = federation::ack_blob(&owner, &owner_peer, &remote_media).await {
            tracing::warn!("[federation] blob ack {remote_media} failed: {e}");
        }
    });
    Ok(())
}

async fn download_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(media_id): Path<String>,
) -> Result<Response, ApiError> {
    let me = require_user(&state, &headers)?;
    ensure_remote_blob_cached(&state, &media_id, &me.id).await?;
    let requested = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_byte_range);
    let relay = state.relay.clone();
    let user_id = me.id.clone();
    let media = media_id.clone();
    let blob = blocking(move || relay.read_blob_range(&media, &user_id, requested)).await?;
    let total = blob.total;
    if requested.is_some() && !blob.satisfiable {
        let mut response = (StatusCode::RANGE_NOT_SATISFIABLE, Body::empty()).into_response();
        let out = response.headers_mut();
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
            out.insert(header::CONTENT_RANGE, value);
        }
        out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(response);
    }

    let len = blob.bytes.len();
    let etag = blob
        .blake3
        .clone()
        .unwrap_or_else(|| blob.info.sha256.clone());
    let status = if requested.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = (status, blob.bytes).into_response();
    let out = response.headers_mut();
    // Always ship opaque bytes: the real MIME type lives inside the encrypted
    // envelope, never in a header the relay could leak.
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
        out.insert(header::CONTENT_LENGTH, value);
    }
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if !etag.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&format!("\"{etag}\"")) {
            out.insert(header::ETAG, value);
        }
    }
    if let Some(hash) = blob.blake3.as_deref().filter(|hash| !hash.is_empty()) {
        if let Ok(value) = HeaderValue::from_str(hash) {
            out.insert(axum::http::HeaderName::from_static("x-media-blake3"), value);
        }
    }
    if requested.is_some() {
        if let Ok(value) =
            HeaderValue::from_str(&format!("bytes {}-{}/{total}", blob.start, blob.end))
        {
            out.insert(header::CONTENT_RANGE, value);
        }
    }
    Ok(response)
}

async fn media_delivered(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(media_id): Path<String>,
) -> Result<Json<DeliveredResponse>, ApiError> {
    let (_me, _session_id, device_id) = require_auth_device(&state, &headers)?;
    let relay = state.relay.clone();
    let media = media_id.clone();
    let outcome = blocking(move || relay.mark_delivered(&media, &device_id)).await?;
    Ok(Json(DeliveredResponse {
        media_id,
        remaining: outcome.remaining,
        deleted: outcome.deleted,
    }))
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    ws: WebSocketUpgrade,
) -> Response {
    if query.is_some() {
        return ApiError::unauthorized("обновите клиент для подключения WebSocket").into_response();
    }
    ws.max_message_size(8 * 1024 * 1024)
        .on_upgrade(move |mut socket| async move {
            // No presence, subscriptions or application events before authentication.
            let auth =
                tokio::time::timeout(Duration::from_secs(5), ws_auth(&state, &mut socket)).await;
            let Ok(Some((user, session_id, device_id))) = auth else {
                let _ = socket.send(Message::Close(None)).await;
                return;
            };
            ws_session(state, user, session_id, device_id, socket).await;
        })
}

async fn ws_auth(state: &AppState, socket: &mut WebSocket) -> Option<(UserDto, String, String)> {
    let Message::Text(frame) = socket.recv().await?.ok()? else {
        return None;
    };
    if frame.len() > 256 {
        return None;
    }
    let token = frame.strip_prefix("Bearer ")?;
    let (user_id, session_id, device_id) = state.db.session_identity(token).ok()??;
    let user = state.db.user_by_id(&user_id).ok()??;
    let device_id = if device_id.trim().is_empty() {
        legacy_device_id(&user.id)
    } else {
        device_id
    };
    Some((user, session_id, device_id))
}

async fn ws_session(
    state: Arc<AppState>,
    user: UserDto,
    session_id: String,
    device_id: String,
    socket: WebSocket,
) {
    let mut socket = SessionSocket {
        inner: socket,
        failed: false,
    };
    info!(
        "[ws] connected user={} session={session_id} device={device_id}",
        user.username
    );
    // A second device (or a reconnect that races the old socket's teardown)
    // must not re-announce presence that peers already see. The aggregate can
    // still change: an idle PC (`away`) upgrading to `online` when the phone
    // reconnects is exactly the transition peers need.
    let was_present = state.hub.presence(&user.id);
    let (conn_id, mut rx) = state.hub.register(&user.id, &session_id);
    let _ = state.db.set_last_seen(&user.id, now_ms());
    let present = state.hub.presence(&user.id);
    if present != was_present {
        broadcast_presence(&state, &user.id, present);
    }

    let _ = send_event(
        &mut socket,
        &ServerEvent::Ready {
            protocol: messeger_shared::PROTOCOL_VERSION,
            user: user.clone(),
        },
    )
    .await;
    send_presence_snapshot(&state, &mut socket, &user.id).await;

    // Tell a freshly connected client everything it still owes an ack for.
    let relay = state.relay.clone();
    let pending_device = device_id.clone();
    match tokio::task::spawn_blocking(move || relay.pending_for_device(&pending_device)).await {
        Ok(Ok(items)) if !items.is_empty() => {
            info!(
                "[ws] resync user={} pending_media={}",
                user.username,
                items.len()
            );
            let _ = send_event(&mut socket, &ServerEvent::PendingMedia { items }).await;
        }
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("[ws] pending lookup failed: {e}"),
        Err(e) => tracing::warn!("[ws] pending task failed: {e}"),
    }

    // Reconnecting client: re-announce calls it is already part of.
    for event in state.calls.snapshot_for(&user.id) {
        let _ = send_event(&mut socket, &event).await;
    }

    let mut keepalive = tokio::time::interval(Duration::from_secs(25));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    keepalive.tick().await;
    let mut last_inbound = tokio::time::Instant::now();

    while !socket.failed {
        tokio::select! {
            _ = keepalive.tick() => {
                // 90 s of silence means the peer is gone (dropped mobile link,
                // sleeping laptop). Close so the hub does not accumulate dead
                // sockets — that was one of the ways the relay gradually ran
                // out of resources.
                if last_inbound.elapsed() > Duration::from_secs(90) {
                    break;
                }
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            inbound = socket.inner.recv() => {
                last_inbound = tokio::time::Instant::now();
                match inbound {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ClientEvent>(text.as_str()) {
                            Ok(ClientEvent::Ping) => {
                                let _ = send_event(&mut socket, &ServerEvent::Pong).await;
                            }
                            Ok(ClientEvent::SetPresence { status }) => {
                                // Presence lives on the socket, so one account can
                                // hold an `online` PC and an `offline` phone at the
                                // same time. Only a change of the aggregate is
                                // worth a frame: closing one of two tabs must not
                                // flash the peer offline.
                                let before = state.hub.presence(&user.id);
                                state.hub.set_conn_presence(&conn_id, status);
                                let after = state.hub.presence(&user.id);
                                if after != before {
                                    broadcast_presence(&state, &user.id, after);
                                }
                            }
                            Ok(ClientEvent::MediaDelivered { media_id }) => {
                                let relay = state.relay.clone();
                                let device = device_id.clone();
                                match tokio::task::spawn_blocking(move || {
                                    relay.mark_delivered(&media_id, &device)
                                })
                                .await
                                {
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: "delivery_failed".into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: "delivery_failed".into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::HistoryRequest { chat_id, after_seq }) => {
                                let result = if state.db.is_member(&chat_id, &user.id).unwrap_or(false) {
                                    let floor = state
                                        .db
                                        .cleared_before_seq(&chat_id, &user.id)
                                        .unwrap_or(0)
                                        .max(after_seq);
                                    state.db.messages_after(&chat_id, floor, 500)
                                } else {
                                    Err(DbError::NotFound("chat not found".into()))
                                };
                                match result {
                                    Ok(messages) => {
                                        let _ = send_event(&mut socket, &ServerEvent::HistoryBatch {
                                            chat_id,
                                            messages,
                                        }).await;
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: "history_failed".into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::StartCall { chat_id, kind, invitee_ids }) => {
                                // Calls stay locked until the request is accepted.
                                if chat_request_pending(&state, &chat_id, &user.id) {
                                    let _ = send_event(&mut socket, &ServerEvent::Error {
                                        code: request_pending_error().code.into(),
                                        message: request_pending_error().message,
                                    }).await;
                                    continue;
                                }
                                match state.calls.start(
                                    &state.hub,
                                    &state.db,
                                    &chat_id,
                                    kind,
                                    &user.id,
                                    &invitee_ids,
                                ) {
                                    Ok(call) => {
                                        // A direct chat with a shadow peer must
                                        // ring the peer's node too: the fake
                                        // local participant has no devices.
                                        if let Some((_shadow, node_id, remote_username, node_name)) =
                                            federated_dm_peer(&state, &chat_id)
                                        {
                                            let ice = call_ice_entries(&state, &call.call_id);
                                            state.calls.enrich(
                                                &state.hub,
                                                &call.call_id,
                                                ice.clone(),
                                                Some((node_id.clone(), node_name)),
                                            );
                                            let offer = CallOfferPayload {
                                                sender_node_id: state.node.node_id().to_string(),
                                                call_id: call.call_id.clone(),
                                                chat_id: chat_id.clone(),
                                                caller_username: user.username.clone(),
                                                caller_node_id: state.node.node_id().to_string(),
                                                caller_display_name: user.display_name.clone(),
                                                callee_username: remote_username,
                                                kind,
                                                ice_servers: ice,
                                            };
                                            if let Err((code, message)) = forward_group_call(
                                                &state,
                                                &node_id,
                                                federation::EVENT_CALL_OFFER,
                                                &offer,
                                            )
                                            .await
                                            {
                                                // Nothing was queued: nobody can
                                                // answer, so stop the local ring
                                                // immediately instead of waiting
                                                // out the timeout.
                                                state.calls.abort(
                                                    &state.hub,
                                                    &call.call_id,
                                                    "remote_unreachable",
                                                );
                                                let _ = send_event(
                                                    &mut socket,
                                                    &ServerEvent::Error { code, message },
                                                )
                                                .await;
                                            }
                                        }
                                        // Blind push for invitees whose iOS device is
                                        // offline; online ones are already ringing.
                                        for participant in &call.participants {
                                            if participant.user_id != user.id {
                                                push_offline(
                                                    &state,
                                                    &participant.user_id,
                                                    PushKind::Call,
                                                    &chat_id,
                                                    &user.display_name,
                                                );
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: e.code().into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::AcceptCall { call_id }) => {
                                if let Err(e) = state.calls.accept(&state.hub, &call_id, &user.id) {
                                    let _ = send_event(&mut socket, &ServerEvent::Error {
                                        code: e.code().into(),
                                        message: e.to_string(),
                                    }).await;
                                } else {
                                    // The invite is handled on this device: stop the
                                    // ringtone on the user's other devices.
                                    state.hub.send_user_except_session(
                                        &user.id,
                                        &session_id,
                                        &ServerEvent::CallHandledElsewhere {
                                            call_id: call_id.clone(),
                                            by_user_id: user.id.clone(),
                                        },
                                    );
                                    if let Some(call) = state.calls.snapshot(&call_id) {
                                        if let Some((
                                            _shadow,
                                            node_id,
                                            remote_username,
                                            node_name,
                                        )) = federated_dm_peer(&state, &call.chat_id)
                                        {
                                            let ice = call_ice_entries(&state, &call_id);
                                            state.calls.enrich(
                                                &state.hub,
                                                &call_id,
                                                ice.clone(),
                                                Some((node_id.clone(), node_name)),
                                            );
                                            let answer = CallAnswerPayload {
                                                sender_node_id: state.node.node_id().to_string(),
                                                call_id: call_id.clone(),
                                                chat_id: call.chat_id.clone(),
                                                callee_username: user.username.clone(),
                                                callee_node_id: state.node.node_id().to_string(),
                                                caller_username: remote_username,
                                                caller_node_id: node_id.clone(),
                                                ice_servers: ice,
                                            };
                                            if let Err((code, message)) = forward_group_call(
                                                &state,
                                                &node_id,
                                                federation::EVENT_CALL_ANSWER,
                                                &answer,
                                            )
                                            .await
                                            {
                                                let _ = send_event(
                                                    &mut socket,
                                                    &ServerEvent::Error { code, message },
                                                )
                                                .await;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(ClientEvent::DeclineCall { call_id }) => {
                                match state.calls.decline(&state.hub, &call_id, &user.id) {
                                    Ok(call) => {
                                        state.hub.send_user_except_session(
                                            &user.id,
                                            &session_id,
                                            &ServerEvent::CallHandledElsewhere {
                                                call_id: call_id.clone(),
                                                by_user_id: user.id.clone(),
                                            },
                                        );
                                        if let Some((_shadow, node_id, _, _)) =
                                            federated_dm_peer(&state, &call.chat_id)
                                        {
                                            let payload = CallEndPayload {
                                                sender_node_id: state.node.node_id().to_string(),
                                                call_id: call_id.clone(),
                                                chat_id: call.chat_id.clone(),
                                                username: user.username.clone(),
                                                node_id: state.node.node_id().to_string(),
                                                reason: "declined".to_string(),
                                            };
                                            let _ = forward_group_call(
                                                &state,
                                                &node_id,
                                                federation::EVENT_CALL_REJECT,
                                                &payload,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: e.code().into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::LeaveCall { call_id }) => {
                                match state.calls.leave(&state.hub, &call_id, &user.id) {
                                    Ok(call) => {
                                        if let Some((_shadow, node_id, _, _)) =
                                            federated_dm_peer(&state, &call.chat_id)
                                        {
                                            let payload = CallEndPayload {
                                                sender_node_id: state.node.node_id().to_string(),
                                                call_id: call_id.clone(),
                                                chat_id: call.chat_id.clone(),
                                                username: user.username.clone(),
                                                node_id: state.node.node_id().to_string(),
                                                reason: "hangup".to_string(),
                                            };
                                            let _ = forward_group_call(
                                                &state,
                                                &node_id,
                                                federation::EVENT_CALL_HANGUP,
                                                &payload,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: e.code().into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::EndCall { call_id }) => {
                                let chat_of_call = state.calls.snapshot(&call_id).map(|c| c.chat_id);
                                if let Err(e) = state
                                    .calls
                                    .end(&state.hub, &state.db, &call_id, &user.id)
                                {
                                    let _ = send_event(&mut socket, &ServerEvent::Error {
                                        code: e.code().into(),
                                        message: e.to_string(),
                                    }).await;
                                } else if let Some(chat_id) = chat_of_call {
                                    if let Some((_shadow, node_id, _, _)) =
                                        federated_dm_peer(&state, &chat_id)
                                    {
                                        let payload = CallEndPayload {
                                            sender_node_id: state.node.node_id().to_string(),
                                            call_id: call_id.clone(),
                                            chat_id,
                                            username: user.username.clone(),
                                            node_id: state.node.node_id().to_string(),
                                            reason: "ended".to_string(),
                                        };
                                        let _ = forward_group_call(
                                            &state,
                                            &node_id,
                                            federation::EVENT_CALL_HANGUP,
                                            &payload,
                                        )
                                        .await;
                                    }
                                }
                            }
                            Ok(ClientEvent::SetCallMediaState {
                                call_id,
                                muted,
                                camera_on,
                                screen_sharing,
                            }) => {
                                if let Err(e) = state.calls.set_media(
                                    &state.hub,
                                    &call_id,
                                    &user.id,
                                    muted,
                                    camera_on,
                                    screen_sharing,
                                ) {
                                    let _ = send_event(&mut socket, &ServerEvent::Error {
                                        code: e.code().into(),
                                        message: e.to_string(),
                                    }).await;
                                } else if let Some(call) = state.calls.snapshot(&call_id) {
                                    if let Some((_shadow, node_id, remote_username, _)) =
                                        federated_dm_peer(&state, &call.chat_id)
                                    {
                                        let payload = CallMediaStatePayload {
                                            sender_node_id: state.node.node_id().to_string(),
                                            call_id: call_id.clone(),
                                            chat_id: call.chat_id.clone(),
                                            from_username: user.username.clone(),
                                            from_node_id: state.node.node_id().to_string(),
                                            to_username: remote_username,
                                            to_node_id: node_id.clone(),
                                            muted,
                                            camera_on,
                                            screen_sharing,
                                        };
                                        let _ = forward_group_call(
                                            &state,
                                            &node_id,
                                            federation::EVENT_CALL_MEDIA_STATE,
                                            &payload,
                                        )
                                        .await;
                                    }
                                }
                            }
                            Ok(ClientEvent::CallSignal { call_id, to_user_id, signal }) => {
                                match state.calls.signal(&call_id, &user.id, &to_user_id, &signal) {
                                    Ok(signal) => {
                                        let remote = state
                                            .db
                                            .remote_node_id_for_user(&to_user_id)
                                            .ok()
                                            .flatten();
                                        match remote {
                                            Some(node_id) => {
                                                let to = state
                                                    .db
                                                    .remote_user_row(&to_user_id)
                                                    .ok()
                                                    .flatten();
                                                let chat_id = state
                                                    .calls
                                                    .snapshot(&call_id)
                                                    .map(|call| call.chat_id);
                                                if let (Some(to), Some(chat_id)) = (to, chat_id) {
                                                    if let CallSignal::MediaState {
                                                        audio_enabled,
                                                        video_enabled,
                                                    } = &signal
                                                    {
                                                        let _ = state.calls.set_media(
                                                            &state.hub,
                                                            &call_id,
                                                            &user.id,
                                                            !*audio_enabled,
                                                            *video_enabled,
                                                            false,
                                                        );
                                                    }
                                                    let payload = CallSignalPayload {
                                                        sender_node_id: state
                                                            .node
                                                            .node_id()
                                                            .to_string(),
                                                        call_id: call_id.clone(),
                                                        chat_id,
                                                        from_username: user.username.clone(),
                                                        from_node_id: state
                                                            .node
                                                            .node_id()
                                                            .to_string(),
                                                        to_username: to.username,
                                                        to_node_id: node_id.clone(),
                                                        signal: signal.clone(),
                                                    };
                                                    if let Err((code, message)) =
                                                        forward_group_call(
                                                            &state,
                                                            &node_id,
                                                            federation::EVENT_CALL_SIGNAL,
                                                            &payload,
                                                        )
                                                        .await
                                                    {
                                                        let _ = send_event(
                                                            &mut socket,
                                                            &ServerEvent::Error { code, message },
                                                        )
                                                        .await;
                                                    }
                                                }
                                            }
                                            None => state.hub.send(
                                                &to_user_id,
                                                &ServerEvent::CallSignal {
                                                    call_id,
                                                    from_user_id: user.id.clone(),
                                                    signal,
                                                },
                                            ),
                                        }
                                    }
                                    Err(e) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code: e.code().into(),
                                            message: e.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::RatchetEphemeral{packet})=>{
                                static LIMIT:std::sync::OnceLock<crate::auth::RateLimiter>=std::sync::OnceLock::new();
                                if !state.config.e2ee_ratchet_enabled || packet.len()>8192 || LIMIT.get_or_init(||crate::auth::RateLimiter::new(60,60)).hit(&device_id,now_ms()).is_some(){continue;}
                                let Ok(messeger_shared::ratchet::WireEnvelope::Ratchet(e))=messeger_shared::ratchet::WireEnvelope::parse(&packet) else {continue};
                                if state.db.allow_ephemeral(&user.id,&device_id,&e).unwrap_or(false){
                                    let members=state.db.chat_member_ids(&e.chat_id).unwrap_or_default();
                                    state.hub.broadcast_except(&members,Some(&user.id),&ServerEvent::RatchetEphemeral{packet,user_id:user.id.clone()});
                                }
                            }
                            Ok(ClientEvent::Typing { chat_id, is_typing }) => {
                                if !matches!(state.db.chat_crypto_mode(&chat_id),Ok(Some(mode)) if mode=="legacy") {continue;}
                                touch_presence(&state, &user.id);
                                if state.db.is_member(&chat_id, &user.id).unwrap_or(false) {
                                    let members = state
                                        .db
                                        .chat_member_ids(&chat_id)
                                        .unwrap_or_default();
                                    state.hub.broadcast_except(
                                        &members,
                                        Some(&user.id),
                                        &ServerEvent::Typing {
                                            chat_id,
                                            user_id: user.id.clone(),
                                            is_typing,
                                        },
                                    );
                                }
                            }
                            Ok(ClientEvent::MarkChatRead { chat_id, last_read_seq }) => {
                                if !matches!(state.db.chat_crypto_mode(&chat_id),Ok(Some(mode)) if mode=="legacy") {continue;}
                                if last_read_seq > 0
                                    && state.db.is_member(&chat_id, &user.id).unwrap_or(false)
                                    && state.db.read_receipts_enabled(&user.id).unwrap_or(false)
                                {
                                    match state.db.mark_chat_read(&chat_id, &user.id, last_read_seq) {
                                        Ok(true) => {
                                            let federated_group = state
                                                .db
                                                .chat_owner_node(&chat_id)
                                                .ok()
                                                .flatten()
                                                .is_some();
                                            if !federated_group {
                                                if let Some((shadow_id, node_id)) = state
                                                    .db
                                                    .chat_remote_member(&chat_id)
                                                    .ok()
                                                    .flatten()
                                                {
                                                    if let Some(remote) = state
                                                        .db
                                                        .remote_user_row(&shadow_id)
                                                        .ok()
                                                        .flatten()
                                                    {
                                                        let message_id = state
                                                            .db
                                                            .message_id_at_seq(&chat_id, last_read_seq)
                                                            .ok()
                                                            .flatten();
                                                        let canonical_chat_id = canonical_dm_chat_id(
                                                            &state,
                                                            &user.username,
                                                            &remote,
                                                        );
                                                        let _ = enqueue_dm_receipt(
                                                            &state,
                                                            &node_id,
                                                            &user.username,
                                                            &remote.username,
                                                            &canonical_chat_id,
                                                            "read",
                                                            message_id.as_deref(),
                                                            Some(now_ms()),
                                                        );
                                                    }
                                                }
                                            }
                                            if federated_group {
                                                dispatch_group_action_event(
                                                    &state,
                                                    &user,
                                                    &chat_id,
                                                    "read",
                                                    None,
                                                    None,
                                                    None,
                                                    Some(last_read_seq),
                                                );
                                            }
                                            let members = state
                                                .db
                                                .chat_member_ids(&chat_id)
                                                .unwrap_or_default();
                                            state.hub.broadcast_except(
                                                &members,
                                                None,
                                                &ServerEvent::ReadReceiptUpdated {
                                                    chat_id,
                                                    user_id: user.id.clone(),
                                                    last_read_seq,
                                                },
                                            );
                                        }
                                        Ok(false) => {}
                                        Err(e) => {
                                            tracing::warn!("[ws] mark read failed: {e}");
                                        }
                                    }
                                }
                            }
                            Ok(ClientEvent::ClearChatHistory {
                                chat_id,
                                cleared_before_seq,
                            }) => {
                                if state.db.is_member(&chat_id, &user.id).unwrap_or(false) {
                                    match state.db.set_cleared_before_seq(
                                        &chat_id,
                                        &user.id,
                                        cleared_before_seq,
                                    ) {
                                        Ok((boundary, true)) => {
                                            // Only this account's other sessions learn
                                            // about the boundary; the peer is untouched.
                                            state.hub.send_except_session(
                                                &user.id,
                                                &session_id,
                                                &ServerEvent::ChatHistoryCleared {
                                                    chat_id,
                                                    cleared_before_seq: boundary,
                                                },
                                            );
                                        }
                                        Ok((_, false)) => {}
                                        Err(e) => {
                                            tracing::warn!("[ws] clear history failed: {e}");
                                        }
                                    }
                                }
                            }
                            Ok(ClientEvent::GroupCallSecureJoin { chat_id, challenge }) => {
                                let allowed = state.config.e2ee_ratchet_enabled
                                    && uuid::Uuid::try_parse(&challenge).is_ok()
                                    && state.db.chat_crypto_mode(&chat_id).ok().flatten().as_deref() == Some("ratchet3")
                                    && foreign_group_owner(&state, &chat_id).is_none()
                                    && state.db.active_ratchet_certificates(&user.id, now_ms() as u64).is_ok_and(|list| list.iter().any(|c| c.0 == device_id));
                                match group_call_handle(&state, &chat_id, &user.id) {
                                    Ok(sfu) if allowed => {
                                        sfu.send(SfuCommand::Join { admission: Admission::Protected(challenge), chat_id, session_id: session_id.clone(), user_id: user.id.clone(), device_id: device_id.clone(), display_name: user.display_name.clone() });
                                    }
                                    _ => { let _ = send_event(&mut socket, &ServerEvent::Error {code: "group_call_unavailable".into(),message:"Не удалось проверить устройство для защищённого звонка".into()}).await; }
                                }
                            }
                            Ok(ClientEvent::GroupCallJoin { chat_id }) => {
                                if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                                    state.federated_calls.register(
                                        &chat_id,
                                        &device_id,
                                        &session_id,
                                    );
                                    let payload = GroupCallJoinPayload {
                                        chat_id: chat_id.clone(),
                                        owner_node_id: owner.clone(),
                                        sender_node_id: state.node.node_id().to_string(),
                                        username: user.username.clone(),
                                        device_id: device_id.clone(),
                                        display_name: user.display_name.clone(),
                                        sdp: None,
                                    };
                                    match forward_group_call(
                                        &state,
                                        &owner,
                                        federation::EVENT_GROUP_CALL_JOIN,
                                        &payload,
                                    )
                                    .await
                                    {
                                        Ok(body) => {
                                            let participants: Vec<
                                                messeger_shared::GroupCallParticipant,
                                            > = body
                                                .get("participants")
                                                .cloned()
                                                .and_then(|value| serde_json::from_value(value).ok())
                                                .unwrap_or_default();
                                            let ice_servers: Vec<IceServerConfig> = body
                                                .get("ice_servers")
                                                .cloned()
                                                .and_then(|value| serde_json::from_value(value).ok())
                                                .unwrap_or_default();
                                            let owner_name = body
                                                .get("owner_node_name")
                                                .and_then(|value| value.as_str())
                                                .unwrap_or("")
                                                .to_string();
                                            state.federated_calls.set_owner(
                                                &chat_id,
                                                &owner,
                                                &owner_name,
                                            );
                                            state
                                                .federated_calls
                                                .set_participants(&chat_id, participants.clone());
                                            let _ = send_event(
                                                &mut socket,
                                                &ServerEvent::GroupCallConfig {
                                                    chat_id: chat_id.clone(),
                                                    ice_servers,
                                                    owner_node_id: Some(owner),
                                                    owner_node_name: Some(owner_name),
                                                },
                                            )
                                            .await;
                                            let _ = send_event(
                                                &mut socket,
                                                &ServerEvent::GroupCallParticipants {
                                                    chat_id,
                                                    participants,
                                                },
                                            )
                                            .await;
                                        }
                                        Err((code, message)) => {
                                            state.federated_calls.remove(&chat_id, &device_id);
                                            let _ = send_event(
                                                &mut socket,
                                                &ServerEvent::Error { code, message },
                                            )
                                            .await;
                                        }
                                    }
                                } else {
                                    match group_call_handle(&state, &chat_id, &user.id) {
                                        Ok(sfu) if state.db.chat_crypto_mode(&chat_id).ok().flatten().as_deref() == Some("legacy") => {
                                            sfu.send(SfuCommand::Join {
                                                admission: Admission::Compatible,
                                                chat_id,
                                                session_id: session_id.clone(),
                                                user_id: user.id.clone(),
                                                device_id: device_id.clone(),
                                                display_name: user.display_name.clone(),
                                            });
                                        }
                                        Ok(_) => { let _ = send_event(&mut socket, &ServerEvent::Error {code: "group_call_unavailable".into(),message:"Требуется клиент с покадровым шифрованием и подтверждённым устройством v3".into()}).await; }
                                        Err((code, message)) => {
                                            let _ = send_event(&mut socket, &ServerEvent::Error {
                                                code,
                                                message,
                                            }).await;
                                        }
                                    }
                                }
                            }
                            Ok(ClientEvent::GroupCallSdp { chat_id, sdp, kind }) => {
                                if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                                    let payload = GroupCallSdpPayload {
                                        chat_id: chat_id.clone(),
                                        owner_node_id: owner.clone(),
                                        sender_node_id: state.node.node_id().to_string(),
                                        username: user.username.clone(),
                                        device_id: device_id.clone(),
                                        sdp,
                                        kind,
                                    };
                                    if let Err((code, message)) = forward_group_call(
                                        &state,
                                        &owner,
                                        federation::EVENT_GROUP_CALL_SDP,
                                        &payload,
                                    )
                                    .await
                                    {
                                        let _ = send_event(
                                            &mut socket,
                                            &ServerEvent::Error { code, message },
                                        )
                                        .await;
                                    }
                                    continue;
                                }
                                let Some(kind) = SdpKind::parse(&kind) else {
                                    let _ = send_event(&mut socket, &ServerEvent::Error {
                                        code: "bad_event".into(),
                                        message: "ожидался kind = offer|answer".into(),
                                    }).await;
                                    continue;
                                };
                                match group_call_handle(&state, &chat_id, &user.id) {
                                    Ok(sfu) => {
                                        sfu.send(SfuCommand::Sdp {
                                            chat_id,
                                            session_id: session_id.clone(),
                                            kind,
                                            sdp,
                                        });
                                    }
                                    Err((code, message)) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code,
                                            message,
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::GroupCallIce { chat_id, candidate }) => {
                                if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                                    let payload = GroupCallIcePayload {
                                        chat_id: chat_id.clone(),
                                        owner_node_id: owner.clone(),
                                        sender_node_id: state.node.node_id().to_string(),
                                        username: user.username.clone(),
                                        device_id: device_id.clone(),
                                        candidate,
                                    };
                                    if let Err((code, message)) = forward_group_call(
                                        &state,
                                        &owner,
                                        federation::EVENT_GROUP_CALL_ICE,
                                        &payload,
                                    )
                                    .await
                                    {
                                        let _ = send_event(
                                            &mut socket,
                                            &ServerEvent::Error { code, message },
                                        )
                                        .await;
                                    }
                                    continue;
                                }
                                match group_call_handle(&state, &chat_id, &user.id) {
                                    Ok(sfu) => {
                                        sfu.send(SfuCommand::Ice {
                                            chat_id,
                                            session_id: session_id.clone(),
                                            candidate,
                                        });
                                    }
                                    Err((code, message)) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code,
                                            message,
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::GroupCallState {
                                chat_id,
                                muted,
                                camera_on,
                                screen_sharing,
                                audio_level,
                            }) => {
                                if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                                    let payload = GroupCallStatePayload {
                                        chat_id: chat_id.clone(),
                                        owner_node_id: owner.clone(),
                                        sender_node_id: state.node.node_id().to_string(),
                                        username: user.username.clone(),
                                        device_id: device_id.clone(),
                                        muted,
                                        camera_on,
                                        screen_sharing,
                                        audio_level,
                                    };
                                    if let Err((code, message)) = forward_group_call(
                                        &state,
                                        &owner,
                                        federation::EVENT_GROUP_CALL_MEDIA_STATE,
                                        &payload,
                                    )
                                    .await
                                    {
                                        let _ = send_event(
                                            &mut socket,
                                            &ServerEvent::Error { code, message },
                                        )
                                        .await;
                                    }
                                    continue;
                                }
                                match group_call_handle(&state, &chat_id, &user.id) {
                                    Ok(sfu) => {
                                        sfu.send(SfuCommand::State {
                                            chat_id,
                                            session_id: session_id.clone(),
                                            muted,
                                            camera_on,
                                            screen_sharing,
                                            audio_level,
                                        });
                                    }
                                    Err((code, message)) => {
                                        let _ = send_event(&mut socket, &ServerEvent::Error {
                                            code,
                                            message,
                                        }).await;
                                    }
                                }
                            }
                            Ok(ClientEvent::GroupCallLeave { chat_id }) => {
                                if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                                    state.federated_calls.remove(&chat_id, &device_id);
                                    let payload = GroupCallLeavePayload {
                                        chat_id: chat_id.clone(),
                                        owner_node_id: owner.clone(),
                                        sender_node_id: state.node.node_id().to_string(),
                                        username: user.username.clone(),
                                        device_id: device_id.clone(),
                                    };
                                    let _ = forward_group_call(
                                        &state,
                                        &owner,
                                        federation::EVENT_GROUP_CALL_LEAVE,
                                        &payload,
                                    )
                                    .await;
                                } else if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
                                    sfu.send(SfuCommand::Leave {
                                        chat_id,
                                        session_id: session_id.clone(),
                                    });
                                }
                            }
                            Err(e) => {
                                let _ = send_event(&mut socket, &ServerEvent::Error {
                                    code: "bad_event".into(),
                                    message: e.to_string(),
                                }).await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        tracing::warn!("[ws] socket error user={}: {e}", user.username);
                        break;
                    }
                }
            }
            outbound = rx.recv() => {
                match outbound {
                    Ok(event) => {
                        if send_event(&mut socket, &event).await.is_err() {
                            break;
                        }
                    }
                    // Closed or lagged: run normal teardown and let the client resync.
                    Err(_) => break,
                }
            }
        }
    }

    let before = state.hub.presence(&user.id);
    state.hub.unregister(&conn_id);
    // Leaving the socket must also leave every SFU room it was part of,
    // unless the same session already reconnected on a newer socket.
    if !state.hub.is_session_online(&session_id) {
        if let Some(sfu) = state.media.as_ref().and_then(|m| m.sfu()) {
            sfu.disconnect_session(&session_id);
        }
        // A federated group keeps its SFU on the owner node, so its room has to
        // be told explicitly that this device is gone.
        for (chat_id, device_id) in state.federated_calls.take_session(&session_id) {
            if let Some(owner) = foreign_group_owner(&state, &chat_id) {
                let payload = GroupCallLeavePayload {
                    chat_id,
                    owner_node_id: owner.clone(),
                    sender_node_id: state.node.node_id().to_string(),
                    username: user.username.clone(),
                    device_id,
                };
                let _ = forward_group_call(
                    &state,
                    &owner,
                    federation::EVENT_GROUP_CALL_LEAVE,
                    &payload,
                )
                .await;
            }
        }
    }
    // This socket may have been one of several (phone + PC): only a change of
    // the aggregated status is announced. Closing a stale socket used to send
    // `offline` while another device was still live, and no later `online`
    // followed — peers stayed stuck on “был(а) в сети”.
    let after = state.hub.presence(&user.id);
    if after != before {
        if after == PresenceStatus::Offline {
            state.calls.on_disconnect(&state.hub, &user.id);
        }
        broadcast_presence(&state, &user.id, after);
    }
    info!("[ws] disconnected user={}", user.username);
}

struct SessionSocket {
    inner: WebSocket,
    failed: bool,
}

impl SessionSocket {
    // Even best-effort replies must terminate the session on a stalled write.
    async fn send(&mut self, message: Message) -> Result<(), ()> {
        if self.failed {
            return Err(());
        }
        match tokio::time::timeout(Duration::from_secs(10), self.inner.send(message)).await {
            Ok(Ok(())) => Ok(()),
            _ => {
                self.failed = true;
                Err(())
            }
        }
    }
}

async fn send_event(socket: &mut SessionSocket, event: &ServerEvent) -> Result<(), ()> {
    let payload = match serde_json::to_string(event) {
        Ok(p) => p,
        Err(_) => return Err(()),
    };
    socket.send(Message::Text(payload.into())).await
}

/// Re-exported so tests can build the config struct without importing lib internals.
pub fn default_test_config(dir: impl Into<std::path::PathBuf>) -> ServerConfig {
    ServerConfig {
        data_dir: dir.into(),
        bind: "127.0.0.1".to_string(),
        port: 0,
        ttl_secs: messeger_shared::RELAY_TTL_SECS,
        gc_interval_secs: messeger_shared::RELAY_GC_INTERVAL_SECS,
        call_ring_timeout_secs: messeger_shared::CALL_RING_TIMEOUT_SECS,
        // Tests are not rate-limit targets by default; the security suite lowers
        // this per config to assert 429 without disturbing anyone else.
        require_invite: false,
        node_name: crate::DEFAULT_NODE_NAME.to_string(),
        directory_public: false,
        directory_sync_interval_secs: 3_600,
        directory_ttl_secs: 24 * 60 * 60,
        directory_cache_max: 50_000,
        pow_difficulty_bits: 19,
        bootstrap_invite: false,
        test_open_bootstrap: true,
        setup_stdin: false,
        public_url: "http://127.0.0.1:8088".to_string(),
        auth_rate_limit_max: 10_000,
        auth_rate_limit_window_secs: 60,
        argon2_concurrency: 4,
        json_body_limit_bytes: 512 * 1024,
        stun_urls: Vec::new(),
        turn_urls: Vec::new(),
        turn_secret: None,
        turn_username: None,
        turn_password: None,
        releases_dir: std::path::PathBuf::new(),
        apns: None,
        fcm: None,
        call_push_schedule_ms: Vec::new(),
        web_dir: None,
        dpi_udp_listen: None,
        dpi_transport_key: None,
        dpi_public_port: None,
        dpi_public_host: None,
        // Most suites assert exact chat counts; the built-in announcements
        // channel is opt-in for tests that exercise it.
        official_channel: false,
        official_channel_admins: Vec::new(),
        // The production default, so the super-admin suite can register `3Pex`.
        super_admin_usernames: vec!["3pex".to_string()],
        // Media listeners are opt-in per suite; group-call tests enable them on a
        // `127.0.0.1:0` bind.
        turn_enabled: false,
        turn_bind_addr: "127.0.0.1:0".to_string(),
        turn_public_ip: None,
        turn_realm: "svyaz-test".to_string(),
        turn_secret_embedded: None,
        turn_relay_port_min: 49_152,
        turn_relay_port_max: 49_252,
        sfu_bind_addr: None,
        sfu_bind_explicit: false,
        sfu_public_ip: None,
        sfu_max_participants: messeger_media_sfu::sfu::SFU_MAX_PARTICIPANTS,
        // Federation is off in tests unless a suite opts in. The outbox retries
        // fast so a restart test does not wait seconds for the first attempt.
        federation_mode: federation::FederationMode::Off,
        federation_allow_private_net: false,
        federation_outbox_retry_base_ms: 100,
        federation_outbox_max_attempts: 5,
        e2ee_ratchet_enabled: false,
        // Media persistence is on in tests; suites that exercise eviction
        // override the mode through `node_settings`.
        media_retention: crate::relay::RetentionPolicy {
            mode: crate::relay::RetentionMode::MaxDiskGb,
            max_disk_gb: 10,
            ttl_days: 90,
        },
        setup_info_file: None,
        upnp_enabled: false,
        bridge: Default::default(),
        update_feed_url: None,
        update_allow_private_net: true,
        developer_feedback_receiver_enabled: false,
        developer_feedback_allowed_key_ids: Vec::new(),
        developer_feedback_reader_user_ids: Vec::new(),
        developer_feedback_url: None,
    }
}

// Silence unused import warnings for DbResult (used implicitly by ? in helpers).
#[allow(dead_code)]
fn _assert_db_result(_: DbResult<()>) {}
