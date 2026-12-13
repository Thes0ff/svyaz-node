// Web Push (VAPID) for the PWA.
//
// The subscription is opaque key material; the relay only ever sends a blind
// `{kind, chat_id}` payload. Everything the user reads is composed locally by
// the service worker.

import { diag } from "../diagnostics";
import { engine } from "./commands";

const SUBSCRIPTION_KEY = "svyaz-node-push-subscription";

export type PushStatus = "unsupported" | "denied" | "prompt" | "subscribed" | "disabled";

export interface PushState {
  status: PushStatus;
  /** True on iPhone/iPad: Web Push works only from the installed PWA. */
  iosNeedsInstall: boolean;
  /** True when the page is running as an installed app. */
  standalone: boolean;
}

export function isIos(): boolean {
  const ua = navigator.userAgent;
  return /iPhone|iPad|iPod/i.test(ua) || (/Macintosh/i.test(ua) && navigator.maxTouchPoints > 1);
}

export function isStandalone(): boolean {
  const iosStandalone = (navigator as unknown as { standalone?: boolean }).standalone === true;
  return iosStandalone || window.matchMedia("(display-mode: standalone)").matches;
}

function urlBase64ToBytes(value: string): Uint8Array {
  const padding = "=".repeat((4 - (value.length % 4)) % 4);
  const base64 = (value + padding).replace(/-/g, "+").replace(/_/g, "/");
  const raw = window.atob(base64);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i += 1) bytes[i] = raw.charCodeAt(i);
  return bytes;
}

function bytesToBase64Url(bytes: ArrayBuffer | null): string {
  if (!bytes) return "";
  const view = new Uint8Array(bytes);
  let binary = "";
  for (const byte of view) binary += String.fromCharCode(byte);
  return window.btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function pushSupported(): boolean {
  return (
    typeof navigator !== "undefined" &&
    "serviceWorker" in navigator &&
    typeof window !== "undefined" &&
    "PushManager" in window &&
    typeof Notification !== "undefined"
  );
}

async function registration(): Promise<ServiceWorkerRegistration> {
  const existing = await navigator.serviceWorker.getRegistration();
  if (existing) return existing;
  return navigator.serviceWorker.ready;
}

async function currentSubscription(): Promise<PushSubscription | null> {
  if (!pushSupported()) return null;
  try {
    const reg = await registration();
    return await reg.pushManager.getSubscription();
  } catch {
    return null;
  }
}

export async function webPushState(): Promise<PushState> {
  const standalone = isStandalone();
  const ios = isIos();
  const base: PushState = {
    status: "prompt",
    iosNeedsInstall: ios && !standalone,
    standalone,
  };
  if (!pushSupported()) return { ...base, status: "unsupported" };
  if (Notification.permission === "denied") return { ...base, status: "denied" };
  if (ios && !standalone) return { ...base, status: "prompt" };
  const sub = await currentSubscription();
  if (sub) return { ...base, status: "subscribed" };
  return { ...base, status: Notification.permission === "granted" ? "prompt" : "prompt" };
}

/** Ask the browser for permission and register this device with the relay. */
export async function enableWebPush(): Promise<PushState> {
  try {
    return await enableWebPushInner();
  } catch (error) {
    diag.warn("push", "enable web push failed", { error: String(error) });
    throw error;
  }
}

async function enableWebPushInner(): Promise<PushState> {
  if (!pushSupported()) throw new Error("Браузер не поддерживает push-уведомления");
  if (isIos() && !isStandalone()) {
    throw new Error(
      "На iPhone уведомления работают только в установленном приложении: «Поделиться» → «На экран «Домой»»",
    );
  }
  const permission = await Notification.requestPermission();
  diag.info("push", "notification permission result", { permission });
  if (permission !== "granted") {
    return webPushState();
  }
  const vapid = await engine.vapidPublicKey();
  if (!vapid.enabled || !vapid.public_key) {
    throw new Error("Сервер не поддерживает Web Push");
  }
  const reg = await registration();
  const existing = await reg.pushManager.getSubscription();
  const subscription =
    existing ??
    (await reg.pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: urlBase64ToBytes(vapid.public_key) as BufferSource,
    }));
  const json = subscription.toJSON() as {
    endpoint?: string;
    keys?: { p256dh?: string; auth?: string };
  };
  const endpoint = json.endpoint ?? subscription.endpoint;
  const p256dh = json.keys?.p256dh ?? bytesToBase64Url(subscription.getKey("p256dh"));
  const auth = json.keys?.auth ?? bytesToBase64Url(subscription.getKey("auth"));
  if (!endpoint || !p256dh || !auth) throw new Error("Не удалось создать push-подписку");
  const saved = await engine.subscribeWebPush({ endpoint, p256dh, auth });
  window.localStorage.setItem(SUBSCRIPTION_KEY, saved.id);
  diag.info("push", "web push subscribed", { standalone: isStandalone() });
  return await webPushState();
}

/**
 * Re-register the existing browser subscription with the relay after every
 * login/restore. Subscriptions are bound to the session device and deleted on
 * logout, so without this the PWA silently stops receiving pushes. Never
 * prompts: it only acts when permission was already granted.
 */
export async function resyncWebPush(): Promise<void> {
  try {
    if (!pushSupported()) {
      diag.info("push", "web push unsupported in this browser");
      return;
    }
    if (isIos() && !isStandalone()) {
      diag.info("push", "ios web push needs the installed app (not standalone)");
      return;
    }
    if (Notification.permission !== "granted") {
      diag.info("push", "web push permission not granted", { permission: Notification.permission });
      return;
    }
    const vapid = await engine.vapidPublicKey();
    if (!vapid.enabled || !vapid.public_key) {
      diag.warn("push", "server has web push disabled (no VAPID key)");
      return;
    }
    const reg = await registration();
    let sub = await reg.pushManager.getSubscription();
    if (sub) {
      // A subscription made for another VAPID key can never be delivered to.
      const current = sub.options?.applicationServerKey;
      const expected = urlBase64ToBytes(vapid.public_key);
      if (current && bytesToBase64Url(current) !== bytesToBase64Url(expected.buffer as ArrayBuffer)) {
        diag.warn("push", "vapid key changed, resubscribing");
        await sub.unsubscribe().catch(() => undefined);
        sub = null;
      }
    }
    if (!sub) {
      sub = await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: urlBase64ToBytes(vapid.public_key) as BufferSource,
      });
    }
    const json = sub.toJSON() as { endpoint?: string; keys?: { p256dh?: string; auth?: string } };
    const endpoint = json.endpoint ?? sub.endpoint;
    const p256dh = json.keys?.p256dh ?? bytesToBase64Url(sub.getKey("p256dh"));
    const auth = json.keys?.auth ?? bytesToBase64Url(sub.getKey("auth"));
    if (!endpoint || !p256dh || !auth) {
      diag.warn("push", "subscription has no keys");
      return;
    }
    const saved = await engine.subscribeWebPush({ endpoint, p256dh, auth });
    window.localStorage.setItem(SUBSCRIPTION_KEY, saved.id);
    diag.info("push", "web push resynced");
  } catch (error) {
    diag.warn("push", "web push resync failed", { error: String(error) });
  }
}

export interface PushDiagnostics {
  supported: boolean;
  standalone: boolean;
  permission: string;
  subscribed: boolean;
  serverEnabled: boolean | null;
}

export async function webPushDiagnostics(): Promise<PushDiagnostics> {
  const supported = pushSupported();
  let serverEnabled: boolean | null = null;
  try {
    serverEnabled = (await engine.vapidPublicKey()).enabled;
  } catch {
    serverEnabled = null;
  }
  return {
    supported,
    standalone: isStandalone(),
    permission: supported ? Notification.permission : "unsupported",
    subscribed: supported ? (await currentSubscription()) !== null : false,
    serverEnabled,
  };
}

/** Local notification through the service worker: proves the display path. */
export async function showWebTestNotification(): Promise<void> {
  if (!pushSupported()) throw new Error("Браузер не поддерживает уведомления");
  if (Notification.permission !== "granted") {
    throw new Error("Сначала разрешите уведомления");
  }
  const reg = await registration();
  await reg.showNotification("Связь", {
    body: "Тестовое уведомление: всё работает",
    icon: "/icons/icon-192.png?v=0.6.2",
    badge: "/icons/icon-192.png?v=0.6.2",
    tag: "svyaz-node-test",
  });
  diag.info("push", "test notification shown");
}

/** Drop the local and server-side subscriptions. */
export async function disableWebPush(): Promise<PushState> {
  const sub = await currentSubscription();
  if (sub) {
    await sub.unsubscribe().catch(() => undefined);
  }
  await engine.unsubscribeWebPush().catch(() => undefined);
  window.localStorage.removeItem(SUBSCRIPTION_KEY);
  return webPushState();
}
