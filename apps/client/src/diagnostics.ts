import { t as tr } from "./i18n.ts";
// Client diagnostic log: a small ring buffer of technical events.
//
// It exists so a user can attach "what happened" to a bug report without us
// ever seeing their conversations. Everything that goes in passes through
// `sanitize*`: URLs lose their query strings, anything that looks like a
// token, key, password or long base64 blob is masked, and message text is never
// logged by callers in the first place (only types, ids and status codes).

export type DiagLevel = "info" | "warn" | "error";

export interface DiagEntry {
  /** Unix ms. */
  t: number;
  level: DiagLevel;
  /** Short category: `http`, `ws`, `e2e`, `media`, `webrtc`, `js`, `app`… */
  cat: string;
  msg: string;
}

export const DIAG_CAPACITY = 400;
const STORAGE_KEY = "svyaz-node-diag-log-v1";
const MAX_MSG_LEN = 400;

interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

/** Field names that are secret wherever they appear inside a key. */
const SECRET_KEY_PARTS =
  /(token|password|passwd|secret|passphrase|recovery|private|authorization|backup[_-]?code|totp|otp|cookie)/i;
/** Short names that are secret only as the whole key (`code` of a 2FA form, message `body`). */
const SECRET_KEY_EXACT = new Set(["auth", "key", "pin", "body", "text", "content", "invite_code", "recovery_code"]);

function isSecretKey(key: string): boolean {
  return SECRET_KEY_PARTS.test(key) || SECRET_KEY_EXACT.has(key.toLowerCase());
}

/** Drop the query string and fragment: tokens travel as `?token=`. */
export function sanitizeUrl(raw: string): string {
  const text = String(raw ?? "");
  const cut = text.search(/[?#]/);
  const path = cut >= 0 ? text.slice(0, cut) : text;
  return path.replace(/\/invite\/[A-Za-z0-9_-]+/g, "/invite/…");
}

/**
 * Mask secrets inside a free-form string: bearer tokens, `key=value` pairs
 * with sensitive names, JSON fields with sensitive names, recovery-key shaped
 * groups and long base64/hex runs (keys, ciphertext).
 */
export function sanitizeText(raw: string): string {
  let text = String(raw ?? "");
  text = text.replace(/Bearer\s+[A-Za-z0-9._~+/=-]+/gi, "Bearer ***");
  // Old entries contain inline JSON. Drop the remainder for compound or
  // truncated secret values: a partial parse could expose their contents.
  for (const match of text.matchAll(/("?)([\w.-]+)\1\s*[:=]\s*(?=[{\[]|"(?!\*\*\*"))/g)) {
    if (isSecretKey(match[2])) {
      text = `${text.slice(0, match.index)}${match[2]}=***`;
      break;
    }
  }
  text = text.replace(/("?)([\w.-]+)\1\s*[:=]\s*("\*\*\*"|[^\s,;&}"{\[]+)/g,
    (match, q: string, name: string) => isSecretKey(name) ? `${q}${name}${q}=***` : match);
  text = text.replace(/(https?|wss?):\/\/[^\s"'<>]+/gi, (url) => sanitizeUrl(url));
  // Recovery keys / backup codes: groups of 4 base32 chars joined by dashes.
  text = text.replace(/\b[A-Z0-9]{4}(?:-[A-Z0-9]{4}){1,}\b/g, "****-****");
  // Long base64 / hex blobs (keys, envelopes, tokens).
  // Device/message UUIDs are diagnostic ids, not secrets: keep them readable.
  text = text.replace(/[A-Za-z0-9+/_-]{32,}={0,2}/g, (blob) =>
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(blob) ? blob : `<${blob.length}b>`,
  );
  if (text.length > MAX_MSG_LEN) text = `${text.slice(0, MAX_MSG_LEN)}…`;
  return text;
}

/** Remove sensitive fields from a structured detail object before logging. */
export function sanitizeDetail(detail: Record<string, unknown>): string {
  const seen = new WeakSet<object>();
  let remaining = 128;
  function clean(value: unknown, depth: number): unknown {
    if (--remaining < 0 || depth > 6) return "…";
    if (!value || typeof value !== "object") return sanitizeText(String(value));
    if (seen.has(value)) return "…";
    seen.add(value);
    if (Array.isArray(value)) return value.slice(0, remaining).map(item => clean(item, depth + 1));
    return Object.fromEntries(Object.entries(value).slice(0, remaining).map(([key, item]) =>
      [key, isSecretKey(key) ? "***" : clean(item, depth + 1)]));
  }
  const parts: string[] = [];
  for (const [key, value] of Object.entries(detail)) {
    if (remaining <= 0) break;
    if (value === undefined || value === null) continue;
    if (isSecretKey(key)) {
      parts.push(`${key}=***`);
      continue;
    }
    const text = typeof value === "object" ? JSON.stringify(clean(value, 0)) : String(value);
    parts.push(`${key}=${text}`);
  }
  return sanitizeText(parts.join(" "));
}

export class DiagLog {
  private entries: DiagEntry[] = [];
  private listeners = new Set<() => void>();
  private saveTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly storage: StorageLike | null;
  private readonly capacity: number;

  constructor(storage: StorageLike | null = null, capacity = DIAG_CAPACITY) {
    this.storage = storage;
    this.capacity = capacity;
    this.load();
  }

  private load(): void {
    if (!this.storage) return;
    try {
      const raw = this.storage.getItem(STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw) as DiagEntry[];
      if (Array.isArray(parsed)) this.entries = parsed.slice(-this.capacity)
        .filter(e => e && Number.isFinite(e.t) && Math.abs(e.t) <= 8.64e15 &&
          ["info", "warn", "error"].includes(e.level) && typeof e.cat === "string" && typeof e.msg === "string")
        .map(({ t, level, cat, msg }) => ({ t, level, cat: sanitizeText(cat).slice(0, 24), msg: sanitizeText(msg) }));
    } catch {
      this.entries = [];
    }
  }

  private scheduleSave(): void {
    if (!this.storage || this.saveTimer !== null) return;
    this.saveTimer = setTimeout(() => {
      this.saveTimer = null;
      this.flush();
    }, 500);
  }

  flush(): void {
    if (!this.storage) return;
    try {
      this.storage.setItem(STORAGE_KEY, JSON.stringify(this.entries));
    } catch {
      /* quota exceeded: the in-memory buffer still works */
    }
  }

  add(level: DiagLevel, cat: string, msg: string, detail?: Record<string, unknown>): void {
    const text = detail ? `${msg} ${sanitizeDetail(detail)}` : msg;
    this.entries.push({ t: Date.now(), level, cat: sanitizeText(cat).slice(0, 24), msg: sanitizeText(text) });
    if (this.entries.length > this.capacity) {
      this.entries.splice(0, this.entries.length - this.capacity);
    }
    this.scheduleSave();
    for (const listener of this.listeners) listener();
  }

  info(cat: string, msg: string, detail?: Record<string, unknown>): void {
    this.add("info", cat, msg, detail);
  }

  warn(cat: string, msg: string, detail?: Record<string, unknown>): void {
    this.add("warn", cat, msg, detail);
  }

  error(cat: string, msg: string, detail?: Record<string, unknown>): void {
    this.add("error", cat, msg, detail);
  }

  list(): DiagEntry[] {
    return this.entries.slice();
  }

  clear(): void {
    this.entries = [];
    if (this.storage) {
      try {
        this.storage.removeItem(STORAGE_KEY);
      } catch {
        /* ignore */
      }
    }
    for (const listener of this.listeners) listener();
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Plain-text export with an environment header. */
  format(header: Record<string, string | number | boolean>, maxBytes = Infinity): string {
    const lines = Object.entries(header).map(([key, value]) => `# ${key}: ${sanitizeText(String(value))}`);
    const encoder = new TextEncoder();
    let remaining = maxBytes - encoder.encode(lines.join("\n")).length;
    if (remaining < 0) throw new RangeError("feedback_too_large");
    const records: string[] = [];
    for (const entry of this.entries.slice().reverse()) {
      const when = new Date(entry.t).toISOString();
      const line = `${when} ${entry.level.toUpperCase().padEnd(5)} [${sanitizeText(entry.cat)}] ${sanitizeText(entry.msg)}`;
      if (Number.isFinite(maxBytes)) remaining -= encoder.encode(line).length + 1;
      if (remaining < 0) break;
      records.push(line);
    }
    return lines.concat(records.reverse()).join("\n");
  }
}

/** Guest call routes must not persist any diagnostic artifacts. */
export function isGuestSurface(pathname: string): boolean {
  return /^(?:\/bridge\/svyaz1[a-z2-7]{26})?\/join\/[A-Za-z0-9_-]+\/?$/.test(pathname);
}

function browserStorage(): StorageLike | null {
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      if (isGuestSurface(window.location?.pathname ?? "")) return null;
      return window.localStorage;
    }
  } catch {
    /* storage disabled (private mode) */
  }
  return null;
}

/** Process-wide log used by the UI, the web engine and the call layer. */
export const diag = new DiagLog(browserStorage());

let installed = false;

/** Hook global error handlers once (main window only). */
export function installGlobalDiagnostics(): void {
  if (installed || typeof window === "undefined") return;
  installed = true;
  window.addEventListener("error", (event) => {
    const where = event.filename ? `${sanitizeUrl(event.filename)}:${event.lineno}:${event.colno}` : "";
    diag.error("js", `${event.message || "error"} ${where}`.trim());
  });
  window.addEventListener("unhandledrejection", (event) => {
    const reason = event.reason instanceof Error ? `${event.reason.name}: ${event.reason.message}` : String(event.reason);
    diag.error("js", `unhandledrejection ${reason}`);
  });
  window.addEventListener("online", () => diag.info("net", "online"));
  window.addEventListener("offline", () => diag.warn("net", "offline"));
  document.addEventListener("visibilitychange", () => diag.info("app", `visibility ${document.visibilityState}`));
  window.addEventListener("pagehide", () => diag.flush());
}

export function platformLabel(): string {
  if (typeof window === "undefined") return "node";
  const tauri = "__TAURI_INTERNALS__" in window;
  const ua = navigator.userAgent;
  const os = /iPhone|iPad/i.test(ua)
    ? "iOS"
    : /Android/i.test(ua)
      ? "Android"
      : /Windows/i.test(ua)
        ? "Windows"
        : /Mac OS X/i.test(ua)
          ? "macOS"
          : "other";
  const standalone =
    (typeof window.matchMedia === "function" && window.matchMedia("(display-mode: standalone)").matches) ||
    Boolean((navigator as Navigator & { standalone?: boolean }).standalone);
  return `${os} ${tauri ? "Tauri" : standalone ? "PWA" : "browser"}`;
}

export function diagHeader(appVersion: string): Record<string, string | number | boolean> {
  return {
    app: tr("App9"),
    version: appVersion,
    platform: platformLabel(),
    online: typeof navigator !== "undefined" ? navigator.onLine : true,
    user_agent: typeof navigator !== "undefined" ? navigator.userAgent : "",
    exported_at: new Date().toISOString(),
  };
}
