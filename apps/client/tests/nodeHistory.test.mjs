import assert from "node:assert/strict";
import test from "node:test";

import {
  NODE_HISTORY_KEY,
  NODE_HISTORY_MIGRATED_KEY,
  addNodeHistoryEntry,
  clearNodeHistory,
  isLoopbackNodeUrl,
  loadNodeHistory,
  migratePinnedNodeToHistory,
  removeNodeHistoryEntry,
} from "../src/nodeSetup.ts";

function storage(initial = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: key => values.delete(key),
  };
}

const entry = (url, nodeName = url) => ({
  url,
  nodeName: `Node ${nodeName}`,
  fingerprint: "ABCD-1234",
  lastUsedAt: 1,
});

test("node history stores only recent node metadata and excludes setup secrets", () => {
  const store = storage();
  const first = addNodeHistoryEntry(store, {
    ...entry('https://ONE.example:443/invite/private?token=secret#fragment', 'One'),
    token: 'secret', invite: 'private', setup: { secret: true },
  }, 10);
  assert.deepEqual(first, [{ ...entry('https://one.example', 'One'), lastUsedAt: 10 }]);
  for (const raw of ['svyaz-node://setup?token=secret', 'https://user:secret@one.example', 'private']) {
    addNodeHistoryEntry(store, entry(raw, 'Bad'));
  }
  assert.deepEqual(loadNodeHistory(store), first);
  assert.doesNotMatch(store.values.get(NODE_HISTORY_KEY), /private|token|secret|fragment|setup|invite/);
});

test("adding an existing address updates and moves it to the front", () => {
  const store = storage();
  addNodeHistoryEntry(store, entry("https://one.example", "one"), 10);
  addNodeHistoryEntry(store, entry("https://two.example", "two"), 20);
  const result = addNodeHistoryEntry(store, entry("https://one.example", "one"), 30);
  assert.deepEqual(result.map(item => item.url), ["https://one.example", "https://two.example"]);
  assert.equal(result[0].lastUsedAt, 30);
});

test("history uses only URL.origin, deduplicating bridge paths", () => {
  const store = storage();
  addNodeHistoryEntry(store, entry("https://node.example/bridge/svyaz1aaaaaaaaaaaaaaaaaaaaaaaaaa", "Bridge"), 10);
  addNodeHistoryEntry(store, entry("https://node.example/bridge/svyaz1bbbbbbbbbbbbbbbbbbbbbbbbbb", "Bridge again"), 20);
  assert.deepEqual(loadNodeHistory(store).map(item => item.url), ["https://node.example"]);
  assert.equal(JSON.stringify(loadNodeHistory(store)).includes("nodeId"), false);
});

test("history is bounded and ignores malformed or invalid stored entries", () => {
  const store = storage({
    [NODE_HISTORY_KEY]: JSON.stringify([entry("not a url"), null, ...Array.from({ length: 20 }, (_, i) => entry(`https://n${i}.example`))]),
  });
  const loaded = loadNodeHistory(store);
  assert.equal(loaded.length, 12);
  assert.equal(loaded.some(item => item.url === "not a url"), false);
});

test("remove and clear update storage without affecting other local keys", () => {
  const store = storage({ other: "keep" });
  addNodeHistoryEntry(store, entry("https://one.example"), 10);
  addNodeHistoryEntry(store, entry("https://two.example"), 20);
  assert.deepEqual(removeNodeHistoryEntry(store, "https://one.example").map(item => item.url), ["https://two.example"]);
  clearNodeHistory(store);
  assert.deepEqual(loadNodeHistory(store), []);
  assert.equal(store.getItem("other"), "keep");
});

test("storage failures do not break node selection", () => {
  const unavailable = { getItem() { throw Error("blocked"); }, setItem() { throw Error("blocked"); }, removeItem() { throw Error("blocked"); } };
  assert.deepEqual(loadNodeHistory(unavailable), []);
  assert.equal(addNodeHistoryEntry(unavailable, entry("https://one.example")).length, 1);
  assert.deepEqual(removeNodeHistoryEntry(unavailable, "https://one.example"), []);
  assert.doesNotThrow(() => clearNodeHistory(unavailable));
});

test("legacy pin migrates once and local loopback stays in My server only", () => {
  const store = storage();
  const pin = { url: "https://node.example/old/path", nodeName: "Home", fingerprint: "ABCD-1234" };
  assert.deepEqual(migratePinnedNodeToHistory(store, pin, 10), [
    { url: "https://node.example", nodeName: "Home", fingerprint: "ABCD-1234", lastUsedAt: 10 },
  ]);
  migratePinnedNodeToHistory(store, { ...pin, nodeName: "Changed" }, 20);
  assert.equal(loadNodeHistory(store)[0].nodeName, "Home");
  assert.equal(store.getItem(NODE_HISTORY_MIGRATED_KEY), "1");

  const local = storage();
  migratePinnedNodeToHistory(local, { ...pin, url: "http://127.0.0.1:8088", nodeName: "My server" }, 10);
  assert.deepEqual(loadNodeHistory(local), []);
  assert.equal(isLoopbackNodeUrl("http://localhost:8088"), true);
  assert.equal(isLoopbackNodeUrl("https://node.example"), false);
});
