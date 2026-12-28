import { russianSource } from './localizedSource.mjs';
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";
import { validAlbumId, visualKind } from "../src/mediaAlbum.ts";

const read = p => russianSource(readFileSync(new URL("../src/" + p, import.meta.url), "utf8"));
const app = read("App.tsx");
const engine = read("web/engine.ts");

// Run the production handlers with fake state and transport.
function compile(code, deps = {}) {
  const { outputText } = ts.transpileModule(code, { compilerOptions: { target: ts.ScriptTarget.ES2022 } });
  return Function(...Object.keys(deps), outputText + "\nreturn run;")(...Object.values(deps));
}

function method(name, deps, source = engine) {
  const start = source.search(new RegExp("^  (?:private )?(?:async )?" + name + "\\(", "m"));
  assert.ok(start >= 0, name);
  return compile("class Target {\n" + source.slice(start, source.indexOf("\n  }", start) + 4)
    + "\n}\nconst run = Target.prototype." + name, deps);
}

test("qa063_members", () => {
  const branch = app.split('case "group_invite_updated": {')[1].split("break;")[0];
  let calls = 0;
  const noop = () => {};
  const run = compile("function run(event) {" + branch + "}", {
    activeRef: { current: "open" }, setInviteRevision: noop, setInvites: noop,
    refreshInvites: noop, refreshChats: noop, refreshE2e: () => calls++,
  });
  for (const [chat_id, status] of [["other", "accepted"], ["open", "declined"], ["open", "accepted"]]) {
    run({ data: { chat_id, status } });
  }
  assert.equal(calls, 1);
});

test("qa063_clear_preview", async () => {
  const update = method("upsertChat", { STORE_CHATS: "chats", mergePeerPresenceState: () => ({}) }, read("web/db.ts"));
  const chat = { id: "c", cleared_before_seq: 4, last_seq: 4, last_message_at: 0,
    last_message: null, last_message_sender_id: null };
  const store = { chats: new Map([["c", chat]]), put: async () => {} };
  const row = await update.call(store, { ...chat, last_message: "Сообщение",
    last_message_sender_id: "me", last_message_at: 100 });
  assert.deepEqual([row.last_message, row.last_message_sender_id, row.last_message_at], [null, null, 0]);
});

test("qa063_forward_author", async () => {
  const me = { id: "a", username: "Alice" };
  const ctx = {
    requireMe: () => me, me, senderDisplayName: method("senderDisplayName"),
    store: { message: () => ({ sender_id: me.id, body: "hello" }) },
    sendText: (...args) => args[4],
  };
  assert.equal(await method("forwardMessage").call(ctx, "m", "c"), "Alice");
  assert.ok(!read("components/MessageBubble.tsx").includes("Переслано от {m.forwarded_from}"));
});

test("qa063_file_size", () => {
  const view = method("makeView", { CHUNKED_THRESHOLD: 1048576, validAlbumId, visualKind });
  const size = (size_bytes, media_plaintext_size, mediaSize) => view.call({}, {
    kind: "media", media: { kind: "file", size_bytes }, e2e: {},
  }, { payload: { media_plaintext_size }, mediaSize }).media_size;
  const legacy = size_bytes => view.call({}, {
    kind: "media", media: { kind: "file", size_bytes }, e2e: {},
  }, { payload: { media_key_b64: "key", media_nonce_b64: "nonce" } }).media_size;
  assert.equal(legacy(22), 6);
  assert.equal(legacy(12), 12);
  assert.equal(legacy(2000123), 2000123);
  assert.equal(size(22, 6), 6);
  assert.equal(size(22, undefined), 22);
  assert.equal(size(22, -1), 22);
  assert.equal(size(22, 1000), 22);
  assert.equal(size(22, undefined, 6), 6);
  assert.equal(size(2000123, 2000000), 2000000);
  assert.equal(engine.match(/media_plaintext_size: .*bytes.length/g)?.length, 2);
});

test("qa063_lightbox", () => {
  const box = read("components/Lightbox.tsx");
  const body = box.split("const point = { x: end.x - geo.center.x, y: end.y - geo.center.y };")[1].split("\n  };")[0];
  for (const pointerType of ["mouse", "touch"]) {
    let count = 0;
    const run = compile("function run(event) {" + body + "}", {
      lastTapRef: { current: null }, DOUBLE_TAP_MS: 320, DOUBLE_TAP_SLOP_PX: 32,
      point: { x: 0, y: 0 }, geo: {}, zoomRef: {}, toggledZoom: () => {}, applyZoom: () => count++,
    });
    run({ pointerType });
    assert.equal(count, 0);
    run({ pointerType });
    assert.equal(count, 1);
  }
  assert.ok(box.includes("двойной тап") && box.includes("двойной клик"));
});

test("qa063_later: both exits persist the current wizard version before reload", async () => {
  const { wizardDue, finishWizard } = await import('../src/permissions.ts');
  const storage = new Map();
  const store = { getItem: k => storage.get(k), setItem: (k,v) => storage.set(k,v) };
  for (const result of ['later','done']) {
    storage.clear();
    assert.equal(wizardDue(store), true);
    finishWizard(result, store);
    assert.equal(wizardDue(store), false);
    assert.equal(wizardDue(store, 2), true);
  }
  assert.doesNotThrow(() => finishWizard('later', {setItem(){throw Error()}}));
});

test("qa063_mobile_notice", () => {
  const css = read("styles.css").split(".toast.notice {").at(-1).split("}")[0];
  assert.ok(css.includes("top:") && css.includes("--safe-top") && css.includes("80px"));
  assert.ok(css.includes("pointer-events: none"));
});

test("qa063_revoked_logout", async () => {
  let posts = 0;
  const logout = method("logout");
  for (const token of [null, "valid"]) {
    const retired = await logout.call({ api: { token, post: async () => posts++ }, retire: () => true });
    assert.equal(retired, true);
    assert.equal(posts, token ? 1 : 0);
  }
});
