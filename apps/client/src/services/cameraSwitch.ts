// Front ↔ back camera swap during a call.
//
// Mobile WebViews (Android, iOS) usually cannot open the second camera while
// the first one is still running, so the old track is stopped *before* the new
// one is requested. The new track is attached with `RTCRtpSender.replaceTrack`
// (no renegotiation). If the opposite camera cannot be opened, the previous
// camera is re-opened so the call does not end up without video.
//
// Dependencies are injected so the whole sequence is covered by Node tests.

export type Facing = "user" | "environment";

export interface SwitchDeps {
  getUserMedia: (constraints: MediaStreamConstraints) => Promise<MediaStream>;
  enumerateDevices: () => Promise<MediaDeviceInfo[]>;
  /** Senders currently carrying our camera. */
  senders: () => RTCRtpSender[];
  /** Base video constraints (resolution / frame rate). */
  baseConstraints: MediaTrackConstraints;
}

export interface SwitchResult {
  ok: boolean;
  track: MediaStreamTrack | null;
  facing: Facing;
  /** User-facing message when `ok` is false. */
  error?: string;
}

const BACK_LABEL = /back|rear|environment|задн|основн/i;
const FRONT_LABEL = /front|user|face|фронт|передн/i;

export function oppositeFacing(facing: Facing): Facing {
  return facing === "user" ? "environment" : "user";
}

/** Only the selfie camera is mirrored in the local preview. */
export function shouldMirrorPreview(facing: Facing): boolean {
  return facing === "user";
}

/**
 * Pick the camera to fall back to when `facingMode` is not honoured: a device
 * whose label matches the wanted side, otherwise any camera other than the
 * current one.
 */
export function pickFallbackCamera(
  devices: MediaDeviceInfo[],
  wanted: Facing,
  currentDeviceId: string | undefined,
): string | null {
  const cameras = devices.filter((d) => d.kind === "videoinput" && d.deviceId);
  const others = cameras.filter((d) => d.deviceId !== currentDeviceId);
  const pattern = wanted === "environment" ? BACK_LABEL : FRONT_LABEL;
  const byLabel = others.find((d) => pattern.test(d.label));
  if (byLabel) return byLabel.deviceId;
  return others[0]?.deviceId ?? null;
}

async function open(deps: SwitchDeps, video: MediaTrackConstraints): Promise<MediaStreamTrack | null> {
  const stream = await deps.getUserMedia({ audio: false, video: { ...deps.baseConstraints, ...video } });
  const track = stream.getVideoTracks()[0] ?? null;
  for (const extra of stream.getTracks()) if (extra !== track) extra.stop();
  return track;
}

async function attach(deps: SwitchDeps, track: MediaStreamTrack): Promise<void> {
  for (const sender of deps.senders()) {
    await sender.replaceTrack(track).catch(() => undefined);
  }
}

export async function switchCameraTrack(
  current: MediaStreamTrack,
  facing: Facing,
  deps: SwitchDeps,
): Promise<SwitchResult> {
  const next = oppositeFacing(facing);
  const enabled = current.enabled;
  const currentDeviceId = current.getSettings?.().deviceId;
  current.stop();

  let track: MediaStreamTrack | null = null;
  try {
    track = await open(deps, { facingMode: { exact: next } });
  } catch {
    track = null;
  }
  // Some WebViews ignore/refuse `facingMode`, or return the same camera.
  if (track && currentDeviceId && track.getSettings?.().deviceId === currentDeviceId) {
    track.stop();
    track = null;
  }
  if (!track) {
    try {
      const deviceId = pickFallbackCamera(await deps.enumerateDevices(), next, currentDeviceId);
      if (deviceId) track = await open(deps, { deviceId: { exact: deviceId } });
    } catch {
      track = null;
    }
  }

  if (track) {
    track.enabled = enabled;
    await attach(deps, track);
    return { ok: true, track, facing: next };
  }

  // Roll back to the camera we had.
  let restored: MediaStreamTrack | null = null;
  try {
    restored = await open(
      deps,
      currentDeviceId ? { deviceId: { exact: currentDeviceId } } : { facingMode: { ideal: facing } },
    );
  } catch {
    try {
      restored = await open(deps, {});
    } catch {
      restored = null;
    }
  }
  if (restored) {
    restored.enabled = enabled;
    await attach(deps, restored);
  }
  return {
    ok: false,
    track: restored,
    facing,
    error: restored
      ? "Не удалось переключить камеру — используется прежняя"
      : "Не удалось переключить камеру, видео остановлено",
  };
}
