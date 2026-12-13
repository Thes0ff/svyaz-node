// Chat context menu — item matrix, preview and row memoization.
//
// The sidebar no longer paints two hover icons: a right-click (PC) or a
// long-press (phone) opens one shared menu. Everything that decides "which
// rows exist?" is pure in `src/chatMenu.ts`, so these tests cover the four chat
// kinds and the memoized `ChatRow` without a browser.

import assert from "node:assert/strict";
import test from "node:test";

import {
  CHAT_MENU_CONFIRM,
  chatMenuItems,
  chatMenuNeedsConfirm,
  chatMenuPreview,
  isChatRead,
  showsManualUnreadDot,
} from "../src/chatMenu.ts";
import { chatRowEqual } from "../src/chatAvatar.ts";
import { MENU_MARGIN, desktopMenuLayout, spotlightLayout } from "../src/messageMenu.ts";

/** A direct chat as the sidebar sees it. */
function direct(overrides = {}) {
  return {
    kind: "direct",
    is_official: false,
    is_archived: false,
    is_pinned_chat: false,
    muted: false,
    unread: 0,
    marked_unread: false,
    last_message: "привет",
    last_message_at: 1_700_000_000_000,
    ...overrides,
  };
}

function group(overrides = {}) {
  return direct({ kind: "group", ...overrides });
}

function saved(overrides = {}) {
  return direct({ kind: "saved", ...overrides });
}

function official(overrides = {}) {
  return direct({ kind: "group", is_official: true, ...overrides });
}

function ids(chat, options = {}) {
  return chatMenuItems(chat, options).map((item) => item.id);
}

function labels(chat, options = {}) {
  return chatMenuItems(chat, options).map((item) => item.label);
}

test("a direct chat offers archive, pin, notifications, read state, then block / clear / delete", () => {
  assert.deepEqual(ids(direct()), [
    "archive",
    "pin",
    "mute",
    "mark-unread",
    "block",
    "clear-history",
    "delete-chat",
  ]);
  assert.deepEqual(labels(direct()), [
    "Архивировать",
    "Закрепить",
    "Выключить уведомления",
    "Пометить как непрочитанное",
    "Заблокировать",
    "Очистить историю",
    "Удалить чат",
  ]);
  const menu = chatMenuItems(direct());
  const danger = menu.filter((item) => item.danger).map((item) => item.id);
  assert.deepEqual(danger, ["delete-chat"]);
  // Only the row after the divider carries it, so the card has one separator.
  const separators = menu.filter((item) => item.separatorBefore).map((item) => item.id);
  assert.deepEqual(separators, ["block"]);
});

test("the same rows flip their labels for an archived, pinned, muted, blocked, unread chat", () => {
  const read = direct({ unread: 3 });
  assert.deepEqual(ids(read).slice(0, 4), ["archive", "pin", "mute", "mark-read"]);
  assert.equal(labels(read)[3], "Пометить как прочитанное");

  const flipped = direct({
    is_archived: true,
    is_pinned_chat: true,
    muted: true,
    unread: 0,
  });
  assert.deepEqual(ids(flipped, { blocked: true }).slice(0, 4), [
    "unarchive",
    "unpin",
    "unmute",
    "mark-unread",
  ]);
  assert.deepEqual(labels(flipped, { blocked: true }).slice(0, 4), [
    "Убрать из архива",
    "Открепить",
    "Включить уведомления",
    "Пометить как непрочитанное",
  ]);
  assert.equal(labels(flipped, { blocked: true })[4], "Разблокировать");
  assert.equal(ids(flipped, { blocked: true })[4], "unblock");
});

test("a manual unread mark counts as unread until the chat is opened", () => {
  const marked = direct({ unread: 0, marked_unread: true });
  assert.equal(showsManualUnreadDot(marked), true);
  assert.equal(isChatRead(marked), false);
  assert.equal(labels(marked)[3], "Пометить как прочитанное");
  assert.equal(ids(marked)[3], "mark-read");

  // A real counter wins over the manual flag; an opened chat is simply read.
  assert.equal(showsManualUnreadDot(direct({ unread: 2, marked_unread: true })), false);
  assert.equal(isChatRead(direct({ unread: 2, marked_unread: true })), false);
  assert.equal(isChatRead(direct()), true);
});

test("a group keeps the settings rows and the single destructive row is “Покинуть группу”", () => {
  assert.deepEqual(ids(group()), [
    "archive",
    "pin",
    "mute",
    "mark-unread",
    "leave-group",
  ]);
  assert.equal(labels(group())[4], "Покинуть группу");
  const menu = chatMenuItems(group());
  assert.deepEqual(
    menu.filter((item) => item.danger).map((item) => item.id),
    ["leave-group"],
  );
  assert.equal(menu.find((item) => item.id === "leave-group")?.separatorBefore, true);
  assert.equal(menu.some((item) => item.id === "block"), false);
});

test("«Избранное» only has pin and clear history", () => {
  assert.deepEqual(ids(saved()), ["pin", "clear-history"]);
  assert.deepEqual(ids(saved({ is_pinned_chat: true })), ["unpin", "clear-history"]);
  assert.deepEqual(
    chatMenuItems(saved()).map((item) => item.label),
    ["Закрепить", "Очистить историю"],
  );
});

test("the official channel is never archived, pinned, left, blocked or deleted", () => {
  assert.deepEqual(ids(official()), ["mute", "mark-unread"]);
  assert.deepEqual(ids(official({ muted: true, unread: 5 })), ["unmute", "mark-read"]);
  const all = ids(official());
  for (const forbidden of ["archive", "unarchive", "pin", "unpin", "block", "clear-history", "delete-chat", "leave-group"]) {
    assert.equal(all.includes(forbidden), false, `${forbidden} must not be offered`);
  }
});

test("no row ever mentions a separate window or a folder", () => {
  const chats = [direct(), group(), saved(), official()];
  for (const chat of chats) {
    for (const label of labels(chat)) {
      assert.equal(/окн|папк/i.test(label), false, `unexpected row “${label}”`);
    }
  }
});

test("only the destructive rows ask for confirmation", () => {
  assert.equal(chatMenuNeedsConfirm("clear-history"), true);
  assert.equal(chatMenuNeedsConfirm("delete-chat"), true);
  assert.equal(chatMenuNeedsConfirm("leave-group"), true);
  for (const id of ["archive", "unarchive", "pin", "unpin", "mute", "unmute", "mark-read", "mark-unread", "block", "unblock"]) {
    assert.equal(chatMenuNeedsConfirm(id), false, `${id} must run immediately`);
  }
  for (const id of Object.keys(CHAT_MENU_CONFIRM)) {
    assert.equal(typeof CHAT_MENU_CONFIRM[id], "string");
    assert.ok(CHAT_MENU_CONFIRM[id].length > 10);
  }
});

test("a long menu card fits a short desktop viewport instead of running off screen", () => {
  const viewport = { width: 1024, height: 520 };
  const layout = desktopMenuLayout({
    point: { x: 4, y: 516 },
    menu: { width: 232, height: 640 },
    reactions: { width: 0, height: 0 },
    viewport,
  });
  assert.ok(layout.menu.left >= MENU_MARGIN);
  assert.ok(layout.menu.left + layout.menu.width <= viewport.width - MENU_MARGIN);
  assert.ok(layout.menu.top >= MENU_MARGIN);
  assert.ok(layout.menu.top + layout.menu.height <= viewport.height - MENU_MARGIN);
  assert.ok(layout.menu.maxHeight < 640, "a tall card scrolls inside");
});

test("a phone spotlight keeps the row preview above the actions on a 390 px screen", () => {
  const viewport = { width: 390, height: 844 };
  const layout = spotlightLayout({
    viewport,
    bubble: { top: 760, left: 12, width: 366, height: 68 },
    preview: { width: 366, height: 76 },
    actions: { width: 248, height: 430 },
    reactions: { width: 0, height: 0 },
    insetTop: 47,
    insetBottom: 34,
  });
  assert.ok(layout.preview.top >= 47 + MENU_MARGIN);
  assert.ok(layout.actions.top >= layout.preview.top + layout.preview.height);
  assert.ok(layout.actions.top + layout.actions.height <= 844 - 34 - MENU_MARGIN);
  assert.ok(layout.preview.left >= MENU_MARGIN);
  assert.ok(layout.actions.left >= MENU_MARGIN);
  assert.ok(layout.actions.left + layout.actions.width <= 390 - MENU_MARGIN);
});

test("chatRowEqual repaints only what the row actually shows", () => {
  const row = {
    id: "c1",
    kind: "direct",
    title: "Аня",
    avatar_id: null,
    avatar_hash: null,
    peer_online: false,
    is_channel: false,
    is_official: false,
    muted: false,
    unread: 0,
    draft: null,
    last_message: "привет",
    last_message_at: 1_700_000_000_000,
    is_pinned_chat: false,
    is_archived: false,
    marked_unread: false,
  };
  assert.equal(chatRowEqual(row, { ...row }), true);
  assert.equal(chatRowEqual(row, { ...row, marked_unread: true }), false);
  assert.equal(chatRowEqual(row, { ...row, muted: true }), false);
  assert.equal(chatRowEqual(row, { ...row, is_pinned_chat: true }), false);
  assert.equal(chatRowEqual(row, { ...row, is_archived: true }), false);
  assert.equal(chatRowEqual(row, { ...row, unread: 1 }), false);
  // Unrelated mutations must not force a repaint of this row.
  assert.equal(chatRowEqual(row, { ...row, peer_read_seq: 4, role: "admin", draft: null }), true);
});

test("the phone preview reuses the list preview and tolerates every message type", () => {
  assert.deepEqual(chatMenuPreview(direct({ last_message: "**Заголовок** поста" })), {
    text: "Заголовок поста",
  });
  assert.deepEqual(chatMenuPreview(direct({ last_message: "📞 Звонок" })), {
    icon: "phone",
    text: "Звонок",
  });
  assert.deepEqual(chatMenuPreview(direct({ last_message: "🔒 медиа" })), {
    icon: "lock",
    text: "Медиа",
  });
  assert.deepEqual(chatMenuPreview(direct({ last_message: "⚠ не расшифровано" })), {
    icon: "alert",
    text: "Не расшифровано",
  });
  assert.deepEqual(chatMenuPreview(direct({ last_message: null })), { text: "Нет сообщений" });
  assert.deepEqual(chatMenuPreview(direct({ last_message: "   " })), { text: "Нет сообщений" });
});
