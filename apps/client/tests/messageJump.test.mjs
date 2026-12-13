// “Jump to message” geometry and windowing.
//
// The target of a jump can be far older than the newest feed window (native:
// `messages_around`, web: the in-memory slice). These cases pin the slice and
// the instant centring, so a regression cannot silently open the chat in the
// middle or drop the target out of the loaded rows again.

import assert from "node:assert/strict";
import test from "node:test";

import {
  HIGHLIGHT_MS,
  JUMP_AFTER,
  JUMP_BEFORE,
  centerScrollTop,
  commentBeforeSeq,
  jumpWindow,
  sliceAround,
} from "../src/messageJump.ts";

function feed(length) {
  return Array.from({ length }, (_, index) => `m${index + 1}`);
}

test("an old target (#10 of 1500) stays inside the loaded window", () => {
  const rows = feed(1500);
  const index = rows.indexOf("m10");
  const window = sliceAround(rows, index);
  assert.equal(window[0], "m1", "older rows are clamped at the head, not lost");
  assert.equal(window.length, 260, "m1..m10 plus 250 newer rows");
  assert.ok(window.includes("m10"));
});

test("a middle target keeps 500 rows above and 250 below", () => {
  const rows = feed(1500);
  const index = 800;
  const window = sliceAround(rows, index);
  assert.equal(window.length, JUMP_BEFORE + JUMP_AFTER + 1);
  assert.equal(window[0], rows[index - JUMP_BEFORE]);
  assert.equal(window[window.length - 1], rows[index + JUMP_AFTER]);
  assert.equal(window.indexOf(rows[index]), JUMP_BEFORE);
});

test("a target near the tail is clamped without losing itself", () => {
  const rows = feed(100);
  const window = sliceAround(rows, 98);
  assert.equal(window[window.length - 1], "m100");
  assert.ok(window.includes("m99"));
});

test("an absent or invalid target yields an empty window", () => {
  assert.deepEqual(jumpWindow(100, -1), { start: 0, end: 0 });
  assert.deepEqual(jumpWindow(100, 100), { start: 0, end: 0 });
  assert.deepEqual(jumpWindow(0, 0), { start: 0, end: 0 });
  assert.deepEqual(jumpWindow(Number.NaN, 0), { start: 0, end: 0 });
  assert.deepEqual(sliceAround(feed(10), 42), []);
  // A short feed still returns everything that exists.
  assert.equal(sliceAround(feed(5), 2).length, 5);
});

test("centring puts the row in the middle of the viewport", () => {
  // Row top is 3000 px into the content, row is 100 px tall, viewport 800 px:
  // the scroll must place `rowTop - (800 - 100) / 2` at the viewport top.
  assert.equal(centerScrollTop(0, 3000, 100, 800, 20000), 2650);
  // Already scrolled: the shift is relative to the current position.
  assert.equal(centerScrollTop(1000, 1200, 100, 800, 20000), 1850);
});

test("centring is clamped to the real scroll range", () => {
  // The last row cannot be centred: the container stops at its maximum.
  assert.equal(centerScrollTop(0, 1900, 100, 800, 2000), 1200);
  // A short feed has no range at all.
  assert.equal(centerScrollTop(0, 20, 40, 600, 200), 0);
  // Negative offsets never scroll above the first row.
  assert.equal(centerScrollTop(0, -50, 40, 600, 2000), 0);
});

test("non-finite centring input leaves the scroll position alone", () => {
  assert.equal(centerScrollTop(120, Number.NaN, 40, 600, 2000), 120);
  assert.equal(centerScrollTop(120, 10, Number.POSITIVE_INFINITY, 600, 2000), 120);
  assert.equal(centerScrollTop(Number.NaN, 10, 40, 600, 2000), Number.NaN);
});

test("a comment page ends at the target comment", () => {
  // The relay keeps `seq < before_seq`, so the target must add one.
  assert.equal(commentBeforeSeq(42), 43);
  assert.equal(commentBeforeSeq(1), 2);
  // Unknown sequence: fall back to the newest page.
  assert.equal(commentBeforeSeq(0), null);
  assert.equal(commentBeforeSeq(-5), null);
  assert.equal(commentBeforeSeq(Number.NaN), null);
});

test("the highlight pulse is long enough to be noticed", () => {
  assert.ok(HIGHLIGHT_MS >= 2000 && HIGHLIGHT_MS <= 4000);
});
