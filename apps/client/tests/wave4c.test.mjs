import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";
import * as feed from "../src/updateFeed.ts";
import { nodeDocument } from "../src/nodeSetup.ts";
import { transportStatusLine } from "../src/transportSettings.ts";

const read = path => readFileSync(new URL("../" + path, import.meta.url), "utf8");

test("wave4c_pwa_update", () => {
  const csp = read("../../crates/server/src/api.rs").match(/connect-src [^;]+/)?.[0];
  assert.ok(feed.PWA_RELEASE_API && csp?.split(" ").includes(feed.PWA_RELEASE_API));
  assert.equal(new URL(feed.PWA_RELEASE_API).hostname, "api.github.com");
  assert.equal(feed.webReleaseInfo({ tag_name: "v0.6.2" }, "0.6.2").available, false);
  assert.equal(feed.webReleaseInfo({ tag_name: "v0.6.3" }, "0.6.2").available, true);
  assert.throws(() => feed.webReleaseInfo({}, "0.6.2"));
  assert.ok(/feedUrl === DEFAULT_UPDATE_FEED[\s\S]*fetch\(PWA_RELEASE_API[\s\S]*webReleaseInfo/.test(read("src/components/SettingsScreen.tsx")));
});

test("wave4c_android_http: LAN requests use IPC; public HTTP never reaches IPC", async (t) => {
  const invoke = t.mock.fn(async () => [200, "{}"]);
  const fetch = t.mock.method(globalThis, "fetch", async () => { throw Error("Mixed Content"); });
  globalThis.window = { __TAURI_INTERNALS__: { invoke } };
  t.after(() => { delete globalThis.window; });
  const response = await nodeDocument("192.168.0.188", "info", 6000);
  assert.equal(response.status, 200);
  assert.deepEqual(invoke.mock.calls[0].arguments.slice(0, 2), ["fetch_node_document", {
    url: "http://192.168.0.188:8088", document: "info", timeoutMs: 6000,
  }]);
  await assert.rejects(nodeDocument("http://example.org", "info", 6000), /HTTPS/);
  assert.equal(invoke.mock.callCount(), 1);
  assert.equal(fetch.mock.callCount(), 0);
});

test("release and local builds stage the Android network config idempotently", (t) => {
  const project = mkdtempSync(join(tmpdir(), "svyaz-android-"));
  t.after(() => rmSync(project, { recursive: true, force: true }));
  const main = join(project, "app/src/main");
  mkdirSync(main, { recursive: true });
  const manifest = join(main, "AndroidManifest.xml");
  writeFileSync(manifest, '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application\n android:label="Svyaz"><activity android:name=".MainActivity"/></application></manifest>');
  const script = fileURLToPath(new URL("../../../scripts/android-network-config.mjs", import.meta.url));
  for (let i = 0; i < 2; i++) execFileSync(process.execPath, [script, project]);
  const xml = readFileSync(manifest, "utf8");
  assert.equal(xml.match(/android:networkSecurityConfig=/g)?.length, 1);
  assert.match(xml, /<application android:networkSecurityConfig="@xml\/network_security_config"/);
  assert.match(xml, /android:name="\.MainActivity"/);
  assert.match(readFileSync(join(main, "res/xml/network_security_config.xml"), "utf8"), /cleartextTrafficPermitted="true"/);
  for (const path of [".github/workflows/release.yml", "scripts/build-android.ps1", "scripts/build-android-release.ps1"]) {
    assert.match(read(`../../${path}`), /android-network-config\.mjs/);
  }
});

test("wave4c_invite_pin", () => {
  const app = read("src/App.tsx");
  assert.ok(/!saved && nativeShell[\s\S]*setNodeConnectOpen\(true\)[\s\S]*setInviteCode\(code\)/.test(app));
  assert.ok(/nodeConnectOpen \|\| \(nativeShell && !pinnedNode\)[\s\S]{0,500}validate_invite/.test(app));
  assert.ok(app.includes("hasInvite: Boolean(inviteCode && pinnedNode)"));
  assert.ok(app.includes("onConnected={handleNodeConnected}"));
  const card = read("src/components/TransportSettings.tsx");
  assert.ok(card.includes('invoke<ProfileInfo>("engine_info")') && card.includes("setServerUrl(profile.server_url)"));
  assert.ok(card.includes("transportStatusLine(settings, serverUrl)"));
  assert.equal(transportStatusLine({ active_transport: "https" }, "http://127.0.0.1:8088"), "HTTP (резерв)");
  assert.equal(transportStatusLine({ active_transport: "dpi_quic" }, "http://localhost"), "QUIC (UDP)");
});

test("wave4c_card_390", () => {
  const css = read("src/styles.css");
  assert.ok(/\.node-connect-card\s*\{[^}]*width: min\(100%, 520px\)[^}]*overflow-wrap: anywhere/.test(css));
  for (const selector of ["node-card-head", "node-fingerprint-row", "node-connect-actions"]) {
    assert.ok(css.split("." + selector).some((part, i) => i && part.split("}")[0].includes("flex-wrap: wrap")));
  }
  assert.ok(/\.node-connect-card \.node-fingerprint\s*\{[^}]*white-space: nowrap/.test(css));
});

test("wave4c_launcher", () => {
  const ci = read("../../.github/workflows/release.yml");
  assert.ok(/pnpm exec tauri android init[\s\S]*generate-icons\.mjs --android-only[\s\S]*tauri android build/.test(ci));
  for (const suffix of ["", "-release"]) {
    const script = read("../../scripts/build-android" + suffix + ".ps1");
    assert.ok(/generate-icons\.mjs" --android-only\s*if \(\$LASTEXITCODE -ne 0\)/.test(script));
  }
  const generator = read("../../scripts/generate-icons.mjs");
  assert.ok(generator.includes('process.argv.includes("--android-only")'));
  assert.ok(generator.includes('put(join(dir, "ic_launcher.png"), png(rounded'));
});
