import assert from "node:assert/strict";
import test from "node:test";
import { crypto, i18n, recovery } from "./webRecoveryHarness.mjs";

const current = { ...await crypto.generateIdentity(), device_id: "current" };
const old = { ...await crypto.generateIdentity(), device_id: "old" };
const key = await crypto.createRecoveryKey();
const invalid = { message: i18n.t("recoveryInvalid") };

test("recovery caps additional devices after deduplication", async () => {
  const devices = Array.from({ length: 65 }, (_, i) => ({ ...old, device_id: String(i) }));
  let wraps = 0;
  const counted = { ...crypto, wrapIdentityForRecovery: (...args) => {
    wraps++;
    return crypto.wrapIdentityForRecovery(...args);
  } };
  await assert.rejects(recovery.packRecovery(counted, key, current, devices), invalid);
  assert.equal(wraps, 0);
  assert.equal(recovery.uniqueHistory(current, [...devices.slice(0, 64), devices[0]]).length, 64);
});

test("pack rejects malformed device IDs, secrets, roots and extra history roots", async () => {
  for (const device_id of ["", " old", "old ", "я".repeat(65), 7]) {
    await assert.rejects(recovery.packRecovery(crypto, key, { ...current, device_id }, []), invalid);
    await assert.rejects(recovery.packRecovery(crypto, key, current, [{ ...old, device_id }]), invalid);
  }
  for (const value of ["", 7, "x".repeat(65), "AQ=="]) {
    await assert.rejects(recovery.packRecovery(crypto, key, { ...current, identity_root_secret: value }, []), invalid);
    await assert.rejects(recovery.packRecovery(crypto, key, { ...current, secret_b64: value }, []), invalid);
    await assert.rejects(recovery.packRecovery(crypto, key, current, [{ ...old, secret_b64: value }]), invalid);
  }
  for (const identity_root_secret of ["", false, old.secret_b64]) {
    await assert.rejects(recovery.packRecovery(crypto, key, current, [{ ...old, identity_root_secret }]), invalid);
  }
});

test("opening validates legacy IDs and rejects repeated manifest entries", async () => {
  for (const id of [" old", "я".repeat(65)]) {
    const wrapped_backup = await crypto.wrapIdentityForRecovery(key, id, old.secret_b64);
    await assert.rejects(recovery.openRecovery(crypto, key, { version: 1, wrapped_backup }), invalid);
  }
  const blob = await crypto.wrapIdentityForRecovery(key, old.device_id, old.secret_b64);
  const manifest = JSON.stringify({ version: 2, device_id: current.device_id, history: [blob, blob] });
  const wrapped_backup = await crypto.wrapIdentityForRecovery(key, manifest, current.secret_b64);
  await assert.rejects(recovery.openRecovery(crypto, key, { version: 2, wrapped_backup }), invalid);
});
