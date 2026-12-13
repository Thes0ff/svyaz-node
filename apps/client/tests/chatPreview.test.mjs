// «Вы:» перед превью: только собственное последнее сообщение, только в
// обычном чате. Каналы, «Избранное» и заглушки префикса не получают.

import assert from "node:assert/strict";
import test from "node:test";

import { showsOwnPrefix } from "../src/chatPreview.ts";

test("own tail message in a direct chat gets the prefix", () => {
  assert.equal(
    showsOwnPrefix(
      { kind: "direct", last_message: "привет", last_message_sender_id: "u1" },
      "u1",
    ),
    true,
  );
});

test("a peer message never gets the prefix", () => {
  assert.equal(
    showsOwnPrefix(
      { kind: "group", last_message: "привет", last_message_sender_id: "u2" },
      "u1",
    ),
    false,
  );
});

test("channels and saved chats are excluded", () => {
  const base = { last_message: "пост", last_message_sender_id: "u1" };
  assert.equal(showsOwnPrefix({ ...base, kind: "group", is_channel: true }, "u1"), false);
  assert.equal(showsOwnPrefix({ ...base, kind: "group", is_official: true }, "u1"), false);
  assert.equal(showsOwnPrefix({ ...base, kind: "saved" }, "u1"), false);
});

test("empty tail, missing sender and anonymous session show nothing", () => {
  assert.equal(showsOwnPrefix({ kind: "direct", last_message: null }, "u1"), false);
  assert.equal(showsOwnPrefix({ kind: "direct", last_message: "" }, "u1"), false);
  assert.equal(
    showsOwnPrefix({ kind: "direct", last_message: "привет", last_message_sender_id: null }, "u1"),
    false,
  );
  assert.equal(
    showsOwnPrefix(
      { kind: "direct", last_message: "привет", last_message_sender_id: "u1" },
      null,
    ),
    false,
  );
});
