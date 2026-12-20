import { invoke } from "./bridge";
import { isAndroidShell } from "./androidNative";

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

export function isNativeAndroid(): boolean {
  return isAndroidShell();
}

export function showMessageNotification(_chatId: string, title: string, body: string): void {
  void invoke("notify", { title, body }).catch(() => undefined);
}

export function cancelCallNotification(callId: string): void {
  if (isNativeAndroid()) return;
  void invoke("dismiss_desktop_toast_call", { callId }).catch(() => undefined);
}

/** Desktop corner cards are managed by the Rust side. */
export function showDesktopToast(payload: DesktopToastPayload): void {
  if (isNativeAndroid()) return;
  void invoke("show_desktop_toast", { payload }).catch(() => undefined);
}

export function dismissDesktopToastsForChat(chatId: string): void {
  if (isNativeAndroid()) return;
  void invoke("dismiss_desktop_toast_chat", { chatId }).catch(() => undefined);
}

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
