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
  bridge_upstream_url: string | null;
}

/** `lan_only` | `public_upnp` | `cgnat_or_no_upnp`; kept open for new values. */
export type Reachability = "lan_only" | "public_upnp" | "cgnat_or_no_upnp" | string;

/** Answer of `local_server_status`; mirrors `local_server::LocalServerStatus`. */
export interface LocalServerStatus {
  available: boolean;
  is_dev_build: boolean;
  binary_path: string | null;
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
  external_url: string | null;
  reachability: Reachability;
  upnp_error: string | null;
  external_ip: string | null;
  bridge_status: string;
  bridge_public_url: string | null;
  bridge_error: string | null;
  data_dir: string;
  data_bytes: number;
  log_path: string;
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
