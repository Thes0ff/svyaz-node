// Wire types mirroring the Rust DTOs (serde, snake_case).

export interface Perk {
  perk_tier?: "spark" | "beacon" | "architect";
  perk_expires_at?: number | null;
}

export interface UserDto extends Perk {
  id: string;
  username: string;
  display_name: string;
  created_at: number;
  public_key?: string | null;
  is_server_admin?: boolean;
  avatar_id?: string | null;
  avatar_hash?: string | null;
  bio?: string | null;
  read_receipts_enabled?: boolean;
  discoverable?: boolean;
  dm_privacy?: string;
  /** Node legal documents accepted by this account (`0` = never). */
  legal_accepted_version?: number;
  legal_accepted_at?: number | null;
}

export type ChatMemberRole = "admin" | "member";

/** `GET /api/admin/update-check`: the node compares its build with `latest.json`. */
export interface NodeUpdateCheck {
  current_version: string;
  latest_version: string;
  update_available: boolean;
  release_url?: string | null;
  notes?: string;
  sha256?: string | null;
}

export interface BlockedUserDto {
  user_id: string;
  username: string;
  display_name: string;
  created_at: number;
}

/** One resolved `name@node` handle, returned by the home node. */
export interface FederatedUserDevice {
  device_id: string;
  device_name?: string;
  public_key?: string | null;
}

export interface FederatedUserInfo {
  local: boolean;
  user: UserDto;
  node_id: string;
  node_name: string;
  base_url: string;
  canonical_handle: string;
  devices: FederatedUserDevice[];
  /** Stage 4A: permanent portable identity root pinned by the home node. */
  identity_pubkey?: string | null;
  /** Stage 4A: latest verified migration certificate, when migrated. */
  migration_cert?: MigrationCert | null;
  migration_seq?: number;
}

/** One row of `GET /api/users/search` — never carries secrets. */
export interface UserSearchResult extends Perk {
  user_id: string;
  username: string;
  display_name: string;
  avatar_id: string | null;
  avatar_hash: string | null;
  /** Stage 3A: set only for a cross-node directory row; `username` is then `name@node`. */
  node_id?: string | null;
  node_name?: string | null;
}

export type GroupInviteStatus = "pending" | "accepted" | "declined" | "cancelled";

/** One incoming group invitation, as seen by the invitee. */
export interface GroupInviteDto {
  id: string;
  chat_id: string;
  chat_title: string;
  chat_description: string | null;
  chat_avatar_hash: string | null;
  member_count: number;
  inviter_id: string;
  inviter_username: string;
  inviter_display_name: string;
  created_at: number;
}

/** One pending invite, as seen by a group admin. */
export interface GroupInviteInfo {
  id: string;
  chat_id: string;
  invitee_id: string;
  invitee_username: string;
  invitee_display_name: string;
  avatar_id: string | null;
  avatar_hash: string | null;
  inviter_id: string;
  created_at: number;
}

export interface ReactionDto {
  emoji: string;
  user_ids: string[];
}

/** Tri-state presence shared by the relay, the local store and the UI. */
export type PresenceStatus = "online" | "away" | "offline";

export interface ChatView {
  id: string;
  /** `direct`, `group` or the personal `saved` chat. */
  kind: "direct" | "group" | "saved";
  title: string;
  peer_id: string | null;
  peer_username?: string | null;
  /** Direct chat with a user of another node: canonical node id for the badge. */
  peer_node_id?: string | null;
  /** Human node name shown next to the federation badge. */
  peer_node_name?: string | null;
  /** Stage 3A: node that owns a federated group (`null` for local chats). */
  owner_node_id?: string | null;
  /** Human name of the owner node for the group header. */
  owner_node_name?: string | null;
  last_message: string | null;
  /** Sender of the previewed message when known locally (drives «Вы:»). */
  last_message_sender_id?: string | null;
  last_message_at: number;
  unread: number;
  last_seq: number;
  role: ChatMemberRole;
  peer_online: boolean;
  /** Tri-state presence; absent on relays older than 0.6.1. */
  peer_presence_status?: PresenceStatus | null;
  peer_last_seen_at: number | null;
  pinned_message_id: string | null;
  avatar_id: string | null;
  avatar_hash: string | null;
  description: string | null;
  peer_read_seq: number;
  is_pinned_chat: boolean;
  is_archived: boolean;
  /** Local “Пометить как непрочитанное”: a blue dot without a real counter. */
  marked_unread: boolean;
  /** Local disappearing-message TTL in seconds (0 disables). */
  disappear_ttl_secs: number;
  muted: boolean;
  draft: string | null;
  /** News channel: only owner/admin may publish feed posts. */
  is_channel: boolean;
  /** Whether members may comment under feed posts. */
  comments_enabled: boolean;
  /** Built-in «Объявления узла» channel: public plaintext posts. */
  is_official: boolean;
  /** Local boundary: messages with `seq <= cleared_before_seq` were cleared. */
  cleared_before_seq: number;
  /** Stage 2C: `none` | `incoming_request` | `outgoing_request`. */
  request_state: RequestState;
}

export type RequestState = "none" | "incoming_request" | "outgoing_request";

/**
 * Passive status of a federated group (stage 3A): who owns it and whether the
 * last delivery to the owner node succeeded. The UI shows a non-blocking
 * “owner unreachable” hint instead of failing the whole group.
 */
export interface GroupFederationStatus {
  federated: boolean;
  owner_node_id: string | null;
  owner_node_name: string | null;
  /** Stage 4A: owner base URL hint stored in a portable account snapshot. */
  owner_node_url?: string | null;
  reachable: boolean;
  pending_events: number;
  last_error: string | null;
}

/** One first-contact proof-of-work stamp solved by this device. */
export interface PowStamp {
  nonce: string;
  difficulty: number;
  timestamp: number;
}

/** Exactly which canonical strings a first-contact stamp must hash. */
export interface PowParams {
  sender: string;
  recipient: string;
  difficulty_bits: number;
}

/** One row of the cross-node nickname directory search. */
export interface DirectorySearchResult {
  username: string;
  display_name: string;
  node_id: string;
  node_name: string;
  node_fingerprint: string;
  canonical_address: string;
  avatar_hash?: string | null;
  identity_pubkey?: string | null;
  migration_cert?: MigrationCert | null;
}

// -- stage 4A: portable identity and cryptographic node migration -------------

/** Self-signed proof that one permanent identity moved to a new node. */
export interface MigrationCert {
  version: number;
  identity_pubkey: string;
  old_username: string;
  old_node_id: string;
  new_username: string;
  new_node_id: string;
  new_node_url: string;
  migration_seq: number;
  issued_at: number;
  signature: string;
}

/** `GET /api/account/identity/status` — bound portable identity state. */
export interface IdentityStatus {
  identity_pubkey?: string | null;
  migration_seq: number;
  migrated_to?: string | null;
  migration_cert?: MigrationCert | null;
}

/** Local public root key/fingerprint/id. */
export interface PortableIdentityRoot {
  public_key: string;
  fingerprint: string;
  identity_id: string;
}

/** One peer node notification result during a migration. */
export interface MigrationNodeStatus {
  node_id: string;
  node_name: string;
  /** `confirmed`, `queued`, `rejected` (peer answered 4xx) or `failed`. */
  status: string;
  /** Human-readable delivery error for `rejected` / `failed`. */
  message?: string;
}

/** A peer node hint supplied by the client during a migration. */
export interface MigrationPeerHint {
  node_id: string;
  base_url: string;
}

/** `POST /api/account/migrate-out` reply. */
export interface MigrateOutResponse {
  migrated_to: string;
  migration_seq: number;
  notified_nodes: MigrationNodeStatus[];
}

/** `POST /api/account/migrate-in` reply. */
export interface MigrateInResponse {
  migration_seq: number;
  notified_nodes: MigrationNodeStatus[];
}

/** Contact record inside a portable encrypted account snapshot. */
export interface SnapshotContact {
  handle: string;
  display_name: string;
  identity_pubkey?: string | null;
  node_url?: string | null;
  local_alias?: string | null;
}

/** Direct chat record inside a portable encrypted account snapshot. */
export interface SnapshotChat {
  chat_id: string;
  kind: string;
  title: string;
  peer_handle?: string | null;
  peer_identity_pubkey?: string | null;
  accepted: boolean;
  local_alias?: string | null;
}

/** Federated group record inside a portable encrypted account snapshot. */
export interface SnapshotGroup {
  chat_id: string;
  owner_node_id: string;
  owner_node_url: string;
  title: string;
  key_epoch: number;
}

/** Plaintext payload of a portable encrypted account snapshot. */
export interface AccountSnapshotData {
  version: number;
  identity_pubkey: string;
  identity_root_secret: string;
  old_username: string;
  old_node_id: string;
  old_node_url: string;
  device_id: string;
  identity_secret: string;
  migration_seq: number;
  exported_at: number;
  contacts: SnapshotContact[];
  chats: SnapshotChat[];
  groups: SnapshotGroup[];
}

/** The owner's directory and direct-message policy. */
export interface PrivacySettings {
  discoverable: boolean;
  dm_privacy: string;
}

/** Runtime operator-level switches. */
export interface NodeSettings {
  directory_public: boolean;
  media_retention_mode: "max_disk_gb" | "ttl_days" | "forever" | string;
  media_max_disk_gb: number;
  media_ttl_days: number;
}

/** `GET /api/admin/storage/stats` — node-side blob store usage. */
export interface AdminStorageStats {
  used_bytes: number;
  /** `0` means no quota (`forever` mode). */
  limit_bytes: number;
  mode: string;
  max_disk_gb: number;
  ttl_days: number;
  originals_bytes: number;
  previews_bytes: number;
  originals_count: number;
  previews_count: number;
  /** Filesystem capacity for the server data directory; absent when unavailable. */
  data_dir?: {
    total_bytes: number;
    free_bytes: number;
    used_bytes: number;
    low_space: boolean;
    critical_space: boolean;
  } | null;
}

export interface StoragePruneResult {
  stats: AdminStorageStats;
  removed_originals: number;
  removed_previews: number;
  freed_bytes: number;
}

export type MediaState =
  | "local"
  | "evicted"
  | "pending"
  | "deferred"
  | "expired"
  | "missing"
  | "none";

export interface MessageView {
  album_id?: string | null;
  media_width?: number | null;
  media_height?: number | null;
  id: string;
  chat_id: string;
  sender_id: string;
  is_mine: boolean;
  kind: "text" | "media" | "system" | "call";
  media_kind: string | null;
  body: string | null;
  media_id: string | null;
  created_at: number;
  seq: number;
  status: "sending" | "sent" | "failed" | string;
  media_state: MediaState;
  media_mime: string | null;
  media_size: number | null;
  media_duration_ms: number | null;
  encrypted: boolean;
  decrypt_error: string | null;
  reply_to_message_id: string | null;
  edited_at: number | null;
  deleted: boolean;
  reactions: ReactionDto[];
  media_name: string | null;
  media_protected: boolean;
  forwarded_from: string | null;
  /** Newer peer: render the “update required” card instead of the content. */
  requires_update: boolean;
  /** Set when the row is a comment under a channel feed post. */
  thread_root_id: string | null;
  comments_count: number;
  views_count: number;
  /** A decrypted copy of this file is in the download folder. */
  file_downloaded: boolean;
  /** Name of that copy (may differ from the original on collision). */
  file_saved_name: string | null;
}

export interface SearchHit {
  message_id: string;
  chat_id: string;
  chat_title: string;
  sender_id: string;
  kind: string;
  seq: number;
  created_at: number;
  snippet: string;
  /** Set when the hit is a channel comment, so the jump opens the thread. */
  thread_root_id?: string | null;
}

/** Where one message lives, for routing a “jump to message”. */
export interface MessageLocation {
  chat_id: string;
  thread_root_id: string | null;
  created_at: number;
  seq: number;
}

export interface KindUsage {
  kind: string;
  label: string;
  bytes: number;
  count: number;
}

export interface MediaCategoryCount {
  category: string;
  count: number;
}

export interface ChatUsage {
  chat_id: string;
  title: string;
  bytes: number;
  protected_bytes: number;
  count: number;
}

export interface StorageStats {
  total_bytes: number;
  limit_bytes: number;
  live_count: number;
  evicted_count: number;
  protected_bytes: number;
  protected_count: number;
  by_kind: KindUsage[];
  by_chat: ChatUsage[];
  /** Bytes never written to disk because identical chunks were deduplicated. */
  saved_bytes?: number;
}

export interface ProfileInfo {
  profile: string;
  profile_dir: string;
  server_url: string;
  username: string | null;
  user_id: string | null;
  identity_fingerprint: string;
}

export interface E2eDeviceInfo {
  device_id: string;
  device_name: string;
  fingerprint: string | null;
  is_me: boolean;
}

export interface E2eMemberInfo extends Perk {
  user_id: string;
  username: string;
  fingerprint: string | null;
  is_me: boolean;
  role: ChatMemberRole;
  devices: E2eDeviceInfo[];
  avatar_id: string | null;
  avatar_hash: string | null;
}

export interface ChatE2eInfo {
  encrypted: boolean;
  members: E2eMemberInfo[];
}

export interface ServerInfoResponse {
  invite_required: boolean;
  bootstrap_open?: boolean;
  turn_configured: boolean;
  version: string;
  protocol_version?: number;
  min_protocol_version?: number;
  ws_auth?: string;
  min_client_version?: string;
}

/** One build in the self-hosted update channel. */
export interface ReleaseInfo {
  feedUrl?: string;
  platform: string;
  version: string;
  notes: string;
  filename: string;
  sha256: string;
  size: number;
  uploaded_at: number;
  testflight_url?: string | null;
}

export interface SessionInfo {
  id: string;
  device_name: string;
  created_at: number;
  last_used_at?: number | null;
  is_current: boolean;
  expires_at?: number | null;
  /** False for old/service devices that never published an E2E key. */
  has_e2e_key?: boolean;
}

export interface InviteCodeInfo {
  code: string;
  created_by?: string | null;
  max_uses: number;
  uses: number;
  expires_at?: number | null;
  created_at: number;
  label?: string;
  revoked?: boolean;
  invite_url?: string;
  deep_link?: string;
}

/** Public answer of `validate_invite` (no account data leaks). */
export interface InviteValidation {
  valid: boolean;
  reason?: string | null;
}

/** A registered account shown in the administrator's access list. */
export interface AdminUserDto {
  user_id: string;
  username: string;
  display_name: string;
  created_at: number;
  invited_by_code?: string | null;
  is_server_admin: boolean;
  totp_enabled?: boolean;
  backup_mode?: RecoveryMode;
  banned?: boolean;
}

export type RecoveryMode = "server" | "strict";

export interface SecurityStatus {
  totp_enabled: boolean;
  backup_mode: RecoveryMode;
  has_recovery_key: boolean;
  recovery_key_created_at?: number | null;
  backup_codes_left: number;
}

export interface TotpSetupResponse {
  secret_base32: string;
  otpauth_url: string;
}

export interface TotpEnableResponse {
  backup_codes: string[];
}

export interface BackupCodesResponse {
  backup_codes: string[];
}

export interface AdminRecoveryCodeResponse {
  code: string;
  expires_at: number;
}

/** Reply of the `login` command: finished session or pending 2FA. */
export type LoginResult =
  | { status: "done"; user: UserDto }
  | { status: "two_factor"; challenge_token: string };

/** Reply of the `setup_claim` command; failures keep the HTTP status. */
export type SetupClaimOutcome =
  | { result: "ok"; user: UserDto }
  | { result: "failed"; http_status: number; message: string };

export interface RecoveryResultUi {
  user: UserDto;
  strict: boolean;
  restored_identity: boolean;
  new_recovery_key?: string | null;
}

export interface IceServerConfig {
  urls: string[];
  username?: string | null;
  credential?: string | null;
}

export interface IceConfigResponse {
  ice_servers: IceServerConfig[];
  ttl_seconds: number;
  turn_enabled: boolean;
}

export interface MediaPayload {
  status: "local" | "evicted" | "deferred" | "expired" | "missing" | string;
  mime: string;
  size_bytes: number;
  data_b64: string | null;
}

/** Live WebSocket status reported by the engine (`connection_state` command). */
export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "connected"
  | "server_outdated"
  | "client_outdated";

/** Front door selected in «Сеть и транспорт». */
export type TransportMode = "auto" | "dpi_quic" | "https";

/** What the last successful request actually used. */
export type ActiveTransport = "disconnected" | "https" | "dpi_quic";

export interface TransportSettings {
  mode: TransportMode;
  active_transport: ActiveTransport;
  /** The relay publishes an adaptive UDP (QUIC) listener. */
  server_dpi_available: boolean;
  rtt_ms?: number;
  udp_port?: number;
}

/** Native engine that backs the device pickers (stage 3A). */
export type AudioBackendKind = "wasapi" | "aaudio" | "web" | "mock";

export type AudioDeviceKind = "input" | "output";

export interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
  kind: AudioDeviceKind;
}

export interface AudioDevices {
  inputs: AudioDeviceInfo[];
  outputs: AudioDeviceInfo[];
  backend: AudioBackendKind;
}

/** Voice preferences. Stored locally, never sent to the relay. */
export interface AudioSettings {
  noise_suppression: boolean;
  input_device_id: string;
  output_device_id: string;
}

/** One level snapshot from the “проверить микрофон” meter. */
export interface AudioLevel {
  rms: number;
  peak: number;
  vad: number;
  denoised: boolean;
}

export type EngineEvent =
  | { type: "log"; data: { message: string } }
  | { type: "message"; data: MessageView }
  | { type: "chats"; data: ChatView[] }
  | { type: "storage"; data: StorageStats }
  | { type: "media_stored"; data: { message_id: string } }
  | { type: "media_deferred"; data: { message_id: string; size_bytes: number } }
  | { type: "warning"; data: { message: string } }
  | { type: "integrity_error"; data: { message_id: string; message: string } }
  | {
      type: "peer_key_changed";
      data: { user_id: string; username: string; fingerprint: string };
    }
  | { type: "connection"; data: { online: boolean } }
  | { type: "auth"; data: { user: UserDto } }
  | { type: "session_revoked"; data: { reason: string } }
  | { type: "call_incoming"; data: { call: CallDto } }
  | { type: "call_updated"; data: { call: CallDto } }
  | {
      type: "call_handled_elsewhere";
      data: { call_id: string; by_user_id: string };
    }
  | {
      type: "call_ended";
      data: { call_id: string; chat_id: string; reason: string };
    }
  | { type: "call_error"; data: { code: string; message: string } }
  | {
      type: "call_signal";
      data: { call_id: string; from_user_id: string; signal: CallSignal };
    }
  | {
      type: "call_media_state";
      data: {
        call_id: string;
        user_id: string;
        muted: boolean;
        camera_on: boolean;
        screen_sharing: boolean;
      };
    }
  | {
      type: "group_call_participants";
      data: { chat_id: string; participants: GroupCallParticipant[] };
    }
  | {
      type: "group_call_config";
      data: {
        chat_id: string;
        ice_servers: IceServerConfig[];
        owner_node_id: string | null;
        owner_node_name: string | null;
      };
    }
  | { type: "group_call_sdp"; data: { chat_id: string; sdp: string; kind: string } }
  | { type: "group_call_ice"; data: { chat_id: string; candidate: string } }
  | { type: "group_call_ended"; data: { chat_id: string } }
  | { type: "group_call_error"; data: { code: string; message: string } }
  | {
      type: "message_deleted";
      data: { chat_id: string; message_id: string };
    }  | {
      type: "presence";
      data: {
        user_id: string;
        online: boolean;
        presence_status?: PresenceStatus | null;
        last_seen_at: number;
      };
    }
  | {
      type: "typing";
      data: { chat_id: string; user_id: string; is_typing: boolean };
    }
  | { type: "chat_removed"; data: { chat_id: string } }
  | { type: "group_invite_received"; data: { invite: GroupInviteDto } }
  | {
      type: "group_invite_updated";
      data: { invite_id: string; chat_id: string; status: GroupInviteStatus };
    }
  | { type: "update_progress"; data: { downloaded: number; total: number } }
  | { type: "chat_history_updated"; data: { chat_id: string } }
  | {
      type: "transport_changed";
      data: {
        active_transport: ActiveTransport;
        mode: TransportMode;
        rtt_ms?: number;
      };
    }
  | {
      type: "upload_progress";
      data: {
        message_id: string;
        chat_id: string;
        stage: UploadStage;
        sent: number;
        total: number;
        bytes_sent?: number;
        bytes_total?: number;
        chunks_done?: number;
        chunks_total?: number;
        state?: "uploading" | "paused" | "failed" | "done";
        error?: string | null;
      };
    }
  | {
      type: "file_download_progress";
      data: {
        message_id: string;
        chat_id: string;
        stage: FileDownloadStage;
        received: number;
        total: number;
        saved_path?: string | null;
        saved_name?: string | null;
        error?: string | null;
      };
    }
  | {
      type: "contact_migrated";
      data: {
        chat_id: string;
        contact_id: string;
        old_handle: string;
        new_handle: string;
        old_node_id: string;
        new_node_id: string;
        old_node_name: string;
        new_node_name: string;
        migration_seq: number;
      };
    };

export type UploadStage = "encrypting" | "uploading" | "done" | "failed" | "cancelled";

/** Live save of one attachment into the download folder. */
export type FileDownloadStage =
  | "downloading"
  | "decrypting"
  | "ready"
  | "failed"
  | "cancelled";

export interface FileDownloadState {
  stage: FileDownloadStage;
  received: number;
  total: number;
  error?: string | null;
  savedName?: string | null;
}

/** One decrypted file saved on this device. */
export interface DownloadedFile {
  message_id: string;
  chat_id: string;
  path: string;
  file_name: string;
  size_bytes: number;
  mime: string;
  created_at: number;
}

export type FeedbackKind = "bug" | "suggestion" | "complaint";

export interface FeedbackRequest {
  kind: FeedbackKind;
  text: string;
  contact?: string | null;
  logs?: string | null;
  platform?: string | null;
  app_version?: string | null;
}

export interface FeedbackReportDto {
  id: string;
  kind: FeedbackKind;
  text: string;
  contact?: string | null;
  logs?: string | null;
  platform?: string | null;
  app_version?: string | null;
  user_id?: string | null;
  username?: string | null;
  status: "new" | "resolved" | string;
  created_at: number;
  resolved_at?: number | null;
}

/** In-flight upload shown on the outgoing bubble. */
export interface UploadState {
  stage: UploadStage;
  sent: number;
  total: number;
  error?: string | null;
  state?: "uploading" | "paused" | "failed" | "done";
  chunksDone?: number;
  chunksTotal?: number;
}

export interface AvatarUploadResponse {
  avatar_id: string;
  avatar_hash: string;
}

/** Decrypted call-history JSON stored inside a `kind = "call"` message. */
export interface CallHistory {
  call_kind: "audio" | "video";
  outcome: "completed" | "missed" | "declined" | "cancelled" | string;
  duration_secs: number;
  initiator_id: string;
  participant_count: number;
}

export type MediaKind = "photo" | "video" | "video_note" | "voice" | "audio" | "file";
export interface LoadedMedia {
  status: "local" | "evicted" | "deferred" | "expired" | "missing" | "loading";
  url?: string;
  mime?: string;
  size?: number;
  /** Stage 2D: `url` points at the encrypted-preview thumbnail, not the file. */
  preview?: boolean;
}

export type Theme = "dark" | "light";

export interface UiSettings {
  theme: Theme;
  notifySound: boolean;
  notifyShowText: boolean;
}

// --- calls -----------------------------------------------------------------

export type CallKind = "audio" | "video";

export type CallParticipantState = "ringing" | "joined" | "declined" | "left";

export interface CallParticipant {
  user_id: string;
  username: string;
  state: CallParticipantState;
  role: ChatMemberRole;
  muted: boolean;
  camera_on: boolean;
  screen_sharing: boolean;
}

export interface CallDto {
  call_id: string;
  chat_id: string;
  kind: CallKind;
  initiator_id: string;
  participants: CallParticipant[];
  started_at: number;
  /** Ephemeral ICE/TURN entries minted for this call (stage 3B). */
  ice_servers?: IceServerConfig[];
  /** Home node of the remote participant in a federated direct call. */
  peer_node_id?: string | null;
  peer_node_name?: string | null;
}

/** Opaque WebRTC signalling, routed only inside one call room. */
export type CallSignal =
  | { type: "offer"; data: { sdp: string } }
  | { type: "answer"; data: { sdp: string } }
  | {
      type: "ice_candidate";
      data: {
        candidate: string;
        sdp_mid: string | null;
        sdp_mline_index: number | null;
      };
    }
  | { type: "media_state"; data: { audio_enabled: boolean; video_enabled: boolean } };

export type PeerConnectionState =
  | "new"
  | "connecting"
  | "connected"
  | "disconnected"
  | "failed"
  | "closed";

export interface CallPeerView {
  userId: string;
  connection: PeerConnectionState;
  hasVideo: boolean;
  stream: MediaStream | null;
  audioEnabled: boolean;
  videoEnabled: boolean;
}

// --- group calls (SFU) -----------------------------------------------------

export interface GroupCallParticipant {
  /** SFU peer id; the forwarded stream is labelled `svyaz-<peer_id>`. */
  peer_id: number;
  user_id: string;
  device_id: string;
  display_name: string;
  muted: boolean;
  camera_on: boolean;
  screen_sharing: boolean;
  audio_level: number;
}

export interface GroupCallInfo {
  requires_frame_e2ee?: boolean;
  chat_id: string;
  active: boolean;
  max_participants: number;
  participants: GroupCallParticipant[];
  /** Ephemeral TURN entries of the SFU-owning node (stage 3B). */
  ice_servers?: IceServerConfig[];
  /** Node hosting the SFU room for a federated group call. */
  owner_node_id?: string | null;
  owner_node_name?: string | null;
}
