// Unit tests for the cross-platform media helpers.
//
// Run with `pnpm --dir apps/client test` (Node's built-in runner). The module
// under test is TypeScript, which Node strips natively; no browser or bundler
// is involved, so these assertions describe iOS Safari and Chromium capability
// sets explicitly instead of relying on the machine running the tests.

import assert from "node:assert/strict";
import test from "node:test";

import {
  base64ToBytes,
  describePlaybackFailure,
  encodeWavPcm16,
  extensionForMime,
  isPlaybackBlockedError,
  pickMediaMime,
  resolveMediaMime,
  sniffMime,
} from "../src/media.ts";

function asciiBytes(text, length = text.length) {
  const bytes = new Uint8Array(length);
  for (let i = 0; i < text.length && i < length; i += 1) bytes[i] = text.charCodeAt(i);
  return bytes;
}

function mp4Bytes(brand) {
  const bytes = new Uint8Array(32);
  bytes.set(asciiBytes("ftyp"), 4);
  bytes.set(asciiBytes(brand, 4), 8);
  return bytes;
}

function webmBytes() {
  return new Uint8Array([0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01, 0x42, 0x82, 0x84]);
}

function wavBytes() {
  const bytes = new Uint8Array(64);
  bytes.set(asciiBytes("RIFF"), 0);
  bytes.set(asciiBytes("WAVE"), 8);
  return bytes;
}

test("video MIME selection prefers MP4 on iOS Safari", () => {
  const safari = (mime) => mime.startsWith("video/mp4");
  assert.equal(pickMediaMime("video", safari), "video/mp4;codecs=avc1.42E01E,mp4a.40.2");
});

test("video MIME selection keeps MP4 first on Chromium", () => {
  const chromium = (mime) => mime.startsWith("video/mp4") || mime.startsWith("video/webm");
  assert.equal(pickMediaMime("video", chromium), "video/mp4;codecs=avc1.42E01E,mp4a.40.2");
});

test("video MIME selection falls back to WebM only without MP4", () => {
  const oldAndroid = (mime) => mime.startsWith("video/webm");
  assert.equal(pickMediaMime("video", oldAndroid), "video/webm;codecs=vp8,opus");
});

test("video MIME selection lets the browser decide when nothing is supported", () => {
  assert.equal(pickMediaMime("video", () => false), "");
});

test("audio MIME selection is MP4/AAC on iOS and Chromium", () => {
  const safari = (mime) => mime.startsWith("audio/mp4");
  const chromium = (mime) => mime.startsWith("audio/mp4") || mime.startsWith("audio/webm");
  assert.equal(pickMediaMime("audio", safari), "audio/mp4;codecs=mp4a.40.2");
  assert.equal(pickMediaMime("audio", chromium), "audio/mp4;codecs=mp4a.40.2");
});

test("audio without MP4 support returns empty so the caller records WAV", () => {
  const webmOnly = (mime) => mime.startsWith("audio/webm");
  assert.equal(pickMediaMime("audio", webmOnly), "");
});

test("a throwing isTypeSupported predicate is treated as unsupported", () => {
  const throwing = (mime) => {
    if (mime.includes("mp4")) throw new Error("boom");
    return true;
  };
  assert.equal(pickMediaMime("audio", throwing), "");
});

test("sniffMime recognises every container we exchange", () => {
  assert.equal(sniffMime(wavBytes()), "audio/wav");
  assert.equal(sniffMime(webmBytes()), "video/webm");
  assert.equal(sniffMime(mp4Bytes("isom")), "video/mp4");
  assert.equal(sniffMime(mp4Bytes("M4A ")), "audio/mp4");
  assert.equal(sniffMime(new Uint8Array([0x4f, 0x67, 0x67, 0x53, 0, 0, 0, 0, 0, 0, 0, 0])), "audio/ogg");
  assert.equal(sniffMime(new Uint8Array(4)), null);
});

test("resolveMediaMime ignores application/octet-stream and uses magic bytes", () => {
  assert.equal(
    resolveMediaMime({
      declared: "application/octet-stream",
      filename: "voice.bin",
      kind: "voice",
      bytes: wavBytes(),
    }),
    "audio/wav",
  );
});

test("resolveMediaMime treats MP4 audio as audio/mp4 for voice messages", () => {
  assert.equal(
    resolveMediaMime({ declared: "video/mp4", filename: null, kind: "voice", bytes: mp4Bytes("isom") }),
    "audio/mp4",
  );
  assert.equal(
    resolveMediaMime({
      declared: "audio/mp4",
      filename: "note.mp4",
      kind: "video_note",
      bytes: mp4Bytes("isom"),
    }),
    "video/mp4",
  );
});

test("resolveMediaMime prefers magic bytes over a contradictory declared type", () => {
  assert.equal(
    resolveMediaMime({
      declared: "audio/webm;codecs=opus",
      filename: "voice.webm",
      kind: "voice",
      bytes: wavBytes(),
    }),
    "audio/wav",
  );
});

test("resolveMediaMime uses the filename when bytes are unavailable", () => {
  assert.equal(
    resolveMediaMime({ declared: "", filename: "voice.m4a", kind: "voice", bytes: null }),
    "audio/mp4",
  );
  assert.equal(
    resolveMediaMime({ declared: null, filename: "clip.mp4", kind: "video_note", bytes: null }),
    "video/mp4",
  );
});

test("resolveMediaMime never returns octet-stream for playable media", () => {
  assert.equal(resolveMediaMime({ declared: null, filename: null, kind: "voice", bytes: null }), "audio/mp4");
  assert.equal(
    resolveMediaMime({ declared: null, filename: null, kind: "video_note", bytes: null }),
    "video/mp4",
  );
  assert.equal(resolveMediaMime({ declared: null, filename: null, kind: "photo", bytes: null }), "image/jpeg");
});

test("base64ToBytes round-trips binary data", () => {
  const original = new Uint8Array([0, 1, 2, 250, 255]);
  const encoded = btoa(String.fromCharCode(...original));
  assert.deepEqual([...base64ToBytes(encoded)], [...original]);
});

test("encodeWavPcm16 writes a valid 16 kHz mono PCM header", () => {
  const samples = new Float32Array([0, 0.5, -0.5]);
  const bytes = encodeWavPcm16([samples], 16_000);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);

  const text = (offset, length) => String.fromCharCode(...bytes.slice(offset, offset + length));
  assert.equal(text(0, 4), "RIFF");
  assert.equal(text(8, 4), "WAVE");
  assert.equal(text(12, 4), "fmt ");
  assert.equal(view.getUint16(20, true), 1); // PCM
  assert.equal(view.getUint16(22, true), 1); // mono
  assert.equal(view.getUint32(24, true), 16_000);
  assert.equal(view.getUint16(34, true), 16); // bits per sample
  assert.equal(view.getUint32(40, true), samples.length * 2);
  assert.equal(view.getInt16(44, true), 0);
  assert.equal(view.getInt16(46, true), 16_383);
  assert.equal(view.getInt16(48, true), -16_384);
  assert.equal(view.getUint32(4, true), 36 + samples.length * 2);
});

test("encodeWavPcm16 clamps out-of-range samples", () => {
  const bytes = encodeWavPcm16([new Float32Array([2, -2])], 8_000);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  assert.equal(view.getInt16(44, true), 32_767);
  assert.equal(view.getInt16(46, true), -32_768);
});

test("NotAllowedError is classified as a retryable gesture problem", () => {
  assert.equal(isPlaybackBlockedError({ name: "NotAllowedError" }), true);
  assert.equal(isPlaybackBlockedError({ name: "NotSupportedError" }), false);
  const info = describePlaybackFailure("audio/mp4", { name: "NotAllowedError" });
  assert.match(info.message, /Нажмите ещё раз/);
});

test("unsupported WebM produces an actionable iOS message", () => {
  const info = describePlaybackFailure("video/webm;codecs=vp8,opus", { code: 4 });
  assert.match(info.message, /WebM/);
  assert.match(info.message, /не поддерживается/);
  assert.match(info.detail, /4/);

  const decode = describePlaybackFailure("audio/mp4", { code: 3 });
  assert.match(decode.message, /повреждён/);
});

test("recorded files get sensible extensions", () => {
  assert.equal(extensionForMime("audio/mp4;codecs=mp4a.40.2", "audio"), "m4a");
  assert.equal(extensionForMime("audio/wav", "audio"), "wav");
  assert.equal(extensionForMime("video/mp4", "video"), "mp4");
  assert.equal(extensionForMime("video/webm;codecs=vp8,opus", "video"), "webm");
});
