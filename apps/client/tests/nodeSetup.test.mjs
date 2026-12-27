// Node identity verification, setup-link parsing and TOFU lifecycle.
//
// The vector below is also pinned in `crates/server/tests/node_info_vector.rs`
// and was produced by the Rust node identity. If the canonical payload ever
// changes, both tests fail together — before an already-installed client can
// silently accept a node it should not trust.

import assert from "node:assert/strict";
import test from "node:test";
import { generateKeyPairSync, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  PINNED_NODE_KEY,
  blake3Hex,
  buildSetupLink,
  capabilityLabel,
  capabilityNames,
  checkPinnedNode,
  claimProblem,
  clearPinnedNode,
  fingerprintForPublicKey,
  loadPinnedNode,
  nodeIdForPublicKey,
  normalizeNodeInfo,
  parseNodeAddress,
  isLocalOrPrivateHost,
  localHttpRetry,
  fetchNodeInfo,
  bridgePath,
  inviteNodeAddress,
  socketUrl,
  parseSetupLink,
  pinnedFromInfo,
  savePinnedNode,
  signingPayload,
  verifyNodeInfo,
  verifyNodeInfoPayload,
  NodeSetupError,
} from "../src/nodeSetup.ts";

const b64ToBytes = (value) => new Uint8Array(Buffer.from(value, "base64"));

const PUBLIC_KEY = "GX9rI+FshTLGq8g4+s1ep4m+DHaykgM0A5v6iz02jWE=";
const NODE_ID = "svyaz1fs2zqgi4b6m23f5ut4jcz4yjme";

test("bridge URLs keep the home prefix for REST, WS, setup and invites", () => {
  const base = `https://vps.example/bridge/${NODE_ID}`;
  for (const url of [base, `${base}/`]) {
    assert.equal(parseNodeAddress(url), base);
    assert.equal(bridgePath(new URL(url).pathname), `/bridge/${NODE_ID}`);
    assert.equal(socketUrl(url), `wss://vps.example/bridge/${NODE_ID}/ws`);
    assert.equal(parseSetupLink(buildSetupLink({url, nodeId: NODE_ID, token: "0123456789"})).url, base);
    assert.equal(inviteNodeAddress(`svyaz-node://invite/ABC?url=${encodeURIComponent(url)}`), base);
  }
  assert.equal(inviteNodeAddress(`${base}/invite/ABC`), base);
  assert.equal(bridgePath("/bridge/not-a-node/"), "");
});
const FINGERPRINT = "2CB5-9819";
const SIGNATURE =
  "Rm/AyfOhvtVodxTpnee24uT6cxZsCgWHHBLcgrFmKv64rOwm0l6jVYoHhrPl59vUH/POHWNV/T10gqAHC4+bBg==";
const TIMESTAMP = 1_700_000_000_000;
const PAYLOAD = [
  "svyaz-node-info-v1",
  NODE_ID,
  PUBLIC_KEY,
  "Узел Вектор",
  "0.6.2",
  "invite_only",
  "off",
  "announcements,quic,sfu",
  "1",
  String(TIMESTAMP),
].join("\n");

function vector(overrides = {}) {
  return {
    node_id: NODE_ID,
    public_key: PUBLIC_KEY,
    fingerprint: FINGERPRINT,
    node_name: "Узел Вектор",
    version: "0.6.2",
    registration_mode: "invite_only",
    federation_mode: "off",
    capabilities: { sfu: true, turn: false, quic: true, announcements: true },
    setup_required: true,
    timestamp: TIMESTAMP,
    signature: SIGNATURE,
    ...overrides,
  };
}

function rejectsWith(code) {
  return (error) => {
    assert.ok(error instanceof NodeSetupError, `expected NodeSetupError, got ${error}`);
    assert.equal(error.code, code, error.message);
    return true;
  };
}

test("blake3 matches the reference implementation", () => {
  const encoder = new TextEncoder();
  assert.equal(
    blake3Hex(new Uint8Array(0)),
    "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
  );
  assert.equal(
    blake3Hex(encoder.encode("abc")),
    "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
  );
});

test("node id and fingerprint are derived from the public key", () => {
  const key = b64ToBytes(PUBLIC_KEY);
  assert.equal(key.length, 32);
  assert.equal(nodeIdForPublicKey(key), NODE_ID);
  assert.equal(fingerprintForPublicKey(key), FINGERPRINT);
});

test("canonical payload matches the Rust server byte for byte", () => {
  assert.equal(signingPayload(vector()), PAYLOAD);
  assert.deepEqual(capabilityNames(vector().capabilities), [
    "announcements",
    "quic",
    "sfu",
  ]);
});

test("federation mode is published verbatim and defaults to off", () => {
  for (const mode of ["off", "allowlist", "open"]) {
    const info = normalizeNodeInfo(vector({ federation_mode: mode }));
    assert.equal(info.federation_mode, mode);
    assert.ok(signingPayload(info).includes(`\n${mode}\n`));
  }
  // A node that predates the field is read as `off`; its signature no longer
  // matches this payload, so verification still rejects it.
  const { federation_mode, ...legacy } = vector();
  assert.equal(normalizeNodeInfo(legacy).federation_mode, "off");
});

test("a valid node answer verifies at its own timestamp", async () => {
  const info = await verifyNodeInfo(vector(), { now: TIMESTAMP });
  assert.equal(info.node_id, NODE_ID);
  assert.equal(info.fingerprint, FINGERPRINT);
});

test("raw proxy JSON is verified client-side, including node_id", async () => {
  const info = await verifyNodeInfoPayload("https://node.example/", vector(), { now: TIMESTAMP });
  assert.equal(info.node_id, NODE_ID);
  assert.equal(info.fingerprint, FINGERPRINT);
  await assert.rejects(
    verifyNodeInfoPayload(
      "https://node.example",
      vector({ node_id: "svyaz1aaaaaaaaaaaaaaaaaaaaaaaaaa" }),
      { now: TIMESTAMP },
    ),
    rejectsWith("node_id_mismatch"),
  );
});

test("the public profile is signed separately and survives TOFU storage", async () => {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const key = Buffer.from(publicKey.export({format: "jwk"}).x, "base64url");
  const answer = vector({
    public_key: key.toString("base64"), node_id: nodeIdForPublicKey(key), fingerprint: fingerprintForPublicKey(key),
    registration_mode: "closed",
    policies: { federation_policy: "disabled", guest_calls_enabled: true, max_upload_mb: 64, registration_mode: "closed" },
    branding: { accent_color: "#224466", description: "", display_name: "Дом", logo_url: "", rules_markdown: "# Правила\nТекст", support_label: "", support_url: "" },
    legal: { version: 3, require_acceptance: true, has_terms: true, has_privacy: true, contact: "abuse@node.example" },
  });
  const signed = text => sign(null, Buffer.from(text), privateKey).toString("base64");
  const sorted = value => JSON.stringify(value, Object.keys(value).sort());
  answer.signature = signed(signingPayload(answer));
  answer.profile_signature = signed(["svyaz-node-profile-v1", answer.signature, sorted(answer.policies), sorted(answer.branding), sorted(answer.legal)].join("\n"));
  const verified = await verifyNodeInfo(normalizeNodeInfo(answer), {now: TIMESTAMP});
  const pin = pinnedFromInfo("https://node.example", verified);
  assert.equal(pin.registrationMode, "closed");
  assert.equal(pin.legal.version, 3);
  assert.deepEqual(loadPinnedNode({getItem: () => JSON.stringify(pin)}).branding, answer.branding);
  answer.branding.support_url = "https://different.example";
  await assert.rejects(verifyNodeInfo(normalizeNodeInfo(answer), {now: TIMESTAMP}), rejectsWith("bad_signature"));
  answer.branding.support_url = "";
  answer.legal.version = 4;
  await assert.rejects(verifyNodeInfo(normalizeNodeInfo(answer), {now: TIMESTAMP}), rejectsWith("bad_signature"));
});

test("an older three-part profile signature still verifies without legal", async () => {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const key = Buffer.from(publicKey.export({format: "jwk"}).x, "base64url");
  const answer = vector({
    public_key: key.toString("base64"), node_id: nodeIdForPublicKey(key), fingerprint: fingerprintForPublicKey(key),
    registration_mode: "closed",
    policies: { federation_policy: "disabled", guest_calls_enabled: true, max_upload_mb: 64, registration_mode: "closed" },
    branding: { accent_color: "#224466", description: "", display_name: "Дом", logo_url: "", rules_markdown: "", support_label: "", support_url: "" },
  });
  const signed = text => sign(null, Buffer.from(text), privateKey).toString("base64");
  answer.signature = signed(signingPayload(answer));
  answer.profile_signature = signed(["svyaz-node-profile-v1", answer.signature, JSON.stringify(answer.policies), JSON.stringify(answer.branding)].join("\n"));
  const verified = await verifyNodeInfo(normalizeNodeInfo(answer), {now: TIMESTAMP});
  assert.equal(verified.legal, undefined);
});

test("a tampered signed field is rejected", async () => {
  await assert.rejects(
    verifyNodeInfo(vector({ node_name: "Чужой узел" }), { now: TIMESTAMP }),
    rejectsWith("bad_signature"),
  );
  await assert.rejects(
    verifyNodeInfo(vector({ registration_mode: "open" }), { now: TIMESTAMP }),
    rejectsWith("bad_signature"),
  );
  await assert.rejects(
    verifyNodeInfo(vector({ setup_required: false }), { now: TIMESTAMP }),
    rejectsWith("bad_signature"),
  );
});

test("a tampered timestamp is rejected even inside the clock window", async () => {
  await assert.rejects(
    verifyNodeInfo(vector({ timestamp: TIMESTAMP + 5_000 }), { now: TIMESTAMP }),
    rejectsWith("bad_signature"),
  );
});

test("a valid signature with a stale timestamp reports clock skew", async () => {
  await assert.rejects(
    verifyNodeInfo(vector(), { now: TIMESTAMP + 11 * 60 * 1000 }),
    rejectsWith("clock_skew"),
  );
  // Exactly ten minutes is still accepted.
  await verifyNodeInfo(vector(), { now: TIMESTAMP + 10 * 60 * 1000 });
});

test("a node id that does not belong to the key is blocked", async () => {
  await assert.rejects(
    verifyNodeInfo(
      vector({ node_id: "svyaz1aaaaaaaaaaaaaaaaaaaaaaaaaa" }),
      { now: TIMESTAMP },
    ),
    rejectsWith("node_id_mismatch"),
  );
});

test("a fingerprint that does not belong to the key is blocked", async () => {
  await assert.rejects(
    verifyNodeInfo(vector({ fingerprint: "0000-0000" }), { now: TIMESTAMP }),
    rejectsWith("fingerprint_mismatch"),
  );
});

test("a foreign key cannot vouch for the answer", async () => {
  const foreign = Buffer.alloc(32, 7).toString("base64");
  await assert.rejects(
    verifyNodeInfo(vector({ public_key: foreign, node_id: "svyaz1aaaaaaaaaaaaaaaaaaaaaaaaaa" }), {
      now: TIMESTAMP,
    }),
    (error) => error instanceof NodeSetupError,
  );
});

test("malformed base64 is rejected without throwing a raw error", async () => {
  await assert.rejects(
    verifyNodeInfo(vector({ public_key: "not base64" }), { now: TIMESTAMP }),
    rejectsWith("bad_key"),
  );
  await assert.rejects(
    verifyNodeInfo(vector({ signature: "***" }), { now: TIMESTAMP }),
    rejectsWith("bad_signature"),
  );
});

const SETUP_LINK =
  "svyaz-node://setup?url=http%3A%2F%2F192.168.2.10%3A8443" +
  `&node_id=${NODE_ID}&token=abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG`;

test("setup links decode url, node id and token", () => {
  assert.deepEqual(parseSetupLink(SETUP_LINK), {
    url: "http://192.168.2.10:8443",
    nodeId: NODE_ID,
    token: "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG",
  });
});

test("setup links survive copy-paste noise and legacy schemes", () => {
  assert.deepEqual(parseSetupLink(`  "${SETUP_LINK}"\n`)?.nodeId, NODE_ID);
  const legacy = SETUP_LINK.replace("svyaz-node://", "svyaz://");
  assert.equal(parseSetupLink(legacy)?.url, "http://192.168.2.10:8443");
  const upper = SETUP_LINK.replace("svyaz-node://setup", "SVYAZ-NODE://SETUP");
  assert.equal(parseSetupLink(upper)?.nodeId, NODE_ID);
});

test("a decoded setup link round-trips through the canonical builder", () => {
  const decoded = parseSetupLink(SETUP_LINK);
  assert.ok(decoded);
  const rebuilt = buildSetupLink(decoded);
  assert.deepEqual(parseSetupLink(rebuilt), decoded);
  assert.match(rebuilt, /^svyaz-node:\/\/setup\?/);
});

test("setup links validate every part and never echo the token", () => {
  for (const bad of ["&token=duplicate", "&url=https://another.example", "&unknown=1", "#fragment"]) {
    assert.equal(parseSetupLink(SETUP_LINK + bad), null);
  }
  for (const bad of ["user@setup", "@setup", "setup/extra", "setup:22"]) {
    assert.equal(parseSetupLink(SETUP_LINK.replace("://setup", `://${bad}`)), null);
  }
  assert.equal(parseSetupLink("https://example.com"), null);
  assert.equal(parseSetupLink("svyaz-node://invite/ABC"), null);
  assert.equal(parseSetupLink(SETUP_LINK.replace("&token=", "&tok=")), null);
  assert.equal(parseSetupLink(SETUP_LINK.replace(NODE_ID, "svyaz1bad")), null);
  assert.equal(
    parseSetupLink(SETUP_LINK.replace("http%3A%2F%2F192.168.2.10%3A8443", "ftp%3A%2F%2Fx")),
    null,
  );
  const missing = SETUP_LINK.replace(/&token=[^&]+/, "");
  assert.equal(parseSetupLink(missing), null);
});

test("plain addresses are normalised and unsafe schemes rejected", () => {
  assert.equal(parseNodeAddress("https://chat.example.com/"), "https://chat.example.com");
  assert.equal(parseNodeAddress(" http://192.0.2.10:8443 "), null);
  assert.equal(parseNodeAddress("chat.example.com"), "https://chat.example.com");
  assert.equal(parseNodeAddress("https://chat.example.com/base/"), "https://chat.example.com/base");
  assert.equal(parseNodeAddress("ws://chat.example.com"), null);
  assert.equal(parseNodeAddress("javascript:alert(1)"), null);
  assert.equal(parseNodeAddress("https://user:pass@chat.example.com"), null);
  assert.equal(parseNodeAddress(""), null);
  assert.equal(parseNodeAddress("two words"), null);
});

test("LAN hosts only for HTTP and WS", () => {
  for (const host of ["127.255.255.255", "localhost", "[::1]", "10.0.0.0", "172.16.0.0", "172.31.255.255", "192.168.0.188", "169.254.1.1", "pc.home.local"]) {
    assert.ok(isLocalOrPrivateHost(host), host);
    assert.equal(socketUrl(`http://${host}`), `ws://${host}/ws`);
  }
  for (const host of ["172.15.0.1", "172.32.0.1", "169.255.0.1", "192.168.0.1.evil.com", "node.example.ru", "8.8.8.8", "user@localhost", "localhost@evil.com", "pc.local.test", ".local", "-pc.local", "a..local", "127.1", "0177.0.0.1", "2130706433", "10.256.0.1", "[fc00::1]", "[::ffff:127.0.0.1]"]) {
    assert.equal(isLocalOrPrivateHost(host), false, host);
    assert.equal(parseNodeAddress(`http://${host}`), null, host);
    assert.throws(() => socketUrl(`http://${host}`));
  }
  assert.equal(parseSetupLink(SETUP_LINK.replace("192.168.2.10", "example.com")), null);
});

test("bare LAN addresses, explicit ports and HTTPS retry", () => {
  for (const [input, expected] of [
    [" 192.168.0.188/// ", "http://192.168.0.188:8088"], ["::1", "http://[::1]:8088"],
    ["PC.local", "http://pc.local:8088"], ["localhost:9000", "http://localhost:9000"],
    ["192.168.0.188:8088", "http://192.168.0.188:8088"], ["node.example.ru:8443", "https://node.example.ru:8443"],
    ["https://10.0.0.1/", "https://10.0.0.1"], ["http://pc.local", "http://pc.local"],
  ]) assert.equal(parseNodeAddress(input), expected);
  assert.equal(localHttpRetry("https://pc.local"), "http://pc.local:8088");
  assert.equal(localHttpRetry("https://10.0.0.1:9000/path"), "http://10.0.0.1:9000/path");
  assert.equal(localHttpRetry("https://example.com"), null);
});

test("node probe refuses redirects and hides browser errors", async (t) => {
  const mock = t.mock.method(globalThis, "fetch", async () => { throw Error("Failed to fetch"); });
  await assert.rejects(fetchNodeInfo("http://example.com"), /HTTPS/);
  assert.equal(mock.mock.callCount(), 0);
  await assert.rejects(fetchNodeInfo("http://pc.local"), /Wi-Fi.*VPN.*8088/);
  assert.equal(mock.mock.calls[0].arguments[1].redirect, "error");
});

function memoryStorage() {
  const map = new Map();
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => map.set(key, value),
    removeItem: (key) => map.delete(key),
    map,
  };
}

test("TOFU: first contact, repeat match, key change and reset", async () => {
  const NODE_URL = "https://chat.example.com";
  const info = await verifyNodeInfo(vector(), { now: TIMESTAMP });
  const storage = memoryStorage();
  assert.equal(checkPinnedNode(null, info), "first");

  const pin = pinnedFromInfo(NODE_URL, info, TIMESTAMP);
  savePinnedNode(storage, pin);
  const stored = loadPinnedNode(storage);
  assert.equal(stored?.publicKey, PUBLIC_KEY);
  assert.equal(stored?.nodeId, NODE_ID);
  assert.equal(stored?.fingerprint, FINGERPRINT);
  assert.equal(stored?.registrationMode, "invite_only");
  assert.deepEqual(stored?.capabilities, vector().capabilities);
  assert.equal(checkPinnedNode(stored, info, NODE_URL), "match");

  const moved = { ...info, node_name: "Узел переехал" };
  assert.equal(
    checkPinnedNode(stored, moved, "https://other.example.com"),
    "match",
    "same key on a new address",
  );

  // The same node id (or the same address) with another key is an attack or a
  // reinstall: the user must confirm the new fingerprint explicitly.
  const rotated = vector({ public_key: Buffer.alloc(32, 9).toString("base64") });
  const changed = { ...info, public_key: rotated.public_key };
  assert.equal(checkPinnedNode(stored, changed, NODE_URL), "changed");
  assert.equal(checkPinnedNode(stored, changed, "https://other.example.com"), "changed");

  // An unrelated node at another address is a normal first contact, not a
  // key swap. Key CHANGE is only alarming for the node the user already chose.
  const second = {
    ...changed,
    node_id: "svyaz1fs2zqgi4b6m23f5ut4jcz4yjmf",
    fingerprint: "AAAA-BBBB",
  };
  assert.equal(checkPinnedNode(stored, second, "https://second.example.com"), "first");

  clearPinnedNode(storage);
  assert.equal(storage.getItem(PINNED_NODE_KEY), null);
  assert.equal(checkPinnedNode(loadPinnedNode(storage), info), "first");
});

test("a corrupt pin is ignored instead of crashing the login screen", () => {
  const storage = memoryStorage();
  storage.setItem(PINNED_NODE_KEY, "{not json");
  assert.equal(loadPinnedNode(storage), null);
  storage.setItem(PINNED_NODE_KEY, JSON.stringify({ url: "https://x" }));
  assert.equal(loadPinnedNode(storage), null);
});

test("claim failures map to Russian instructions", () => {
  assert.equal(claimProblem({ status: 409 }).action, "login");
  assert.match(claimProblem({ status: 409 }).message, /уже настроен/);
  assert.match(claimProblem({ status: 410 }).message, /--print-setup/);
  assert.match(claimProblem({ status: 403 }).message, /--print-setup/);
  assert.match(claimProblem({ status: 429, message: "Слишком много попыток" }).message, /Слишком/);
  assert.match(claimProblem({ status: 0 }).message, /Нет связи/);
  assert.match(claimProblem({ status: 400, message: "никнейм занят" }).message, /никнейм занят/);
  assert.equal(claimProblem({ status: 410 }).action, "stay");
});

// The wizard is the only place `200` and the four error statuses meet; pin the
// contract so a refactor cannot drop the status a user needs to understand.
test("the wizard keeps the success/HTTP-status contract in both shells", () => {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const app = readFileSync(join(root, "src/App.tsx"), "utf8");
  const web = readFileSync(join(root, "src/web/commands.ts"), "utf8");
  const engine = readFileSync(join(root, "src/web/engine.ts"), "utf8");

  // 200: the claimed session starts through the ordinary login tail.
  const claim = app.slice(app.indexOf("async function doSetupClaim"));
  assert.match(claim, /outcome\.result === "failed"/);
  assert.match(claim, /await finishLogin\(outcome\.user\)/);
  // 403/409/410 reach `claimProblem` with the real HTTP status.
  assert.match(claim, /claimProblem\(\{\s*status: outcome\.http_status/);

  // The web shell answers the same tagged union and keeps `ApiFailure.status`.
  assert.match(web, /return \{ result: "ok", user \};/);
  assert.match(web, /http_status: typeof failure\.status === "number"/);
  assert.match(engine, /async setupClaim\(/);
  assert.match(engine, /\/api\/setup\/claim/);
});

test("capability labels stay human readable", () => {
  assert.equal(capabilityLabel("sfu"), "Групповые звонки");
  assert.equal(capabilityLabel("quic"), "Быстрый транспорт");
  assert.equal(capabilityLabel("unknown"), "unknown");
});
