// Presence merge rules shared by the web store and the unit tests.
//
// A `list_chats` / sync response is a snapshot taken when the issue was
// answered; a WebSocket presence frame can land while that HTTP response is
// still in flight. Applying the older snapshot unconditionally made the chat
// header claim “был(а) в сети … назад” in the middle of an active conversation.
// The relay timestamps every presence event, so the newer one always wins.

import type { PresenceStatus } from "./types";

export interface PeerPresence {
  online: boolean;
  lastSeenAt: number | null;
}

/**
 * Map a server observation to the tri-state model. Relays older than 0.6.1 and
 * the 0.6.0 client only carry `online`, so a missing status degrades to
 * `online`/`offline` instead of surprising the UI with a fourth state.
 */
export function presenceStatusOf(
  online: boolean,
  status?: PresenceStatus | string | null,
): PresenceStatus {
  if (status === "online" || status === "away" || status === "offline") return status;
  return online ? "online" : "offline";
}

export interface PresenceState extends PeerPresence {
  status: PresenceStatus;
}

/** What the UI should render for a direct chat row (fallback to `online`). */
export function chatPresenceStatus(chat: {
  peer_online: boolean;
  peer_presence_status?: PresenceStatus | null;
}): PresenceStatus {
  return presenceStatusOf(chat.peer_online, chat.peer_presence_status);
}

/**
 * Merge `online` + `last_seen_at` + the additive tri-state value in one step,
 * applying the same “newer timestamp wins” rule as [`mergePeerPresence`].
 * A stale snapshot also keeps the previously stored status.
 */
export function mergePeerPresenceState(
  previous: { online: boolean; status?: PresenceStatus | null; lastSeenAt: number | null } |
    undefined,
  online: boolean,
  lastSeenAt: number | null,
  status?: PresenceStatus | string | null,
): PresenceState {
  const merged = mergePeerPresence(
    previous ? { online: previous.online, lastSeenAt: previous.lastSeenAt } : undefined,
    online,
    lastSeenAt,
  );
  const prevSeen = previous?.lastSeenAt ?? 0;
  const nextSeen = lastSeenAt ?? 0;
  const stale = nextSeen > 0 && nextSeen < prevSeen;
  const mergedStatus = stale
    ? presenceStatusOf(previous?.online ?? merged.online, previous?.status)
    : presenceStatusOf(merged.online, status);
  return { ...merged, status: mergedStatus };
}

/**
 * Merge one server presence observation into the stored one.
 *
 * Older timestamps never change `online`; `last_seen_at` is monotonic. A zero /
 * missing timestamp carries no ordering information, so the explicit flag is
 * applied as-is.
 */
export function mergePeerPresence(
  previous: PeerPresence | undefined,
  online: boolean,
  lastSeenAt: number | null,
): PeerPresence {
  const prevSeen = previous?.lastSeenAt ?? 0;
  const nextSeen = lastSeenAt ?? 0;
  const stale = nextSeen > 0 && nextSeen < prevSeen;
  return {
    online: stale ? (previous?.online ?? false) : online,
    lastSeenAt: Math.max(prevSeen, nextSeen) || null,
  };
}
