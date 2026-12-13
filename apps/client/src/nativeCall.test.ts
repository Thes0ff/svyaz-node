// Native audio plane rules (stage 3Б-2б).
//
// `selectCallTransport` is the single decision that keeps the Rust media plane
// away from video, screen sharing, the browser and the legacy mesh. The event
// gate is just as important: Rust can emit candidates before the
// `native_call_start` promise resolves, and a late event from a previous call
// must never leak into the next one. Both are DOM-free, so Node covers them.

import assert from "node:assert/strict";
import test from "node:test";

import {
  createNativeEventGate,
  selectCallTransport,
  toNativeIceServers,
  type CallTransportChoice,
  type NativeCallEvent,
} from "./nativeCall.ts";

function choice(overrides: Partial<CallTransportChoice> = {}): CallTransportChoice {
  return {
    isTauri: true,
    nativeEnabled: true,
    isVideo: false,
    isScreenShare: false,
    isGroupSfu: false,
    isLegacyMesh: false,
    ...overrides,
  };
}

test("native audio 1-on-1 in Tauri uses the native plane", () => {
  assert.equal(selectCallTransport(choice()), "native");
});

test("group SFU audio in Tauri uses the native plane", () => {
  assert.equal(selectCallTransport(choice({ isGroupSfu: true })), "native");
});

test("browser and PWA always stay on WebRTC", () => {
  assert.equal(selectCallTransport(choice({ isTauri: false })), "webrtc");
});

test("the switch off keeps WebRTC", () => {
  assert.equal(selectCallTransport(choice({ nativeEnabled: false })), "webrtc");
});

test("video calls stay on WebRTC", () => {
  assert.equal(selectCallTransport(choice({ isVideo: true })), "webrtc");
});

test("screen sharing stays on WebRTC", () => {
  assert.equal(selectCallTransport(choice({ isScreenShare: true })), "webrtc");
});

test("legacy mesh stays on WebRTC", () => {
  assert.equal(selectCallTransport(choice({ isLegacyMesh: true })), "webrtc");
});

test("every WebRTC-only condition wins over the native switch", () => {
  for (const overrides of [
    { isVideo: true },
    { isScreenShare: true },
    { isLegacyMesh: true },
    { isTauri: false },
    { nativeEnabled: false },
  ]) {
    assert.equal(selectCallTransport(choice(overrides)), "webrtc");
  }
});

function sdpEvent(sessionId: number, sdp: string): NativeCallEvent {
  return { type: "local_sdp", session_id: sessionId, kind: "offer", sdp };
}

function iceEvent(sessionId: number, candidate: string): NativeCallEvent {
  return { type: "local_ice", session_id: sessionId, candidate };
}

test("events pushed before start resolves are buffered and then flushed", () => {
  const seen: NativeCallEvent[] = [];
  const gate = createNativeEventGate((event) => seen.push(event));
  // Rust starts str0m and emits host candidates before the command returns.
  gate.push(iceEvent(7, "candidate-a"));
  gate.push(sdpEvent(7, "v=0"));
  assert.equal(seen.length, 0, "nothing is delivered before the id is known");
  assert.equal(gate.sessionId(), null);

  gate.activate(7);
  assert.equal(gate.sessionId(), 7);
  assert.deepEqual(
    seen.map((event) => event.type),
    ["local_ice", "local_sdp"],
  );
  assert.deepEqual(
    seen.map((event) => event.session_id),
    [7, 7],
  );
});

test("buffered events from an older session are dropped on activate", () => {
  const seen: NativeCallEvent[] = [];
  const gate = createNativeEventGate((event) => seen.push(event));
  gate.push(iceEvent(1, "stale"));
  gate.push(iceEvent(2, "fresh"));
  gate.activate(2);
  assert.deepEqual(
    seen.map((event) => (event as { candidate: string }).candidate),
    ["fresh"],
  );
});

test("events of a stopped session never reach the next call", () => {
  const seen: NativeCallEvent[] = [];
  const gate = createNativeEventGate((event) => seen.push(event));
  gate.activate(1);
  gate.push(iceEvent(1, "first"));
  gate.push(iceEvent(2, "second-call"));
  gate.push(iceEvent(1, "late-first"));
  assert.deepEqual(
    seen.map((event) => (event as { candidate: string }).candidate),
    ["first", "late-first"],
  );
});

test("activating a new session forwards only the new id", () => {
  const seen: NativeCallEvent[] = [];
  const gate = createNativeEventGate((event) => seen.push(event));
  gate.activate(1);
  gate.push(iceEvent(1, "one"));
  gate.activate(2);
  gate.push(iceEvent(1, "old"));
  gate.push(iceEvent(2, "two"));
  assert.deepEqual(
    seen.map((event) => (event as { candidate: string }).candidate),
    ["one", "two"],
  );
});

test("ICE servers keep the single-string form and drop empty entries", () => {
  const servers = toNativeIceServers([
    { urls: "stun:stun.example.org:3478" },
    { urls: ["turn:a.example.org:3478", " ", "turn:b.example.org:3478"], username: "u", credential: "c" },
    { urls: "" },
  ]);
  assert.deepEqual(servers, [
    { urls: "stun:stun.example.org:3478", username: null, credential: null },
    {
      urls: ["turn:a.example.org:3478", "turn:b.example.org:3478"],
      username: "u",
      credential: "c",
    },
  ]);
});
