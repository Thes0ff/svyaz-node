// Pure rules of the unified “hold / swipe / tap” record control.
//
// These cases pin down the thresholds that are otherwise invisible until a real
// finger is on the button: a 210 ms press is a tap, a 240 ms press starts the
// recorder, an 80 px swipe left cancels, a 70 px swipe up locks, a release
// after 580 ms is thrown away and the ring never exceeds 100 %.

import assert from "node:assert/strict";
import test from "node:test";

import {
  CANCEL_SWIPE_PX,
  HOLD_DELAY_MS,
  LOCK_SWIPE_PX,
  MIN_SEND_MS,
  RECORD_LIMIT_MS,
  cancelSlide,
  clampElapsed,
  classifySwipe,
  distanceMoved,
  formatRecordClock,
  formatVoiceClock,
  isHoldGesture,
  isRecordMode,
  isTapGesture,
  lockPull,
  modeHint,
  nextFacing,
  readRecordMode,
  recordProgress,
  shouldSendOnRelease,
  toggleRecordMode,
} from "../src/recordGestures.ts";

test("mode round-trips through storage and toggles both ways", () => {
  assert.equal(readRecordMode(null), "voice");
  assert.equal(readRecordMode("garbage"), "voice");
  assert.equal(readRecordMode("video_note"), "video_note");
  assert.equal(readRecordMode("voice"), "voice");
  assert.equal(toggleRecordMode("voice"), "video_note");
  assert.equal(toggleRecordMode("video_note"), "voice");
  assert.equal(isRecordMode("video_note"), true);
  assert.equal(isRecordMode("audio"), false);
});

test("the hint pill names the hold and the tap action for the active mode", () => {
  assert.equal(modeHint("video_note"), "Кружок — удерживайте. Голос — нажмите");
  assert.equal(modeHint("voice"), "Голос — удерживайте. Кружок — нажмите");
});

test("short still press is a tap, long still press is a hold", () => {
  assert.equal(isTapGesture(HOLD_DELAY_MS - 10, 0), true);
  assert.equal(isTapGesture(HOLD_DELAY_MS + 10, 0), false);
  assert.equal(isHoldGesture(HOLD_DELAY_MS - 10, 0), false);
  assert.equal(isHoldGesture(HOLD_DELAY_MS + 10, 0), true);
  // A drag is neither: it must not flip the mode or start a recording.
  assert.equal(isTapGesture(100, 40), false);
  assert.equal(isHoldGesture(2_000, 40), false);
  assert.equal(distanceMoved(3, 4), 5);
});

test("swipe left cancels, swipe up locks, diagonal picks the decisive axis", () => {
  assert.equal(classifySwipe(0, 0), "none");
  assert.equal(classifySwipe(-CANCEL_SWIPE_PX - 1, -10), "cancel");
  assert.equal(classifySwipe(-10, -LOCK_SWIPE_PX - 1), "lock");
  // Thresholds are inclusive: exactly on the line already counts.
  assert.equal(classifySwipe(-CANCEL_SWIPE_PX, 0), "cancel");
  assert.equal(classifySwipe(0, -LOCK_SWIPE_PX), "lock");
  // Diagonal abuse: 120 px left + 80 px up is mostly horizontal → cancel.
  assert.equal(classifySwipe(-120, -80), "cancel");
  assert.equal(classifySwipe(-90, -140), "lock");
  // Moving right or down never cancels or locks.
  assert.equal(classifySwipe(200, 200), "none");
});

test("cancel slide and lock pull are clamped to 0..1", () => {
  assert.equal(cancelSlide(40), 0);
  assert.equal(cancelSlide(-CANCEL_SWIPE_PX / 2), 0.5);
  assert.equal(cancelSlide(-CANCEL_SWIPE_PX * 3), 1);
  assert.equal(lockPull(40), 0);
  assert.equal(lockPull(-LOCK_SWIPE_PX / 2), 0.5);
  assert.equal(lockPull(-LOCK_SWIPE_PX * 3), 1);
  assert.equal(Number.isNaN(cancelSlide(Number.NaN)), false);
  assert.equal(Number.isNaN(lockPull(Number.NaN)), false);
});

test("release sends only a real recording long enough to keep", () => {
  assert.equal(shouldSendOnRelease(MIN_SEND_MS - 1), false);
  assert.equal(shouldSendOnRelease(MIN_SEND_MS), true);
  assert.equal(shouldSendOnRelease(5_000, { locked: true }), false);
  assert.equal(shouldSendOnRelease(5_000, { cancelled: true }), false);
});

test("progress clamps at the 60 second limit", () => {
  assert.equal(clampElapsed(-50), 0);
  assert.equal(clampElapsed(Number.NaN), 0);
  assert.equal(clampElapsed(1_500), 1_500);
  assert.equal(clampElapsed(RECORD_LIMIT_MS * 2), RECORD_LIMIT_MS);
  assert.equal(recordProgress(0), 0);
  assert.equal(recordProgress(RECORD_LIMIT_MS / 2), 0.5);
  assert.equal(recordProgress(RECORD_LIMIT_MS), 1);
  assert.equal(recordProgress(RECORD_LIMIT_MS * 2), 1);
  assert.equal(recordProgress(1_000, 0), 0);
});

test("clocks use the comma form and tabular-friendly padding", () => {
  assert.equal(formatRecordClock(0), "0:00,00");
  assert.equal(formatRecordClock(1_230), "0:01,23");
  assert.equal(formatRecordClock(61_000), "1:01,00");
  assert.equal(formatRecordClock(RECORD_LIMIT_MS), "1:00,00");
  assert.equal(formatRecordClock(-500), "0:00,00");
  assert.equal(formatVoiceClock(0), "0:00,0");
  assert.equal(formatVoiceClock(1_240), "0:01,2");
  assert.equal(formatVoiceClock(61_000), "1:01,0");
  assert.equal(formatVoiceClock(-500), "0:00,0");
});

test("camera facing flips", () => {
  assert.equal(nextFacing("user"), "environment");
  assert.equal(nextFacing("environment"), "user");
});
