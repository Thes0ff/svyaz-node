// Independent release manifest (`latest.json`) shared by the desktop updater,
// the Android build and the admin "check node updates" card.
//
// The same file is served from GitHub Releases (or any static host) and is
// consumed by the Tauri updater format plus two extra sections:
//
// {
//   "version": "0.6.3",
//   "notes": "…",
//   "pub_date": "2026-05-01T00:00:00Z",
//   "platforms": { "windows-x86_64": { "signature": "…", "url": "https://…", "sha256": "…" } },
//   "server": { "version": "0.6.3", "url": "https://…", "sha256": "…", "notes": "…" },
//   "android": { "version": "0.6.3", "url": "https://….apk", "sha256": "…", "notes": "…" }
// }
//
// Everything here is pure data handling with no React/Tauri imports so the Node
// test runner can exercise the validation and the version decision.

import { compareVersions, normalizeVersion } from "./updateCheck.ts";
import { RELEASES_PAGE_URL, UPDATE_FEED_URL } from "./projectLinks.ts";

/** Default feed: the newest GitHub Release of the upstream fork. */
export const DEFAULT_UPDATE_FEED = UPDATE_FEED_URL;

/** Release page offered when an asset cannot be installed automatically. */
export const DEFAULT_RELEASES_PAGE = RELEASES_PAGE_URL;

export interface DesktopUpdateProgress {
  phase: "checking" | "downloading" | "verifying" | "installing" | "restarting";
  downloaded?: number;
  total?: number;
}

export function desktopProgress({ phase, downloaded = 0, total = 0 }: DesktopUpdateProgress) {
  return {
    step: phase === "restarting" ? "installing" as const : phase,
    percent: total > 0 ? Math.min(100, Math.round(downloaded * 100 / total)) : null,
  };
}

export function desktopRelease(update: AppUpdateInfo, platform: string, feedUrl: string) {
  return {
    platform, feedUrl, version: update.latest, sha256: update.sha256, notes: update.notes,
    filename: fileNameFromUrl(update.url), size: 0, uploaded_at: 0,
  };
}

// GitHub release downloads lack browser CORS headers. The PWA only needs
// the published tag; installation stays with the service worker.
export const PWA_RELEASE_API = RELEASES_PAGE_URL.replace("https://github.com/", "https://api.github.com/repos/");

export function webReleaseInfo(release: { tag_name?: unknown }, current: string): AppUpdateInfo {
  const latest = parseManifestVersion(release.tag_name);
  if (!latest) throw new Error("Не удалось определить версию релиза");
  return {
    current, latest, available: compareVersions(latest, current) > 0,
    notes: "", pubDate: null, url: DEFAULT_RELEASES_PAGE, sha256: "", releasePage: DEFAULT_RELEASES_PAGE,
  };
}

/** A manifest larger than this is not a release file. */
export const MANIFEST_MAX_BYTES = 512 * 1024;

// Matches messeger_shared::SERVER_RELEASE_PUBKEY_B64. Never taken from the feed.
export const RELEASE_PUBLIC_KEY = "TSOiigh/NsJuUPAyQDGDFmUscCxJUFvG9cLwwFT2Df4=";

export async function verifyReleaseManifest(
  manifest: Uint8Array<ArrayBuffer>, sums: Uint8Array<ArrayBuffer>, signature: string, publicKey: string,
): Promise<void> {
  const decode = (value: string) => Uint8Array.from(atob(value.trim()), (c) => c.charCodeAt(0));
  const key = await crypto.subtle.importKey("raw", decode(publicKey), "Ed25519", false, ["verify"]);
  if (!(await crypto.subtle.verify("Ed25519", key, decode(signature), sums))) {
    throw new Error("Недействительная подпись списка контрольных сумм");
  }
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", manifest));
  const hash = Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
  const entries = new TextDecoder("utf-8", { fatal: true }).decode(sums)
    .split(/\r?\n/).filter((line) => line.endsWith("  latest.json"));
  if (entries.length !== 1 || entries[0].toLowerCase() !== `${hash}  latest.json`) {
    throw new Error("Контрольная сумма latest.json отсутствует или не совпадает");
  }
}

/** Custom PWA feeds must serve all three files over CORS. */
export async function fetchWebManifest(url: string): Promise<string> {
  if (!isSafeUpdateUrl(url, true)) throw new Error("Недопустимый адрес ленты обновлений");
  async function read(file: URL, limit: number) {
    const response = await fetch(file, { cache: "no-store", credentials: "omit", redirect: "error" });
    if (!response.ok || !response.body) throw new Error(`HTTP ${response.status}`);
    const reader = response.body.getReader();
    const bytes = new Uint8Array(limit);
    let size = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return bytes.slice(0, size);
      if (size + value.length > limit) {
        await reader.cancel();
        throw new Error("Файл ленты обновлений слишком большой");
      }
      bytes.set(value, size);
      size += value.length;
    }
  }
  const [manifest, sums, signature] = await Promise.all([
    read(new URL(url), MANIFEST_MAX_BYTES),
    read(new URL("SHA256SUMS.txt", url), MANIFEST_MAX_BYTES),
    read(new URL("SHA256SUMS.txt.sig", url), 1024),
  ]);
  const decoder = new TextDecoder("utf-8", { fatal: true });
  await verifyReleaseManifest(manifest, sums, decoder.decode(signature), RELEASE_PUBLIC_KEY);
  return decoder.decode(manifest);
}

export interface ManifestAsset {
  version: string;
  url: string;
  sha256: string;
  notes: string;
  pub_date: string | null;
}

export interface ManifestPlatformAsset {
  signature: string;
  sha256: string;
  url: string;
}

export interface UpdateManifest {
  version: string;
  notes: string;
  pub_date: string | null;
  platforms: Record<string, ManifestPlatformAsset>;
  server: ManifestAsset | null;
  android: ManifestAsset | null;
}

export interface AppUpdateInfo {
  /** The installed build. */
  current: string;
  /** The published build. */
  latest: string;
  available: boolean;
  notes: string;
  pubDate: string | null;
  /** Installer URL (strictly `https://`). */
  url: string;
  sha256: string;
  /** Release page for manual download / non-installable artifacts. */
  releasePage: string;
}

const VERSION_PATTERN = /^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/;
const SHA256_PATTERN = /^[0-9a-f]{64}$/i;

/** `v0.6.3` → `0.6.3`; a malformed value returns an empty string. */
export function parseManifestVersion(value: unknown): string {
  if (typeof value !== "string") return "";
  const version = normalizeVersion(value);
  return VERSION_PATTERN.test(version) ? version : "";
}

/**
 * True for a URL the updater may fetch: `https://` in production, plain
 * `http://` only for localhost/dev and only when explicitly allowed.
 */
export function isSafeUpdateUrl(value: unknown, allowHttp = false): boolean {
  if (typeof value !== "string") return false;
  let parsed: URL;
  try {
    parsed = new URL(value.trim());
  } catch {
    return false;
  }
  if (parsed.username || parsed.password) return false;
  if (parsed.protocol === "https:") return parsed.hostname.length > 0;
  if (parsed.protocol !== "http:") return false;
  if (!allowHttp) return false;
  return (
    parsed.hostname === "127.0.0.1" ||
    parsed.hostname === "[::1]" ||
    parsed.hostname === "localhost"
  );
}

/** `https://github.com/…/Svyaz_0.6.3_x64-setup.exe?x=1` → the file name. */
export function fileNameFromUrl(value: string): string {
  try {
    const parsed = new URL(value);
    const name = parsed.pathname.split("/").filter(Boolean).pop() ?? "";
    return decodeURIComponent(name);
  } catch {
    return "";
  }
}

/** Only installers the OS can launch directly are downloaded automatically. */
export function isInstallableAsset(url: string): boolean {
  return /\.(exe|msi|appimage|deb)$/i.test(fileNameFromUrl(url));
}

/** Platform keys of the Tauri manifest understood by this build. */
export function platformKeys(platform: string, arch?: string): string[] {
  const a = (arch ?? "").toLowerCase();
  switch (platform) {
    case "windows":
      return a.includes("aarch") ? ["windows-aarch64", "windows-x86_64"] : ["windows-x86_64"];
    case "macos":
    case "darwin":
      return a.includes("aarch") ? ["darwin-aarch64", "darwin-x86_64"] : ["darwin-x86_64"];
    default:
      return a.includes("aarch") ? ["linux-aarch64", "linux-x86_64"] : ["linux-x86_64"];
  }
}

function readAsset(
  value: unknown,
  allowHttp: boolean,
  fallbackVersion: string,
  fallbackNotes: string,
  fallbackDate: string | null,
): ManifestAsset | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const url = typeof record.url === "string" ? record.url.trim() : "";
  if (!isSafeUpdateUrl(url, allowHttp)) return null;
  const version = parseManifestVersion(record.version) || fallbackVersion;
  if (!version) return null;
  const sha = typeof record.sha256 === "string" ? record.sha256.trim() : "";
  if (!SHA256_PATTERN.test(sha)) return null;
  const notes = typeof record.notes === "string" ? record.notes.slice(0, 8_000) : fallbackNotes;
  const date = typeof record.pub_date === "string" ? record.pub_date : fallbackDate;
  return { version, url, sha256: sha.toLowerCase(), notes, pub_date: date };
}

/**
 * Validate and normalise a manifest. Returns `null` when the document is not a
 * usable release file: no version, an insecure URL or a malformed checksum.
 */
export function parseUpdateManifest(raw: unknown, options: { allowHttp?: boolean } = {}): UpdateManifest | null {
  if (!raw || typeof raw !== "object") return null;
  const allowHttp = options.allowHttp === true;
  const record = raw as Record<string, unknown>;
  const version = parseManifestVersion(record.version);
  if (!version) return null;
  const notes = typeof record.notes === "string" ? record.notes.slice(0, 8_000) : "";
  const pubDate = typeof record.pub_date === "string" ? record.pub_date : null;
  const platforms: Record<string, ManifestPlatformAsset> = {};
  const rawPlatforms = record.platforms;
  if (rawPlatforms && typeof rawPlatforms === "object") {
    for (const [key, value] of Object.entries(rawPlatforms as Record<string, unknown>)) {
      if (!value || typeof value !== "object") continue;
      const entry = value as Record<string, unknown>;
      const url = typeof entry.url === "string" ? entry.url.trim() : "";
      const sha256 = typeof entry.sha256 === "string" ? entry.sha256.trim().toLowerCase() : "";
      if (!isSafeUpdateUrl(url) || !SHA256_PATTERN.test(sha256)) continue;
      if (typeof entry.signature !== "string" || !entry.signature.trim()) continue;
      platforms[key] = {
        sha256,
        signature: entry.signature,
        url,
      };
    }
  }
  const server = readAsset(record.server, allowHttp, version, notes, pubDate);
  const android = readAsset(record.android, allowHttp, version, notes, pubDate);
  if (Object.keys(platforms).length === 0 && !server && !android) return null;
  return { version, notes, pub_date: pubDate, platforms, server, android };
}

// The admin endpoint returns the server section of the node's configured feed.
export function serverUpdateForAdmin(
  feed: { server: Pick<ManifestAsset, "version" | "notes"> | null } | null,
  nodeVersion: string,
  role: "admin" | "user",
) {
  const current = parseManifestVersion(nodeVersion);
  const version = parseManifestVersion(feed?.server?.version);
  if (role !== "admin" || !current || !version || compareVersions(version, current) <= 0) return null;
  return { version, notes: feed?.server?.notes ?? "" };
}

/** Pick the asset for a target: `desktop`, `android` or `server`. */
export function pickManifestAsset(
  manifest: UpdateManifest,
  target: "desktop" | "android" | "server",
  platform = "windows",
  arch?: string,
): ManifestAsset | null {
  if (target === "android") return manifest.android;
  if (target === "server") return manifest.server;
  for (const key of platformKeys(platform, arch)) {
    const asset = manifest.platforms[key];
    if (asset) {
      return {
        version: manifest.version,
        url: asset.url,
        sha256: asset.sha256,
        notes: manifest.notes,
        pub_date: manifest.pub_date,
      };
    }
  }
  return null;
}

/**
 * Compare the manifest with the installed build. Only a strictly newer version
 * is an update; an equal or older publication is reported as "up to date".
 */
export function resolveAppUpdate(
  manifest: UpdateManifest | null,
  currentVersion: string,
  target: "desktop" | "android" | "server",
  platform = "windows",
  arch?: string,
  releasePage = DEFAULT_RELEASES_PAGE,
): AppUpdateInfo | null {
  if (!manifest) return null;
  const asset = pickManifestAsset(manifest, target, platform, arch);
  if (!asset) return null;
  return {
    current: normalizeVersion(currentVersion),
    latest: asset.version,
    available: compareVersions(asset.version, currentVersion) > 0,
    notes: asset.notes,
    pubDate: asset.pub_date,
    url: asset.url,
    sha256: asset.sha256,
    releasePage,
  };
}
