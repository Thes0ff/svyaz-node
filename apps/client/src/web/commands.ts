import { t as tr } from "../i18n.ts";
// Command dispatcher for the browser build.
//
// The React UI was written against Tauri's `invoke(name, args)`. This module
// answers the same command names with the browser `WebEngine`, so not a single
// screen had to be rewritten. Desktop-only commands (toasts, autostart, native
// updates) resolve to harmless no-ops / defaults.

import { notificationAccess } from "../permissions";
import type {
  AccountSnapshotData,
  AdminUserDto,
  AudioDevices,
  AudioSettings,
  AvatarUploadResponse,
  BackupCodesResponse,
  BlockedUserDto,
  CallDto,
  ChatE2eInfo,
  ChatView,
  DownloadedFile,
  FeedbackReportDto,
  FeedbackRequest,
  GroupCallInfo,
  GroupInviteDto,
  GroupInviteInfo,
  IceConfigResponse,
  InviteCodeInfo,
  MediaPayload,
  MessageView,
  MigrationCert,
  MigrationPeerHint,
  PortableIdentityRoot,
  ProfileInfo,
  ReactionDto,
  RecoveryResultUi,
  ReleaseInfo,
  SearchHit,
  SecurityStatus,
  ServerInfoResponse,
  SessionInfo,
  StorageStats,
  TotpEnableResponse,
  TotpSetupResponse,
  TransportSettings,
  UserDto,
  UserSearchResult,
} from "../types";
import type { ChatMemberKeyDto } from "./api";
import { errorMessage } from "../errorText";
import {
  listWebAudioDevices,
  loadWebAudioSettings,
  saveWebAudioSettings,
  startWebMicTest,
  stopWebMicTest,
} from "./audio";
import * as crypto from "./crypto";
import { AUTO_DOWNLOAD_STEPS, CACHE_LIMIT_STEPS, WebEngine } from "./engine";

export let engine = new WebEngine();

// The browser can only speak HTTPS/WSS 443: there is no raw UDP from a page.
function webTransportSettings(): TransportSettings {
  return {
    mode: "https",
    active_transport: "https",
    server_dpi_available: false,
  };
}

type Args = Record<string, unknown>;

function str(args: Args, key: string): string {
  const value = args[key];
  return typeof value === "string" ? value : "";
}

function optStr(args: Args, key: string): string | null {
  const value = args[key];
  return typeof value === "string" && value.length > 0 ? value : null;
}

function num(args: Args, key: string): number {
  const value = args[key];
  return typeof value === "number" ? value : Number(value ?? 0);
}

function optNum(args: Args, key: string): number | null {
  const value = args[key];
  if (value === null || value === undefined || value === "") return null;
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function bool(args: Args, key: string): boolean {
  return args[key] === true;
}

function optBool(args: Args, key: string): boolean | null {
  const value = args[key];
  return typeof value === "boolean" ? value : null;
}

function list(args: Args, key: string): string[] {
  const value = args[key];
  return Array.isArray(value) ? value.map((item) => String(item)) : [];
}

function bytes(args: Args, key: string): Uint8Array {
  return crypto.b64ToBytes(str(args, key));
}

function openExternal(url: string): void {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    throw new Error(tr("commands1884"));
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(tr("commands1885"));
  }
  window.open(parsed.toString(), "_blank", "noopener,noreferrer");
}

/** Answer one `invoke(name, args)` call. */
export async function dispatch(command: string, args: Args = {}): Promise<unknown> {
  switch (command) {
    case 'ratchet_action':
      return engine.ratchetAction(str(args,'action'),str(args,'chatId'),str(args,'value'));
    // -- lifecycle / profile ------------------------------------------------
    case "engine_info":
      await engine.init();
      return engine.engineInfo() satisfies Promise<ProfileInfo>;
    case "restore_session":
      return engine.restoreSession();
    case "connection_state":
      return engine.connectionState();
    case "ble_status":
    case "ble_set_enabled":
      return { state: "unsupported", peers: 0 };
    case "connection_route":
      return engine.connectionState() === "connected" ? "primary" : "offline";
    case "lan_settings":
      return { nodes: [], binding: "" };
    case "lan_probe":
    case "lan_add":
    case "lan_update":
      throw new Error(tr("commands1886"));
    case "lan_pair_start":
    case "lan_pair_poll":
    case "lan_pair_cancel":
    case "local_server_pair":
      throw new Error(tr("commands1887"));
    case "get_transport_settings":
      return webTransportSettings();
    case "set_transport_mode":
      return webTransportSettings();

    // -- voice (stage 3A) -----------------------------------------------------
    case "audio_list_devices":
      return listWebAudioDevices() satisfies Promise<AudioDevices>;
    case "audio_get_settings":
      return loadWebAudioSettings();
    case "audio_set_settings":
      return saveWebAudioSettings(
        (args.settings ?? null) as Partial<AudioSettings> | null,
      );
    case "audio_start_mic_test":
      await startWebMicTest(bool(args, "loopback"));
      return undefined;
    case "audio_stop_mic_test":
      stopWebMicTest();
      return undefined;
    // -- native call session (stage 3Б-2) ------------------------------------
    // The browser build has no Rust media plane; the web client keeps using
    // the WebView's WebRTC, so these commands only exist for API parity.
    case "native_call_get_enabled":
      return false;
    case "native_call_set_enabled":
      return false;
    case "native_call_start":
    case "native_call_apply_sdp":
    case "native_call_add_ice":
      throw new Error(tr("commands1888"));
    case "native_call_set_muted":
    case "native_call_stop":
      return undefined;
    case "login":
      return engine.login(str(args, "username"), str(args, "password"));
    case "login_two_factor":
      return engine.loginTwoFactor(str(args, "challengeToken"), str(args, "code"));
    case "register":
      return engine.register(
        str(args, "savedKey"),
        str(args, "username"),
        str(args, "password"),
        optStr(args, "displayName"),
        optStr(args, "inviteCode"),
        optNum(args, "acceptedLegalVersion") ?? null,
        args.checks as import("../legalText").LegalChecks,
      );
    case "accept_legal":
      return engine.acceptLegal(num(args, "version"), args.checks as import("../legalText").LegalChecks);
    case "setup_claim": {
      try {
        const user = await engine.setupClaim(
          str(args, "savedKey"),
          str(args, "setupToken"),
          str(args, "username"),
          str(args, "password"),
          optStr(args, "displayName"),
        );
        return { result: "ok", user };
      } catch (error) {
        const failure = error as { status?: number; message?: string };
        return {
          result: "failed",
          http_status: typeof failure.status === "number" ? failure.status : 0,
          message: failure.message || errorMessage(error),
        };
      }
    }
    case "take_pending_deep_link":
      return null;
    case "logout":
      stopWebMicTest();
      engine = await engine.logout();
      return;
    case "recover_with_admin_code":
      return engine.recoverWithAdminCode(
        str(args, "username"),
        str(args, "code"),
        str(args, "newPassword"),
      ) satisfies Promise<RecoveryResultUi>;
    case "recover_with_key":
      return engine.recoverWithKey(
        str(args, "savedKey"),
        str(args, "username"),
        str(args, "recoveryKey"),
        str(args, "newPassword"),
        str(args, "secondFactor"),
      );
    case "restore_identity_from_escrow":
      return engine.restoreIdentityFromEscrow();
    case "export_identity_backup":
      return engine.exportIdentityBackup(str(args, "password"));
    case "import_identity_backup":
      return engine.importIdentityBackup(str(args, "backup"), str(args, "password"));

    // -- stage 4A: portable identity and node migration ----------------------
    case "portable_identity_root":
      return engine.portableIdentityRoot() satisfies Promise<PortableIdentityRoot>;
    case "identity_status":
      return engine.identityStatus();
    case "bind_identity":
      return engine.bindIdentity();
    case "export_account_snapshot":
      return engine.exportAccountSnapshot(str(args, "password"));
    case "export_account_snapshot_with_recovery_key":
      return engine.exportAccountSnapshotWithRecoveryKey(str(args, "recoveryKey"));
    case "import_account_snapshot":
      return engine.importAccountSnapshot(
        str(args, "file"),
        str(args, "password"),
      ) satisfies Promise<AccountSnapshotData>;
    case "import_account_snapshot_with_recovery_key":
      return engine.importAccountSnapshotWithRecoveryKey(
        str(args, "file"),
        str(args, "recoveryKey"),
      ) satisfies Promise<AccountSnapshotData>;
    case "probe_migration_node":
      return engine.probeMigrationNode(str(args, "url")) as Promise<unknown>;
    case "migration_peer_hints":
      return engine.migrationPeerHints() satisfies MigrationPeerHint[];
    case "issue_migration_cert":
      return engine.issueMigrationCert(
        str(args, "newUsername"),
        str(args, "newNodeId"),
        str(args, "newNodeUrl"),
      ) satisfies Promise<MigrationCert>;
    case "account_migrate_out":
      return engine.migrateOut(args.cert as MigrationCert);
    case "account_migrate_in":
      return engine.migrateIn(
        args.cert as MigrationCert,
        Array.isArray(args.peers) ? (args.peers as MigrationPeerHint[]) : engine.migrationPeerHints(),
      );
    case "server_info":
      return engine.serverInfo() satisfies Promise<ServerInfoResponse>;
    case "validate_invite":
      return engine.validateInvite(str(args, "code"));
    case "set_server_url": {
      await engine.init();
      const url = str(args, "url"), key = str(args, "publicKey");
      if (!engine.matchesNode(url, key)) engine = await engine.retire("");
      return engine.selectNode(url, key);
    }

    // -- settings -----------------------------------------------------------
    case "get_setting":
      await engine.init();
      return engine.getSetting(str(args, "key"));
    case "set_setting":
      await engine.init();
      return engine.setSetting(str(args, "key"), str(args, "value"));
    case "update_window_title": {
      const unread = num(args, "unread");
      document.title = unread > 0 ? tr("commands1889", { v0: unread }) : tr("App9");
      return undefined;
    }

    // -- chats --------------------------------------------------------------
    case "list_chats":
      await engine.init();
      return engine.listChats() satisfies ChatView[];
    case "open_chat":
      return engine.openChat(str(args, "chatId")) satisfies Promise<MessageView[]>;
    case "open_chat_at":
      return engine.openChatAt(str(args, "chatId"), str(args, "messageId")) satisfies Promise<
        MessageView[]
      >;
    case "older_messages":
      return engine.olderMessages(
        str(args, "chatId"),
        str(args, "beforeId"),
        optNum(args, "limit") ?? undefined,
      ) satisfies MessageView[];
    case "message_location":
      return engine.messageLocation(str(args, "messageId"));
    case "leave_chat":
      engine.leaveChat();
      return undefined;
    case "create_chat":
      return engine.createChat(str(args, "peerUsername")) satisfies Promise<ChatView>;
    case "resolve_federated_user":
      return engine.resolveFederatedUser(str(args, "handle"));
    case "directory_search":
      return engine.directorySearch(str(args, "query"));
    case "get_privacy":
      return engine.privacy();
    case "update_privacy":
      return engine.updatePrivacy(optBool(args, "discoverable") ?? undefined, optStr(args, "dmPrivacy") ?? undefined);
    case "accept_chat_request":
      return engine.acceptChatRequest(str(args, "chatId"));
    case "decline_chat_request":
      return engine.declineChatRequest(str(args, "chatId"), bool(args, "blockUser"));
    case "node_management":
      return engine.nodeManagement(str(args, "method"), str(args, "path"), args.data);
    case "admin_bridge":
      return engine.adminBridge(str(args,"action"), args.data);
    case "admin_node_settings":
      return engine.adminNodeSettings();
    case "admin_set_node_settings":
      return engine.adminSetNodeSettings(bool(args, "directoryPublic"));
    case "admin_set_media_retention":
      return engine.adminSetMediaRetention(
        str(args, "mode"),
        optNum(args, "maxDiskGb") ?? null,
        optNum(args, "ttlDays") ?? null,
      );
    case "admin_storage_stats":
      return engine.adminStorageStats();
    case "admin_storage_prune":
      return engine.adminStoragePrune();
    case "create_group_chat":
      return engine.createGroupChat(
        str(args, "title"),
        optStr(args, "description"),
        list(args, "inviteeIds"),
        bool(args, "isChannel"),
        bool(args, "commentsEnabled"),
        list(args, "memberHandles"),
      );
    case "update_channel_settings":
      return engine.updateChannelSettings(
        str(args, "chatId"),
        optBool(args, "isChannel"),
        optBool(args, "commentsEnabled"),
      );
    case "get_post_comments":
      return engine.getPostComments(
        str(args, "chatId"),
        str(args, "postId"),
        optNum(args, "beforeSeq"),
      ) satisfies Promise<MessageView[]>;
    case "send_post_comment":
      return engine.sendPostComment(
        str(args, "chatId"),
        str(args, "postId"),
        str(args, "body"),
        optStr(args, "replyToMessageId"),
      ) satisfies Promise<MessageView>;
    case "send_post_comment_media":
      return engine.sendPostCommentMedia(
        str(args, "chatId"),
        str(args, "postId"),
        str(args, "kind"),
        str(args, "filename"),
        str(args, "mime"),
        bytes(args, "dataB64"),
        optNum(args, "durationMs"),
        optStr(args, "caption"),
        optStr(args, "albumId"),
      ) satisfies Promise<MessageView>;
    case "mark_channel_views":
      return engine.markChannelViews(str(args, "chatId"), list(args, "messageIds"));
    case "create_saved_chat":
      return engine.createSavedChat();
    case "rename_chat":
      return engine.renameChat(str(args, "chatId"), str(args, "title"));
    case "update_chat_description":
      return engine.updateChatDescription(str(args, "chatId"), str(args, "description"));
    case "leave_group":
      return engine.leaveGroup(str(args, "chatId"));
    case "mark_chat_read":
      engine.markChatRead(str(args, "chatId"));
      return undefined;
    case "set_chat_muted":
      return engine.setChatMuted(str(args, "chatId"), bool(args, "muted"));
    case "set_chat_pinned":
      return engine.setChatPinned(str(args, "chatId"), bool(args, "pinned"));
    case "set_chat_archived":
      return engine.setChatArchived(str(args, "chatId"), bool(args, "archived"));
    case "set_chat_marked_unread":
      return engine.setChatMarkedUnread(str(args, "chatId"), bool(args, "unread"));
    case "clear_chat_history":
      return engine.clearChatHistory(str(args, "chatId"));
    case "delete_chat":
      return engine.deleteChatLocal(str(args, "chatId"));
    case "set_disappear_ttl":
      return engine.setDisappearTtl(str(args, "chatId"), num(args, "ttlSecs"));
    case "save_chat_draft":
      await engine.saveChatDraft(str(args, "chatId"), optStr(args, "draft"));
      return undefined;

    // -- members / invites ---------------------------------------------------
    case "chat_e2e_info":
      return engine.chatE2eInfo(str(args, "chatId")) satisfies Promise<ChatE2eInfo>;
    case "chat_federation_status":
      return engine.chatFederationStatus(str(args, "chatId"));
    case "add_member":
      return engine.addMember(str(args, "chatId"), str(args, "username")) satisfies Promise<
        ChatMemberKeyDto[]
      >;
    case "kick_member":
      return engine.kickMember(str(args, "chatId"), str(args, "userId"));
    case "set_member_role":
      return engine.setMemberRole(
        str(args, "chatId"),
        str(args, "userId"),
        str(args, "role"),
      );
    case "list_group_invites":
      return engine.listGroupInvites() satisfies Promise<GroupInviteDto[]>;
    case "accept_group_invite":
      return engine.acceptGroupInvite(str(args, "inviteId"));
    case "decline_group_invite":
      return engine.declineGroupInvite(str(args, "inviteId"));
    case "group_chat_invites":
      return engine.groupChatInvites(str(args, "chatId")) satisfies Promise<GroupInviteInfo[]>;
    case "invite_to_group":
      return engine.inviteToGroup(str(args, "chatId"), list(args, "userIds"));
    case "cancel_group_invite":
      return engine.cancelGroupInvite(str(args, "chatId"), str(args, "inviteId"));

    // -- messages -----------------------------------------------------------
    case "send_text":
      return engine.sendText(
        str(args, "chatId"),
        str(args, "body"),
        optStr(args, "replyToMessageId"),
      ) satisfies Promise<MessageView>;
    case "send_media":
      return engine.sendMedia(
        str(args, "chatId"),
        str(args, "kind"),
        str(args, "filename"),
        str(args, "mime"),
        bytes(args, "dataB64"),
        optNum(args, "durationMs"),
        optStr(args, "caption"),
        null,
        null,
        optStr(args, "albumId"),
        optStr(args, "replyTo"),
      ) satisfies Promise<MessageView>;
    case "cancel_upload":
      return engine.cancelUpload(str(args, "messageId"));
    case "resume_upload":
      return engine.resumeUpload(str(args, "messageId"));
    case "pending_uploads":
      return engine.pendingUploads();
    case "forward_message":
      return engine.forwardMessage(str(args, "messageId"), str(args, "targetChatId"));
    case "send_call_history":
      return engine.sendCallHistory(
        str(args, "chatId"),
        str(args, "payload"),
        optStr(args, "callId"),
      );
    case "edit_message":
      return engine.editMessage(str(args, "messageId"), str(args, "body"));
    case "delete_message":
      await engine.deleteMessage(str(args, "messageId"), bool(args, "forEveryone"));
      return undefined;
    case "toggle_reaction":
      return engine.toggleReaction(
        str(args, "messageId"),
        str(args, "emoji"),
      ) satisfies Promise<ReactionDto[]>;
    case "pin_message":
      await engine.pinMessage(str(args, "chatId"), str(args, "messageId"));
      return undefined;
    case "unpin_message":
      await engine.unpinMessage(str(args, "chatId"));
      return undefined;
    case "send_typing":
      engine.sendTyping(str(args, "chatId"), bool(args, "isTyping"));
      return undefined;
    case "search_messages":
      await engine.init();
      return engine.searchMessages(
        optStr(args, "chatId"),
        str(args, "query"),
        Number(args.limit ?? 100),
      ) satisfies SearchHit[];
    case "list_chat_media":
      await engine.init();
      return engine.listChatMedia(str(args, "chatId"), str(args, "category"));
    case "chat_media_counts":
      await engine.init();
      return engine.chatMediaCounts(str(args, "chatId"));
    case "media_payload":
      return engine.mediaPayload(str(args, "messageId")) satisfies Promise<MediaPayload>;
    case "media_preview_payload":
      return engine.mediaPreviewPayload(str(args, "messageId")) satisfies Promise<MediaPayload>;
    case "download_media_preview":
      return engine.downloadMediaPreview(str(args, "messageId")) satisfies Promise<MediaPayload>;
    case "download_deferred_media":
      return engine.downloadDeferredMedia(str(args, "messageId"));
    case "export_cached_media":
      return engine.exportCachedMedia(str(args, "messageId"), str(args, "suggestedName"));
    case "download_file_with_progress":
      return engine.downloadFile(str(args, "messageId")) satisfies Promise<DownloadedFile>;
    case "cancel_file_download":
      engine.cancelFileDownload(str(args, "messageId"));
      return undefined;
    case "open_downloaded_file":
      return engine.openDownloadedFile(str(args, "messageId"));
    case "reveal_downloaded_file":
      return engine.revealDownloadedFile(str(args, "messageId"));
    case "share_downloaded_file":
      return engine.shareDownloadedFile(str(args, "messageId"));
    case "save_downloaded_file":
      return engine.saveDownloadedFile(str(args, "messageId"));

    // -- storage ------------------------------------------------------------
    case "storage_stats":
      await engine.init();
      return engine.storageStats() satisfies StorageStats;
    case "set_cache_limit":
      await engine.init();
      return engine.setCacheLimit(num(args, "bytes"));
    case "clear_cache":
      return engine.clearCache();
    case "clear_cache_filtered":
      return engine.clearCacheFiltered(
        optStr(args, "chatId"),
        list(args, "types"),
        bool(args, "includeProtected"),
      );
    case "set_media_protected":
      return engine.setMediaProtected(
        str(args, "messageId"),
        bool(args, "protected"),
      );
    case "auto_download_max_bytes":
      await engine.init();
      return engine.autoDownloadBytes();
    case "set_auto_download_max_bytes":
      return engine.setAutoDownloadBytes(num(args, "bytes"));
    case "cache_limit_options":
      return CACHE_LIMIT_STEPS;
    case "auto_download_options":
      return AUTO_DOWNLOAD_STEPS;

    // -- directory / profile -------------------------------------------------
    case "search_users":
      return engine.searchUsers(
        str(args, "query"),
        Number(args.limit ?? 20),
      ) satisfies Promise<UserSearchResult[]>;
    case "recent_contacts":
      return engine.recentContacts() satisfies Promise<UserSearchResult[]>;
    case "set_perk":
      if (typeof args.token !== "string") throw new Error(tr("commands1890"));
      return engine.setPerk(args.token);
    case "set_profile":
      return engine.setProfile(
        optStr(args, "displayName"),
        optStr(args, "bio"),
      ) satisfies Promise<UserDto>;
    case "set_read_receipts":
      return engine.setReadReceipts(bool(args, "enabled"));
    case "list_blocked_users":
      return engine.listBlockedUsers() satisfies Promise<BlockedUserDto[]>;
    case "block_user":
      return engine.blockUser(str(args, "userId"));
    case "unblock_user":
      return engine.unblockUser(str(args, "userId"));

    // -- avatars ------------------------------------------------------------
    case "upload_my_avatar":
      return engine.uploadMyAvatar(bytes(args, "dataB64")) satisfies Promise<AvatarUploadResponse>;
    case "delete_my_avatar":
      return engine.deleteMyAvatar();
    case "upload_chat_avatar":
      return engine.uploadChatAvatar(str(args, "chatId"), bytes(args, "dataB64"));
    case "delete_chat_avatar":
      return engine.deleteChatAvatar(str(args, "chatId"));
    case "avatar_data":
      return engine.avatarData(str(args, "avatarId"), str(args, "hash"));

    // -- security -----------------------------------------------------------
    case "security_status":
      return engine.securityStatus() satisfies Promise<SecurityStatus>;
    case "totp_setup":
      return engine.totpSetup(str(args, "currentPassword")) satisfies Promise<TotpSetupResponse>;
    case "totp_enable":
      return engine.totpEnable(str(args, "code")) satisfies Promise<TotpEnableResponse>;
    case "totp_disable":
      return engine.totpDisable(str(args, "currentPassword"));
    case "regenerate_backup_codes":
      return engine.regenerateBackupCodes(
        str(args, "currentPassword"),
      ) satisfies Promise<BackupCodesResponse>;
    case "generate_recovery_key":
      return crypto.createRecoveryKey();
    case "create_recovery_key":
      return engine.createRecoveryKey(str(args, "currentPassword"), str(args, "savedKey"));
    case "delete_recovery_key":
      return engine.deleteRecoveryKey(str(args, "currentPassword"));
    case "set_recovery_mode":
      return engine.setRecoveryMode(bool(args, "strict"), str(args, "currentPassword"), optStr(args, "savedKey"), args.consent === true);
    case "admin_issue_recovery_code":
      return engine.adminIssueRecoveryCode(str(args, "userId"));
    case "admin_revoke_recovery_codes":
      return engine.adminRevokeRecoveryCodes(str(args, "userId"));
    case "admin_reset_totp":
      return engine.adminResetTotp(str(args, "userId"));

    // -- sessions / admin ----------------------------------------------------
    case "list_sessions":
      return engine.listSessions() satisfies Promise<SessionInfo[]>;
    case "revoke_session":
      return engine.revokeSession(str(args, "sessionId"));
    case "change_password":
      return engine.changePassword(
        str(args, "currentPassword"),
        str(args, "newPassword"),
        bool(args, "revokeOtherSessions"),
      );
    case "admin_users":
      return engine.adminUsers() satisfies Promise<AdminUserDto[]>;
    case "developer_feedback_config_status":
      return engine.developerFeedbackStatus();
    case "submit_developer_feedback":
      return engine.submitDeveloperFeedback(args.payload as FeedbackRequest);
    case "submit_feedback":
      return engine.submitFeedback(args.request as FeedbackRequest);
    case "admin_feedback":
      return engine.adminFeedback() satisfies Promise<FeedbackReportDto[]>;
    case "admin_set_feedback_status":
      return engine.adminSetFeedbackStatus(str(args, "id"), str(args, "status"));
    case "create_invite":
      return engine.createInvite(
        optNum(args, "maxUses"),
        optNum(args, "ttlHours"),
        optStr(args, "label"),
      ) satisfies Promise<InviteCodeInfo>;
    case "list_invites":
      return engine.listInvites() satisfies Promise<InviteCodeInfo[]>;
    case "revoke_invite":
      return engine.revokeInvite(str(args, "code"));

    // -- sync / PIN ----------------------------------------------------------
    case "export_sync_bundle":
      return engine.exportSyncBundle(str(args, "passphrase"));
    case "import_sync_bundle":
      return engine.importSyncBundle(str(args, "passphrase"));
    case "pin_status":
      await engine.init();
      return engine.pinStatus();
    case "set_pin":
      return engine.setPin(str(args, "pin"));
    case "verify_pin":
      return engine.verifyPin(str(args, "pin"));
    case "clear_pin":
      return engine.clearPin(str(args, "pin"));

    // -- calls ---------------------------------------------------------------
    case "ice_config":
      return engine.iceConfig() satisfies Promise<IceConfigResponse>;
    case "start_call":
      stopWebMicTest();
      engine.startCall(str(args, "chatId"), str(args, "kind"), list(args, "inviteeIds"));
      return undefined;
    case "accept_call":
      stopWebMicTest();
      engine.acceptCall(str(args, "callId"));
      return undefined;
    case "decline_call":
      engine.declineCall(str(args, "callId"));
      return undefined;
    case "leave_call":
      engine.leaveCall(str(args, "callId"));
      return undefined;
    case "end_call":
      engine.endCall(str(args, "callId"));
      return undefined;
    case "set_call_media_state":
      engine.setCallMediaState(
        str(args, "callId"),
        bool(args, "muted"),
        bool(args, "cameraOn"),
        bool(args, "screenSharing"),
      );
      return undefined;
    case "send_call_signal":
      engine.sendCallSignal(
        str(args, "callId"),
        str(args, "toUserId"),
        args.signal as never,
      );
      return undefined;
    case "get_active_call":
      return engine.getActiveCall() satisfies CallDto | null;

    // -- group calls (SFU) ---------------------------------------------------
    case "get_group_call":
      return engine.groupCallInfo(str(args, "chatId")) satisfies Promise<GroupCallInfo>;
    case "group_call_channel":
      return engine.callChannel(str(args, "chatId"));
    case "group_call_join":
      stopWebMicTest();
      engine.groupCallJoin(str(args, "chatId"), str(args, "challenge"));
      return undefined;
    case "group_call_sdp":
      engine.groupCallSdp(str(args, "chatId"), str(args, "sdp"), str(args, "kind"));
      return undefined;
    case "group_call_ice":
      engine.groupCallIce(str(args, "chatId"), str(args, "candidate"));
      return undefined;
    case "group_call_state":
      engine.groupCallState(
        str(args, "chatId"),
        optBool(args, "muted"),
        optBool(args, "video"),
        optBool(args, "screen"),
        optNum(args, "audioLevel"),
      );
      return undefined;
    case "group_call_leave":
      engine.groupCallLeave(str(args, "chatId"));
      return undefined;

    // -- updates (PWA refreshes through the service worker) -------------------
    case "current_platform":
      return engine.currentPlatform();
    case "app_version":
      return engine.appVersion();
    case "check_update":
      return engine.checkUpdate() satisfies Promise<ReleaseInfo | null>;
    case "download_update":
      throw new Error(tr("commands1891"));
    case "install_update":
      return undefined;
    case "install_desktop_update":
      throw new Error(tr("commands1892"));

    // -- notifications / links ----------------------------------------------
    case "notification_permission":
      return notificationAccess();
    case "request_notification_permission":
      return notificationAccess(true);
    case "notify": {
      if (typeof Notification === "undefined" || Notification.permission !== "granted") {
        return undefined;
      }
      try {
        new Notification(str(args, "title") || tr("App9"), {
          body: str(args, "body"),
          icon: "/icons/icon-192.png?v=1.3.1",
          badge: "/icons/icon-192.png?v=1.3.1",
        });
      } catch {
        /* some browsers require the service worker path */
      }
      return undefined;
    }
    case "open_external":
      openExternal(str(args, "url"));
      return undefined;
    case "web_push_state":
      return (await import("./push")).webPushState();
    case "enable_web_push":
      return (await import("./push")).enableWebPush();
    case "disable_web_push":
      return (await import("./push")).disableWebPush();
    case "web_push_resync":
      return (await import("./push")).resyncWebPush();
    case "web_push_diagnostics":
      return (await import("./push")).webPushDiagnostics();
    case "web_push_test":
      return (await import("./push")).showWebTestNotification();

    // -- desktop-only no-ops -------------------------------------------------
    case "get_autostart_enabled":
      return false;
    case "set_autostart_enabled":
      return false;
    case "show_desktop_toast":
    case "set_desktop_toast_height":
    case "toast_open_chat":
    case "toast_call_action":
    case "dismiss_desktop_toast":
    case "dismiss_desktop_toast_chat":
    case "dismiss_desktop_toast_call":
    case "open_system_notification_settings":
    case "request_battery_unrestricted":
    case "set_background_service_enabled":
    case "set_call_active":
      return undefined;
    case "toast_sync_toasts":
    case "take_pending_wakeup":
      return [];
    case "main_window_state":
      return { visible: true, focused: document.hasFocus() };
    default:
      throw new Error(tr("commands1893", { v0: command }));
  }
}
