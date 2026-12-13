// Opening external links must never navigate the Tauri WebView (that would
// replace the whole app with the page). Desktop uses the native opener command;
// Android exposes a tiny JavaScript bridge from MainActivity.
import { invoke } from "./bridge";

export function openExternal(raw: string): void {
  const url = raw.trim();
  if (!/^https?:\/\//i.test(url)) return;

  const bridge = (
    window as unknown as { MessegerLinks?: { open?: (value: string) => void } }
  ).MessegerLinks;
  if (bridge?.open) {
    try {
      bridge.open(url);
      return;
    } catch {
      /* fall through to the desktop command */
    }
  }
  void invoke("open_external", { url }).catch(() => undefined);
}
