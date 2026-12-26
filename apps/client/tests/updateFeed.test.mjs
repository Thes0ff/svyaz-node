// Independent release manifest (`latest.json`): HTTPS-only assets, sha256 shape,
// platform selection and the "is it actually newer" decision.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { registerHooks } from "node:module";

import {
  DEFAULT_UPDATE_FEED,
  fileNameFromUrl,
  isInstallableAsset,
  isSafeUpdateUrl,
  parseManifestVersion,
  parseUpdateManifest,
  pickManifestAsset,
  platformKeys,
  resolveAppUpdate,
  serverUpdateForAdmin,
  verifyReleaseManifest,
  RELEASE_PUBLIC_KEY,
} from "../src/updateFeed.ts";

const SHA = "a".repeat(64);

test("desktop progress includes verification and handles unknown lengths", async () => {
  const { desktopProgress } = await import("../src/updateFeed.ts");
  assert.equal(desktopProgress({ phase: "checking" }).step, "checking");
  assert.equal(desktopProgress({ phase: "downloading", downloaded: 3, total: 4 }).percent, 75);
  assert.equal(desktopProgress({ phase: "downloading", downloaded: 3 }).percent, null);
  assert.equal(desktopProgress({ phase: "verifying" }).step, "verifying");
  assert.equal(desktopProgress({ phase: "restarting" }).step, "installing");
});

test("reject unsigned desktop assets without losing Android or Linux", () => {
  const raw = manifest({version: "1.0.0"});
  raw.platforms["windows-x86_64"].signature = " ";
  const parsed = parseUpdateManifest(raw);
  assert.equal(pickManifestAsset(parsed, "desktop", "windows"), null);
  assert.ok(pickManifestAsset(parsed, "desktop", "linux"));
  assert.ok(parsed.android && parsed.server);
});

test("custom PWA feed checks the detached signature and exact latest.json bytes", async () => {
  const shared = readFileSync(new URL("../../../crates/shared/src/lib.rs", import.meta.url), "utf8");
  assert.ok(shared.includes(`SERVER_RELEASE_PUBKEY_B64: &str = "${RELEASE_PUBLIC_KEY}"`));
  const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
  const key = Buffer.from(await crypto.subtle.exportKey("raw", keys.publicKey)).toString("base64");
  const bytes = new TextEncoder().encode(JSON.stringify(manifest()));
  const hash = Buffer.from(await crypto.subtle.digest("SHA-256", bytes)).toString("hex");
  const sums = new TextEncoder().encode(`${hash}  latest.json\n`);
  const sig = Buffer.from(await crypto.subtle.sign("Ed25519", keys.privateKey, sums)).toString("base64");
  await verifyReleaseManifest(bytes, sums, sig, key);
  await assert.rejects(verifyReleaseManifest(bytes, sums, sig, RELEASE_PUBLIC_KEY));
  await assert.rejects(verifyReleaseManifest(bytes.slice(1), sums, sig, key));
  await assert.rejects(verifyReleaseManifest(bytes, sums, "", key));
});

test("server update uses connected node version and admin role", () => {
  const feed = parseUpdateManifest(manifest({
    version: "0.6.1", notes: "Fix",
    server: { version: "0.6.10", url: "https://updates.example.org/server", sha256: SHA },
  }));
  assert.deepEqual(serverUpdateForAdmin(feed, "0.6.9", "admin"), { version: "0.6.10", notes: "Fix" });
  assert.equal(serverUpdateForAdmin(feed, "0.6.9", "user"), null);
  assert.equal(serverUpdateForAdmin(feed, "0.6.10", "admin"), null);
  assert.equal(serverUpdateForAdmin(feed, "0.7.0", "admin"), null);
  assert.equal(serverUpdateForAdmin(feed, "", "admin"), null);
});

test("Android 0.6.2 → 0.6.3: both update links reach ACTION_VIEW and report failures", async () => {
  const stub = `export async function invoke(cmd, args) {
    window.calls.push([cmd, args]);
    if (window.fail) throw new Error('no handler');
  }`;
  const hooks = registerHooks({ resolve(id, context, next) {
    return id === "./bridge" ? { url: `data:text/javascript,${encodeURIComponent(stub)}`, shortCircuit: true } : next(id, context);
  }});
  globalThis.window = { calls: [] };
  try {
    const { openExternal } = await import("../src/links.ts");
    for (const url of [manifest().android.url, "https://updates.example.org/build.apk?a=1&b=2"]) {
      const info = resolveAppUpdate(parseUpdateManifest(manifest({ android: { url, sha256: SHA } })), "0.6.2", "android");
      assert.equal(info.available, true);
      await openExternal(info.releasePage);
      await openExternal(info.url);
      assert.deepEqual(window.calls.splice(0), [
        ["open_external", { url: "https://github.com/Thes0ff/svyaz-node/releases/latest" }],
        ["open_external", { url }],
      ]);
    }
    window.fail = true;
    let failed = false;
    await openExternal(manifest().android.url, () => { failed = true; });
    assert.ok(failed, "the settings screen must receive launch errors");
    const source = file => readFileSync(new URL(`../src-tauri/src/${file}.rs`, import.meta.url), "utf8");
    assert.match(source("lib"), /fn open_external\b[^]*?android_files::open_url\(/);
    assert.match(source("android_files"), /fn open_url\b[^]*?android\.intent\.action\.VIEW[^]*?startActivity/);
  } finally {
    hooks.deregister();
    delete globalThis.window;
  }
});

function manifest(overrides = {}) {
  return {
    version: "0.6.3",
    notes: "Правовые документы",
    pub_date: "2026-05-01T00:00:00Z",
    platforms: {
      "windows-x86_64": {
        signature: "sig",
        sha256: SHA,
        url: "https://github.com/Thes0ff/svyaz-node/releases/download/v0.6.3/Svyaz_0.6.3_x64-setup.exe",
      },
      "linux-x86_64": {
        signature: "sig",
        sha256: SHA,
        url: "https://github.com/Thes0ff/svyaz-node/releases/download/v0.6.3/Svyaz_0.6.3_amd64.AppImage",
      },
    },
    server: {
      version: "0.6.3",
      url: "https://github.com/Thes0ff/svyaz-node/releases/download/v0.6.3/svyaz-server-linux-x86_64",
      sha256: SHA,
      notes: "server",
    },
    android: {
      version: "0.6.3",
      url: "https://github.com/Thes0ff/svyaz-node/releases/download/v0.6.3/app-universal-release.apk",
      sha256: SHA,
      notes: "android",
    },
    ...overrides,
  };
}

test("default feed is an HTTPS latest.json", () => {
  assert.match(DEFAULT_UPDATE_FEED, /^https:\/\/.+\/latest\.json$/);
  assert.equal(isSafeUpdateUrl(DEFAULT_UPDATE_FEED), true);
});

test("isSafeUpdateUrl rejects plain http, credentials and bad schemes", () => {
  assert.equal(isSafeUpdateUrl("https://example.org/latest.json"), true);
  assert.equal(isSafeUpdateUrl("http://example.org/latest.json"), false);
  assert.equal(isSafeUpdateUrl("http://127.0.0.1:8080/latest.json", true), true);
  assert.equal(isSafeUpdateUrl("http://127.0.0.1:8080/latest.json"), false);
  assert.equal(isSafeUpdateUrl("javascript:alert(1)"), false);
  assert.equal(isSafeUpdateUrl("https://user:pass@example.org/x"), false);
  assert.equal(isSafeUpdateUrl(""), false);
});

test("parseManifestVersion accepts semver and fails closed", () => {
  assert.equal(parseManifestVersion("v0.6.3"), "0.6.3");
  assert.equal(parseManifestVersion("0.6.3-beta.1"), "0.6.3-beta.1");
  assert.equal(parseManifestVersion("latest"), "");
  assert.equal(parseManifestVersion(42), "");
});

test("parseUpdateManifest keeps valid assets and drops insecure ones", () => {
  const parsed = parseUpdateManifest(manifest());
  assert.ok(parsed);
  assert.equal(parsed.version, "0.6.3");
  assert.equal(parsed.server.sha256, SHA);
  assert.equal(Object.keys(parsed.platforms).length, 2);

  const insecure = parseUpdateManifest(
    manifest({
      platforms: { "windows-x86_64": { signature: "", url: "http://example.org/app.exe" } },
      server: { version: "0.6.3", url: "http://example.org/server", sha256: SHA },
      android: { version: "0.6.3", url: "https://example.org/a.apk", sha256: "zzz" },
    }),
  );
  // All three assets are unusable, so the manifest is rejected.
  assert.equal(insecure, null);

  const mixed = parseUpdateManifest(
    manifest({
      platforms: { "windows-x86_64": { signature: "", url: "http://example.org/app.exe" } },
    }),
  );
  assert.equal(mixed.platforms["windows-x86_64"], undefined);
  assert.ok(mixed.android);
});

test("parseUpdateManifest rejects assets without a valid SHA-256", () => {
  for (const sha256 of ["", "   ", "not-a-hash", "a".repeat(63), "g".repeat(64)]) {
    const desktop = manifest();
    desktop.platforms["windows-x86_64"].sha256 = sha256;
    assert.equal(pickManifestAsset(parseUpdateManifest(desktop), "desktop", "windows"), null);
    const parsed = parseUpdateManifest(manifest({
      platforms: {},
      server: { version: "0.6.3", url: "https://example.org/server", sha256 },
      android: null,
    }));
    assert.equal(parsed, null, `server asset accepted SHA-256 ${JSON.stringify(sha256)}`);

    const android = parseUpdateManifest(manifest({
      platforms: {},
      server: null,
      android: { version: "0.6.3", url: "https://example.org/app.apk", sha256 },
    }));
    assert.equal(android, null, `Android asset accepted SHA-256 ${JSON.stringify(sha256)}`);
  }
});

test("platformKeys picks the arch-specific Tauri key first", () => {
  assert.deepEqual(platformKeys("windows"), ["windows-x86_64"]);
  assert.equal(platformKeys("windows", "aarch64")[0], "windows-aarch64");
  assert.equal(platformKeys("macos", "aarch64")[0], "darwin-aarch64");
  assert.equal(platformKeys("linux")[0], "linux-x86_64");
});

test("pickManifestAsset returns the right section per target", () => {
  const parsed = parseUpdateManifest(manifest());
  assert.equal(pickManifestAsset(parsed, "server").sha256, SHA);
  assert.equal(pickManifestAsset(parsed, "desktop").sha256, SHA);
  assert.equal(pickManifestAsset(parsed, "android").notes, "android");
  assert.equal(
    pickManifestAsset(parsed, "desktop", "windows").url.endsWith("setup.exe"),
    true,
  );
  assert.equal(pickManifestAsset(parsed, "desktop", "macos"), null);
});

test("resolveAppUpdate only offers a strictly newer build", () => {
  const parsed = parseUpdateManifest(manifest());
  const newer = resolveAppUpdate(parsed, "0.6.2", "server");
  assert.equal(newer.available, true);
  assert.equal(newer.latest, "0.6.3");
  assert.equal(newer.sha256, SHA);

  const same = resolveAppUpdate(parsed, "0.6.3", "server");
  assert.equal(same.available, false);

  const older = resolveAppUpdate(parsed, "0.7.0", "server");
  assert.equal(older.available, false);

  assert.equal(resolveAppUpdate(null, "0.6.2", "server"), null);
});

test("installers are recognised by extension", () => {
  assert.equal(isInstallableAsset("https://example.org/Svyaz-setup.exe?x=1"), true);
  assert.equal(isInstallableAsset("https://example.org/Svyaz.msi"), true);
  assert.equal(isInstallableAsset("https://example.org/Svyaz.AppImage"), true);
  assert.equal(isInstallableAsset("https://example.org/Svyaz.deb"), true);
  assert.equal(isInstallableAsset("https://example.org/Svyaz.dmg"), false);
  assert.equal(fileNameFromUrl("https://example.org/a/b/Svyaz-setup.exe?x=1"), "Svyaz-setup.exe");
});
