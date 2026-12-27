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
  const paths = join(main, "res/xml/file_paths.xml");
  mkdirSync(join(main, "res/xml"), { recursive: true });
  writeFileSync(paths, '<paths><external-path name="my_images" path="." /></paths>');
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
    [manifest, join(pkg, "Permissions.kt"), join(pkg, "Calls.kt"), join(pkg, "Ble.kt"), gradle, join(pkg, "UnifiedPushBridge.kt"), join(root, "app/src/main/res/values/svyaz_strings.xml"), join(root, "app/src/main/res/values-ru/svyaz_strings.xml")].map((path) =>
      readFileSync(path, "utf8"),
    );
  const first = snapshot();
  const firstPaths = readFileSync(paths, "utf8");
  patch();
  assert.deepEqual(snapshot(), first);
  assert.equal(readFileSync(paths, "utf8"), firstPaths);
  assert.match(firstPaths, /external-path name="my_images" path="\."/);
  assert.match(firstPaths, /files-path name="svyaz_downloads" path="downloads\/"/);
  assert.equal(readFileSync(join(pkg, "DownloadedFiles.kt"), "utf8"),
    readFileSync(new URL("../src-tauri/android/DownloadedFiles.kt", import.meta.url), "utf8"));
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

test("Android file actions use the app loader and a minification-safe Kotlin bridge", () => {
  const rust = readFileSync(new URL("../src-tauri/src/android_files.rs", import.meta.url), "utf8");
  assert.doesNotMatch(rust, /(?:find_class|call_static_method|new_object)\(\s*"(?:androidx|app)\//);
  assert.match(rust, /fn dispatch[^]*?getClassLoader[^]*?app\.svyaz\.node\.DownloadedFiles[^]*?loadClass[^]*?exception_clear/);
  const kt = readFileSync(new URL("../src-tauri/android/DownloadedFiles.kt", import.meta.url), "utf8");
  assert.match(kt, /@Keep\s+object DownloadedFiles\s*\{\s*@JvmStatic\s+fun dispatch/);
  assert.match(kt, /FileProvider\.getUriForFile\(.*packageName\}\.fileprovider/);
  for (const token of ["ACTION_VIEW", "ACTION_SEND", "FLAG_GRANT_READ_URI_PERMISSION", "ActivityNotFoundException", "IllegalArgumentException", "SecurityException", "MimeTypeMap"]) {
    assert.ok(kt.includes(token), token);
  }
});

test("Android user-facing strings live in both locale resources and are copied during generation", () => {
  const root = fileURLToPath(new URL("../../../", import.meta.url));
  const android = join(root, "apps/client/src-tauri/android");
  const source = ["Calls.kt", "Ble.kt", "UnifiedPushBridge.kt", "Permissions.kt", "DownloadedFiles.kt"]
    .map((file) => readFileSync(join(android, file), "utf8"))
    .join("\n");
  assert.doesNotMatch(source, /[А-Яа-яЁё]/, "Kotlin must not contain hard-coded Cyrillic UI strings");
  assert.doesNotMatch(source, /(?:setContentTitle|setContentText|addAction|setName|text\s*=|invoke\.reject)\([^\n]*"[A-Za-z][A-Za-z ]{2,}"/,
    "user-facing English strings must use Android resources too");

  const english = readFileSync(join(android, "res/values/strings.xml"), "utf8");
  const russian = readFileSync(join(android, "res/values-ru/strings.xml"), "utf8");
  const generator = readFileSync(join(root, "scripts/android-native.mjs"), "utf8");
  for (const resource of ["file_no_handler", "file_access_error", "call_incoming", "call_answer", "call_decline", "call_active", "ble_channel", "ble_active", "ble_stop", "push_channel", "push_event", "push_message", "push_call", "push_recent", "push_error", "permission_unknown", "permission_unavailable", "call_channel", "call_active_channel", "call_notification_error", "push_call_channel", "push_recent_channel", "push_title"]) {
    assert.match(english, new RegExp(`<string name="${resource}">`), `English resource ${resource}`);
    assert.match(russian, new RegExp(`<string name="${resource}">`), `Russian resource ${resource}`);
  }
  assert.match(generator, /src-tauri\/android\/res\/\$\{values\}\/strings\.xml/);
  assert.match(generator, /values-ru/);
});

test("NSIS exposes English and Russian strings for Tauri and installer hooks", () => {
  const root = fileURLToPath(new URL("../../../", import.meta.url));
  const config = JSON.parse(readFileSync(join(root, "apps/client/src-tauri/tauri.conf.json"), "utf8"));
  const nsis = config.bundle.windows.nsis;
  assert.deepEqual(nsis.languages, ["English", "Russian"]);
  assert.equal(nsis.displayLanguageSelector, true);
  assert.deepEqual(nsis.customLanguageFiles, {
    English: "nsis/English.nsh.in",
    Russian: "nsis/Russian.nsh.in",
  });
  const hooks = readFileSync(join(root, "apps/client/src-tauri/nsis/hooks.nsh"), "utf8");
  const nsisDir = join(root, "apps/client/src-tauri");
  const english = readFileSync(join(nsisDir, nsis.customLanguageFiles.English), "utf8");
  const russian = readFileSync(join(nsisDir, nsis.customLanguageFiles.Russian), "utf8");
  // Tauri prepends a BOM to custom language inputs, but includes hooks directly.
  assert.equal(hooks.charCodeAt(0), 0xfeff);
  for (const input of [english, russian]) {
    assert.match(input, /^LangString /);
    assert.doesNotMatch(input, /\{\{product_name\}\}/);
  }
  for (const key of ["addOrReinstall", "alreadyInstalled", "alreadyInstalledLong", "appRunning", "noPermissionToCloseApp", "appRunningOkKill", "failedToKillApp", "chooseMaintenanceOption", "chooseHowToInstall", "createDesktop", "dontUninstall", "dontUninstallDowngrade", "installingWebview2", "newerVersionInstalled", "older", "olderOrUnknownVersionInstalled", "silentDowngrades", "unableToUninstall", "uninstallApp", "uninstallBeforeInstalling", "unknown", "webview2AbortError", "webview2DownloadError", "webview2DownloadSuccess", "webview2Downloading", "webview2InstallError", "webview2InstallSuccess", "deleteAppData", "svyazStopServerError", "svyazServerLocked", "svyazAutostartTitle", "svyazAutostartDescription", "svyazAutostartPrompt", "svyazAutostartCheckbox", "svyazAutostartHint", "svyazSetupLink"]) {
    assert.match(english, new RegExp(`LangString ${key} \\$\\{LANG_ENGLISH\\}`), `English string ${key}`);
    assert.match(russian, new RegExp(`LangString ${key} \\$\\{LANG_RUSSIAN\\}`), `Russian string ${key}`);
  }
  assert.match(hooks, /svyazStopServerError/);
  assert.match(hooks, /svyazAutostartHint/);
  assert.match(hooks, /NSIS_HOOK_PREINSTALL[\s\S]*svyazServerLocked/);
  assert.match(hooks, /\$\{Silent\}[\s\S]*\$PassiveMode/);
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
