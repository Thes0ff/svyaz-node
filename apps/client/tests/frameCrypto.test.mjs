import test from 'node:test';
import assert from 'node:assert/strict';
import { decryptFrame, encryptFrame, ReplayWindow } from '../src/frameCrypto.ts';

const key = {
  slot: 'peer-a:audio', secret: new Uint8Array(32).fill(7), instance: 'call-1',
  epoch: 2, rosterHash: 'roster', device: 'device-a', generation: 1,
  track: 'audio', codec: 'opus', keyId: '18446744073709551615',
};

test('svyaz-frame-1 round trips Opus while preserving its clear TOC', async () => {
  const plain = new Uint8Array([0x08, 1, 2, 3]);
  const encrypted = await encryptFrame(key, plain, 0n);
  assert.equal(encrypted[0], 0x08);
  assert.equal(encrypted[1], 0x01);
  assert.deepEqual(await decryptFrame(key, encrypted), plain);
});

test('RustCrypto and Web Crypto agree on the complete wire bytes', async () => {
  const wire = await encryptFrame(key, Uint8Array.of(8,42), 17n);
  assert.equal(Buffer.from(wire).toString('hex'), '080100ffffffffffffffff0000000000000011dc30d46666136c663565649f7d64f4244f');
});

test('frame counters retain uint64 precision and reject tampering', async () => {
  const plain = new Uint8Array([0x08, 42]);
  const encrypted = await encryptFrame(key, plain, (1n << 53n) + 17n);
  assert.deepEqual(await decryptFrame(key, encrypted), plain);
  encrypted[encrypted.length - 1] ^= 1;
  await assert.rejects(decryptFrame(key, encrypted));
});

test('key ID, sender, epoch, prefix and secret are authenticated', async () => {
  const wire = await encryptFrame(key, Uint8Array.of(8, 77), 25n);
  for (const change of [{keyId:'2'}, {device:'other'}, {epoch:3}, {secret:new Uint8Array(32)}]) {
    await assert.rejects(decryptFrame({...key,...change}, wire));
  }
  wire[0] = 0xf8;
  await assert.rejects(decryptFrame(key, wire));
});

test('256 counters accept reordering exactly once and only advance after authentication', async () => {
  const replay = new ReplayWindow();
  const wire = await encryptFrame(key, Uint8Array.of(8, 77), 900n);
  wire[19] ^= 1;
  await assert.rejects(replay.open(key, wire));
  for (const counter of [256n, 1n, 255n]) {
    const packet = await encryptFrame(key, Uint8Array.of(8, 77), counter);
    const results = await Promise.all([replay.open(key,packet), replay.open(key,packet)]);
    assert.equal(results.filter(Boolean).length,1);
  }
  assert.equal(await replay.open(key, await encryptFrame(key, Uint8Array.of(8,77), 0n)), undefined);
});

test('rejects invalid key IDs, counters and unsupported codec frame shapes', async () => {
  await assert.rejects(encryptFrame({ ...key, keyId: '01' }, new Uint8Array([8]), 0n));
  await assert.rejects(encryptFrame(key, new Uint8Array([8]), -1n));
  await assert.rejects(encryptFrame(key, new Uint8Array([9, 1]), 0n));
});

test('requires a 20 ms single-frame Opus payload within encrypted MTU budget', async () => {
  const twentyMsToc = 0x08; // config 1, code 0
  assert.equal((await encryptFrame(key, new Uint8Array([twentyMsToc, 1]), 0n))[1], 1);
  await assert.rejects(encryptFrame(key, new Uint8Array([0x00, 1]), 0n));
  await assert.rejects(encryptFrame(key, new Uint8Array([twentyMsToc, ...new Array(1166).fill(1)]), 0n));
});

test('VP8 keeps only the required keyframe tag and sync bytes clear', async () => {
  const keyframe = new Uint8Array([0x00, 0, 0, 0x9d, 0x01, 0x2a, 0, 0, 0, 0, 10, 11]);
  const encrypted = await encryptFrame({ ...key, codec: 'vp8' }, keyframe, 4n);
  assert.deepEqual(await decryptFrame({ ...key, codec: 'vp8' }, encrypted), keyframe);
  await assert.rejects(encryptFrame({ ...key, codec: 'vp8' }, new Uint8Array([0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), 5n));
});
