import { locale } from "./i18n.ts";
import { t as tr } from "./i18n.ts";
// Group-call rules shared by the React UI and the Node tests.
//
// This module is deliberately DOM-free (no `window`, no `RTCPeerConnection`):
// it only decides *what* the UI should do — whether a chat may host a group
// call, how a participant snapshot maps to tiles and forwarded tracks, how the
// server ICE config is turned into `RTCIceServer[]`, and how SDP offers and
// answers are serialised so a fast SFU never interleaves two negotiations.
//
// Anything that touches real media lives in `useGroupCall` / the overlay.

import type { ChatView, GroupCallParticipant, IceServerConfig } from "./types";

/** Lifecycle of one local group-call session. */
export type GroupCallState = "idle" | "joining" | "active";

/**
 * A chat qualifies for a group call when it is a real group: not a direct chat,
 * not a channel (feed posts are read-only and the server rejects SFU calls
 * there), and not «Избранное» (a single-user saved chat has nobody to call).
 */
export function isGroupCallEligible(chat: {
  kind: string;
  is_official?: boolean;
  is_channel?: boolean;
}): boolean {
  return chat.kind === "group" && !chat.is_official && !chat.is_channel;
}

/** The header button is hidden while a running call is already joined. */
export function groupCallHeaderVisible(
  chat: Pick<ChatView, "kind" | "is_official" | "is_channel">,
  state: GroupCallState,
): boolean {
  return isGroupCallEligible(chat) && state === "idle";
}

/** «N участников» with correct Russian plural forms. */
export function participantsWord(count: number): string {
  const form = new Intl.PluralRules(locale()).select(count);
  if (form === 'one') return tr("App16");
  if (form === 'few') return tr("groupCall1546");
  return tr("CallOverlay186");
}

/** «Звонок · 3 участника» — the banner text above the message list. */
export function groupCallBannerText(count: number): string {
  return tr("groupCall1547", { v0: count.toLocaleString(locale()), v1: participantsWord(count) });
}

/** «Вы в звонке · 3» — the collapsed overlay label. */
export function groupCallCollapsedText(count: number): string {
  return tr("groupCall1548", { v0: count.toLocaleString(locale()) });
}

/**
 * Snapshot merge: the SFU sends the full participant list, but frames can
 * arrive out of order after a reconnect. A snapshot without our own peer is
 * stale, so callers keep the previous one.
 */
export function mergeParticipants(
  previous: GroupCallParticipant[],
  next: GroupCallParticipant[],
): GroupCallParticipant[] {
  if (!Array.isArray(next) || next.length === 0) return previous;
  return next;
}

/** Matches `svyaz-<peer_id>` inside an incoming stream id. */
const STREAM_PREFIX = "svyaz-";

/**
 * The SFU labels forwarded tracks `svyaz-<peer_id>` (see `SourceSlot` in
 * `crates/media-sfu`). Returns `null` for our own receive m-lines and for
 * anything that is not a numeric stream id.
 */
export function peerIdFromStreamId(
  streamId: string | null | undefined,
): number | null {
  if (!streamId || !streamId.startsWith(STREAM_PREFIX)) return null;
  const tail = streamId.slice(STREAM_PREFIX.length);
  if (!/^\d+$/.test(tail)) return null;
  const value = Number(tail);
  return Number.isSafeInteger(value) && value > 0 ? value : null;
}

/** Resolves the participant a forwarded track belongs to. */
export function participantForStream(
  participants: GroupCallParticipant[],
  streamId: string | null | undefined,
): GroupCallParticipant | null {
  const peerId = peerIdFromStreamId(streamId);
  if (peerId === null) return null;
  return participants.find((p) => p.peer_id === peerId) ?? null;
}

export type SendSlot = "audio" | "camera" | "screen";

/**
 * The SFU offers three fixed `RecvOnly` m-lines (`audio`, `camera`, `screen`)
 * in that order (see `Peer::start` in `crates/media-sfu`). The browser must
 * attach its own tracks to those same transceivers, so parse the `a=msid:`
 * lines and return the track id of every m-section in order.
 *
 * Returns `null` for a section without a recognisable msid; callers then fall
 * back to positional mapping.
 */
export function parseOfferSlots(sdp: string): Array<SendSlot | null> {
  if (!sdp) return [];
  const sections = sdp.split(/^m=/m);
  // `split` leaves the preamble at index 0.
  const out: Array<SendSlot | null> = [];
  for (const section of sections.slice(1)) {
    let slot: SendSlot | null = null;
    for (const line of section.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed.startsWith("a=msid:")) continue;
      const parts = trimmed.slice("a=msid:".length).trim().split(/\s+/);
      const stream = parts[0];
      const track = parts[1] ?? parts[0];
      // The SFU's receive m-lines always use the `svyaz` stream id; requiring it
      // keeps a foreign/experimental m-line from being mistaken for our slot.
      if (parts.length > 1 && stream === "svyaz") {
        if (track === "audio" || track === "camera" || track === "screen") {
          slot = track;
          break;
        }
      }
    }
    out.push(slot);
  }
  return out;
}

/** Position of a sending slot inside `pc.getTransceivers()`. */
export function slotTransceiverIndex(
  slots: Array<SendSlot | null>,
  slot: SendSlot,
): number {
  const index = slots.indexOf(slot);
  if (index >= 0) return index;
  // Fallback: the SFU order is audio, camera, screen.
  return slot === "audio" ? 0 : slot === "camera" ? 1 : 2;
}

/**
 * Stable ordering for the grid: our own tile first (so the local preview never
 * jumps), then everyone else by display name. Duplicate devices of one user are
 * kept — each device is its own SFU peer.
 */
export function sortParticipants(
  participants: GroupCallParticipant[],
  meId: string | null,
): GroupCallParticipant[] {
  return [...participants].sort((a, b) => {
    const mineA = a.user_id === meId ? 0 : 1;
    const mineB = b.user_id === meId ? 0 : 1;
    if (mineA !== mineB) return mineA - mineB;
    const byName = a.display_name.localeCompare(b.display_name, locale());
    if (byName !== 0) return byName;
    return a.peer_id - b.peer_id;
  });
}

/**
 * Converts the relay's ICE config (embedded STUN/TURN with HMAC credentials)
 * into `RTCIceServer[]`. Single-URL entries keep the string form so older
 * WebViews accept them; URL-less entries are dropped instead of failing the
 * whole connection.
 */
export function normalizeIceServers(servers: IceServerConfig[]): RTCIceServer[] {
  if (!Array.isArray(servers)) return [];
  const out: RTCIceServer[] = [];
  for (const server of servers) {
    const urls = (server?.urls ?? []).filter(
      (url): url is string => typeof url === "string" && url.trim().length > 0,
    );
    if (urls.length === 0) continue;
    out.push({
      urls: urls.length === 1 ? urls[0] : urls,
      username: server.username ?? undefined,
      credential: server.credential ?? undefined,
    });
  }
  return out;
}

/**
 * Server config wins; the manually saved list is only a fallback when the
 * relay returned nothing (offline / an old server without TURN).
 */
export function resolveIceServers(
  fromServer: IceServerConfig[],
  manual: RTCIceServer[],
): RTCIceServer[] {
  const normalized = normalizeIceServers(fromServer);
  return normalized.length > 0 ? normalized : manual;
}

/**
 * Stage 3B: a federated call is relayed by the peer's node (1-on-1) or by the
 * group's owner node (SFU), which mints short-lived TURN credentials per call.
 * Those entries arrive in the call DTO instead of `ice_config`, so they are
 * merged into the local list; the URL + username pair is the identity, because
 * the same relay may be listed with a different per-call credential.
 */
export function mergeIceServers(
  base: RTCIceServer[],
  extra: RTCIceServer[],
): RTCIceServer[] {
  if (extra.length === 0) return base;
  const key = (server: RTCIceServer): string => {
    const urls = Array.isArray(server.urls) ? server.urls.join(",") : server.urls;
    return `${urls ?? ""}|${server.username ?? ""}`;
  };
  const seen = new Set(base.map(key));
  const out = [...base];
  for (const server of extra) {
    const id = key(server);
    if (seen.has(id)) continue;
    seen.add(id);
    out.push(server);
  }
  return out;
}

/**
 * Serialises SDP handling. The SFU always offers first, but a reconnect can
 * deliver a fresh offer while the previous answer is still being applied;
 * running both through one promise chain keeps `setRemoteDescription` /
 * `createAnswer` from interleaving.
 */
export function createSdpQueue(): { run<T>(task: () => Promise<T>): Promise<T> } {
  let tail: Promise<unknown> = Promise.resolve();
  return {
    run<T>(task: () => Promise<T>): Promise<T> {
      const next = tail.then(task, task);
      // Keep the chain alive even when a task rejects.
      tail = next.catch(() => undefined);
      return next;
    },
  };
}

/** Per-chat registry of running calls (banner state for every chat). */
export function createGroupCallRegistry() {
  const calls = new Map<string, GroupCallParticipant[]>();
  return {
    set(chatId: string, participants: GroupCallParticipant[]): void {
      calls.set(chatId, participants);
    },
    get(chatId: string): GroupCallParticipant[] | null {
      return calls.get(chatId) ?? null;
    },
    count(chatId: string): number {
      return calls.get(chatId)?.length ?? 0;
    },
    /** `true` when some chat other than `except` has a live room. */
    hasOther(except: string | null): boolean {
      for (const [chatId, participants] of calls) {
        if (chatId !== except && participants.length > 0) return true;
      }
      return false;
    },
    /** Snapshot of every known room (for `activeCalls` state). */
    entries(): Array<[string, GroupCallParticipant[]]> {
      return [...calls.entries()];
    },
    clear(chatId: string): void {
      calls.delete(chatId);
    },
    clearAll(): void {
      calls.clear();
    },
  };
}

/** A chat cannot be called from a running 1-on-1 call and vice versa. */
export function callBlockedReason(
  inOneToOne: boolean,
  inGroup: boolean,
): string | null {
  if (inOneToOne) return tr("groupCall1549");
  if (inGroup) return tr("groupCall1550");
  return null;
}
