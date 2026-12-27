import { locale, t, ru, en } from './i18n.ts';

// Only call for kind=system. Stored text may come from a node in either locale.
const events = ['renamed', 'joinedChannel', 'joinedGroup', 'removedMember', 'promoted', 'demoted', 'leftGroup'] as const;
export function systemText(body: string | null): string {
  if (!body) return '';
  const space = body.indexOf(' ');
  if (space < 1) return body;
  const actor = body.slice(0, space);
  const rest = body.slice(space);
  const source = locale() === 'en' ? ru : en;
  for (const key of events) {
    const [prefix, suffix] = source[key].slice('{{actor}}'.length).split('{{value}}');
    if (suffix === undefined) {
      if (rest === prefix) return t(key, {actor});
    } else if (rest.startsWith(prefix) && rest.endsWith(suffix) && rest.length > prefix.length + suffix.length) {
      return t(key, {actor, value: rest.slice(prefix.length, rest.length - suffix.length)});
    }
  }
  return body;
}

export function formatBytes(bytes: number): string {
  const units = t('bytes').split(' ');
  if (!Number.isFinite(bytes) || bytes <= 0) return `0 ${units[2]}`;
  const i = bytes < 1024 ? 0 : bytes < 1024 ** 2 ? 1 : bytes < 1024 ** 3 ? 2 : 3;
  const digits = [0, 1, 1, 2][i];
  const value = new Intl.NumberFormat(locale(), { minimumFractionDigits: digits, maximumFractionDigits: digits });
  return `${value.format(bytes / 1024 ** i)} ${units[i]}`;
}

export function formatTime(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  return d.toLocaleTimeString(locale(), { hour: "2-digit", minute: "2-digit" });
}

function startOfDay(d: Date): number {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** Stable key used to group messages into date sections. */
export function dayKey(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(
    d.getDate(),
  ).padStart(2, "0")}`;
}

export function formatDayLabel(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  const today = startOfDay(new Date());
  const day = startOfDay(d);
  const diff = Math.round((today - day) / 86_400_000);
  if (diff === 0) return t('today');
  if (diff === 1) return t('yesterday');
  const sameYear = d.getFullYear() === new Date().getFullYear();
  return d.toLocaleDateString(locale(), {
    day: "numeric",
    month: "long",
    ...(sameYear ? {} : { year: "numeric" }),
  });
}

/** Old compact label kept for previews. */
export function formatDay(ms: number): string {
  if (!ms) return "";
  return formatDayLabel(ms);
}

export function fileToBase64(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error(t("format1544")));
    reader.onload = () => {
      const result = String(reader.result ?? "");
      const idx = result.indexOf("base64,");
      resolve(idx >= 0 ? result.slice(idx + "base64,".length) : result);
    };
    reader.readAsDataURL(file);
  });
}

export function formatDuration(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

/**
 * One-line preview of a rich message. Channel posts carry a bold headline as
 * `**…**` on the first line, so raw bodies would leak asterisks into the chat
 * list and the pin bar.
 */
export function plainPreview(raw: string | null | undefined): string {
  if (!raw) return "";
  return raw
    .replace(/```/g, " ")
    .replace(/^>\s?/gm, "")
    .replace(/[*`]/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

export function formatFingerprint(value: string | null | undefined): string {
  if (!value) return t("format1545");
  const clean = value.replace(/\s+/g, "");
  const groups = clean.match(/.{1,4}/g) ?? [clean];
  return groups.slice(0, 8).join(" ");
}

const SENDER_COLORS = [
  "#5b8cff",
  "#31c48d",
  "#ff8a5c",
  "#c084fc",
  "#f472b6",
  "#facc15",
  "#38bdf8",
  "#fb7185",
];

/** Deterministic, readable colour for a group participant. */
export function senderColor(userId: string): string {
  let hash = 0;
  for (let i = 0; i < userId.length; i += 1) {
    hash = (hash * 31 + userId.charCodeAt(i)) >>> 0;
  }
  return SENDER_COLORS[hash % SENDER_COLORS.length];
}
