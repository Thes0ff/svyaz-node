import * as i18n from "../src/i18n.ts";
import * as callEnd from "../src/callEnd.ts";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";

function load(path, mocks, globals = {}) {
  const source = readFileSync(new URL(`../src/${path}.ts`, import.meta.url), "utf8");
  const js = ts.transpile(source, { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 });
  const exports = {};
  new Function("exports", "require", ...Object.keys(globals), js)(exports, id => id.endsWith("/i18n.ts") ? i18n : mocks, ...Object.values(globals));
  return exports;
}

test("wave4b_last_put_web", async () => {
  const { WebEngine } = load("web/engine", { ApiFailure: Error, blake3Hex: async () => "hash" });
  const controller = new AbortController();
  let published = false;
  let signal;
  const engine = {
    uploads: new Map(),
    emitUploadFull() {},
    api: {
      get: async () => ({ chunks: [], completed: false }),
      putBytes: async (...args) => { signal = args[3]; controller.abort(); },
      post: async () => { published = true; },
    },
  };
  const record = { upload_id: "u", container: new Blob(["x"]), ranges: [{ start: 0, end: 1 }] };
  await assert.rejects(WebEngine.prototype.uploadChunked.call(engine, record, controller.signal));
  assert.equal(published, false);
  assert.equal(signal, controller.signal);
});

function hooks() {
  const refs = [], effects = [];
  return {
    refs, effects, ...callEnd, playCallSignal() {}, unlockCallSounds() {},
    useRef(current) { const ref = { current }; refs.push(ref); return ref; },
    useState: value => [value, () => {}], useCallback: fn => fn,
    useEffect: (fn, deps) => effects.push({ fn, deps }),
    invoke: async () => null, stopRingtone() {}, cancelCallNotification() {},
  };
}

test("wave4b_call_cleanup", () => {
  const mock = hooks();
  const { useCall } = load("hooks/useCall", mock);
  useCall({ id: "alice" }, true);
  const effect = mock.effects.find(({ fn }) => fn.toString().includes("get_active_call"));
  assert.ok(effect.deps.includes("alice"));
  const dispose = effect.fn();
  let stops = 0;
  const [call, , , rtc] = mock.refs;
  call.current = { call_id: "c" };
  rtc.current = { stop() { stops++; } };
  dispose();
  assert.equal(stops, 1);
  assert.equal(rtc.current, null);
  assert.equal(call.current, null);
});

test('terminal call events play once per current id and respect notification settings', async () => {
  for (const enabled of [true, false]) {
    const mock = hooks();
    const sounds = [];
    let receive;
    mock.listen = async (_, callback) => { receive = payload => callback({payload}); return () => {}; };
    mock.playCallSignal = kind => sounds.push(kind);
    const { useCall } = load('hooks/useCall', mock);
    const ctl = useCall({ id: 'alice' }, enabled);
    const cleanup = mock.effects.find(({fn}) => fn.toString().includes('call_ended')).fn();
    const end = (id, reason) => receive({type:'call_ended', data:{call_id:id, reason}});
    end('idle', 'timeout');
    assert.deepEqual(sounds, []);
    const [call] = mock.refs;
    call.current = {call_id:'1', participants:[]};
    const leaving = ctl.hangup();
    end('1', 'left');
    end('1', 'timeout');
    await leaving;
    call.current = {call_id:'2', participants:[]};
    end('1', 'left');
    end('2', 'timeout');
    end('2', 'left');
    call.current = {call_id:'3', participants:[]};
    receive({type:'connection', data:{online:false}});
    receive({type:'connection', data:{online:false}});
    end('3', 'ended');
    assert.deepEqual(sounds, enabled ? ['ended','dropped','dropped'] : []);
    cleanup();
  }
});

test('SFU rejoin starts a fresh sound session; ICE, WS and leave cannot double-play', async () => {
  const sounds = [];
  let pc, receive, timeout;
  class Stream { getTracks() { return []; } getAudioTracks() { return []; } }
  const mock = {
    ...hooks(), createSdpQueue: () => ({}), createGroupCallRegistry: () => new Map(),
    captureMedia: async () => new Stream(), isTauri: () => false, selectCallTransport: () => 'webrtc',
    invoke: async () => ({}), mergeIceServers: () => [], resolveIceServers: () => [], normalizeIceServers: () => [],
    listen: async (_, callback) => { receive = payload => callback({payload}); return () => {}; },
    playCallSignal: kind => sounds.push(kind),
  };
  const { useGroupCall } = load('hooks/useGroupCall', mock, {
    MediaStream: Stream, RTCPeerConnection: class { constructor() { pc = this; } close() {} },
    window: { confirm: () => true, setTimeout(fn) { timeout = fn; return 1; }, clearTimeout() {} },
  });
  const group = useGroupCall('alice');
  const cleanup = mock.effects.find(({fn}) => fn.toString().includes('group_call_ended')).fn();
  await group.join('room');
  pc.connectionState = 'failed';
  pc.onconnectionstatechange();
  receive({type:'connection', data:{online:false}});
  await group.leave();
  assert.deepEqual(sounds, ['dropped']);
  await group.join('room');
  const late = timeout;
  receive({type:'group_call_ended', data:{chat_id:'room'}});
  await group.join('room');
  late();
  timeout();
  await group.leave();
  assert.deepEqual(sounds, ['dropped', 'ended', 'dropped']);
  cleanup();
});

test("wave4b_late_microphone", async () => {
  const calls = [];
  let grant, stops = 0;
  const navigator = { mediaDevices: { getUserMedia: () => new Promise(resolve => { grant = resolve; }) } };
  const mock = {
    captureMedia: navigator.mediaDevices.getUserMedia,
    ...hooks(), createSdpQueue: () => ({}), createGroupCallRegistry: () => new Map(),
    unlockAudioPlayback() {}, isTauri: () => false, selectCallTransport: () => "webrtc",
    invoke: async cmd => { calls.push(cmd); return {}; },
    parseManualIce: () => [], mergeIceServers: () => [], resolveIceServers: () => [], normalizeIceServers: () => [],
  };
  const { useGroupCall } = load("hooks/useGroupCall", mock, { navigator, window: { confirm: () => true } });
  const group = useGroupCall("alice");
  const joining = group.join("room");
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(grant);
  const state = mock.refs.find(ref => ref.current === "idle");
  if (state) state.current = "joining";
  await group.leave();
  grant({ getTracks: () => [{ stop() { stops++; } }] });
  await joining;
  assert.equal(stops, 1);
  assert.ok(!calls.includes("group_call_join"));
});

test("call click starts capture synchronously, with one owner even after cancellation", async () => {
  let stops = 0;
  const requests = [];
  const stream = { getTracks: () => [{ stop() { stops++; } }] };
  const { beginCallCapture } = load("services/webrtcCall", {
    captureMedia(constraints) { requests.push(constraints); return Promise.resolve(stream); },
  }, { window: { setTimeout, clearTimeout } });
  const first = beginCallCapture("room", "video");
  assert.ok(requests[0].audio && requests[0].video);
  assert.equal(first.take("other", "video"), undefined);
  assert.equal(first.take("room", "audio"), undefined);
  assert.equal(await first.take("room", "video"), stream);
  first.dispose();
  assert.equal(stops, 0);
  const cancelled = beginCallCapture("room", "audio");
  assert.equal(requests[1].video, false);
  cancelled.dispose();
  cancelled.dispose();
  await Promise.resolve();
  assert.equal(stops, 1);
  assert.equal(cancelled.take("room", "audio"), undefined);
});
