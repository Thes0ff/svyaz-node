import { t as tr, locale } from "./i18n.ts";
// Pure rules behind the unified “hold to record” control in the composer.
//
// The button looks like a single microphone/video-note toggle, but it hides a
// small gesture state machine: a short tap flips the mode, a hold starts the
// recording, a left swipe cancels it and an upward swipe locks it hands-free.
// Everything here is DOM-free so Node's test runner can exercise the thresholds
// (tap vs hold, swipe cancel/lock, the 0.6 s “too short” rule, the 60 s limit)
// without a browser, a camera or a `MediaRecorder`.

export type RecordMode = "voice" | "video_note";
export type Facing = "user" | "environment";

/** LocalStorage key that remembers the last chosen mode. */
export const RECORD_MODE_STORAGE_KEY = "svyaz-node-record-mode";

/** Presses shorter than this are taps; longer ones arm the recorder. */
export const HOLD_DELAY_MS = 220;
/** Finger travel that still counts as a tap (and not an accidental drag). */
export const TAP_MAX_MOVE_PX = 12;
/** Horizontal travel to the left that cancels the recording. */
export const CANCEL_SWIPE_PX = 85;
/** Upward travel towards the lock badge that pins the recording. */
export const LOCK_SWIPE_PX = 75;
/** Releases earlier than this are treated as an accidental nudge. */
export const MIN_SEND_MS = 600;
/** Hard cap for both voice notes and video circles. */
export const RECORD_LIMIT_MS = 60_000;
/** How long the mode hint pill stays on screen after a tap. */
export const RECORD_HINT_MS = 2_200;
/** Filmstrip preview keeps the latest miniatures of the canvas. */
export const FILMSTRIP_MAX_FRAMES = 8;
/** One miniature roughly every 1.5 s of recording. */
export const FILMSTRIP_INTERVAL_MS = 1_500;

export type SwipeAction = "cancel" | "lock" | "none";

export function isRecordMode(value: unknown): value is RecordMode {
  return value === "voice" || value === "video_note";
}

/** Defensive read of the stored preference; anything unknown means voice. */
export function readRecordMode(raw: string | null | undefined): RecordMode {
  return raw === "video_note" ? "video_note" : "voice";
}

export function toggleRecordMode(mode: RecordMode): RecordMode {
  return mode === "voice" ? "video_note" : "voice";
}

/** Text of the glass pill shown after a tap on the toggle. */
export function modeHint(mode: RecordMode): string {
  return mode === "video_note"
    ? tr("recordGestures1741")
    : tr("recordGestures1742");
}

export function distanceMoved(dx: number, dy: number): number {
  return Math.hypot(dx, dy);
}

export function isHoldGesture(durationMs: number, movedPx: number): boolean {
  return durationMs >= HOLD_DELAY_MS && movedPx < TAP_MAX_MOVE_PX;
}

export function isTapGesture(durationMs: number, movedPx: number): boolean {
  return durationMs < HOLD_DELAY_MS && movedPx < TAP_MAX_MOVE_PX;
}

/**
 * Decide what a swipe means. Both thresholds can be crossed at once, so the
 * more decisive axis wins: a mostly-horizontal gesture cancels, a mostly
 * vertical one locks.
 */
export function classifySwipe(dx: number, dy: number): SwipeAction {
  const cancel = dx <= -CANCEL_SWIPE_PX;
  const lock = dy <= -LOCK_SWIPE_PX;
  if (cancel && lock) {
    return Math.abs(dx) / CANCEL_SWIPE_PX >= Math.abs(dy) / LOCK_SWIPE_PX ? "cancel" : "lock";
  }
  if (cancel) return "cancel";
  if (lock) return "lock";
  return "none";
}

/** 0..1 — how far the “left to cancel” row has slid. */
export function cancelSlide(dx: number): number {
  if (!Number.isFinite(dx) || dx >= 0) return 0;
  return Math.min(1, -dx / CANCEL_SWIPE_PX);
}

/** 0..1 — how close the finger is to the floating lock badge. */
export function lockPull(dy: number): number {
  if (!Number.isFinite(dy) || dy >= 0) return 0;
  return Math.min(1, -dy / LOCK_SWIPE_PX);
}

/**
 * Releasing the button sends only a real, unlocked, non-cancelled recording
 * that lasted long enough. Everything else is a silent discard.
 */
export function shouldSendOnRelease(
  durationMs: number,
  options: { locked?: boolean; cancelled?: boolean } = {},
): boolean {
  if (options.locked || options.cancelled) return false;
  return durationMs >= MIN_SEND_MS;
}

export function clampElapsed(ms: number, limitMs: number = RECORD_LIMIT_MS): number {
  if (!Number.isFinite(ms) || ms <= 0) return 0;
  return Math.min(ms, limitMs);
}

/** 0..1 ring progress, rounded so the SVG dash offset stays stable. */
export function recordProgress(ms: number, limitMs: number = RECORD_LIMIT_MS): number {
  if (!Number.isFinite(limitMs) || limitMs <= 0) return 0;
  return Math.round((clampElapsed(ms, limitMs) / limitMs) * 1000) / 1000;
}

/** `0:00,00` — the video-circle clock with hundredths. */
export function formatRecordClock(ms: number): string {
  const hundredths = Math.max(0, Math.floor(ms / 10));
  const minutes = Math.floor(hundredths / 6000);
  const seconds = Math.floor((hundredths % 6000) / 100);
  return `${minutes}:${pad2(seconds)}${locale() === 'ru' ? ',' : '.'}${pad2(hundredths % 100)}`;
}

/** `0:00,0` — the voice-note clock with tenths. */
export function formatVoiceClock(ms: number): string {
  const tenths = Math.max(0, Math.floor(ms / 100));
  const minutes = Math.floor(tenths / 600);
  const seconds = Math.floor((tenths % 600) / 10);
  return `${minutes}:${pad2(seconds)}${locale() === 'ru' ? ',' : '.'}${tenths % 10}`;
}

export function nextFacing(facing: Facing): Facing {
  return facing === "user" ? "environment" : "user";
}

function pad2(value: number): string {
  return String(value).padStart(2, "0");
}
