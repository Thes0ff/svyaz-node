// Rules behind the `+` button in the composer.
//
// iOS Safari (and every iOS browser, since they all use WebKit) shows its own
// sheet — “Медиатека / Снять фото или видео / Выбрать файлы” — the moment a
// file input is clicked. Our popover on top of that would be a second menu, so
// on iOS the `+` clicks a single unrestricted input directly and lets the OS
// decide. On Android and the desktop the custom menu stays, and Android gets an
// extra “Камера” entry backed by the in-app camera (the WebView ignores
// `capture` on a file input, so the OS camera intent is not reachable there).
//
// File classification lives here too: iOS happily hands over HEIC photos and
// QuickTime videos whose `File.type` is sometimes empty, and Android may report
// an `.m4a` voice note as `video/mp4`. Everything is DOM-free so Node’s test
// runner can check the table without a browser.

import type { MediaKind } from "./types";

export type AttachSurface = "ios" | "android" | "desktop";

export interface AttachEnv {
  userAgent: string;
  platform?: string;
  maxTouchPoints?: number;
  /** True inside the Tauri shell (desktop, Android and iOS native app). */
  isTauri?: boolean;
}

/** Photo extensions iOS/Android may deliver with an empty `File.type`. */
const PHOTO_EXTENSIONS = new Set([
  "heic",
  "heif",
  "jpg",
  "jpeg",
  "png",
  "webp",
  "gif",
  "bmp",
  "tif",
  "tiff",
  "avif",
]);

const VIDEO_EXTENSIONS = new Set(["mov", "qt", "mp4", "m4v", "webm", "3gp", "mkv"]);

const AUDIO_EXTENSIONS = new Set(["m4a", "mp3", "ogg", "oga", "opus", "wav", "aac", "flac", "caf"]);

function extensionOf(name: string | null | undefined): string {
  if (!name) return "";
  const dot = name.lastIndexOf(".");
  if (dot <= 0 || dot === name.length - 1) return "";
  return name.slice(dot + 1).toLowerCase();
}

/**
 * True for iPhone/iPad/iPod Safari and every iOS browser (all WebKit), PWA or
 * not. iPadOS 13+ reports a desktop `MacIntel` platform, so a touch-capable Mac
 * counts as iOS. The Tauri shell is excluded on purpose: there the native iOS
 * app keeps the same custom menu as the desktop build.
 */
export function isIosWeb(env: AttachEnv): boolean {
  if (env.isTauri) return false;
  const ua = env.userAgent || "";
  if (/iPhone|iPad|iPod/i.test(ua)) return true;
  return env.platform === "MacIntel" && (env.maxTouchPoints ?? 0) > 1;
}

export function isAndroidWeb(env: AttachEnv): boolean {
  return /Android/i.test(env.userAgent || "");
}

/**
 * Which `+` behaviour to use. `ios` = no popover, one native picker; `android`
 * = popover with «Камера» first; `desktop` = the three existing entries.
 */
export function attachSurface(env: AttachEnv): AttachSurface {
  if (isIosWeb(env)) return "ios";
  if (isAndroidWeb(env)) return "android";
  return "desktop";
}

/** Snapshot the pieces of `navigator` the rules need (safe to call anywhere). */
export function readAttachEnv(
  nav:
    | { userAgent?: string; platform?: string; maxTouchPoints?: number }
    | null
    | undefined,
  isTauri: boolean,
): AttachEnv {
  return {
    userAgent: nav?.userAgent ?? "",
    platform: nav?.platform ?? "",
    maxTouchPoints: nav?.maxTouchPoints ?? 0,
    isTauri,
  };
}

/**
 * Media kind for one picked file. `type` wins when the platform fills it in;
 * the extension covers iOS (HEIC/MOV often arrive untyped) and the `.m4a`
 * container that some Androids label as `video/mp4`.
 */
export function mediaKindForFile(file: {
  name?: string | null;
  type?: string | null;
}): MediaKind {
  const type = (file.type ?? "").toLowerCase();
  const extension = extensionOf(file.name);
  if (type.startsWith("image/")) return "photo";
  if (type.startsWith("audio/")) return "audio";
  if (type.startsWith("video/")) {
    return AUDIO_EXTENSIONS.has(extension) ? "audio" : "video";
  }
  if (AUDIO_EXTENSIONS.has(extension)) return "audio";
  if (PHOTO_EXTENSIONS.has(extension)) return "photo";
  if (VIDEO_EXTENSIONS.has(extension)) return "video";
  return "file";
}
