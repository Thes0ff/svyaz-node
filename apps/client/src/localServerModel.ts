// Pure model of the desktop sidecar panel (stage 1C).
//
// Everything here is DOM-free and import-free so `node --test` can cover the
// decisions that are easy to get wrong: which devices may run a node, what the
// three first-run cards say, and how the LAN/UPnP answer is worded. The Tauri
// command wrappers live in `localServer.ts`, which re-exports this module.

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

/** The one command the operator copies on the VPS. */
export function buildInstallCommand(domain: string): string | null {
  const origin = normalizeServerDomain(domain);
  if (!origin) return null;
  return `curl -fsSL ${origin}/install.sh | sudo bash`;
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
      (parsed.protocol !== "http:" && parsed.protocol !== "https:") ||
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
      error: "Укажите адрес в формате http://… или https://… без хвостового /",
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
