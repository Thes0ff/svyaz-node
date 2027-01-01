import * as i18n from "../src/i18n.ts";
import assert from "node:assert/strict";
import { getEventListeners } from "node:events";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";

// Run the actual store and engine methods without loading browser-only dependencies.
function load(name) {
  const source = readFileSync(new URL(`../src/web/${name}.ts`, import.meta.url), "utf8");
  const js = ts.transpile(source, { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 });
  const exports = {};
  const mocks = { pageBridge: "", ApiFailure: Error, resolveMediaMime: () => "image/png",
    decryptMedia: async bytes => bytes, sha256: async () => "digest",
    mergePeerPresenceState: () => ({}), diag: { warn() {} } };
  new Function("exports", "require", js)(exports, id => id.endsWith("/i18n.ts") ? i18n : mocks);
  return exports;
}
const { WebStore } = load("db");
const { WebEngine } = load("engine");
test("web contact lookup preserves case and encodes Unicode and literal search characters", async () => {
  const calls = [];
  const engine = Object.assign(Object.create(WebEngine.prototype), {
    api: {
      get: async path => calls.push(new URL(path, "https://localhost").searchParams.get("q")),
      post: async (path, body) => calls.push([path, body]),
    },
    storeChat: dto => dto,
  });
  await engine.searchUsers("  @3PeX  ");
  await engine.searchUsers(" Александр_%\\ ");
  await engine.directorySearch(" User@Node.Domain ");
  await engine.createChat("3Pex");
  await engine.addMember("group", "Alice@node");
  assert.deepEqual(calls, ["@3PeX", "Александр_%\\", "User@Node.Domain",
    ["/api/chats", { peer_username: "3Pex" }],
    ["/api/chats/group/members", { username: "Alice@node" }],
  ]);
});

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

test("PWA deferred video reports resumed bytes and decrypts before becoming local", async () => {
  const { engine, store } = fixture();
  store.messages.set("m", { ...row, media_state: "deferred", media_kind: "video" });
  store.hasMedia = async () => false;
  engine.openMediaPayload = async () => ({ media_key_b64: "k", media_nonce_b64: "n" });
  engine.emitMessage = () => {};
  const events = [];
  delete engine.emitFileProgress;
  engine.emit = event => { if (event.type === "file_download_progress") events.push(event.data); };
  engine.api.stream = async (_, signal, headers) => {
    if (headers) {
      assert.equal(headers.Range, "bytes=2-");
      return new Response(new Uint8Array([3, 4]), { status: 206, headers: { "Content-Range": "bytes 2-3/4" } });
    }
    let first = true;
    return new Response(new ReadableStream({ pull(c) {
      if (first) c.enqueue(new Uint8Array([1, 2]));
      else c.error(Error("offline"));
      first = false;
    } }));
  };
  const result = await engine.downloadDeferredMedia("m");
  assert.equal(result.status, "local");
  assert.equal(result.size_bytes, 4);
  assert.ok(events.some(e => e.received === 2 && e.total === 0));
  assert.ok(events.some(e => e.stage === "downloading" && e.received === 4 && e.total === 4));
  assert.equal(events.at(-1).stage, "decrypting");
});

test("PWA deferred network failure rejects and releases the download lock", async () => {
  const { engine, store } = fixture();
  store.hasMedia = async () => false;
  engine.api.stream = async () => { throw Error("offline"); };
  await assert.rejects(engine.downloadDeferredMedia("m"), /загрузить/);
  assert.equal(store.downloadAborts.size, 0);
});

test("PWA does not assemble a short range as a complete video", async () => {
  const { engine } = fixture();
  const offsets = [];
  engine.api.stream = async (_, signal, headers) => {
    offsets.push(headers?.Range);
    return headers ? new Response(new Uint8Array([3, 4]), {
      status: 206, headers: { "Content-Range": "bytes 2-3/4" },
    }) : new Response(new Uint8Array([1, 2]), { headers: { "Content-Length": "4" } });
  };
  const result = await engine.fetchMediaWithResume("video");
  assert.deepEqual(offsets, [undefined, "bytes=2-"]);
  assert.deepEqual(result.bytes, new Uint8Array([1, 2, 3, 4]));
});

test("PWA downloads without AbortSignal.any and removes the abort listener", async () => {
  const { engine } = fixture();
  const { signal } = new AbortController();
  const original = AbortSignal.any;
  try {
    AbortSignal.any = undefined;
    engine.api.stream = async () => new Response("ok");
    const result = await engine.fetchMediaWithResume("video", signal);
    assert.equal(result.kind, "ok");
    assert.equal(getEventListeners(signal, "abort").length, 0);
  } finally {
    AbortSignal.any = original;
  }
});

test("PWA discards a mismatched or missing Content-Range and restarts at zero", async () => {
  for (const headers of [{ "Content-Range": "bytes 1-2/4" }, {}]) {
    const { engine } = fixture();
    const offsets = [];
    engine.api.stream = async (_, signal, request) => {
      offsets.push(request?.Range);
      if (offsets.length === 1) return new Response("ab", { headers: { "Content-Length": "4" } });
      if (offsets.length === 2) return new Response("bc", { status: 206, headers });
      return new Response("abcd");
    };
    const result = await engine.fetchMediaWithResume("video");
    assert.deepEqual(offsets, [undefined, "bytes=2-", undefined]);
    assert.equal(new TextDecoder().decode(result.bytes), "abcd");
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
  for (const error of [
    Object.assign(new Error("missing key"), { code: "no_wrapped_key" }),
    new Error("нет ключа"),
    new Error("повреждение"),
  ]) {
    const { engine, store, writes } = fixture();
    store.messages.set("m", { ...row, encrypted: true, e2e_json: "{}" });
    engine.decryptPayload = async () => { throw error; };
    engine.streamBlob = async () => new Uint8Array([1]);
    store.upsertMessage = async message => store.messages.set(message.id, message);
    engine.downloadedFileOf = () => ({});
    await assert.rejects(engine.downloadFile("m"), new RegExp(error.message));
    const data = { message_id: "m", chat_id: "c", media: { media_id: "b" } };
    await engine.handleMediaAvailable(data);
    await engine.deliverMedia(data);
    assert.deepEqual(writes, error.code === "no_wrapped_key" ? [] : Array(3).fill("integrity"));
  }
  const { engine, writes } = fixture();
  engine.streamBlob = async () => new Uint8Array([1]);
  engine.downloadedFileOf = () => ({});
  await engine.downloadFile("m");
  assert.deepEqual(writes.map(item => Array.isArray(item) ? item[0] : item), ["media", "messages", "ack"]);
});
