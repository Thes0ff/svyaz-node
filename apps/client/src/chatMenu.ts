/**
 * Chat context menu — item rules for the sidebar, free of DOM and React.
 *
 * Every chat row has one shared menu (never per row): a right-click puts a
 * compact card next to the cursor, a long-press on a phone raises a dimmed
 * spotlight with a preview of the row above the actions. The item matrix is
 * pure so the Node test runner (strip-only mode, no DOM) can cover all four
 * chat kinds: direct, group, «Избранное» and the official channel.
 */
// The explicit `.ts` extension keeps this module loadable by the Node test
// runner (strip-only, no bundler); the rest of the app imports extensionless.
import { plainPreview } from "./format.ts";
import type { IconName } from "./components/Icon";

export type ChatMenuSurface = "desktop" | "mobile";

export type ChatMenuActionId =
  | "archive"
  | "unarchive"
  | "pin"
  | "unpin"
  | "mute"
  | "unmute"
  | "mark-read"
  | "mark-unread"
  | "block"
  | "unblock"
  | "clear-history"
  | "delete-chat"
  | "leave-group";

export interface ChatMenuItemDescriptor {
  id: ChatMenuActionId;
  label: string;
  icon: IconName;
  /** Destructive action: rendered in red. */
  danger?: boolean;
  /** A thin divider above this row (used to split settings from destructive ones). */
  separatorBefore?: boolean;
}

/**
 * Anything the menu needs from a chat row. Kept structural (not `ChatView`) so
 * tests can build tiny fixtures without the full client type.
 */
export interface ChatMenuChat {
  kind: string;
  is_official?: boolean;
  is_archived?: boolean;
  is_pinned_chat?: boolean;
  muted?: boolean;
  unread?: number;
  /** Local “Пометить как непрочитанное” flag. */
  marked_unread?: boolean;
}

export interface ChatMenuOptions {
  /** The direct-chat peer is in the local blacklist mirror. */
  blocked?: boolean;
}

/** Blue dot when a chat was manually marked unread but has no real unread rows. */
export function showsManualUnreadDot(chat: {
  unread?: number;
  marked_unread?: boolean;
}): boolean {
  return (chat.unread ?? 0) <= 0 && chat.marked_unread === true;
}

/** A chat counts as read when it has neither real nor manual unread. */
export function isChatRead(chat: { unread?: number; marked_unread?: boolean }): boolean {
  return (chat.unread ?? 0) <= 0 && chat.marked_unread !== true;
}

function archiveRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return chat.is_archived
    ? { id: "unarchive", label: "Убрать из архива", icon: "refresh" }
    : { id: "archive", label: "Архивировать", icon: "archive" };
}

function pinRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return chat.is_pinned_chat
    ? { id: "unpin", label: "Открепить", icon: "pin" }
    : { id: "pin", label: "Закрепить", icon: "pin" };
}

function muteRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return chat.muted
    ? { id: "unmute", label: "Включить уведомления", icon: "bell" }
    : { id: "mute", label: "Выключить уведомления", icon: "bell-off" };
}

function readRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return isChatRead(chat)
    ? { id: "mark-unread", label: "Пометить как непрочитанное", icon: "mail" }
    : { id: "mark-read", label: "Пометить как прочитанное", icon: "check-check" };
}

/**
 * Ordered rows for one chat.
 *
 * 1. Direct chat: archive, pin, notifications, read state, then a divider and
 *    block / clear history / delete.
 * 2. Group: the same settings, then a divider and “Покинуть группу”.
 * 3. «Избранное»: only pin and clear history make sense (there is no peer).
 * 4. Official channel: notifications and read state; it can never be pinned,
 *    archived, left, deleted or blocked.
 */
export function chatMenuItems(
  chat: ChatMenuChat,
  options: ChatMenuOptions = {},
): ChatMenuItemDescriptor[] {
  if (chat.is_official) {
    return [muteRow(chat), readRow(chat)];
  }
  if (chat.kind === "saved") {
    return [
      pinRow(chat),
      { id: "clear-history", label: "Очистить историю", icon: "eraser" },
    ];
  }
  const items: ChatMenuItemDescriptor[] = [archiveRow(chat), pinRow(chat), muteRow(chat), readRow(chat)];
  if (chat.kind === "group") {
    items.push({
      id: "leave-group",
      label: "Покинуть группу",
      icon: "log-out",
      danger: true,
      separatorBefore: true,
    });
    return items;
  }
  items.push({
    id: options.blocked ? "unblock" : "block",
    label: options.blocked ? "Разблокировать" : "Заблокировать",
    icon: "ban",
    separatorBefore: true,
  });
  items.push({ id: "clear-history", label: "Очистить историю", icon: "eraser" });
  items.push({ id: "delete-chat", label: "Удалить чат", icon: "trash", danger: true });
  return items;
}

/**
 * Confirmation text for destructive rows. `null` means the action runs
 * immediately; the dialog itself stays in the component so no DOM code lives
 * here.
 */
export const CHAT_MENU_CONFIRM: Partial<Record<ChatMenuActionId, string>> = {
  "clear-history": "Очистить историю этого чата? Сообщения исчезнут с этого устройства.",
  "delete-chat":
    "Удалить чат? История исчезнет с этого устройства. Чат вернётся, когда придёт новое сообщение.",
  "leave-group": "Покинуть группу? Вы больше не сможете читать её сообщения.",
};

/** Rows that need a confirmation dialog. */
export function chatMenuNeedsConfirm(id: ChatMenuActionId): boolean {
  return CHAT_MENU_CONFIRM[id] !== undefined;
}

/** Preview line and icon shown in the phone spotlight card. */
export function chatMenuPreview(chat: {
  last_message?: string | null;
}): { icon?: IconName; text: string } {
  const text = (chat.last_message ?? "").trim();
  if (!text) return { text: "Нет сообщений" };
  if (text.startsWith("⚠")) return { icon: "alert", text: "Не расшифровано" };
  if (text === "📞 Звонок") return { icon: "phone", text: "Звонок" };
  if (text === "🔒 медиа") return { icon: "lock", text: "Медиа" };
  if (text === "🔒 сообщение") return { icon: "lock", text: "Сообщение" };
  if (text === "медиа") return { icon: "image", text: "Медиа" };
  return { text: plainPreview(text) };
}
