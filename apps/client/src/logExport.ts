// Text export of the diagnostic log, shared by «Диагностика и логи» and the
// feedback form. The engine version comes from the native/web command.
import { diag, diagHeader } from "./diagnostics.ts";

let cachedVersion: string | null = null;

export async function appVersion(): Promise<string> {
  if (cachedVersion) return cachedVersion;
  try {
    const { invoke } = await import("./bridge");
    cachedVersion = await invoke<string>("app_version");
  } catch {
    cachedVersion = "unknown";
  }
  return cachedVersion;
}

export async function exportDiagLog(): Promise<string> {
  diag.flush();
  return diag.format(diagHeader(await appVersion()));
}

export async function exportDiagLogBounded(maxBytes = 65_536): Promise<string> {
  const { user_agent: _omit, ...header } = diagHeader(await appVersion());
  return diag.format(header, Math.min(maxBytes, 65_536));
}

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Older WebViews: fall back to a hidden textarea.
    try {
      const area = document.createElement("textarea");
      area.value = text;
      area.setAttribute("readonly", "");
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      const ok = document.execCommand("copy");
      area.remove();
      return ok;
    } catch {
      return false;
    }
  }
}

export function downloadText(filename: string, text: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  link.remove();
  // Give the browser a moment to start the download before releasing it.
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}
