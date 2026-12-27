import { t as tr, subscribeLanguage } from "./i18n.ts";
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
    ? { id: "unarchive", label: tr("chatMenu97"), icon: "refresh" }
    : { id: "archive", label: tr("chatMenu98"), icon: "archive" };
}

function pinRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return chat.is_pinned_chat
    ? { id: "unpin", label: tr("chatMenu99"), icon: "pin" }
    : { id: "pin", label: tr("chatMenu100"), icon: "pin" };
}

function muteRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return chat.muted
    ? { id: "unmute", label: tr("chatMenu101"), icon: "bell" }
    : { id: "mute", label: tr("chatMenu102"), icon: "bell-off" };
}

function readRow(chat: ChatMenuChat): ChatMenuItemDescriptor {
  return isChatRead(chat)
    ? { id: "mark-unread", label: tr("chatMenu103"), icon: "mail" }
    : { id: "mark-read", label: tr("chatMenu104"), icon: "check-check" };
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
      { id: "clear-history", label: tr("chatMenu105"), icon: "eraser" },
    ];
  }
  const items: ChatMenuItemDescriptor[] = [archiveRow(chat), pinRow(chat), muteRow(chat), readRow(chat)];
  if (chat.kind === "group") {
    items.push({
      id: "leave-group",
      label: tr("chatMenu106"),
      icon: "log-out",
      danger: true,
      separatorBefore: true,
    });
    return items;
  }
  items.push({
    id: options.blocked ? "unblock" : "block",
    label: options.blocked ? tr("chatMenu107") : tr("chatMenu108"),
    icon: "ban",
    separatorBefore: true,
  });
  items.push({ id: "clear-history", label: tr("chatMenu105"), icon: "eraser" });
  items.push({ id: "delete-chat", label: tr("chatMenu109"), icon: "trash", danger: true });
  return items;
}

/**
 * Confirmation text for destructive rows. `null` means the action runs
 * immediately; the dialog itself stays in the component so no DOM code lives
 * here.
 */
function makeCHAT_MENU_CONFIRM(): Partial<Record<ChatMenuActionId, string>> { return {
  "clear-history": tr("chatMenu110"),
  "delete-chat":
    tr("chatMenu111"),
  "leave-group": tr("chatMenu112"),
}; }
export let CHAT_MENU_CONFIRM: Partial<Record<ChatMenuActionId, string>> = makeCHAT_MENU_CONFIRM();
subscribeLanguage(() => { CHAT_MENU_CONFIRM = makeCHAT_MENU_CONFIRM(); });

/** Rows that need a confirmation dialog. */
export function chatMenuNeedsConfirm(id: ChatMenuActionId): boolean {
  return CHAT_MENU_CONFIRM[id] !== undefined;
}

/** Preview line and icon shown in the phone spotlight card. */
export function chatMenuPreview(chat: {
  last_message?: string | null;
}): { icon?: IconName; text: string } {
  const text = (chat.last_message ?? "").trim();
  if (!text) return { text: tr("chatMenu113") };
  if (text.startsWith("⚠")) return { icon: "alert", text: tr("chatMenu114") };
  if (text === tr("chatMenu115")) return { icon: "phone", text: tr("App1") };
  if (text === tr("chatMenu116")) return { icon: "lock", text: tr("chatMenu117") };
  if (text === tr("chatMenu118")) return { icon: "lock", text: tr("chatMenu119") };
  if (text === tr("chatMenu120")) return { icon: "image", text: tr("chatMenu117") };
  return { text: plainPreview(text) };
}
