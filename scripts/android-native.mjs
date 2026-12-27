// Run after `tauri android init`. Only the generated app module is modified.
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const app = join(process.argv[2], "app");
const main = join(app, "src/main");
const pkg = join(main, "java/app/svyaz/node");
const manifest = join(main, "AndroidManifest.xml");
let xml = readFileSync(manifest, "utf8");
if (!/<application\b/.test(xml) || !xml.includes("</application>") ||
    !/<activity\b[^>]*android:name="\.MainActivity"/.test(xml)) {
  throw new Error("Unexpected Tauri Android manifest");
}

function ensure(tag, name, attributes = "", component = false) {
  const existing = xml.match(new RegExp(`<${tag}\\b[^>]*>`, "g"))?.find((entry) =>
    entry.includes(`android:name="${name}"`));
  if (existing) {
    if (attributes && !attributes.split(" ").every((attr) => existing.includes(attr))) {
      throw new Error(`Conflicting Android declaration: ${name}`);
    }
    return;
  }
  const entry = `<${tag} android:name="${name}"${attributes ? ` ${attributes}` : ""} />`;
  if (component) xml = xml.replace("</application>", `    ${entry}\n    </application>`);
  else xml = xml.replace("<application", `${entry}\n    <application`);
}

for (const name of [
  "CAMERA", "RECORD_AUDIO", "MODIFY_AUDIO_SETTINGS", "POST_NOTIFICATIONS",
  "USE_FULL_SCREEN_INTENT", "FOREGROUND_SERVICE", "FOREGROUND_SERVICE_PHONE_CALL",
  "FOREGROUND_SERVICE_MICROPHONE", "FOREGROUND_SERVICE_CAMERA", "MANAGE_OWN_CALLS",
  "VIBRATE", "REQUEST_IGNORE_BATTERY_OPTIMIZATIONS",
  "BLUETOOTH_CONNECT", "BLUETOOTH_ADVERTISE", "FOREGROUND_SERVICE_CONNECTED_DEVICE",
]) ensure("uses-permission", `android.permission.${name}`);
for (const name of ["BLUETOOTH", "BLUETOOTH_ADMIN", "ACCESS_FINE_LOCATION", "BLUETOOTH_SCAN"]) {
  const permission = `android.permission.${name}`;
  const attributes = name === "BLUETOOTH_SCAN"
    ? 'android:usesPermissionFlags="neverForLocation"' : 'android:maxSdkVersion="30"';
  xml = xml.replace(`<uses-permission android:name="${permission}" />`,
    `<uses-permission android:name="${permission}" ${attributes} />`);
  ensure("uses-permission", permission, attributes);
}
ensure("uses-feature", "android.hardware.bluetooth_le", 'android:required="false"');
for (const feature of ["camera", "camera.autofocus", "microphone"]) {
  ensure("uses-feature", `android.hardware.${feature}`, 'android:required="false"');
}
ensure("service", ".CallService", 'android:exported="false" android:foregroundServiceType="phoneCall" android:stopWithTask="true"', true);
ensure("activity", ".CallActivity", 'android:exported="false" android:excludeFromRecents="true" android:taskAffinity=""', true);
ensure("service", ".BleForegroundService", 'android:exported="false" android:foregroundServiceType="connectedDevice" android:stopWithTask="true"', true);
ensure("receiver", ".BleStopReceiver", 'android:exported="false"', true);
const pushService = `<service android:name=".PushServiceImpl" android:exported="false">
            <intent-filter>
                <action android:name="org.unifiedpush.android.connector.PUSH_EVENT" />
            </intent-filter>
        </service>`;
if (!xml.includes(pushService)) {
  if (xml.includes('android:name=".PushServiceImpl"')) throw new Error("Conflicting UnifiedPush service");
  xml = xml.replace("</application>", `    ${pushService}\n    </application>`);
}
writeFileSync(manifest, xml);

// Tauri covers external downloads; file_download_dir can fall back to files/downloads.
const pathsFile = join(main, "res/xml/file_paths.xml");
const paths = readFileSync(pathsFile, "utf8");
const downloads = '<files-path name="svyaz_downloads" path="downloads/" />';
if (!paths.includes(downloads)) {
  if (!paths.includes("</paths>") || paths.includes('name="svyaz_downloads"')) {
    throw new Error("Unexpected Android FileProvider paths");
  }
  writeFileSync(pathsFile, paths.replace("</paths>", `    ${downloads}\n</paths>`));
}

const gradleFile = join(app, "build.gradle.kts");
const gradle = readFileSync(gradleFile, "utf8");
const connector = 'implementation("org.unifiedpush.android:connector:3.3.6")';
if (!gradle.includes(connector)) {
  if (gradle.includes("org.unifiedpush.android:connector:")) throw new Error("Conflicting UnifiedPush dependency");
  writeFileSync(gradleFile, `${gradle}\ndependencies { ${connector} }\n`);
}

mkdirSync(pkg, { recursive: true });
for (const file of ["Permissions.kt", "Calls.kt", "Ble.kt", "BlePolicy.kt", "UnifiedPushBridge.kt", "DownloadedFiles.kt"]) {
  copyFileSync(new URL(`../apps/client/src-tauri/android/${file}`, import.meta.url), join(pkg, file));
}
for (const values of ["values", "values-ru"]) {
  const source = new URL(`../apps/client/src-tauri/android/res/${values}/strings.xml`, import.meta.url);
  const targetDir = join(app, "src/main/res", values);
  // Keep the generated app_name and any operator-provided resources intact.
  const target = join(targetDir, "svyaz_strings.xml");
  mkdirSync(targetDir, { recursive: true });
  copyFileSync(source, target);
}
// The plugin classes are resolved by name via JNI, including in minified APKs.
writeFileSync(join(app, "svyaz-native.pro"),
  "-keep class app.svyaz.node.PermissionsPlugin { *; }\n-keep class app.svyaz.node.CallsPlugin { *; }\n-keep class app.svyaz.node.BlePlugin { *; }\n-keep class app.svyaz.node.UnifiedPushPlugin { *; }\n");
