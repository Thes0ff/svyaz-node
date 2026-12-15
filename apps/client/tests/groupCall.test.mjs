// Rules behind the group-call UI.
//
// `src/groupCall.ts` is DOM-free on purpose: eligibility, plurals, SDP slot
// mapping, ICE normalisation and the participant registry are decided here and
// covered by Node, so the browser layer (`useGroupCall`) only has to move
// media around. Anything asserted below is a contract the overlay and the
// header rely on.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import {
  callBlockedReason,
  createGroupCallRegistry,
  createSdpQueue,
  groupCallBannerText,
  groupCallCollapsedText,
  groupCallHeaderVisible,
  isGroupCallEligible,
  mergeParticipants,
  normalizeIceServers,
  participantsWord,
  parseOfferSlots,
  participantForStream,
  peerIdFromStreamId,
  resolveIceServers,
  slotTransceiverIndex,
  sortParticipants,
} from "../src/groupCall.ts";

function participant(overrides) {
  return {
    peer_id: 1,
    user_id: "u1",
    device_id: "d1",
    display_name: "Анна",
    muted: false,
    camera_on: false,
    screen_sharing: false,
    audio_level: 0,
    ...overrides,
  };
}

test("only a real group may host a group call", () => {
  assert.equal(isGroupCallEligible({ kind: "group" }), true);
  assert.equal(isGroupCallEligible({ kind: "group", is_official: false }), true);
  assert.equal(isGroupCallEligible({ kind: "group", is_official: true }), false);
  assert.equal(isGroupCallEligible({ kind: "group", is_channel: false }), true);
  // Channels are groups on the wire, but the server refuses SFU calls there.
  assert.equal(isGroupCallEligible({ kind: "group", is_channel: true }), false);
  assert.equal(
    isGroupCallEligible({ kind: "group", is_channel: true, is_official: false }),
    false,
  );
  assert.equal(isGroupCallEligible({ kind: "direct" }), false);
  assert.equal(isGroupCallEligible({ kind: "saved" }), false);
});

test("the header button is hidden in the official channel, in Saved and mid-call", () => {
  const group = { kind: "group", is_official: false, is_channel: false };
  assert.equal(groupCallHeaderVisible(group, "idle"), true);
  assert.equal(groupCallHeaderVisible(group, "joining"), false);
  assert.equal(groupCallHeaderVisible(group, "active"), false);
  assert.equal(groupCallHeaderVisible({ kind: "group", is_official: true }, "idle"), false);
  assert.equal(
    groupCallHeaderVisible({ kind: "group", is_channel: true, is_official: false }, "idle"),
    false,
  );
  assert.equal(groupCallHeaderVisible({ kind: "saved" }, "idle"), false);
  assert.equal(groupCallHeaderVisible({ kind: "direct" }, "idle"), false);
});

test("Russian plurals for the participant count", () => {
  assert.equal(participantsWord(0), "участников");
  assert.equal(participantsWord(1), "участник");
  assert.equal(participantsWord(2), "участника");
  assert.equal(participantsWord(4), "участника");
  assert.equal(participantsWord(5), "участников");
  assert.equal(participantsWord(11), "участников");
  assert.equal(participantsWord(12), "участников");
  assert.equal(participantsWord(14), "участников");
  assert.equal(participantsWord(21), "участник");
  assert.equal(participantsWord(22), "участника");
  assert.equal(participantsWord(25), "участников");
  assert.equal(participantsWord(101), "участник");
});

test("banner and collapsed labels", () => {
  assert.equal(groupCallBannerText(1), "Звонок · 1 участник");
  assert.equal(groupCallBannerText(3), "Звонок · 3 участника");
  assert.equal(groupCallBannerText(5), "Звонок · 5 участников");
  assert.equal(groupCallCollapsedText(2), "Вы в звонке · 2");
});

test("a stale snapshot never wipes the participant list", () => {
  const before = [participant({ peer_id: 7 })];
  assert.equal(mergeParticipants(before, []), before);
  const next = [participant({ peer_id: 8, display_name: "Борис" })];
  assert.equal(mergeParticipants(before, next), next);
});

test("forwarded streams are recognised by their `svyaz-<peer_id>` label", () => {
  assert.equal(peerIdFromStreamId("svyaz-42"), 42);
  assert.equal(peerIdFromStreamId("svyaz-0"), null);
  assert.equal(peerIdFromStreamId("svyaz-"), null);
  assert.equal(peerIdFromStreamId("svyaz-abc"), null);
  assert.equal(peerIdFromStreamId("svyaz-1.5"), null);
  assert.equal(peerIdFromStreamId("audio"), null);
  assert.equal(peerIdFromStreamId(null), null);
  assert.equal(peerIdFromStreamId(undefined), null);
});

test("a track resolves back to its participant (and tolerates a missing one)", () => {
  const list = [participant({ peer_id: 3, display_name: "Анна" })];
  assert.equal(participantForStream(list, "svyaz-3").display_name, "Анна");
  assert.equal(participantForStream(list, "svyaz-4"), null);
  assert.equal(participantForStream(list, "svyaz"), null);
});

const OFFER = [
  "v=0",
  "o=- 1 1 IN IP4 127.0.0.1",
  "s=-",
  "t=0 0",
  "m=audio 9 UDP/TLS/RTP/SAVPF 111",
  "a=mid:0",
  "a=recvonly",
  "a=msid:svyaz audio",
  "m=video 9 UDP/TLS/RTP/SAVPF 96",
  "a=mid:1",
  "a=recvonly",
  "a=msid:svyaz camera",
  "m=video 9 UDP/TLS/RTP/SAVPF 97",
  "a=mid:2",
  "a=recvonly",
  "a=msid:svyaz screen",
].join("\r\n");

test("the offer's fixed receive slots are parsed in m-line order", () => {
  assert.deepEqual(parseOfferSlots(OFFER), ["audio", "camera", "screen"]);
  assert.deepEqual(parseOfferSlots(""), []);
});

test("an unknown m-line yields a null slot and keeps the order", () => {
  const sdp = [
    "v=0",
    "m=audio 9 UDP/TLS/RTP/SAVPF 111",
    "a=msid:whatever audio",
    "m=video 9 UDP/TLS/RTP/SAVPF 96",
    "a=msid:svyaz camera",
  ].join("\r\n");
  assert.deepEqual(parseOfferSlots(sdp), [null, "camera"]);
});

test("transceiver index follows the parsed slots with a positional fallback", () => {
  assert.equal(slotTransceiverIndex(["audio", "camera", "screen"], "camera"), 1);
  assert.equal(slotTransceiverIndex(["camera", "audio"], "audio"), 1);
  // Old/odd SDP without msid lines: the SFU order audio, camera, screen.
  assert.equal(slotTransceiverIndex([], "audio"), 0);
  assert.equal(slotTransceiverIndex([], "camera"), 1);
  assert.equal(slotTransceiverIndex([], "screen"), 2);
});

test("our own tile comes first, the rest by display name", () => {
  const list = [
    participant({ peer_id: 4, user_id: "u3", display_name: "Вера" }),
    participant({ peer_id: 2, user_id: "me", display_name: "Я" }),
    participant({ peer_id: 3, user_id: "u2", display_name: "Борис" }),
  ];
  assert.deepEqual(
    sortParticipants(list, "me").map((p) => p.peer_id),
    [2, 3, 4],
  );
  // No self in the room: alphabetical, stable on the peer id for ties.
  const twins = [
    participant({ peer_id: 9, display_name: "Анна" }),
    participant({ peer_id: 5, display_name: "Анна" }),
  ];
  assert.deepEqual(
    sortParticipants(twins, null).map((p) => p.peer_id),
    [5, 9],
  );
});

test("the server ICE list with HMAC credentials wins", () => {
  const fromServer = [
    {
      urls: ["stun:chat.example:3578"],
    },
    {
      urls: ["turn:chat.example:3578?transport=udp"],
      username: "1799999999:u1",
      credential: "c2VjcmV0",
    },
  ];
  const manual = [{ urls: "stun:example.org:3478" }];
  const resolved = resolveIceServers(fromServer, manual);
  assert.equal(resolved.length, 2);
  // A single URL keeps the string form older WebViews understand.
  assert.equal(resolved[0].urls, "stun:chat.example:3578");
  assert.equal(resolved[1].urls, "turn:chat.example:3578?transport=udp");
  assert.equal(resolved[1].username, "1799999999:u1");
  assert.equal(resolved[1].credential, "c2VjcmV0");
});

test("an empty or malformed relay list falls back to the manual servers", () => {
  const manual = [{ urls: "stun:example.org:3478" }];
  assert.equal(resolveIceServers([], manual), manual);
  assert.deepEqual(normalizeIceServers(null), []);
  // Entries without a usable URL are dropped instead of failing the call.
  assert.deepEqual(
    normalizeIceServers([
      { urls: [] },
      { urls: ["", "   "] },
      { urls: ["turn:a", "turn:b"] },
    ]),
    [{ urls: ["turn:a", "turn:b"], username: undefined, credential: undefined }],
  );
});

test("an SDP queue never interleaves two negotiations", async () => {
  const queue = createSdpQueue();
  const order = [];
  const slow = queue.run(async () => {
    await new Promise((resolve) => setTimeout(resolve, 15));
    order.push("first");
  });
  const fast = queue.run(async () => {
    order.push("second");
  });
  await Promise.all([slow, fast]);
  assert.deepEqual(order, ["first", "second"]);
});

test("a rejected task does not poison the queue", async () => {
  const queue = createSdpQueue();
  await assert.rejects(
    queue.run(async () => {
      throw new Error("boom");
    }),
    /boom/,
  );
  assert.equal(await queue.run(async () => "ok"), "ok");
});

test("the registry tracks rooms per chat and clears them", () => {
  const registry = createGroupCallRegistry();
  registry.set("a", [participant({ peer_id: 1 })]);
  registry.set("b", [participant({ peer_id: 2 }), participant({ peer_id: 3 })]);
  assert.equal(registry.count("a"), 1);
  assert.equal(registry.count("b"), 2);
  assert.equal(registry.count("c"), 0);
  assert.equal(registry.hasOther("a"), true);
  assert.equal(registry.hasOther("b"), true);
  assert.equal(registry.get("a").length, 1);
  assert.deepEqual(
    registry
      .entries()
      .map(([chatId]) => chatId)
      .sort(),
    ["a", "b"],
  );
  registry.clear("a");
  assert.equal(registry.get("a"), null);
  assert.equal(registry.hasOther("b"), false);
  registry.clearAll();
  assert.deepEqual(registry.entries(), []);
});

test("group call audio unlock uses a revocable Blob URL, never a data: URL", () => {
  const source = readFileSync(new URL("../src/hooks/useGroupCall.ts", import.meta.url), "utf8");
  assert.doesNotMatch(source, /data:audio\/wav/);
  assert.match(source, /new Blob\(/);
  assert.match(source, /URL\.createObjectURL/);
  assert.match(source, /URL\.revokeObjectURL/);
  assert.match(source, /clearChat/);
  const app = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
  assert.match(app, /isGroupCallEligible\(opened\)/);
  assert.match(app, /groupCallRef\.current\.clearChat\(chatId\)/);
});

test("1-on-1 and group calls block each other with a readable reason", () => {
  assert.equal(callBlockedReason(false, false), null);
  assert.equal(callBlockedReason(true, false), "Сначала завершите текущий звонок");
  assert.equal(callBlockedReason(false, true), "Вы уже участвуете в групповом звонке");
});
