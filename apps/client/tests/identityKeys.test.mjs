import assert from "node:assert/strict";
import test from "node:test";
import { loadPair, checkSnapshotRoot } from "../src/web/identityKeys.ts";
import { packRecovery, openRecovery } from "../src/web/recovery.ts";
import * as wasm from "../src/web/wasm/messeger_crypto.js";
import { readFileSync } from "node:fs";

test("strict recovery: v1 and v2 retain independent device identities and reject damage", async () => {
  wasm.initSync({module: readFileSync(new URL('../src/web/wasm/messeger_crypto_bg.wasm', import.meta.url))});
  const crypto = {
    derivePublic: wasm.identity_public,
    deriveIdentityRootPublic: wasm.identity_root_public,
    recoveryVerifier: wasm.recovery_verifier,
    wrapIdentityForRecovery: wasm.wrap_identity_for_recovery_json,
    wrapIdentityForRecoveryWithRoot: wasm.wrap_identity_for_recovery_with_root_json,
    unwrapIdentityWithRecovery: (...args) => JSON.parse(wasm.unwrap_identity_with_recovery_json(...args)),
  };
  const key = wasm.new_recovery_key();
  const first = {device_id:'A',secret_b64:JSON.parse(wasm.identity_generate()).secret_b64};
  const active = {device_id:'B',secret_b64:JSON.parse(wasm.identity_generate()).secret_b64,
    identity_root_secret:JSON.parse(wasm.identity_root_generate()).secret_b64};
  const legacy = crypto.wrapIdentityForRecovery(key,'A',first.secret_b64);
  const v1 = await openRecovery(crypto,key,{version:1,wrapped_backup:legacy});
  assert.equal(v1.current.secret_b64,first.secret_b64);
  assert.equal(v1.history.length,0);
  const v2 = await packRecovery(crypto,key,active,[first,first]);
  const restored = await openRecovery(crypto,key,v2);
  assert.equal(restored.history.length,1);
  assert.equal(restored.history[0].secret_b64,first.secret_b64);
  assert.deepEqual(restored.current,active);
  await assert.rejects(openRecovery(crypto,wasm.new_recovery_key(),v2));
  await assert.rejects(openRecovery(crypto,key,{...v2,wrapped_backup:legacy}));
  await assert.rejects(openRecovery(crypto,key,{...v2,version:3}));
  await assert.rejects(packRecovery(crypto,key,active,[{...first,device_id:'B'}]));
});

test("wave1b: intact secret repairs a missing or damaged public key", async () => {
  const generate = () => assert.fail("unexpected key rotation");
  const derive = async secret => `public:${secret}`;
  for (const pub of [null, "wrong"]) {
    assert.deepEqual(await loadPair("original", pub, derive, generate), {
      secret_b64: "original", public_b64: "public:original",
    });
  }
  await assert.rejects(loadPair(null, "orphan", derive, generate), /приватный ключ/);
  await assert.rejects(loadPair("broken", null, async () => { throw Error("bad key"); }, generate), /bad key/);
});

test("wave1b: snapshot requires the account's bound root", () => {
  checkSnapshotRoot("local", "local");
  checkSnapshotRoot(null, "local");
  assert.throws(() => checkSnapshotRoot("other", "local"), /Импортируйте/);
});
