import { t as tr } from "./i18n.ts";
/**
 * Version comparison and “is this update actually newer?” decision shared by the
 * startup prompt and the manual “Проверить обновления” button.
 *
 * Kept free of React/Tauri imports so it can be unit-tested from Node.
 */

export interface VersionedRelease {
  version: string;
}

/** `v1.2.3`, `1.2.3-beta` and `1.2` all become numeric parts. */
export function parseVersion(value: string): number[] {
  return value
    .trim()
    .replace(/^v/i, "")
    .split(/[.+-]/)
    .map((part) => {
      const parsed = Number.parseInt(part, 10);
      return Number.isFinite(parsed) ? parsed : 0;
    });
}

/** Clean display form: drops a possible `v` prefix and surrounding spaces. */
export function normalizeVersion(value: string): string {
  return value.trim().replace(/^v/i, "");
}

/**
 * Strict semantic comparison: negative when `a < b`, zero when equal,
 * positive when `a > b`. Missing parts count as zero (`1.0 == 1`), so
 * `0.2.10 > 0.2.9` and `v0.1.7 == 0.1.7`.
 */
export function compareVersions(a: string, b: string): number {
  const left = parseVersion(a);
  const right = parseVersion(b);
  const length = Math.max(left.length, right.length);
  for (let i = 0; i < length; i += 1) {
    const x = left[i] ?? 0;
    const y = right[i] ?? 0;
    if (x !== y) return x > y ? 1 : -1;
  }
  return 0;
}

/** True only when the published build is strictly newer than the current one. */
export function isNewerVersion(candidate: string, current: string): boolean {
  return compareVersions(candidate, current) > 0;
}

export type UpdateCheckStatus<TRelease extends VersionedRelease> =
  | { kind: "available"; release: TRelease }
  | { kind: "current"; version: string };

/**
 * Manual/auto update decision. A release that is the same or older than the
 * installed build is *not* an update: the UI must show the current version
 * instead of offering the same installer again.
 */
export function resolveUpdateCheck<TRelease extends VersionedRelease>(
  latest: TRelease | null | undefined,
  currentVersion: string,
): UpdateCheckStatus<TRelease> {
  if (latest && isNewerVersion(latest.version, currentVersion)) {
    return { kind: "available", release: latest };
  }
  return { kind: "current", version: normalizeVersion(currentVersion) };
}

/** Text shown when the manual check found nothing newer than `currentVersion`. */
export function currentVersionMessage(currentVersion: string): string {
  const version = normalizeVersion(currentVersion);
  return version
    ? tr("updateCheck1858", { v0: version })
    : tr("updateCheck1859");
}
