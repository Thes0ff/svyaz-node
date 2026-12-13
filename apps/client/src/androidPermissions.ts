// Pure rules of the Android first-run permissions wizard. Kept free of Tauri /
// DOM imports so Node's test runner can exercise them directly.

export const ANDROID_PERMS_DONE_KEY = "svyaz-node-android-perms-done-v1";

export interface AndroidPermissionsStatus {
  notifications: boolean;
  microphone: boolean;
  camera: boolean;
  full_screen_intent: boolean;
  battery_unrestricted: boolean;
}

export const EMPTY_PERMISSIONS: AndroidPermissionsStatus = {
  notifications: false,
  microphone: false,
  camera: false,
  full_screen_intent: false,
  battery_unrestricted: false,
};

/** Defensive parse of the Kotlin JSON: a missing key counts as "not granted". */
export function parsePermissionsStatus(raw: unknown): AndroidPermissionsStatus {
  let value: unknown = raw;
  if (typeof raw === "string") {
    try {
      value = JSON.parse(raw);
    } catch {
      value = null;
    }
  }
  const src = (value && typeof value === "object" ? value : {}) as Record<string, unknown>;
  return {
    notifications: src.notifications === true,
    microphone: src.microphone === true,
    camera: src.camera === true,
    full_screen_intent: src.full_screen_intent === true,
    battery_unrestricted: src.battery_unrestricted === true,
  };
}

export function allPermissionsGranted(status: AndroidPermissionsStatus): boolean {
  return (
    status.notifications &&
    status.microphone &&
    status.camera &&
    status.full_screen_intent &&
    status.battery_unrestricted
  );
}

export function runtimePermissionsGranted(status: AndroidPermissionsStatus): boolean {
  return status.notifications && status.microphone && status.camera;
}

export interface WizardInput {
  /** The Kotlin `MessegerNotify` bridge exists: Android only, never web/desktop. */
  isAndroid: boolean;
  /** `svyaz-node-android-perms-done-v1` is set (finished or «Настроить позже»). */
  doneFlag: boolean;
  /** `null` while the first status read is still pending. */
  status: AndroidPermissionsStatus | null;
}

export function shouldShowPermissionsWizard(input: WizardInput): boolean {
  if (!input.isAndroid || input.doneFlag || !input.status) return false;
  return !allPermissionsGranted(input.status);
}

export function readPermsDone(storage: Pick<Storage, "getItem"> | null | undefined): boolean {
  try {
    return storage?.getItem(ANDROID_PERMS_DONE_KEY) === "1";
  } catch {
    return false;
  }
}

export function writePermsDone(storage: Pick<Storage, "setItem"> | null | undefined): void {
  try {
    storage?.setItem(ANDROID_PERMS_DONE_KEY, "1");
  } catch {
    /* private mode / quota: the wizard may reappear once, that is acceptable */
  }
}
