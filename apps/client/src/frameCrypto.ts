export interface FrameKey {
  slot: string;
  secret: Uint8Array;
  instance: string;
  epoch: number;
  rosterHash: string;
  device: string;
  generation: number;
  track: string;
  codec: 'opus' | 'vp8';
  /** Decimal unsigned 64-bit identifier. */
  keyId: string;
}

const MAX_U64 = (1n << 64n) - 1n;
const HEADER_SIZE = 18;
const TAG_SIZE = 16;
const encoder = new TextEncoder();
const source = (bytes: Uint8Array): BufferSource => bytes as unknown as BufferSource;

function validKey(key: FrameKey): boolean {
  return key.secret instanceof Uint8Array && key.secret.length === 32 &&
    typeof key.slot === 'string' && key.slot.length > 0 &&
    typeof key.instance === 'string' && key.instance.length > 0 &&
    typeof key.rosterHash === 'string' && typeof key.device === 'string' &&
    typeof key.track === 'string' && (key.codec === 'opus' || key.codec === 'vp8') &&
    Number.isSafeInteger(key.epoch) && key.epoch >= 0 &&
    Number.isSafeInteger(key.generation) && key.generation >= 0 &&
    /^(0|[1-9][0-9]*)$/.test(key.keyId) && BigInt(key.keyId) <= MAX_U64;
}

/** Length-prefixed UTF-8 fields provide one canonical, unambiguous context. */
function context(key: FrameKey): Uint8Array {
  const fields = [
    'svyaz-frame-1', key.instance, String(key.epoch), key.rosterHash,
    key.device, String(key.generation), key.track, 'layer-0', key.codec, key.keyId,
  ].map(encoder.encode.bind(encoder));
  const size = fields.reduce((n, field) => n + 4 + field.length, 0);
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  let at = 0;
  for (const field of fields) {
    view.setUint32(at, field.length); at += 4;
    out.set(field, at); at += field.length;
  }
  return out;
}

function prefixLength(key: FrameKey, data: Uint8Array, overhead = 0): number {
  if (key.codec === 'opus') {
    const config = data[0] >>> 3;
    const twentyMs = config === 1 || config === 5 || config === 9 || config === 13 ||
      config === 15 || config === 19 || config === 23 || config === 27 || config === 31;
    if (data.length - overhead < 2 || !twentyMs || (data[0] & 3) !== 0 || data.length - overhead > 1166) {
      throw new Error('Unsupported Opus frame shape or MTU');
    }
    return 1;
  }
  if (data.length < 3) throw new Error('Truncated VP8 frame tag');
  const keyFrame = (data[0] & 1) === 0;
  const length = keyFrame ? 10 : 3;
  if (data.length < length) throw new Error('Truncated VP8 frame prefix');
  if (keyFrame && (data[3] !== 0x9d || data[4] !== 0x01 || data[5] !== 0x2a)) {
    throw new Error('Invalid VP8 keyframe sync code');
  }
  return length;
}

function counterBytes(counter: bigint): Uint8Array {
  if (counter < 0n || counter > MAX_U64) throw new Error('Frame counter out of range');
  const bytes = new Uint8Array(8);
  new DataView(bytes.buffer).setBigUint64(0, counter);
  return bytes;
}

async function deriveMaterial(key: FrameKey) {
  if (!validKey(key)) throw new Error('Invalid frame key');
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) throw new Error('Web Crypto unavailable');
  const base = await subtle.importKey('raw', source(key.secret), 'HKDF', false, ['deriveBits']);
  const ctx = context(key);
  const derive = (label: string, length: number) => subtle.deriveBits({
    name: 'HKDF', hash: 'SHA-256', salt: source(encoder.encode(key.instance)),
    info: source(concat(encoder.encode(`svyaz-frame-1/${label}\0`), ctx)),
  }, base, length * 8);
  const [rawKey, rawIv] = await Promise.all([derive('key', 32), derive('iv', 4)]);
  try {
    const aes = await subtle.importKey('raw', rawKey, 'AES-GCM', false, ['encrypt', 'decrypt']);
    return { subtle, ctx, aes, ivPrefix: new Uint8Array(rawIv) };
  } finally { new Uint8Array(rawKey).fill(0); }
}

const prepared = new WeakMap<FrameKey, Awaited<ReturnType<typeof deriveMaterial>>>();

/** Only called on private worker copies. Bind the non-extractable CryptoKey
 * to its immutable context before acknowledging installation. */
export async function prepareFrameKey(key: FrameKey) {
  Object.freeze(key);
  try { prepared.set(key, await deriveMaterial(key)); }
  finally { key.secret.fill(0); }
}

async function material(key: FrameKey) {
  return prepared.get(key) ?? deriveMaterial(key);
}

function concat(...items: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(items.reduce((n, item) => n + item.length, 0));
  let offset = 0;
  for (const item of items) { out.set(item, offset); offset += item.length; }
  return out;
}

function makeNonce(prefix: Uint8Array, counter: Uint8Array): Uint8Array { return concat(prefix, counter); }

/** Encrypt one complete encoded Opus or VP8 frame using svyaz-frame-1. */
export async function encryptFrame(key: FrameKey, frame: Uint8Array, counter: bigint): Promise<Uint8Array> {
  const clearLength = prefixLength(key, frame);
  const { subtle, ctx, aes, ivPrefix } = await material(key);
  const count = counterBytes(counter);
  const header = new Uint8Array(HEADER_SIZE);
  const view = new DataView(header.buffer);
  header[0] = 1; header[1] = 0;
  view.setBigUint64(2, BigInt(key.keyId));
  header.set(count, 10);
  const clear = frame.slice(0, clearLength);
  const aad = concat(ctx, new Uint8Array([0, 0, 0, clear.length]), clear, header);
  const cipher = await subtle.encrypt({ name: 'AES-GCM', iv: source(makeNonce(ivPrefix, count)), additionalData: source(aad), tagLength: 128 }, aes, source(frame.subarray(clearLength)));
  return concat(clear, header, new Uint8Array(cipher));
}

/** Authenticate/decrypt a frame. Caller owns replay-window enforcement. */
export async function decryptFrame(key: FrameKey, frame: Uint8Array): Promise<Uint8Array> {
  if (!validKey(key)) throw new Error('Invalid frame key');
  if (frame.length < HEADER_SIZE + TAG_SIZE + 1) throw new Error('Truncated encrypted frame');
  const clearLength = prefixLength(key, frame, HEADER_SIZE + TAG_SIZE);
  const headerAt = clearLength;
  const header = frame.subarray(headerAt, headerAt + HEADER_SIZE);
  const view = new DataView(header.buffer, header.byteOffset, header.byteLength);
  if (header[0] !== 1 || header[1] !== 0 || view.getBigUint64(2) !== BigInt(key.keyId)) throw new Error('Invalid frame header');
  const count = header.slice(10, 18);
  const { subtle, ctx, aes, ivPrefix } = await material(key);
  const clear = frame.subarray(0, clearLength);
  const aad = concat(ctx, new Uint8Array([0, 0, 0, clear.length]), clear, header);
  const plain = await subtle.decrypt({ name: 'AES-GCM', iv: source(makeNonce(ivPrefix, count)), additionalData: source(aad), tagLength: 128 }, aes, source(frame.subarray(headerAt + HEADER_SIZE)));
  return concat(clear, new Uint8Array(plain));
}

export function validateFrameKey(key: FrameKey): void {
  if (!validKey(key)) throw new Error('Invalid frame key');
}

/** One window per installed receive key. Recheck after await: concurrent
 * transforms may have delivered the same counter or moved the lower bound. */
export class ReplayWindow {
  private highest = -1n;
  private bits = 0n;

  private duplicate(n: bigint) {
    const behind = this.highest - n;
    return behind >= 256n || (behind >= 0n && (this.bits & (1n << behind)) !== 0n);
  }

  async open(key: FrameKey, wire: Uint8Array) {
    const offset = prefixLength(key, wire, HEADER_SIZE + TAG_SIZE) + 10;
    const n = new DataView(wire.buffer, wire.byteOffset, wire.byteLength).getBigUint64(offset);
    if (n >= 1n << 20n || this.duplicate(n)) return;
    const plain = await decryptFrame(key, wire);
    if (this.duplicate(n)) return;
    if (n > this.highest) {
      const shift = n - this.highest;
      this.bits = shift >= 256n ? 0n : BigInt.asUintN(256, this.bits << shift);
      this.highest = n;
    }
    this.bits |= 1n << (this.highest - n);
    return plain;
  }
}
