import { russianSource } from './localizedSource.mjs';
// Stage 1C frontend rules: the three first-run paths, the desktop-only gate and
// the single Boosty source of truth.
//
// These are the decisions that are easy to break silently: a phone must never be
// offered a local node it cannot run, the URL literal must not be copy-pasted
// into a component, and the onboarding copy is what the user actually reads.
// All imported helpers are DOM-free by design, so `node --test` covers them.

import assert from "node:assert/strict";
import test from "node:test";
import { errorMessage } from "../src/errorText.ts";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

import {
  advancedAccessOpenByDefault,
  bridgePublicUrl,
  bridgeStatusInfo,
  bridgeUpstreamInputState,
  buildInstallCommand,
  buildCloudInit,
  formatUptime,
  hasBridgePublicConflict,
  homeNodeId,
  isLocalServerUrl,
  isNetworkConnectionError,
  localServerStatusLabel,
  localServerSupported,
  missingServerMessage,
  normalizeServerDomain,
  parseServerAddress,
  publicAccessInfo,
  publicPortHint,
  publicUrlInputState,
  reachabilityInfo,
  shouldShowLocalServerBar,
  showStartScreen,
  startScreenCards,
  vpnNetworkName,
} from "../src/localServerModel.ts";
import { BOOSTY_URL, showBoostySidebar } from "../src/projectLinks.ts";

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

test("VPS address is normalized and classified before building the install command", () => {
  assert.deepEqual(parseServerAddress("https://chat.example.com/"), {
    kind: "domain",
    host: "chat.example.com",
    origin: "https://chat.example.com",
  });
  assert.deepEqual(parseServerAddress("http://203.0.113.7/"), {
    kind: "ip",
    host: "203.0.113.7",
    origin: "https://203.0.113.7",
  });
  assert.equal(parseServerAddress(""), null);
  assert.equal(parseServerAddress("not a host"), null);
  assert.equal(parseServerAddress("999.1.2.3"), null);
  assert.equal(parseServerAddress("http://"), null);
});

test("manual install stays interactive and cloud-init can opt into a private token file", () => {
  const raw = "https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/install.sh";
  const domain = buildInstallCommand("chat.example.com");
  assert.equal(domain, `curl -fsSL ${raw} | sudo bash -s -- --tls domain --domain chat.example.com`);
  assert.equal(buildInstallCommand("https://chat.example.com/"), domain);
  assert.equal(buildInstallCommand("http://203.0.113.7/"), `curl -fsSL ${raw} | sudo bash -s -- --tls ip --ip 203.0.113.7`);
  const cloudInit = buildCloudInit("chat.example.com");
  assert.match(cloudInit, /SHA256SUMS\.txt\.sig/);
  assert.ok(cloudInit.indexOf("openssl pkeyutl -verify") > 0);
  assert.ok(cloudInit.indexOf("sha256sum -c") > cloudInit.indexOf("openssl pkeyutl -verify"));
  assert.ok(cloudInit.indexOf("bash install.sh") > cloudInit.indexOf("sha256sum -c"));
  assert.match(cloudInit, /bash install\.sh --tls domain --domain chat\.example\.com --private-setup --auto-update/);
  assert.match(cloudInit, /run\/svyaz-setup\.link/);
  assert.doesNotMatch(cloudInit, /--setup-stdin|write_files:|[a-f0-9]{64}/);
  const tokenCloudInit = buildCloudInit("203.0.113.7", "ip", "a".repeat(64));
  assert.match(tokenCloudInit, /path: \/run\/svyaz-setup-token/);
  assert.match(tokenCloudInit, /permissions: '0600'/);
  assert.match(tokenCloudInit, /defer: true/);
  assert.match(tokenCloudInit, /--setup-file \/run\/svyaz-setup-token --private-setup/);
  assert.match(tokenCloudInit, /a{64}/);
  for (const packageName of ["curl", "iproute2", "python3", "openssl"]) {
    assert.match(tokenCloudInit, new RegExp(`  - ${packageName}`));
  }
  assert.doesNotMatch(tokenCloudInit.split("runcmd:")[1], /a{64}/);
  assert.equal(buildCloudInit("chat.example.org; id"), null);
  assert.equal(buildCloudInit("chat.example.org", "domain", "\n#bad"), null);
  assert.match(buildCloudInit("203.0.113.7", "sslip"), /--tls sslip --ip 203\.0\.113\.7/);
  assert.equal(buildCloudInit("chat.example.com", "ip"), null);
  assert.equal(buildInstallCommand(""), null);
  assert.equal(buildInstallCommand("not a host"), null);
  assert.equal(buildCloudInit("not a host"), null);
});

test("installer CLI and release assets match the release workflow contract", () => {
  const root = join(here, "..", "..", "..");
  const installer = readFileSync(join(root, "install.sh"), "utf8");
  const deployInstaller = readFileSync(join(root, "deploy", "install.sh"), "utf8");
  const workflow = readFileSync(join(root, ".github", "workflows", "release-server.yml"), "utf8");
  assert.equal(installer, deployInstaller, "root and deploy installers stay in sync");
  for (const flag of ["--domain", "--ip", "--bridge", "--version"]) {
    assert.match(installer, new RegExp(flag));
  }
  for (const token of [
    "svyaz-server-linux-${ARCH}",
    "svyaz-web-dist.tar.gz",
    "SHA256SUMS.txt",
    "/opt/svyaz-node",
    "/var/lib/svyaz-node",
    "/etc/svyaz-node/server.env",
    "svyaz-node.service",
    "svyaznode",
    "TURN_SECRET",
    "SFU_PUBLIC_IP",
    "TURN_PUBLIC_IP",
    "caddy",
    "sites-available/svyaz-node",
  ]) {
    assert.ok(installer.includes(token), `installer mentions ${token}`);
  }
  assert.ok(workflow.includes("svyaz-server-linux-x86_64"));
  assert.ok(workflow.includes("svyaz-server-linux-aarch64"));
  assert.ok(workflow.includes("svyaz-web-dist.tar.gz"));
  assert.ok(workflow.includes("SHA256SUMS.txt"));
});

test("the VPS wizard explains SSH, warns about IP-only HTTPS and never shows a placeholder command", () => {
  const wizard = russianSource(readFileSync(join(srcDir, "components/CreateServerWizard.tsx"), "utf8"));
  assert.match(wizard, /Подключитесь к серверу по SSH и выполните команду/);
  assert.match(wizard, /автоматический HTTPS не выпустится/);
  assert.match(wizard, /WebRTC/);
  assert.doesNotMatch(wizard, /https:\/\/<адрес>\/install\.sh/);
  assert.doesNotMatch(wizard, /curl -fsSL https:\/\/<адрес>/);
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

  const read = (path) => russianSource(readFileSync(join(srcDir, path), "utf8"));
  const wizard = read("components/CreateServerWizard.tsx");
  assert.match(wizard, /missingServerMessage\(status\.is_dev_build\)/);
  assert.match(wizard, /Повторить проверку/);
  assert.match(read("localServerModel.ts"), /is_dev_build: boolean/);
});

test("pre-login local server bar shows for enabled nodes and loopback pins", () => {
  const config = {
    enabled: false,
    autostart_with_system: false,
    data_dir: "",
    port: 8088,
    node_name: "Домашний узел",
    upnp_enabled: true,
    public_url: null,
    bridge_upstream_url: null,
  };
  assert.equal(shouldShowLocalServerBar({ config }, "https://chat.example.org"), false);
  assert.equal(shouldShowLocalServerBar({ config }, "http://127.0.0.1:8088"), true);
  assert.equal(shouldShowLocalServerBar({ config }, "http://localhost:8088"), true);
  assert.equal(shouldShowLocalServerBar({ config: { ...config, enabled: true } }, null), true);
  assert.equal(shouldShowLocalServerBar(null, "http://127.0.0.1:8088"), false);

  assert.equal(isLocalServerUrl("http://127.0.0.1:8088"), true);
  assert.equal(isLocalServerUrl("http://[::1]:8088"), true);
  assert.equal(isLocalServerUrl("http://192.168.1.5:8088"), false);
  assert.equal(isLocalServerUrl("https://chat.example.org"), false);
  assert.equal(isLocalServerUrl(null), false);
  assert.equal(isLocalServerUrl("http://192.168.1.5:18088", ["192.168.1.5"]), true);
  assert.equal(isLocalServerUrl("http://26.12.34.56:18088", ["26.12.34.56"]), true);
  assert.equal(isLocalServerUrl("http://100.64.1.2:18088", ["10.0.0.2"]), false);

  assert.equal(localServerStatusLabel({ running: true, available: true, last_error: null }), "работает");
  assert.equal(localServerStatusLabel({ running: false, available: true, last_error: null }), "остановлен");
  assert.equal(localServerStatusLabel({ running: false, available: true, last_error: "boom" }), "ошибка");
  assert.equal(localServerStatusLabel({ running: false, available: false, last_error: null }), "ошибка");
});

test("stopped local server bar still shows for LAN URL, node_id match and data_dir", () => {
  const config = {
    enabled: false,
    autostart_with_system: false,
    data_dir: "",
    port: 18088,
    node_name: "Домашний узел",
    upnp_enabled: true,
    public_url: null,
    bridge_upstream_url: null,
  };
  const nodeId = "svyaz1abcdefghijklmnopqrstuvwxyz";
  const stopped = {
    config,
    running: false,
    available: true,
    last_error: null,
    local_ips: ["192.168.1.77", "26.5.6.7"],
    local_node_id: nodeId,
    data_dir_initialized: false,
    lan_urls: [],
    vpn_urls: [],
  };
  // LAN URL of this PC even when local_server.json.enabled is false.
  assert.equal(shouldShowLocalServerBar(stopped, "http://192.168.1.77:18088"), true);
  // Radmin/Hamachi/Tailscale address of this PC.
  assert.equal(shouldShowLocalServerBar(stopped, "http://26.5.6.7:18088"), true);
  // Pinned node id matches the local node key while the server is stopped.
  assert.equal(
    shouldShowLocalServerBar(stopped, "https://my-public.example.org", nodeId),
    true,
  );
  // Local node DB/key already exists in data_dir.
  assert.equal(
    shouldShowLocalServerBar({ ...stopped, data_dir_initialized: true }, "https://remote.example.org"),
    true,
  );
  // A different remote node with fresh local data stays hidden.
  assert.equal(
    shouldShowLocalServerBar(stopped, "https://remote.example.org", "svyaz1zzzzzzzzzzzzzzzzzzzzzzzzzz"),
    false,
  );
  // Running node is shown even before the URL is recognised.
  assert.equal(shouldShowLocalServerBar({ ...stopped, running: true }, "https://remote.example.org"), true);

  assert.equal(isNetworkConnectionError("Failed to fetch"), true);
  assert.equal(isNetworkConnectionError("net::ERR_CONNECTION_REFUSED"), true);
  assert.equal(isNetworkConnectionError("connection refused"), true);
  assert.equal(isNetworkConnectionError("Неверный логин или пароль"), false);

  const quickbar = russianSource(readFileSync(join(srcDir, "components/LocalServerQuickBar.tsx"), "utf8"));
  assert.match(quickbar, /3_500/);
  assert.match(quickbar, /LOCAL_SERVER_STATUS_EVENT/);
  assert.match(quickbar, /LOCAL_SERVER_RECHECK_EVENT/);
  assert.match(quickbar, /addEventListener\("focus"/);
  assert.match(quickbar, /pinnedNodeId/);
  const login = russianSource(readFileSync(join(srcDir, "components/LoginScreen.tsx"), "utf8"));
  assert.match(login, /pinnedNodeId=\{nodeId\}/);
});

test("public access helpers explain internet, bridge, VPN and manual URLs", () => {
  const config = {
    enabled: true,
    autostart_with_system: false,
    data_dir: "",
    port: 8088,
    node_name: "Домашний узел",
    upnp_enabled: true,
    public_url: null,
    bridge_upstream_url: null,
  };
  const upnp = publicAccessInfo({
    reachability: "public_upnp",
    external_url: "http://203.0.113.7:8088",
    bridge_public_url: null,
    config,
  });
  assert.equal(upnp.mode, "upnp");
  assert.match(upnp.title, /требуется HTTPS/);
  assert.equal(upnp.url, null);

  const bridge = publicAccessInfo({
    reachability: "public_bridge",
    external_url: null,
    bridge_public_url: "https://bridge.example.com/bridge/svyaz1abc",
    config,
  });
  assert.equal(bridge.mode, "bridge");
  assert.equal(bridge.title, "Доступен через узел-мост");
  assert.equal(bridge.url, "https://bridge.example.com/bridge/svyaz1abc");

  const local = publicAccessInfo({
    reachability: "cgnat_or_no_upnp",
    external_url: null,
    bridge_public_url: null,
    config,
  });
  assert.equal(local.mode, "local");
  assert.match(local.text, /белый IP или адрес VPN|узел-мост/);

  assert.equal(vpnNetworkName("http://26.1.2.3:8088"), "Radmin VPN");
  assert.equal(vpnNetworkName("http://25.4.5.6:8088"), "Hamachi");
  assert.equal(vpnNetworkName("http://100.64.1.2:8088"), "Tailscale / CGNAT VPN");
  assert.match(publicPortHint(8088), /TCP 8088.*UDP 3578.*UDP 3579/);

  assert.equal(publicUrlInputState("http://203.0.113.7:8088/").ok, false);
  assert.deepEqual(publicUrlInputState("http://192.168.1.7:8088/"), {
    ok: true,
    value: "http://192.168.1.7:8088",
    error: null,
  });
  assert.deepEqual(publicUrlInputState("  "), { ok: true, value: null, error: null });
  assert.equal(publicUrlInputState("ftp://example.org").ok, false);
  assert.equal(publicUrlInputState("chat.example.org").ok, false);

  const wizard = russianSource(readFileSync(join(srcDir, "components/CreateServerWizard.tsx"), "utf8"));
  const panel = russianSource(readFileSync(join(srcDir, "components/LocalServerPanel.tsx"), "utf8"));
  const quickbar = russianSource(readFileSync(join(srcDir, "components/LocalServerQuickBar.tsx"), "utf8"));
  assert.match(wizard, /LocalServerAccessBlock/);
  assert.match(panel, /LocalServerAccessBlock/);
  assert.match(quickbar, /Настроить сервер/);
  assert.match(quickbar, /Повторить проверку|Запустить|Перезапустить/);
});

test("bridge URL input is normalized and only HTTPS origins are accepted", () => {
  assert.deepEqual(bridgeUpstreamInputState(" https://bridge.example.com/ "), {
    ok: true,
    value: "https://bridge.example.com",
    error: null,
  });
  for (const bad of ["   ", "https:", "https:bridge.example.com", "https:///bridge.example.com", "https://user@host", "https://host?", "https://host:0"]) {
    assert.equal(bridgeUpstreamInputState(bad).ok, false, bad);
  }
  for (const bad of ["http://bridge.example.com", "bridge.example.com", "https://bridge.example.com/path"]) {
    const state = bridgeUpstreamInputState(bad);
    assert.equal(state.ok, false, `${bad} must be rejected`);
    assert.match(state.error, /https:\/\/bridge\.example\.com/);
  }
});

test("bridge rejects loopback and this node even if the scheme changes", () => {
  for (const host of ["localhost.", "127.0.0.1", "127.1", "[::1]", "[::ffff:127.0.0.1]", "192.168.1.3:8088", "pc.lan:8088"]) {
    const state = bridgeUpstreamInputState(`https://${host}`, {lan_urls: ["http://pc.lan:8088"]});
    assert.equal(state.ok, false, host);
    assert.match(state.error, /Wi-Fi/);
  }
  assert.match(errorMessage(new Error("400 invalid_bridge_settings")), /HTTPS/);
  assert.doesNotMatch(bridgeStatusInfo({bridge_status: "error", bridge_error: "invalid_bridge_settings", config: {}}).text, /invalid_bridge_settings/);
});

test("installer limits inbound access to the private TCP port and removes it", () => {
  const hooks = readFileSync(new URL("../src-tauri/nsis/hooks.nsh", import.meta.url), "utf8");
  assert.equal(hooks.charCodeAt(0), 0xfeff);
  assert.match(hooks, /add rule name="Svyaz Node Server" .*protocol=TCP localport=8088 profile=private'/);
  assert.match(hooks, /NSIS_HOOK_POSTUNINSTALL[\s\S]*delete rule name="Svyaz Node Server"/);
});

test("advanced direct-access section is collapsed unless a legacy public_url is configured", () => {
  assert.equal(advancedAccessOpenByDefault({ public_url: null, bridge_upstream_url: null }), false);
  assert.equal(
    advancedAccessOpenByDefault({ public_url: "http://203.0.113.7:8088", bridge_upstream_url: null }),
    true,
  );
  assert.equal(
    advancedAccessOpenByDefault({
      public_url: "http://203.0.113.7:8088",
      bridge_upstream_url: "https://bridge.example.com",
    }),
    false,
  );
  assert.equal(
    advancedAccessOpenByDefault({ public_url: null, bridge_upstream_url: "https://bridge.example.com" }),
    false,
  );
});

test("bridge and manual public_url conflict is detected for saved and draft bridge input", () => {
  assert.equal(
    hasBridgePublicConflict({ public_url: "http://203.0.113.7:8088", bridge_upstream_url: null }),
    false,
  );
  assert.equal(
    hasBridgePublicConflict({ public_url: null, bridge_upstream_url: "https://bridge.example.com" }),
    false,
  );
  assert.equal(
    hasBridgePublicConflict(
      { public_url: "http://203.0.113.7:8088", bridge_upstream_url: null },
      "https://bridge.example.com",
    ),
    true,
  );
  assert.equal(
    hasBridgePublicConflict(
      { public_url: "http://203.0.113.7:8088", bridge_upstream_url: "https://bridge.example.com" },
      "   ",
    ),
    true,
  );
});

test("bridge status and public link are human-readable and include a trailing slash", () => {
  const config = {
    enabled: true,
    autostart_with_system: false,
    data_dir: "",
    port: 8088,
    node_name: "Домашний узел",
    upnp_enabled: true,
    public_url: null,
    bridge_upstream_url: "https://bridge.example.com/",
  };
  const connected = bridgeStatusInfo({
    bridge_status: "connected",
    bridge_error: null,
    config,
  });
  assert.equal(connected.tone, "ok");
  assert.match(connected.title, /подключён/i);
  assert.match(connected.text, /HTTPS/);

  const rejected = bridgeStatusInfo({
    bridge_status: "rejected",
    bridge_error: "Мост отклонил подключение",
    config,
  });
  assert.equal(rejected.tone, "warn");
  assert.match(rejected.text, /Node ID/);

  const failed = bridgeStatusInfo({
    bridge_status: "error",
    bridge_error: "Не удалось подключиться к мосту",
    config,
  });
  assert.equal(failed.tone, "warn");
  assert.match(failed.text, /Не удалось подключиться к мосту/);

  assert.equal(
    bridgeStatusInfo({ bridge_status: "disabled", bridge_error: null, config }).title,
    "Мост отключён",
  );
  assert.equal(
    bridgeStatusInfo({
      bridge_status: "disabled",
      bridge_error: null,
      config: { ...config, bridge_upstream_url: null },
    }).title,
    "Мост не настроен",
  );

  assert.equal(
    bridgePublicUrl({
      bridge_status: "connected",
      bridge_public_url: "https://bridge.example.com/bridge/svyaz1abcdefghijklmnopqrstuvwxyz",
      node_id: "svyaz1abcdefghijklmnopqrstuvwxyz",
      local_node_id: null,
      config,
    }),
    "https://bridge.example.com/bridge/svyaz1abcdefghijklmnopqrstuvwxyz/",
  );
  assert.equal(
    bridgePublicUrl({
      bridge_status: "connected",
      bridge_public_url: null,
      node_id: null,
      local_node_id: "svyaz1abcdefghijklmnopqrstuvwxyz",
      config,
    }),
    "https://bridge.example.com/bridge/svyaz1abcdefghijklmnopqrstuvwxyz/",
  );
  assert.equal(
    bridgePublicUrl({ bridge_status: "disabled", bridge_public_url: null, node_id: null, local_node_id: null, config }),
    null,
  );
  assert.equal(homeNodeId({ node_id: null, local_node_id: "svyaz1abc" }), "svyaz1abc");
  assert.equal(homeNodeId({ node_id: "svyaz1node", local_node_id: "svyaz1abc" }), "svyaz1node");
  assert.equal(homeNodeId({ node_id: null, local_node_id: null }), null);
});

test("the external access block puts the bridge first and hides direct access by default", () => {
  const component = russianSource(readFileSync(join(srcDir, "components/LocalServerAccessBlock.tsx"), "utf8"));
  const bridge = russianSource(readFileSync(join(srcDir, "components/BridgeSettings.tsx"), "utf8"));
  assert.match(bridge, /Доступ из интернета \(для домашнего Wi-Fi не нужно\)/);
  assert.match(component, /<BridgeSection status=\{status.bridge_status\}>/);
  assert.match(component, /Доступ через узел-мост \(VPS\)/);
  assert.match(component, /Работает за CGNAT и без проброса портов на роутере/);
  assert.match(component, /placeholder="https:\/\/bridge\.example\.com"/);
  assert.match(component, /Скопировать Node ID/);
  assert.match(component, /Передайте этот ID администратору моста/);
  assert.match(component, /Node ID появится после первого запуска узла/);
  assert.match(component, /Публичная HTTPS-ссылка готова/);
  assert.match(component, /Для продвинутых: прямой доступ \(белый IP, проброс портов, UPnP\)/);
  assert.match(component, /Очистить ручной адрес/);
  assert.match(component, /Внешний адрес|внешний адрес/i);
  assert.match(component, /203\.0\.113\.7/);
  assert.ok(
    component.indexOf("Доступ через узел-мост (VPS)") <
      component.indexOf("Для продвинутых: прямой доступ"),
    "bridge block is rendered before advanced direct access",
  );
});

test("BOOSTY_URL is defined once and imported everywhere else", () => {
  assert.equal(BOOSTY_URL, "https://boosty.to/svyaznode");
  const files = sourceFiles(srcDir);
  const offenders = files
    .filter((path) => readFileSync(path, "utf8").includes("boosty.to"))
    .map((path) => relative(srcDir, path).replace(/\\/g, "/"));
  assert.deepEqual(offenders, ["projectLinks.ts"], "the donation link has a single source");
});

test("sidebar Boosty defaults to visible and only explicit false hides it", () => {
  assert.equal(showBoostySidebar(undefined), true);
  assert.equal(showBoostySidebar("true"), true);
  assert.equal(showBoostySidebar(""), true);
  assert.equal(showBoostySidebar("false"), false);
});

test("sidebar uses the build flag and support links suppress referrers", () => {
  const sidebar = russianSource(readFileSync(join(srcDir, "components/Sidebar.tsx"), "utf8"));
  const support = russianSource(readFileSync(join(srcDir, "components/SupportProject.tsx"), "utf8"));
  assert.match(sidebar, /showSidebarSupport = showBoostySidebar\(import\.meta\.env\.VITE_SHOW_BOOSTY_SIDEBAR\)/);
  assert.match(sidebar, /\{showSidebarSupport && \(/);
  assert.match(support, /target="_blank"\s+rel="noopener noreferrer"/);
});

test("settings consolidate Boosty and keep the local server panel free of promotion", () => {
  const read = (path) => russianSource(readFileSync(join(srcDir, path), "utf8"));
  // Create-server: turnkey setup.
  assert.match(read("components/CreateServerWizard.tsx"), /Настроить сервер под ключ \(Boosty\)/);
  // Settings: devlogs, betas, themes, admin pack.
  assert.match(read("support.ts"), /SUPPORT_TITLE = "Наш Boosty"/);
  assert.match(read("components/SupportProject.tsx"), /onClick=\{openSupportProject\}>\{SUPPORT_TITLE\}/);
  assert.match(read("support.ts"), /Админ-пак: автобэкапы и мониторинг сервера/);
  assert.match(read("components/SettingsScreen.tsx"), /<BoostyPerksCard \/>/);
  assert.ok(!read("components/SettingsScreen.tsx").includes("<SupportProjectCard"));
  assert.ok(!read("components/LocalServerPanel.tsx").includes("Админ-пак на Boosty"));
  // No «Поддержать проект» wording anywhere.
  for (const path of ["components/CreateServerWizard.tsx", "components/LocalServerPanel.tsx"]) {
    assert.doesNotMatch(read(path), /Поддержать проект/);
  }
});
