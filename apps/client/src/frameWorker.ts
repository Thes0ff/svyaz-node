import { decryptFrame, encryptFrame, prepareFrameKey, ReplayWindow, type FrameKey } from './frameCrypto.ts';

interface FrameEventLike extends Event {
  transformer: {
    readable: ReadableStream;
    writable: WritableStream;
    options?: { slot?: string; direction?: 'send' | 'receive' };
    generateKeyFrame?: () => Promise<unknown>;
    sendKeyFrameRequest?: () => Promise<unknown>;
  };
}
const MAX_COUNTERS = 1n << 20n;
const KEY_LIFETIME_MS = 60 * 60 * 1000;
const UNKNOWN_KEY_LIMIT = 8;
const keys = new Map<string, FrameKey[]>();
const installedAt = new Map<string, number>();
const sendCounters = new Map<string, bigint>();
const replay = new Map<FrameKey, ReplayWindow>();
const rekeyRequested = new Set<string>();
const unknownKeyRuns = new Map<string, number>();
const unknownKeyFailed = new Set<string>();
const keyframes = new Set<() => void>();
let paused = true;
let closed = false;
let revision = 0;

function emit(type: 'error' | 'rekey', slot?: string) { self.postMessage({ type, slot }); }
function wipeKeys() {
  for (const list of keys.values()) for (const key of list) key.secret.fill(0);
  keys.clear(); installedAt.clear(); sendCounters.clear(); replay.clear();
  rekeyRequested.clear(); unknownKeyRuns.clear(); unknownKeyFailed.clear();
}

async function selfTest(): Promise<void> {
  const secret = new Uint8Array(32).fill(0x5a);
  const key: FrameKey = {
    slot: 'self:audio', secret, instance: 'self-test', epoch: 0, rosterHash: 'self-test',
    device: 'self-test', generation: 0, track: 'audio', codec: 'opus', keyId: '1',
  };
  const sample = new Uint8Array([0x08, 0x00]);
  const encrypted = await encryptFrame(key, sample, 0n);
  const decrypted = await decryptFrame(key, encrypted);
  secret.fill(0);
  if (decrypted.length !== sample.length || decrypted.some((byte, i) => byte !== sample[i])) {
    throw new Error('Frame worker crypto self-test failed');
  }
}

self.addEventListener('message', async (event: MessageEvent) => {
  const message = event.data;
  if (message?.type === 'ping') {
    self.postMessage({ type: 'pong' });
    if (!paused && !closed) {
      for (const [slot, list] of keys) {
        if (slot === 'self:audio' && keyExpired(list[0])) requestRekey(slot, list[0]);
      }
    }
  } else if (message?.type === 'selftest') {
    void selfTest().then(() => self.postMessage({ type: 'ready' }), () => self.postMessage({ type: 'error', id: 0 }));
  } else if (message?.type === 'install') {
    wipeKeys();
    try {
      await Promise.all((message.keys as FrameKey[]).map(prepareFrameKey));
      if (closed) return;
      for (const key of message.keys as FrameKey[]) {
        const list = keys.get(key.slot) ?? [];
        list.push(key);
        keys.set(key.slot, list);
        replay.set(key, new ReplayWindow());
        installedAt.set(`${key.slot}\0${key.keyId}`, Date.now());
      }
      self.postMessage({ type: 'ack', id: message.id });
    } catch {
      wipeKeys();
      self.postMessage({ type: 'error', id: message.id });
    }
  } else if (message?.type === 'pause') {
    paused = true;
    revision++;
  } else if (message?.type === 'resume') {
    paused = false;
    for (const request of keyframes) request();
  } else if (message?.type === 'close') {
    closed = true; paused = true; revision++; wipeKeys();
  }
});

function clearPrefixLength(codec: FrameKey['codec'], frame: Uint8Array): number {
  if (codec === 'opus') return 1;
  if (frame.length < 1) throw new Error('Empty VP8 frame');
  return (frame[0] & 1) === 0 ? 10 : 3;
}

function receiveKey(slot: string, data: Uint8Array): FrameKey | undefined {
  const list = keys.get(slot);
  if (!list?.length) return undefined;
  for (const candidate of list) {
    const prefix = clearPrefixLength(candidate.codec, data);
    if (data.length < prefix + 18) continue;
    const keyId = new DataView(data.buffer, data.byteOffset + prefix + 2, 8).getBigUint64(0).toString();
    if (candidate.keyId === keyId) return candidate;
  }
  return undefined;
}

function keyExpired(key: FrameKey): boolean {
  const at = installedAt.get(`${key.slot}\0${key.keyId}`) ?? 0;
  return Date.now() - at >= KEY_LIFETIME_MS;
}

function requestRekey(slot: string, key: FrameKey): void {
  const id = `${slot}\0${key.keyId}`;
  if (!rekeyRequested.has(id)) { rekeyRequested.add(id); emit('rekey', slot); }
}

self.addEventListener('rtctransform', (raw: Event) => {
  const transformer = (raw as FrameEventLike).transformer;
  const slot = transformer.options?.slot;
  const direction = transformer.options?.direction;
  const request = () => {
    if (!slot || slot.endsWith(':audio') || !keys.has(slot)) return;
    const fn = direction === 'send' ? transformer.generateKeyFrame : transformer.sendKeyFrameRequest;
    if (fn) void fn.call(transformer).catch(() => undefined);
  };
  keyframes.add(request);
  let failed = false;
  const stream = new TransformStream({
    async transform(frame: RTCEncodedAudioFrame | RTCEncodedVideoFrame, controller) {
      if (closed || paused) return;
      if (!slot || (direction !== 'send' && direction !== 'receive') || failed) return;
      const currentRevision = revision;
      let key: FrameKey | undefined;
      try {
        const data = new Uint8Array(frame.data);
        if (direction === 'send') {
          const list = keys.get(slot);
          key = list?.[list.length - 1];
          if (!key) { emit('error', slot); return; }
          const count = sendCounters.get(slot) ?? 0n;
          if (count >= MAX_COUNTERS || keyExpired(key)) { requestRekey(slot, key); return; }
          sendCounters.set(slot, count + 1n);
          const encrypted = await encryptFrame(key, data, count);
          if (closed || paused || revision !== currentRevision) return;
          frame.data = encrypted.buffer as ArrayBuffer;
        } else {
          if (!keys.has(slot)) return;
          key = receiveKey(slot, data);
          if (!key) {
            const count = (unknownKeyRuns.get(slot) ?? 0) + 1;
            unknownKeyRuns.set(slot, count);
            if (count >= UNKNOWN_KEY_LIMIT && !unknownKeyFailed.has(slot)) {
              unknownKeyFailed.add(slot);
              emit('error', slot);
            }
            return;
          }
          unknownKeyRuns.delete(slot);
          unknownKeyFailed.delete(slot);
          if (keyExpired(key)) { requestRekey(slot, key); return; }
          const decrypted = await replay.get(key)!.open(key, data);
          if (!decrypted || closed || paused || revision !== currentRevision) return;
          frame.data = decrypted.buffer as ArrayBuffer;
        }
        if (!closed && !paused && revision === currentRevision) controller.enqueue(frame);
      } catch {
        failed = true;
        emit('error', slot);
      }
    },
  });
  void transformer.readable.pipeThrough(stream).pipeTo(transformer.writable)
    .catch(() => emit('error', slot)).finally(() => keyframes.delete(request));
});
