import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";
import * as i18n from "../src/i18n.ts";
import * as wasm from "../src/web/wasm/messeger_crypto.js";

const read = path => readFileSync(new URL("../src/web/" + path, import.meta.url));
await wasm.default({ module_or_path: read("wasm/messeger_crypto_bg.wasm") });

// Exercise the actual engine methods and WASM without starting a browser session.
function load(file, imports) {
  const source = read(file).toString().replace("import.meta.url", JSON.stringify(import.meta.url));
  const js = ts.transpile(source, { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 });
  const exports = {};
  Function("exports", "require", js)(exports, id => imports[id] ?? {});
  return exports;
}
const crypto = load("crypto.ts", { "./wasm/messeger_crypto.js": wasm });
const { WebEngine } = load("engine.ts", {
  "./crypto": crypto, "./api": { ApiFailure: class extends Error {} }, "../i18n.ts": i18n,
});
const current = JSON.parse(wasm.identity_generate());
const old = JSON.parse(wasm.identity_generate());
const envelope = wasm.encrypt_message_json("chat", JSON.stringify({
  body: "history", media_key_b64: "key", media_nonce_b64: "nonce",
}), JSON.stringify([{ user_id: "alice", device_id: "old", public_key: old.public_b64 }]));
const view = { id: "message", chat_id: "chat", e2e_json: envelope };
const dto = { id: view.id, chat_id: view.chat_id, kind: "text", e2e: JSON.parse(envelope) };

test("WASM NoWrappedKey has a stable code and retains the Russian hint", () => {
  assert.throws(() => wasm.decrypt_message_json(current.secret_b64, "chat", "alice", "new", envelope),
    error => /^no_wrapped_key: /.test(String(error)) && String(error).includes("нет ключа"));
});

for (const language of ["en", "ru"]) {
  test(`PWA ${language} tries history and escrow only for missing device keys`, async () => {
    i18n.setLanguage(language);
    const alerts = [];
    let saved;
    const engine = Object.assign(Object.create(WebEngine.prototype), {
      requireMe: () => ({ id: "alice" }),
      requireIdentity: () => current,
      deviceId: "new",
      historyKeys: () => [{ device_id: "other", ...current }, { device_id: "old", ...old }],
      makeView: (_, options) => options,
      store: {
        getSetting: () => null,
        upsertMessage: view => { saved = view; return true; },
        message: () => saved,
      },
      emitIntegrity: id => alerts.push(id),
    });
    assert.equal((await engine.openMediaPayload(view)).body, "history");
    assert.equal((await engine.ingestMessage(dto)).body, "history");
    engine.historyKeys = () => [];
    await assert.rejects(engine.openMediaPayload(view));
    assert.equal((await engine.ingestMessage(dto)).decryptError, "нет ключа для текущего пользователя");
    assert.deepEqual(alerts, []);
    engine.store.getSetting = key => key === "escrow_device_id" ? "old" : old.secret_b64;
    assert.equal((await engine.openMediaPayload(view)).body, "history");
    // A matching device ID with the wrong secret must stop before escrow.
    engine.historyKeys = () => [{ device_id: "old", ...current }];
    await assert.rejects(engine.openMediaPayload(view));
    assert.deepEqual(alerts, ["message"]);
  });
}

test("PWA integrity failure on the primary device key never tries fallback keys", async () => {
  i18n.setLanguage("en");
  const damaged = JSON.parse(wasm.encrypt_message_json("chat", JSON.stringify({ body: "secret" }),
    JSON.stringify([{ user_id: "alice", device_id: "new", public_key: current.public_b64 }])));
  damaged.ciphertext = (damaged.ciphertext[0] === "A" ? "B" : "A") + damaged.ciphertext.slice(1);
  const alerts = [];
  let saved;
  let fallbackLookups = 0;
  const engine = Object.assign(Object.create(WebEngine.prototype), {
    requireMe: () => ({ id: "alice" }),
    requireIdentity: () => current,
    deviceId: "new",
    historyKeys: () => { fallbackLookups += 1; return [{ device_id: "old", ...old }]; },
    makeView: (_, options) => options,
    store: {
      getSetting: key => key === "escrow_device_id" ? "old" : old.secret_b64,
      upsertMessage: message => { saved = message; return true; },
      message: () => saved,
    },
    emitIntegrity: id => alerts.push(id),
  });
  const failure = await engine
    .openMediaPayload({ id: "damaged", chat_id: "chat", e2e_json: JSON.stringify(damaged) })
    .then(() => null, error => error);
  assert.ok(failure);
  assert.equal(fallbackLookups, 0);
  assert.deepEqual(alerts, ["damaged"]);
});
