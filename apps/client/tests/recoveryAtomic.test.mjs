import assert from "node:assert/strict";
import test from "node:test";
import { ApiFailure, crypto, WebEngine, WebStore, wasm, i18n, recovery } from "./webRecoveryHarness.mjs";

const current = { ...await crypto.generateIdentity(), device_id: "restored",
  identity_root_secret: (await crypto.generateIdentityRoot()).secret_b64 };
const old = { ...await crypto.generateIdentity(), device_id: "old" };
const original = await crypto.createRecoveryKey(), replacement = await crypto.createRecoveryKey();
const pkg = await recovery.packRecovery(crypto, original, current, [old]);
const session = { token: "session", user: { id: "alice", username: "alice" }, device_id: "temporary" };

function fixture({ challenge, failLogin, failRebind, changedOwner, status, primary, unreadable, abortHistory } = {}) {
  const writes = [], calls = [];
  const db = name => ({
    transaction() {
      const keys = [];
      const tx = { objectStore: () => ({ put: (_, key) => keys.push(key), delete: key => keys.push(key) }) };
      queueMicrotask(() => {
        if (abortHistory && name === "history") return tx.onabort();
        writes.push([name, keys]);
        tx.oncomplete();
      });
      return tx;
    }, close() {},
  });
  const store = Object.assign(new WebStore(), {
    profile: db("profile"), openHistory: async () => { store.history = db("history"); },
  });
  let active = pkg;
  const engine = Object.assign(Object.create(WebEngine.prototype), {
    store, nodeKey: "node", lifetime: new AbortController(), deviceId: "temporary",
    identity: JSON.parse(wasm.identity_generate()), deviceName: "web",
    api: {
      base: "https://node.test",
      async post(path, body) {
        calls.push(path);
        if (path.endsWith("/prepare")) {
          assert.equal(body.recovery_key_verifier, active.auth_verifier);
          return { ...active, revision: 1, user_id: changedOwner && active !== pkg ? "bob" : "alice" };
        }
        if (path.endsWith("/exchange")) {
          if (status && status !== 408 && status < 500) throw new ApiFailure(status, "rejected", "rejected");
          active = body.recovery;
          if (status) throw new ApiFailure(status, "timeout", "gateway failed");
          if (unreadable) return {};
          if (primary) return { session, strict: false };
          throw new TypeError("lost response");
        }
        if (path.endsWith("/login")) {
          if (failLogin) throw new TypeError("lost login");
          if (challenge) return { requires_2fa: true, challenge_token: "challenge" };
          return session;
        }
        if (path.endsWith("/2fa")) return session;
        if (path.endsWith("/rebind-device")) {
          if (failRebind) throw new ApiFailure(409, failRebind, "rebind failed");
          return {};
        }
        throw new Error(path);
      },
    },
    securityStatus: async () => { throw new Error("status unavailable"); },
    identityBindFields: async () => ({}), init: async () => {}, lockRatchet() {},
    emit() {}, startWs() {}, resyncPush() {}, stopWs() {},
    ensureIdentityBound: async () => {}, ensureDeviceKeyPublished: async () => calls.push("published"),
    adoptEscrowForHistory: async () => false, syncAll: async () => calls.push("sync"),
    redecryptHistory: async () => {}, refreshBlockedUsers: async () => {}, uploadIdentityEscrow: async () => {},
  });
  return { engine, store, calls, writes, recover: () => engine.recoverWithKey(replacement, "Alice", original, "new-password", "first-code") };
}

test("committed 2FA guidance is localized", () => {
  for (const language of ["en", "ru"]) {
    i18n.setLanguage(language);
    assert.match(i18n.t("recoveryCommitted2fa"), language === "ru" ? /новым паролем.*2FA/ : /new password.*2FA/);
  }
});

test("lost acknowledgement + ordinary 2FA restores history, root and device", async () => {
  const { engine, store, calls, writes, recover } = fixture({ challenge: true });
  await assert.rejects(recover(), /2FA/);
  const [pending] = [...store.settings.keys()];
  assert.ok(pending && !pending.includes("alice") && !store.scoped(pending));
  assert.doesNotMatch(store.getSetting(pending), /new-password|first-code/);
  assert.equal((await engine.login("alice", "new-password")).status, "two_factor");
  await engine.loginTwoFactor("challenge", "second-code");
  assert.equal(store.getSetting(pending), null);
  assert.equal(engine.deviceId, current.device_id);
  assert.ok(engine.identityRoot.secret_b64 === current.identity_root_secret);
  const encrypted = wasm.encrypt_message_json("chat", JSON.stringify({ body: "before", media_key_b64: "key", media_nonce_b64: "nonce" }),
    JSON.stringify([{ user_id: "alice", device_id: "old", public_key: old.public_b64 }]));
  assert.equal((await engine.openMediaPayload({ chat_id: "chat", e2e_json: encrypted })).body, "before");
  assert.ok(writes.some(([name, keys]) => name === "history" &&
    ["identity_secret", "identity_public", "device_id", "recovery_history"].every(k => keys.includes(k))));
  assert.deepEqual(calls.slice(-3), ["/api/auth/rebind-device", "published", "sync"]);
  assert.equal(calls.filter(p => p.endsWith("/exchange")).length, 1);
});

test("lost login retains pending only for this account and URL", async () => {
  const { store, recover } = fixture({ failLogin: true });
  await assert.rejects(recover());
  const [[key, raw]] = [...store.settings];
  for (const [url, username] of [["https://other.test", "alice"], ["https://node.test", "bob"], ["https://node.test", "Alice"]]) {
    const other = fixture();
    other.store.settings.set(key, raw);
    other.engine.api.base = url;
    await other.engine.finishAuth({ ...session, user: { id: username, username } }, undefined, [], true);
    assert.equal(other.engine.deviceId, "temporary");
    assert.ok(other.store.getSetting(key));
  }
  for (const invalid of [false, true]) {
    const next = fixture();
    next.store.settings.set(key, invalid ? "{" : raw);
    await next.engine.login("ALICE", "new-password");
    assert.equal(next.engine.deviceId, invalid ? "temporary" : "restored");
    assert.equal(next.store.getSetting(key), null);
  }
});

test("408 after commit probes once and restores history without another exchange", async () => {
  const { engine, calls, recover } = fixture({ status: 408 });
  await recover();
  assert.deepEqual(calls.slice(0, 4), ["/api/auth/recover/prepare", "/api/auth/recover/exchange",
    "/api/auth/recover/prepare", "/api/auth/login"]);
  assert.equal(calls.filter(p => p.endsWith("/exchange")).length, 1);
  assert.equal(engine.deviceId, current.device_id);
  assert.ok(engine.historyKeys().some(item => item.secret_b64 === old.secret_b64));
});

test("fallback status outage and primary strict hint", async () => {
  for (const primary of [true, false]) {
    const { recover } = fixture({ primary });
    assert.equal((await recover()).strict, !primary);
  }
  for (const options of [{ unreadable: true }, { status: 502 }]) {
    const { engine, recover, calls } = fixture(options);
    engine.securityStatus = async () => ({ backup_mode: "server" });
    assert.equal((await recover()).strict, false);
    assert.equal(calls.filter(p => p.endsWith("/exchange")).length, 1);
  }
  for (const status of [400, 401, 403, 409, 426, 429]) {
    const { recover, calls } = fixture({ status });
    await assert.rejects(recover(), /rejected/);
    assert.equal(calls.length, 2);
  }
});

test("changeRecovery rejects damaged history before fetching state or writing", async () => {
  for (const raw of ["{", "null", "{}", JSON.stringify([{ ...old, secret_b64: "bad" }])]) {
    const { engine, store, calls, writes } = fixture();
    engine.api.token = session.token;
    engine.identityRoot = await crypto.generateIdentityRoot();
    store.settings.set("recovery_history", raw);
    engine.api.json = async path => { calls.push(path); return { revision: 1 }; };
    await assert.rejects(engine.changeRecovery("rotate", "password", replacement), { message: i18n.t("recoveryInvalid") });
    assert.deepEqual(calls, []);
    assert.deepEqual(writes, []);
    assert.ok(store.getSetting("recovery_history") === raw);
  }
});

test("changeRecovery never overwrites conflicting current or history keys with escrow", async () => {
  for (const id of ["temporary", "old"]) {
    const { engine, store, calls, writes } = fixture();
    engine.api.token = session.token;
    engine.identityRoot = await crypto.generateIdentityRoot();
    const raw = JSON.stringify([old]);
    store.settings.set("recovery_history", raw);
    engine.api.json = async () => ({ revision: 1, identity_backup: { device_id: id, identity_secret: current.secret_b64 } });
    await assert.rejects(engine.changeRecovery("strict", "password", replacement), { message: i18n.t("recoveryInvalid") });
    assert.deepEqual(calls, []);
    assert.deepEqual(writes, []);
    assert.ok(store.getSetting("recovery_history") === raw);
  }
});

test("changeRecovery cannot overwrite history changed while checking the account", async () => {
  const { engine, store, calls, writes } = fixture();
  await store.openHistory();
  engine.api.token = session.token;
  engine.identityRoot = await crypto.generateIdentityRoot();
  store.settings.set("recovery_history", JSON.stringify([old]));
  engine.api.json = async () => ({ revision: 1 });
  engine.identityStatus = async () => {
    store.settings.set("recovery_history", "{");
    return {};
  };
  await assert.rejects(engine.changeRecovery("rotate", "password", replacement), { message: i18n.t("recoveryInvalid") });
  assert.deepEqual(calls, []);
  assert.deepEqual(writes, []);
  assert.equal(store.getSetting("recovery_history"), "{");
});

test("escrow adoption skips the current device and stores other devices separately", async () => {
  const { engine, store, writes } = fixture();
  await store.openHistory();
  engine.api.token = session.token;
  engine.me = session.user;
  const identity = engine.identity;
  delete engine.adoptEscrowForHistory;
  engine.api.get = async () => ({ device_id: engine.deviceId, identity_secret: old.secret_b64 });
  assert.equal(await engine.adoptEscrowForHistory(), false);
  assert.deepEqual(writes, []);
  engine.api.get = async () => ({ device_id: old.device_id, identity_secret: old.secret_b64 });
  assert.equal(await engine.adoptEscrowForHistory(), true);
  assert.equal(store.getSetting("escrow_device_id"), old.device_id);
  assert.equal(store.getSetting("identity_secret"), null);
  assert.ok(engine.identity === identity);
});

test("conflicting history and failed rebind leave old keys intact", async () => {
  for (const failRebind of [false, true]) {
    const { engine, store, writes } = fixture({ failRebind });
    store.settings.set("device_id", "previous");
    store.closeHistory = () => {}; // Inspect the account cache after rollback.
    const history = failRebind ? [old] : [old, { ...old, secret_b64: current.secret_b64 }];
    await assert.rejects(engine.finishAuth(session, current, history));
    assert.equal(store.getSetting("device_id"), "previous");
    assert.equal(store.getSetting("identity_root_secret"), null);
    assert.equal(store.getSetting("recovery_history"), null);
    assert.equal(engine.deviceId, "temporary");
    if (!failRebind) assert.equal(writes.length, 0);
  }
});

test("aborted history transaction leaves the device, root and session unchanged", async () => {
  const { engine, store, calls, writes } = fixture({ abortHistory: true });
  await assert.rejects(engine.finishAuth(session, current, [old]), /aborted/);
  assert.equal(engine.deviceId, "temporary");
  assert.equal(store.getSetting("identity_root_secret"), null);
  assert.equal(store.getSetting("session_v1"), null);
  assert.deepEqual(writes, []);
  assert.deepEqual(calls, []);
});

test("a replacement for a different account is never saved or used for login", async () => {
  const { calls, store, recover, writes } = fixture({ changedOwner: true });
  await assert.rejects(recover(), { message: i18n.t("recoveryCommitted") });
  assert.equal(calls.includes("/api/auth/login"), false);
  assert.equal(store.settings.size, 0);
  assert.deepEqual(writes, []);
});

for (const resume of [false, true]) {
  for (const code of ["conflict", "identity_already_bound"]) {
    test("pending after rebind error " + code + (resume ? " on resumed login" : " on fallback"), async () => {
      const { engine, store, recover } = fixture({ failRebind: code, challenge: resume });
      await assert.rejects(recover());
      if (resume) {
        const challenge = await engine.login("alice", "new-password");
        await assert.rejects(engine.loginTwoFactor(challenge.challenge_token, "second-code"), /rebind failed/);
      }
      const pending = [...store.settings.keys()].some(key => key.startsWith("pending_recovery_v1:"));
      assert.equal(pending, code !== "conflict");
    });
  }
}

test("failed active rebind restores prior keys and signs out the uncertain session", async () => {
  const { engine, store, calls } = fixture({ failRebind: "conflict" });
  await store.openHistory();
  engine.me = session.user;
  engine.api.token = session.token;
  const previous = engine.identity;
  const root = await crypto.generateIdentityRoot();
  engine.identityRoot = root;
  await store.saveKeyPair(previous.secret_b64, previous.public_b64, engine.deviceId);
  await store.saveKeyPair(root.secret_b64, root.public_b64);
  await store.setSetting("session_v1", JSON.stringify(session));
  engine.stopWs = () => calls.push("closed");
  engine.lockRatchet = () => calls.push("locked");
  const post = engine.api.post;
  engine.api.post = (...args) => {
    // A profile refresh can replace the user object without changing the session.
    engine.me = { ...engine.me };
    return post(...args);
  };
  await assert.rejects(engine.installIdentity(current.device_id, current.secret_b64, current.identity_root_secret), /rebind failed/);
  assert.equal(engine.deviceId, "temporary");
  assert.ok(engine.identity === previous && engine.identityRoot === root);
  assert.ok(store.getSetting("identity_secret") === previous.secret_b64);
  assert.ok(store.getSetting("identity_root_secret") === root.secret_b64);
  assert.equal(engine.me, null);
  assert.equal(engine.api.token, null);
  assert.equal(store.getSetting("session_v1"), null);
  assert.ok(calls.includes("closed") && calls.includes("locked"));
});
