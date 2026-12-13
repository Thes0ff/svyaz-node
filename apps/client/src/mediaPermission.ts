// One pre-flight step before the composer or the studio asks for a stream.
//
// On Android the WebView (wry) answers `getUserMedia` by itself, but only when
// the *application* already holds RECORD_AUDIO / CAMERA. Without this the very
// first hold fails with `NotAllowedError` and the user has to dig through the
// system settings. The native dialog is idempotent, so asking again when the
// status says “missing” is safe; a short race keeps a hold that started while
// the dialog was open from hanging forever.
//
// On the web and on desktop `getAndroidPermissionsStatus()` returns `null` and
// this resolves immediately, so the same call site works everywhere.

import { getAndroidPermissionsStatus, requestAndroidRuntimePermissions } from "./native";

let pending: Promise<void> | null = null;

export function ensureAndroidMediaPermission(): Promise<void> {
  const status = getAndroidPermissionsStatus();
  if (!status || (status.microphone && status.camera)) return Promise.resolve();
  if (!pending) {
    pending = requestAndroidRuntimePermissions()
      .catch(() => undefined)
      .then(() => {
        pending = null;
      });
  }
  const shared = pending;
  return Promise.race([shared, new Promise<void>((resolve) => window.setTimeout(resolve, 1_800))]);
}
