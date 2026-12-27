import { russianSource } from './localizedSource.mjs';
// Login autostart is a Windows-desktop feature: it writes a per-user `HKCU`
// registry value, which only exists in the native Tauri build on Windows. The
// browser/PWA engine and Android must never show the switch (and the web command
// contract answers `false` instead of failing).

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { isWindowsDesktop } from "../src/windowsDesktop.ts";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const settings = russianSource(readFileSync(join(root, "src/components/SettingsScreen.tsx"), "utf8"));
const commands = readFileSync(join(root, "src/web/commands.ts"), "utf8");

test("autostart setting is visible only on the native Windows desktop", () => {
  assert.equal(isWindowsDesktop("windows"), true);
  for (const platform of ["web", "android", "ios", "linux", "macos", ""]) {
    assert.equal(isWindowsDesktop(platform), false, platform);
  }
});

test("settings screen gates the autostart switch behind the Windows desktop rule", () => {
  assert.match(settings, /isWindowsDesktop\(platform\)/);
  // Both the read and the write use the registry-backed commands.
  assert.match(settings, /invoke<boolean>\("get_autostart_enabled"\)/);
  assert.match(settings, /invoke<boolean>\("set_autostart_enabled", \{ enabled: next \}\)/);
  // A failed write shows a Russian message instead of silently flipping.
  assert.match(settings, /Не удалось изменить автозапуск/);
});

test("web command contract answers false instead of throwing", () => {
  const block = commands.slice(commands.indexOf('case "get_autostart_enabled"'));
  assert.match(block, /case "get_autostart_enabled":\s*\n\s*return false;/);
  assert.match(block, /case "set_autostart_enabled":\s*\n\s*return false;/);
});
