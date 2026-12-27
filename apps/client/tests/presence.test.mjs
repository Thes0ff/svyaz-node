import { russianSource } from './localizedSource.mjs';
// Presence regression tests.
//
// The chat header used to fall back to “был(а) в сети … назад” while the peer
// was actively typing/sending: a stale `list_chats` snapshot overwrote the live
// WebSocket presence, and the sidebar rendered a second connection dot next to
// the avatar badge. These pin the merge rule and the sidebar markup.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  chatPresenceStatus,
  mergePeerPresence,
  mergePeerPresenceState,
  presenceStatusOf,
} from "../src/presence.ts";

const client = join(dirname(fileURLToPath(import.meta.url)), "..");

test("fresh presence replaces the stored value", () => {
  assert.deepEqual(mergePeerPresence(undefined, true, 100), { online: true, lastSeenAt: 100 });
  assert.deepEqual(mergePeerPresence({ online: true, lastSeenAt: 100 }, false, 200), {
    online: false,
    lastSeenAt: 200,
  });
});

test("a stale list_chats snapshot cannot resurrect an old presence", () => {
  // Live WS event: the peer went offline at t=200. A list_chats response
  // generated at t=100 still claims they are online, and must lose.
  const live = { online: false, lastSeenAt: 200 };
  assert.deepEqual(mergePeerPresence(live, true, 100), live);
  // Symmetrically, an older "offline" cannot undo a newer "online".
  assert.deepEqual(mergePeerPresence({ online: true, lastSeenAt: 300 }, false, 250), {
    online: true,
    lastSeenAt: 300,
  });
});

test("missing timestamps keep the explicit flag and a monotonic clock", () => {
  assert.deepEqual(mergePeerPresence({ online: true, lastSeenAt: 500 }, false, 0), {
    online: false,
    lastSeenAt: 500,
  });
  assert.deepEqual(mergePeerPresence(undefined, false, null), {
    online: false,
    lastSeenAt: null,
  });
});

test("the sidebar keeps exactly one connection indicator", () => {
  const sidebar = russianSource(readFileSync(join(client, "src/components/Sidebar.tsx"), "utf8"));
  assert.match(sidebar, /profile-presence/, "the avatar-corner badge stays");
  assert.doesNotMatch(sidebar, /conn-dot/, "no second dot before the status text");

  const css = readFileSync(join(client, "src/styles.css"), "utf8");
  assert.doesNotMatch(css, /\.conn-dot/, "the duplicate dot styles are gone");
  // The label itself stays calm/muted; colour lives on the avatar badge only.
  assert.match(
    css,
    /\.conn-state\.online,\s*\.conn-state\.connecting,\s*\.conn-state\.offline\s*\{\s*color: var\(--muted\);/,
    "the status text is muted in every state",
  );
});

// -- Онлайн / АФК / Оффлайн ------------------------------------------------

test("a 0.6.0 relay without presence_status degrades to online/offline", () => {
  assert.equal(presenceStatusOf(true), "online");
  assert.equal(presenceStatusOf(false), "offline");
  assert.equal(presenceStatusOf(false, null), "offline");
  assert.equal(presenceStatusOf(true, "away"), "away");
  assert.equal(presenceStatusOf(true, "online"), "online");
  assert.equal(presenceStatusOf(false, "offline"), "offline");
  // A hostile/garbled value must not leak into the UI as a fourth state.
  assert.equal(presenceStatusOf(true, "busy"), "online");
});

test("away keeps peer_online true so 0.6.0 clients still draw a dot", () => {
  const merged = mergePeerPresenceState(undefined, true, 100, "away");
  assert.deepEqual(merged, { online: true, lastSeenAt: 100, status: "away" });
  assert.equal(chatPresenceStatus({ peer_online: true, peer_presence_status: "away" }), "away");
  // A chat row persisted before 0.6.1 has no status column at all.
  assert.equal(chatPresenceStatus({ peer_online: true }), "online");
  assert.equal(chatPresenceStatus({ peer_online: false }), "offline");
});

test("a stale snapshot cannot flip online to away or back", () => {
  const live = { online: true, status: "away", lastSeenAt: 300 };
  // list_chats answered at t=100 with “online” and lands after the live frame.
  assert.deepEqual(mergePeerPresenceState(live, true, 100, "online"), live);
  // And an old “away” cannot undo a newer “online”.
  assert.deepEqual(
    mergePeerPresenceState({ online: true, status: "online", lastSeenAt: 400 }, true, 300, "away"),
    { online: true, lastSeenAt: 400, status: "online" },
  );
});

test("the UI renders a green, an orange and a hidden dot", () => {
  const sidebar = russianSource(readFileSync(join(client, "src/components/Sidebar.tsx"), "utf8"));
  assert.match(
    sidebar,
    /peerStatus !== "offline"/,
    "offline peers get no dot at all",
  );
  assert.match(sidebar, /peerStatus === "away" \? "away" : ""/, "away uses the orange dot");

  const chatView = russianSource(readFileSync(join(client, "src/components/ChatView.tsx"), "utf8"));
  assert.match(chatView, /subtitle = "в сети"/, "online subtitle");
  assert.match(chatView, /subtitle = "нет на месте"/, "away subtitle");
  assert.match(chatView, /subtitle = formatLastSeen\(chat\.peer_last_seen_at\)/, "offline subtitle");

  const css = readFileSync(join(client, "src/styles.css"), "utf8");
  assert.match(css, /--status-away: #f59e0b;/, "the away token is orange");
  assert.match(css, /\.online-dot\.away\s*\{[^}]*var\(--status-away\)/, "orange dot rule");
  assert.match(css, /\.chat-subtitle\.presence-away\s*\{[^}]*var\(--status-away\)/);
});
