import type { ServerInfoResponse } from "../types";

const WS_AUTH_CUTOFF = "0.6.9";

export async function probeCompatibility(base: string, version: string, protocol: number, request = fetch) {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 5_000);
  try {
    for (const path of ["/api/server-info", "/api/health"]) {
      try {
        const response = await request(`${base}${path}`, {
          signal: controller.signal, credentials: "omit", cache: "no-store", redirect: "error",
        });
        if (!response.ok) continue;
        const info = await response.json();
        if (typeof info?.version !== "string" ||
            (info.ws_auth != null && typeof info.ws_auth !== "string") ||
            (info.min_client_version != null && typeof info.min_client_version !== "string") ||
            (info.min_protocol_version != null && !Number.isInteger(info.min_protocol_version))) continue;
        const status = compatibilityState(info, version, protocol);
        return status === "compatible" ? null : status;
      } catch {
        if (controller.signal.aborted) break;
      }
    }
    return null;
  } finally {
    clearTimeout(timeout);
  }
}

function versionParts(value: string): { core: number[]; pre: string[] | null } | null {
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/.exec(value);
  if (!match) return null;
  return { core: match.slice(1, 4).map(Number), pre: match[4]?.split(".") ?? null };
}

export function compareVersions(left: string, right: string): number | null {
  const a = versionParts(left);
  const b = versionParts(right);
  if (!a || !b) return null;
  for (let i = 0; i < 3; i += 1) {
    if (a.core[i] !== b.core[i]) return a.core[i] < b.core[i] ? -1 : 1;
  }
  if (a.pre === null || b.pre === null) return a.pre === b.pre ? 0 : a.pre === null ? 1 : -1;
  for (let i = 0; i < Math.max(a.pre.length, b.pre.length); i += 1) {
    const av = a.pre[i];
    const bv = b.pre[i];
    if (av === undefined || bv === undefined) return av === bv ? 0 : av === undefined ? -1 : 1;
    if (av === bv) continue;
    const an = /^\d+$/.test(av);
    const bn = /^\d+$/.test(bv);
    if (an && bn) return Number(av) < Number(bv) ? -1 : 1;
    if (an !== bn) return an ? -1 : 1;
    return av < bv ? -1 : 1;
  }
  return 0;
}

export function compatibilityState(
  info: Pick<ServerInfoResponse, "version" | "min_protocol_version" | "ws_auth" | "min_client_version">,
  clientVersion: string,
  clientProtocol: number,
): "compatible" | "client_outdated" | "server_outdated" {
  if (info.min_protocol_version != null && clientProtocol < info.min_protocol_version) {
    return "client_outdated";
  }
  if (info.min_client_version) {
    const compared = compareVersions(clientVersion, info.min_client_version);
    if (compared !== null && compared < 0) return "client_outdated";
  }
  if (info.ws_auth != null) {
    return info.ws_auth === "first_frame" ? "compatible" : "client_outdated";
  }
  const oldServer = compareVersions(info.version, WS_AUTH_CUTOFF);
  return oldServer !== null && oldServer < 0 ? "server_outdated" : "compatible";
}
