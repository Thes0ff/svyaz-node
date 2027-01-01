import { t as tr } from "../i18n.ts";
// IndexedDB persistence for the browser build.
//
// The native client keeps SQLite; the PWA keeps the same logical rows in
// IndexedDB so a tab reload (or a PWA cold start) restores chats, decrypted
// message previews, settings and the E2E identity. Blobs live in their own
// object store so they can be evicted without touching message history.

import type {
  BlockedUserDto,
  ChatView,
  MessageView,
  PresenceStatus,
  StorageStats,
  KindUsage,
  ChatUsage,
} from "../types";
import type { ChatDto } from "./api";
import { sortChats } from "../chatSort";
import { historyCursor, markDeletedForMe, putHistoryMessage } from "./historyCursor";
import { mergePeerPresenceState } from "../presence";

import { pageBridge } from "../nodeSetup";
const DB_NAME = "svyaz-node-web" + pageBridge;
const DB_VERSION = 3;

const STORE_KV = "kv";
const STORE_CHATS = "chats";
const STORE_MESSAGES = "messages";
const STORE_MEDIA = "media";
const STORE_PREVIEWS = "previews";
const STORE_BLOCKED = "blocked";
const STORE_UPLOADS = "uploads";

export interface StoredMedia {
  message_id: string;
  media_id: string;
  mime: string;
  size: number;
  blob: Blob;
}

/** Stage 2D: decrypted ≈320 px thumbnail. Kept out of `media` on purpose —
 * clearing the media cache must leave a lightweight placeholder behind. */
export interface StoredPreview {
  message_id: string;
  preview_media_id: string;
  mime: string;
  size: number;
  blob: Blob;
}

export interface StoredMessage extends MessageView {
  /** Raw envelope, kept for a later deferred download without refetching history. */
  e2e_json?: string | null;
}

/** One resumable chunked upload, kept so a reload continues from stored frames. */
export interface StoredUpload {
  message_id: string;
  chat_id: string;
  upload_id: string | null;
  kind: string;
  mime: string;
  filename: string;
  duration_ms: number | null;
  width: number | null;
  height: number | null;
  caption: string | null;
  reply_to_message_id?: string | null;
  forwarded_from: string | null;
  /** Stage 2D encrypted preview uploaded beside the original. */
  preview_media_id: string | null;
  /** Channel post id when this upload is a comment attachment. */
  thread_root_id: string | null;
  plaintext_sha256: string;
  container_sha256: string;
  container_blake3: string;
  plaintext_size: number;
  local_media_id: string;
  ranges: Array<{ start: number; end: number }>;
  envelope: unknown;
  container: Blob;
  state: "uploading" | "paused" | "failed";
  attempts: number;
  created_at: number;
}

function request<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error("IndexedDB error"));
  });
}

function transaction(done: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    done.oncomplete = () => resolve();
    done.onerror = () => reject(done.error ?? new Error("IndexedDB transaction failed"));
    done.onabort = () => reject(done.error ?? new Error("IndexedDB transaction aborted"));
  });
}

function openDatabase(name: string): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open(name, DB_VERSION);
    open.onupgradeneeded = () => {
      const db = open.result;
      if (!db.objectStoreNames.contains(STORE_KV)) db.createObjectStore(STORE_KV);
      if (!db.objectStoreNames.contains(STORE_CHATS)) db.createObjectStore(STORE_CHATS, { keyPath: "id" });
      if (!db.objectStoreNames.contains(STORE_MESSAGES)) {
        const store = db.createObjectStore(STORE_MESSAGES, { keyPath: "id" });
        store.createIndex("chat_id", "chat_id", { unique: false });
      }
      if (!db.objectStoreNames.contains(STORE_MEDIA)) {
        db.createObjectStore(STORE_MEDIA, { keyPath: "message_id" });
      }
      if (!db.objectStoreNames.contains(STORE_PREVIEWS)) {
        db.createObjectStore(STORE_PREVIEWS, { keyPath: "message_id" });
      }
      if (!db.objectStoreNames.contains(STORE_BLOCKED)) {
        db.createObjectStore(STORE_BLOCKED, { keyPath: "user_id" });
      }
      if (!db.objectStoreNames.contains(STORE_UPLOADS)) {
        db.createObjectStore(STORE_UPLOADS, { keyPath: "message_id" });
      }
    };
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error ?? new Error("cannot open IndexedDB"));
  });
}

/** Preview line shown in the chat list, mirroring the native SQL CASE. */
export function previewOf(message: StoredMessage | undefined): string | null {
  if (!message || message.deleted) return null;
  if (message.status === "failed") return tr("db1894");
  if (message.decrypt_error) return tr("db1895");
  if (message.kind === "call") return tr("chatMenu115");
  if (message.body && message.body !== "") return message.body;
  if (message.media_id) return message.encrypted ? tr("chatMenu116") : tr("chatMenu120");
  return message.encrypted ? tr("chatMenu118") : null;
}

export class WebStore {
  private history?: IDBDatabase;
  private profile!: IDBDatabase;

  private get db(): IDBDatabase {
    if (!this.history) throw new Error(tr("db1896"));
    return this.history;
  }

  readonly downloadAborts = new Map<string, AbortController>();
  readonly previewAborts = new Map<string, AbortController>();

  readonly chats = new Map<string, ChatView>();
  readonly messages = new Map<string, StoredMessage>();
  readonly settings = new Map<string, string>();
  readonly blocked = new Map<string, BlockedUserDto>();

  async init(): Promise<void> {
    // Legacy databases can contain several owners. Only read profile settings.
    this.profile = await openDatabase(DB_NAME);
    await this.loadSettings(this.profile);
  }

  async openHistory(name: string): Promise<void> {
    if (this.history) throw new Error(tr("db1897"));
    const db = await openDatabase(name);
    this.history = db;
    const [chats, messages, blocked] = await Promise.all([
      request(this.db.transaction(STORE_CHATS).objectStore(STORE_CHATS).getAll()),
      request(this.db.transaction(STORE_MESSAGES).objectStore(STORE_MESSAGES).getAll()),
      request(this.db.transaction(STORE_BLOCKED).objectStore(STORE_BLOCKED).getAll()),
    ]);
    await this.loadSettings(db);
    for (const chat of chats as ChatView[]) this.chats.set(chat.id, chat);
    for (const message of messages as StoredMessage[]) this.messages.set(message.id, message);
    for (const user of blocked as BlockedUserDto[]) this.blocked.set(user.user_id, user);
  }

  private scoped(key: string): boolean {
    return /^(v3:|hidden_chat:|history_cursor:|deleted_cursor:|escrow_|recovery_history$|user$|identity_secret$|identity_public$|device_id$)/.test(key);
  }

  private async loadSettings(db: IDBDatabase): Promise<void> {
    const settings = await request(db.transaction(STORE_KV).objectStore(STORE_KV).getAllKeys());
    for (const key of settings as IDBValidKey[]) {
      if (this.scoped(String(key)) !== (db === this.history) || key === "token") continue;
      const value = await request(
        db.transaction(STORE_KV).objectStore(STORE_KV).get(key),
      );
      if (typeof value === "string") this.settings.set(String(key), value);
    }
  }

  // -- key/value ----------------------------------------------------------

  getSetting(key: string): string | null {
    return this.settings.get(key) ?? null;
  }

  // Another tab can have signed a cutover since this tab loaded its settings.
  async hasRatchetFloor(chatId: string): Promise<boolean> {
    const key = `v3:${chatId}`;
    const stored = await request(this.db.transaction(STORE_KV).objectStore(STORE_KV).get(key));
    if (stored === "1") this.settings.set(key, stored);
    return stored === "1";
  }

  async legacyDevice(): Promise<[string | null, string | null, string | null]> {
    const kv = this.profile.transaction(STORE_KV).objectStore(STORE_KV);
    const read = async (key: string) => (await request(kv.get(key))) ?? null;
    return Promise.all([read("identity_secret"), read("identity_public"), read("device_id")]);
  }

  async saveKeyPair(secret: string, publicKey: string, deviceId?: string): Promise<void> {
    const entries = deviceId === undefined
      ? [["identity_root_secret", secret], ["identity_root_public", publicKey]]
      : [["identity_secret", secret], ["identity_public", publicKey], ["device_id", deviceId]];
    await this.writeSettings(Object.fromEntries(entries));
  }

  /** Only publish the new values to readers once the whole batch has committed. */
  async writeSettings(entries: Record<string, string | null>): Promise<void> {
    const keys = Object.keys(entries);
    if (!keys.length) return;
    const scoped = this.scoped(keys[0]);
    if (keys.some(key => this.scoped(key) !== scoped)) throw new Error(tr("db1896"));
    const db = scoped ? this.db : this.profile;
    const tx = db.transaction(STORE_KV, "readwrite");
    const kv = tx.objectStore(STORE_KV);
    try {
      for (const [key, value] of Object.entries(entries)) {
        if (value === null) kv.delete(key);
        else kv.put(value, key);
      }
    } catch (error) {
      tx.abort();
      throw error;
    }
    await transaction(tx);
    if (scoped && this.history !== db) return;
    for (const [key, value] of Object.entries(entries)) {
      if (value === null) this.settings.delete(key);
      else this.settings.set(key, value);
    }
  }

  async setSetting(key: string, value: string | null): Promise<void> {
    const db = this.scoped(key) ? this.db : this.profile;
    if (value === null) {
      this.settings.delete(key);
      const tx = db.transaction(STORE_KV, "readwrite");
      tx.objectStore(STORE_KV).delete(key);
      await transaction(tx);
      return;
    }
    this.settings.set(key, value);
    const tx = db.transaction(STORE_KV, "readwrite");
    tx.objectStore(STORE_KV).put(value, key);
    await transaction(tx);
  }

  // -- chats --------------------------------------------------------------

  /** Merge a server snapshot without dropping local-only flags. */
  async upsertChat(dto: ChatDto): Promise<ChatView> {
    const existing = this.chats.get(dto.id);
    // A list_chats/sync snapshot may be older than a live presence event that
    // landed while the HTTP response was in flight. Never let it resurrect a
    // stale “был(а) в сети … назад”.
    const presence = mergePeerPresenceState(
      existing
        ? {
            online: existing.peer_online,
            status: existing.peer_presence_status,
            lastSeenAt: existing.peer_last_seen_at,
          }
        : undefined,
      dto.peer_online ?? false,
      dto.peer_last_seen_at ?? null,
      dto.peer_presence_status,
    );
    const isOfficial = dto.is_official ?? existing?.is_official ?? false;
    // A higher server boundary means another device cleared history; the rows
    // at or below it must disappear in the same commit.
    const clearedBoundary = Math.max(
      existing?.cleared_before_seq ?? 0,
      dto.cleared_before_seq ?? 0,
    );
    // A snapshot has no preview sequence. After a wipe only a surviving
    // local message can establish the next preview, even on a stale reply.
    const emptyAfterClear = clearedBoundary > 0 && !existing?.last_message_at;
    const view: ChatView = {
      id: dto.id,
      kind: dto.kind,
      title: dto.title,
      peer_id: dto.peer_id ?? null,
      peer_username: dto.peer_username ?? existing?.peer_username ?? null,
      peer_node_id: dto.peer_node_id ?? existing?.peer_node_id ?? null,
      peer_node_name: dto.peer_node_name ?? existing?.peer_node_name ?? null,
      owner_node_id: dto.owner_node_id ?? existing?.owner_node_id ?? null,
      owner_node_name: dto.owner_node_name ?? existing?.owner_node_name ?? null,
      last_message: emptyAfterClear ? null : existing?.last_message ?? dto.last_message ?? null,
      last_message_sender_id: emptyAfterClear ? null :
        existing?.last_message_sender_id ??
        (existing?.last_message ? null : (dto.last_message_sender_id ?? null)),
      last_message_at: emptyAfterClear ? 0 : Math.max(existing?.last_message_at ?? 0, dto.last_message_at ?? 0),
      unread: dto.unread ?? 0,
      last_seq: Math.max(existing?.last_seq ?? 0, dto.last_read_seq ?? 0, clearedBoundary),
      role: dto.role ?? "member",
      peer_online: presence.online,
      peer_presence_status: presence.status,
      peer_last_seen_at: presence.lastSeenAt,
      pinned_message_id: dto.pinned_message_id ?? existing?.pinned_message_id ?? null,
      avatar_id: dto.avatar_id ?? null,
      avatar_hash: dto.avatar_hash ?? null,
      description: dto.description ?? null,
      peer_read_seq: Math.max(existing?.peer_read_seq ?? 0, dto.peer_read_seq ?? 0),
      is_pinned_chat: existing?.is_pinned_chat ?? false,
      // The official channel can never be archived; heal a stale local flag.
      is_archived: isOfficial ? false : (existing?.is_archived ?? false),
      marked_unread: existing?.marked_unread ?? false,
      cleared_before_seq: clearedBoundary,
      disappear_ttl_secs: existing?.disappear_ttl_secs ?? 0,
      muted: existing?.muted ?? false,
      draft: existing?.draft ?? null,
      is_channel: dto.is_channel ?? existing?.is_channel ?? false,
      comments_enabled: dto.comments_enabled ?? existing?.comments_enabled ?? false,
      is_official: isOfficial,
      request_state: (dto.request_state as ChatView["request_state"]) ?? existing?.request_state ?? "none",
    };
    if (clearedBoundary > (existing?.cleared_before_seq ?? 0)) {
      return this.commitClear(view);
    }
    this.chats.set(view.id, view);
    await this.put(STORE_CHATS, view);
    return view;
  }

  async saveChat(chat: ChatView): Promise<void> {
    this.chats.set(chat.id, chat);
    await this.put(STORE_CHATS, chat);
  }

  /**
   * Stage 4A: a verified `ContactMigrated` moved a direct peer to a new home
   * node. Keep the local chat id and history, only refresh the badge and the
   * display title when it still looked like the old handle.
   */
  async applyContactMigrated(
    chatId: string,
    newNodeId: string,
    newNodeName: string,
    newTitle: string,
    oldHandle: string,
    oldUsername: string,
  ): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat || chat.kind !== "direct") return;
    const title =
      chat.title === oldHandle || chat.title === oldUsername || chat.title === ""
        ? newTitle
        : chat.title;
    const updated: ChatView = {
      ...chat,
      peer_node_id: newNodeId,
      peer_username: newTitle,
      peer_node_name: newNodeName !== "" ? newNodeName : chat.peer_node_name,
      title,
    };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  async removeChat(chatId: string): Promise<void> {
    this.chats.delete(chatId);
    const ids = [...this.messages.values()]
      .filter((message) => message.chat_id === chatId)
      .map((message) => message.id);
    for (const id of ids) this.forgetMessage(id);
    const tx = this.db.transaction(
      [STORE_CHATS, STORE_MESSAGES, STORE_MEDIA, STORE_PREVIEWS, STORE_KV],
      "readwrite",
    );
    tx.objectStore(STORE_CHATS).delete(chatId);
    tx.objectStore(STORE_KV).delete(`history_cursor:${chatId}`);
    this.settings.delete(`history_cursor:${chatId}`);
    for (const id of ids) {
      tx.objectStore(STORE_MESSAGES).delete(id);
      tx.objectStore(STORE_MEDIA).delete(id);
      tx.objectStore(STORE_PREVIEWS).delete(id);
    }
    await transaction(tx);
  }

  listChats(): ChatView[] {
    // Official channel above “Избранное”, then user pins, then recency. A chat
    // deleted locally stays hidden until it gets a message or is opened again.
    return sortChats([...this.chats.values()].filter((chat) => !this.isChatHidden(chat.id)));
  }

  /** Local “Удалить чат” flag, kept in the KV store so it survives reloads. */
  isChatHidden(chatId: string): boolean {
    return this.settings.get(`hidden_chat:${chatId}`) === "1";
  }

  async setChatHidden(chatId: string, hidden: boolean): Promise<void> {
    await this.setSetting(`hidden_chat:${chatId}`, hidden ? "1" : null);
  }

  chat(chatId: string): ChatView | null {
    return this.chats.get(chatId) ?? null;
  }

  // -- messages -----------------------------------------------------------

  async upsertMessage(message: StoredMessage): Promise<StoredMessage | null> {
    const existing = this.messages.get(message.id);
    const merged: StoredMessage = {
      ...message,
      is_mine: message.is_mine,
      body: message.body ?? existing?.body ?? null,
      media_id: message.media_id ?? existing?.media_id ?? null,
      media_kind: message.media_kind ?? existing?.media_kind ?? null,
      album_id: message.album_id ?? existing?.album_id ?? null,
      media_width: message.media_width ?? existing?.media_width ?? null,
      media_height: message.media_height ?? existing?.media_height ?? null,
      media_mime: message.media_mime ?? existing?.media_mime ?? null,
      media_size: message.media_size ?? existing?.media_size ?? null,
      media_duration_ms: message.media_duration_ms ?? existing?.media_duration_ms ?? null,
      media_name: message.media_name ?? existing?.media_name ?? null,
      media_protected: message.media_protected || (existing?.media_protected ?? false),
      // A fresh plaintext (late key, escrow re-decrypt) always clears the old
      // error; a repeated undecryptable relay copy never hides a stored body.
      decrypt_error:
        message.body !== null
          ? (message.decrypt_error ?? null)
          : existing?.body
            ? null
            : (message.decrypt_error ?? existing?.decrypt_error ?? null),
      status: message.status === "sending" && existing?.status === "sent" ? "sent" : message.status,
      seq: Math.max(message.seq, existing?.seq ?? 0),
      e2e_json: message.e2e_json ?? existing?.e2e_json ?? null,
      thread_root_id: message.thread_root_id ?? existing?.thread_root_id ?? null,
      comments_count: Math.max(message.comments_count ?? 0, existing?.comments_count ?? 0),
      views_count: Math.max(message.views_count ?? 0, existing?.views_count ?? 0),
    };
    const db = this.db;
    const tx = db.transaction([STORE_KV, STORE_MESSAGES], "readwrite");
    const [saved] = await Promise.all([
      putHistoryMessage(tx.objectStore(STORE_KV), tx.objectStore(STORE_MESSAGES), merged),
      transaction(tx),
    ]);
    if (!saved || db !== this.history) return null;
    this.messages.set(merged.id, merged);
    const chat = this.chats.get(merged.chat_id);
    if (chat) {
      // Only root feed posts change the chat preview; comments belong to a
      // thread and must not leak into the sidebar.
      const preview = merged.thread_root_id ? null : previewOf(merged);
      if (preview !== null && merged.created_at >= chat.last_message_at) {
        const updated: ChatView = {
          ...chat,
          last_message: preview,
          last_message_sender_id: merged.sender_id,
          last_message_at: merged.created_at,
          last_seq: Math.max(chat.last_seq, merged.seq),
          marked_unread: false,
        };
        this.chats.set(updated.id, updated);
        await this.put(STORE_CHATS, updated);
        if (this.isChatHidden(updated.id)) await this.setChatHidden(updated.id, false);
      } else if (merged.seq > chat.last_seq) {
        const updated = { ...chat, last_seq: merged.seq };
        this.chats.set(updated.id, updated);
        await this.put(STORE_CHATS, updated);
      }
    }
    return merged;
  }

  message(messageId: string): StoredMessage | null {
    return this.messages.get(messageId) ?? null;
  }

  messagesFor(chatId: string): StoredMessage[] {
    return [...this.messages.values()]
      .filter((message) => message.chat_id === chatId)
      .sort((a, b) => a.created_at - b.created_at || a.seq - b.seq);
  }

  lastSeq(chatId: string): number {
    let max = this.chats.get(chatId)?.cleared_before_seq ?? 0;
    for (const message of this.messages.values()) {
      if (message.chat_id === chatId) max = Math.max(max, message.seq);
    }
    return max;
  }

  /**
   * “Очистить историю”: drop every local row but keep the chat itself. The
   * last sequence seen becomes `cleared_before_seq`, so the catch-up asks for
   * `after_seq` past it and the cleared history never comes back. Returns the
   * boundary so the caller can mirror it to the account's other devices.
   */
  async clearChatHistory(chatId: string): Promise<number> {
    const chat = this.chats.get(chatId);
    if (!chat) return this.lastSeq(chatId);
    const updated = await this.commitClear({ ...chat, unread: 0, marked_unread: false }, true);
    return updated.cleared_before_seq;
  }

  /**
   * Apply another device's higher clear boundary. Monotonic: a stale snapshot
   * cannot roll it back, and messages newer than the boundary survive.
   */
  async applyClearedBoundary(chatId: string, boundary: number): Promise<boolean> {
    const chat = this.chats.get(chatId);
    if (!chat) return false;
    const target = Math.max(chat.cleared_before_seq ?? 0, boundary);
    if (target <= (chat.cleared_before_seq ?? 0)) return false;
    const updated: ChatView = {
      ...chat,
      unread: 0,
      marked_unread: false,
      cleared_before_seq: target,
      last_seq: Math.max(chat.last_seq, target),
    };
    await this.commitClear(updated);
    return true;
  }

  private async commitClear(chat: ChatView, all = false): Promise<ChatView> {
    const db = this.db;
    const tx = db.transaction(
      [STORE_CHATS, STORE_MESSAGES, STORE_MEDIA, STORE_PREVIEWS, STORE_UPLOADS], "readwrite",
    );
    const messages = tx.objectStore(STORE_MESSAGES);
    const chats = tx.objectStore(STORE_CHATS);
    const uploads = tx.objectStore(STORE_UPLOADS);
    const [persisted, rows, pending] = await Promise.all([
      request<ChatView | undefined>(chats.get(chat.id)),
      request<StoredMessage[]>(messages.index("chat_id").getAll(chat.id)),
      all ? request<StoredUpload[]>(uploads.getAll()) : [],
    ]);
    let boundary = Math.max(chat.cleared_before_seq, persisted?.cleared_before_seq ?? 0);
    const removed: string[] = [];
    let newest: StoredMessage | undefined;
    let pinned: string | null = null;
    for (const row of rows) {
      if (all || (row.seq > 0 && row.seq <= boundary)) {
        boundary = Math.max(boundary, row.seq);
        removed.push(row.id);
        continue;
      }
      if (row.deleted) continue;
      if (row.id === chat.pinned_message_id) pinned = row.id;
      if (row.thread_root_id) continue;
      if (!newest || row.created_at > newest.created_at ||
          (row.created_at === newest.created_at && row.seq > newest.seq)) newest = row;
    }
    const updated = {
      ...chat, cleared_before_seq: boundary, last_seq: Math.max(chat.last_seq, boundary),
      last_message: previewOf(newest), last_message_at: newest?.created_at ?? 0,
      last_message_sender_id: newest?.sender_id ?? null, pinned_message_id: pinned,
    };
    chats.put(updated);
    for (const id of removed) {
      messages.delete(id);
      tx.objectStore(STORE_MEDIA).delete(id);
      tx.objectStore(STORE_PREVIEWS).delete(id);
      uploads.delete(id);
    }
    for (const upload of pending) {
      if (upload.chat_id === chat.id) uploads.delete(upload.message_id);
    }
    await transaction(tx);
    if (db === this.history) {
      for (const id of removed) this.forgetMessage(id);
      this.chats.set(chat.id, updated);
    }
    return updated;
  }

  private forgetMessage(id: string): void {
    this.downloadAborts.get(id)?.abort();
    this.previewAborts.get(id)?.abort();
    this.messages.delete(id);
  }

  /** Re-read under the write lock so a late download cannot recreate a deleted row. */
  async finishDownload(
    base: StoredMessage, patch: Partial<StoredMessage>, media?: StoredMedia | StoredPreview, signal?: AbortSignal,
  ): Promise<StoredMessage | null> {
    const db = this.db;
    const target = media && "preview_media_id" in media ? STORE_PREVIEWS : STORE_MEDIA;
    const tx = db.transaction([STORE_MESSAGES, target], "readwrite");
    const messages = tx.objectStore(STORE_MESSAGES);
    const current = await request<StoredMessage | undefined>(messages.get(base.id));
    if (!current || current.deleted || current.chat_id !== base.chat_id ||
        current.media_id !== base.media_id || current.e2e_json !== base.e2e_json ||
        current.seq !== base.seq || signal?.aborted || db !== this.history) return null;
    const updated = { ...current, ...patch };
    if (media) tx.objectStore(target).put(media);
    if (target !== STORE_PREVIEWS) messages.put(updated);
    await transaction(tx);
    if (db !== this.history) return null;
    if (target !== STORE_PREVIEWS) this.messages.set(base.id, updated);
    return updated;
  }

  async deleteMessage(messageId: string, forMe = false): Promise<void> {
    const db = this.db;
    const tx = db.transaction([STORE_MESSAGES, STORE_MEDIA, STORE_PREVIEWS, STORE_KV], "readwrite");
    if (forMe) markDeletedForMe(tx.objectStore(STORE_KV), messageId);
    tx.objectStore(STORE_MESSAGES).delete(messageId);
    tx.objectStore(STORE_MEDIA).delete(messageId);
    tx.objectStore(STORE_PREVIEWS).delete(messageId);
    await transaction(tx);
    if (db === this.history) this.forgetMessage(messageId);
  }

  async deleteMessagesForChat(chatId: string): Promise<void> {
    const ids = [...this.messages.values()]
      .filter((message) => message.chat_id === chatId)
      .map((message) => message.id);
    for (const id of ids) this.forgetMessage(id);
    const tx = this.db.transaction([STORE_MESSAGES, STORE_MEDIA, STORE_PREVIEWS], "readwrite");
    for (const id of ids) {
      tx.objectStore(STORE_MESSAGES).delete(id);
      tx.objectStore(STORE_MEDIA).delete(id);
      tx.objectStore(STORE_PREVIEWS).delete(id);
    }
    await transaction(tx);
  }

  // -- history and delete-for-everyone cursors ----------------------------

  historyCursor(chatId: string): number {
    return historyCursor(this.settings, chatId, this.chat(chatId)?.cleared_before_seq ?? 0);
  }

  async advanceHistoryCursor(chatId: string, seq: number): Promise<void> {
    if (seq <= this.historyCursor(chatId) || !this.chats.has(chatId)) return;
    const key = `history_cursor:${chatId}`;
    const db = this.db;
    const tx = db.transaction(STORE_KV, "readwrite");
    const kv = tx.objectStore(STORE_KV);
    const previous = await request(kv.get(key));
    const next = Math.max(Number(previous) || 0, seq);
    kv.put(String(next), key);
    await transaction(tx);
    if (db === this.history && this.chats.has(chatId)) this.settings.set(key, String(next));
  }

  /** Largest tombstone stamp already applied for the chat (0 = none). */
  deletedCursor(chatId: string): number {
    return Number(this.settings.get(this.deletedCursorKey(chatId)) ?? 0) || 0;
  }

  async setDeletedCursor(chatId: string, cursor: number): Promise<void> {
    if (!(cursor > 0) || cursor <= this.deletedCursor(chatId)) return;
    const db = this.db;
    const key = this.deletedCursorKey(chatId);
    const tx = db.transaction(STORE_KV, "readwrite");
    const kv = tx.objectStore(STORE_KV);
    const next = Math.max(Number(await request(kv.get(key))) || 0, cursor);
    kv.put(String(next), key);
    await transaction(tx);
    if (db === this.history) this.settings.set(key, String(next));
  }

  private deletedCursorKey(chatId: string): string {
    return `deleted_cursor:${chatId}`;
  }

  /**
   * Roll the chat order back to the newest surviving feed message after a
   * tombstone. The merge in `upsertChat` only ever moves `last_message_at`
   * forward, so a deletion needs this explicit repair (and a dangling pin is
   * dropped here too).
   */
  async recomputeChatTail(chatId: string): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat) return;
    let newest: StoredMessage | null = null;
    for (const message of this.messages.values()) {
      if (message.chat_id !== chatId || message.deleted || message.thread_root_id) continue;
      if (
        !newest ||
        message.created_at > newest.created_at ||
        (message.created_at === newest.created_at && message.seq > newest.seq)
      ) {
        newest = message;
      }
    }
    let pinned = chat.pinned_message_id;
    if (pinned) {
      const row = this.messages.get(pinned);
      if (!row || row.deleted) pinned = null;
    }
    const lastMessageAt = newest?.created_at ?? 0;
    const preview = newest ? previewOf(newest) : null;
    const senderId = newest?.sender_id ?? null;
    if (
      chat.last_message_at === lastMessageAt &&
      chat.last_message === preview &&
      (chat.last_message_sender_id ?? null) === senderId &&
      chat.pinned_message_id === pinned
    ) {
      return;
    }
    const updated: ChatView = {
      ...chat,
      last_message_at: lastMessageAt,
      last_message: preview,
      last_message_sender_id: senderId,
      pinned_message_id: pinned,
    };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  async markRead(chatId: string): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat) return;
    if (this.isChatHidden(chatId)) await this.setChatHidden(chatId, false);
    if (chat.unread === 0 && !chat.marked_unread) return;
    const updated = { ...chat, unread: 0, marked_unread: false };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  /** Manual unread dot: no counter, just a blue mark until the chat is opened. */
  async setMarkedUnread(chatId: string, unread: boolean): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat) return;
    const updated = { ...chat, unread: 0, marked_unread: unread };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  async bumpUnread(chatId: string): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat) return;
    if (this.isChatHidden(chatId)) await this.setChatHidden(chatId, false);
    const updated = { ...chat, unread: chat.unread + 1, marked_unread: false };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  /** One tombstone removed an unread incoming message (never below zero). */
  async decrementUnread(chatId: string): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat || chat.unread <= 0) return;
    const updated = { ...chat, unread: chat.unread - 1 };
    this.chats.set(chatId, updated);
    await this.put(STORE_CHATS, updated);
  }

  async setChatPresence(
    userId: string,
    online: boolean,
    lastSeenAt: number,
    status?: PresenceStatus | null,
  ): Promise<void> {
    for (const chat of [...this.chats.values()]) {
      if (chat.peer_id !== userId) continue;
      // Server events are timestamped by the relay: an older one must never
      // undo a newer state.
      const presence = mergePeerPresenceState(
        {
          online: chat.peer_online,
          status: chat.peer_presence_status,
          lastSeenAt: chat.peer_last_seen_at,
        },
        online,
        lastSeenAt,
        status,
      );
      const updated: ChatView = {
        ...chat,
        peer_online: presence.online,
        peer_presence_status: presence.status,
        peer_last_seen_at: presence.lastSeenAt,
      };
      this.chats.set(updated.id, updated);
      await this.put(STORE_CHATS, updated);
    }
  }

  /** A typing frame proves the peer is live right now; no timestamp is implied. */
  async markPeerOnline(userId: string): Promise<void> {
    for (const chat of [...this.chats.values()]) {
      if (chat.peer_id !== userId || chat.peer_online) continue;
      const updated: ChatView = {
        ...chat,
        peer_online: true,
        peer_presence_status: "online",
      };
      this.chats.set(updated.id, updated);
      await this.put(STORE_CHATS, updated);
    }
  }

  /** A fresh incoming message bumps `last_seen_at` without asserting online. */
  async touchChatPresence(userId: string, lastSeenAt: number): Promise<void> {
    for (const chat of [...this.chats.values()]) {
      if (chat.peer_id !== userId) continue;
      const previousSeen = chat.peer_last_seen_at ?? 0;
      const updated: ChatView = {
        ...chat,
        peer_last_seen_at: Math.max(previousSeen, lastSeenAt) || null,
      };
      this.chats.set(updated.id, updated);
      await this.put(STORE_CHATS, updated);
    }
  }

  async purgeExpired(chatId: string): Promise<void> {
    const chat = this.chats.get(chatId);
    if (!chat || chat.disappear_ttl_secs <= 0) return;
    const cutoff = Date.now() - chat.disappear_ttl_secs * 1000;
    const expired = [...this.messages.values()].filter(
      (message) => message.chat_id === chatId && message.created_at < cutoff,
    );
    for (const message of expired) {
      this.messages.delete(message.id);
      const tx = this.db.transaction([STORE_MESSAGES, STORE_MEDIA, STORE_PREVIEWS], "readwrite");
      tx.objectStore(STORE_MESSAGES).delete(message.id);
      tx.objectStore(STORE_MEDIA).delete(message.id);
      tx.objectStore(STORE_PREVIEWS).delete(message.id);
      await transaction(tx);
    }
  }

  // -- media --------------------------------------------------------------

  async putMedia(record: StoredMedia): Promise<void> {
    const tx = this.db.transaction(STORE_MEDIA, "readwrite");
    tx.objectStore(STORE_MEDIA).put(record);
    await transaction(tx);
  }

  async getMedia(messageId: string): Promise<StoredMedia | null> {
    const tx = this.db.transaction(STORE_MEDIA);
    const value = await request(tx.objectStore(STORE_MEDIA).get(messageId));
    return (value as StoredMedia | undefined) ?? null;
  }

  async hasMedia(messageId: string): Promise<boolean> {
    return (await this.getMedia(messageId)) !== null;
  }

  // Drop the cached original only. The encrypted thumbnail lives in
  // `previews` on purpose: clearing the media cache must leave a placeholder.
  async deleteMedia(messageId: string): Promise<void> {
    const tx = this.db.transaction(STORE_MEDIA, "readwrite");
    tx.objectStore(STORE_MEDIA).delete(messageId);
    await transaction(tx);
  }

  // -- previews -----------------------------------------------------------

  async putPreview(record: StoredPreview): Promise<void> {
    const tx = this.db.transaction(STORE_PREVIEWS, "readwrite");
    tx.objectStore(STORE_PREVIEWS).put(record);
    await transaction(tx);
  }

  async getPreview(messageId: string): Promise<StoredPreview | null> {
    const tx = this.db.transaction(STORE_PREVIEWS);
    const value = await request(tx.objectStore(STORE_PREVIEWS).get(messageId));
    return (value as StoredPreview | undefined) ?? null;
  }

  async clearMedia(includeProtected: boolean): Promise<void> {
    const tx = this.db.transaction(STORE_MEDIA, "readwrite");
    tx.objectStore(STORE_MEDIA).clear();
    await transaction(tx);
    for (const message of [...this.messages.values()]) {
      if (message.media_id === null) continue;
      if (message.media_protected && !includeProtected) continue;
      const updated: StoredMessage = {
        ...message,
        media_state: "evicted",
        media_protected: includeProtected ? false : message.media_protected,
      };
      this.messages.set(updated.id, updated);
      await this.put(STORE_MESSAGES, updated);
    }
  }

  // -- resumable uploads ---------------------------------------------------

  async putUpload(record: StoredUpload): Promise<void> {
    await this.put(STORE_UPLOADS, record);
  }

  async getUpload(messageId: string): Promise<StoredUpload | null> {
    const tx = this.db.transaction(STORE_UPLOADS);
    const value = await request(tx.objectStore(STORE_UPLOADS).get(messageId));
    return (value as StoredUpload | undefined) ?? null;
  }

  async listUploads(): Promise<StoredUpload[]> {
    const tx = this.db.transaction(STORE_UPLOADS);
    const value = await request(tx.objectStore(STORE_UPLOADS).getAll());
    return (value as StoredUpload[] | undefined) ?? [];
  }

  async deleteUpload(messageId: string): Promise<void> {
    const tx = this.db.transaction(STORE_UPLOADS, "readwrite");
    tx.objectStore(STORE_UPLOADS).delete(messageId);
    await transaction(tx);
  }

  // -- blocked ------------------------------------------------------------

  setBlocked(users: BlockedUserDto[]): void {
    this.blocked.clear();
    for (const user of users) this.blocked.set(user.user_id, user);
  }

  isBlocked(userId: string): boolean {
    return this.blocked.has(userId);
  }

  // -- storage ------------------------------------------------------------

  storageStats(limitBytes: number): StorageStats {
    let total = 0;
    let live = 0;
    let protectedBytes = 0;
    let protectedCount = 0;
    const kinds = new Map<string, KindUsage>();
    const chats = new Map<string, ChatUsage>();

    for (const message of this.messages.values()) {
      if (!message.media_id) continue;
      if (message.media_state !== "local" && message.media_state !== "pending") continue;
      const size = message.media_size ?? 0;
      total += size;
      live += 1;
      if (message.media_protected) {
        protectedBytes += size;
        protectedCount += 1;
      }
      const kind = message.media_kind ?? "file";
      const kindRow = kinds.get(kind) ?? { kind, label: kindLabel(kind), bytes: 0, count: 0 };
      kindRow.bytes += size;
      kindRow.count += 1;
      kinds.set(kind, kindRow);
      const chat = this.chats.get(message.chat_id);
      const chatRow = chats.get(message.chat_id) ?? {
        chat_id: message.chat_id,
        title: chat?.title ?? "",
        bytes: 0,
        protected_bytes: 0,
        count: 0,
      };
      chatRow.bytes += size;
      chatRow.count += 1;
      if (message.media_protected) chatRow.protected_bytes += size;
      chats.set(message.chat_id, chatRow);
    }

    const evicted = [...this.messages.values()].filter((m) => m.media_state === "evicted").length;
    return {
      total_bytes: total,
      limit_bytes: limitBytes,
      live_count: live,
      evicted_count: evicted,
      protected_bytes: protectedBytes,
      protected_count: protectedCount,
      by_kind: [...kinds.values()],
      by_chat: [...chats.values()],
      saved_bytes: 0,
    };
  }

  // -- cleanup ------------------------------------------------------------

  closeHistory(): void {
    this.history?.close();
    this.history = undefined;
    this.chats.clear();
    this.messages.clear();
    this.blocked.clear();
    for (const key of this.settings.keys()) if (this.scoped(key)) this.settings.delete(key);
  }

  close(): void {
    this.closeHistory();
    this.profile.close();
    this.settings.clear();
  }

  private put(storeName: string, value: unknown): Promise<void> {
    const tx = this.db.transaction(storeName, "readwrite");
    tx.objectStore(storeName).put(value);
    return transaction(tx);
  }
}

function kindLabel(kind: string): string {
  switch (kind) {
    case "photo":
      return tr("App2");
    case "video":
    case "video_note":
      return tr("App3");
    case "voice":
      return tr("ChatInfoModal253");
    case "audio":
      return tr("App6");
    default:
      return tr("ChatInfoModal252");
  }
}
