// The “down to new messages” state for a feed slice loaded around an old row.
// These cases mirror the bug where a search jump left the button pointing at the
// bottom of the old slice: the chat's real tail was never fetched, so the button
// scrolled within the stale window and then disappeared.

import assert from "node:assert/strict";
import test from "node:test";

import {
  isDetachedFromTail,
  jumpDetachedFromTail,
  jumpSliceReachesTail,
  newestSeq,
  shouldHoldLiveMessage,
} from "../src/feedTail.ts";
import { JUMP_AFTER } from "../src/messageJump.ts";

/** Feed rows only need `id` and `seq` for these helpers. */
function rows(from, to) {
  const list = [];
  for (let seq = from; seq <= to; seq += 1) list.push({ id: `m${seq}`, seq });
  return list;
}

test("newestSeq picks the highest row regardless of order", () => {
  assert.equal(newestSeq([]), 0);
  assert.equal(newestSeq(rows(1, 5)), 5);
  assert.equal(newestSeq([{ seq: 9 }, { seq: 3 }, { seq: 7 }]), 9);
  assert.equal(newestSeq([{ seq: Number.NaN }, { seq: 4 }]), 4);
});

test("a normal newest window is not detached from the tail", () => {
  const window = rows(80, 100);
  assert.equal(isDetachedFromTail(window, 100), false);
  // The cursor can be ahead of the visible rows after deleting the newest row.
  // That must not be mistaken for a history slice by the live-message gate.
  assert.equal(isDetachedFromTail(window, 104), true);
});

test("an empty feed or unknown cursor never reports detached", () => {
  assert.equal(isDetachedFromTail([], 100), false);
  assert.equal(isDetachedFromTail(rows(1, 5), 0), false);
  assert.equal(isDetachedFromTail(rows(1, 5), Number.NaN), false);
});

test("a slice around an old row is detached from the chat tail", () => {
  // Jump to message 500 in a chat that already has 2000 rows.
  const slice = rows(0, 500 + JUMP_AFTER);
  assert.equal(isDetachedFromTail(slice, 2000), true);
  // Even the bottom of the slice is still far from the real tail.
  assert.equal(newestSeq(slice), 500 + JUMP_AFTER);
});

test("jump windows that reach the end of the feed are not detached", () => {
  // Target is the last row: the window ends at the tail.
  const atEnd = rows(0, 900);
  assert.equal(jumpSliceReachesTail(atEnd, "m900"), true);
  assert.equal(jumpDetachedFromTail(atEnd, "m900"), false);

  // Target near the end, fewer than JUMP_AFTER rows below it.
  const nearEnd = rows(0, 900);
  assert.equal(jumpSliceReachesTail(nearEnd, `m${900 - (JUMP_AFTER - 1)}`), true);
  assert.equal(jumpDetachedFromTail(nearEnd, `m${900 - (JUMP_AFTER - 1)}`), false);
});

test("jump windows cut at the after-budget stay detached", () => {
  // Exactly JUMP_AFTER rows below the target can still hide newer rows.
  const slice = rows(0, 500 + JUMP_AFTER + 1);
  assert.equal(jumpSliceReachesTail(slice, "m500"), false);
  assert.equal(jumpDetachedFromTail(slice, "m500"), true);
});

test("a missing target means the caller fell back to the newest window", () => {
  const newest = rows(800, 1000);
  assert.equal(jumpSliceReachesTail(newest, "m1"), true);
  assert.equal(jumpDetachedFromTail(newest, "m1"), false);
});

test("the after-budget is clamped for non-finite or negative input", () => {
  const slice = rows(0, 10);
  // No rows below the target: always the tail.
  assert.equal(jumpSliceReachesTail(slice, "m10", 0), true);
  // Negative becomes 0 as well, so any rows below the target mean detached.
  assert.equal(jumpSliceReachesTail(slice, "m5", -5), false);
  assert.equal(jumpSliceReachesTail(slice, "m10", Number.NaN), true);
});

test("live messages are held only while a detached slice has a real gap", () => {
  const slice = rows(300, 550);

  // A new row far above the slice: hold it back, the gap is invisible.
  assert.equal(shouldHoldLiveMessage(slice, 2000, true), true);
  // The next row right after the slice is still a gap row.
  assert.equal(shouldHoldLiveMessage(slice, 551, true), true);
  // A patch for a row we already have must still reach the feed.
  assert.equal(shouldHoldLiveMessage(slice, 400, true), false);

  // At the tail the message is appended normally.
  assert.equal(shouldHoldLiveMessage(slice, 2000, false), false);
  // An empty feed has nowhere to splice, so it accepts the row.
  assert.equal(shouldHoldLiveMessage([], 1, true), false);
  assert.equal(shouldHoldLiveMessage(slice, Number.NaN, true), false);
});
