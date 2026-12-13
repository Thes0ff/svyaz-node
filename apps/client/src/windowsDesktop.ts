/**
 * Desktop-Windows-only settings (tray behaviour, login autostart, corner cards).
 *
 * `current_platform` answers `"windows"` only for the native Tauri build on
 * Windows: the web/PWA engine reports `"web"`, Android reports `"android"`.
 * Keeping the rule in one testable place stops the autostart switch from
 * leaking into the browser and Android settings screens, where the registry
 * does not exist.
 */
export function isWindowsDesktop(platform: string): boolean {
  return platform === "windows";
}
