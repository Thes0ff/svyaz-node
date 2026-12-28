import { t as tr } from "./i18n.ts";

export function profileName(user: { username: string; display_name?: string | null }): string {
  return user.display_name?.trim() || user.username;
}

export function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return `${parts[0][0] ?? ""}${parts[1][0] ?? ""}`.toUpperCase();
}

// Group-avatar rules shared by the modal, the chat header and the list rows.
//
// DOM-free and dependency-free so the Node test runner can import it directly.
// The server is still the authority (a member gets 403); these helpers only
// decide what the UI offers and how the content-addressed cache key looks.

/** Anything the avatar widgets need from a chat; kept structural for tests. */
export interface ChatAvatarChat {
  kind: string;
  role?: string | null;
  is_official?: boolean;
  avatar_id?: string | null;
  avatar_hash?: string | null;
}

/**
 * Only a group administrator may replace the photo. Channels use the same rule:
 * subscribers are plain members, while the owner/server administrator is the
 * admin of the chat row.
 */
export function canEditChatAvatar(chat: ChatAvatarChat | null | undefined): boolean {
  if (!chat) return false;
  return chat.kind === "group" && chat.role === "admin";
}

/** A photo exists only when both halves of the content address are known. */
export function hasChatAvatar(chat: ChatAvatarChat | null | undefined): boolean {
  if (!chat) return false;
  return Boolean(chat.avatar_id && chat.avatar_hash);
}

/**
 * Cache key used by `Avatar`/`avatar_data`. A replacement upload gets a fresh
 * `avatar_id` *and* hash, so the old bytes can never be shown again.
 */
export function chatAvatarKey(
  avatarId: string | null | undefined,
  hash: string | null | undefined,
): string | null {
  if (!avatarId || !hash) return null;
  return `${avatarId}:${hash}`;
}

/** `prepareAvatar` already shrinks the file; this only blocks absurd inputs. */
export const AVATAR_INPUT_MAX_BYTES = 20 * 1024 * 1024;

/**
 * Human-readable reason to refuse a picked file before decoding it. `null`
 * means the file can go through `prepareAvatar`.
 */
export function avatarFileProblem(
  file: { type?: string; size?: number } | null | undefined,
): string | null {
  if (!file) return tr("chatAvatar89");
  const type = (file.type ?? "").toLowerCase();
  if (type && !type.startsWith("image/")) return tr("chatAvatar90");
  const size = typeof file.size === "number" ? file.size : 0;
  if (size <= 0) return tr("chatAvatar91");
  if (size > AVATAR_INPUT_MAX_BYTES) return tr("chatAvatar92");
  return null;
}

/**
 * Fields `ChatRow` actually paints. Pinning them here lets the memoised row
 * skip unrelated chat mutations (drafts of another chat, read cursors) while an
 * avatar change always re-renders exactly that one row.
 */
export interface ChatRowSnapshot {
  id: string;
  kind: string;
  title: string;
  avatar_id?: string | null;
  avatar_hash?: string | null;
  peer_online?: boolean;
  /** Tri-state presence: `online` and `away` both keep `peer_online` true. */
  peer_presence_status?: string | null;
  is_channel?: boolean;
  is_official?: boolean;
  muted?: boolean;
  unread?: number;
  draft?: string | null;
  last_message?: string | null;
  last_message_sender_id?: string | null;
  last_message_at?: number;
  is_pinned_chat?: boolean;
  is_archived?: boolean;
  /** Local “Пометить как непрочитанное” flag (blue dot without a counter). */
  marked_unread?: boolean;
}

function flag(value: boolean | undefined): boolean {
  return value === true;
}

export function chatRowEqual(
  a: ChatRowSnapshot | null | undefined,
  b: ChatRowSnapshot | null | undefined,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.id === b.id &&
    a.kind === b.kind &&
    a.title === b.title &&
    a.avatar_id === b.avatar_id &&
    a.avatar_hash === b.avatar_hash &&
    flag(a.peer_online) === flag(b.peer_online) &&
    (a.peer_presence_status ?? null) === (b.peer_presence_status ?? null) &&
    flag(a.is_channel) === flag(b.is_channel) &&
    flag(a.is_official) === flag(b.is_official) &&
    flag(a.muted) === flag(b.muted) &&
    (a.unread ?? 0) === (b.unread ?? 0) &&
    (a.draft ?? null) === (b.draft ?? null) &&
    (a.last_message ?? null) === (b.last_message ?? null) &&
    (a.last_message_at ?? 0) === (b.last_message_at ?? 0) &&
    flag(a.is_pinned_chat) === flag(b.is_pinned_chat) &&
    flag(a.is_archived) === flag(b.is_archived) &&
    flag(a.marked_unread) === flag(b.marked_unread) &&
    (a.last_message_sender_id ?? null) === (b.last_message_sender_id ?? null)
  );
}
