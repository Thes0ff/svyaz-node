// The download page is served by the same node as the messenger, so the UI
// must never hard-code a host here. The browser/PWA keeps the relative
// `/download` link; the native shells resolve the configured server address
// and hand the absolute URL to the system browser.
import { invoke, isTauri } from "./bridge";
import { openExternal } from "./links";
import type { ProfileInfo } from "./types";

/** Absolute download page of the configured node (native) or `/download`. */
export async function downloadPageUrl(): Promise<string> {
  if (!isTauri()) return "/download";
  try {
    const info = await invoke<ProfileInfo>("engine_info");
    return `${info.server_url.replace(/\/+$/, "")}/download`;
  } catch {
    return "/download";
  }
}

/** Open the node's download page in the external browser. */
export async function openDownloadPage(): Promise<void> {
  openExternal(await downloadPageUrl());
}
