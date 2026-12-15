// Independent release manifest (`latest.json`): HTTPS-only assets, sha256 shape,
// platform selection and the "is it actually newer" decision.

import assert from "node:assert/strict";
import test from "node:test";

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
} from "../src/updateFeed.ts";

const SHA = "a".repeat(64);

function manifest(overrides = {}) {
  return {
    version: "0.6.3",
    notes: "Правовые документы",
    pub_date: "2026-05-01T00:00:00Z",
    platforms: {
      "windows-x86_64": {
        signature: "sig",
        url: "https://github.com/Thes0ff/svyaz-node/releases/download/v0.6.3/Svyaz_0.6.3_x64-setup.exe",
      },
      "linux-x86_64": {
        signature: "sig",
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

test("platformKeys picks the arch-specific Tauri key first", () => {
  assert.deepEqual(platformKeys("windows"), ["windows-x86_64"]);
  assert.equal(platformKeys("windows", "aarch64")[0], "windows-aarch64");
  assert.equal(platformKeys("macos", "aarch64")[0], "darwin-aarch64");
  assert.equal(platformKeys("linux")[0], "linux-x86_64");
});

test("pickManifestAsset returns the right section per target", () => {
  const parsed = parseUpdateManifest(manifest());
  assert.equal(pickManifestAsset(parsed, "server").sha256, SHA);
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
