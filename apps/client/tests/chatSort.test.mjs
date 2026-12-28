// Ordering and protection rules for the sidebar chat list.
//
// The built-in “Объявления узла” channel is fixed above “Избранное” and cannot be
// archived or unpinned; the rest of the list stays chronological with user pins
// floating up. The rules live in src/chatSort.ts so they can be tested here
// without a DOM or a Tauri runtime.

import assert from "node:assert/strict";
import test from "node:test";
import { mergeUserResults, inviteUsers } from "../src/userSearch.ts";
import {
  CHAT_RANK_NORMAL,
  CHAT_RANK_OFFICIAL,
  CHAT_RANK_PINNED,
  CHAT_RANK_SAVED,
  canArchiveChat,
  canPinChat,
  chatPassesFilter,
  chatRank,
  matchesChatName,
  showsPinMark,
  sortChats,
} from "../src/chatSort.ts";

test("picker keeps case-distinct identities and invites by original address or local ID", async () => {
  const local = [{ username: "3Pex", user_id: "local" }];
  const directory = ["Alice", "alice", "Alice"].map(username => ({
    username, node_id: "node", canonical_address: `${username}@node`, display_name: "Александр",
  }));
  const users = mergeUserResults(local, directory);
  assert.deepEqual(users.map(u => u.username), ["3Pex", "Alice@node", "alice@node"]);
  const calls = [];
  await inviteUsers("chat", users, async (command, args) => { calls.push([command, args]); return []; });
  assert.deepEqual(calls, [
    ["add_member", { chatId: "chat", username: "Alice@node" }],
    ["add_member", { chatId: "chat", username: "alice@node" }],
    ["invite_to_group", { chatId: "chat", userIds: ["local"] }],
  ]);
});

test("shared sidebar and forwarding search matches Unicode, handles and literal punctuation", () => {
  const dm = chat({ kind: "direct", title: "Александр", peer_username: "3Pex@Node.Domain" });
  for (const q of [" @3PEX ", "3pex@node.domain", " александр ", "ЛЕКС"]) {
    assert.ok(matchesChatName(dm, q), q);
    assert.ok(chatPassesFilter(dm, "direct", q), q);
  }
  for (const is_channel of [false, true]) {
    const group = chat({ title: "Рабочий Чат", is_channel });
    for (const q of ["рабочий", " РАБОЧИЙ ", "ЧАТ"]) assert.ok(chatPassesFilter(group, "groups", q));
    for (const q of ["%", "_"]) assert.equal(matchesChatName(group, q), false);
  }
});

test("direct chats remain searchable by login after a display name replaces the title", () => {
  const dm = chat({ kind: "direct", title: "Анна Петрова", peer_username: "3pextest" });
  assert.equal(chatPassesFilter(dm, "direct", "анна"), true);
  assert.equal(chatPassesFilter(dm, "direct", "3Pex"), true);
  assert.equal(chatPassesFilter({ ...dm, kind: "group" }, "groups", "3Pex"), false);
});

function chat(overrides) {
  return {
    id: "id",
    kind: "group",
    title: "Чат",
    last_message_at: 0,
    is_official: false,
    is_pinned_chat: false,
    is_archived: false,
    ...overrides,
  };
}

const official = chat({
  id: "news",
  title: "Объявления узла",
  is_official: true,
  // Deliberately the oldest row: the rank must win over recency.
  last_message_at: 1,
});
const saved = chat({
  id: "saved",
  kind: "saved",
  title: "Избранное",
  last_message_at: 5000,
});
const pinned = chat({
  id: "pinned",
  title: "Бригада",
  is_pinned_chat: true,
  last_message_at: 2000,
});
const fresh = chat({ id: "fresh", kind: "direct", title: "Анна", last_message_at: 9000 });

test("the official channel is the very first row, above «Избранное»", () => {
  const ordered = sortChats([fresh, pinned, saved, official]);
  assert.deepEqual(
    ordered.map((row) => row.id),
    ["news", "saved", "pinned", "fresh"],
  );
  assert.equal(ordered[0].id, official.id);
  assert.equal(ordered[1].kind, "saved");
  // The official row has the oldest activity of the four — rank still wins.
  assert.ok(official.last_message_at < saved.last_message_at);
});

test("ranks separate official, saved, pinned and ordinary chats", () => {
  assert.equal(chatRank(official), CHAT_RANK_OFFICIAL);
  assert.equal(chatRank(saved), CHAT_RANK_SAVED);
  assert.equal(chatRank(pinned), CHAT_RANK_PINNED);
  assert.equal(chatRank(fresh), CHAT_RANK_NORMAL);
});

test("ordinary chats stay newest-first below the pins", () => {
  const older = chat({ id: "older", last_message_at: 10 });
  const newer = chat({ id: "newer", last_message_at: 20 });
  const secondPin = chat({ id: "pin2", is_pinned_chat: true, last_message_at: 5 });
  assert.deepEqual(
    sortChats([older, newer, secondPin]).map((row) => row.id),
    ["pin2", "newer", "older"],
  );
});

test("the official channel is hidden in «Личные» but lives in «Все» and «Группы»", () => {
  assert.equal(chatPassesFilter(official, "direct"), false);
  assert.equal(chatPassesFilter(official, "all"), true);
  assert.equal(chatPassesFilter(official, "groups"), true);
  assert.equal(chatPassesFilter(official, "archive"), false);
});

test("a search filters the official channel by title like any other chat", () => {
  assert.equal(chatPassesFilter(official, "all", "объявления"), true);
  assert.equal(chatPassesFilter(official, "groups", "УЗЛА"), true);
  assert.equal(chatPassesFilter(official, "all", "бригада"), false);
  // Архивный фильтр не воскрешает официальный канал через поиск.
  assert.equal(chatPassesFilter(official, "archive", "объявления"), false);
});

test("the official channel can be neither pinned nor archived", () => {
  assert.equal(canPinChat(official), false);
  assert.equal(canArchiveChat(official), false);
  assert.equal(canPinChat(pinned), true);
  assert.equal(canArchiveChat(fresh), true);
  // The row still shows the pin mark, so it reads as “always on top”.
  assert.equal(showsPinMark(official), true);
  assert.equal(showsPinMark(pinned), true);
  assert.equal(showsPinMark(fresh), false);
});

test("archived chats are reachable only through the archive tab", () => {
  const archived = chat({ id: "arch", is_archived: true, last_message_at: 100 });
  assert.equal(chatPassesFilter(archived, "all"), false);
  assert.equal(chatPassesFilter(archived, "groups"), false);
  assert.equal(chatPassesFilter(archived, "archive"), true);
});
