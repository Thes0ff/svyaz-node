import test from 'node:test';
import assert from 'node:assert/strict';
import { clampVolume, volumeKey, readVolume, saveVolume, supportsBoost, playPeer } from '../src/peerVolume.ts';

test('volume limits, invalid input and reset', () => {
  assert.deepEqual([-1, 0, 80, 175, 300, NaN].map(clampVolume), [0, 0, 80, 175, 200, 100]);
  const data = new Map();
  const storage = { getItem: k => data.get(k) ?? null, setItem: (k,v) => data.set(k,v), removeItem: k => data.delete(k) };
  const key = volumeKey('https://NODE.test:443/setup?token=secret', 'a');
  assert.equal(key, volumeKey('https://node.test', 'a'));
  assert.ok(!key.includes('secret'));
  assert.equal(readVolume(storage, key), 100);
  saveVolume(storage, key, 220);
  assert.equal(readVolume(storage, key), 200);
  assert.equal(readVolume(storage, volumeKey('https://other.test','a')), 100);
  assert.equal(readVolume(storage, volumeKey('https://node.test','b')), 100);
  saveVolume(storage, key, 0);
  assert.equal(readVolume(storage, key), 0);
  saveVolume(storage, key, 100);
  assert.equal(data.size, 0);
  assert.equal(readVolume(storage, key), 100);
});

test('WebKit and iOS use element fallback; Chromium WebViews allow boost', () => {
  assert.equal(supportsBoost('AppleWebKit/605.1 Version/18 Safari/605.1'), false);
  assert.equal(supportsBoost('iPhone AppleWebKit/605.1 CriOS/130'), false);
  assert.equal(supportsBoost('AppleWebKit/537.36 Chrome/130 Safari/537.36 Edg/130'), true);
  assert.equal(supportsBoost('Android wv AppleWebKit/537.36 Chrome/127 Mobile Safari/537.36'), true);
});

test('WebRTC stays audible until PCM arrives, uses one route and falls back on interruption', () => {
  let probe, context, running = false, pcm = 0, failures = 0;
  const el = { play: async () => {}, pause() {} };
  class Context {
    state = 'running';
    constructor() { context = this; }
    createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
    createAnalyser() { return { fftSize: 32, getFloatTimeDomainData: data => { data[0] = pcm; } }; }
    createGain() {
      return { gain: {}, connect() { assert.ok(el.muted); running = true; }, disconnect() { running = false; } };
    }
    async resume() {}
    async close() {}
  }
  const stream = new EventTarget();
  stream.getAudioTracks = () => [{ readyState: 'live' }];
  globalThis.window = { AudioContext: Context, setInterval: fn => { probe = fn; }, clearInterval() {} };
  globalThis.AudioContext = Context;
  globalThis.MediaStream = class {};
  try {
    const player = playPeer(el, stream, '', () => failures++);
    player.set(200);
    probe();
    assert.equal(running, false);
    assert.equal(el.muted, false);
    pcm = .25;
    probe();
    assert.ok(running && el.muted);
    context.state = 'suspended';
    context.onstatechange();
    assert.equal(failures, 1);
    assert.ok(!running && !el.muted);
    player.set(0);
    assert.ok(el.muted);
    player.set(50);
    assert.equal(el.volume, .5);
    player.close();
    assert.equal(el.srcObject, null);
  } finally {
    delete globalThis.window;
    delete globalThis.AudioContext;
    delete globalThis.MediaStream;
  }
});
