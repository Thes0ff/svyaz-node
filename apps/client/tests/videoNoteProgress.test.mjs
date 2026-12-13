// Кольцо прогресса видеокружка: длительность из <video> или из метаданных
// сообщения, зажим в [0, 1] и отсутствие «висячей точки» до старта.

import assert from "node:assert/strict";
import test from "node:test";

import { resolveVideoNoteDuration, videoNoteProgress } from "../src/videoNoteProgress.ts";

test("a sane video duration wins over metadata", () => {
  assert.equal(resolveVideoNoteDuration(43.5, 60_000), 43.5);
  assert.equal(videoNoteProgress(10, 43.5, 60_000), 10 / 43.5);
});

test("NaN / Infinity / zero duration falls back to message metadata", () => {
  assert.equal(resolveVideoNoteDuration(Number.NaN, 43_000), 43);
  assert.equal(resolveVideoNoteDuration(Number.POSITIVE_INFINITY, 43_000), 43);
  assert.equal(resolveVideoNoteDuration(0, 43_000), 43);
  assert.equal(videoNoteProgress(21.5, Number.NaN, 43_000), 0.5);
});

test("progress is clamped to one when currentTime overshoots", () => {
  assert.equal(videoNoteProgress(50, 43, 43_000), 1);
});

test("zero before playback and when nothing is known", () => {
  assert.equal(videoNoteProgress(0, 43, 43_000), 0);
  assert.equal(videoNoteProgress(12, Number.NaN, 0), 0);
  assert.equal(videoNoteProgress(Number.NaN, 43, 43_000), 0);
});
