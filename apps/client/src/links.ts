// Opening external links must never navigate the Tauri WebView (that would
// replace the whole app with the page). Android dispatches ACTION_VIEW in Rust.
import { invoke } from "./bridge";

export async function openExternal(raw: string, onError?: (message: string) => void): Promise<void> {
  const url = raw.trim();
  try {
    if (!/^https?:\/\//i.test(url)) throw new Error("Некорректная ссылка");
    await invoke("open_external", { url });
  } catch {
    const message = "Не удалось открыть ссылку. Проверьте, установлен ли браузер.";
    if (onError) onError(message);
    else console.warn(message);
  }
}
