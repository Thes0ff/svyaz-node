import { t as tr } from "../i18n.ts";
import { developerPolicyEnabled, developerRecipient, postDeveloperEnvelope, type FeedbackStatus } from "../developerFeedbackConfig";
// Browser implementation of the messenger engine.
//
// This mirrors `crates/client-core/src/engine.rs`: the same HTTP endpoints, the
// same WebSocket frames and the same E2E crypto (compiled from the shared
// `messeger-crypto` crate to WASM). The only differences are storage (IndexedDB
// instead of SQLite) and transport plumbing (fetch/WebSocket instead of reqwest).

import type {
  AccountSnapshotData,
  AdminRecoveryCodeResponse,
  AdminUserDto,
  FeedbackReportDto,
  FeedbackRequest,
  AvatarUploadResponse,
  BackupCodesResponse,
  BlockedUserDto,
  CallDto,
  CallSignal,
  ChatE2eInfo,
  ChatView,
  ConnectionState,
  E2eDeviceInfo,
  E2eMemberInfo,
  FederatedUserInfo,
  FileDownloadStage,
  GroupCallInfo,
  GroupCallParticipant,
  GroupFederationStatus,
  GroupInviteDto,
  GroupInviteInfo,
  GroupInviteStatus,
  IceConfigResponse,
  IdentityStatus,
  IceServerConfig,
  InviteCodeInfo,
  MediaCategoryCount,
  MediaPayload,
  MediaState,
  MessageLocation,
  MigrateInResponse,
  MigrateOutResponse,
  MigrationCert,
  MigrationPeerHint,
  MessageView,
  DirectorySearchResult,
  DownloadedFile,
  NodeSettings,
  AdminStorageStats,
  StoragePruneResult,
  PortableIdentityRoot,
  PowParams,
  PowStamp,
  PresenceStatus,
  PrivacySettings,
  ProfileInfo,
  ReactionDto,
  RecoveryResultUi,
  ReleaseInfo,
  SearchHit,
  SecurityStatus,
  SnapshotChat,
  SnapshotContact,
  SnapshotGroup,
  ServerInfoResponse,
  SessionInfo,
  StorageStats,
  TotpEnableResponse,
  TotpSetupResponse,
  UploadStage,
  UserDto,
  UserSearchResult,
} from "../types";
import type { E2eEnvelope } from "./envelope";
import { resolveMediaMime } from "../media";
import { validAlbumId, visualKind } from "../mediaAlbum";
import type {
  ChannelViewCount,
  ChatDto,
  ChatMemberDeviceDto,
  ChatMemberKeyDto,
  LoginResponseDto,
  MessageDto,
  RecoveryResponseDto,
} from "./api";
import { Api, ApiFailure, isApiFailure } from "./api";
import { WebStore, type StoredMessage, type StoredUpload } from "./db";
import { historyName, readSession } from "./sessionScope";
import { checkSnapshotRoot, loadPair } from "./identityKeys";
import * as crypto from "./crypto";
import { openRecovery, packRecovery, uniqueHistory, validateInstall, validHistoryDevice, type PendingRecovery, type Package } from './recovery';
import { WsClient, type RawServerEvent } from "./ws";
import { emitEvent } from "./events";
import { diag } from "../diagnostics";
import { sliceAround } from "../messageJump";
import { probeCompatibility } from "./compatibility";

const PROTOCOL_VERSION = 2;
const APP_VERSION = "1.3.0";

/** Call-related error codes (stage 3B); the PWA resets its call UI on them. */
const CALL_ERROR_CODES = new Set([
  "remote_node_unreachable",
  "remote_node_rejected",
  "request_pending",
  "recipient_private",
  "federation_peer_blocked",
  "federation_error",
]);
/** Catch-up page size for `GET /api/messages` (the relay caps at 1000). */
const SYNC_PAGE = 500;
const SYNC_MAX_PAGES = 100;
/** Rows returned when a chat is opened; older pages load on scroll. */
const CHAT_INITIAL_WINDOW = 60;
/** Page size for “load older messages” (mirrors the Rust engine). */
const CHAT_HISTORY_PAGE = 80;
const DEFAULT_AUTO_DOWNLOAD = 5 * 1024 * 1024;
/** Matches `MEDIA_CHUNKED_THRESHOLD_BYTES` in `messeger-shared`. */
const CHUNKED_THRESHOLD = 1024 * 1024;
const UPLOAD_CONCURRENCY = 3;
const DEFAULT_CACHE_LIMIT = 50 * 1024 * 1024;
export const CACHE_LIMIT_STEPS = [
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
export const AUTO_DOWNLOAD_STEPS = [0, 2 * 1024 * 1024, 5 * 1024 * 1024, 10 * 1024 * 1024, 25 * 1024 * 1024];

type MediaProgress = (stage: "downloading" | "decrypting", received: number, total: number) => void;

interface MessagePayload {
  album_id?: string;
  body?: string;
  media_key_b64?: string;
  media_nonce_b64?: string;
  media_mime?: string;
  media_plaintext_sha256?: string;
  media_plaintext_size?: number;
  media_duration_ms?: number;
  media_file_name?: string;
  /** Stage 2D: separate encrypted ≈320 px thumbnail beside the original. */
  preview_media_id?: string;
  preview_key_b64?: string;
  preview_nonce_b64?: string;
  preview_mime?: string;
  preview_plaintext_sha256?: string;
  preview_width?: number;
  preview_height?: number;
  forwarded_from?: string;
  min_protocol_version?: number;
}

interface Identity {
  secret_b64: string;
  public_b64: string;
}

/** Stage 2D: encrypted thumbnail ready to attach to the outgoing payload. */
interface PreparedPreview {
  mediaId: string;
  keyB64: string;
  nonceB64: string;
  mime: string;
  sha256: string;
  width: number | null;
  height: number | null;
  bytes: Uint8Array;
}

function nowMs(): number {
  return Date.now();
}

/** Leading zero bits of a hex BLAKE3 digest (the PoW strength). */
function leadingZeroBits(digestHex: string): number {
  let bits = 0;
  for (let i = 0; i < digestHex.length; i += 2) {
    const byte = parseInt(digestHex.slice(i, i + 2), 16);
    if (byte === 0) {
      bits += 8;
      continue;
    }
    bits += Math.clz32(byte) - 24;
    break;
  }
  return bits;
}

/** Brute-force a first-contact stamp (about 0.5–1.5 s at 19 bits). */
async function solvePow(params: PowParams): Promise<PowStamp> {
  const difficulty = Math.min(Math.max(params.difficulty_bits, 1), 32);
  const timestamp = nowMs();
  for (let attempt = 0; ; attempt += 1) {
    const nonce = attempt.toString(16);
    const payload = `${params.sender}|${params.recipient}|${timestamp}|${nonce}`;
    const digest = await crypto.blake3Hex(new TextEncoder().encode(payload));
    if (leadingZeroBits(digest) >= difficulty) {
      return { nonce, difficulty, timestamp };
    }
  }
}

function newId(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in window.crypto) {
    return window.crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function bytesPart(bytes: Uint8Array): BlobPart {
  return bytes as unknown as BlobPart;
}

function errorText(error: unknown): string {
  if (error instanceof ApiFailure) return error.message;
  if (error instanceof Error) return error.message;
  return String(error);
}

function isNoKeyError(error: unknown): boolean {
  return error instanceof Error && "code" in error && error.code === "no_wrapped_key";
}

function detectDeviceName(): string {
  const ua = navigator.userAgent;
  if (/iPhone/i.test(ua)) return "iPhone";
  if (/iPad/i.test(ua)) return "iPad";
  if (/Android/i.test(ua)) return "Android";
  if (/Macintosh|Mac OS X/i.test(ua)) return tr("engine1899");
  if (/Windows/i.test(ua)) return tr("engine1900");
  return tr("engine1901");
}

function asRecord(value: unknown): Record<string, unknown> {
  return (value ?? {}) as Record<string, unknown>;
}

async function pendingKey(base: string, username: string): Promise<string> {
  const scope = new TextEncoder().encode(JSON.stringify([base, username.trim().toLowerCase()]));
  return "pending_recovery_v1:" + await crypto.sha256(scope);
}

export class WebEngine {
  readonly api = new Api();
  readonly store = new WebStore();
  private readonly lifetime = new AbortController();
  private nodeKey = "";
  private ratchet?: import("./ratchet").WebRatchet;
  private floor(id: string) {
    return this.store.getSetting(`v3:${id}`) === "1";
  }
  private async refreshRatchet() {
    if (this.ratchet && !this.ratchet.lostOwnership) return this.ratchet.sync();
    const heads = await this.api.get<Record<string, string>>("/api/e2ee/heads").catch(() => ({}));
    for (const id of Object.keys(heads)) await this.store.setSetting(`v3:${id}`, "1");
  }
  private lockRatchet() {
    this.ratchet?.close();
    this.ratchet = undefined;
  }
  async ratchetAction(action: string, chat: string, value: string) {
    const user = this.requireMe();
    if (action === "lock") this.lockRatchet();
    if (action === "unlock") {
      this.lockRatchet();
      const { WebRatchet } = await import("./ratchet");
      const vault = new WebRatchet(
        this.api, this.nodeKey,
        id => this.store.setSetting(`v3:${id}`, "1"),
        id => this.store.chat(id)?.kind === "group",
      );
      this.ratchet = vault;
      try {
        if (!this.identityRoot || user.id !== this.me?.id) throw Error();
        await vault.unlock(value, user.id, this.deviceId, this.identityRoot);
        if (this.ratchet !== vault || user.id !== this.me?.id) throw Error();
      } catch {
        vault.close();
        if (this.ratchet === vault) this.ratchet = undefined;
        throw Error(tr("engine1902"));
      }
    }
    const v = this.ratchet;
    if (["status", "lock", "unlock"].includes(action)) {
      await v?.checkOwner();
      const view = v?.status(chat);
      if (this.floor(chat) && view?.status === "available") return { status: "trust" };
      if (!this.floor(chat) && view?.status === "lost") return { status: "legacy" };
      return view ?? { status: this.floor(chat) ? "locked" : "legacy" };
    }
    if (!v) throw Error(tr("engine1903"));
    try {
      if (action === "send") return await v.send(chat, value);
      if (action === "preview" || (action === "approve" && value)) return await v.vote(chat, value || undefined);
    } catch {
      if (v.status(chat).status === "lost") throw Error(tr("engine1904"));
    }
    throw Error(tr("engine1905"));
  }

  private identity: Identity | null = null;
  private importedDevice = false;
  private identityRoot: Identity | null = null;
  private deviceId = "";
  private deviceName = detectDeviceName();
  private me: UserDto | null = null;
  private ws: WsClient | null = null;
  /** Mirrors the last `connection` event so a late-mounting UI can read it. */
  private wsOnline = false;
  private incompatibility: "server_outdated" | "client_outdated" | null = null;
  private compatibilityCheckId = 0;
  private activeChatId: string | null = null;
  /** Latest-wins generation: a stalled catch-up may not touch the open feed. */
  private switchGeneration = 0;
  private currentCall: CallDto | null = null;
  private initPromise: Promise<void> | null = null;
  private readonly autoSynced = new Set<string>();
  private catchUpRunning = false;
  private catchUpAgain = false;
  private wakeInstalled = false;
  private lastWakeAt = 0;
  private lastEscrowCheckAt = 0;
  private readonly uploads = new Map<string, () => void>();

  // -- lifecycle ----------------------------------------------------------

  init(): Promise<void> {
    if (!this.initPromise) this.initPromise = this.doInit();
    return this.initPromise;
  }

  private async doInit(): Promise<void> {
    await this.store.init();
    await crypto.initCrypto();

    // The persistent device belongs to the verified account's history DB.
    this.identity = await crypto.generateIdentity();
    this.deviceId = newId();
    const rootPublic = this.store.getSetting("identity_root_public");
    const root = await loadPair(this.store.getSetting("identity_root_secret"), rootPublic,
      crypto.deriveIdentityRootPublic, crypto.generateIdentityRoot);
    if (root.public_b64 !== rootPublic) await this.store.saveKeyPair(root.secret_b64, root.public_b64);
    this.identityRoot = root;
    this.deviceName = this.store.getSetting("device_name") || this.deviceName;

    await this.store.setSetting("token", null); // unbound legacy token
  }

  async selectNode(url: string, key: string): Promise<ProfileInfo> {
    await this.init();
    if (!key || url !== this.api.base) throw new Error(tr("engine1906"));
    if (this.nodeKey && key !== this.nodeKey) throw new Error(tr("engine1907"));
    this.nodeKey = key;
    if (!readSession(this.store.getSetting("session_v1"), url, key)) {
      await this.store.setSetting("session_v1", null);
    }
    return this.engineInfo();
  }

  async retire(key = this.nodeKey): Promise<WebEngine> {
    this.lifetime.abort();
    this.stopWs();
    for (const abort of this.uploads.values()) abort();
    for (const controller of this.store.downloadAborts.values()) controller.abort();
    this.avatarCache.clear();
    await this.clearSession();
    this.store.close();
    const next = new WebEngine();
    next.nodeKey = key;
    await next.init();
    return next;
  }

  matchesNode(url: string, key: string): boolean {
    return this.api.base === url && (!this.nodeKey || key === this.nodeKey);
  }

  // -- event helpers ------------------------------------------------------

  private emit(event: unknown): void {
    if (this.lifetime.signal.aborted) return;
    emitEvent("engine-event", event);
  }

  private emitChats(): void {
    this.emit({ type: "chats", data: this.store.listChats() });
  }

  private emitMessage(message: StoredMessage): void {
    this.emit({ type: "message", data: message });
  }

  private emitStorage(): void {
    this.emit({ type: "storage", data: this.storageStats() });
  }

  private emitWarning(message: string): void {
    this.emit({ type: "warning", data: { message } });
  }

  private emitIntegrity(messageId: string, message: string): void {
    this.emit({ type: "integrity_error", data: { message_id: messageId, message } });
  }

  // -- auth ---------------------------------------------------------------

  currentUser(): UserDto | null {
    if (this.me?.perk_expires_at != null && this.me.perk_expires_at <= Date.now()) {
      this.me = { ...this.me };
      delete this.me.perk_tier;
      delete this.me.perk_expires_at;
    }
    return this.me;
  }

  private requireMe(): UserDto {
    if (!this.me) throw new Error(tr("db1896"));
    return this.me;
  }

  private requireIdentity(): Identity {
    if (!this.identity) throw new Error(tr("engine1908"));
    return this.identity;
  }

  private requireIdentityRoot(): Identity {
    if (!this.identityRoot) throw new Error(tr("engine1909"));
    return this.identityRoot;
  }

  async serverInfo(): Promise<ServerInfoResponse> {
    return this.api.get<ServerInfoResponse>("/api/server-info");
  }

  async validateInvite(code: string): Promise<{ valid: boolean; reason?: string | null }> {
    const trimmed = extractInviteCode(code);
    return this.api.get(`/api/invites/validate/${encodeURIComponent(trimmed)}`);
  }

  /** Stage 4A: best-effort proof of portable root key possession for auth. */
  private async identityBindFields(username: string): Promise<Record<string, unknown>> {
    const root = this.identityRoot;
    if (!root || this.store.getSetting(await pendingKey(this.api.base, username))) return {};
    try {
      const node = await this.api.get<{ node_id?: string }>("/api/node/info");
      const nodeId = String(node.node_id ?? "").trim();
      if (!nodeId) return {};
      const timestamp = nowMs();
      const signature = await crypto.signIdentityBind(
        root.secret_b64,
        username,
        nodeId,
        timestamp,
      );
      return {
        identity_pubkey: root.public_b64,
        identity_bind_timestamp: timestamp,
        identity_bind_signature: signature,
      };
    } catch {
      return {};
    }
  }

  async login(username: string, password: string): Promise<{ status: "done"; user: UserDto } | { status: "two_factor"; challenge_token: string }> {
    await this.init();
    const identity = this.requireIdentity();
    const trimmed = username.trim();
    const bind = await this.identityBindFields(trimmed);
    const body = {
      username: trimmed,
      password,
      public_key: identity.public_b64,
      device_name: this.deviceName,
      device_id: this.deviceId,
      ...bind,
    };
    let response: LoginResponseDto | { requires_2fa: boolean; challenge_token: string };
    try {
      response = await this.api.post<LoginResponseDto | { requires_2fa: boolean; challenge_token: string }>(
        "/api/auth/login",
        body,
      );
    } catch (error) {
      if (!isApiFailure(error) || error.code !== "identity_already_bound") throw error;
      // The account is bound to its permanent identity: log in normally and
      // leave the existing binding untouched.
      response = await this.api.post<LoginResponseDto | { requires_2fa: boolean; challenge_token: string }>(
        "/api/auth/login",
        {
          username: trimmed,
          password,
          public_key: identity.public_b64,
          device_name: this.deviceName,
          device_id: this.deviceId,
        },
      );
    }
    if ("requires_2fa" in response && response.requires_2fa) {
      await this.store.setSetting("pending_login_username", trimmed);
      return { status: "two_factor", challenge_token: response.challenge_token };
    }
    const data = response as LoginResponseDto;
    const user = await this.finishAuth(data, undefined, [], true);
    return { status: "done", user };
  }

  async loginTwoFactor(challengeToken: string, code: string): Promise<UserDto> {
    const identity = this.requireIdentity();
    const username = (this.store.getSetting("pending_login_username") ?? "").trim();
    const bind = username ? await this.identityBindFields(username) : {};
    const body = {
      challenge_token: challengeToken,
      code: code.trim(),
      public_key: identity.public_b64,
      device_name: this.deviceName,
      device_id: this.deviceId,
      ...bind,
    };
    let data: LoginResponseDto;
    try {
      data = await this.api.post<LoginResponseDto>("/api/auth/login/2fa", body);
    } catch (error) {
      if (!isApiFailure(error) || error.code !== "identity_already_bound") throw error;
      data = await this.api.post<LoginResponseDto>("/api/auth/login/2fa", {
        challenge_token: challengeToken,
        code: code.trim(),
        public_key: identity.public_b64,
        device_name: this.deviceName,
        device_id: this.deviceId,
      });
    }
    return this.finishAuth(data, undefined, [], true);
  }

  async register(
    savedKey: string,
    username: string,
    password: string,
    displayName: string | null,
    inviteCode: string | null,
    acceptedLegalVersion: number | null = null,
    checks: import("../legalText").LegalChecks = {},
  ): Promise<UserDto> {
    await this.init();
    const identity = this.requireIdentity();
    const trimmed = username.trim();
    const bind = await this.identityBindFields(trimmed);
    const data = await this.api.post<LoginResponseDto>("/api/auth/register-v2", {
      recovery: await packRecovery(crypto, savedKey, this.recoveryIdentity(), []),
      username: trimmed,
      password,
      display_name: displayName?.trim() || null,
      public_key: identity.public_b64,
      invite_code: inviteCode?.trim() || null,
      accepted_legal_version: acceptedLegalVersion,
      checks,
      device_name: this.deviceName,
      device_id: this.deviceId,
      ...bind,
    });
    return this.finishAuth(data);
  }

  /** `POST /api/account/accept-legal` — bump the accepted document version. */
  async acceptLegal(version: number, checks: import("../legalText").LegalChecks): Promise<UserDto> {
    const user = await this.api.post<UserDto>("/api/account/accept-legal", { version, checks });
    this.me = user;
    return user;
  }

  /** First-run bootstrap: redeem the setup token and start the admin session. */
  async setupClaim(
    savedKey: string,
    setupToken: string,
    username: string,
    password: string,
    displayName: string | null,
  ): Promise<UserDto> {
    await this.init();
    const identity = this.requireIdentity();
    const trimmed = username.trim();
    const bind = await this.identityBindFields(trimmed);
    const data = await this.api.post<LoginResponseDto>("/api/setup/claim-v2", {
      recovery: await packRecovery(crypto, savedKey, this.recoveryIdentity(), []),
      setup_token: setupToken.trim(),
      username: trimmed,
      password,
      display_name: displayName?.trim() || null,
      public_key: identity.public_b64,
      device_name: this.deviceName,
      device_id: this.deviceId,
      ...bind,
    });
    return this.finishAuth(data);
  }

  private async openDevice(userId: string): Promise<void> {
    const url = this.api.base, key = this.nodeKey;
    const saved = readSession(this.store.getSetting("session_v1"), url, key);
    await this.store.openHistory(historyName(url, key, userId));
    this.lifetime.signal.throwIfAborted();
    let secret = this.store.getSetting("identity_secret");
    let publicKey = this.store.getSetting("identity_public");
    let id = this.store.getSetting("device_id");
    const empty = secret === null && publicKey === null && id === null;
    const legacy = empty && saved?.userId === userId;
    if (this.importedDevice || (empty && !legacy)) {
      const pair = this.requireIdentity();
      await this.store.saveKeyPair(pair.secret_b64, pair.public_b64, this.deviceId);
      this.importedDevice = false;
      return;
    }
    if (legacy) [secret, publicKey, id] = await this.store.legacyDevice();
    if (!id?.trim() || !secret) throw new Error(tr("engine1910"));
    const pair = await loadPair(secret, publicKey, crypto.derivePublic, crypto.generateIdentity);
    if (legacy || publicKey !== pair.public_b64) await this.store.saveKeyPair(secret, pair.public_b64, id);
    this.identity = pair;
    this.deviceId = id;
  }

  private async finishAuth(
    data: LoginResponseDto, recovered?: crypto.ImportedBackup, history: crypto.ImportedBackup[] = [], resume = false,
  ): Promise<UserDto> {
    const url = this.api.base, key = this.nodeKey, userId = data.user.id;
    const scope = await pendingKey(url, data.user.username);
    const raw = resume ? this.store.getSetting(scope) : null;
    if (raw !== null) {
      try {
        if (raw.length > 65536) throw new Error(tr("recoveryInvalid"));
        const pending: PendingRecovery = JSON.parse(raw);
        if (pending.scope !== scope || (pending.userId !== undefined && typeof pending.userId !== "string")) {
          throw new Error(tr("recoveryInvalid"));
        }
        if (pending.userId === undefined || pending.userId === userId) {
          await validateInstall(crypto, pending.current, pending.history);
          recovered = pending.current;
          history = pending.history;
        }
      } catch {
        diag.warn("e2e", "discarding invalid pending recovery");
        await this.store.writeSettings({ [scope]: null });
      }
    }
    const provisional = this.requireIdentity();
    const imported = this.importedDevice || Boolean(recovered);
    let undo: (() => Promise<void>) | undefined;
    if (recovered) {
      await this.store.openHistory(historyName(url, key, userId));
    } else {
      await this.openDevice(userId);
    }
    try {
      this.lifetime.signal.throwIfAborted();
      if (recovered) {
        let merged;
        try {
          const local = this.store.getSetting("identity_secret");
          if (local && this.store.getSetting("device_id") === recovered.device_id && local !== recovered.secret_b64) {
            throw new Error(tr("recoveryInvalid"));
          }
          merged = uniqueHistory(recovered, [...this.historyKeys(), ...history]);
          await validateInstall(crypto, recovered, merged);
        } catch (error) {
          if (raw !== null) {
            diag.warn("e2e", "discarding conflicting pending recovery");
            await this.store.writeSettings({ [scope]: null });
          }
          throw error;
        }
        undo = await this.installIdentity(recovered.device_id, recovered.secret_b64, recovered.identity_root_secret, merged);
      }
      this.api.token = data.token;
      if (this.deviceId !== data.device_id || provisional !== this.identity) {
        await this.rebindCurrentSession(this.deviceId, this.requireIdentity().public_b64);
        this.lifetime.signal.throwIfAborted();
      }
      await this.store.setSetting("user", JSON.stringify(data.user));
      this.me = data.user;
      await this.ensureIdentityBound().catch((error) => {
        this.emit({ type: "log", data: { message: `identity bind: ${errorText(error)}` } });
      });
      await this.ensureDeviceKeyPublished(Boolean(recovered));
      const adopted = await this.adoptEscrowForHistory().catch(() => false);
      try {
        await this.syncAll();
      } catch (error) {
        if (recovered) throw error;
        this.emit({ type: "log", data: { message: `sync: ${errorText(error)}` } });
      }
      if (imported || adopted) await this.redecryptHistory();
      this.lifetime.signal.throwIfAborted();
      await this.store.writeSettings({
        session_v1: JSON.stringify({ url, key, userId, token: data.token }),
        pending_login_username: null,
        ...(recovered ? { [scope]: null } : {}),
      });
    } catch (error) {
      this.me = null;
      this.api.token = null;
      try {
        await undo?.();
        if (recovered && isApiFailure(error) && error.code === "conflict") {
          diag.warn("e2e", "discarding conflicting pending recovery");
          await this.store.writeSettings({ [scope]: null });
        }
      } finally {
        this.store.closeHistory();
      }
      throw error;
    }
    this.emit({ type: "auth", data: { user: data.user } });
    await this.refreshBlockedUsers().catch(() => undefined);
    this.startWs();
    await this.uploadIdentityEscrow().catch(() => undefined);
    this.resyncPush();
    return data.user;
  }

  /** Re-register the browser's push subscription (it dies with each session). */
  private resyncPush(): void {
    void import("./push")
      .then((mod) => mod.resyncWebPush())
      .catch(() => undefined);
  }

  async restoreSession(): Promise<UserDto | null> {
    await this.init();
    if (this.me) return this.currentUser();
    const saved = readSession(this.store.getSetting("session_v1"), this.api.base, this.nodeKey);
    if (!saved) return null;
    try {
      const user = await this.api.json<UserDto>("/api/me", {
        headers: { Authorization: `Bearer ${saved.token}` }, redirect: "error",
      });
      if (user.id !== saved.userId) {
        await this.clearSession();
        return null;
      }
      const imported = this.importedDevice;
      await this.openDevice(user.id);
      this.lifetime.signal.throwIfAborted();
      this.api.token = saved.token;
      if (imported) await this.rebindCurrentSession(this.deviceId, this.requireIdentity().public_b64);
      this.me = user;
      await this.store.setSetting("user", JSON.stringify(user));
      await this.ensureIdentityBound().catch((error) => {
        this.emit({ type: "log", data: { message: `identity bind: ${errorText(error)}` } });
      });
      this.emit({ type: "auth", data: { user } });
      // Restore is where a missed key publication gets noticed.
      await this.ensureDeviceKeyPublished();
      await this.refreshBlockedUsers().catch(() => undefined);
      this.startWs();
      // Restoring used to skip sync entirely: everything that arrived while
      // the PWA was closed stayed invisible until the next manual login.
      void (async () => {
        const adopted = await this.adoptEscrowForHistory().catch(() => false);
        if (imported || adopted) await this.redecryptHistory();
      })();
      this.catchUp("restore");
      this.resyncPush();
      return user;
    } catch (error) {
      if (isApiFailure(error) && (error.status === 401 || error.status === 403)) {
        await this.clearSession();
      }
      return null;
    }
  }

  async logout(): Promise<WebEngine> {
    try {
      if (this.api.token) await this.api.post("/api/auth/logout");
    } catch {
      /* the relay may be offline; local logout still wins */
    }
    if (this.me) await this.forgetEscrow().catch(() => undefined);
    return this.retire();
  }

  private async clearSession(): Promise<void> {
    this.currentCall = null;
    this.lockRatchet();
    this.api.token = null;
    this.me = null;
    await this.store.setSetting("session_v1", null);
    await this.store.setSetting("pending_login_username", null);
  }

  // -- websocket ----------------------------------------------------------

  private startWs(): void {
    this.stopWs();
    if (this.lifetime.signal.aborted || !this.api.token || !this.me) return;
    this.ws = new WsClient(this.api.base, this.api.token, {
      onEvent: (event) => void this.handleServerEvent(event),
      onOpen: (reconnect) => {
        this.compatibilityCheckId += 1;
        this.incompatibility = null;
        this.wsOnline = true;
        this.emit({ type: "connection", data: { online: true } });
        // The page may have been hidden before a reconnect (background tab
        // throttled, radio woke up): claim `online` again explicitly.
        this.setPresence("online");
        // The relay does not replay frames sent while we were away.
        if (reconnect) this.catchUp("reconnect");
        else void this.refreshRatchet().catch(()=>{});
      },
      onClose: async () => {
        const checkId = ++this.compatibilityCheckId;
        this.wsOnline = false;
        // The relay releases the call on disconnect, as in the native engine.
        this.currentCall = null;
        this.emit({ type: "connection", data: { online: false } });
        const issue = await probeCompatibility(this.api.base, APP_VERSION, PROTOCOL_VERSION);
        if (checkId !== this.compatibilityCheckId) return;
        if (issue !== this.incompatibility) {
          this.incompatibility = issue;
          this.emit({ type: "connection", data: { online: false } });
        }
        return issue ? 60_000 : undefined;
      },
      onDiag: (event, detail) => diag.info("ws", event, detail ? { detail } : undefined),
    });
    this.ws.connect();
    this.installWakeListeners();
  }

  private stopWs(): void {
    this.compatibilityCheckId += 1;
    this.incompatibility = null;
    this.wsOnline = false;
    this.ws?.close();
    this.ws = null;
  }

  /**
   * Snapshot of the live socket for a UI that mounts after `restore_session`
   * (the `connection` event may already have fired).
   */
  connectionState(): ConnectionState {
    if (!this.ws || !this.api.token || !this.me) return "disconnected";
    if (this.incompatibility) return this.incompatibility;
    return this.wsOnline ? "connected" : "connecting";
  }

  private sendClientEvent(type: string, data?: Record<string, unknown>): void {
    this.ws?.send(data ? { type, data } : { type });
  }

  /**
   * Tell the relay whether this tab is in front of the user. The PWA has no
   * “away”: a hidden tab reports `offline` immediately, and becoming visible
   * again reports `online`. A running desktop app keeps the account reachable
   * on its own, so hiding a phone tab never drags the PC down.
   */
  setPresence(status: PresenceStatus): void {
    this.sendClientEvent("set_presence", { status });
  }

  private async handleServerEvent(raw: RawServerEvent): Promise<void> {
    const type = raw.type;
    const data = asRecord(raw.data);
    try {
      switch (type) {
        case 'ratchet_wake': await this.refreshRatchet(); break;
        case "ready": {
          const user = data.user as UserDto | undefined;
          if (user) {
            this.me = user;
            await this.store.setSetting("user", JSON.stringify(user));
          }
          break;
        }
        case "pong":
          break;
        case "error": {
          const code = String(data.code ?? "");
          const message = String(data.message ?? "");
          this.emit({ type: "log", data: { message: `${code}: ${message}` } });
          // A refused SFU join (a channel, a direct chat, a disabled server)
          // has to reach the call overlay immediately; the log alone would
          // leave it on «Подключение…» until the 15 s join timeout.
          if (code.startsWith("group_call")) {
            this.emit({ type: "group_call_error", data: { code, message } });
          } else if (CALL_ERROR_CODES.has(code)) {
            this.emit({ type: "call_error", data: { code, message } });
          }
          break;
        }
        case "session_revoked": {
          const reason = String(data.reason ?? "");
          this.stopWs();
          await this.clearSession();
          this.emit({ type: "session_revoked", data: { reason } });
          break;
        }
        case "new_message": {
          const message = data.message as MessageDto;
          const chat = data.chat as ChatDto | null;
          if (chat) await this.store.upsertChat(chat);
          const view = await this.ingestMessage(message);
          if (!view) break;
          // A live message from a peer is proof of activity even when the
          // attached chat snapshot is missing.
          if (message.sender_id !== this.me?.id && (message.created_at ?? 0) > 0) {
            await this.store.touchChatPresence(message.sender_id, message.created_at);
          }
          const isActive = this.activeChatId === message.chat_id;
          if (!isActive && message.sender_id !== this.me?.id && !message.thread_root_id) {
            await this.store.bumpUnread(message.chat_id);
          }
          this.emitMessage(view);
          this.emitChats();
          break;
        }
        case "message_edited": {
          const view = await this.ingestMessage(data.message as MessageDto);
          if (!view) break;
          this.emitMessage(view);
          this.emitChats();
          break;
        }
        case "message_deleted": {
          const messageId = String(data.message_id ?? "");
          const chatId = String(data.chat_id ?? "");
          const root = (data.thread_root_id as string | null | undefined) ?? null;
          await this.applyTombstone(messageId, chatId, root);
          await this.store.recomputeChatTail(chatId);
          this.emit({ type: "message_deleted", data: { chat_id: chatId, message_id: messageId } });
          this.emitChats();
          this.emitStorage();
          break;
        }
        case "reaction_updated": {
          const messageId = String(data.message_id ?? "");
          const existing = this.store.message(messageId);
          if (existing) {
            const updated: StoredMessage = {
              ...existing,
              reactions: (data.reactions as ReactionDto[]) ?? [],
            };
            await this.store.upsertMessage(updated);
            this.emitMessage(updated);
          }
          break;
        }
        case "presence_updated": {
          const userId = String(data.user_id ?? "");
          const online = Boolean(data.online);
          const status = data.presence_status as PresenceStatus | null | undefined;
          const lastSeen = Number(data.last_seen_at ?? 0);
          await this.store.setChatPresence(userId, online, lastSeen, status ?? null);
          this.emit({
            type: "presence",
            data: { user_id: userId, online, presence_status: status ?? null, last_seen_at: lastSeen },
          });
          this.emitChats();
          break;
        }
        case "typing": {
          const chatId = String(data.chat_id ?? "");
          const userId = String(data.user_id ?? "");
          const isTyping = Boolean(data.is_typing);
          // Typing arrives from a live peer socket: mark them active so the
          // header does not claim they were last seen long ago.
          if (isTyping && userId !== this.me?.id) {
            await this.store.markPeerOnline(userId);
            this.emitChats();
          }
          this.emit({
            type: "typing",
            data: { chat_id: chatId, user_id: userId, is_typing: isTyping },
          });
          break;
        }
        case "read_receipt_updated": {
          const userId = String(data.user_id ?? "");
          if (userId === this.me?.id) break;
          const chatId = String(data.chat_id ?? "");
          const seq = Number(data.last_read_seq ?? 0);
          const chat = this.store.chat(chatId);
          if (chat) {
            await this.store.saveChat({ ...chat, peer_read_seq: Math.max(chat.peer_read_seq, seq) });
            this.emitChats();
          }
          break;
        }
        case "chat_history_cleared": {
          const chatId = String(data.chat_id ?? "");
          const seq = Number(data.cleared_before_seq ?? 0);
          if (await this.store.applyClearedBoundary(chatId, seq)) {
            this.emit({ type: "chat_history_updated", data: { chat_id: chatId } });
            this.emitChats();
            this.emitStorage();
          }
          break;
        }
        case "chat_created":
        case "chat_updated": {
          await this.store.upsertChat(data.chat as ChatDto);
          this.emitChats();
          break;
        }
        case "chat_pin_updated": {
          const chatId = String(data.chat_id ?? "");
          const chat = this.store.chat(chatId);
          if (chat) {
            await this.store.saveChat({
              ...chat,
              pinned_message_id: (data.pinned_message_id as string | null) ?? null,
            });
            this.emitChats();
          }
          break;
        }
        case "thread_updated": {
          const messageId = String(data.root_message_id ?? "");
          const count = Number(data.comments_count ?? 0);
          const existing = this.store.message(messageId);
          if (existing) {
            const updated = { ...existing, comments_count: count };
            await this.store.upsertMessage(updated);
            this.emitMessage(updated);
          }
          break;
        }
        case "chat_removed": {
          const chatId = String(data.chat_id ?? "");
          await this.store.removeChat(chatId);
          if (this.activeChatId === chatId) this.activeChatId = null;
          this.emit({ type: "chat_removed", data: { chat_id: chatId } });
          this.emitChats();
          break;
        }
        case "contact_migrated": {
          const chatId = String(data.chat_id ?? "");
          const contactId = String(data.contact_id ?? "");
          const oldHandle = String(data.old_handle ?? "");
          const newHandle = String(data.new_handle ?? "");
          const oldNodeId = String(data.old_node_id ?? "");
          const newNodeId = String(data.new_node_id ?? "");
          const oldNodeName = String(data.old_node_name ?? "");
          const newNodeName = String(data.new_node_name ?? "");
          const migrationSeq = Number(data.migration_seq ?? 0);
          const oldUsername = oldHandle.split("@")[0] || oldHandle;
          await this.store.applyContactMigrated(
            chatId,
            newNodeId,
            newNodeName,
            newHandle,
            oldHandle,
            oldUsername,
          );
          this.emitChats();
          this.emit({
            type: "contact_migrated",
            data: {
              chat_id: chatId,
              contact_id: contactId,
              old_handle: oldHandle,
              new_handle: newHandle,
              old_node_id: oldNodeId,
              new_node_id: newNodeId,
              old_node_name: oldNodeName,
              new_node_name: newNodeName,
              migration_seq: migrationSeq,
            },
          });
          break;
        }
        case "group_invite_received":
          this.emit({ type: "group_invite_received", data: { invite: data.invite as GroupInviteDto } });
          break;
        case "group_invite_updated":
          this.emit({
            type: "group_invite_updated",
            data: {
              invite_id: String(data.invite_id ?? ""),
              chat_id: String(data.chat_id ?? ""),
              status: data.status as GroupInviteStatus,
            },
          });
          break;
        case "history_batch": {
          const messages = (data.messages as MessageDto[]) ?? [];
          for (const message of messages) await this.ingestMessage(message);
          this.emitChats();
          break;
        }
        case "media_available": {
          await this.handleMediaAvailable(data);
          break;
        }
        case "pending_media": {
          const items = (data.items as Array<Record<string, unknown>>) ?? [];
          for (const item of items) {
            await this.deliverMedia(item);
          }
          break;
        }
        case "peer_key_changed": {
          const userId = String(data.user_id ?? "");
          const username = String(data.username ?? "");
          const publicKey = String(data.public_key ?? "");
          const fingerprint = await crypto.fingerprint(publicKey).catch(() => "");
          this.emit({ type: "peer_key_changed", data: { user_id: userId, username, fingerprint } });
          this.emitWarning(tr("engine1911", { v0: username }));
          break;
        }
        case "call_incoming": {
          this.currentCall = data.call as CallDto;
          this.emit({ type: "call_incoming", data: { call: this.currentCall } });
          break;
        }
        case "call_updated": {
          this.currentCall = data.call as CallDto;
          this.emit({ type: "call_updated", data: { call: this.currentCall } });
          break;
        }
        case "call_handled_elsewhere":
          this.emit({
            type: "call_handled_elsewhere",
            data: { call_id: String(data.call_id ?? ""), by_user_id: String(data.by_user_id ?? "") },
          });
          break;
        case "call_ended": {
          const callId = String(data.call_id ?? "");
          if (this.currentCall?.call_id === callId) this.currentCall = null;
          this.emit({
            type: "call_ended",
            data: {
              call_id: callId,
              chat_id: String(data.chat_id ?? ""),
              reason: String(data.reason ?? ""),
            },
          });
          break;
        }
        case "call_signal":
          this.emit({
            type: "call_signal",
            data: {
              call_id: String(data.call_id ?? ""),
              from_user_id: String(data.from_user_id ?? ""),
              signal: data.signal as CallSignal,
            },
          });
          break;
        case "call_media_state":
          this.emit({
            type: "call_media_state",
            data: {
              call_id: String(data.call_id ?? ""),
              user_id: String(data.user_id ?? ""),
              muted: Boolean(data.muted),
              camera_on: Boolean(data.camera_on),
              screen_sharing: Boolean(data.screen_sharing),
            },
          });
          break;
        case "group_call_participants":
          this.emit({
            type: "group_call_participants",
            data: {
              chat_id: String(data.chat_id ?? ""),
              participants: (data.participants as GroupCallParticipant[]) ?? [],
            },
          });
          break;
        case "group_call_config":
          this.emit({
            type: "group_call_config",
            data: {
              chat_id: String(data.chat_id ?? ""),
              ice_servers: (data.ice_servers as IceServerConfig[]) ?? [],
              owner_node_id: (data.owner_node_id as string | null) ?? null,
              owner_node_name: (data.owner_node_name as string | null) ?? null,
            },
          });
          break;
        case "group_call_sdp":
          this.emit({
            type: "group_call_sdp",
            data: {
              chat_id: String(data.chat_id ?? ""),
              sdp: String(data.sdp ?? ""),
              kind: String(data.kind ?? "offer"),
            },
          });
          break;
        case "group_call_ice":
          this.emit({
            type: "group_call_ice",
            data: {
              chat_id: String(data.chat_id ?? ""),
              candidate: String(data.candidate ?? ""),
            },
          });
          break;
        case "group_call_ended":
          this.emit({
            type: "group_call_ended",
            data: { chat_id: String(data.chat_id ?? "") },
          });
          break;
        case "device_keys_updated": {
          // Recipients are fetched per send, so no key cache to drop; a new
          // device of ours may also mean a fresh escrow to read history with.
          diag.info("e2e", "device keys updated", { chat_id: String(data.chat_id ?? "") });
          const now = Date.now();
          if (now - this.lastEscrowCheckAt > 60_000) {
            this.lastEscrowCheckAt = now;
            if (await this.adoptEscrowForHistory().catch(() => false)) await this.redecryptHistory();
          }
          break;
        }
        case "auto_history_sync_ready": {
          const bundleId = String(data.bundle_id ?? "");
          const target = String(data.target_device_id ?? "");
          if (bundleId && target === this.deviceId) await this.pullAutoHistory(bundleId);
          break;
        }
        default:
          break;
      }
    } catch (error) {
      this.emit({ type: "log", data: { message: `ws ${type}: ${errorText(error)}` } });
    }
  }

  // -- history sync -------------------------------------------------------

  /** Returns the number of messages fetched from the relay. */
  async syncAll(): Promise<number> {
    this.requireMe();
    await this.refreshRatchet();
    const chats = await this.api.get<ChatDto[]>("/api/chats");
    for (const chat of chats) {
      const before = this.store.chat(chat.id)?.cleared_before_seq ?? 0;
      await this.store.upsertChat(chat);
      // Another device cleared this chat while we were away: the open feed and
      // the preview must drop the wiped rows even when nothing newer arrived.
      if ((this.store.chat(chat.id)?.cleared_before_seq ?? 0) > before) {
        this.emit({ type: "chat_history_updated", data: { chat_id: chat.id } });
        this.emitStorage();
      }
    }
    this.emitChats();
    let total = 0;
    for (const chat of chats) {
      try {
        const fetched = await this.syncChat(chat.id);
        total += fetched;
        if (fetched > 0) this.emit({ type: "chat_history_updated", data: { chat_id: chat.id } });
      } catch (error) {
        /* one broken chat must not block the rest */
        diag.warn("sync", "chat sync failed", { chat_id: chat.id, error: errorText(error) });
      }
    }
    this.emitChats();
    this.autoSynced.add("*");
    return total;
  }

  /**
   * Resume after the last complete page, independently of live WS events.
   */
  private async syncChat(chatId: string, after: number = this.store.historyCursor(chatId)): Promise<number> {
    try {
      await this.syncDeletions(chatId);
    } catch (error) {
      /* an older relay has no /deletions route: the live frames still work */
      diag.warn("sync", "deletion sync failed", { chat_id: chatId, error: errorText(error) });
    }
    let cursor = after;
    let total = 0;
    for (let page = 0; page < SYNC_MAX_PAGES; page += 1) {
      const messages = await this.api.get<MessageDto[]>(
        `/api/messages?chat_id=${encodeURIComponent(chatId)}&after_seq=${cursor}&limit=${SYNC_PAGE}`,
      );
      for (const message of messages) {
        await this.ingestMessage(message, { isHistory: true });
        cursor = Math.max(cursor, message.seq);
      }
      if (messages.length) await this.store.advanceHistoryCursor(chatId, cursor);
      total += messages.length;
      if (messages.length < SYNC_PAGE) break;
    }
    return total;
  }

  /**
   * Apply delete-for-everyone tombstones newer than the per-chat cursor. Live
   * `message_deleted` frames are fire-and-forget, and `/api/messages` never
   * returns a removed row, so a frozen PWA or an offline phone needs this
   * independent cursor to learn about deletions of history it already had.
   */
  private async syncDeletions(chatId: string): Promise<number> {
    let cursor = this.store.deletedCursor(chatId);
    let applied = 0;
    for (let page = 0; page < SYNC_MAX_PAGES; page += 1) {
      const tombstones = await this.api.get<
        Array<{
          message_id: string;
          chat_id: string;
          deleted_at: number;
          thread_root_id?: string | null;
        }>
      >(
        `/api/chats/${encodeURIComponent(chatId)}/deletions?after=${cursor}&limit=${SYNC_PAGE}`,
      );
      for (const tombstone of tombstones) {
        cursor = Math.max(cursor, tombstone.deleted_at ?? 0);
        if (await this.applyTombstone(tombstone.message_id, chatId, tombstone.thread_root_id ?? null)) {
          applied += 1;
        }
      }
      if (tombstones.length) await this.store.recomputeChatTail(chatId);
      await this.store.setDeletedCursor(chatId, cursor);
      if (tombstones.length < SYNC_PAGE) break;
    }
    if (applied > 0) {
      this.emitChats();
      this.emitStorage();
      this.emit({ type: "chat_history_updated", data: { chat_id: chatId } });
    }
    return applied;
  }

  /** Remove one local row for a tombstone; returns `true` when it existed. */
  private async applyTombstone(
    messageId: string,
    chatId: string,
    threadRootId: string | null,
  ): Promise<boolean> {
    const existing = this.store.message(messageId);
    await this.store.deleteMessage(messageId);
    if (!existing) return false;
    const isComment = Boolean(threadRootId ?? existing.thread_root_id);
    // Only an unread incoming feed message lowers the badge; comments never
    // raised it, and a repeated frame must not count twice.
    if (!isComment && existing.sender_id !== this.me?.id) {
      await this.store.decrementUnread(chatId);
    }
    return true;
  }

  /**
   * Fetch whatever the relay stored while the socket was down or the PWA was
   * frozen. Coalesces bursts (wake + reconnect fire together on iOS).
   */
  private catchUp(reason: string): void {
    if (!this.me || !this.api.token) return;
    if (this.catchUpRunning) {
      this.catchUpAgain = true;
      return;
    }
    this.catchUpRunning = true;
    void (async () => {
      try {
        do {
          this.catchUpAgain = false;
          const fetched = await this.syncAll();
          if (fetched > 0) diag.info("sync", "catch-up", { reason, fetched });
        } while (this.catchUpAgain && this.me);
      } catch (error) {
        diag.warn("sync", "catch-up failed", { reason, error: errorText(error) });
      } finally {
        this.catchUpRunning = false;
      }
    })();
  }

  /** Foreground/network listeners, installed once per page lifetime. */
  private installWakeListeners(): void {
    if (this.wakeInstalled || typeof window === "undefined") return;
    this.wakeInstalled = true;
    const wake = (reason: string) => {
      if (!this.me || !this.ws) return;
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      const now = Date.now();
      if (now - this.lastWakeAt < 1500) return;
      this.lastWakeAt = now;
      diag.info("ws", "wake", { reason, online: navigator.onLine });
      this.ws.wake();
      this.catchUp(reason);
    };
    const options = { signal: this.lifetime.signal };
    document.addEventListener("visibilitychange", () => {
      // Background tabs are throttled and may be frozen by the OS, so the relay
      // must not keep announcing them as active. The reverse is immediate too.
      this.setPresence(document.visibilityState === "hidden" ? "offline" : "online");
      wake("visible");
    }, options);
    window.addEventListener("pageshow", () => {
      this.setPresence("online");
      wake("pageshow");
    }, options);
    window.addEventListener("pagehide", () => this.setPresence("offline"), options);
    window.addEventListener("focus", () => wake("focus"), options);
    window.addEventListener("online", () => wake("online"), options);
    window.addEventListener("offline", () => diag.info("net", "offline"), options);
  }

  private async pullAutoHistory(bundleId: string): Promise<void> {
    try {
      const bundle = await this.api.get<{ id: string; bundle: string } | null>(
        `/api/sync/history-bundle/${encodeURIComponent(bundleId)}`,
      );
      if (!bundle) return;
      const identity = this.requireIdentity();
      const json = await crypto.openSealedHistory(identity.secret_b64, bundle.bundle);
      const payload = JSON.parse(json) as {
        chats?: ChatView[];
        messages?: StoredMessage[];
      };
      for (const chat of payload.chats ?? []) await this.store.saveChat(chat);
      let merged = 0;
      for (const message of payload.messages ?? []) {
        const existing = this.store.message(message.id);
        if (existing?.body && !message.body) continue;
        await this.store.upsertMessage(message);
        merged += 1;
      }
      await this.api.delete(`/api/sync/history-bundle/${encodeURIComponent(bundle.id)}`).catch(() => undefined);
      if (merged > 0) this.emit({ type: "log", data: { message: tr("engine1912", { v0: merged }) } });
      this.emitChats();
    } catch (error) {
      this.emit({ type: "log", data: { message: `history sync: ${errorText(error)}` } });
    }
  }

  private async uploadIdentityEscrow(): Promise<void> {
    const token = this.api.token;
    if (!token || !this.me) return;
    const status = await this.api.get<SecurityStatus>("/api/security/status").catch(() => null);
    this.lifetime.signal.throwIfAborted();
    if (token !== this.api.token) return;
    if (!status || status.backup_mode === "strict") return;
    const identity = this.requireIdentity();
    await this.api
      .put("/api/account/identity-backup", {
        device_id: this.deviceId,
        identity_secret: identity.secret_b64,
      })
      .catch(() => undefined);
  }

  // -- message ingest -----------------------------------------------------

  private async ingestMessage(
    dto: MessageDto,
    options: { isHistory?: boolean } = {},
  ): Promise<StoredMessage | null> {
    let body: string | null = dto.body ?? null;
    let payload: MessagePayload | null = null;
    let decryptError: string | null = null;
    let requiresUpdate = false;

    const envelope = dto.e2e;
    if (envelope) {
      const version = Number(envelope.e2e_version ?? 0);
      if (version <= PROTOCOL_VERSION) {
        try {
          payload = await this.decryptPayload(dto.chat_id, envelope);
          body = typeof payload.body === "string" ? payload.body : "";
        } catch (error) {
          decryptError = errorText(error);
          if (!isNoKeyError(error)) {
            this.emitIntegrity(dto.id, decryptError);
            diag.warn("e2e", "decrypt failed", { message_id: dto.id, chat_id: dto.chat_id, error: decryptError });
          }
        }
      } else {
        requiresUpdate = true;
      }
    }
    if (payload?.min_protocol_version && payload.min_protocol_version > PROTOCOL_VERSION) {
      requiresUpdate = true;
    }
    if (!["text", "media", "system", "call"].includes(dto.kind)) requiresUpdate = true;

    const hasBlob = dto.media ? await this.store.hasMedia(dto.id) : false;
    const isFile = dto.media?.kind === "file";
    let mediaState: MediaState = "none";
    if (dto.media) {
      if (hasBlob) mediaState = "local";
      else if (decryptError) mediaState = "pending";
      else mediaState = "pending";
    }

    const savedName = isFile ? (payload?.media_file_name ?? null) : null;
    const view = this.makeView(dto, {
      body,
      payload,
      decryptError,
      requiresUpdate,
      mediaState,
      status: "sent",
      mediaSize: isFile && hasBlob ? (await this.store.getMedia(dto.id))?.size : undefined,
      fileDownloaded: isFile && hasBlob,
      fileSavedName: isFile && hasBlob ? savedName : null,
    });
    if (!(await this.store.upsertMessage(view))) return null;

    // Stage 2D: the tiny encrypted thumbnail is cheap enough to fetch eagerly,
    // so the card can render before (or instead of) the original.
    if (payload?.preview_media_id && !decryptError) {
      await this.ensurePreviewCached(dto.id, payload).catch(() => undefined);
    }

    if (dto.media && !decryptError) {
      if (isFile) {
        // Attachments are never fetched behind the user's back in a browser:
        // the card offers «Скачать» and the bytes are only pulled on that tap.
        if (!hasBlob) {
          return this.store.finishDownload(view, { media_state: "deferred" });
        }
      } else if (!hasBlob) {
        const threshold = this.autoThreshold();
        if (threshold === 0 || dto.media.size_bytes > threshold) {
          if (!await this.store.finishDownload(view, { media_state: "deferred" })) return null;
          if (!options.isHistory) {
            this.emit({
              type: "media_deferred",
              data: { message_id: dto.id, size_bytes: dto.media.size_bytes },
            });
          }
          return { ...view, media_state: "deferred" };
        }
        const stored = await this.downloadMedia(dto, payload, view);
        if (stored) return stored;
      }
    }
    return this.store.message(view.id);
  }

  /**
   * Only a missing device key permits trying recovery history and escrow.
   * An integrity failure must stop the search.
   */
  private async decryptPayload(chatId: string, envelope: E2eEnvelope): Promise<MessagePayload> {
    const me = this.requireMe();
    const identity = this.requireIdentity();
    try {
      return (await crypto.decryptMessage(identity.secret_b64, chatId, me.id, this.deviceId, envelope)) as MessagePayload;
    } catch (error) {
      if (!isNoKeyError(error)) throw error;
      const escrowSecret = this.store.getSetting("escrow_identity_secret");
      const escrowDevice = this.store.getSetting("escrow_device_id");
      // Prefer local history over escrow. Only a valid key claims a device ID.
      const devices = this.historyKeys(true);
      if (escrowSecret && escrowDevice) devices.push({ device_id: escrowDevice, secret_b64: escrowSecret });
      const seen = new Set([this.deviceId]);
      for (const device of devices) {
        if (!validHistoryDevice(device) || seen.has(device.device_id)) continue;
        try { await crypto.derivePublic(device.secret_b64); } catch { continue; }
        seen.add(device.device_id);
        try {
          return await crypto.decryptMessage(device.secret_b64, chatId, me.id, device.device_id, envelope) as MessagePayload;
        } catch (failure) {
          if (!isNoKeyError(failure)) throw failure;
        }
      }
      throw error;
    }
  }

  /**
   * Normal privacy mode: keep the account escrow identity as a read-only
   * fallback so a fresh login (new phone, cleared Safari data) can read the
   * history that existed before it. Returns true when a new escrow was stored.
   */
  private async adoptEscrowForHistory(): Promise<boolean> {
    const token = this.api.token;
    if (!token || !this.me) return false;
    const backup = await this.api
      .get<{ device_id: string; identity_secret: string } | null>("/api/account/identity-backup")
      .catch(() => undefined);
    if (backup === undefined || this.lifetime.signal.aborted || this.api.token !== token) return false;
    if (!backup) {
      await this.forgetEscrow();
      return false;
    }
    if (backup.device_id === this.deviceId ||
        !validHistoryDevice({ device_id: backup.device_id, secret_b64: backup.identity_secret })) return false;
    if (
      this.store.getSetting("escrow_device_id") === backup.device_id &&
      this.store.getSetting("escrow_identity_secret") === backup.identity_secret
    ) {
      return false;
    }
    try {
      await crypto.derivePublic(backup.identity_secret);
    } catch {
      diag.warn("e2e", "escrow identity rejected (bad key)");
      return false;
    }
    if (this.lifetime.signal.aborted || this.api.token !== token || backup.device_id === this.deviceId) return false;
    await this.store.writeSettings({ escrow_identity_secret: backup.identity_secret, escrow_device_id: backup.device_id });
    diag.info("e2e", "escrow identity adopted for old history", { escrow_device: backup.device_id });
    return true;
  }

  private async forgetEscrow(): Promise<void> {
    await this.store.writeSettings({ escrow_identity_secret: null, escrow_device_id: null });
  }

  /** Re-read chats that still have undecryptable rows from the first message. */
  private async redecryptHistory(): Promise<void> {
    const chats = new Set<string>();
    for (const chat of this.store.listChats()) {
      if (this.store.messagesFor(chat.id).some((m) => m.decrypt_error && !m.body && !m.deleted)) {
        chats.add(chat.id);
      }
    }
    for (const chatId of chats) {
      try {
        await this.syncChat(chatId, 0);
        this.emit({ type: "chat_history_updated", data: { chat_id: chatId } });
      } catch (error) {
        diag.warn("e2e", "redecrypt failed", { chat_id: chatId, error: errorText(error) });
      }
    }
    if (chats.size > 0) this.emitChats();
  }

  private makeView(
    dto: MessageDto,
    options: {
      body: string | null;
      payload?: MessagePayload | null;
      decryptError?: string | null;
      requiresUpdate?: boolean;
      mediaState: MediaState;
      status?: string;
      mediaSize?: number | null;
      mediaName?: string | null;
      fileDownloaded?: boolean;
      fileSavedName?: string | null;
    },
  ): StoredMessage {
    const me = this.me;
    const media = dto.media;
    const payload = options.payload ?? null;
    // Legacy envelopes have no plaintext length. Container overhead varies.
    const size = payload?.media_plaintext_size;
    let fileSize = media?.kind === "file" && size != null && Number.isSafeInteger(size)
      && size >= 0 && size <= media.size_bytes ? size : null;
    // A single XChaCha20-Poly1305 blob carries one 16-byte tag. Never
    // subtract it from a chunked container or from a local/plain file.
    if (size == null && dto.e2e && media?.kind === "file" && payload?.media_key_b64
      && payload.media_nonce_b64 && Number.isSafeInteger(media.size_bytes)
      && media.size_bytes >= 16 && media.size_bytes <= CHUNKED_THRESHOLD + 16) {
      fileSize = media.size_bytes - 16;
    }
    return {
      id: dto.id,
      chat_id: dto.chat_id,
      sender_id: dto.sender_id,
      is_mine: me?.id === dto.sender_id,
      kind: (["text", "media", "system", "call"].includes(dto.kind) ? dto.kind : "system") as MessageView["kind"],
      media_kind: media?.kind ?? null,
      album_id: visualKind(media?.kind ?? null) ? validAlbumId(payload?.album_id) : null,
      media_width: media?.width || payload?.preview_width || null,
      media_height: media?.height || payload?.preview_height || null,
      body: options.body,
      media_id: media?.media_id ?? null,
      created_at: dto.created_at,
      seq: dto.seq,
      status: options.status ?? "sent",
      media_state: options.mediaState,
      media_mime: payload?.media_mime ?? media?.mime ?? null,
      media_size: options.mediaSize ?? fileSize ?? media?.size_bytes ?? null,
      media_duration_ms: payload?.media_duration_ms ?? media?.duration_ms ?? null,
      encrypted: Boolean(dto.e2e),
      decrypt_error: options.decryptError ?? null,
      reply_to_message_id: dto.reply_to_message_id ?? null,
      edited_at: dto.edited_at ?? null,
      deleted: Boolean(dto.deleted),
      reactions: dto.reactions ?? [],
      media_name: options.mediaName ?? payload?.media_file_name ?? null,
      media_protected: false,
      forwarded_from: payload?.forwarded_from ?? null,
      requires_update: Boolean(options.requiresUpdate),
      thread_root_id: dto.thread_root_id ?? null,
      comments_count: dto.comments_count ?? 0,
      views_count: dto.views_count ?? 0,
      file_downloaded: options.fileDownloaded ?? false,
      file_saved_name: options.fileSavedName ?? null,
      e2e_json: dto.e2e ? JSON.stringify(dto.e2e) : null,
    };
  }

  private async downloadMedia(
    dto: MessageDto,
    payload: MessagePayload | null,
    base: StoredMessage,
    progress?: MediaProgress,
  ): Promise<StoredMessage | null> {
    if (!dto.media || dto.media.media_id !== base.media_id || base.deleted) return null;
    if (!payload && (dto.e2e || base.encrypted || base.e2e_json)) return null;
    const media = dto.media;
    if (await this.store.hasMedia(dto.id)) {
      return this.store.message(dto.id);
    }
    if (this.store.downloadAborts.has(dto.id) || !this.store.message(dto.id)) return null;
    const controller = new AbortController();
    this.store.downloadAborts.set(dto.id, controller);
    try {
      return await this.receiveMedia(base, media, payload, controller.signal, progress);
    } finally {
      this.store.downloadAborts.delete(dto.id);
    }
  }

  private async receiveMedia(
    base: StoredMessage, media: NonNullable<MessageDto["media"]>,
    payload: MessagePayload | null, signal: AbortSignal,
    progress?: MediaProgress,
  ): Promise<StoredMessage | null> {
    const fetched = await this.fetchMediaWithResume(media.media_id, signal, progress);
    if (signal.aborted) return null;
    if (fetched.kind === "expired") {
      const expired = await this.store.finishDownload(base, { media_state: "expired" }, undefined, signal);
      if (!expired) return null;
      this.emitWarning(tr("engine1913"));
      return expired;
    }
    if (fetched.kind !== "ok") {
      return null;
    }
    const raw = fetched.bytes;
    let bytes: Uint8Array = raw;
    let size = raw.length;
    if (payload) {
      if (!payload.media_key_b64 || !payload.media_nonce_b64) return null;
      bytes = await crypto.decryptMedia(raw, payload.media_key_b64, payload.media_nonce_b64);
      const actual = await crypto.sha256(bytes);
      if (payload.media_plaintext_sha256 && payload.media_plaintext_sha256 !== actual) {
        this.emitIntegrity(base.id, tr("engine1914"));
        return null;
      }
      size = bytes.length;
    }
    // The relay stores opaque octet-stream; trust metadata but let the magic
    // bytes correct a generic/wrong type before the Blob is cached.
    const mime = resolveMediaMime({
      declared: payload?.media_mime ?? media.mime,
      filename: payload?.media_file_name ?? null,
      kind: media.kind,
      bytes,
    });
    const blob = new Blob([bytesPart(bytes)], { type: mime });
    const updated = await this.store.finishDownload(base, {
      media_state: "local",
      media_mime: mime,
      media_size: size,
      media_duration_ms: payload?.media_duration_ms ?? base.media_duration_ms,
      media_name: payload?.media_file_name ?? base.media_name,
      decrypt_error: null,
    }, { message_id: base.id, media_id: media.media_id, mime, size, blob }, signal);
    if (!updated) return null;
    const ack = this.api.post(`/api/media/${encodeURIComponent(media.media_id)}/delivered`).catch(() => undefined);
    if (!progress) await ack; // playback can start as soon as IndexedDB commits
    if (signal.aborted) return null;
    this.emit({ type: "media_stored", data: { message_id: base.id } });
    this.emitStorage();
    return updated;
  }

  /**
   * Fetch a relay blob, resuming with `Range` after a dropped connection.
   * The received prefix stays in memory for the duration of this call.
   */
  private async fetchMediaWithResume(
    mediaId: string,
    signal?: AbortSignal,
    progress?: MediaProgress,
  ): Promise<{ kind: "ok"; bytes: Uint8Array } | { kind: "expired" } | { kind: "failed" }> {
    const path = `/api/media/${encodeURIComponent(mediaId)}`;
    let parts: Uint8Array[] = [];
    let received = 0;
    for (let attempt = 0; attempt < 3; attempt += 1) {
      if (signal?.aborted) return { kind: "failed" };
      const idle = new AbortController();
      const abort = () => idle.abort();
      signal?.addEventListener("abort", abort, { once: true });
      let timer = setTimeout(abort, 60_000);
      const resetTimeout = () => {
        clearTimeout(timer);
        timer = setTimeout(abort, 60_000);
      };
      let response: Response | undefined;
      let total = 0;
      try {
        response = await this.api.stream(path, idle.signal, received ? { Range: `bytes=${received}-` } : undefined);
        if (response.status === 404 || response.status === 410) return { kind: "expired" };
        const range = response.status === 206
          ? /^bytes (\d+)-\d+\/(\d+|\*)$/i.exec(response.headers.get("Content-Range") ?? "") : null;
        if (response.status === 416 || (response.status === 206 && (!range || Number(range[1]) !== received))) {
          abort();
          parts = [];
          received = 0;
          continue;
        }
        if (received > 0 && response.status !== 206) {
          parts = [];
          received = 0;
        }
        if (!response.ok) return { kind: "failed" };
        // Fetch exposes decoded bytes, so an encoded body's wire length is unusable.
        const length = response.headers.has("Content-Encoding") ? 0 : Number(response.headers.get("Content-Length"));
        const rangeSize = Number(range?.[2]);
        total = Number.isSafeInteger(rangeSize) && rangeSize > 0 ? rangeSize
          : Number.isSafeInteger(length) && length > 0 ? received + length : 0;
        let last = -Infinity;
        resetTimeout();
        const append = (value: Uint8Array) => {
          resetTimeout();
          parts.push(value);
          received += value.length;
          const now = Date.now();
          if (now - last >= 100 || received === total) {
            progress?.("downloading", received, total);
            last = now;
          }
        };
        const reader = response.body?.getReader();
        if (reader) {
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (value?.length) append(value);
          }
        } else {
          append(new Uint8Array(await response.arrayBuffer()));
        }
      } catch {
        if (signal?.aborted || (!response && !received)) return { kind: "failed" };
        continue;
      } finally {
        clearTimeout(timer);
        signal?.removeEventListener("abort", abort);
      }
      if (total && received < total) continue;
      if (progress) {
        progress("decrypting", received, received);
        // Give React a paint before synchronous assembly and WASM decryption.
        await new Promise(resolve => setTimeout(resolve, 32));
      }
      const bytes = new Uint8Array(received);
      let offset = 0;
      for (const part of parts) {
        bytes.set(part, offset);
        offset += part.length;
      }
      return { kind: "ok", bytes };
    }
    return { kind: "failed" };
  }

  private async handleMediaAvailable(data: Record<string, unknown>): Promise<void> {
    const messageId = String(data.message_id ?? "");
    const chatId = String(data.chat_id ?? "");
    let view = this.store.message(messageId);
    if (!view) {
      const messages = await this.api
        .get<MessageDto[]>(`/api/messages?chat_id=${encodeURIComponent(chatId)}&after_seq=0`)
        .catch(() => []);
      for (const message of messages) {
        const ingested = await this.ingestMessage(message, { isHistory: true });
        if (message.id === messageId) {
          view = ingested;
        }
      }
    }
    if (!view || view.media_state === "local") return;
    await this.receiveAvailable(view, data.e2e as E2eEnvelope | undefined);
  }

  private async deliverMedia(item: Record<string, unknown>): Promise<void> {
    const view = this.store.message(String(item.message_id ?? ""));
    const media = item.media as Record<string, unknown> | undefined;
    if (!view || !media || view.media_id !== media.media_id || view.chat_id !== item.chat_id) return;
    await this.receiveAvailable(view, item.e2e as E2eEnvelope | undefined);
  }

  private async receiveAvailable(view: StoredMessage, envelope?: E2eEnvelope): Promise<void> {
    if (view.deleted || view.media_state === "expired" || view.media_state === "local") return;
    if (envelope != null && view.e2e_json == null) {
      const saved = await this.store.finishDownload(view, {
        encrypted: true, e2e_json: JSON.stringify(envelope),
      });
      if (!saved) return;
      view = saved;
    }
    let payload: MessagePayload | null;
    try {
      payload = await this.openMediaPayload(view);
    } catch {
      // Keep this item pending and continue with the rest of the batch.
      return;
    }
    if (view.media_kind === "file") {
      await this.store.finishDownload(view, { media_state: "deferred" });
      return;
    }
    const dto = this.dtoFromView(view, envelope ?? null);
    const stored = await this.downloadMedia(dto, payload, view);
    if (stored) this.emitMessage(stored);
  }

  private async openMediaPayload(view: StoredMessage): Promise<MessagePayload | null> {
    try {
      const current = view.e2e_json != null ? JSON.parse(view.e2e_json) : null;
      if (current == null) {
        if (view.encrypted || view.e2e_json != null) throw new Error(tr("engine1915"));
        return null;
      }
      const payload = await this.decryptPayload(view.chat_id, current);
      if (!payload?.media_key_b64 || !payload.media_nonce_b64) {
        throw new Error(tr("engine1916"));
      }
      return payload;
    } catch (error) {
      if (!isNoKeyError(error)) this.emitIntegrity(view.id, errorText(error));
      throw error;
    }
  }

  // -- settings -----------------------------------------------------------

  autoThreshold(): number {
    const raw = this.store.getSetting("auto_download_max_bytes");
    if (raw === null) return DEFAULT_AUTO_DOWNLOAD;
    const value = Number(raw);
    return Number.isFinite(value) && value >= 0 ? value : DEFAULT_AUTO_DOWNLOAD;
  }

  cacheLimit(): number {
    const raw = this.store.getSetting("cache_limit_bytes");
    const value = raw === null ? DEFAULT_CACHE_LIMIT : Number(raw);
    return Number.isFinite(value) && value > 0 ? value : DEFAULT_CACHE_LIMIT;
  }

  // -- public helpers used by the command dispatcher ---------------------

  deviceLabel(): string {
    return this.deviceName;
  }

  device(): string {
    return this.deviceId;
  }

  identityPublic(): string {
    return this.requireIdentity().public_b64;
  }

  setActiveChat(chatId: string | null): void {
    this.activeChatId = chatId;
  }

  getActiveChatId(): string | null {
    return this.activeChatId;
  }

  currentCallState(): CallDto | null {
    return this.currentCall;
  }

  // -- cache / storage ----------------------------------------------------

  storageStats(): StorageStats {
    return this.store.storageStats(this.cacheLimit());
  }

  setCacheLimit(bytes: number): StorageStats {
    const limit = CACHE_LIMIT_STEPS.reduce((best, step) =>
      Math.abs(step - bytes) < Math.abs(best - bytes) ? step : best,
    CACHE_LIMIT_STEPS[0]);
    void this.store.setSetting("cache_limit_bytes", String(limit));
    this.emitStorage();
    return this.storageStats();
  }

  async clearCache(): Promise<StorageStats> {
    return this.clearCacheFiltered(null, [], false);
  }

  async clearCacheFiltered(
    chatId: string | null,
    types: string[],
    includeProtected: boolean,
  ): Promise<StorageStats> {
    const matching = [...this.store.messages.values()].filter((message) => {
      if (!message.media_id) return false;
      if (chatId && message.chat_id !== chatId) return false;
      if (types.length > 0 && !types.includes(message.media_kind ?? "file")) return false;
      if (message.media_protected && !includeProtected) return false;
      return true;
    });
    for (const message of matching) {
      await this.store.deleteMedia(message.id);
      const updated: StoredMessage = {
        ...message,
        media_state: "evicted",
        media_protected: includeProtected ? false : message.media_protected,
        // The plaintext copy is gone with the blob, so the card must go back to
        // «Скачать» instead of offering «Открыть» on a missing file.
        file_downloaded: message.media_kind === "file" ? false : message.file_downloaded,
        file_saved_name: message.media_kind === "file" ? null : message.file_saved_name,
      };
      await this.store.upsertMessage(updated);
    }
    this.emitStorage();
    this.emitChats();
    return this.storageStats();
  }

  async setMediaProtected(messageId: string, protectedFlag: boolean): Promise<StorageStats> {
    const message = this.store.message(messageId);
    if (!message) throw new Error(tr("engine1917"));
    await this.store.upsertMessage({ ...message, media_protected: protectedFlag });
    return this.storageStats();
  }

  autoDownloadBytes(): number {
    return this.autoThreshold();
  }

  setAutoDownloadBytes(bytes: number): number {
    const value = AUTO_DOWNLOAD_STEPS.reduce((best, step) =>
      Math.abs(step - bytes) < Math.abs(best - bytes) ? step : best,
    AUTO_DOWNLOAD_STEPS[0]);
    void this.store.setSetting("auto_download_max_bytes", String(value));
    return value;
  }

  async mediaPayload(messageId: string): Promise<MediaPayload> {
    const record = await this.store.getMedia(messageId);
    if (record) {
      const bytes = new Uint8Array(await record.blob.arrayBuffer());
      return {
        status: "local",
        mime: record.mime,
        size_bytes: record.size,
        data_b64: crypto.bytesToB64(bytes),
      };
    }
    const view = this.store.message(messageId);
    if (!view) return { status: "missing", mime: "", size_bytes: 0, data_b64: null };
    const status =
      view.media_state === "evicted" ||
      view.media_state === "deferred" ||
      view.media_state === "expired"
        ? view.media_state
        : "missing";
    return {
      status,
      mime: view.media_mime ?? "",
      size_bytes: view.media_size ?? 0,
      data_b64: null,
    };
  }

  /** Stage 2D: the decrypted thumbnail cached on this device, if any. */
  async mediaPreviewPayload(messageId: string): Promise<MediaPayload> {
    const record = await this.store.getPreview(messageId);
    if (!record) {
      return { status: "missing", mime: "", size_bytes: 0, data_b64: null };
    }
    const bytes = new Uint8Array(await record.blob.arrayBuffer());
    return {
      status: "local",
      mime: record.mime,
      size_bytes: record.size,
      data_b64: crypto.bytesToB64(bytes),
    };
  }

  /** Repair a preview lost with the browser storage (iOS PWA wipe). */
  async downloadMediaPreview(messageId: string): Promise<MediaPayload> {
    const local = await this.mediaPreviewPayload(messageId);
    if (local.status === "local") return local;
    const view = this.store.message(messageId);
    if (!view?.e2e_json) return local;
    try {
      const envelope = JSON.parse(view.e2e_json) as E2eEnvelope;
      const payload = await this.decryptPayload(view.chat_id, envelope);
      await this.ensurePreviewCached(messageId, payload);
    } catch (error) {
      diag.warn("media", "preview repair failed", {
        message_id: messageId,
        error: error instanceof Error ? error.message : String(error),
      });
    }
    return this.mediaPreviewPayload(messageId);
  }

  // -- members / recipients ------------------------------------------------

  async chatE2eInfo(chatId: string): Promise<ChatE2eInfo> {
    const me = this.requireMe();
    const keys = await this.api.get<ChatMemberKeyDto[]>(
      `/api/chats/${encodeURIComponent(chatId)}/members`,
    );
    const members: E2eMemberInfo[] = [];
    for (const key of keys) {
      const devices: E2eDeviceInfo[] = [];
      for (const device of key.devices) {
        devices.push({
          device_id: device.device_id,
          device_name: device.device_name.trim() || device.device_id,
          fingerprint: device.public_key ? await crypto.fingerprint(device.public_key).catch(() => null) : null,
          is_me: key.user_id === me.id && device.device_id === this.deviceId,
        });
      }
      members.push({
        perk_tier: key.perk_tier,
        perk_expires_at: key.perk_expires_at,
        user_id: key.user_id,
        username: key.username,
        fingerprint: key.public_key ? await crypto.fingerprint(key.public_key).catch(() => null) : null,
        is_me: key.user_id === me.id,
        role: key.role,
        devices,
        avatar_id: key.avatar_id,
        avatar_hash: key.avatar_hash,
      });
    }
    const encrypted = members.every((member) =>
      member.devices.length === 0
        ? member.fingerprint !== null
        : member.devices.every((device) => device.fingerprint !== null),
    );
    return { encrypted, members };
  }

  private async recipientsFor(chatId: string): Promise<crypto.Recipient[]> {
    if (this.floor(chatId) || await this.store.hasRatchetFloor(chatId)) {
      throw Error(tr("engine1918"));
    }
    const me = this.requireMe();
    const identity = this.requireIdentity();
    const keys = await this.api.get<ChatMemberKeyDto[]>(
      `/api/chats/${encodeURIComponent(chatId)}/members`,
    );
    const isSaved = this.store.chat(chatId)?.kind === "saved";
    const recipients: crypto.Recipient[] = [];
    let peerWithKey = false;
    let missingPeerKey = false;
    for (const key of keys) {
      const isMe = key.user_id === me.id;
      const before = recipients.length;
      if (key.devices.length === 0) {
        const publicKey = key.public_key?.trim();
        if (!publicKey) {
          if (!isMe) missingPeerKey = true;
          continue;
        }
        recipients.push({
          user_id: key.user_id,
          device_id: `legacy:${key.user_id}`,
          public_key: publicKey,
        });
        if (!isMe) peerWithKey = true;
        continue;
      }
      for (const device of key.devices) {
        // A stale device row without a published key cannot decrypt anything;
        // skip it instead of failing the whole send.
        const publicKey = device.public_key?.trim();
        if (!publicKey) continue;
        recipients.push({
          user_id: key.user_id,
          device_id: device.device_id,
          public_key: publicKey,
        });
        if (!isMe) peerWithKey = true;
      }
      if (!isMe && recipients.length === before) missingPeerKey = true;
    }
    if (!recipients.some((r) => r.user_id === me.id && r.device_id === this.deviceId)) {
      recipients.push({
        user_id: me.id,
        device_id: this.deviceId,
        public_key: identity.public_b64,
      });
    }
    // Skip individual stale devices, never an entire recipient.
    if (!isSaved && (!peerWithKey || missingPeerKey)) {
      throw new Error(
        tr("engine1919"),
      );
    }
    if (recipients.length === 0) {
      throw new Error(tr("engine1920"));
    }
    return recipients;
  }

  // -- device key repair ---------------------------------------------------

  /** Re-send this device's E2E key when the earlier publication was lost. */
  private async ensureDeviceKeyPublished(required = false): Promise<void> {
    const identity = this.identity;
    if (!identity || !this.api.token) return;
    try {
      const devices = await this.api.get<ChatMemberDeviceDto[]>("/api/auth/devices");
      const mine = devices.find((device) => device.device_id === this.deviceId);
      if (mine?.public_key?.trim() === identity.public_b64) return;
      await this.api.post("/api/auth/device-key", { public_key: identity.public_b64 });
    } catch (error) {
      if (required) throw error;
      /* a failed repair must not block the session */
    }
  }

  // -- sending -------------------------------------------------------------

  async sendText(
    chatId: string,
    body: string,
    replyTo: string | null,
    kind: "text" | "call" = "text",
    forwardedFrom: string | null = null,
    threadRootId: string | null = null,
    clientId: string | null = null,
  ): Promise<MessageView> {
    const me = this.requireMe();
    const text = body.trim();
    if (!text) throw new Error(tr("engine1921"));
    // The built-in «Объявления узла» channel is public: posts and comments travel
    // as plaintext, every other chat stays E2EE.
    const chat = this.store.chat(chatId);
    const isOfficial = chat?.is_channel === true && chat.is_official === true;
    let envelope: E2eEnvelope | null = null;
    let payload: MessagePayload | null = null;
    if (!isOfficial) {
      const recipients = await this.recipientsFor(chatId);
      payload = {
        body: text,
        forwarded_from: forwardedFrom ?? undefined,
      };
      envelope = await crypto.encryptMessage(
        chatId,
        { body: text, forwarded_from: forwardedFrom ?? undefined },
        recipients,
      );
    }
    const id = clientId ?? newId();
    const local = this.makeView(
      {
        id,
        chat_id: chatId,
        sender_id: me.id,
        seq: this.store.lastSeq(chatId),
        kind,
        body: text,
        created_at: nowMs(),
        media: null,
        e2e: envelope,
        reply_to_message_id: replyTo,
        edited_at: null,
        deleted: false,
        reactions: [],
        thread_root_id: threadRootId,
      } as MessageDto,
      { body: text, mediaState: "none", status: "sending" },
    );
    await this.store.upsertMessage(local);
    this.emitMessage(local);
    this.emitChats();
    try {
      const dto = await this.api.post<MessageDto>("/api/messages", {
        client_id: id,
        chat_id: chatId,
        body: isOfficial ? text : "",
        envelope,
        reply_to_message_id: replyTo,
        kind,
        thread_root_id: threadRootId,
      });
      const merged = this.makeView(dto, {
        body: text,
        mediaState: "none",
        status: "sent",
        payload,
      });
      merged.id = id;
      merged.seq = Math.max(dto.seq, local.seq);
      await this.store.upsertMessage(merged);
      this.emitMessage(this.store.message(id) ?? merged);
      this.emitChats();
      return this.store.message(id) ?? merged;
    } catch (error) {
      const failed: StoredMessage = { ...(this.store.message(id) ?? local), status: "failed" };
      await this.store.upsertMessage(failed);
      this.emitMessage(failed);
      throw new Error(errorText(error));
    }
  }

  /** Comment under a channel feed post (permission matrix enforced by the relay). */
  async sendPostComment(
    chatId: string,
    postId: string,
    body: string,
    replyTo: string | null = null,
  ): Promise<MessageView> {
    return this.sendText(chatId, body, replyTo, "text", null, postId);
  }

  /** Attachment in a comment thread of a user channel (official channels are text-only). */
  async sendPostCommentMedia(
    chatId: string,
    postId: string,
    kind: string,
    filename: string,
    mime: string,
    bytes: Uint8Array,
    durationMs: number | null,
    caption: string | null,
    albumId: string | null = null,
  ): Promise<MessageView> {
    if (this.store.chat(chatId)?.is_official) {
      throw new Error(tr("engine1922"));
    }
    return this.sendMedia(chatId, kind, filename, mime, bytes, durationMs, caption, null, postId, albumId);
  }

  /** Toggle news-channel flags. Only the owner/admin of a non-official channel may. */
  async updateChannelSettings(
    chatId: string,
    isChannel: boolean | null,
    commentsEnabled: boolean | null,
  ): Promise<ChatView> {
    const body: Record<string, unknown> = {};
    if (isChannel !== null) body.is_channel = isChannel;
    if (commentsEnabled !== null) body.comments_enabled = commentsEnabled;
    const dto = await this.api.patch<ChatDto>(
      `/api/chats/${encodeURIComponent(chatId)}/channel`,
      body,
    );
    return this.storeChat(dto);
  }

  /** Page through one post's comments, oldest first. */
  async getPostComments(
    chatId: string,
    postId: string,
    beforeSeq: number | null = null,
  ): Promise<MessageView[]> {
    const query = new URLSearchParams({ limit: "200" });
    if (beforeSeq !== null) query.set("before_seq", String(beforeSeq));
    const comments = await this.api.get<MessageDto[]>(
      `/api/chats/${encodeURIComponent(chatId)}/posts/${encodeURIComponent(postId)}/comments?${query.toString()}`,
    );
    for (const dto of comments) await this.ingestMessage(dto, { isHistory: true });
    return this.store
      .messagesFor(chatId)
      .filter(
        (message) =>
          message.thread_root_id === postId &&
          !message.deleted &&
          (beforeSeq === null || message.seq < beforeSeq),
      )
      .slice(-200);
  }

  /** Report feed-post views (idempotent) and patch the local counters. */
  async markChannelViews(chatId: string, messageIds: string[]): Promise<ChannelViewCount[]> {
    if (messageIds.length === 0) return [];
    const response = await this.api.post<{ views: ChannelViewCount[] }>(
      `/api/chats/${encodeURIComponent(chatId)}/views`,
      { message_ids: messageIds },
    );
    for (const item of response.views) {
      const existing = this.store.message(item.message_id);
      if (!existing) continue;
      const updated = { ...existing, views_count: item.views_count };
      await this.store.upsertMessage(updated);
      this.emitMessage(updated);
    }
    return response.views;
  }

  async sendCallHistory(
    chatId: string,
    compactJson: string,
    callId: string | null = null,
  ): Promise<MessageView> {
    // Same room -> same message id, so a retry or a second session hits the
    // relay's `client_id` idempotency check instead of adding a second card.
    const clientId = callId ? `call-${callId}` : null;
    return this.sendText(chatId, compactJson, null, "call", null, null, clientId);
  }

  /** Stage 2D: build, encrypt and upload the ≈320 px preview of a photo. */
  private async uploadPreview(
    chatId: string,
    bytes: Uint8Array,
  ): Promise<PreparedPreview | null> {
    const preview = await crypto.sanitizePreview(bytes);
    if (!preview) return null;
    const sha256 = await crypto.sha256(preview.bytes);
    const encrypted = await crypto.encryptMedia(preview.bytes);
    const form = new FormData();
    form.set("chat_id", chatId);
    form.set("kind", "photo");
    form.set("sha256", sha256);
    form.set(
      "file",
      new Blob([bytesPart(encrypted.ciphertext)], { type: "application/octet-stream" }),
      "blob",
    );
    try {
      const uploaded = await this.api.upload<{ media_id: string }>(
        "/api/media/preview",
        form,
        () => undefined,
      ).promise;
      return {
        mediaId: uploaded.media_id,
        keyB64: encrypted.key_b64,
        nonceB64: encrypted.nonce_b64,
        mime: preview.mime,
        sha256,
        width: preview.width,
        height: preview.height,
        bytes: preview.bytes,
      };
    } catch (error) {
      // A rejected thumbnail never blocks the message: the original still goes
      // out, just without a preview reference.
      diag.warn("media", "preview upload skipped", {
        error: error instanceof Error ? error.message : String(error),
      });
      return null;
    }
  }

  private async storePreviewBytes(
    messageId: string,
    previewId: string,
    mime: string,
    bytes: Uint8Array,
  ): Promise<void> {
    await this.store.putPreview({
      message_id: messageId,
      preview_media_id: previewId,
      mime,
      size: bytes.length,
      blob: new Blob([bytesPart(bytes)], { type: mime }),
    });
  }

  /** Fetch + decrypt one preview; missing or gone previews stay silent. */
  private async ensurePreviewCached(messageId: string, payload: MessagePayload): Promise<void> {
    const previewId = payload.preview_media_id;
    const key = payload.preview_key_b64;
    const nonce = payload.preview_nonce_b64;
    if (!previewId || !key || !nonce) return;
    const base = this.store.message(messageId);
    if (!base || await this.store.getPreview(messageId)) return;
    if (this.store.previewAborts.has(messageId)) return;
    const controller = new AbortController();
    this.store.previewAborts.set(messageId, controller);
    try {
      const fetched = await this.fetchMediaWithResume(previewId, controller.signal);
      if (fetched.kind !== "ok") return;
      const plaintext = await crypto.decryptMedia(fetched.bytes, key, nonce);
      if (payload.preview_plaintext_sha256) {
        const actual = await crypto.sha256(plaintext);
        if (actual !== payload.preview_plaintext_sha256) return;
      }
      const mime = payload.preview_mime ?? "image/jpeg";
      await this.store.finishDownload(base, {}, {
        message_id: messageId, preview_media_id: previewId, mime, size: plaintext.length,
        blob: new Blob([bytesPart(plaintext)], { type: mime }),
      }, controller.signal);
    } catch (error) {
      diag.warn("media", "preview fetch skipped", {
        message_id: messageId,
        error: error instanceof Error ? error.message : String(error),
      });
    } finally {
      this.store.previewAborts.delete(messageId);
    }
  }

  async sendMedia(
    chatId: string,
    kind: string,
    filename: string,
    mime: string,
    bytes: Uint8Array,
    durationMs: number | null,
    caption: string | null,
    forwardedFrom: string | null = null,
    threadRootId: string | null = null,
    albumId: string | null = null,
    replyTo: string | null = null,
  ): Promise<MessageView> {
    const me = this.requireMe();
    const album = visualKind(kind) && !forwardedFrom ? validAlbumId(albumId) : null;
    if (bytes.length === 0) throw new Error(tr("engine1923"));
    // Photos are stripped of EXIF/GPS and re-encoded locally before the bytes
    // are encrypted with the recipient keys. Non-images fall back untouched.
    let mediaWidth: number | null = null;
    let mediaHeight: number | null = null;
    if (kind === "photo") {
      const sanitized = await crypto.sanitizePhoto(bytes);
      if (sanitized) {
        bytes = sanitized.bytes;
        mime = sanitized.mime;
        mediaWidth = sanitized.width;
        mediaHeight = sanitized.height;
      }
    }
    // Stage 2D: the thumbnail is uploaded first and referenced by the original
    // envelope, so a recipient (and this device after a cache wipe) can show
    // something before the file itself arrives.
    const preview = kind === "photo" ? await this.uploadPreview(chatId, bytes) : null;
    if (bytes.length > CHUNKED_THRESHOLD) {
      return this.sendMediaChunked(
        chatId,
        kind,
        filename,
        mime,
        bytes,
        durationMs,
        caption,
        forwardedFrom,
        mediaWidth,
        mediaHeight,
        preview,
        threadRootId,
        album,
        replyTo,
      );
    }
    const messageId = newId();
    const localMediaId = newId();
    this.emitUpload(messageId, chatId, "encrypting", 0, bytes.length);
    const plaintextSha = await crypto.sha256(bytes);
    const encrypted = await crypto.encryptMedia(bytes);
    const recipients = await this.recipientsFor(chatId);
    const payload = {
      body: caption ?? "",
      album_id: album ?? undefined,
      media_key_b64: encrypted.key_b64,
      media_nonce_b64: encrypted.nonce_b64,
      media_mime: mime,
      media_plaintext_sha256: plaintextSha,
      media_plaintext_size: kind === "file" ? bytes.length : undefined,
      media_duration_ms: durationMs ?? undefined,
      media_file_name: kind === "file" && filename ? filename : undefined,
      preview_media_id: preview?.mediaId,
      preview_key_b64: preview?.keyB64,
      preview_nonce_b64: preview?.nonceB64,
      preview_mime: preview?.mime,
      preview_plaintext_sha256: preview?.sha256,
      preview_width: preview?.width ?? undefined,
      preview_height: preview?.height ?? undefined,
      forwarded_from: forwardedFrom ?? undefined,
    };
    const envelope = await crypto.encryptMessage(chatId, payload, recipients);
    await this.store.putMedia({
      message_id: messageId,
      media_id: localMediaId,
      mime,
      size: bytes.length,
      blob: new Blob([bytesPart(bytes)], { type: mime }),
    });
    if (preview) {
      await this.storePreviewBytes(messageId, preview.mediaId, preview.mime, preview.bytes);
    }
    const local = this.makeView(
      {
        id: messageId,
        chat_id: chatId,
        sender_id: me.id,
        seq: this.store.lastSeq(chatId),
        kind: "media",
        body: null,
        created_at: nowMs(),
        media: {
          media_id: localMediaId,
          kind,
          mime,
          size_bytes: bytes.length,
          sha256: plaintextSha,
          width: mediaWidth,
          height: mediaHeight,
          duration_ms: durationMs,
        },
        e2e: envelope,
        reply_to_message_id: replyTo,
        thread_root_id: threadRootId,
        edited_at: null,
        deleted: false,
        reactions: [],
      } as MessageDto,
      {
        body: caption?.trim() ? caption : null,
        payload: payload as MessagePayload,
        mediaState: "local",
        status: "sending",
        mediaSize: bytes.length,
        mediaName: kind === "file" && filename ? filename : null,
      },
    );
    await this.store.upsertMessage(local);
    this.emitMessage(local);
    this.emitChats();
    this.emitStorage();

    const form = new FormData();
    form.set("chat_id", chatId);
    form.set("message_id", messageId);
    form.set("kind", kind);
    form.set("width", String(mediaWidth ?? 0));
    form.set("height", String(mediaHeight ?? 0));
    form.set("duration_ms", String(durationMs ?? 0));
    form.set("e2e", JSON.stringify(envelope));
    if (threadRootId) form.set("thread_root_id", threadRootId);
    if (replyTo) form.set("reply_to_message_id", replyTo);
    form.set(
      "file",
      new Blob([bytesPart(encrypted.ciphertext)], { type: "application/octet-stream" }),
      "blob",
    );

    const total = encrypted.ciphertext.length;
    this.emitUpload(messageId, chatId, "uploading", 0, total);
    let lastPct = -1;
    const upload = this.api.upload<MessageDto>("/api/media/upload", form, ({ sent, total: t }) => {
      const pct = Math.floor((sent / Math.max(1, t)) * 100);
      if (pct === lastPct) return;
      lastPct = pct;
      this.emitUpload(messageId, chatId, "uploading", sent, t);
    });
    this.uploads.set(messageId, upload.abort);

    try {
      const dto = await upload.promise;
      this.uploads.delete(messageId);
      this.emitUpload(messageId, chatId, "done", total, total);
      const current = this.store.message(messageId) ?? local;
      const merged: StoredMessage = {
        ...current,
        id: messageId,
        seq: Math.max(dto.seq, current.seq),
        media_id: dto.media?.media_id ?? current.media_id,
        media_state: "local",
        media_mime: mime,
        media_size: bytes.length,
        media_name: kind === "file" && filename ? filename : current.media_name,
        status: "sent",
        e2e_json: JSON.stringify(envelope),
      };
      await this.store.upsertMessage(merged);
      const stored = this.store.message(messageId) ?? merged;
      this.emitMessage(stored);
      this.emitChats();
      this.emitStorage();
      return stored;
    } catch (error) {
      this.uploads.delete(messageId);
      if (isApiFailure(error) && error.code === "cancelled") {
        this.emitUpload(messageId, chatId, "cancelled", 0, total);
        await this.store.deleteMessage(messageId);
        this.emit({ type: "message_deleted", data: { chat_id: chatId, message_id: messageId } });
        this.emitChats();
        this.emitStorage();
        throw new Error(tr("App36"));
      }
      this.emitUpload(messageId, chatId, "failed", 0, total);
      const failed: StoredMessage = { ...(this.store.message(messageId) ?? local), status: "failed" };
      await this.store.upsertMessage(failed);
      this.emitMessage(failed);
      this.emitChats();
      throw new Error(errorText(error));
    }
  }

  /** Chunked (`SVYZCH01`) send path: resumable through IndexedDB. */
  private async sendMediaChunked(
    chatId: string,
    kind: string,
    filename: string,
    mime: string,
    bytes: Uint8Array,
    durationMs: number | null,
    caption: string | null,
    forwardedFrom: string | null,
    mediaWidth: number | null,
    mediaHeight: number | null,
    preview: PreparedPreview | null,
    threadRootId: string | null = null,
    album: string | null = null,
    replyTo: string | null = null,
  ): Promise<MessageView> {
    const me = this.requireMe();
    const messageId = newId();
    const localMediaId = newId();
    this.emitUploadFull(messageId, chatId, "encrypting", 0, bytes.length, 0, 0, "uploading");
    const plaintextSha = await crypto.sha256(bytes);
    const encrypted = await crypto.encryptMediaChunked(bytes);
    const container = encrypted.ciphertext;
    const ranges = await crypto.chunkFrameRanges(container);
    const containerSha = await crypto.sha256(container);
    const containerBlake3 = await crypto.blake3Hex(container);
    const recipients = await this.recipientsFor(chatId);
    const payload = {
      body: caption ?? "",
      album_id: album ?? undefined,
      media_key_b64: encrypted.key_b64,
      media_nonce_b64: encrypted.nonce_b64,
      media_mime: mime,
      media_plaintext_sha256: plaintextSha,
      media_plaintext_size: kind === "file" ? bytes.length : undefined,
      media_duration_ms: durationMs ?? undefined,
      media_file_name: kind === "file" && filename ? filename : undefined,
      preview_media_id: preview?.mediaId,
      preview_key_b64: preview?.keyB64,
      preview_nonce_b64: preview?.nonceB64,
      preview_mime: preview?.mime,
      preview_plaintext_sha256: preview?.sha256,
      preview_width: preview?.width ?? undefined,
      preview_height: preview?.height ?? undefined,
      forwarded_from: forwardedFrom ?? undefined,
    };
    const envelope = await crypto.encryptMessage(chatId, payload, recipients);
    await this.store.putMedia({
      message_id: messageId,
      media_id: localMediaId,
      mime,
      size: bytes.length,
      blob: new Blob([bytesPart(bytes)], { type: mime }),
    });
    if (preview) {
      await this.storePreviewBytes(messageId, preview.mediaId, preview.mime, preview.bytes);
    }
    const local = this.makeView(
      {
        id: messageId,
        chat_id: chatId,
        sender_id: me.id,
        seq: this.store.lastSeq(chatId),
        kind: "media",
        body: null,
        created_at: nowMs(),
        media: {
          media_id: localMediaId,
          kind,
          mime,
          size_bytes: bytes.length,
          sha256: plaintextSha,
          width: mediaWidth,
          height: mediaHeight,
          duration_ms: durationMs,
        },
        e2e: envelope,
        reply_to_message_id: replyTo,
        thread_root_id: threadRootId,
        edited_at: null,
        deleted: false,
        reactions: [],
      } as MessageDto,
      {
        body: caption?.trim() ? caption : null,
        payload: payload as MessagePayload,
        mediaState: "local",
        status: "sending",
        mediaSize: bytes.length,
        mediaName: kind === "file" && filename ? filename : null,
      },
    );
    await this.store.upsertMessage(local);
    this.emitMessage(local);
    this.emitChats();
    this.emitStorage();

    const record: StoredUpload = {
      message_id: messageId,
      chat_id: chatId,
      upload_id: null,
      kind,
      mime,
      filename,
      duration_ms: durationMs,
      width: mediaWidth,
      height: mediaHeight,
      caption,
      reply_to_message_id: replyTo,
      forwarded_from: forwardedFrom,
      preview_media_id: preview?.mediaId ?? null,
      thread_root_id: threadRootId,
      plaintext_sha256: plaintextSha,
      container_sha256: containerSha,
      container_blake3: containerBlake3,
      plaintext_size: bytes.length,
      local_media_id: localMediaId,
      ranges,
      envelope,
      container: new Blob([bytesPart(container)], { type: "application/octet-stream" }),
      state: "uploading",
      attempts: 0,
      created_at: nowMs(),
    };
    await this.store.putUpload(record);
    this.emitUploadFull(
      messageId,
      chatId,
      "uploading",
      0,
      container.length,
      0,
      ranges.length,
      "uploading",
    );
    return this.runChunkedUpload(record, container.length);
  }

  /** Retry an unfinished chunked upload from the first missing frame. */
  async resumeUpload(messageId: string): Promise<MessageView> {
    this.requireMe();
    const record = await this.store.getUpload(messageId);
    if (!record) throw new Error(tr("engine1924"));
    const total = record.ranges.reduce((sum, range) => sum + (range.end - range.start), 0);
    this.emitUploadFull(
      messageId,
      record.chat_id,
      "uploading",
      0,
      total,
      0,
      record.ranges.length,
      "uploading",
    );
    return this.runChunkedUpload(record, total);
  }

  /** Unfinished uploads, for the retry affordance after a reload. */
  async pendingUploads(): Promise<Array<Record<string, unknown>>> {
    const rows = await this.store.listUploads();
    return rows.map((row) => ({
      message_id: row.message_id,
      chat_id: row.chat_id,
      state: row.state,
      attempts: row.attempts,
      plaintext_size: row.plaintext_size,
      chunks_total: row.ranges.length,
    }));
  }

  private async runChunkedUpload(record: StoredUpload, total: number): Promise<MessageView> {
    const messageId = record.message_id;
    const chatId = record.chat_id;
    const chunksTotal = record.ranges.length;
    const controller = new AbortController();
    this.uploads.set(messageId, () => controller.abort());
    try {
      const dto = await this.uploadChunked(record, controller.signal);
      this.uploads.delete(messageId);
      this.emitUploadFull(messageId, chatId, "done", total, total, chunksTotal, chunksTotal, "done");
      const current = this.store.message(messageId);
      const merged: StoredMessage = {
        ...(current ?? ({ id: messageId } as StoredMessage)),
        id: messageId,
        seq: Math.max(dto.seq, current?.seq ?? 0),
        media_id: dto.media?.media_id ?? current?.media_id ?? null,
        media_state: "local",
        media_mime: record.mime,
        media_size: record.plaintext_size,
        media_name: record.kind === "file" && record.filename ? record.filename : current?.media_name ?? null,
        status: "sent",
        e2e_json: JSON.stringify(record.envelope),
      };
      await this.store.upsertMessage(merged);
      await this.store.deleteUpload(messageId);
      const stored = this.store.message(messageId) ?? merged;
      this.emitMessage(stored);
      this.emitChats();
      this.emitStorage();
      return stored;
    } catch (error) {
      this.uploads.delete(messageId);
      const cancelled =
        controller.signal.aborted || (isApiFailure(error) && error.code === "cancelled");
      if (cancelled) {
        this.emitUploadFull(messageId, chatId, "cancelled", 0, total, 0, chunksTotal, "paused");
        await this.store.deleteUpload(messageId);
        await this.store.deleteMessage(messageId);
        this.emit({ type: "message_deleted", data: { chat_id: chatId, message_id: messageId } });
        this.emitChats();
        this.emitStorage();
        throw new Error(tr("App36"));
      }
      // Stop sibling PUTs before publishing the failed state. Late progress
      // must not replace the retry button after the first rejected frame.
      controller.abort();
      this.emitUploadFull(messageId, chatId, "failed", 0, total, 0, chunksTotal, "failed", errorText(error));
      const latest = (await this.store.getUpload(messageId)) ?? record;
      await this.store.putUpload({ ...latest, state: "failed", attempts: latest.attempts + 1 });
      const failed: StoredMessage = {
        ...(this.store.message(messageId) ?? ({ ...record, id: messageId } as unknown as StoredMessage)),
        status: "failed",
      };
      await this.store.upsertMessage(failed);
      this.emitMessage(failed);
      this.emitChats();
      throw new Error(errorText(error));
    }
  }

  /** Open (or reopen) the relay session and upload only missing frames. */
  private async uploadChunked(
    record: StoredUpload,
    signal: AbortSignal,
  ): Promise<MessageDto> {
    const container = new Uint8Array(await record.container.arrayBuffer());
    let uploadId = record.upload_id;
    let status: { chunks: number[]; completed: boolean } | null = null;
    if (uploadId) {
      try {
        status = await this.api.get(`/api/media/uploads/${uploadId}`, signal);
      } catch (error) {
        if (isApiFailure(error) && error.status === 404) {
          uploadId = null;
          status = null;
        } else {
          throw error;
        }
      }
    }
    if (!uploadId || !status) {
      const init = await this.api.post<{ upload_id: string }>("/api/media/uploads/init", {
        message_id: record.message_id,
        chat_id: record.chat_id,
        kind: record.kind,
        mime: record.mime,
        width: record.width,
        height: record.height,
        duration_ms: record.duration_ms,
        size_bytes: container.length,
        chunk_count: record.ranges.length,
        sha256: record.container_sha256,
        blake3: record.container_blake3,
        e2e: JSON.stringify(record.envelope),
        reply_to_message_id: record.reply_to_message_id ?? null,
        thread_root_id: record.thread_root_id ?? null,
        preview_media_id: record.preview_media_id ?? undefined,
      }, signal);
      uploadId = init.upload_id;
      await this.store.putUpload({ ...record, upload_id: uploadId, state: "uploading" });
      status = await this.api.get(`/api/media/uploads/${uploadId}`, signal);
    }
    const currentStatus = status;
    if (!uploadId || !currentStatus) {
      throw new Error(tr("engine1925"));
    }
    const complete = () => {
      if (signal.aborted) throw new ApiFailure(0, "cancelled", tr("App36"));
      this.uploads.delete(record.message_id);
      return this.api.post<MessageDto>(`/api/media/uploads/${uploadId}/complete`);
    };
    if (currentStatus.completed) return complete();
    const have = new Set(currentStatus.chunks);
    let chunksDone = have.size;
    let bytesSent = record.ranges.reduce(
      (sum, range, index) => (have.has(index) ? sum + (range.end - range.start) : sum),
      0,
    );
    this.emitUploadFull(
      record.message_id,
      record.chat_id,
      "uploading",
      bytesSent,
      container.length,
      chunksDone,
      record.ranges.length,
      "uploading",
    );
    const missing = record.ranges.map((_, index) => index).filter((index) => !have.has(index));
    let cursor = 0;
    const worker = async () => {
      while (true) {
        const position = cursor;
        cursor += 1;
        if (position >= missing.length) return;
        if (signal.aborted) throw new ApiFailure(0, "cancelled", tr("App36"));
        const index = missing[position];
        const range = record.ranges[index];
        const bodyBytes = container.subarray(range.start, range.end);
        const hash = await crypto.blake3Hex(bodyBytes);
        const body = new Blob([bytesPart(bodyBytes)], { type: "application/octet-stream" });
        let attempt = 0;
        for (;;) {
          try {
            await this.api.putBytes(
              `/api/media/uploads/${uploadId}/chunks/${index}`,
              body,
              { "X-Chunk-Blake3": hash, "Content-Type": "application/octet-stream" },
              signal,
            );
            break;
          } catch (error) {
            const retryable =
              !isApiFailure(error) ||
              error.status === 0 ||
              error.status >= 500 ||
              error.status === 429;
            if (!retryable || attempt >= 2 || signal.aborted) throw error;
            attempt += 1;
            await new Promise((resolve) => window.setTimeout(resolve, 200 * 3 ** attempt));
            if (signal.aborted) throw new ApiFailure(0, "cancelled", tr("App36"));
          }
        }
        if (signal.aborted) return;
        chunksDone += 1;
        bytesSent += range.end - range.start;
        this.emitUploadFull(
          record.message_id,
          record.chat_id,
          "uploading",
          Math.min(bytesSent, container.length),
          container.length,
          chunksDone,
          record.ranges.length,
          "uploading",
        );
      }
    };
    await Promise.all(
      Array.from({ length: UPLOAD_CONCURRENCY }, () => worker()),
    );
    return complete();
  }

  private emitUploadFull(
    messageId: string,
    chatId: string,
    stage: UploadStage,
    bytesSent: number,
    bytesTotal: number,
    chunksDone: number,
    chunksTotal: number,
    state: string,
    error?: string,
  ): void {
    this.emit({
      type: "upload_progress",
      data: {
        message_id: messageId,
        chat_id: chatId,
        stage,
        sent: bytesSent,
        total: bytesTotal,
        bytes_sent: bytesSent,
        bytes_total: bytesTotal,
        chunks_done: chunksDone,
        chunks_total: chunksTotal,
        state,
        error,
      },
    });
  }

  private emitUpload(messageId: string, chatId: string, stage: UploadStage, sent: number, total: number): void {
    this.emit({ type: "upload_progress", data: { message_id: messageId, chat_id: chatId, stage, sent, total } });
  }

  cancelUpload(messageId: string): boolean {
    const abort = this.uploads.get(messageId);
    if (!abort) return false;
    abort();
    return true;
  }

  async forwardMessage(messageId: string, targetChatId: string): Promise<MessageView> {
    const me = this.requireMe();
    const view = this.store.message(messageId);
    if (!view) throw new Error(tr("engine1917"));
    if (view.decrypt_error) throw new Error(tr("engine1926"));
    if (view.kind === "call" || view.kind === "system") {
      throw new Error(tr("engine1927"));
    }
    const author = view.forwarded_from && view.forwarded_from !== tr("App26")
      ? view.forwarded_from
      : await this.senderDisplayName(view.chat_id, view.sender_id, me.id);
    if (view.kind === "media") {
      if (view.media_state !== "local") {
        throw new Error(tr("engine1928"));
      }
      const record = await this.store.getMedia(messageId);
      if (!record) throw new Error(tr("engine1929"));
      const bytes = new Uint8Array(await record.blob.arrayBuffer());
      return this.sendMedia(
        targetChatId,
        view.media_kind ?? "file",
        view.media_name ?? "",
        record.mime,
        bytes,
        view.media_duration_ms,
        view.body,
        author,
      );
    }
    return this.sendText(targetChatId, view.body ?? "", null, "text", author);
  }

  private async senderDisplayName(chatId: string, senderId: string, meId: string): Promise<string> {
    if (senderId === meId) return this.requireMe().username;
    try {
      const info = await this.chatE2eInfo(chatId);
      const member = info.members.find((m) => m.user_id === senderId);
      if (member) return member.username;
    } catch {
      /* offline: generic label */
    }
    return tr("engine1930");
  }
  // -- reading -------------------------------------------------------------

  listChats(): ChatView[] {
    this.scheduleChatRefresh();
    return this.store.listChats();
  }

  private chatRefreshAt = 0;

  private scheduleChatRefresh(): void {
    const now = nowMs();
    if (!this.api.token || now - this.chatRefreshAt < 4000) return;
    this.chatRefreshAt = now;
    void this.api
      .get<ChatDto[]>("/api/chats")
      .then(async (chats) => {
        for (const chat of chats) await this.store.upsertChat(chat);
        this.emitChats();
      })
      .catch(() => undefined);
  }

  async openChat(chatId: string): Promise<MessageView[]> {
    const generation = (this.switchGeneration += 1);
    this.activeChatId = chatId;
    await this.store.markRead(chatId);
    await this.store.purgeExpired(chatId);
    this.markChatRead(chatId);
    this.emitChats();
    // The relay pass (deletions + catch-up) runs in the background: opening a
    // chat must not wait for the network, and a newer switch stops it.
    void this.refreshChatInBackground(chatId, generation);
    return this.chatWindow(chatId);
  }

  /**
   * One page of local history above `beforeId`, oldest first. The PWA already
   * holds the whole feed in IndexedDB, so this is a slice, not a request.
   */
  olderMessages(chatId: string, beforeId: string, limit = CHAT_HISTORY_PAGE): MessageView[] {
    const feed = this.messages(chatId);
    const index = feed.findIndex((message) => message.id === beforeId);
    if (index <= 0) return [];
    return feed.slice(Math.max(0, index - Math.max(1, limit)), index);
  }

  /** Newest window handed to the UI when a chat opens. */
  private chatWindow(chatId: string): MessageView[] {
    return this.messages(chatId).slice(-CHAT_INITIAL_WINDOW);
  }

  /** Relay refresh of one chat after its local window is already on screen. */
  private async refreshChatInBackground(chatId: string, generation: number): Promise<void> {
    try {
      if (generation !== this.switchGeneration) return;
      // `syncChat` starts with the deletion cursor, so a tombstone is applied
      // before the catch-up page can resurrect the row.
      const fetched = await this.syncChat(chatId);
      if (generation !== this.switchGeneration) return;
      if (fetched > 0) {
        this.emit({ type: "chat_history_updated", data: { chat_id: chatId } });
      }
    } catch (error) {
      diag.warn("sync", "open chat sync failed", { chat_id: chatId, error: errorText(error) });
    }
  }

  /**
   * Open a chat at one message. The feed slice is centred on the target so a
   * search hit or profile-media item older than the newest window still
   * arrives in the returned slice; the relay refresh happens in the background.
   */
  async openChatAt(chatId: string, messageId: string): Promise<MessageView[]> {
    const generation = (this.switchGeneration += 1);
    this.activeChatId = chatId;
    await this.store.markRead(chatId);
    await this.store.purgeExpired(chatId);
    this.markChatRead(chatId);
    this.emitChats();
    void this.refreshChatInBackground(chatId, generation);
    const feed = this.messages(chatId);
    const target = this.store.message(messageId);
    if (target && target.chat_id === chatId && !target.deleted && !target.thread_root_id) {
      const index = feed.findIndex((message) => message.id === messageId);
      if (index >= 0) return sliceAround(feed, index);
    }
    return feed.slice(-Math.max(CHAT_INITIAL_WINDOW, 500));
  }

  /** Where one message lives; `null` when the row is gone. */
  messageLocation(messageId: string): MessageLocation | null {
    const view = this.store.message(messageId);
    if (!view || view.deleted) return null;
    return {
      chat_id: view.chat_id,
      thread_root_id: view.thread_root_id ?? null,
      created_at: view.created_at,
      seq: view.seq,
    };
  }

  messages(chatId: string): MessageView[] {
    const me = this.me;
    return this.store
      .messagesFor(chatId)
      // Comments live in a thread and never appear in the chat feed; a
      // tombstone row must not come back either.
      .filter((message) => !message.thread_root_id && !message.deleted)
      .map((message) => ({
        ...message,
        is_mine: me ? message.sender_id === me.id : message.is_mine,
      }));
  }

  leaveChat(): void {
    this.activeChatId = null;
  }

  markChatRead(chatId: string): void {
    if(this.floor(chatId))return;
    if (!this.me?.read_receipts_enabled) return;
    const seq = this.store.lastSeq(chatId);
    if (seq > 0) {
      this.sendClientEvent("mark_chat_read", { chat_id: chatId, last_read_seq: seq });
    }
  }

  sendTyping(chatId: string, isTyping: boolean): void {
    if(this.floor(chatId))return;
    this.sendClientEvent("typing", { chat_id: chatId, is_typing: isTyping });
  }

  async downloadDeferredMedia(messageId: string): Promise<MediaPayload> {
    const view = this.store.message(messageId);
    if (!view) throw new Error(tr("engine1917"));
    const payload = await this.openMediaPayload(view);
    const dto = this.dtoFromView(view, null);
    const stored = await this.downloadMedia(dto, payload, view, (stage, received, total) =>
      this.emitFileProgress(messageId, view.chat_id, stage, received, total || view.media_size || 0));
    if (!stored || (stored.media_state !== "local" && stored.media_state !== "expired")) {
      throw new Error(tr("mediaLoadFailed"));
    }
    this.emitMessage(stored);
    // The media queue reads the blob once; don't encode it again for this command.
    return { status: stored.media_state, mime: stored.media_mime ?? "",
      size_bytes: stored.media_size ?? 0, data_b64: null };
  }

  private dtoFromView(view: StoredMessage, envelope: E2eEnvelope | null): MessageDto {
    return {
      id: view.id,
      chat_id: view.chat_id,
      sender_id: view.sender_id,
      seq: view.seq,
      kind: view.kind,
      body: null,
      created_at: view.created_at,
      media:
        view.media_id === null
          ? null
          : {
              media_id: view.media_id,
              kind: view.media_kind ?? "file",
              mime: view.media_mime ?? "application/octet-stream",
              size_bytes: view.media_size ?? 0,
              sha256: "",
              width: null,
              height: null,
              duration_ms: view.media_duration_ms,
            },
      e2e: envelope,
      reply_to_message_id: view.reply_to_message_id,
      edited_at: view.edited_at,
      deleted: view.deleted,
      reactions: view.reactions,
    };
  }

  // -- message mutations -------------------------------------------------

  async editMessage(messageId: string, body: string): Promise<MessageView> {
    const me = this.requireMe();
    const text = body.trim();
    if (!text) throw new Error(tr("engine1921"));
    const existing = this.store.message(messageId);
    if (!existing) throw new Error(tr("engine1917"));
    const chat = this.store.chat(existing.chat_id);
    const isOfficial = chat?.is_channel === true && chat.is_official === true;
    const isAdmin = chat?.role === "admin";
    if (isOfficial) {
      if (!isAdmin) throw new Error(tr("engine1931"));
    } else if (existing.sender_id !== me.id) {
      throw new Error(tr("engine1932"));
    }
    if (existing.kind !== "text") throw new Error(tr("engine1933"));
    let dto: MessageDto;
    let envelope: unknown = null;
    if (isOfficial) {
      dto = await this.api.patch<MessageDto>(
        `/api/messages/${encodeURIComponent(messageId)}`,
        { body: text },
      );
    } else {
      const recipients = await this.recipientsFor(existing.chat_id);
      envelope = await crypto.encryptMessage(existing.chat_id, { body: text }, recipients);
      dto = await this.api.patch<MessageDto>(
        `/api/messages/${encodeURIComponent(messageId)}`,
        { envelope },
      );
    }
    const updated: StoredMessage = {
      ...existing,
      body: text,
      edited_at: dto.edited_at ?? nowMs(),
      e2e_json: isOfficial ? existing.e2e_json : JSON.stringify(envelope),
    };
    await this.store.upsertMessage(updated);
    this.emitMessage(this.store.message(messageId) ?? updated);
    this.emitChats();
    return this.store.message(messageId) ?? updated;
  }

  async deleteMessage(messageId: string, forEveryone: boolean): Promise<void> {
    this.requireMe();
    const existing = this.store.message(messageId);
    if (!existing) throw new Error(tr("engine1917"));
    if (forEveryone) {
      if(this.floor(existing.chat_id))throw Error(tr("engine1918"));
      await this.api.delete(`/api/messages/${encodeURIComponent(messageId)}`);
    }
    // A group admin may wipe someone else's unread message: the badge must drop
    // here, because the echoed tombstone finds no local row to count.
    if (!existing.thread_root_id && existing.sender_id !== this.me?.id) {
      await this.store.decrementUnread(existing.chat_id);
    }
    await this.store.deleteMessage(messageId, !forEveryone);
    await this.store.recomputeChatTail(existing.chat_id);
    this.emit({ type: "message_deleted", data: { chat_id: existing.chat_id, message_id: messageId } });
    this.emitChats();
    this.emitStorage();
  }

  async toggleReaction(messageId: string, emoji: string): Promise<ReactionDto[]> {
    const existing = this.store.message(messageId);
    if(existing&&this.floor(existing.chat_id))throw Error(tr("engine1918"));
    const reactions = await this.api.post<ReactionDto[]>(
      `/api/messages/${encodeURIComponent(messageId)}/reactions`,
      { emoji },
    );
    if (existing) {
      await this.store.upsertMessage({ ...existing, reactions });
      this.emitMessage(this.store.message(messageId) ?? existing);
    }
    return reactions;
  }

  async pinMessage(chatId: string, messageId: string): Promise<void> {
    await this.api.post(`/api/chats/${encodeURIComponent(chatId)}/pin`, { message_id: messageId });
    const chat = this.store.chat(chatId);
    if (chat) await this.store.saveChat({ ...chat, pinned_message_id: messageId });
    this.emitChats();
  }

  async unpinMessage(chatId: string): Promise<void> {
    await this.api.delete(`/api/chats/${encodeURIComponent(chatId)}/pin`);
    const chat = this.store.chat(chatId);
    if (chat) await this.store.saveChat({ ...chat, pinned_message_id: null });
    this.emitChats();
  }

  async setDisappearTtl(chatId: string, ttlSecs: number): Promise<ChatView> {
    const chat = this.store.chat(chatId);
    if (!chat) throw new Error(tr("engine1934"));
    const updated = { ...chat, disappear_ttl_secs: ttlSecs };
    await this.store.saveChat(updated);
    await this.store.purgeExpired(chatId);
    this.emitChats();
    return updated;
  }

  async setChatMuted(chatId: string, muted: boolean): Promise<ChatView> {
    const chat = this.requireChat(chatId);
    const updated = { ...chat, muted };
    await this.store.saveChat(updated);
    this.emitChats();
    return updated;
  }

  async setChatPinned(chatId: string, pinned: boolean): Promise<ChatView> {
    const chat = this.requireChat(chatId);
    // The official channel is always the first row; pinning is meaningless.
    if (chat.is_official) return chat;
    const updated = { ...chat, is_pinned_chat: pinned };
    await this.store.saveChat(updated);
    this.emitChats();
    return updated;
  }

  async setChatArchived(chatId: string, archived: boolean): Promise<ChatView> {
    const chat = this.requireChat(chatId);
    if (chat.is_official && archived) {
      throw new Error(tr("engine1935"));
    }
    const updated = { ...chat, is_archived: archived };
    await this.store.saveChat(updated);
    this.emitChats();
    return updated;
  }

  /** “Пометить как непрочитанное” — local reminder, not a read receipt. */
  async setChatMarkedUnread(chatId: string, unread: boolean): Promise<ChatView> {
    const chat = this.requireChat(chatId);
    await this.store.setMarkedUnread(chatId, unread);
    this.emitChats();
    return this.store.chat(chatId) ?? chat;
  }

  /** “Очистить историю”: local rows first, then mirror the boundary best-effort. */
  async clearChatHistory(chatId: string): Promise<void> {
    this.requireChat(chatId);
    const boundary = await this.store.clearChatHistory(chatId);
    try {
      const chat = await this.api.post<ChatDto>(
        `/api/chats/${encodeURIComponent(chatId)}/clear`,
        { cleared_before_seq: boundary },
      );
      // Another device may have cleared further; adopt the relay's (higher)
      // boundary so this PWA does not keep rows that were wiped there.
      await this.store.upsertChat(chat);
    } catch (error) {
      // The wipe is already local; a missing relay only delays the mirror.
      diag.warn("sync", "clear history mirror failed", {
        chat_id: chatId,
        error: errorText(error),
      });
    }
    this.emit({ type: "chat_history_updated", data: { chat_id: chatId } });
    this.emitChats();
    this.emitStorage();
  }

  /** “Удалить чат” in a direct chat: clear locally and hide until new activity. */
  async deleteChatLocal(chatId: string): Promise<void> {
    this.requireChat(chatId);
    await this.store.clearChatHistory(chatId);
    await this.store.setChatHidden(chatId, true);
    if (this.activeChatId === chatId) this.activeChatId = null;
    this.emit({ type: "chat_removed", data: { chat_id: chatId } });
    this.emitChats();
    this.emitStorage();
  }

  async saveChatDraft(chatId: string, draft: string | null): Promise<void> {
    const chat = this.store.chat(chatId);
    if (!chat) return;
    const cleaned = draft?.trim() ? draft : null;
    await this.store.saveChat({ ...chat, draft: cleaned });
    this.emitChats();
  }

  private requireChat(chatId: string): ChatView {
    const chat = this.store.chat(chatId);
    if (!chat) throw new Error(tr("engine1934"));
    return chat;
  }

  // -- chat lifecycle ------------------------------------------------------

  private async storeChat(dto: ChatDto): Promise<ChatView> {
    const chat = await this.store.upsertChat(dto);
    this.emitChats();
    return chat;
  }

  async createChat(peerUsername: string): Promise<ChatView> {
    try {
      const dto = await this.api.post<ChatDto>("/api/chats", { peer_username: peerUsername });
      return this.storeChat(dto);
    } catch (error) {
      // First contact with a stranger: solve the node's proof of work and
      // retry once. Existing chats never ask for it.
      if (!isApiFailure(error) || error.code !== "pow_required") throw error;
    }
    const params = await this.api.get<PowParams>(
      `/api/federation/pow/params?handle=${encodeURIComponent(peerUsername)}`,
    );
    const pow = await solvePow(params);
    const dto = await this.api.post<ChatDto>("/api/chats", { peer_username: peerUsername, pow });
    return this.storeChat(dto);
  }

  /** Cross-node nickname search over the verified gossip cache. */
  async directorySearch(query: string): Promise<DirectorySearchResult[]> {
    if (query.trim().length < 2) return [];
    return this.api.get<DirectorySearchResult[]>(
      `/api/federation/directory/search?q=${encodeURIComponent(query.trim())}`,
    );
  }

  async privacy(): Promise<PrivacySettings> {
    return this.api.get<PrivacySettings>("/api/profile/privacy");
  }

  async updatePrivacy(discoverable?: boolean, dmPrivacy?: string): Promise<PrivacySettings> {
    return this.api.patch<PrivacySettings>("/api/profile/privacy", {
      discoverable,
      dm_privacy: dmPrivacy,
    });
  }

  async nodeManagement(method: string, path: string, data: unknown): Promise<unknown> {
    if (path === "/api/admin/branding/logo") {
      const { mime, base64 } = data as { mime: string; base64: string };
      return this.api.json(path, { method, headers: { "Content-Type": mime },
        body: Uint8Array.from(atob(base64), c => c.charCodeAt(0)) });
    }
    return this.api.json(path, { method, body: data == null ? undefined : JSON.stringify(data) });
  }

  async adminBridge(action: string, data: unknown): Promise<unknown> {
    const settings = "/api/admin/bridge/settings";
    const nodes = "/api/admin/bridge/nodes";
    const body = JSON.stringify(data);
    switch (action) {
      case "network": return this.api.get("/api/admin/node/network");
      case "settings": return this.api.get(settings);
      case "update": return this.api.json(settings, {method: "PATCH", body});
      case "nodes": return this.api.get(nodes);
      case "add": return this.api.json(nodes, {method: "POST", body});
      case "remove": return this.api.json(nodes, {method: "DELETE", body});
      default: throw new Error(tr("engine1936"));
    }
  }

  async adminNodeSettings(): Promise<NodeSettings> {
    return this.api.get<NodeSettings>("/api/admin/node/settings");
  }

  async adminSetNodeSettings(directoryPublic: boolean): Promise<NodeSettings> {
    return this.api.patch<NodeSettings>("/api/admin/node/settings", {
      directory_public: directoryPublic,
    });
  }

  /** Stage 2D: media retention policy (takes effect without a restart). */
  async adminSetMediaRetention(
    mode: string,
    maxDiskGb: number | null,
    ttlDays: number | null,
  ): Promise<NodeSettings> {
    return this.api.patch<NodeSettings>("/api/admin/node/settings", {
      media_retention_mode: mode,
      media_max_disk_gb: maxDiskGb,
      media_ttl_days: ttlDays,
    });
  }

  async adminStorageStats(): Promise<AdminStorageStats> {
    return this.api.get<AdminStorageStats>("/api/admin/storage/stats");
  }

  async adminStoragePrune(): Promise<StoragePruneResult> {
    return this.api.post<StoragePruneResult>("/api/admin/storage/prune");
  }

  /** Accept an incoming federated message request. */
  async acceptChatRequest(chatId: string): Promise<ChatView> {
    const dto = await this.api.post<ChatDto>(`/api/chats/${chatId}/accept`);
    return this.storeChat(dto);
  }

  /** Decline a request; `blockUser` also blocks the sender. */
  async declineChatRequest(chatId: string, blockUser: boolean): Promise<void> {
    await this.api.post(`/api/chats/${chatId}/decline`, { block_user: blockUser });
    await this.store.setChatHidden(chatId, true).catch(() => undefined);
    this.emitChats();
  }

  /** Resolve `name` or `name@node` on the home node (federation stage 2B). */
  async resolveFederatedUser(handle: string): Promise<FederatedUserInfo> {
    return this.api.post<FederatedUserInfo>("/api/federation/users/resolve", { handle });
  }

  async createGroupChat(
    title: string,
    description: string | null,
    inviteeIds: string[],
    isChannel = false,
    commentsEnabled = false,
    memberHandles: string[] = [],
  ): Promise<ChatView> {
    const dto = await this.api.post<ChatDto>("/api/chats/group", {
      title,
      description,
      invitee_ids: inviteeIds,
      members: memberHandles,
      is_channel: isChannel,
      comments_enabled: isChannel && commentsEnabled,
    });
    return this.storeChat(dto);
  }

  /** Passive owner-node status of a federated group; never pings the owner. */
  async chatFederationStatus(chatId: string): Promise<GroupFederationStatus> {
    return this.api.get<GroupFederationStatus>(
      `/api/chats/${encodeURIComponent(chatId)}/federation-status`,
    );
  }

  async createSavedChat(): Promise<ChatView> {
    const dto = await this.api.post<ChatDto>("/api/chats/saved");
    return this.storeChat(dto);
  }

  async renameChat(chatId: string, title: string): Promise<ChatView> {
    return this.updateChat(chatId, title, null);
  }

  async updateChatDescription(chatId: string, description: string): Promise<ChatView> {
    return this.updateChat(chatId, null, description);
  }

  private async updateChat(
    chatId: string,
    title: string | null,
    description: string | null,
  ): Promise<ChatView> {
    const body: Record<string, unknown> = {};
    if (title !== null) body.title = title;
    if (description !== null) body.description = description;
    if (Object.keys(body).length === 0) throw new Error(tr("engine1937"));
    const dto = await this.api.patch<ChatDto>(`/api/chats/${encodeURIComponent(chatId)}`, body);
    return this.storeChat(dto);
  }

  async leaveGroup(chatId: string): Promise<void> {
    await this.api.post(`/api/chats/${encodeURIComponent(chatId)}/leave`);
    await this.store.removeChat(chatId);
    if (this.activeChatId === chatId) this.activeChatId = null;
    this.emit({ type: "chat_removed", data: { chat_id: chatId } });
    this.emitChats();
    this.emitStorage();
  }

  // -- team ----------------------------------------------------------------

  private async memberKeys(chatId: string): Promise<ChatMemberKeyDto[]> {
    return this.api.get<ChatMemberKeyDto[]>(`/api/chats/${encodeURIComponent(chatId)}/members`);
  }

  async addMember(chatId: string, username: string): Promise<ChatMemberKeyDto[]> {
    return this.api.post<ChatMemberKeyDto[]>(
      `/api/chats/${encodeURIComponent(chatId)}/members`,
      { username },
    );
  }

  async kickMember(chatId: string, userId: string): Promise<ChatMemberKeyDto[]> {
    // A kick is a re-key: the server bumps the group key epoch and the next
    // message is wrapped only to the remaining devices, so the kicked one
    // cannot read anything sent after it left.
    await this.api.delete(
      `/api/chats/${encodeURIComponent(chatId)}/members/${encodeURIComponent(userId)}`,
    );
    return this.memberKeys(chatId);
  }

  async setMemberRole(chatId: string, userId: string, role: string): Promise<ChatMemberKeyDto[]> {
    await this.api.patch(
      `/api/chats/${encodeURIComponent(chatId)}/members/${encodeURIComponent(userId)}/role`,
      { role },
    );
    return this.memberKeys(chatId);
  }

  async listGroupInvites(): Promise<GroupInviteDto[]> {
    return this.api.get<GroupInviteDto[]>("/api/group-invites");
  }

  async acceptGroupInvite(inviteId: string): Promise<ChatView> {
    const dto = await this.api.post<ChatDto>(
      `/api/group-invites/${encodeURIComponent(inviteId)}/accept`,
    );
    return this.storeChat(dto);
  }

  async declineGroupInvite(inviteId: string): Promise<GroupInviteDto[]> {
    return this.api.post<GroupInviteDto[]>(
      `/api/group-invites/${encodeURIComponent(inviteId)}/decline`,
    );
  }

  async groupChatInvites(chatId: string): Promise<GroupInviteInfo[]> {
    return this.api.get<GroupInviteInfo[]>(
      `/api/chats/${encodeURIComponent(chatId)}/invites`,
    );
  }

  async inviteToGroup(chatId: string, userIds: string[]): Promise<GroupInviteInfo[]> {
    return this.api.post<GroupInviteInfo[]>(
      `/api/chats/${encodeURIComponent(chatId)}/invites`,
      { user_ids: userIds },
    );
  }

  async cancelGroupInvite(chatId: string, inviteId: string): Promise<GroupInviteInfo[]> {
    await this.api.delete(
      `/api/chats/${encodeURIComponent(chatId)}/invites/${encodeURIComponent(inviteId)}`,
    );
    return this.groupChatInvites(chatId);
  }

  // -- search / directory --------------------------------------------------

  async searchUsers(query: string, limit = 20): Promise<UserSearchResult[]> {
    const trimmed = query.trim();
    if (!trimmed) return [];
    return this.api.get<UserSearchResult[]>(
      `/api/users/search?q=${encodeURIComponent(trimmed)}&limit=${limit}`,
    );
  }

  async recentContacts(limit = 20): Promise<UserSearchResult[]> {
    const me = this.requireMe();
    const out: UserSearchResult[] = [];
    for (const chat of this.store.listChats()) {
      if (out.length >= limit) break;
      if (chat.kind !== "direct" && chat.kind !== "group") continue;
      const keys = await this.memberKeys(chat.id).catch(() => [] as ChatMemberKeyDto[]);
      for (const key of keys) {
        if (key.user_id === me.id || out.some((c) => c.user_id === key.user_id)) continue;
        out.push({
          perk_tier: key.perk_tier,
          perk_expires_at: key.perk_expires_at,
          user_id: key.user_id,
          username: key.username,
          display_name: key.display_name,
          avatar_id: key.avatar_id,
          avatar_hash: key.avatar_hash,
        });
        if (out.length >= limit) break;
      }
    }
    return out;
  }

  searchMessages(chatId: string | null, query: string, limit = 100): SearchHit[] {
    const needle = query.trim().toLowerCase();
    if (!needle) return [];
    const hits: SearchHit[] = [];
    const messages = [...this.store.messages.values()].sort(
      (a, b) => b.created_at - a.created_at || b.seq - a.seq,
    );
    for (const message of messages) {
      if (hits.length >= limit) break;
      if (chatId && message.chat_id !== chatId) continue;
      if (message.deleted || !message.body) continue;
      const index = message.body.toLowerCase().indexOf(needle);
      if (index < 0) continue;
      const start = Math.max(0, index - 40);
      const snippet = message.body.slice(start, Math.min(message.body.length, index + needle.length + 60));
      hits.push({
        message_id: message.id,
        chat_id: message.chat_id,
        chat_title: this.store.chat(message.chat_id)?.title ?? "",
        sender_id: message.sender_id,
        kind: message.kind,
        seq: message.seq,
        created_at: message.created_at,
        snippet,
        thread_root_id: message.thread_root_id ?? null,
      });
    }
    return hits;
  }

  listChatMedia(chatId: string, category: string): MessageView[] {
    const wanted = category === "video_note" ? "video_note" : category;
    return this.messages(chatId).filter(
      (message) => message.media_kind !== null && message.media_kind === wanted,
    );
  }

  chatMediaCounts(chatId: string): MediaCategoryCount[] {
    const counts = new Map<string, number>();
    for (const message of this.messages(chatId)) {
      if (!message.media_kind) continue;
      counts.set(message.media_kind, (counts.get(message.media_kind) ?? 0) + 1);
    }
    return [...counts.entries()].map(([category, count]) => ({ category, count }));
  }

  // -- profile / blocked ---------------------------------------------------

  async setPerk(token: string): Promise<UserDto> {
    const user = await this.api.patch<UserDto>("/api/users/me/perk", { token });
    this.me = user;
    await this.store.setSetting("user", JSON.stringify(user));
    return user;
  }

  async setProfile(displayName: string | null, bio: string | null): Promise<UserDto> {
    const user = await this.api.patch<UserDto>("/api/users/me/profile", {
      display_name: displayName,
      bio,
    });
    this.me = user;
    await this.store.setSetting("user", JSON.stringify(user));
    return user;
  }

  async setReadReceipts(enabled: boolean): Promise<UserDto> {
    const user = await this.api.patch<UserDto>("/api/users/me/profile", {
      read_receipts_enabled: enabled,
    });
    this.me = user;
    await this.store.setSetting("user", JSON.stringify(user));
    return user;
  }

  async listBlockedUsers(): Promise<BlockedUserDto[]> {
    return this.refreshBlockedUsers();
  }

  private async refreshBlockedUsers(): Promise<BlockedUserDto[]> {
    const users = await this.api.get<BlockedUserDto[]>("/api/users/blocked");
    this.store.setBlocked(users);
    return users;
  }

  async blockUser(userId: string): Promise<BlockedUserDto[]> {
    const users = await this.api.post<BlockedUserDto[]>(
      `/api/users/${encodeURIComponent(userId)}/block`,
    );
    this.store.setBlocked(users);
    return users;
  }

  async unblockUser(userId: string): Promise<BlockedUserDto[]> {
    const users = await this.api.delete<BlockedUserDto[]>(
      `/api/users/${encodeURIComponent(userId)}/block`,
    );
    this.store.setBlocked(users);
    return users;
  }

  // -- avatars -------------------------------------------------------------

  private avatarCache = new Map<string, string>();

  async uploadMyAvatar(bytes: Uint8Array): Promise<AvatarUploadResponse> {
    const sanitized = await crypto.sanitizeAvatarPhoto(bytes);
    const payload = sanitized?.bytes ?? bytes;
    const contentType = sanitized?.mime ?? "image/jpeg";
    const result = await this.api.json<AvatarUploadResponse>("/api/users/me/avatar", {
      method: "POST",
      headers: { "Content-Type": contentType },
      body: new Blob([bytesPart(payload)], { type: contentType }),
    });
    const user = this.me;
    if (user) {
      this.me = { ...user, avatar_id: result.avatar_id, avatar_hash: result.avatar_hash };
      await this.store.setSetting("user", JSON.stringify(this.me));
    }
    return result;
  }

  async deleteMyAvatar(): Promise<void> {
    await this.api.delete("/api/users/me/avatar");
    if (this.me) {
      this.me = { ...this.me, avatar_id: null, avatar_hash: null };
      await this.store.setSetting("user", JSON.stringify(this.me));
    }
  }

  async uploadChatAvatar(chatId: string, bytes: Uint8Array): Promise<AvatarUploadResponse> {
    const sanitized = await crypto.sanitizeAvatarPhoto(bytes);
    const payload = sanitized?.bytes ?? bytes;
    const contentType = sanitized?.mime ?? "image/jpeg";
    const result = await this.api.json<AvatarUploadResponse>(
      `/api/chats/${encodeURIComponent(chatId)}/avatar`,
      {
        method: "POST",
        headers: { "Content-Type": contentType },
        body: new Blob([bytesPart(payload)], { type: contentType }),
      },
    );
    const chat = this.store.chat(chatId);
    if (chat) {
      await this.store.saveChat({
        ...chat,
        avatar_id: result.avatar_id,
        avatar_hash: result.avatar_hash,
      });
      this.emitChats();
    }
    return result;
  }

  async deleteChatAvatar(chatId: string): Promise<void> {
    await this.api.delete(`/api/chats/${encodeURIComponent(chatId)}/avatar`);
    const chat = this.store.chat(chatId);
    if (chat) {
      await this.store.saveChat({ ...chat, avatar_id: null, avatar_hash: null });
      this.emitChats();
    }
  }

  async avatarData(avatarId: string, hash: string): Promise<string> {
    const key = `${avatarId}:${hash}`;
    const cached = this.avatarCache.get(key);
    if (cached) return cached;
    const response = await this.api.bytes(`/api/avatars/${encodeURIComponent(avatarId)}`);
    if (!response.ok) throw new Error(tr("engine1938", { v0: response.status }));
    const bytes = new Uint8Array(await response.arrayBuffer());
    const mime = response.headers.get("content-type") ?? "image/jpeg";
    const url = crypto.bytesToDataUrl(bytes, mime);
    this.avatarCache.set(key, url);
    return url;
  }

  // -- settings ------------------------------------------------------------

  getSetting(key: string): string | null {
    return this.store.getSetting(key);
  }

  async setSetting(key: string, value: string): Promise<void> {
    await this.store.setSetting(key, value);
  }

  async engineInfo(): Promise<ProfileInfo> {
    const identity = this.requireIdentity();
    return {
      profile: tr("engine1939"),
      profile_dir: tr("engine1940"),
      server_url: this.api.base,
      username: this.me?.username ?? null,
      user_id: this.me?.id ?? null,
      identity_fingerprint: await crypto.fingerprint(identity.public_b64).catch(() => ""),
    };
  }

  // -- security / 2FA ------------------------------------------------------

  async securityStatus(): Promise<SecurityStatus> {
    return this.api.get<SecurityStatus>("/api/security/status");
  }

  async totpSetup(currentPassword: string): Promise<TotpSetupResponse> {
    return this.api.post<TotpSetupResponse>("/api/security/2fa/setup", {
      current_password: currentPassword,
    });
  }

  async totpEnable(code: string): Promise<TotpEnableResponse> {
    return this.api.post<TotpEnableResponse>("/api/security/2fa/enable", { code: code.trim() });
  }

  async totpDisable(currentPassword: string): Promise<void> {
    await this.api.post("/api/security/2fa/disable", { current_password: currentPassword });
  }

  async regenerateBackupCodes(currentPassword: string): Promise<BackupCodesResponse> {
    return this.api.post<BackupCodesResponse>("/api/security/2fa/backup-codes", {
      current_password: currentPassword,
    });
  }

  private recoveryIdentity(): crypto.ImportedBackup {
    return { device_id: this.deviceId, secret_b64: this.requireIdentity().secret_b64,
      identity_root_secret: this.requireIdentityRoot().secret_b64 };
  }

  private historyKeys(bestEffort = false): crypto.ImportedBackup[] {
    const raw = this.store.getSetting('recovery_history') ?? '[]';
    try {
      const history = JSON.parse(raw);
      if (Array.isArray(history)) return history;
    } catch { /* Only message decryption can proceed without local history. */ }
    if (bestEffort) return [];
    throw new Error(tr('recoveryInvalid'));
  }

  private async saveHistoryKeys(devices: crypto.ImportedBackup[]) {
    await this.store.setSetting('recovery_history', JSON.stringify(devices));
  }

  private async changeRecovery(action: 'rotate' | 'strict' | 'server' | 'delete', currentPassword: string, key: string | null) {
    const token = this.api.token;
    const current = this.recoveryIdentity();
    const originalHistory = this.store.getSetting('recovery_history');
    const checkSession = () => {
      this.lifetime.signal.throwIfAborted();
      if (!token || token !== this.api.token || current.device_id !== this.deviceId ||
          current.secret_b64 !== this.requireIdentity().secret_b64) throw new Error(tr('recoveryInvalid'));
    };
    const devices = uniqueHistory(current, this.historyKeys());
    await validateInstall(crypto, current, devices);
    checkSession();
    const state = await this.api.json<{revision: number; backup_mode: string;
      identity_backup: RecoveryResponseDto['identity_backup']}>('/api/account/recovery-state', { cache: 'no-store' });
    checkSession();
    if (state.identity_backup) devices.push({ device_id: state.identity_backup.device_id,
      secret_b64: state.identity_backup.identity_secret });
    const history = uniqueHistory(current, devices);
    let recovery;
    if (action === 'strict' || action === 'rotate') {
      if (!key) throw new Error(tr('recoveryInvalid'));
      const binding = await this.identityStatus();
      if (binding.identity_pubkey && binding.identity_pubkey !== this.requireIdentityRoot().public_b64) {
        delete current.identity_root_secret;
      }
      recovery = await packRecovery(crypto, key, current, history);
      checkSession();
      if (this.store.getSetting('recovery_history') !== originalHistory) throw new Error(tr('recoveryInvalid'));
      // Persist before the request: the response can be lost after the server
      // removes escrow. This store is scoped to the node and signed-in user.
      if (history.length) await this.saveHistoryKeys(history);
    }
    checkSession();
    const status = await this.api.post<SecurityStatus>('/api/account/recovery-change', {
      revision: state.revision, current_password: currentPassword, action, consent: true, recovery,
    });
    if (action === 'strict') await this.forgetEscrow();
    if (action === 'server') await this.uploadIdentityEscrow();
    return status;
  }

  async createRecoveryKey(currentPassword: string, key: string): Promise<string> {
    await this.changeRecovery('rotate', currentPassword, key);
    return key;
  }

  async deleteRecoveryKey(currentPassword: string): Promise<void> {
    await this.changeRecovery('delete', currentPassword, null);
  }

  async setRecoveryMode(strict: boolean, currentPassword: string, key: string | null, consent: boolean): Promise<SecurityStatus> {
    if (!consent) throw new Error(tr('SecuritySettings933'));
    return this.changeRecovery(strict ? 'strict' : 'server', currentPassword, key);
  }

  private async installIdentity(
    deviceId: string,
    secretB64: string,
    rootSecretB64: string | null = null,
    history?: crypto.ImportedBackup[],
  ): Promise<() => Promise<void>> {
    if (!deviceId.trim() || deviceId.trim() !== deviceId || new TextEncoder().encode(deviceId).length > 128) {
      throw new Error(tr("engine1941"));
    }
    const publicB64 = await crypto.derivePublic(secretB64);
    const root = rootSecretB64 === null ? null : {
      secret_b64: rootSecretB64, public_b64: await crypto.deriveIdentityRootPublic(rootSecretB64),
    };
    this.lifetime.signal.throwIfAborted();
    const previous = { identity: this.identity, deviceId: this.deviceId, identityRoot: this.identityRoot,
      importedDevice: this.importedDevice };
    const snapshot = (...keys: string[]) => Object.fromEntries(keys.map(key => [key, this.store.getSetting(key)]));
    const oldDevice = snapshot("identity_secret", "identity_public", "device_id", "recovery_history");
    const oldRoot = snapshot("identity_root_secret", "identity_root_public");
    const activeToken = this.me ? this.api.token : null;
    const persist = Boolean(activeToken || history);
    // The portable root is in the profile DB. Compensate that separate write
    // and the account transaction together if rebind or finalization fails.
    let rootWritten = false;
    let rebindStarted = false;
    const undo = async () => {
      Object.assign(this, previous);
      await Promise.all([
        persist && this.store.writeSettings(oldDevice),
        rootWritten && this.store.writeSettings(oldRoot),
      ]);
    };
    if (persist) await this.store.writeSettings({
      identity_secret: secretB64, identity_public: publicB64, device_id: deviceId,
      ...(history ? { recovery_history: JSON.stringify(history) } : {}),
    });
    try {
      if (root) {
        await this.store.saveKeyPair(root.secret_b64, root.public_b64);
        rootWritten = true;
      }
      this.lifetime.signal.throwIfAborted();
      if (activeToken) {
        rebindStarted = true;
        await this.rebindCurrentSession(deviceId, publicB64);
        this.lifetime.signal.throwIfAborted();
        this.stopWs();
      }
      this.lockRatchet();
      this.importedDevice = !persist;
      this.identity = { secret_b64: secretB64, public_b64: publicB64 };
      this.deviceId = deviceId;
      if (root) this.identityRoot = root;
      await this.syncRestoredDevice();
      return undo;
    } catch (error) {
      // The server may have committed the rebind before its reply was lost.
      // Never resume the old identity on that session.
      if (rebindStarted && this.api.token === activeToken) {
        this.stopWs();
        try {
          await Promise.all([this.clearSession(), undo()]);
        } finally {
          this.emit({ type: "session_revoked", data: { reason: "rebind_failed" } });
        }
      } else {
        await undo();
      }
      throw error;
    }
  }

  private async syncRestoredDevice(): Promise<void> {
    if (!this.me || !this.api.token) return;
    try {
      await this.ensureDeviceKeyPublished(true);
    } finally {
      this.lifetime.signal.throwIfAborted();
      this.startWs();
      this.catchUp("identity-import");
      await this.redecryptHistory();
    }
  }

  private async rebindCurrentSession(deviceId: string, publicKey: string): Promise<void> {
    await this.api.post("/api/auth/rebind-device", {
      device_id: deviceId,
      device_name: this.deviceName,
      public_key: publicKey,
    });
  }

  async restoreIdentityFromEscrow(): Promise<boolean> {
    const token = this.api.token;
    if (!this.me || !token) return false;
    const backup = await this.api.get<{ device_id: string; identity_secret: string } | null>(
      "/api/account/identity-backup",
    );
    if (!backup || this.api.token !== token || this.lifetime.signal.aborted) return false;
    await this.installIdentity(backup.device_id, backup.identity_secret);
    return true;
  }

  async recoverWithAdminCode(
    username: string,
    code: string,
    newPassword: string,
  ): Promise<RecoveryResultUi> {
    await this.init();
    const result = await this.api.post<RecoveryResponseDto>("/api/auth/recover/admin", {
      username: username.trim(),
      code: code.trim(),
      new_password: newPassword,
      device_name: this.deviceName,
    });
    const backup = result.identity_backup;
    const restored = Boolean(backup);
    const user = await this.finishAuth(result.session, backup ? {
      device_id: backup.device_id, secret_b64: backup.identity_secret,
    } : undefined);
    return { user, strict: result.strict, restored_identity: restored, new_recovery_key: null };
  }

  async recoverWithKey(
    savedKey: string,
    username: string,
    recoveryKey: string,
    newPassword: string,
    secondFactor: string,
  ): Promise<RecoveryResultUi> {
    await this.init();
    const verifier = await crypto.recoveryVerifier(recoveryKey.trim());
    const prepare = (auth: string) => this.api.post<Package & { revision: number; user_id?: string }>('/api/auth/recover/prepare', {
      username: username.trim(), recovery_key_verifier: auth,
    });
    const original = await prepare(verifier);
    const { current, history } = await openRecovery(crypto, recoveryKey.trim(), original);
    const recovery = await packRecovery(crypto, savedKey, current, history);
    if (recovery.auth_verifier === verifier) throw new Error(tr('recoveryInvalid'));
    let session: LoginResponseDto;
    let strict: boolean | undefined;
    try {
      const result = await this.api.post<RecoveryResponseDto>('/api/auth/recover/exchange', {
        username: username.trim(), recovery_key_verifier: verifier, revision: original.revision,
        new_password: newPassword, device_name: this.deviceName, recovery, second_factor: secondFactor,
      });
      if (!result?.session?.token || !result.session.user?.id || !result.session.device_id ||
          typeof result.strict !== "boolean") throw new Error(tr("recoverySwap"));
      session = result.session;
      strict = result.strict;
    } catch (error) {
      // A gateway can return 408 even after the node commits the exchange.
      if (isApiFailure(error) && error.status !== 408 && error.status >= 400 && error.status < 500) throw error;
      const check = await prepare(recovery.auth_verifier).catch(() => null);
      if (check?.wrapped_backup !== recovery.wrapped_backup) throw new Error(tr('recoverySwap'));
      if (original.user_id != null && check.user_id != null && original.user_id !== check.user_id) {
        throw new Error(tr("recoveryCommitted"));
      }
      // Persist before login: its reply can also be lost or request another factor.
      const scope = await pendingKey(this.api.base, username);
      const pending: PendingRecovery = { scope, userId: check.user_id ?? original.user_id, current, history };
      let login: LoginResponseDto | { requires_2fa: true };
      try {
        await this.store.writeSettings({ [scope]: JSON.stringify(pending) });
        login = await this.api.post<LoginResponseDto | { requires_2fa: true }>('/api/auth/login', {
          username: username.trim(), password: newPassword, device_name: this.deviceName,
          no_device: true, // Rebind after validating and committing the local keys.
        });
      } catch {
        throw new Error(tr('recoveryCommitted'));
      }
      if ('requires_2fa' in login) throw new Error(tr('recoveryCommitted2fa'));
      if (pending.userId && login.user?.id !== pending.userId) throw new Error(tr('recoveryCommitted'));
      session = login;
    }
    if (session.user.username?.toLowerCase() !== username.trim().toLowerCase() ||
        (original.user_id && original.user_id !== session.user.id)) throw new Error(tr("recoveryCommitted"));
    const user = await this.finishAuth(session, current, history).catch(() => {
      throw new Error(tr('recoveryCommitted'));
    });
    if (strict === undefined) {
      // An unavailable status cannot establish that the node offers escrow.
      strict = await this.securityStatus().then(status => status.backup_mode === 'strict').catch(() => {
        diag.warn("e2e", "security status unavailable after recovery");
        return true;
      });
    }
    return { user, strict, restored_identity: true, new_recovery_key: null };
  }

  // -- identity backup -----------------------------------------------------

  async exportIdentityBackup(password: string): Promise<string> {
    const identity = this.requireIdentity();
    const root = this.requireIdentityRoot();
    return crypto.exportBackupWithRoot(
      password,
      this.deviceId,
      identity.secret_b64,
      root.secret_b64,
    );
  }

  async importIdentityBackup(backup: string, password: string): Promise<string> {
    const imported = await crypto.importBackup(backup, password);
    await this.installIdentity(imported.device_id, imported.secret_b64, imported.identity_root_secret);
    return imported.device_id;
  }

  // -- stage 4A: portable identity and migration ---------------------------

  async portableIdentityRoot(): Promise<PortableIdentityRoot> {
    await this.init();
    const root = this.requireIdentityRoot();
    return {
      public_key: root.public_b64,
      fingerprint: await crypto.identityRootFingerprint(root.public_b64),
      identity_id: await crypto.identityRootId(root.public_b64),
    };
  }

  async identityStatus(): Promise<IdentityStatus> {
    return this.api.get<IdentityStatus>("/api/account/identity/status");
  }

  private async nodeId(): Promise<string> {
    const node = await this.api.get<{ node_id?: string }>("/api/node/info");
    return String(node.node_id ?? "").trim();
  }

  async bindIdentity(): Promise<IdentityStatus> {
    const me = this.requireMe();
    const nodeId = await this.nodeId();
    if (!nodeId) throw new Error(tr("engine1942"));
    const root = this.requireIdentityRoot();
    const timestamp = nowMs();
    const signature = await crypto.signIdentityBind(
      root.secret_b64,
      me.username,
      nodeId,
      timestamp,
    );
    return this.api.post<IdentityStatus>("/api/account/identity/bind", {
      identity_pubkey: root.public_b64,
      timestamp,
      signature,
    });
  }

  private async ensureIdentityBound(): Promise<void> {
    if (!this.api.token || !this.identityRoot) return;
    const status = await this.identityStatus();
    const bound = (status.identity_pubkey ?? "").trim();
    if (bound) {
      if (bound !== this.identityRoot.public_b64) {
        this.emit({
          type: "log",
          data: { message: tr("engine1943") },
        });
      }
      return;
    }
    await this.bindIdentity();
  }

  private static directChatHandle(chat: ChatView): string | null {
    if (chat.kind !== "direct") return null;
    // Older nodes supplied only the local login as the DM title.
    const username = (chat.peer_username ?? chat.title).trim();
    if (!username) return null;
    const node = (chat.peer_node_id ?? "").trim();
    if (node) {
      return username.includes("@") ? username : `${username}@${node}`;
    }
    return username;
  }

  /** Build the plaintext portable account snapshot; callers encrypt it. */
  async buildAccountSnapshot(): Promise<AccountSnapshotData> {
    await this.init();
    const me = this.me;
    const node = await this.api
      .get<{ node_id?: string }>("/api/node/info")
      .catch(() => null);
    const status = await this.identityStatus();
    const root = this.requireIdentityRoot();
    checkSnapshotRoot(status.identity_pubkey, root.public_b64);
    const identity = this.requireIdentity();
    const deviceId = this.deviceId;
    const chats = this.store.listChats();
    const contacts: SnapshotContact[] = [];
    const snapshotChats: SnapshotChat[] = [];
    const groups: SnapshotGroup[] = [];
    for (const chat of chats) {
      if (chat.kind === "direct") {
        const derived = WebEngine.directChatHandle(chat);
        let canonical = derived ?? "";
        let displayName = chat.title;
        let identityPubkey: string | null = null;
        let nodeUrl: string | null = null;
        if (derived) {
          try {
            const info = await this.resolveFederatedUser(derived);
            canonical = info.canonical_handle;
            if (info.user.display_name.trim()) displayName = info.user.display_name;
            identityPubkey = info.identity_pubkey ?? null;
            if (info.base_url.trim()) nodeUrl = info.base_url;
          } catch {
            /* offline: keep derived handle */
          }
        }
        const accepted = chat.request_state === "none";
        const peerHandle = canonical.trim() ? canonical : null;
        snapshotChats.push({
          chat_id: chat.id,
          kind: chat.kind,
          title: chat.title,
          peer_handle: peerHandle,
          peer_identity_pubkey: identityPubkey,
          accepted,
          local_alias: null,
        });
        if (accepted && peerHandle) {
          contacts.push({
            handle: canonical,
            display_name: displayName,
            identity_pubkey: identityPubkey,
            node_url: nodeUrl,
            local_alias: null,
          });
        }
      } else {
        if (chat.owner_node_id) {
          let ownerNodeUrl = "";
          try {
            const groupStatus = await this.chatFederationStatus(chat.id);
            ownerNodeUrl = groupStatus.owner_node_url ?? "";
          } catch {
            ownerNodeUrl = "";
          }
          groups.push({
            chat_id: chat.id,
            owner_node_id: chat.owner_node_id,
            owner_node_url: ownerNodeUrl,
            title: chat.title,
            key_epoch: 0,
          });
        }
        snapshotChats.push({
          chat_id: chat.id,
          kind: chat.kind,
          title: chat.title,
          peer_handle: null,
          peer_identity_pubkey: null,
          accepted: chat.request_state === "none",
          local_alias: null,
        });
      }
    }
    return {
      version: 1,
      identity_pubkey: root.public_b64,
      identity_root_secret: root.secret_b64,
      old_username: me?.username ?? "",
      old_node_id: node?.node_id?.trim() ?? "",
      old_node_url: this.api.base,
      device_id: deviceId,
      identity_secret: identity.secret_b64,
      migration_seq: Math.max(status.migration_seq ?? 0, 0),
      exported_at: nowMs(),
      contacts,
      chats: snapshotChats,
      groups,
    };
  }

  async exportAccountSnapshot(password: string): Promise<string> {
    const snapshot = await this.buildAccountSnapshot();
    return crypto.encryptAccountSnapshot(password, snapshot as unknown as Record<string, unknown>);
  }

  async exportAccountSnapshotWithRecoveryKey(recoveryKey: string): Promise<string> {
    const snapshot = await this.buildAccountSnapshot();
    return crypto.encryptAccountSnapshotWithRecovery(
      recoveryKey,
      snapshot as unknown as Record<string, unknown>,
    );
  }

  async applyAccountSnapshot(snapshot: AccountSnapshotData): Promise<AccountSnapshotData> {
    this.lifetime.signal.throwIfAborted();
    if (!snapshot.identity_root_secret || !snapshot.identity_root_secret.trim()) {
      throw new Error(tr("engine1944"));
    }
    const rootPublic = await crypto.deriveIdentityRootPublic(snapshot.identity_root_secret);
    this.lifetime.signal.throwIfAborted();
    if (!snapshot.identity_pubkey || !snapshot.identity_pubkey.trim()) {
      snapshot.identity_pubkey = rootPublic;
    } else if (snapshot.identity_pubkey.trim() !== rootPublic) {
      throw new Error(tr("engine1945"));
    }
    if (snapshot.identity_secret?.trim() && snapshot.device_id?.trim()) {
      await this.installIdentity(
        snapshot.device_id,
        snapshot.identity_secret,
        snapshot.identity_root_secret,
      );
    } else {
      await this.store.saveKeyPair(snapshot.identity_root_secret, rootPublic);
      this.identityRoot = { secret_b64: snapshot.identity_root_secret, public_b64: rootPublic };
      await this.syncRestoredDevice();
    }
    if (snapshot.old_username?.trim()) {
      await this.store.setSetting("migration_old_username", snapshot.old_username);
    }
    if (snapshot.old_node_id?.trim()) {
      await this.store.setSetting("migration_old_node_id", snapshot.old_node_id);
    }
    if (snapshot.old_node_url?.trim()) {
      await this.store.setSetting("migration_old_node_url", snapshot.old_node_url);
    }
    await this.store.setSetting("migration_old_migration_seq", String(snapshot.migration_seq ?? 0));
    const hints: MigrationPeerHint[] = [];
    for (const contact of snapshot.contacts ?? []) {
      const handle = contact.handle ?? "";
      const at = handle.lastIndexOf("@");
      if (at < 0) continue;
      const nodeId = handle.slice(at + 1).trim();
      if (!nodeId || hints.some((hint) => hint.node_id === nodeId)) continue;
      hints.push({ node_id: nodeId, base_url: contact.node_url ?? "" });
    }
    for (const group of snapshot.groups ?? []) {
      const nodeId = (group.owner_node_id ?? "").trim();
      if (!nodeId || hints.some((hint) => hint.node_id === nodeId)) continue;
      hints.push({ node_id: nodeId, base_url: group.owner_node_url ?? "" });
    }
    await this.store.setSetting("migration_peer_hints", JSON.stringify(hints));
    return snapshot;
  }

  async importAccountSnapshot(file: string, password: string): Promise<AccountSnapshotData> {
    await this.init();
    const snapshot = (await crypto.decryptAccountSnapshot(file, password)) as unknown as AccountSnapshotData;
    return this.applyAccountSnapshot(snapshot);
  }

  async importAccountSnapshotWithRecoveryKey(
    file: string,
    recoveryKey: string,
  ): Promise<AccountSnapshotData> {
    await this.init();
    const snapshot = (await crypto.decryptAccountSnapshotWithRecovery(
      file,
      recoveryKey,
    )) as unknown as AccountSnapshotData;
    return this.applyAccountSnapshot(snapshot);
  }

  async probeMigrationNode(url: string): Promise<unknown> {
    return this.api.post<unknown>("/api/account/migration/probe-node", { url: url.trim() });
  }

  migrationPeerHints(): MigrationPeerHint[] {
    const raw = this.store.getSetting("migration_peer_hints");
    if (!raw) return [];
    try {
      const parsed = JSON.parse(raw) as MigrationPeerHint[];
      return Array.isArray(parsed) ? parsed : [];
    } catch {
      return [];
    }
  }

  async issueMigrationCert(
    newUsername: string,
    newNodeId: string,
    newNodeUrl: string,
  ): Promise<MigrationCert> {
    const me = this.requireMe();
    const currentNodeId = await this.nodeId();
    if (!currentNodeId) throw new Error(tr("engine1942"));
    const targetUser = newUsername.trim();
    const targetNode = newNodeId.trim();
    if (!targetUser || !targetNode) throw new Error(tr("engine1946"));
    let oldUsername: string;
    let oldNodeId: string;
    let baseSeq: number;
    if (targetNode === currentNodeId) {
      const storedUser = (this.store.getSetting("migration_old_username") ?? "").trim();
      const storedNode = (this.store.getSetting("migration_old_node_id") ?? "").trim();
      const storedSeq =
        parseInt(this.store.getSetting("migration_old_migration_seq") ?? "0", 10) || 0;
      if (!storedUser || !storedNode) {
        throw new Error(
          tr("engine1947"),
        );
      }
      oldUsername = storedUser;
      oldNodeId = storedNode;
      baseSeq = Math.max(storedSeq, 0);
    } else {
      let seq = 0;
      try {
        const status = await this.identityStatus();
        seq = Math.max(status.migration_seq ?? 0, 0);
      } catch {
        seq = 0;
      }
      oldUsername = me.username;
      oldNodeId = currentNodeId;
      baseSeq = seq;
    }
    const root = this.requireIdentityRoot();
    const cert: MigrationCert = {
      version: 1,
      identity_pubkey: root.public_b64,
      old_username: oldUsername,
      old_node_id: oldNodeId,
      new_username: targetUser,
      new_node_id: targetNode,
      new_node_url: newNodeUrl.trim().replace(/\/+$/, ""),
      migration_seq: baseSeq + 1,
      issued_at: nowMs(),
      signature: "",
    };
    const signed = await crypto.signMigrationCert(
      root.secret_b64,
      cert as unknown as Record<string, unknown>,
    );
    return signed as unknown as MigrationCert;
  }

  async migrateOut(cert: MigrationCert): Promise<MigrateOutResponse> {
    return this.api.post<MigrateOutResponse>("/api/account/migrate-out", { cert });
  }

  async migrateIn(cert: MigrationCert, peers: MigrationPeerHint[]): Promise<MigrateInResponse> {
    return this.api.post<MigrateInResponse>("/api/account/migrate-in", { cert, peers });
  }

  async migrateInWithHints(cert: MigrationCert): Promise<MigrateInResponse> {
    return this.migrateIn(cert, this.migrationPeerHints());
  }


  // -- admin / sessions ----------------------------------------------------

  async adminUsers(): Promise<AdminUserDto[]> {
    return this.api.get<AdminUserDto[]>("/api/admin/users");
  }

  async developerFeedbackStatus(): Promise<FeedbackStatus> {
    if (!developerRecipient) return { configured: false, enabled: false };
    const info = await this.api.json<{ policies?: { developer_feedback_enabled?: boolean } }>(
      "/api/node/info", { cache: "no-store" },
    );
    return { configured: true, enabled: developerPolicyEnabled(info.policies) };
  }

  async submitDeveloperFeedback(payload: FeedbackRequest): Promise<void> {
    if (!developerRecipient || !(await this.developerFeedbackStatus()).enabled) throw new Error("feedback_disabled");
    const { publicKey, kid } = developerRecipient;
    const envelope = await crypto.sealDeveloperFeedback(publicKey, kid, JSON.stringify(payload));
    await postDeveloperEnvelope(developerRecipient, envelope);
  }

  /** Works signed out too: the API only adds a bearer token when one exists. */
  async submitFeedback(request: FeedbackRequest): Promise<{ id: string }> {
    return this.api.post<{ id: string }>("/api/feedback", request);
  }

  async adminFeedback(): Promise<FeedbackReportDto[]> {
    return this.api.get<FeedbackReportDto[]>("/api/admin/feedback");
  }

  async adminSetFeedbackStatus(id: string, status: string): Promise<void> {
    await this.api.patch(`/api/admin/feedback/${encodeURIComponent(id)}`, { status });
  }

  async adminIssueRecoveryCode(userId: string): Promise<AdminRecoveryCodeResponse> {
    return this.api.post<AdminRecoveryCodeResponse>(
      `/api/admin/users/${encodeURIComponent(userId)}/recovery-code`,
    );
  }

  async adminRevokeRecoveryCodes(userId: string): Promise<void> {
    await this.api.delete(`/api/admin/users/${encodeURIComponent(userId)}/recovery-code`);
  }

  async adminResetTotp(userId: string): Promise<void> {
    await this.api.delete(`/api/admin/users/${encodeURIComponent(userId)}/2fa`);
  }

  async listSessions(): Promise<SessionInfo[]> {
    return this.api.get<SessionInfo[]>("/api/auth/sessions");
  }

  async revokeSession(sessionId: string): Promise<void> {
    await this.api.delete(`/api/auth/sessions/${encodeURIComponent(sessionId)}`);
  }

  async changePassword(
    currentPassword: string,
    newPassword: string,
    revokeOtherSessions: boolean,
  ): Promise<void> {
    await this.api.post("/api/auth/change-password", {
      current_password: currentPassword,
      new_password: newPassword,
      revoke_other_sessions: revokeOtherSessions,
    });
  }

  async createInvite(
    maxUses: number | null,
    ttlHours: number | null,
    label: string | null,
  ): Promise<InviteCodeInfo> {
    return this.api.post<InviteCodeInfo>("/api/admin/invites", {
      max_uses: maxUses,
      ttl_hours: ttlHours,
      label: label?.trim() || null,
    });
  }

  async listInvites(): Promise<InviteCodeInfo[]> {
    return this.api.get<InviteCodeInfo[]>("/api/admin/invites");
  }

  async revokeInvite(code: string): Promise<void> {
    await this.api.delete(`/api/admin/invites/${encodeURIComponent(code)}`);
  }

  // -- PIN lock ------------------------------------------------------------

  pinStatus(): boolean {
    return this.store.getSetting("pin_hash") !== null;
  }

  async setPin(pin: string): Promise<void> {
    const { salt_b64, hash_b64 } = await crypto.hashPin(pin);
    await this.store.setSetting("pin_salt", salt_b64);
    await this.store.setSetting("pin_hash", hash_b64);
  }

  async verifyPin(pin: string): Promise<boolean> {
    const hash = this.store.getSetting("pin_hash");
    if (!hash) return true;
    const salt = this.store.getSetting("pin_salt") ?? "";
    return crypto.verifyPin(pin, salt, hash);
  }

  async clearPin(pin: string): Promise<boolean> {
    if (!(await this.verifyPin(pin))) return false;
    await this.store.setSetting("pin_hash", null);
    await this.store.setSetting("pin_salt", null);
    return true;
  }

  // -- ice / calls ---------------------------------------------------------

  private iceCache: { config: IceConfigResponse; fetchedAt: number } | null = null;

  async iceConfig(): Promise<IceConfigResponse> {
    if (this.iceCache) {
      const halfTtl = Math.max(this.iceCache.config.ttl_seconds, 60) * 500;
      if (nowMs() - this.iceCache.fetchedAt < halfTtl) return this.iceCache.config;
    }
    try {
      const config = await this.api.get<IceConfigResponse>("/api/calls/ice-config");
      this.iceCache = { config, fetchedAt: nowMs() };
      return config;
    } catch (error) {
      if (this.iceCache) return this.iceCache.config;
      throw error;
    }
  }

  startCall(chatId: string, kind: string, inviteeIds: string[]): void {
    if (inviteeIds.length === 0) throw new Error(tr("engine1948"));
    this.sendClientEvent("start_call", {
      chat_id: chatId,
      kind,
      invitee_ids: inviteeIds,
    });
  }

  acceptCall(callId: string): void {
    const me = this.requireMe();
    if (
      this.currentCall &&
      this.currentCall.call_id !== callId &&
      this.currentCall.participants.some(
        (participant) => participant.user_id === me.id && participant.state === "joined",
      )
    ) {
      this.sendClientEvent("decline_call", { call_id: callId });
      throw new Error(tr("engine1949"));
    }
    this.sendClientEvent("accept_call", { call_id: callId });
  }

  declineCall(callId: string): void {
    this.sendClientEvent("decline_call", { call_id: callId });
    this.forgetCall(callId);
  }

  leaveCall(callId: string): void {
    this.sendClientEvent("leave_call", { call_id: callId });
    this.forgetCall(callId);
  }

  endCall(callId: string): void {
    this.sendClientEvent("end_call", { call_id: callId });
    this.forgetCall(callId);
  }

  setCallMediaState(callId: string, muted: boolean, cameraOn: boolean, screenSharing: boolean): void {
    this.sendClientEvent("set_call_media_state", {
      call_id: callId,
      muted,
      camera_on: cameraOn,
      screen_sharing: screenSharing,
    });
  }

  sendCallSignal(callId: string, toUserId: string, signal: CallSignal): void {
    this.sendClientEvent("call_signal", {
      call_id: callId,
      to_user_id: toUserId,
      signal,
    });
  }

  private forgetCall(callId: string): void {
    if (this.currentCall?.call_id === callId) this.currentCall = null;
  }

  getActiveCall(): CallDto | null {
    return this.currentCall;
  }

  // -- group calls (SFU) ---------------------------------------------------

  async groupCallInfo(chatId: string): Promise<GroupCallInfo> {
    const info = await this.api.get<GroupCallInfo>(`/api/chats/${chatId}/call`);
    return { ...info, requires_frame_e2ee: this.floor(chatId) || info.requires_frame_e2ee };
  }

  callChannel(chatId: string) {
    if (!this.ratchet) throw Error();
    return this.ratchet.callChannel(chatId);
  }

  groupCallJoin(chatId: string, challenge: string): void {
    if (challenge) {
      this.sendClientEvent("group_call_secure_join", { chat_id: chatId, challenge });
      return;
    }
    if (this.floor(chatId)) throw Error();
    this.sendClientEvent("group_call_join", { chat_id: chatId });
  }

  groupCallSdp(chatId: string, sdp: string, kind: string): void {
    this.sendClientEvent("group_call_sdp", { chat_id: chatId, sdp, kind });
  }

  groupCallIce(chatId: string, candidate: string): void {
    this.sendClientEvent("group_call_ice", { chat_id: chatId, candidate });
  }

  groupCallState(
    chatId: string,
    muted: boolean | null,
    cameraOn: boolean | null,
    screenSharing: boolean | null,
    audioLevel: number | null,
  ): void {
    this.sendClientEvent("group_call_state", {
      chat_id: chatId,
      muted,
      camera_on: cameraOn,
      screen_sharing: screenSharing,
      audio_level: audioLevel,
    });
  }

  groupCallLeave(chatId: string): void {
    this.sendClientEvent("group_call_leave", { chat_id: chatId });
  }

  // -- device sync bundle --------------------------------------------------

  async exportSyncBundle(passphrase: string): Promise<void> {
    if (!this.me || !this.api.token) throw new Error(tr("db1896"));
    const payload = {
      version: 1,
      exported_at: nowMs(),
      chats: this.store.listChats(),
      messages: [...this.store.messages.values()],
    };
    const bundle = await crypto.exportSyncBundle(passphrase, JSON.stringify(payload));
    this.lifetime.signal.throwIfAborted();
    await this.api.post("/api/sync/history-bundle", { bundle, target_device_id: null });
  }

  async importSyncBundle(passphrase: string): Promise<number> {
    const bundle = await this.api.get<{ id: string; bundle: string } | null>("/api/sync/history-bundle");
    if (!bundle) throw new Error(tr("engine1950"));
    const json = await crypto.importSyncBundle(bundle.bundle, passphrase);
    const payload = JSON.parse(json) as { chats?: ChatView[]; messages?: StoredMessage[] };
    for (const chat of payload.chats ?? []) await this.store.saveChat(chat);
    let imported = 0;
    for (const message of payload.messages ?? []) {
      const existing = this.store.message(message.id);
      if (existing?.body && !message.body) continue;
      await this.store.upsertMessage(message);
      imported += 1;
    }
    this.emitChats();
    return imported;
  }

  // -- files ---------------------------------------------------------------

  async exportCachedMedia(messageId: string, suggestedName: string): Promise<string> {
    const record = await this.store.getMedia(messageId);
    const message = this.store.message(messageId);
    if (!record) {
      throw new Error(
        message?.media_state === "expired"
          ? tr("engine1951")
          : tr("engine1952"),
      );
    }
    const name = suggestedName.trim() || message?.media_name || `file-${messageId.slice(0, 8)}`;
    const url = URL.createObjectURL(record.blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = name;
    anchor.rel = "noopener";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(() => URL.revokeObjectURL(url), 30_000);
    return name;
  }

  /**
   * Pull one attachment into IndexedDB and keep it there. The card only offers
   * «Открыть» after this resolves, and every later tap reads the local blob, so
   * the relay is contacted exactly once per device.
   */
  async downloadFile(messageId: string): Promise<DownloadedFile> {
    const message = this.store.message(messageId);
    if (!message) throw new Error(tr("App43"));
    const total = message.media_size ?? 0;
    if (message.file_downloaded) {
      const cached = await this.store.getMedia(messageId);
      if (cached) {
        const file = this.downloadedFileOf(message, cached.size, cached.mime);
        this.emitFileProgress(messageId, message.chat_id, "ready", cached.size, cached.size, file.file_name);
        return file;
      }
    }
    if (message.media_state === "expired") {
      throw new Error(tr("MessageBubble800"));
    }
    const mediaId = message.media_id;
    if (!mediaId) throw new Error(tr("engine1953"));
    if (this.store.downloadAborts.has(messageId)) throw new Error(tr("engine1954"));

    const controller = new AbortController();
    this.store.downloadAborts.set(messageId, controller);
    let received = 0;
    let reported = -1;
    let reportedAt = 0;
    const report = (value: number, expected: number, force = false) => {
      const now = Date.now();
      const percent = expected > 0 ? Math.min(100, Math.floor((value / expected) * 100)) : -1;
      if (!force && now - reportedAt < 100 && percent === reported) return;
      reported = percent;
      reportedAt = now;
      this.emitFileProgress(messageId, message.chat_id, "downloading", value, expected || total);
    };

    try {
      const payload = await this.openMediaPayload(message);
      report(0, total, true);
      const raw = await this.streamBlob(
        mediaId,
        controller.signal,
        (value, expected) => {
          received = value;
          report(value, expected);
        },
      );
      received = raw.length;
      this.emitFileProgress(messageId, message.chat_id, "decrypting", raw.length, raw.length || total);

      let bytes = raw;
      if (payload) {
        if (!payload.media_key_b64 || !payload.media_nonce_b64) {
          throw new Error(tr("engine1955"));
        }
        bytes = await crypto.decryptMedia(raw, payload.media_key_b64, payload.media_nonce_b64);
        if (payload.media_plaintext_sha256) {
          const digest = await crypto.sha256(bytes);
          if (digest !== payload.media_plaintext_sha256) {
            throw new Error(tr("engine1956"));
          }
        }
      }

      const mime = resolveMediaMime({
        declared: payload?.media_mime ?? message.media_mime,
        filename: payload?.media_file_name ?? message.media_name,
        kind: "file",
        bytes,
      });
      const blob = new Blob([bytesPart(bytes)], { type: mime });
      const updated = await this.store.finishDownload(message, {
        media_state: "local",
        media_mime: mime,
        media_size: bytes.length,
        media_name: payload?.media_file_name ?? message.media_name,
        decrypt_error: null,
        file_downloaded: true,
        file_saved_name:
          message.file_saved_name ?? payload?.media_file_name ?? message.media_name ?? `file-${messageId.slice(0, 8)}`,
      }, { message_id: messageId, media_id: mediaId, mime, size: bytes.length, blob }, controller.signal);
      if (!updated) throw new Error(tr("engine1957"));
      await this.api.post(`/api/media/${encodeURIComponent(mediaId)}/delivered`).catch(() => undefined);
      this.emitStorage();
      const file = this.downloadedFileOf(updated, bytes.length, mime);
      this.emitFileProgress(messageId, message.chat_id, "ready", bytes.length, bytes.length, file.file_name);
      return file;
    } catch (error) {
      if (controller.signal.aborted) {
        this.emitFileProgress(messageId, message.chat_id, "cancelled", received, total);
        throw new Error(tr("engine1957"));
      }
      const text = errorText(error);
      if (/404|истёк/i.test(text)) {
        await this.store.finishDownload(message, { media_state: "expired" }, undefined, controller.signal);
      }
      diag.warn("media", "file download failed", { message_id: messageId, error: text });
      this.emitFileProgress(messageId, message.chat_id, "failed", received, total, null, text);
      throw error;
    } finally {
      this.store.downloadAborts.delete(messageId);
    }
  }

  cancelFileDownload(messageId: string): void {
    this.store.downloadAborts.get(messageId)?.abort();
  }

  /** Opens the local copy only; a missing blob never triggers a new download. */
  async openDownloadedFile(messageId: string): Promise<void> {
    const record = await this.store.getMedia(messageId);
    const message = this.store.message(messageId);
    if (!record) {
      throw new Error(
        message?.media_state === "expired"
          ? tr("engine1958")
          : tr("engine1959"),
      );
    }
    const url = URL.createObjectURL(record.blob);
    const opened = window.open(url, "_blank", "noopener");
    if (!opened) {
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.target = "_blank";
      anchor.rel = "noopener";
      anchor.download = this.fileSavedName(message);
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
    }
    setTimeout(() => URL.revokeObjectURL(url), 60_000);
  }

  /** Browsers cannot reveal a folder: «Открыть папку» becomes «Сохранить» on the web. */
  async revealDownloadedFile(messageId: string): Promise<void> {
    await this.saveDownloadedFile(messageId);
  }

  async saveDownloadedFile(messageId: string): Promise<void> {
    const record = await this.store.getMedia(messageId);
    const message = this.store.message(messageId);
    if (!record) throw new Error(tr("engine1959"));
    const name = this.fileSavedName(message);
    const url = URL.createObjectURL(record.blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = name;
    anchor.rel = "noopener";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(() => URL.revokeObjectURL(url), 30_000);
  }

  /** «В Файлы»/«Поделиться»: the system sheet when it accepts files, else a save. */
  async shareDownloadedFile(messageId: string): Promise<void> {
    const record = await this.store.getMedia(messageId);
    const message = this.store.message(messageId);
    if (!record) throw new Error(tr("engine1959"));
    const name = this.fileSavedName(message);
    if (typeof navigator !== "undefined" && typeof navigator.share === "function") {
      try {
        const file = new File([record.blob], name, { type: record.mime || "application/octet-stream" });
        if (!navigator.canShare || navigator.canShare({ files: [file] })) {
          await navigator.share({ files: [file], title: name });
          return;
        }
      } catch (error) {
        // The user closed the sheet or the platform refused the file: fall back
        // to a plain save so the button is never a dead end.
        diag.warn("media", "file share failed", { message_id: messageId, error: errorText(error) });
      }
    }
    await this.saveDownloadedFile(messageId);
  }

  private fileSavedName(message: StoredMessage | null | undefined): string {
    if (!message) return "file";
    return (
      message.file_saved_name ??
      message.media_name ??
      `file-${message.id.slice(0, 8)}`
    );
  }

  private downloadedFileOf(
    message: StoredMessage,
    size: number,
    mime: string,
  ): DownloadedFile {
    return {
      message_id: message.id,
      chat_id: message.chat_id,
      path: "",
      file_name: this.fileSavedName(message),
      size_bytes: size,
      mime,
      created_at: Date.now(),
    };
  }

  private emitFileProgress(
    messageId: string,
    chatId: string,
    stage: FileDownloadStage,
    received: number,
    total: number,
    savedName?: string | null,
    error?: string | null,
  ): void {
    this.emit({
      type: "file_download_progress",
      data: {
        message_id: messageId,
        chat_id: chatId,
        stage,
        received,
        total,
        saved_name: savedName ?? null,
        error: error ?? null,
      },
    });
  }

  /** Stream a relay blob so the bar moves with real bytes, not guesses. */
  private async streamBlob(
    mediaId: string,
    signal: AbortSignal,
    onProgress: (received: number, total: number) => void,
  ): Promise<Uint8Array> {
    const path = `/api/media/${encodeURIComponent(mediaId)}`;
    let response: Response;
    try {
      response = await this.api.stream(path, signal);
    } catch (error) {
      if (signal.aborted) throw new Error(tr("engine1957"));
      throw error;
    }
    if (response.status === 404) throw new Error(tr("MessageBubble800"));
    if (!response.ok) throw new Error(tr("engine1960", { v0: response.status }));
    const declared = Number(response.headers.get("Content-Length") ?? 0);
    const reader = response.body?.getReader();
    const parts: Uint8Array[] = [];
    let received = 0;
    if (reader) {
      for (;;) {
        let chunk: ReadableStreamReadResult<Uint8Array>;
        try {
          chunk = await reader.read();
        } catch (error) {
          if (signal.aborted) throw new Error(tr("engine1957"));
          throw error;
        }
        if (chunk.done) break;
        const value = chunk.value;
        if (value && value.length > 0) {
          parts.push(value);
          received += value.length;
          onProgress(received, declared);
        }
      }
    } else {
      const all = new Uint8Array(await response.arrayBuffer());
      parts.push(all);
      received = all.length;
      onProgress(received, declared);
    }
    const bytes = new Uint8Array(received);
    let offset = 0;
    for (const part of parts) {
      bytes.set(part, offset);
      offset += part.length;
    }
    return bytes;
  }

  // -- web push ------------------------------------------------------------

  async vapidPublicKey(): Promise<{ public_key: string; enabled: boolean }> {
    return this.api.get<{ public_key: string; enabled: boolean }>("/api/push/vapid-public-key");
  }

  async subscribeWebPush(subscription: {
    endpoint: string;
    p256dh: string;
    auth: string;
  }): Promise<{ id: string }> {
    return this.api.post<{ id: string }>("/api/push/web-subscribe", subscription);
  }

  async unsubscribeWebPush(): Promise<void> {
    await this.api.delete("/api/push/web-subscribe");
  }

  // -- updates (PWA: served assets refresh themselves) ----------------------

  currentPlatform(): string {
    return "web";
  }

  appVersion(): string {
    return APP_VERSION;
  }

  async checkUpdate(): Promise<ReleaseInfo | null> {
    return null;
  }
}

/** Normalise an invite URL, deep link or bare code to the canonical code. */
export function extractInviteCode(input: string): string {
  const value = input.trim();
  if (!value) return "";
  const deep = /^(?:svyaz|messeger):\/\/invite\/([A-Za-z0-9]+)/i.exec(value);
  if (deep) return deep[1].toUpperCase();
  const url = /\/invite\/([A-Za-z0-9]+)/i.exec(value);
  if (url) return url[1].toUpperCase();
  return value.replace(/[^A-Za-z0-9]/g, "").toUpperCase();
}
