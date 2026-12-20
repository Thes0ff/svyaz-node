// Rules of the Android first-run permissions wizard: never on web/desktop, never
// again once the flag is set, auto-complete when every permission is granted.

import assert from "node:assert/strict";
import test from "node:test";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

test("Android patch survives regeneration, preserves existing entries and is idempotent", (t) => {
  const root = mkdtempSync(join(tmpdir(), "svyaz-android-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const main = join(root, "app/src/main");
  const pkg = join(main, "java/app/svyaz/node");
  mkdirSync(pkg, { recursive: true });
  const manifest = join(main, "AndroidManifest.xml");
  writeFileSync(manifest, `<manifest><uses-permission android:name="android.permission.CAMERA" />
    <application><activity android:name=".MainActivity" /></application></manifest>`);
  const script = fileURLToPath(new URL("../../../scripts/android-native.mjs", import.meta.url));
  const patch = () => execFileSync(process.execPath, [script, root]);
  patch();
  const snapshot = () => [manifest, join(pkg, "Permissions.kt"), join(pkg, "Calls.kt")]
    .map((path) => readFileSync(path, "utf8"));
  const first = snapshot();
  patch();
  assert.deepEqual(snapshot(), first);
  const [xml, permissions, calls] = first;
  for (const name of ["CAMERA", "MODIFY_AUDIO_SETTINGS", "RECORD_AUDIO", "POST_NOTIFICATIONS",
    "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_CAMERA", "FOREGROUND_SERVICE_PHONE_CALL",
    "FOREGROUND_SERVICE_MICROPHONE", "USE_FULL_SCREEN_INTENT", "MANAGE_OWN_CALLS",
    "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", "VIBRATE"]) {
    assert.equal(xml.split(`"android.permission.${name}"`).length, 2, name);
  }
  assert.match(xml, /android:foregroundServiceType="phoneCall"/);
  for (const hardware of ["camera", "microphone"]) {
    assert.ok(xml.includes(`android:name="android.hardware.${hardware}" android:required="false"`));
  }
  for (const path of [".github/workflows/release.yml", "scripts/build-android.ps1", "scripts/build-android-release.ps1"]) {
    const build = readFileSync(new URL(`../../../${path}`, import.meta.url), "utf8");
    assert.match(build, /android-network-config\.mjs[\s\S]*android-native\.mjs/);
  }
  assert.match(permissions, /override fun onPermissionRequest\(/);
  assert.match(calls, /setFullScreenIntent/);
});

test("permission API forwards each kind to the Android host only", async (t) => {
  const api = await import("../src/androidNative.ts");
  const calls = [];
  globalThis.window = { navigator: { userAgent: "Android" } };
  t.after(() => { delete globalThis.window; });
  assert.equal(api.isAndroidShell(), false);
  window.__TAURI_INTERNALS__ = { invoke: async (name, args) => { calls.push([name, args]); } };
  assert.equal(api.isAndroidShell(), true);
  await api.getPermissionsStatus();
  assert.deepEqual(calls.pop(), ["get_permissions_status", {}]);
  for (const kind of ["microphone", "camera", "batteryOptimization", "fullScreenIntent", "notifications"]) {
    await api.requestPermission(kind);
    assert.deepEqual(calls.pop(), ["request_permission", { kind }]);
    await api.openPermissionSettings(kind);
    assert.deepEqual(calls.pop(), ["open_permission_settings", { kind }]);
  }
  window.navigator.userAgent = "Windows";
  await api.requestPermission("camera");
  assert.equal(calls.length, 0);
});

test("Android permission API is inert outside the Android shell", async () => {
  const api = await import("../src/androidNative.ts");
  const status = { camera: "unsupported", microphone: "unsupported", notifications: "unsupported",
    fullScreenIntent: "unsupported", batteryOptimization: "unsupported" };
  assert.deepEqual(await api.getPermissionsStatus(), status);
  assert.deepEqual(await api.requestPermission("camera"), status);
  assert.deepEqual(await api.openPermissionSettings("notifications"), status);
});

import {
  ANDROID_PERMS_DONE_KEY,
  allPermissionsGranted,
  parsePermissionsStatus,
  readPermsDone,
  runtimePermissionsGranted,
  shouldShowPermissionsWizard,
  writePermsDone,
} from "../src/androidPermissions.ts";

const NONE = parsePermissionsStatus({});
const ALL = {
  notifications: true,
  microphone: true,
  camera: true,
  full_screen_intent: true,
  battery_unrestricted: true,
};

function memoryStorage() {
  const data = new Map();
  return {
    getItem: (key) => (data.has(key) ? data.get(key) : null),
    setItem: (key, value) => void data.set(key, String(value)),
  };
}

test("the flag key is versioned", () => {
  assert.equal(ANDROID_PERMS_DONE_KEY, "svyaz-node-android-perms-done-v1");
});

test("wizard is never shown on web or desktop", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: false, doneFlag: false, status: NONE }), false);
});

test("wizard is shown on a fresh Android install with missing permissions", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: NONE }), true);
  assert.equal(
    shouldShowPermissionsWizard({
      isAndroid: true,
      doneFlag: false,
      status: { ...ALL, battery_unrestricted: false },
    }),
    true,
  );
});

test("wizard waits for the first status read and respects the done flag", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: null }), false);
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: true, status: NONE }), false);
});

test("nothing to ask when everything is already granted (auto-complete)", () => {
  assert.equal(allPermissionsGranted(ALL), true);
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: ALL }), false);
  assert.equal(allPermissionsGranted({ ...ALL, camera: false }), false);
});

test("runtime group ignores the two special accesses", () => {
  assert.equal(runtimePermissionsGranted({ ...ALL, full_screen_intent: false, battery_unrestricted: false }), true);
  assert.equal(runtimePermissionsGranted({ ...ALL, microphone: false }), false);
});

test("native status parsing is strict about booleans", () => {
  assert.deepEqual(parsePermissionsStatus(JSON.stringify(ALL)), ALL);
  assert.deepEqual(parsePermissionsStatus("not json"), NONE);
  assert.deepEqual(parsePermissionsStatus(null), NONE);
  assert.equal(parsePermissionsStatus({ notifications: "true" }).notifications, false);
});

test("done flag round-trips and survives a broken storage", () => {
  const storage = memoryStorage();
  assert.equal(readPermsDone(storage), false);
  writePermsDone(storage);
  assert.equal(readPermsDone(storage), true);
  const broken = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
  };
  assert.equal(readPermsDone(broken), false);
  assert.doesNotThrow(() => writePermsDone(broken));
  assert.equal(readPermsDone(null), false);
});
