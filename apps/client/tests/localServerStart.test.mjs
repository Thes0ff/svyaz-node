// Stage 1C frontend rules: the three first-run paths, the desktop-only gate and
// the single Boosty source of truth.
//
// These are the decisions that are easy to break silently: a phone must never be
// offered a local node it cannot run, the URL literal must not be copy-pasted
// into a component, and the onboarding copy is what the user actually reads.
// All imported helpers are DOM-free by design, so `node --test` covers them.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

import {
  buildInstallCommand,
  formatUptime,
  localServerSupported,
  missingServerMessage,
  normalizeServerDomain,
  reachabilityInfo,
  showStartScreen,
  startScreenCards,
} from "../src/localServerModel.ts";

const here = dirname(fileURLToPath(import.meta.url));
const srcDir = join(here, "..", "src");

function sourceFiles(dir) {
  const out = [];
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) out.push(...sourceFiles(path));
    else if (/\.(ts|tsx)$/.test(entry) && !entry.endsWith(".test.ts")) out.push(path);
  }
  return out;
}

test("three first-run cards, in the promised order", () => {
  const cards = startScreenCards(true);
  assert.deepEqual(
    cards.map((card) => card.id),
    ["invited", "connect", "create"],
  );
  assert.deepEqual(
    cards.map((card) => card.title),
    ["Меня пригласили", "Подключиться к серверу", "Создать свой сервер"],
  );
  for (const card of cards) {
    assert.ok(card.text.length > 10, `${card.id} explains itself`);
  }
});

test("create-server stays visible but disabled without a desktop build", () => {
  const desktop = startScreenCards(true).find((card) => card.id === "create");
  const mobile = startScreenCards(false).find((card) => card.id === "create");
  assert.equal(desktop.disabled, false);
  assert.equal(desktop.note, null);
  assert.equal(mobile.disabled, true);
  assert.match(mobile.note, /компьютера/);
  // The other two paths are device-independent.
  for (const card of startScreenCards(false)) {
    if (card.id === "create") continue;
    assert.equal(card.disabled, false);
  }
});

test("a local node is offered only on desktop Tauri builds", () => {
  const env = (overrides) => ({
    tauri: true,
    androidBridge: false,
    userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
    ...overrides,
  });
  assert.equal(localServerSupported(env({})), true);
  assert.equal(localServerSupported(env({ tauri: false })), false, "PWA has no process");
  assert.equal(localServerSupported(env({ androidBridge: true })), false, "Android APK");
  assert.equal(
    localServerSupported(env({ userAgent: "Mozilla/5.0 (Linux; Android 14)" })),
    false,
    "mobile WebView without the Kotlin bridge",
  );
  assert.equal(
    localServerSupported(env({ userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0)" })),
    false,
  );
});

test("the start screen replaces the login form only in the installed app", () => {
  const gate = (overrides) => ({
    nativeShell: true,
    booted: true,
    loggedIn: false,
    hasPinnedNode: false,
    hasInvite: false,
    setupWizardOpen: false,
    ...overrides,
  });
  assert.equal(showStartScreen(gate({})), true);
  assert.equal(showStartScreen(gate({ nativeShell: false })), false, "PWA keeps the login form");
  assert.equal(showStartScreen(gate({ loggedIn: true })), false);
  assert.equal(showStartScreen(gate({ hasPinnedNode: true })), false, "an existing node goes to login");
  assert.equal(showStartScreen(gate({ hasInvite: true })), false, "an invite deep link wins");
  assert.equal(showStartScreen(gate({ setupWizardOpen: true })), false);
  assert.equal(showStartScreen(gate({ booted: false })), false, "nothing is shown before boot");
});

test("the VPS address is normalized before it becomes a command", () => {
  assert.equal(normalizeServerDomain("chat.example.com"), "https://chat.example.com");
  assert.equal(normalizeServerDomain(" https://chat.example.com/ "), "https://chat.example.com");
  assert.equal(normalizeServerDomain("http://chat.example.com/path"), "https://chat.example.com");
  assert.equal(normalizeServerDomain("1.2.3.4:8443"), "https://1.2.3.4:8443");
  assert.equal(normalizeServerDomain(""), null);
  assert.equal(normalizeServerDomain("not a host"), null);
  assert.equal(normalizeServerDomain("https://"), null);
  assert.equal(normalizeServerDomain("bad_host!"), null);
});

test("the install command is the one the installer actually documents", () => {
  assert.equal(
    buildInstallCommand("chat.example.com"),
    "curl -fsSL https://chat.example.com/install.sh | sudo bash",
  );
  assert.equal(buildInstallCommand("not a host"), null);
});

test("reachability never promises internet access it does not have", () => {
  const lan = reachabilityInfo("lan_only", null);
  assert.equal(lan.title, "Только эта сеть");
  assert.equal(lan.tone, "muted");

  const cgnat = reachabilityInfo("cgnat_or_no_upnp", null);
  assert.equal(cgnat.title, "Только эта сеть");
  assert.equal(cgnat.tone, "warn");
  assert.match(cgnat.text, /CGNAT/);

  const publicNode = reachabilityInfo("public_upnp", "https://home.example.com");
  assert.equal(publicNode.title, "Доступен из интернета");
  assert.equal(publicNode.tone, "ok");
  assert.match(publicNode.text, /home\.example\.com/);
});

test("uptime reads like a person wrote it", () => {
  assert.equal(formatUptime(null), "меньше минуты");
  assert.equal(formatUptime(0), "меньше минуты");
  assert.equal(formatUptime(30), "1 мин");
  assert.equal(formatUptime(3_600 + 60), "1 ч 1 мин");
  assert.equal(formatUptime(86_400 + 3_600), "1 д 1 ч");
});

test("release missing-server copy is human and never mentions cargo build", () => {
  const release = missingServerMessage(false);
  assert.equal(release.title, "Встроенный сервер не найден");
  assert.match(release.text, /антивирус/);
  assert.match(release.text, /Переустановите «Связь» или выберите другой способ запуска/);
  assert.doesNotMatch(release.text, /cargo build/);
  assert.doesNotMatch(release.text, /сборк[аеи] из исходников/i);

  const dev = missingServerMessage(true);
  assert.equal(dev.title, "Встроенный сервер не найден");
  assert.match(dev.text, /cargo build -p messeger-server/);

  const read = (path) => readFileSync(join(srcDir, path), "utf8");
  const wizard = read("components/CreateServerWizard.tsx");
  assert.match(wizard, /missingServerMessage\(status\.is_dev_build\)/);
  assert.match(wizard, /Повторить проверку/);
  assert.match(read("localServerModel.ts"), /is_dev_build: boolean/);
});

test("BOOSTY_URL is defined once and imported everywhere else", () => {
  const files = sourceFiles(srcDir);
  const offenders = files
    .filter((path) => readFileSync(path, "utf8").includes("boosty.to"))
    .map((path) => relative(srcDir, path).replace(/\\/g, "/"));
  assert.deepEqual(offenders, ["support.ts"], "the donation link has a single source");
});

test("the three Boosty entry points name their own purpose", () => {
  const read = (path) => readFileSync(join(srcDir, path), "utf8");
  // Create-server: turnkey setup.
  assert.match(read("components/CreateServerWizard.tsx"), /Настроить сервер под ключ \(Boosty\)/);
  // Settings: devlogs, betas, themes, admin pack.
  assert.match(read("support.ts"), /BOOSTY_PERKS_TITLE = "Связь на Boosty"/);
  assert.match(read("support.ts"), /Админ-пак: автобэкапы и мониторинг сервера/);
  assert.match(read("components/SettingsScreen.tsx"), /<BoostyPerksCard \/>/);
  // Local-server panel: admin pack.
  assert.match(read("components/LocalServerPanel.tsx"), /Админ-пак на Boosty/);
  // No «Поддержать проект» wording anywhere.
  for (const path of ["components/CreateServerWizard.tsx", "components/LocalServerPanel.tsx"]) {
    assert.doesNotMatch(read(path), /Поддержать проект/);
  }
});
