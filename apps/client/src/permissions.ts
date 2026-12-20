import {
  getPermissionsStatus,
  requestPermission,
  openPermissionSettings,
  type PermissionKind,
  type PermissionStatus,
  type PermissionsStatus,
} from "./androidNative.ts";

type Environment = "android" | "desktop" | "ios" | "ios-pwa" | "web";
type MediaKind = "microphone" | "camera";
type Device = { userAgent: string; maxTouchPoints?: number; standalone?: boolean };

export function isIos(nav: Device = navigator) {
  return (
    /iPhone|iPad|iPod/i.test(nav.userAgent) ||
    (/Macintosh/i.test(nav.userAgent) && (nav.maxTouchPoints ?? 0) > 1)
  );
}
export function isStandalone() {
  return (
    (window.navigator as Device).standalone === true ||
    !!window.matchMedia?.("(display-mode: standalone)").matches
  );
}
export function environment(nav: Device, native: boolean, standalone: boolean): Environment {
  if (native) return /Android/i.test(nav.userAgent) ? "android" : "desktop";
  if (isIos(nav)) return standalone || nav.standalone ? "ios-pwa" : "ios";
  return "web";
}
export function currentEnvironment() {
  return environment(window.navigator, "__TAURI_INTERNALS__" in window, isStandalone());
}

const descriptions = {
  microphone: ["Микрофон", "Для голосовых сообщений и аудиозвонков."],
  camera: ["Камера", "Для видеозвонков и сканирования QR-кода."],
  notifications: ["Уведомления", "Для сообщений и входящих звонков, когда приложение свёрнуто."],
  fullScreenIntent: [
    "Звонки поверх экрана",
    "Для показа входящего звонка, когда приложение свёрнуто или экран заблокирован.",
  ],
  batteryOptimization: [
    "Работа в фоне без ограничений батареи",
    "Помогает избежать приостановки приложения при энергосбережении. Если система выгрузит приложение, звонок может не прийти.",
  ],
};
const install =
  "В Safari выберите «Поделиться» → «На экран “Домой”» и откройте приложение с экрана «Домой».";
const special = (kind: PermissionKind) => kind === "fullScreenIntent" || kind === "batteryOptimization";
export function rows(env: Environment) {
  return (Object.keys(descriptions) as PermissionKind[])
    .filter((k) => env === "android" || !special(k))
    .map((kind) => {
      const [title, purpose] = descriptions[kind];
      let text = purpose;
      if (kind === "notifications" && env.startsWith("ios")) {
        if (env === "ios") text += " " + install;
        text += " При закрытой PWA системный экран входящего звонка на iOS не поддерживается.";
      }
      return { kind, title, text };
    });
}

const wizardVersion = 1;
const wizardKey = (version: number) => `svyaz-node-permissions-done-v${version}`;
export function wizardDue(store?: Pick<Storage, "getItem">, version = wizardVersion) {
  try {
    return !(store ?? window.localStorage).getItem(wizardKey(version));
  } catch {
    return true;
  }
}
export function finishWizard(result: "later" | "done", store?: Pick<Storage, "setItem">) {
  try {
    (store ?? window.localStorage).setItem(wizardKey(wizardVersion), result);
  } catch {
    /* private mode */
  }
}

export function watchForeground(refresh: () => void, win = window, doc = document) {
  const visible = () => {
    if (doc.visibilityState === "visible") refresh();
  };
  win.addEventListener("focus", refresh);
  doc.addEventListener("visibilitychange", visible);
  win.addEventListener("svyaz-node-android-resume", refresh);
  return () => {
    win.removeEventListener("focus", refresh);
    doc.removeEventListener("visibilitychange", visible);
    win.removeEventListener("svyaz-node-android-resume", refresh);
  };
}
export const accessChanged = "svyaz-node-permissions-changed";
const changed = () => window.dispatchEvent(new Event(accessChanged));
const cacheKey = (kind: MediaKind) => `svyaz-node-permission-${kind}`;
function remember(kind: MediaKind, state: "granted" | "denied") {
  try {
    window.localStorage.setItem(cacheKey(kind), state);
  } catch {
    /* private mode */
  }
}
async function mediaStatus(kind: MediaKind): Promise<PermissionStatus> {
  const nav = window.navigator;
  if (!nav.mediaDevices?.getUserMedia) return "unsupported";
  try {
    return (await nav.permissions.query({ name: kind as PermissionName })).state;
  } catch {
    try {
      const last = window.localStorage.getItem(cacheKey(kind));
      if (last === "denied" || last === "granted") return last;
    } catch {
      /* private mode */
    }
    return "prompt";
  }
}
export async function notificationAccess(ask = false): Promise<PermissionStatus> {
  const env = currentEnvironment();
  if (env === "android")
    return (await (ask ? requestPermission("notifications") : getPermissionsStatus())).notifications;
  if (env === "desktop") {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<PermissionStatus>(ask ? "request_notification_permission" : "notification_permission");
  }
  const api = window.Notification;
  if (!api || (env === "ios" && !window.PushManager)) return "unsupported";
  const state = ask && api.permission === "default" ? await api.requestPermission() : api.permission;
  return state === "default" ? "prompt" : state;
}
export async function readAccess(): Promise<PermissionsStatus> {
  if (currentEnvironment() === "android") return getPermissionsStatus();
  const [microphone, camera, notifications] = await Promise.all([
    mediaStatus("microphone"),
    mediaStatus("camera"),
    notificationAccess(),
  ]);
  return {
    microphone,
    camera,
    notifications,
    fullScreenIntent: "unsupported",
    batteryOptimization: "unsupported",
  };
}

export function incomingLimited(status: PermissionsStatus) {
  return [status.notifications, status.fullScreenIntent, status.batteryOptimization].some(
    (s) => s !== "granted" && s !== "unsupported",
  );
}
function errorName(error: unknown) {
  const value = error as { name?: string; message?: string } | null;
  return `${value?.name ?? ""} ${value?.message ?? error}`;
}
const busyDevice = (error: unknown) => /NotReadableError|TrackStartError/i.test(errorName(error));
const refused = (error: unknown) =>
  /NotAllowedError|PermissionDeniedError|denied|permission refused|доступ запрещён/i.test(
    errorName(error),
  );
export function guidance(
  kind: PermissionKind,
  status: PermissionStatus,
  env: Environment,
  error?: unknown,
) {
  const busy = busyDevice(error);
  const settings = special(kind) || status === "permanently_denied" || busy || status === "granted";
  let action: "request" | "settings" | "instructions" = "request";
  if (status === "unsupported") action = "instructions";
  else if (env === "android") action = settings ? "settings" : "request";
  else if (settings || status === "denied" || (refused(error) && env.startsWith("ios"))) action = "instructions";
  const [title, purpose] = descriptions[kind];
  let text = busy
    ? `${title}: устройство занято другим приложением или заблокировано системой. Закройте другие приложения и повторите попытку.`
    : `Нужен доступ: «${title}». ${purpose}`;
  if (action === "instructions") {
    if (env === "ios" && kind === "notifications") text += " " + install;
    else if (env.startsWith("ios"))
      text +=
        kind === "notifications"
          ? " Откройте «Настройки» → «Уведомления» → «Связь»."
          : " Проверьте разрешения сайта в Safari и доступ приложения в настройках iOS.";
    else if (env === "desktop")
      text += " Проверьте доступ для «Связи» в системных настройках конфиденциальности и уведомлений.";
    else
      text +=
        " Проверьте разрешения сайта рядом с адресной строкой и настройки системы. Для доступа нужен HTTPS.";
  }
  if (env.startsWith("ios") && kind === "notifications") {
    text += " При закрытой PWA системный экран входящего звонка на iOS не поддерживается.";
  }
  return { action, text, busy };
}

export const hintEvent = "svyaz-node-permission-hint";
export type AccessHint = { kinds: PermissionKind[]; error?: unknown };
function hint(kinds: PermissionKind[], error?: unknown) {
  window.dispatchEvent(new CustomEvent<AccessHint>(hintEvent, { detail: { kinds, error } }));
}
export function hintIncoming() {
  if (currentEnvironment() !== "android") return;
  void getPermissionsStatus()
    .then((s) => {
      const missing = (["notifications", "fullScreenIntent"] as const).filter((k) => s[k] !== "granted");
      if (missing.length) hint(missing);
    })
    .catch(() => undefined);
}
export function isAccessError(error: unknown) {
  return busyDevice(error) || refused(error);
}
export function reportPermissionError(kind: MediaKind | "notifications", error: unknown) {
  if (!isAccessError(error)) return false;
  if (kind !== "notifications" && refused(error)) remember(kind, "denied");
  hint([kind], error);
  changed();
  return true;
}

// Android's WebChromeClient requests exactly the audio/video resources used by the stream.
// Keep getUserMedia in the caller's gesture on WebKit.
export async function captureMedia(constraints: MediaStreamConstraints): Promise<MediaStream> {
  const kinds = (["microphone", "camera"] as const).filter((k) =>
    k === "camera" ? constraints.video : constraints.audio,
  );
  try {
    const stream = await window.navigator.mediaDevices.getUserMedia(constraints);
    for (const k of kinds) remember(k, "granted");
    changed();
    return stream;
  } catch (error) {
    if (kinds.length === 1) reportPermissionError(kinds[0], error);
    else if (refused(error) || busyDevice(error)) hint(kinds, error);
    throw error;
  }
}

export async function requestAccess(kind: PermissionKind): Promise<PermissionStatus> {
  const android = currentEnvironment() === "android";
  try {
    if (android) return (await requestPermission(kind))[kind];
    if (kind === "notifications") return await notificationAccess(true);
    if (kind !== "camera" && kind !== "microphone") return "unsupported";
    // Permission rows display their own inline recovery steps. Don't stack a
    // second dialog or trigger a status refresh while the device is still on.
    const stream = await window.navigator.mediaDevices.getUserMedia({
      video: kind === "camera",
      audio: kind === "microphone",
    });
    stream.getTracks().forEach((track) => track.stop());
    remember(kind, "granted");
    return "granted";
  } catch (error) {
    if (!android && (kind === "microphone" || kind === "camera") && refused(error))
      remember(kind, "denied");
    throw error;
  } finally {
    changed();
  }
}
export async function openSettings(kind: PermissionKind) {
  await openPermissionSettings(kind);
  changed();
}
