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

function track(kind) {
  return { kind, id: kind, readyState: 'live', stop() { this.readyState = 'ended'; } };
}
class Stream {
  constructor(tracks = []) { this.tracks = tracks; }
  getTracks() { return this.tracks; }
  getAudioTracks() { return this.tracks.filter(t => t.kind === 'audio'); }
  getVideoTracks() { return this.tracks.filter(t => t.kind === 'video'); }
  addTrack(t) { this.tracks.push(t); }
  removeTrack(t) { this.tracks = this.tracks.filter(x => x !== t); }
}
class Peer {
  signalingState = 'stable';
  slots = [];
  getTransceivers() { return this.slots; }
  addTrack(t) { this.addTransceiver(t.kind, { direction: 'sendrecv' }).sender.track = t; }
  addTransceiver(kind, { direction }) {
    const slot = { direction, receiver: { track: track(kind) },
      sender: { track: null, async replaceTrack(t) { this.track = t; } } };
    this.slots.push(slot);
    return slot;
  }
  createOffer() { return { type: 'offer', sdp: 'v=0\r\nm=audio 9 RTP\r\n' + (this.slots.length > 1 ? 'm=video 9 RTP\r\n' : '') }; }
  createAnswer() { return { ...this.createOffer(), type: 'answer' }; }
  setLocalDescription({ type }) {
    this.signalingState = type === 'offer' ? 'have-local-offer' : 'stable';
    if (type === 'answer') this.connect();
  }
  setRemoteDescription({ type, sdp }) {
    if (sdp.includes('m=video') && this.slots.length === 1) this.addTransceiver('video', { direction: 'recvonly' });
    this.signalingState = type === 'offer' ? 'have-remote-offer' : 'stable';
    if (type === 'answer') this.connect();
  }
  connect() {
    for (const slot of this.slots) {
      slot.currentDirection = slot.direction;
      this.ontrack({ streams: [], track: slot.receiver.track });
    }
  }
}

test('camera before the first peer connection explains setup and skips capture', async () => {
  const errors = [], captures = [];
  const { WebRtcCall } = load('services/webrtcCall', {
    captureMedia: options => captures.push(options),
  }, { window: { setTimeout, clearTimeout }, MediaStream: Stream });
  const call = new WebRtcCall({ myId: 'a', kind: 'audio', callId: 'room', iceServers: [],
    initialCapture: Promise.resolve(new Stream([track('audio')])),
    handlers: { onChange() {}, onSignal() {}, onMediaState() {}, onError: message => errors.push(message) } });
  await call.start();
  await call.setVideoEnabled(true);
  assert.match(errors[0], /соединение ещё устанавливается/i);
  assert.equal(captures.length, 0);
});

async function audioPair(legacy = false) {
  async function endpoint(myId, other) {
    const p = { signals: [], errors: [], captures: [], mic: track('audio') };
    const { WebRtcCall } = load('services/webrtcCall', {
      async captureMedia(options) {
        p.captures.push(options);
        if (p.deny) throw new DOMException('Denied', 'NotAllowedError');
        p.camera = track('video');
        return new Stream([p.camera]);
      }, isAccessError: () => true,
    }, { window: { setTimeout, clearTimeout }, MediaStream: Stream, RTCPeerConnection: Peer });
    p.call = new WebRtcCall({ myId, kind: 'audio', callId: 'room', iceServers: [],
      initialCapture: Promise.resolve(new Stream([p.mic])), handlers: {
        onChange: snapshot => p.view = snapshot, onError: message => p.errors.push(message),
        onSignal: (_, signal) => p.signals.push(signal), onMediaState: flags => p.flags = flags,
      } });
    await p.call.start();
    await p.call.ensurePeer(other, myId < other);
    return p;
  }
  const a = await endpoint('a', 'b'), b = await endpoint('b', 'a');
  for (const signal of a.signals.splice(0)) await b.call.handleSignal('a', signal);
  for (const signal of b.signals.splice(0)) {
    // A legacy client can accept a video m-line for screen sharing.
    if (legacy && signal.type === 'answer') signal.data.sdp = signal.data.sdp.replace(/^a=x-svyaz-camera:1\r\n/m, '');
    await a.call.handleSignal('b', signal);
  }
  return [a, b];
}

test('audio camera on/off keeps remote audio and never opens the other camera', async () => {
  const [a, b] = await audioPair();
  const remote = b.view.peers[0].stream;
  for (const enabled of [true, false, true, false]) {
    await a.call.setVideoEnabled(enabled);
    assert.equal(a.flags.camera_on, enabled);
    assert.equal(a.camera.readyState, enabled ? 'live' : 'ended');
    assert.equal(a.view.localStream.getVideoTracks().length, Number(enabled));
    for (const signal of a.signals.splice(0)) await b.call.handleSignal('a', signal);
    assert.equal(b.view.peers[0].videoEnabled, enabled);
    assert.equal(b.view.peers[0].stream, remote);
    assert.equal(b.view.peers[0].hasVideo, true);
    assert.equal(b.captures.length, 0);
    assert.equal(a.mic.readyState, 'live');
  }
  assert.ok(a.captures.every(c => c.audio === false));
});

test('simultaneous camera upgrades reuse negotiated slots without glare', async () => {
  const pair = await audioPair();
  await Promise.all(pair.map(p => p.call.setVideoEnabled(true)));
  for (const p of pair) {
    assert.equal(p.view.videoEnabled, true);
    assert.deepEqual(p.signals.map(s => s.type), ['media_state']);
  }
});

test('camera unplugged during a call restores audio layout and allows retry', async () => {
  const [a] = await audioPair();
  await a.call.setVideoDevice('preferred');
  assert.equal(a.captures.length, 0);
  await a.call.setVideoEnabled(true);
  a.camera.readyState = 'ended';
  a.camera.onended?.();
  assert.equal(a.flags.camera_on, false);
  assert.equal(a.view.localStream.getVideoTracks().length, 0);
  assert.equal(a.mic.readyState, 'live');
  assert.match(a.errors[0], /камер/i);
  await a.call.setVideoEnabled(true);
  assert.equal(a.flags.camera_on, true);
});

test('permission denial and legacy answers preserve audio and explain failure', async () => {
  for (const legacy of [false, true]) {
    const [a] = await audioPair(legacy);
    a.deny = true;
    await a.call.setVideoEnabled(true);
    assert.equal(a.captures.length, Number(!legacy));
    assert.match(a.errors[0], /камер|видео/i);
    assert.equal(a.view.videoEnabled, false);
    assert.equal(a.mic.readyState, 'live');
  }
});
