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
  const gradle = join(root, "app/build.gradle.kts");
  writeFileSync(gradle, "dependencies {}\n");
  const manifest = join(main, "AndroidManifest.xml");
  writeFileSync(
    manifest,
    `<manifest><uses-permission android:name="android.permission.CAMERA" />
    <application><activity android:name=".MainActivity" /></application></manifest>`,
  );
  const script = fileURLToPath(new URL("../../../scripts/android-native.mjs", import.meta.url));
  const patch = () => execFileSync(process.execPath, [script, root]);
  patch();
  const snapshot = () =>
    [manifest, join(pkg, "Permissions.kt"), join(pkg, "Calls.kt"), join(pkg, "Ble.kt"), gradle, join(pkg, "UnifiedPushBridge.kt")].map((path) =>
      readFileSync(path, "utf8"),
    );
  const first = snapshot();
  patch();
  assert.deepEqual(snapshot(), first);
  const [xml, permissions, calls, ble, build, push] = first;
  assert.match(xml, /<service android:name="\.PushServiceImpl" android:exported="false">\s*<intent-filter>\s*<action android:name="org\.unifiedpush\.android\.connector\.PUSH_EVENT"/);
  assert.match(build, /org\.unifiedpush\.android:connector:3\.3\.6/);
  assert.doesNotMatch(build, /firebase|play-services/);
  assert.match(push, /class PushServiceImpl : PushService\(\)/);
  for (const name of [
    "CAMERA",
    "MODIFY_AUDIO_SETTINGS",
    "RECORD_AUDIO",
    "POST_NOTIFICATIONS",
    "FOREGROUND_SERVICE",
    "FOREGROUND_SERVICE_CAMERA",
    "FOREGROUND_SERVICE_PHONE_CALL",
    "FOREGROUND_SERVICE_MICROPHONE",
    "USE_FULL_SCREEN_INTENT",
    "MANAGE_OWN_CALLS",
    "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS",
    "VIBRATE",
    "BLUETOOTH_SCAN",
    "BLUETOOTH_CONNECT",
    "BLUETOOTH_ADVERTISE",
    "FOREGROUND_SERVICE_CONNECTED_DEVICE",
  ]) {
    assert.equal(xml.split(`"android.permission.${name}"`).length, 2, name);
  }
  assert.match(xml, /android:foregroundServiceType="phoneCall"/);
  for (const hardware of ["camera", "microphone"]) {
    assert.ok(xml.includes(`android:name="android.hardware.${hardware}" android:required="false"`));
  }
  for (const path of [
    ".github/workflows/release.yml",
    "scripts/build-android.ps1",
    "scripts/build-android-release.ps1",
  ]) {
    const build = readFileSync(new URL(`../../../${path}`, import.meta.url), "utf8");
    assert.match(build, /android-network-config\.mjs[\s\S]*android-native\.mjs/);
  }
  assert.match(permissions, /override fun onPermissionRequest\(/);
  assert.match(calls, /setFullScreenIntent/);
  assert.match(xml, /android:name="\.BleForegroundService"/);
  assert.match(xml, /android:name="\.BleStopReceiver"/);
  assert.match(xml, /BLUETOOTH_SCAN" android:usesPermissionFlags="neverForLocation"/);
  for (const name of ["BLUETOOTH", "BLUETOOTH_ADMIN", "ACCESS_FINE_LOCATION"])
    assert.ok(xml.includes(`android.permission.${name}" android:maxSdkVersion="30"`));
  assert.match(ble, /isMultipleAdvertisementSupported/);
  assert.match(ble, /SCAN_MODE_BALANCED/);
  assert.match(ble, /SecureRandom/);
  for (const command of ["fun start(", "fun stop(", "fun exchange("])
    assert.ok(ble.includes(command), `BLE plugin command ${command}`);
  for (const feature of ["startScan", "connectGatt", "requestMtu", "discoverServices", "writeCharacteristic", "readCharacteristic", "MessageDigest", "Base64"])
    assert.ok(ble.includes(feature), `BLE transport uses ${feature}`);
});

test("permission API forwards each kind to the Android host only", async (t) => {
  const api = await import("../src/androidNative.ts");
  const calls = [];
  globalThis.window = { navigator: { userAgent: "Android" } };
  t.after(() => {
    delete globalThis.window;
  });
  assert.equal(api.isAndroidShell(), false);
  window.__TAURI_INTERNALS__ = {
    invoke: async (name, args) => {
      calls.push([name, args]);
    },
  };
  assert.equal(api.isAndroidShell(), true);
  await api.getPermissionsStatus();
  assert.deepEqual(calls.pop(), ["get_permissions_status", {}]);
  for (const kind of [
    "microphone",
    "camera",
    "batteryOptimization",
    "fullScreenIntent",
    "notifications",
  ]) {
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
  const status = {
    camera: "unsupported",
    microphone: "unsupported",
    notifications: "unsupported",
    fullScreenIntent: "unsupported",
    batteryOptimization: "unsupported",
  };
  assert.deepEqual(await api.getPermissionsStatus(), status);
  assert.deepEqual(await api.requestPermission("camera"), status);
  assert.deepEqual(await api.openPermissionSettings("notifications"), status);
});

import {
  environment,
  rows,
  guidance,
  watchForeground,
  requestAccess,
  readAccess,
  incomingLimited,
} from "../src/permissions.ts";

test("platforms and iOS installation instructions", () => {
  const ios = environment({ userAgent: "iPhone Safari" }, false, false);
  const pwa = environment({ userAgent: "Macintosh", maxTouchPoints: 5, standalone: true }, false, false);
  assert.equal(ios, "ios");
  assert.equal(pwa, "ios-pwa");
  assert.equal(environment({ userAgent: "iPad" }, false, true), pwa);
  assert.equal(environment({ userAgent: "Android" }, false, false), "web");
  assert.equal(environment({ userAgent: "Android" }, true, false), "android");
  assert.equal(environment({ userAgent: "Windows" }, true, false), "desktop");
  assert.equal(rows("android").length, 5);
  for (const env of [ios, pwa, "desktop", "web"]) {
    assert.deepEqual(
      rows(env).map((x) => x.kind),
      ["microphone", "camera", "notifications"],
    );
    assert.equal(rows(env)[2].text.includes("Поделиться"), env === ios);
    assert.equal(rows(env)[2].text.includes("закрытой"), env.startsWith("ios"));
  }
});

test("specific recovery actions and incoming call warning", () => {
  for (const name of ["NotAllowedError", "PermissionDeniedError", "denied"]) {
    const hint = guidance("camera", "denied", "android", { name });
    assert.equal(hint.action, "request");
    assert.match(hint.text, /камер/i);
  }
  assert.match(guidance("microphone", "granted", "desktop", { name: "NotReadableError" }).text, /занят/);
  assert.equal(guidance("microphone", "permanently_denied", "android").action, "settings");
  assert.equal(guidance("notifications", "denied", "ios-pwa").action, "instructions");
  const ok = { notifications: "granted", fullScreenIntent: "granted", batteryOptimization: "granted" };
  assert.equal(incomingLimited(ok), false);
  for (const kind of Object.keys(ok)) {
    assert.equal(incomingLimited({ ...ok, [kind]: "denied" }), true);
    if (kind !== "notifications") assert.equal(guidance(kind, "denied", "android").action, "settings");
  }
});

test("focus and visible resume refresh until disposed", () => {
  const win = new EventTarget(),
    doc = new EventTarget();
  let count = 0;
  const stop = watchForeground(() => count++, win, doc);
  win.dispatchEvent(new Event("focus"));
  doc.visibilityState = "hidden";
  doc.dispatchEvent(new Event("visibilitychange"));
  doc.visibilityState = "visible";
  doc.dispatchEvent(new Event("visibilitychange"));
  win.dispatchEvent(new Event("svyaz-node-android-resume"));
  stop();
  win.dispatchEvent(new Event("svyaz-node-android-resume"));
  win.dispatchEvent(new Event("focus"));
  doc.dispatchEvent(new Event("visibilitychange"));
  assert.equal(count, 3);
});

test("WebKit fallback, synchronous activation and immediate track release", async (t) => {
  let started = 0,
    stopped = 0;
  const data = new Map();
  globalThis.window = Object.assign(new EventTarget(), {
    navigator: {
      userAgent: "iPhone",
      standalone: true,
      permissions: {
        query() {
          throw Error();
        },
      },
      mediaDevices: {
        getUserMedia() {
          started++;
          return Promise.resolve({
            getTracks: () => [
              {
                stop() {
                  stopped++;
                },
              },
            ],
          });
        },
      },
    },
    localStorage: { getItem: (k) => data.get(k), setItem: (k, v) => data.set(k, v) },
    Notification: {
      permission: "default",
      requestPermission() {
        started++;
        return Promise.resolve("granted");
      },
    },
  });
  t.after(() => {
    delete globalThis.window;
  });
  assert.equal((await readAccess()).camera, "prompt");
  const a = requestAccess("camera"),
    b = requestAccess("notifications");
  assert.equal(started, 2);
  assert.deepEqual(await Promise.all([a, b]), ["granted", "granted"]);
  assert.equal(stopped, 1);
  assert.equal((await readAccess()).camera, "granted");
});
test("one combined capture failure reports both requested devices exactly once", async (t) => {
  const { captureMedia, hintEvent } = await import("../src/permissions.ts");
  globalThis.window = Object.assign(new EventTarget(), {
    navigator: {
      mediaDevices: {
        getUserMedia() {
          throw new DOMException("denied", "NotAllowedError");
        },
      },
    },
  });
  t.after(() => {
    delete globalThis.window;
  });
  const hints = [];
  window.addEventListener(hintEvent, (e) => hints.push(e.detail.kinds));
  await assert.rejects(captureMedia({ audio: true, video: true }));
  assert.deepEqual(hints, [["microphone", "camera"]]);
});
