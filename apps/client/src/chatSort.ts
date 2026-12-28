import { locale } from "./i18n.ts";
/**
 * Chat-list ordering and the per-chat “pin / archive” permissions.
 *
 * The built-in “Объявления узла” channel is not a normal chat: it is always the
 * very first row of the sidebar, above “Избранное”, and it can neither be
 * archived nor unpinned. These rules are pure so the Node tests (which run in
 * strip-only mode) can cover them without a DOM or a Tauri runtime.
 */

export type ChatFilter = "all" | "direct" | "groups" | "archive";

export interface SortableChat {
  id: string;
  kind: string;
  title: string;
  peer_username?: string | null;
  last_message_at: number;
  is_official?: boolean;
  is_pinned_chat?: boolean;
  is_archived?: boolean;
}

/** Official channel → 0, “Избранное” → 1, pinned → 2, everything else → 3. */
export const CHAT_RANK_OFFICIAL = 0;
export const CHAT_RANK_SAVED = 1;
export const CHAT_RANK_PINNED = 2;
export const CHAT_RANK_NORMAL = 3;

export function isOfficialChat(chat: SortableChat): boolean {
  return chat.is_official === true;
}

export function chatRank(chat: SortableChat): number {
  if (isOfficialChat(chat)) return CHAT_RANK_OFFICIAL;
  if (chat.kind === "saved") return CHAT_RANK_SAVED;
  if (chat.is_pinned_chat === true) return CHAT_RANK_PINNED;
  return CHAT_RANK_NORMAL;
}

/** Rows that float above the chronological tail (official channel and pins). */
export function floatsToTop(chat: SortableChat): boolean {
  return chatRank(chat) < CHAT_RANK_NORMAL;
}

/** Official channel and manually pinned chats both carry the pin mark. */
export function showsPinMark(chat: SortableChat): boolean {
  return isOfficialChat(chat) || chat.is_pinned_chat === true;
}

/** The official channel cannot be pinned or unpinned — its rank is fixed. */
export function canPinChat(chat: SortableChat): boolean {
  return !isOfficialChat(chat);
}

/** Hiding the official channel in the archive is never allowed. */
export function canArchiveChat(chat: SortableChat): boolean {
  return !isOfficialChat(chat);
}

/**
 * Sort key of the whole sidebar list (saved included):
 * official → saved → pinned → recent, with a stable title tie-break.
 */
export function compareChats(a: SortableChat, b: SortableChat): number {
  const rank = chatRank(a) - chatRank(b);
  if (rank !== 0) return rank;
  if (a.last_message_at !== b.last_message_at) return b.last_message_at - a.last_message_at;
  return a.title.localeCompare(b.title, locale());
}

export function sortChats<T extends SortableChat>(chats: readonly T[]): T[] {
  return [...chats].sort(compareChats);
}

export function matchesChatName(chat: SortableChat, needle: string): boolean {
  const query = needle.trim().toLowerCase();
  if (chat.title.toLowerCase().includes(query)) return true;
  const login = query.replace(/^@\s*/, "");
  return chat.kind === "direct" && !!login && !!chat.peer_username?.toLowerCase().includes(login);
}

/**
 * Tab + search visibility. The official channel is filtered like any other
 * chat: it disappears in “Личные” (it is a group) and matches the query by
 * title, so a search narrows it down on the same grounds as the rest.
 */
export function chatPassesFilter(
  chat: SortableChat,
  filter: ChatFilter,
  needle = "",
): boolean {
  if (needle && !matchesChatName(chat, needle)) return false;
  if (filter === "archive") return chat.is_archived === true;
  if (chat.is_archived === true) return false;
  if (filter === "direct") return chat.kind === "direct";
  if (filter === "groups") return chat.kind === "group";
  return true;
}
