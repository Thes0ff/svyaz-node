import assert from "node:assert/strict";
import { historyCursor, markDeletedForMe, putHistoryMessage } from "../src/web/historyCursor.ts";

const test = globalThis.test ?? (await import("node:test")).test;

test("wave3d_delete_for_me_survives_history_replay", async () => {
  const keys = new Map();
  const kv = {
    put(value, key) { keys.set(key, value); },
    get(key) {
      const request = { result: keys.get(key) };
      queueMicrotask(() => request.onsuccess());
      return request;
    },
  };
  const saved = [];
  const messages = { put: (message) => saved.push(message.id) };
  markDeletedForMe(kv, "hidden");
  for (const id of ["older", "hidden", "newer"]) {
    assert.equal(await putHistoryMessage(kv, messages, { id }), id !== "hidden");
  }
  assert.deepEqual(saved, ["older", "newer"]);
  assert.equal(historyCursor(keys, "c"), 0);
});

test("wave3d_web_history_cursor", async () => {
  const settings = new Map([["history_cursor:c", "100"]]);
  assert.equal(historyCursor(settings, "c"), 100);
  assert.equal(historyCursor(settings, "c", 110), 110);
  if (!globalThis.test) return;
  const { WebStore } = await import("../src/web/db.ts");
  const store = new WebStore();
  store.settings.set("history_cursor:c", "100");
  store.messages.set("live", { chat_id: "c", status: "sent", seq: 103 });
  assert.equal(store.historyCursor("c"), 100);
  store.chats.set("c", { cleared_before_seq: 110 });
  assert.equal(store.historyCursor("c"), 110);
});
