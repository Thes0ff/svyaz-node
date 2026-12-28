// Group-avatar UI rules.
//
// The relay enforces who may change a photo; these helpers decide what the
// client offers and keep the memoised `ChatRow` honest when only the avatar
// changed. They are DOM-free, so they run here without a browser.

import assert from "node:assert/strict";
import test from "node:test";

import {
  AVATAR_INPUT_MAX_BYTES,
  avatarFileProblem,
  canEditChatAvatar,
  chatAvatarKey,
  chatRowEqual,
  hasChatAvatar,
  profileName,
  initialsOf,
} from "../src/chatAvatar.ts";

test("sidebar profile and direct chat initials follow the visible name", () => {
  const username = "3pextest";
  const title = profileName({ username, display_name: "  Анна Петрова  " });
  assert.equal(title, "Анна Петрова");
  assert.equal(initialsOf(title), "АП");
  const old = chat({ kind: "direct", title: username });
  assert.equal(chatRowEqual(old, { ...old, title }), false);
  for (const display_name of [undefined, null, "", " \t ", username]) {
    const name = profileName({ username, display_name });
    assert.equal(name, username);
    assert.equal(initialsOf(name), "3P");
  }
});

function chat(overrides = {}) {
  return {
    id: "c1",
    kind: "group",
    role: "admin",
    title: "Команда",
    avatar_id: "a1",
    avatar_hash: "h1",
    peer_online: false,
    peer_presence_status: null,
    is_channel: false,
    is_official: false,
    muted: false,
    unread: 0,
    draft: null,
    last_message: "привет",
    last_message_at: 1_000,
    is_pinned_chat: false,
    is_archived: false,
    ...overrides,
  };
}

test("only a group admin may replace the photo", () => {
  assert.equal(canEditChatAvatar(chat()), true);
  assert.equal(canEditChatAvatar(chat({ role: "member" })), false);
  assert.equal(canEditChatAvatar(chat({ kind: "direct", role: "admin" })), false);
  assert.equal(canEditChatAvatar(chat({ kind: "saved" })), false);
  assert.equal(canEditChatAvatar(null), false);
});

test("channel subscribers cannot edit, the channel admin can", () => {
  assert.equal(canEditChatAvatar(chat({ is_channel: true, role: "member" })), false);
  assert.equal(canEditChatAvatar(chat({ is_channel: true, is_official: true })), true);
});

test("a photo exists only with both parts of the content address", () => {
  assert.equal(hasChatAvatar(chat()), true);
  assert.equal(hasChatAvatar(chat({ avatar_id: null })), false);
  assert.equal(hasChatAvatar(chat({ avatar_hash: null })), false);
  assert.equal(hasChatAvatar(null), false);
});

test("the cache key changes when the photo is replaced", () => {
  assert.equal(chatAvatarKey("a1", "h1"), "a1:h1");
  assert.notEqual(chatAvatarKey("a2", "h1"), chatAvatarKey("a1", "h1"));
  assert.equal(chatAvatarKey("a1", null), null);
  assert.equal(chatAvatarKey(null, "h1"), null);
});

test("file validation rejects non-images, empty and huge files", () => {
  assert.equal(avatarFileProblem({ type: "image/jpeg", size: 1024 }), null);
  assert.equal(avatarFileProblem({ type: "", size: 1024 }), null);
  assert.equal(avatarFileProblem({ type: "application/pdf", size: 1024 }), "Выберите изображение");
  assert.equal(avatarFileProblem({ type: "image/png", size: 0 }), "Файл пустой или недоступен");
  assert.match(
    avatarFileProblem({ type: "image/png", size: AVATAR_INPUT_MAX_BYTES + 1 }) ?? "",
    /20 МБ/,
  );
  assert.equal(avatarFileProblem(null), "Файл не выбран");
});

test("the same chat compares equal even after a fresh object is loaded", () => {
  assert.equal(chatRowEqual(chat(), chat()), true);
  assert.equal(chatRowEqual(undefined, undefined), true);
  assert.equal(chatRowEqual(chat(), null), false);
});

test("a new avatar forces exactly that row to re-render", () => {
  const before = chat();
  const after = chat({ avatar_id: "a2", avatar_hash: "h2" });
  assert.equal(chatRowEqual(before, after), false);
  assert.equal(chatAvatarKey(after.avatar_id, after.avatar_hash), "a2:h2");
});

test("unrelated local state does not re-render the row", () => {
  // Re-downloaded snapshot: same rendered fields, different object identity.
  assert.equal(chatRowEqual(chat(), chat({ role: "member" })), true);
});

test("switching online → away repaints the row even though peer_online stays true", () => {
  // Before the tri-state existed the memo only compared `peer_online`, so an
  // idle PC kept its green dot until an unrelated change (unread, draft) forced
  // a repaint. The status string is now part of the row snapshot.
  const online = chat({ kind: "direct", peer_online: true, peer_presence_status: "online" });
  const away = chat({ kind: "direct", peer_online: true, peer_presence_status: "away" });
  assert.equal(chatRowEqual(online, away), false);
  assert.equal(
    chatRowEqual(
      online,
      chat({ kind: "direct", peer_online: true, peer_presence_status: "online" }),
    ),
    true,
  );
});

test("every rendered field still breaks equality", () => {
  const base = chat();
  const changes = [
    { title: "Другая" },
    { unread: 3 },
    { muted: true },
    { draft: "черновик" },
    { last_message: "новое" },
    { last_message_at: 2_000 },
    { peer_online: true },
    { peer_online: true, peer_presence_status: "away" },
    { is_pinned_chat: true },
    { is_archived: true },
    { is_channel: true },
    { is_official: true },
    { avatar_hash: "h9" },
  ];
  for (const change of changes) {
    assert.equal(chatRowEqual(base, chat(change)), false, JSON.stringify(change));
  }
});
