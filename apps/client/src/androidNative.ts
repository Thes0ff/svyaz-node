export type PermissionKind = "camera" | "microphone" | "notifications" | "fullScreenIntent" | "batteryOptimization";
export type PermissionStatus = "granted" | "denied" | "permanently_denied" | "prompt" | "unsupported";
export type PermissionsStatus = Record<PermissionKind, PermissionStatus>;

export function isAndroidShell(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window &&
    /Android/i.test(window.navigator.userAgent);
}

async function permissions(command: string, kind?: PermissionKind): Promise<PermissionsStatus> {
  if (!isAndroidShell()) return {
    camera: "unsupported", microphone: "unsupported", notifications: "unsupported",
    fullScreenIntent: "unsupported", batteryOptimization: "unsupported",
  };
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<PermissionsStatus>(command, kind ? { kind } : {});
}

export const getPermissionsStatus = () => permissions("get_permissions_status");
// Settings screens return immediately. Refresh the snapshot on resume.
export const requestPermission = (kind: PermissionKind) => permissions("request_permission", kind);
export const openPermissionSettings = (kind: PermissionKind) => permissions("open_permission_settings", kind);
