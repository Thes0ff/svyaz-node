import assert from "node:assert/strict";
import test from "node:test";

import { createCallEndDeduper, createCallSessionId } from "../src/callEnd.ts";
import { playCallSignal } from "../src/audio.ts";

test("deduplicates end notifications for the same call id", () => {
  const ended = createCallEndDeduper();
  assert.equal(ended.claim("call-1"), true);
  assert.equal(ended.claim("call-1"), false);
  assert.equal(ended.claim("call-2"), true);
});

test("does not claim empty call ids", () => {
  const ended = createCallEndDeduper();
  assert.equal(ended.claim(""), false);
  assert.equal(ended.claim("call-1"), true);
});

test("bounds remembered ids without allowing an immediate duplicate", () => {
  const ended = createCallEndDeduper(2);
  ended.claim("call-1");
  ended.claim("call-2");
  ended.claim("call-3");
  assert.equal(ended.claim("call-3"), false);
  assert.equal(ended.claim("call-1"), true);
});

test("plays distinct ended and dropped call signals through Web Audio", () => {
  const started = [];
  const stopped = [];
  const frequencies = [];
  const gain = {
    gain: {
      setValueAtTime() {},
      exponentialRampToValueAtTime() {},
      cancelScheduledValues() {},
    },
    connect() {},
    disconnect() {},
  };
  globalThis.window = {
    AudioContext: class {
      currentTime = 1;
      destination = {};
      resume() { return Promise.resolve(); }
      createGain() { return gain; }
      createOscillator() {
        return {
          type: "",
          frequency: { setValueAtTime(value) { frequencies.push(value); } },
          connect() {},
          start(at) { started.push(at); },
          stop(at) { stopped.push(at); },
        };
      }
    },
    setTimeout() { return 1; },
  };
  playCallSignal("ended");
  const ended = [...frequencies];
  playCallSignal("dropped");
  const dropped = frequencies.slice(ended.length);
  assert.equal(ended.length, 2);
  assert.equal(dropped.length, 2);
  assert.notDeepEqual(ended, dropped);
  assert.equal(started.length, 4);
  assert.equal(stopped.length, 4);
  delete globalThis.window;
});

test("SFU session ids distinguish generations of the same chat", () => {
  assert.equal(createCallSessionId("chat-1", 3), "chat-1:3");
  assert.notEqual(createCallSessionId("chat-1", 3), createCallSessionId("chat-1", 4));
});
