// Native notification bridge.
//
// Desktop uses the Tauri notification plugin (commands exposed from Rust), while
// Android uses Tauri plugins. Keep MessegerNotify support for legacy shells.
// Everything here degrades to a no-op so the same React code
// runs on every platform.

import { invoke } from "./bridge";
import { getPermissionsStatus, isAndroidShell, openPermissionSettings, requestPermission, type PermissionsStatus } from "./androidNative";
import { type AndroidPermissionsStatus, EMPTY_PERMISSIONS, parsePermissionsStatus } from "./androidPermissions";
import { diag } from "./diagnostics";

export type NotifyPermission = "granted" | "denied" | "prompt";

export interface DesktopToastPayload {
  id: string;
  chatId: string;
  title: string;
  body: string;
  avatarDataUrl?: string | null;
  kind: "message" | "invite" | "call";
  callId?: string | null;
  isVideo?: boolean | null;
}

export interface NotificationStatus {
  permission: NotifyPermission;
  batteryUnrestricted: boolean;
  serviceRunning: boolean;
  foreground: boolean;
  /** Android 14+: full-screen call UI over the lock screen is allowed. */
  fullScreenIntent: boolean;
  /** The build contains Firebase (google-services.json). */
  fcmAvailable: boolean;
}

interface MessegerNotifyBridge {
  getFcmToken(): string;
  isFcmAvailable(): boolean;
  canUseFullScreenIntent(): boolean;
  openFullScreenIntentSettings(): void;
  showTestNotification(): void;
  getNotificationStatus(): string;
  requestNotificationPermission(): void;
  openSystemNotificationSettings(): void;
  requestBatteryUnrestricted(): void;
  setBackgroundServiceEnabled(enabled: boolean): void;
  getAndroidPermissionsStatus(): string;
  requestAndroidRuntimePermissions(): void;
  requestIgnoreBatteryOptimizations(): void;
  openAppSettings(): void;
  showMessageNotification(chatId: string, title: string, body: string): void;
  showCallNotification(
    callId: string,
    chatId: string,
    callerName: string,
    isVideo: boolean,
  ): void;
  cancelCallNotification(callId: string): void;
}

declare global {
  interface Window {
    MessegerNotify?: MessegerNotifyBridge;
    __messegerNotificationPermission?: (status: string) => void;
    __messegerFcmToken?: (token: string) => void;
    __messegerAndroidPermissions?: (status: unknown) => void;
  }
}

function bridge(): MessegerNotifyBridge | null {
  if (typeof window === "undefined") return null;
  return window.MessegerNotify ?? null;
}

/** True on Android, where notifications and the background service are native. */
export function isNativeAndroid(): boolean {
  return isAndroidShell() || bridge() !== null;
}

export async function getNotificationStatus(): Promise<NotificationStatus> {
  if (isAndroidShell()) {
    const status = await getPermissionsStatus();
    return {
      permission: status.notifications === "granted" || status.notifications === "prompt" ? status.notifications : "denied",
      batteryUnrestricted: status.batteryOptimization === "granted",
      fullScreenIntent: status.fullScreenIntent === "granted",
      serviceRunning: false, foreground: document.visibilityState === "visible", fcmAvailable: false,
    };
  }
  const native = bridge();
  if (native) {
    try {
      const parsed = JSON.parse(native.getNotificationStatus()) as Partial<NotificationStatus>;
      return {
        permission: (parsed.permission as NotifyPermission) ?? "prompt",
        batteryUnrestricted: parsed.batteryUnrestricted ?? false,
        serviceRunning: parsed.serviceRunning ?? false,
        foreground: parsed.foreground ?? true,
        fullScreenIntent: parsed.fullScreenIntent ?? true,
        fcmAvailable: parsed.fcmAvailable ?? false,
      };
    } catch {
      /* fall through to a conservative default */
    }
  }
  const permission = await invoke<string>("notification_permission").catch(() => "prompt");
  return {
    permission: permission as NotifyPermission,
    batteryUnrestricted: true,
    serviceRunning: false,
    foreground: true,
    fullScreenIntent: true,
    fcmAvailable: false,
  };
}

export function canUseFullScreenIntent(): boolean {
  const native = bridge();
  if (!native) return true;
  try {
    return native.canUseFullScreenIntent();
  } catch {
    return true;
  }
}

export function openFullScreenIntentSettings(): void {
  if (isAndroidShell()) void openPermissionSettings("fullScreenIntent").catch(() => undefined);
  bridge()?.openFullScreenIntentSettings();
}

/** Local notification that proves the system channel works (Android only). */
export function showNativeTestNotification(): boolean {
  const native = bridge();
  if (!native) return false;
  native.showTestNotification();
  return true;
}

let fcmRegisteredToken = "";

async function registerFcmToken(token: string): Promise<void> {
  if (!token || token === fcmRegisteredToken) return;
  try {
    await invoke("register_push_token", { platform: "android", token, sandbox: false });
    fcmRegisteredToken = token;
    diag.info("push", "fcm token registered");
  } catch (error) {
    diag.warn("push", "fcm token registration failed", { error: String(error) });
  }
}

/**
 * Android: hand this installation's Firebase token to the relay so calls and
 * messages can reach it with the app closed. Safe to call after every login;
 * a no-op elsewhere and in builds without Firebase.
 */
export async function syncFcmToken(): Promise<void> {
  const native = bridge();
  if (!native) return;
  let available = false;
  try {
    available = native.isFcmAvailable();
  } catch {
    available = false;
  }
  if (!available) {
    diag.info("push", "fcm unavailable in this build");
    return;
  }
  window.__messegerFcmToken = (token) => void registerFcmToken(token);
  let cached = "";
  try {
    cached = native.getFcmToken();
  } catch {
    cached = "";
  }
  if (cached) await registerFcmToken(cached);
}

/** Android logout: drop the server-side token and forget the registration. */
export async function clearFcmToken(): Promise<void> {
  if (!bridge()) return;
  fcmRegisteredToken = "";
  await invoke("unregister_push_token").catch(() => undefined);
}

/** Ask the OS for notification permission and resolve with the outcome. */
export async function requestNotificationPermission(): Promise<NotifyPermission> {
  if (isAndroidShell()) {
    const result = await requestPermission("notifications").catch(() => null);
    return result?.notifications === "granted" ? "granted" : result?.notifications === "prompt" ? "prompt" : "denied";
  }
  const native = bridge();
  if (!native) {
    const status = await invoke<string>("request_notification_permission").catch(() => "prompt");
    return status as NotifyPermission;
  }
  return new Promise<NotifyPermission>((resolve) => {
    let settled = false;
    const finish = (status: string) => {
      if (settled) return;
      settled = true;
      delete window.__messegerNotificationPermission;
      resolve(status as NotifyPermission);
    };
    window.__messegerNotificationPermission = finish;
    try {
      native.requestNotificationPermission();
    } catch {
      finish("prompt");
    }
    // The system dialog can be dismissed without a callback on some OEM builds.
    window.setTimeout(() => finish("prompt"), 20_000);
  });
}

export function openSystemNotificationSettings(): void {
  if (isAndroidShell()) void openPermissionSettings("notifications").catch(() => undefined);
  bridge()?.openSystemNotificationSettings();
}

export function requestBatteryUnrestricted(): void {
  if (isAndroidShell()) void requestPermission("batteryOptimization").catch(() => undefined);
  bridge()?.requestBatteryUnrestricted();
}

function legacyStatus(status: PermissionsStatus): AndroidPermissionsStatus {
  return {
    camera: status.camera === "granted",
    microphone: status.microphone === "granted",
    notifications: status.notifications === "granted",
    full_screen_intent: status.fullScreenIntent === "granted",
    battery_unrestricted: status.batteryOptimization === "granted",
  };
}

export async function readAndroidMediaPermissions(): Promise<AndroidPermissionsStatus | null> {
  if (!isAndroidShell()) return getAndroidPermissionsStatus();
  return getPermissionsStatus().then(legacyStatus).catch(() => ({ ...EMPTY_PERMISSIONS }));
}

/** Synchronous legacy wizard only. */
export function getAndroidPermissionsStatus(): AndroidPermissionsStatus | null {
  const native = bridge();
  if (!native?.getAndroidPermissionsStatus) return null;
  try {
    return parsePermissionsStatus(native.getAndroidPermissionsStatus());
  } catch {
    return { ...EMPTY_PERMISSIONS };
  }
}

/**
 * One system flow for notifications + microphone + camera. Always resolves:
 * Kotlin answers through `__messegerAndroidPermissions` even when the user
 * taps «Запретить», and a timeout covers OEM builds that swallow the dialog.
 */
export function requestAndroidRuntimePermissions(): Promise<AndroidPermissionsStatus> {
  if (isAndroidShell()) {
    return requestPermission("microphone").then(() => requestPermission("camera"))
      .then(legacyStatus).catch(() => ({ ...EMPTY_PERMISSIONS }));
  }
  const native = bridge();
  if (!native?.requestAndroidRuntimePermissions) {
    return Promise.resolve(getAndroidPermissionsStatus() ?? { ...EMPTY_PERMISSIONS });
  }
  return new Promise((resolve) => {
    let settled = false;
    let timer = 0;
    const finish = (value: unknown) => {
      if (settled) return;
      settled = true;
      delete window.__messegerAndroidPermissions;
      window.clearTimeout(timer);
      resolve(
        value === undefined
          ? (getAndroidPermissionsStatus() ?? { ...EMPTY_PERMISSIONS })
          : parsePermissionsStatus(value),
      );
    };
    timer = window.setTimeout(() => finish(undefined), 60_000);
    window.__messegerAndroidPermissions = finish;
    try {
      native.requestAndroidRuntimePermissions();
    } catch {
      finish(undefined);
    }
  });
}

export function requestIgnoreBatteryOptimizations(): void {
  if (isAndroidShell()) return requestBatteryUnrestricted();
  const native = bridge();
  if (native?.requestIgnoreBatteryOptimizations) native.requestIgnoreBatteryOptimizations();
  else native?.requestBatteryUnrestricted();
}

export function openAppSettings(): void {
  if (isAndroidShell()) void openPermissionSettings("camera").catch(() => undefined);
  bridge()?.openAppSettings?.();
}
export function setBackgroundServiceEnabled(enabled: boolean): void {
  bridge()?.setBackgroundServiceEnabled(enabled);
}

export function showMessageNotification(chatId: string, title: string, body: string): void {
  const native = bridge();
  if (native) {
    native.showMessageNotification(chatId, title, body);
    return;
  }
  void invoke("notify", { title, body }).catch(() => undefined);
}

export function showCallNotification(
  callId: string,
  chatId: string,
  callerName: string,
  isVideo: boolean,
): void {
  bridge()?.showCallNotification(callId, chatId, callerName, isVideo);
}

export function cancelCallNotification(callId: string): void {
  const native = bridge();
  if (native) {
    native.cancelCallNotification(callId);
    return;
  }
  void invoke("dismiss_desktop_toast_call", { callId }).catch(() => undefined);
}

/**
 * Windows/desktop corner card. Android has its own native notification shade,
 * so this is a no-op there. The Rust side owns the toast window, the queue and
 * the non-activating Win32 show call.
 */
export function showDesktopToast(payload: DesktopToastPayload): void {
  if (isNativeAndroid()) return;
  void invoke("show_desktop_toast", { payload }).catch(() => undefined);
}

/** Remove every desktop card that belongs to a chat (opened/focused chat). */
export function dismissDesktopToastsForChat(chatId: string): void {
  if (isNativeAndroid()) return;
  void invoke("dismiss_desktop_toast_chat", { chatId }).catch(() => undefined);
}

/**
 * True when the main window is really visible and focused. `document` cannot be
 * trusted on Windows: a window hidden to the tray keeps reporting
 * `visibilityState === "visible"` and `hasFocus() === true` inside WebView2.
 */
export async function isDesktopWindowActive(): Promise<boolean> {
  if (isNativeAndroid()) {
    if (typeof document === "undefined") return false;
    return document.visibilityState === "visible" && document.hasFocus();
  }
  try {
    const state = await invoke<{ visible: boolean; focused: boolean }>("main_window_state");
    return state.visible && state.focused;
  } catch {
    if (typeof document === "undefined") return false;
    return document.visibilityState === "visible" && document.hasFocus();
  }
}
