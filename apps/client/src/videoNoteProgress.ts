// Progress of the ring around a round video note.
//
// iOS Safari/WebKit reports `video.duration` as `NaN`, `Infinity` or `0` for
// blobs (especially MediaRecorder WebM before the whole file is scanned), so
// `currentTime / duration` collapses to 0/NaN and the SVG ring draws a single
// round-capped dot at 12 o'clock. The sender's `duration_ms` metadata is the
// reliable fallback.

/** Seconds to divide by: the element's duration when sane, else metadata. */
export function resolveVideoNoteDuration(videoDuration: number, fallbackMs: number): number {
  if (Number.isFinite(videoDuration) && videoDuration > 0) return videoDuration;
  if (Number.isFinite(fallbackMs) && fallbackMs > 0) return fallbackMs / 1000;
  return 0;
}

/** Clamped 0..1 ring progress; `0` before playback and when no duration is known. */
export function videoNoteProgress(
  currentTime: number,
  videoDuration: number,
  fallbackMs: number,
): number {
  const total = resolveVideoNoteDuration(videoDuration, fallbackMs);
  if (total <= 0) return 0;
  if (!Number.isFinite(currentTime) || currentTime <= 0) return 0;
  return Math.min(1, currentTime / total);
}
