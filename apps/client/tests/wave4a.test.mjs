import * as i18n from "../src/i18n.ts";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";

// Run the actual store and engine methods without loading browser-only dependencies.
function load(name) {
  const source = readFileSync(new URL(`../src/web/${name}.ts`, import.meta.url), "utf8");
  const js = ts.transpile(source, { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 });
  const exports = {};
  const mocks = { pageBridge: "", ApiFailure: Error, resolveMediaMime: () => "image/png",
    mergePeerPresenceState: () => ({}), diag: { warn() {} } };
  new Function("exports", "require", js)(exports, id => id.endsWith("/i18n.ts") ? i18n : mocks);
  return exports;
}
const { WebStore } = load("db");
const { WebEngine } = load("engine");
const row = { id: "m", chat_id: "c", media_id: "b", seq: 1, created_at: 1, body: "old" };

function fixture() {
  const store = new WebStore();
  store.messages.set("m", row);
  store.chats.set("c", { id: "c", cleared_before_seq: 0, last_seq: 2, pinned_message_id: "m" });
  const writes = [];
  store.history = {
    transaction(names) {
      const tx = { objectStore(name) {
        assert.ok(names.includes(name));
        function read(result) {
          const req = { result };
          queueMicrotask(() => req.onsuccess());
          return req;
        }
        return {
          index: () => ({ getAll: () => read([...store.messages.values()]) }),
          get: id => read(name === "messages" ? store.messages.get(id) : store.chats.get(id)),
          getAll: () => read([]),
          delete: id => writes.push([name, id]),
          put: value => writes.push([name, value]),
        };
      } };
      setImmediate(() => this.fail ? tx.onabort() : tx.oncomplete?.());
      return tx;
    },
  };
  const engine = Object.assign(Object.create(WebEngine.prototype), {
    store, api: { post: async () => writes.push("ack") },
    emit() {}, emitChats() {}, emitStorage() {}, emitFileProgress() {},
    emitIntegrity: () => writes.push("integrity"),
  });
  return { store, engine, writes };
}

test("PWA refuses direct and group sends before posting if a recipient has no key", async () => {
  for (const kind of ["direct", "group"]) {
    const { engine, store, writes } = fixture();
    store.chats.set("c", { id: "c", kind, is_channel: false, is_official: false });
    engine.requireMe = () => ({ id: "me" });
    engine.requireIdentity = () => ({ public_b64: "mine" });
    engine.api.get = async () => [
      ...(kind === "group" ? [{ user_id: "peer", public_key: "key", devices: [] }] : []),
      { user_id: "missing", public_key: null, devices: [] },
    ];
    await assert.rejects(engine.sendText("c", "секрет", null), /ключом E2E/);
    assert.deepEqual(writes, []);
  }
});

test("wave4a_ws_delete_keeps_cursor", async () => {
  const { engine, store } = fixture();
  await engine.handleServerEvent({ type: "message_deleted", data: { chat_id: "c", message_id: "m", deleted_at: 42 } });
  assert.equal(store.message("m"), null);
  assert.equal(store.deletedCursor("c"), 0);
});

test("wave4a_atomic_clear", async () => {
  for (const snapshot of [false, true]) {
    const { store, writes } = fixture();
    store.messages.set("n", { ...row, id: "n", seq: 2, body: "new" });
    const clear = () => snapshot ? store.upsertChat({ id: "c", cleared_before_seq: 1 }) : store.applyClearedBoundary("c", 1);
    store.history.fail = true;
    await assert.rejects(clear(), /aborted/);
    assert.equal(store.chat("c").cleared_before_seq, 0);
    assert.ok(store.message("m"));
    store.history.fail = false;
    const controller = new AbortController();
    store.downloadAborts.set("m", controller);
    writes.length = 0;
    await clear();
    assert.ok(controller.signal.aborted);
    assert.equal(store.message("m"), null);
    assert.equal(store.chat("c").last_message, "new");
    assert.equal(store.chat("c").pinned_message_id, null);
    assert.deepEqual(writes.map(([name]) => name).sort(), ["chats", "media", "messages", "previews", "uploads"]);
  }
});

test("wave4a_late_download", async () => {
  const { engine, store, writes } = fixture();
  store.hasMedia = async () => false;
  store.upsertMessage = async message => store.messages.set(message.id, message);
  engine.fetchMediaWithResume = async () => {
    store.messages.delete("m");
    return { kind: "ok", bytes: new Uint8Array([1]) };
  };
  assert.equal(await engine.downloadMedia({ ...row, media: { media_id: "b" } }, null, row), null);
  assert.deepEqual(writes, []);
  store.messages.set("m", row);
  engine.streamBlob = async () => {
    store.messages.set("m", { ...row, media_id: "replacement" });
    return new Uint8Array([1]);
  };
  await assert.rejects(engine.downloadFile("m"), /отменена/);
  assert.deepEqual(writes, []);
});

test("wave4a_envelope_failure", async () => {
  for (const reason of ["нет ключа", "повреждение"]) {
    const { engine, store, writes } = fixture();
    store.messages.set("m", { ...row, encrypted: true, e2e_json: "{}" });
    engine.decryptPayload = async () => { throw new Error(reason); };
    engine.streamBlob = async () => new Uint8Array([1]);
    store.upsertMessage = async message => store.messages.set(message.id, message);
    engine.downloadedFileOf = () => ({});
    await assert.rejects(engine.downloadFile("m"), new RegExp(reason));
    const data = { message_id: "m", chat_id: "c", media: { media_id: "b" } };
    await engine.handleMediaAvailable(data);
    await engine.deliverMedia(data);
    assert.deepEqual(writes, reason === "нет ключа" ? [] : Array(3).fill("integrity"));
  }
  const { engine, writes } = fixture();
  engine.streamBlob = async () => new Uint8Array([1]);
  engine.downloadedFileOf = () => ({});
  await engine.downloadFile("m");
  assert.deepEqual(writes.map(item => Array.isArray(item) ? item[0] : item), ["media", "messages", "ack"]);
});
