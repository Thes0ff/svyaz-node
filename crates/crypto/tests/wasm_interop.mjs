// Rust → WASM interop probe.
//
// Run by `crates/crypto/tests/wasm_interop.rs`: it decrypts envelopes, media,
// backups, recovery packages and sealed history produced by the native Rust
// crate, then produces its own artefacts for Rust to decrypt. Both sides use the
// exact same `messeger-crypto` code, so a failure here means the browser build
// drifted from the desktop/Android clients.

import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const wasmDir = join(here, "..", "..", "..", "apps", "client", "src", "web", "wasm");

const [, , fixturesPath, outPath] = process.argv;
if (!fixturesPath || !outPath) {
  console.error("usage: node wasm_interop.mjs <fixtures.json> <out.json>");
  process.exit(2);
}

const wasm = await import(pathToFileURL(join(wasmDir, "messeger_crypto.js")).href);
await wasm.default({ module_or_path: new Uint8Array(readFileSync(join(wasmDir, "messeger_crypto_bg.wasm"))) });

const fixtures = JSON.parse(readFileSync(fixturesPath, "utf8"));
const problems = [];
const check = (name, actual, expected) => {
  if (actual !== expected) problems.push(`${name}: ожидалось ${JSON.stringify(expected)}, получено ${JSON.stringify(actual)}`);
};

// -- native → browser ---------------------------------------------------------

const payloadJson = wasm.decrypt_message_json(
  fixtures.identity.secret_b64,
  fixtures.chat_id,
  fixtures.me_id,
  fixtures.device_id,
  fixtures.envelope,
);
check("native envelope body", JSON.parse(payloadJson).body, fixtures.payload_body);

const mediaPlain = wasm.decrypt_media_bytes(
  Uint8Array.from(Buffer.from(fixtures.media_ciphertext_b64, "base64")),
  fixtures.media_key_b64,
  fixtures.media_nonce_b64,
);
check(
  "native media bytes",
  Buffer.from(mediaPlain).toString("base64"),
  fixtures.media_plaintext_b64,
);

const importedBackup = JSON.parse(wasm.import_backup_json(fixtures.backup, fixtures.backup_password));
check("native backup device", importedBackup.device_id, fixtures.device_id);
check("native backup secret", importedBackup.secret_b64, fixtures.identity.secret_b64);

const unwrapped = JSON.parse(
  wasm.unwrap_identity_with_recovery_json(fixtures.recovery_key, fixtures.wrapped_backup),
);
check("native recovery wrap", unwrapped.secret_b64, fixtures.identity.secret_b64);

check(
  "native sealed history",
  wasm.open_sealed_history(fixtures.peer.secret_b64, fixtures.sealed_history),
  fixtures.sealed_plaintext,
);

// -- browser → native ---------------------------------------------------------

const fresh = JSON.parse(wasm.identity_generate());
const browserPayload = JSON.stringify({ body: "Привет из браузера", media_mime: null });
const browserEnvelope = wasm.encrypt_message_json(
  "chat-browser",
  browserPayload,
  JSON.stringify([
    { user_id: "user-web", device_id: "device-web", public_key: fresh.public_b64 },
  ]),
);
check(
  "browser envelope round trip",
  JSON.parse(
    wasm.decrypt_message_json(
      fresh.secret_b64,
      "chat-browser",
      "user-web",
      "device-web",
      browserEnvelope,
    ),
  ).body,
  "Привет из браузера",
);

const browserBackup = wasm.export_backup_json("пароль-браузера", "device-web", fresh.secret_b64);
const browserRecoveryKey = wasm.new_recovery_key();
const browserWrapped = wasm.wrap_identity_for_recovery_json(
  browserRecoveryKey,
  "device-web",
  fresh.secret_b64,
);
const browserSyncBundle = wasm.export_sync_bundle_json("sync-пароль", "история из браузера");
const browserSealed = wasm.seal_history_for_device(fixtures.peer.public_b64, "запечатано из браузера");
const browserMedia = wasm.encrypt_media_bytes(Uint8Array.from([0, 1, 2, 3, 250, 251, 252]));

const out = {
  identity: fresh,
  envelope: browserEnvelope,
  chat_id: "chat-browser",
  me_id: "user-web",
  device_id: "device-web",
  payload_body: "Привет из браузера",
  backup: browserBackup,
  backup_password: "пароль-браузера",
  recovery_key: browserRecoveryKey,
  wrapped_backup: browserWrapped,
  sync_bundle: browserSyncBundle,
  sync_plaintext: "история из браузера",
  sync_passphrase: "sync-пароль",
  sealed_history: browserSealed,
  sealed_plaintext: "запечатано из браузера",
  media_ciphertext_b64: Buffer.from(browserMedia.ciphertext).toString("base64"),
  media_key_b64: browserMedia.key_b64,
  media_nonce_b64: browserMedia.nonce_b64,
  media_plaintext_b64: Buffer.from([0, 1, 2, 3, 250, 251, 252]).toString("base64"),
  problems,
};

writeFileSync(outPath, JSON.stringify(out, null, 2));
if (problems.length > 0) {
  console.error(problems.join("\n"));
  process.exit(1);
}
