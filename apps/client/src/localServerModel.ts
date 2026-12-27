// Pure model of the desktop sidecar panel (stage 1C).
//
// Everything here is DOM-free (only pure project-link constants are imported)
// so `node --test` can cover the decisions that are easy to get wrong: which
// devices may run a node, what the three first-run cards say, and how the
// LAN/UPnP answer is worded. The Tauri command wrappers live in `localServer.ts`,
// which re-exports this module.

import { INSTALL_SCRIPT_URL, RELEASE_DOWNLOAD_URL } from "./projectLinks.ts";
import { RELEASE_PUBLIC_KEY } from "./updateFeed.ts";
import { isLocalOrPrivateHost, parseNodeAddress } from "./nodeSetup.ts";
import { errorMessage } from "./errorText.ts";

/** Persisted configuration; mirrors `local_server::LocalServerConfig`. */
export interface LocalServerConfig {
  enabled: boolean;
  autostart_with_system: boolean;
  data_dir: string;
  port: number;
  node_name: string;
  upnp_enabled: boolean;
  /** Explicit external address (white IP or VPN address), without trailing `/`. */
  public_url: string | null;
  bridge_upstream_url: string | null;
}

/** `lan_only` | `public_upnp` | `cgnat_or_no_upnp`; kept open for new values. */
export type Reachability = "lan_only" | "public_upnp" | "cgnat_or_no_upnp" | string;

/** Answer of `local_server_status`; mirrors `local_server::LocalServerStatus`. */
export interface LocalServerStatus {
  available: boolean;
  is_dev_build: boolean;
  binary_path: string | null;
  /** Node id derived from `<data_dir>/node_identity.key` while stopped. */
  local_node_id: string | null;
  /** `node_identity.key` or `server.db` exists in the node data directory. */
  data_dir_initialized: boolean;
  /** Non-loopback IPv4 addresses of this PC (LAN + VPN interfaces). */
  local_ips: string[];
  config: LocalServerConfig;
  running: boolean;
  pid: number | null;
  uptime_secs: number | null;
  setup_link: string | null;
  setup_required: boolean;
  node_id: string | null;
  node_name: string | null;
  node_version: string | null;
  lan_urls: string[];
  /** Virtual networks (Radmin VPN / Hamachi / Tailscale) discovered on this PC. */
  vpn_urls: string[];
  external_url: string | null;
  public_url: string | null;
  reachability: Reachability;
  upnp_error: string | null;
  external_ip: string | null;
  bridge_status: string;
  bridge_public_url: string | null;
  bridge_error: string | null;
  data_dir: string;
  data_bytes: number;
  log_path: string;
  /** Last lines of local-server.log for the pre-login setup modal. */
  log_tail: string[];
  last_error: string | null;
}

/** Inputs the platform gate needs; a plain object so tests stay DOM-free. */
export interface LocalServerEnv {
  tauri: boolean;
  androidBridge: boolean;
  userAgent: string;
}

/**
 * A node can only live on a real desktop build. The PWA has no process to
 * spawn, Android has no `svyaz-server` binary, and both would otherwise show a
 * button that always fails.
 */
export function localServerSupported(env: LocalServerEnv): boolean {
  if (!env.tauri) return false;
  if (env.androidBridge) return false;
  return !/Android|iPhone|iPad|iPod/i.test(env.userAgent || "");
}

// -- onboarding model --------------------------------------------------------

export type StartPath = "invited" | "connect" | "create";

export interface StartCard {
  id: StartPath;
  title: string;
  text: string;
  /** The card is visible but cannot be chosen here (mobile «создать сервер»). */
  disabled: boolean;
  /** Why it is disabled, or `null` when it works. */
  note: string | null;
}

/**
 * The three first-run cards, in order. «Создать свой сервер» stays visible on
 * phones (it explains where the server actually lives) but is disabled, so the
 * user is never sent into a flow that cannot work on this device.
 */
export function startScreenCards(desktop: boolean): StartCard[] {
  return [
    {
      id: "invited",
      title: "Меня пригласили",
      text: "Подключитесь к узлу, с которого пришло приглашение, и зарегистрируйтесь по коду.",
      disabled: false,
      note: null,
    },
    {
      id: "connect",
      title: "Подключиться к серверу",
      text: "У меня уже есть узел: введу адрес или вставлю ссылку настройки.",
      disabled: false,
      note: null,
    },
    {
      id: "create",
      title: "Создать свой сервер",
      text: desktop
        ? "Запустить узел на этом компьютере, развернуть на VPS или заказать настройку под ключ."
        : "Узел живёт на компьютере или VPS. На телефоне можно подключиться к уже готовому узлу.",
      disabled: !desktop,
      note: desktop ? null : "Запустить узел можно только в приложении для компьютера.",
    },
  ];
}

/**
 * Whether the installed app shows the three cards instead of the login form.
 * The PWA is excluded on purpose: it is served by a node already, so “выберите
 * сервер” would only offer it the node it came from.
 */
export function showStartScreen(gate: {
  nativeShell: boolean;
  booted: boolean;
  loggedIn: boolean;
  hasPinnedNode: boolean;
  hasInvite: boolean;
  setupWizardOpen: boolean;
}): boolean {
  return (
    gate.nativeShell &&
    gate.booted &&
    !gate.loggedIn &&
    !gate.hasPinnedNode &&
    !gate.hasInvite &&
    !gate.setupWizardOpen
  );
}

// -- VPS wizard --------------------------------------------------------------

/**
 * Turn «chat.example.com», «https://chat.example.com/» or «1.2.3.4:8443» into
 * an origin, or `null` when the input cannot be a host at all.
 */
export function normalizeServerDomain(raw: string): string | null {
  const text = raw.trim().replace(/^https?:\/\//i, "").replace(/\/+$/, "");
  if (!text || /\s/.test(text) || text.length > 255) return null;
  const hostPort = text.split("/")[0];
  if (!/^[A-Za-z0-9.-]+(:\d{1,5})?$/.test(hostPort)) return null;
  const host = hostPort.split(":")[0];
  if (!host || host.startsWith(".") || host.endsWith(".")) return null;
  return `https://${hostPort}`;
}

export type ServerAddressKind = "domain" | "ip";

export interface ServerAddress {
  kind: ServerAddressKind;
  /** Normalized host without scheme/path/trailing slash. */
  host: string;
  origin: string;
}

function isIPv4(host: string): boolean {
  const parts = host.split(".");
  if (parts.length !== 4) return false;
  return parts.every(
    (part) => /^\d{1,3}$/.test(part) && Number(part) <= 255 && String(Number(part)) === part,
  );
}

/**
 * Normalize the VPS address field for the installer: strip `http://`,
 * `https://`, any path and trailing `/`, then classify IPv4 vs domain.
 */
export function parseServerAddress(raw: string): ServerAddress | null {
  let host = raw.trim().replace(/^https?:\/\//i, "").replace(/\/+$/, "");
  if (!host || /\s/.test(host)) return null;
  const slash = host.indexOf("/");
  if (slash >= 0) host = host.slice(0, slash);
  if (!host || host.includes(":")) return null;
  if (isIPv4(host)) {
    return { kind: "ip", host, origin: `https://${host}` };
  }
  const lower = host.toLowerCase();
  if (lower.length > 253) return null;
  const labels = lower.split(".");
  if (labels.length < 2) return null;
  if (labels.every((label) => /^\d+$/.test(label))) return null;
  if (
    !labels.every((label) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))
  ) {
    return null;
  }
  return { kind: "domain", host: lower, origin: `https://${lower}` };
}

/** The one command the operator copies on the VPS. */
export function buildInstallCommand(address: string): string | null {
  const target = parseServerAddress(address);
  if (!target) return null;
  const flag = target.kind === "ip" ? `--tls ip --ip ${target.host}` : `--tls domain --domain ${target.host}`;
  return `curl -fsSL ${INSTALL_SCRIPT_URL} | sudo bash -s -- ${flag}`;
}

export type VpsTlsMode = "domain" | "ip" | "sslip";

/** Cloud-init installer runner; an opt-in setup token exists only in a 0600 /run file. */
export function buildCloudInit(address: string, mode?: VpsTlsMode, setupToken?: string): string | null {
  const target = parseServerAddress(address);
  if (!target) return null;
  const tls = mode ?? (target.kind === "ip" ? "ip" : "domain");
  if ((tls === "domain" && target.kind !== "domain") || (tls !== "domain" && target.kind !== "ip")) return null;
  if (setupToken !== undefined && !/^[a-f0-9]{64}$/.test(setupToken)) return null;
  const args = tls === "domain" ? `--tls domain --domain ${target.host}`
    : tls === "ip" ? `--tls ip --ip ${target.host}` : `--tls sslip --ip ${target.host}`;
  const tokenFile = setupToken === undefined ? "" : `write_files:\n  - path: /run/svyaz-setup-token\n    owner: root:root\n    permissions: '0600'\n    defer: true\n    content: |\n      ${setupToken}\n`;
  const tokenArgs = setupToken === undefined ? "--private-setup"
    : "--setup-file /run/svyaz-setup-token --private-setup";
  // The DER header for Ed25519 SubjectPublicKeyInfo is exactly 12 bytes.
  return `#cloud-config
# The private setup link is written to /run/svyaz-setup.link with mode 0600.
package_update: true
packages:
  - curl
  - iproute2
  - python3
  - openssl
${tokenFile}runcmd:
  - |
    set -eu
    work=$(mktemp -d /run/svyaz-install.XXXXXXXX)
    trap 'rm -rf -- "$work"${setupToken ? "; rm -f /run/svyaz-setup-token" : ""}' EXIT
    cd "$work"
    for asset in install.sh SHA256SUMS.txt SHA256SUMS.txt.sig; do
      curl -fsSL --retry 3 "${RELEASE_DOWNLOAD_URL}/$asset" -o "$asset"
    done
    echo 'MCowBQYDK2VwAyEA${RELEASE_PUBLIC_KEY}' | base64 -d > public.der
    base64 -d SHA256SUMS.txt.sig > signature
    openssl pkeyutl -verify -rawin -pubin -keyform DER -inkey public.der -in SHA256SUMS.txt -sigfile signature
    awk '$2=="install.sh" && NF==2 {print; n++} END {exit n!=1}' SHA256SUMS.txt > install.sha256
    sha256sum -c install.sha256
    bash install.sh ${args} ${tokenArgs} --auto-update
`;
}

// -- status model ------------------------------------------------------------

export interface ReachabilityInfo {
  title: string;
  text: string;
  tone: "ok" | "warn" | "muted";
}

/**
 * Copy for the «Встроенный сервер не найден» state. Developer build hints must
 * never leak into a release installer: users only get a human explanation.
 */
// -- pre-login local server controls -----------------------------------------

/** Tauri event emitted by `local_server.rs` on start/stop/restart. */
export const LOCAL_SERVER_STATUS_EVENT = "local-server-status-changed";
/** Window event dispatched when a login/connect network error should re-check the node. */
export const LOCAL_SERVER_RECHECK_EVENT = "svyaz-node-local-server-recheck";

function hostOfUrl(url: string): string {
  try {
    return new URL(url).hostname.toLowerCase().replace(/^\[|\]$/g, "");
  } catch {
    return "";
  }
}

/** Loopback or one of this PC's LAN/VPN addresses. */
export function isLocalServerUrl(
  url: string | null | undefined,
  localIps: string[] = [],
): boolean {
  if (!url) return false;
  try {
    const parsed = new URL(url);
    const host = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, "");
    if (
      host === "localhost" ||
      host === "::1" ||
      host === "0.0.0.0" ||
      host.startsWith("127.")
    ) {
      return true;
    }
    return localIps.some((ip) => ip.trim().toLowerCase().replace(/^\[|\]$/g, "") === host);
  } catch {
    return false;
  }
}

/** Human status of the embedded node for the compact login-screen bar. */
export function localServerStatusLabel(
  status: Pick<LocalServerStatus, "running" | "available" | "last_error">,
): "работает" | "остановлен" | "ошибка" {
  if (status.running) return "работает";
  if (!status.available || status.last_error) return "ошибка";
  return "остановлен";
}

type QuickBarStatus = Pick<LocalServerStatus, "config"> &
  Partial<
    Pick<
      LocalServerStatus,
      | "running"
      | "local_ips"
      | "local_node_id"
      | "data_dir_initialized"
      | "lan_urls"
      | "vpn_urls"
    >
  >;

/**
 * Show the «Мой сервер» bar when the embedded node is alive/enabled, or when the
 * pinned node points to loopback / any LAN or VPN IP of this PC, or matches the
 * local node identity/data directory even while the server is stopped.
 */
export function shouldShowLocalServerBar(
  status: QuickBarStatus | null | undefined,
  pinnedUrl: string | null | undefined,
  pinnedNodeId?: string | null,
): boolean {
  if (!status) return false;
  if (status.running === true || status.config.enabled) return true;
  const localIps = [
    ...(status.local_ips ?? []),
    ...(status.lan_urls ?? []).map(hostOfUrl),
    ...(status.vpn_urls ?? []).map(hostOfUrl),
  ].filter(Boolean);
  if (isLocalServerUrl(pinnedUrl, localIps)) return true;
  if (pinnedNodeId && status.local_node_id && pinnedNodeId === status.local_node_id) {
    return true;
  }
  if (status.data_dir_initialized === true) return true;
  return false;
}

/** Was this login/connect failure a dead local node rather than bad credentials? */
export function isNetworkConnectionError(message: string | null | undefined): boolean {
  if (!message) return false;
  return /failed to fetch|connection refused|econnrefused|err_connection_refused|networkerror|load failed|fetch failed|connection reset|network request failed|не удалось связаться|сетевая ошибка/i.test(
    message,
  );
}

export interface PublicAccessInfo {
  mode: "upnp" | "bridge" | "configured" | "local";
  url: string | null;
  title: string;
  text: string;
  tone: "ok" | "warn" | "muted";
}

/** Honest summary for the «Доступ из других сетей и городов» block. */
export function publicAccessInfo(
  status: Pick<
    LocalServerStatus,
    "reachability" | "external_url" | "bridge_public_url" | "config"
  >,
): PublicAccessInfo {
  if (status.reachability === "public_upnp" && status.external_url) {
    if (!parseNodeAddress(status.external_url)) {
      return { mode: "upnp", url: null, ...httpsRequired };
    }
    return {
      mode: "upnp",
      url: status.external_url,
      title: "Доступен из интернета",
      text: "Роутер открыл порт, узел доступен из других сетей и городов.",
      tone: "ok",
    };
  }
  if (status.bridge_public_url && (status.reachability === "public_bridge" || !status.external_url)) {
    return {
      mode: "bridge",
      url: status.bridge_public_url,
      title: "Доступен через узел-мост",
      text: "Публичный адрес моста можно отправить друзьям или открыть с телефона.",
      tone: "ok",
    };
  }
  if (status.reachability === "public_configured" || status.config.public_url) {
    const url = status.external_url ?? status.config.public_url;
    if (url && !parseNodeAddress(url)) return { mode: "configured", url: null, ...httpsRequired };
    return {
      mode: "configured",
      url,
      title: "Указан внешний адрес",
      text: "Узел сообщает этот адрес в ссылках приглашения и настройки.",
      tone: "ok",
    };
  }
  return {
    mode: "local",
    url: null,
    title: "Только локальные адреса",
    text:
      "Сейчас узел виден только в этой сети. Чтобы подключаться из другого города, " +
      "укажите белый IP или адрес VPN, либо подключите узел-мост.",
    tone: "muted",
  };
}

export interface BridgeStatusInfo {
  title: string;
  text: string;
  tone: "ok" | "warn" | "muted";
}

/** Human wording for the existing bridge client status/error pair. */
export function bridgeStatusInfo(
  status: Pick<LocalServerStatus, "bridge_status" | "bridge_error" | "config">,
): BridgeStatusInfo {
  const error = status.bridge_error?.trim() && errorMessage(status.bridge_error.trim());
  const configured = Boolean(status.config.bridge_upstream_url?.trim());
  switch (status.bridge_status) {
    case "connected":
      return {
        tone: "ok",
        title: "Мост подключён",
        text: "Публичная HTTPS-ссылка готова — её можно открыть с телефона и в браузере.",
      };
    case "connecting":
      return {
        tone: "muted",
        title: "Подключение к мосту…",
        text: "Узел устанавливает исходящее соединение с мостом. Обычно это занимает несколько секунд.",
      };
    case "rejected":
      return {
        tone: "warn",
        title: "Мост отклонил подключение",
        text:
          "Проверьте, что Node ID добавлен в список разрешённых узлов на мосту." +
          (error ? ` (${error})` : ""),
      };
    case "error":
      return {
        tone: "warn",
        title: "Мост временно недоступен",
        text:
          `${error || "Не удалось подключиться к мосту"}. ` +
          "Узел будет переподключаться автоматически.",
      };
    default:
      return configured
        ? {
            tone: "muted",
            title: "Мост отключён",
            text: "Сохранённый адрес моста не используется. Включите мост, чтобы получить публичную HTTPS-ссылку.",
          }
        : {
            tone: "muted",
            title: "Мост не настроен",
            text: "Введите HTTPS-адрес узла-моста, чтобы получить публичную ссылку без проброса портов.",
          };
  }
}

/** Normalize/validate the bridge upstream URL (`https://host`, no path or trailing /). */
export function bridgeUpstreamInputState(
  raw: string,
  network: Partial<Pick<LocalServerStatus, "lan_urls" | "local_ips" | "vpn_urls">> = {},
): PublicUrlInputState {
  const trimmed = raw.trim();
  try {
    const parsed = new URL(trimmed);
    const host = parsed.hostname.replace(/\.$/, "");
    const localIps = [
      ...(network.local_ips ?? []),
      ...(network.lan_urls ?? []).map(hostOfUrl),
      ...(network.vpn_urls ?? []).map(hostOfUrl),
    ];
    // URL canonicalizes IPv6 literals and keeps the brackets. Exclude mapped IPv4,
    // unique-local and link-local addresses as well as the unspecified address.
    const localV6 = host === "[::]" || host.startsWith("[::ffff:") || /^\[(fc|fd|fe[89ab])/.test(host);
    if (isLocalOrPrivateHost(host) || isLocalServerUrl(trimmed, localIps) ||
        host.endsWith(".localhost") || localV6) {
      return { ok: false, value: null, error: "Укажите внешний HTTPS-адрес VPS-моста. Для подключения телефона по домашнему Wi-Fi мост не нужен." };
    }
    if (!/^https:\/\/[^\s\\/?#@]+\/?$/i.test(trimmed) || !host || parsed.port === "0") {
      throw new Error("invalid");
    }
    return { ok: true, value: parsed.origin, error: null };
  } catch {
    return {
      ok: false,
      value: null,
      error: "Укажите HTTPS-адрес моста без пути, например https://bridge.example.com.",
    };
  }
}

/** The home node public address through the bridge, with a trailing slash. */
export function bridgePublicUrl(
  status: Pick<
    LocalServerStatus,
    "bridge_status" | "bridge_public_url" | "node_id" | "local_node_id" | "config"
  >,
): string | null {
  const nodeId = status.node_id ?? status.local_node_id;
  const upstream = status.config.bridge_upstream_url?.trim().replace(/\/+$/, "");
  const raw =
    status.bridge_public_url?.trim() ||
    (status.bridge_status === "connected" && upstream && nodeId ? `${upstream}/bridge/${nodeId}` : "");
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:" || !parsed.hostname) return null;
  } catch {
    return null;
  }
  return `${raw.replace(/\/+$/, "")}/`;
}

/** Home node id shown in the bridge setup block, even while the node is stopped. */
export function homeNodeId(
  status: Pick<LocalServerStatus, "node_id" | "local_node_id">,
): string | null {
  const id = (status.node_id ?? status.local_node_id)?.trim();
  return id ? id : null;
}

/** Keep an existing direct-access setup visible unless a bridge is configured. */
export function advancedAccessOpenByDefault(
  config: Pick<LocalServerConfig, "public_url" | "bridge_upstream_url">,
): boolean {
  const publicUrl = config.public_url?.trim() ?? "";
  const bridge = config.bridge_upstream_url?.trim() ?? "";
  return Boolean(publicUrl && !bridge);
}

/** A stale manual public_url next to a bridge address would shadow the bridge. */
export function hasBridgePublicConflict(
  config: Pick<LocalServerConfig, "public_url" | "bridge_upstream_url">,
  bridgeDraft: string = config.bridge_upstream_url ?? "",
): boolean {
  const manual = config.public_url?.trim() ?? "";
  const bridge = bridgeDraft.trim() || (config.bridge_upstream_url?.trim() ?? "");
  return Boolean(manual && bridge);
}

/** Friendly name of a Radmin/Hamachi/Tailscale URL from the `vpn_urls` list. */
export function vpnNetworkName(url: string): string {
  try {
    const host = new URL(url).hostname;
    const first = Number.parseInt(host.split(".")[0] ?? "", 10);
    if (first === 26) return "Radmin VPN";
    if (first === 25) return "Hamachi";
    if (first === 100) {
      const second = Number.parseInt(host.split(".")[1] ?? "", 10);
      if (second >= 64 && second <= 127) return "Tailscale / CGNAT VPN";
    }
  } catch {
    /* fall through */
  }
  return "VPN-сеть";
}

/** Port hint under the manual public address field. */
export function publicPortHint(port: number): string {
  return `Для белого IP пробросьте на роутере TCP ${port}, UDP 3578, UDP 3579.`;
}

export interface PublicUrlInputState {
  ok: boolean;
  value: string | null;
  error: string | null;
}

/** Validate/normalize a manual external URL before saving `local_server.json`. */
export function publicUrlInputState(raw: string): PublicUrlInputState {
  const trimmed = raw.trim().replace(/\/+$/, "");
  if (!trimmed) return { ok: true, value: null, error: null };
  try {
    const parsed = new URL(trimmed);
    if (
      !parseNodeAddress(trimmed) || !/^https?:\/\//i.test(trimmed) ||
      !parsed.hostname ||
      parsed.username ||
      parsed.password ||
      parsed.search ||
      parsed.hash
    ) {
      throw new Error("invalid");
    }
    return { ok: true, value: trimmed, error: null };
  } catch {
    return {
      ok: false,
      value: null,
      error: "Проверьте адрес. Для публичного узла требуется HTTPS.",
    };
  }
}

export function missingServerMessage(isDevBuild: boolean): { title: string; text: string } {
  const title = "Встроенный сервер не найден";
  if (isDevBuild) {
    return {
      title,
      text:
        "Обычная сборка «Связи» кладёт svyaz-server рядом с приложением. " +
        "В сборке из исходников сначала выполните cargo build -p messeger-server в каталоге проекта.",
    };
  }
  return {
    title,
    text:
      "Компонент сервера отсутствует рядом с приложением — возможно, его заблокировал " +
      "антивирус или установка завершилась не полностью. Переустановите «Связь» или " +
      "выберите другой способ запуска.",
  };
}

const httpsRequired = {
  title: "Для доступа из интернета требуется HTTPS",
  text: "Настройте HTTPS или узел-мост. В одной сети Wi-Fi используйте локальный адрес.",
  tone: "warn",
} as const;

/**
 * Honest wording for how the node can be reached. `public_upnp` is the only
 * state that claims internet access; everything else says “same Wi-Fi” instead
 * of implying a public address that is not there.
 */
export function reachabilityInfo(
  reachability: Reachability,
  externalUrl: string | null,
): ReachabilityInfo {
  switch (reachability) {
    case "public_bridge":
      return { title: "Доступен через мост", text: "Можно подключиться из мобильной сети.", tone: "ok" };
    case "public_upnp":
      if (externalUrl && !parseNodeAddress(externalUrl)) return httpsRequired;
      return {
        title: "Доступен из интернета",
        text: externalUrl
          ? `Роутер пробросил порты сам: ${externalUrl}`
          : "Роутер пробросил порты сам, адрес указан ниже.",
        tone: "ok",
      };
    case "cgnat_or_no_upnp":
      return {
        title: "Только эта сеть",
        text:
          "Роутер не открыл порт или провайдер использует общий (CGNAT) адрес. " +
          "Телефон в той же Wi-Fi сети подключится по LAN-адресу, из мобильного " +
          "интернета — только через свой домен или VPS.",
        tone: "warn",
      };
    default:
      return {
        title: "Только эта сеть",
        text:
          "Узел доступен устройствам в этой же Wi-Fi сети по LAN-адресу. " +
          "Для доступа из интернета нужен домен и проброс портов — это делается " +
          "на роутере или на VPS.",
        tone: "muted",
      };
  }
}

/** «2 ч 14 мин», «45 сек». Zero/short values stay short for a live panel. */
export function formatUptime(seconds: number | null | undefined): string {
  if (!seconds || seconds < 1) return "меньше минуты";
  const total = Math.floor(seconds);
  const days = Math.floor(total / 86_400);
  const hours = Math.floor((total % 86_400) / 3_600);
  const minutes = Math.floor((total % 3_600) / 60);
  if (days > 0) return hours > 0 ? `${days} д ${hours} ч` : `${days} д`;
  if (hours > 0) return minutes > 0 ? `${hours} ч ${minutes} мин` : `${hours} ч`;
  return `${Math.max(1, minutes)} мин`;
}
