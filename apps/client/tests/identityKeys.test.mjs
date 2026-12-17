import assert from "node:assert/strict";
import test from "node:test";
import { loadPair, checkSnapshotRoot } from "../src/web/identityKeys.ts";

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
