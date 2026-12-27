import { t as tr, subscribeLanguage } from "./i18n.ts";
// Front ↔ back camera switching for the video-note studio.
//
// The studio never feeds the recorder from the camera directly: the picture is
// painted on a canvas and the recorder captures `canvas.captureStream()` plus
// the microphone. That means the camera can be swapped underneath without
// touching the `MediaRecorder` — but only if the old lens is released first.
//
// Android WebView (and most mobile browsers) cannot open the second camera
// while the first one is still live, so the sequence is:
//
//   1. stop the current *video* track (the microphone stays untouched);
//   2. enumerate devices now that the permission is granted;
//   3. try the opposite lens by `deviceId`, then by `facingMode: exact`, then
//      by an ideal `facingMode` (some WebViews ignore `exact`);
//   4. if nothing opens, re-open the previous camera so the take continues.
//
// Everything here is DOM-free and dependency-injected, so Node's test runner
// can assert the order of those steps without a camera or a browser.

export type Facing = "user" | "environment";

/** The subset of `MediaDeviceInfo` the studio needs. */
export interface CameraDevice {
  kind: string;
  deviceId: string;
  label: string;
}

/** The subset of `MediaStreamTrack` the studio reads. */
export interface CameraTrack {
  readyState?: string;
  stop?: () => void;
  getSettings?: () => { deviceId?: string; facingMode?: string } | undefined;
  getCapabilities?: () => unknown;
  applyConstraints?: (constraints: MediaTrackConstraints) => Promise<void>;
}

/** The subset of `MediaStream` the switch routine needs. */
export interface CameraStream {
  getVideoTracks: () => CameraTrack[];
}

export const CAMERA_VIDEO_BASE: MediaTrackConstraints = {
  width: { ideal: 640 },
  height: { ideal: 640 },
  frameRate: { ideal: 30, max: 30 },
};

const BACK_LABEL = /back|rear|environment|задн|основн|тыл/i;
const FRONT_LABEL = /front|user|face|фронт|передн|селфи|selfie/i;

export function oppositeFacing(facing: Facing): Facing {
  return facing === "user" ? "environment" : "user";
}

/** Only the selfie camera is mirrored — in the preview and on the canvas. */
export function shouldMirrorCamera(facing: Facing): boolean {
  return facing === "user";
}

export function cameraDevices(devices: readonly CameraDevice[]): CameraDevice[] {
  return devices.filter((device) => device.kind === "videoinput" && Boolean(device.deviceId));
}

export function hasMultipleCameras(devices: readonly CameraDevice[]): boolean {
  return cameraDevices(devices).length > 1;
}

/**
 * Pick the lens to try when `facingMode` is not enough: a device whose label
 * names the wanted side, otherwise any camera other than the current one.
 */
export function pickOtherCamera(
  devices: readonly CameraDevice[],
  currentDeviceId: string | undefined,
  wanted: Facing,
): string | null {
  const others = cameraDevices(devices).filter(
    (device) => !currentDeviceId || device.deviceId !== currentDeviceId,
  );
  const pattern = wanted === "environment" ? BACK_LABEL : FRONT_LABEL;
  const byLabel = others.find((device) => pattern.test(device.label));
  return byLabel?.deviceId ?? others[0]?.deviceId ?? null;
}

/**
 * Ordered constraints for the wanted lens. Width/height/frame rate stay
 * `ideal`: an `exact` square would be rejected by cameras that only offer
 * 16:9, and the canvas centre-crops anyway.
 */
export function switchConstraints(
  wanted: Facing,
  deviceId: string | null,
  base: MediaTrackConstraints = CAMERA_VIDEO_BASE,
): MediaTrackConstraints[] {
  const attempts: MediaTrackConstraints[] = [];
  if (deviceId) attempts.push({ ...base, deviceId: { exact: deviceId } });
  attempts.push({ ...base, facingMode: { exact: wanted } });
  attempts.push({ ...base, facingMode: wanted });
  return attempts;
}

/** Same ladder for re-opening the camera we had before a failed switch. */
export function restoreConstraints(
  facing: Facing,
  deviceId: string | undefined,
  base: MediaTrackConstraints = CAMERA_VIDEO_BASE,
): MediaTrackConstraints[] {
  return switchConstraints(facing, deviceId ?? null, base);
}

export function trackDeviceId(track: CameraTrack | undefined): string | undefined {
  try {
    return track?.getSettings?.()?.deviceId;
  } catch {
    return undefined;
  }
}

/** `getCapabilities()` throws on some WebKit builds. */
export function trackTorchSupported(track: CameraTrack | undefined, facing: Facing): boolean {
  if (facing !== "environment") return false;
  try {
    return Boolean((track?.getCapabilities?.() as { torch?: boolean } | undefined)?.torch);
  } catch {
    return false;
  }
}

export interface FlipButtonState {
  visible: boolean;
  disabled: boolean;
}

/** The flip chip exists only when a second camera really exists. */
export function flipButtonState(
  cameraCount: number,
  switching: boolean,
  phase: string,
): FlipButtonState {
  return {
    visible: Number.isFinite(cameraCount) && cameraCount > 1,
    disabled: switching || phase === "sending" || phase === "error",
  };
}

export interface CameraSwitchDeps {
  /** Facing before the switch (used to roll back). */
  currentFacing: Facing;
  currentDeviceId?: string;
  /** Stop only the current video track; the microphone must keep running. */
  stopCurrentVideo: () => void;
  enumerateDevices: () => Promise<CameraDevice[]>;
  requestStream: (constraints: MediaTrackConstraints) => Promise<CameraStream>;
  /** Attach the stream to the `<video>`; may reject to trigger a rollback. */
  applyStream: (stream: CameraStream, facing: Facing) => Promise<void>;
  base?: MediaTrackConstraints;
}

export interface CameraSwitchResult {
  ok: boolean;
  facing: Facing;
  stream: CameraStream | null;
  error?: string;
}

function makeSWITCH_FAILED() { return tr("cameraSwitch1749"); }
let SWITCH_FAILED = makeSWITCH_FAILED();
subscribeLanguage(() => { SWITCH_FAILED = makeSWITCH_FAILED(); });
function makeSWITCH_FAILED_HARD() { return tr("VideoNoteRecorder1498"); }
let SWITCH_FAILED_HARD = makeSWITCH_FAILED_HARD();
subscribeLanguage(() => { SWITCH_FAILED_HARD = makeSWITCH_FAILED_HARD(); });

function stopStream(stream: CameraStream | null | undefined): void {
  if (!stream) return;
  for (const track of stream.getVideoTracks()) {
    try {
      track.stop?.();
    } catch {
      /* already stopped */
    }
  }
}

export async function switchVideoNoteCamera(
  deps: CameraSwitchDeps,
): Promise<CameraSwitchResult> {
  const target = oppositeFacing(deps.currentFacing);

  // Free the lens before asking for the other one. The recorder holds the
  // canvas stream, so this creates no gap in the take.
  deps.stopCurrentVideo();

  let devices: CameraDevice[] = [];
  try {
    devices = await deps.enumerateDevices();
  } catch {
    devices = [];
  }
  const wantedDevice = pickOtherCamera(devices, deps.currentDeviceId, target);

  for (const constraints of switchConstraints(target, wantedDevice, deps.base)) {
    let stream: CameraStream | null = null;
    try {
      stream = await deps.requestStream(constraints);
      const track = stream.getVideoTracks()[0];
      if (!track) {
        stopStream(stream);
        continue;
      }
      // Some WebViews ignore or refuse `facingMode` and hand back the same
      // lens; that is not a successful switch.
      if (deps.currentDeviceId && trackDeviceId(track) === deps.currentDeviceId) {
        stopStream(stream);
        continue;
      }
      await deps.applyStream(stream, target);
      return { ok: true, facing: target, stream };
    } catch {
      stopStream(stream);
    }
  }

  // Nothing on the other side opened: bring the previous camera back so the
  // recording continues instead of freezing on the last frame.
  for (const constraints of restoreConstraints(deps.currentFacing, deps.currentDeviceId, deps.base)) {
    let stream: CameraStream | null = null;
    try {
      stream = await deps.requestStream(constraints);
      const track = stream.getVideoTracks()[0];
      if (!track) {
        stopStream(stream);
        continue;
      }
      await deps.applyStream(stream, deps.currentFacing);
      return {
        ok: false,
        facing: deps.currentFacing,
        stream,
        error: SWITCH_FAILED,
      };
    } catch {
      stopStream(stream);
    }
  }

  return {
    ok: false,
    facing: deps.currentFacing,
    stream: null,
    error: SWITCH_FAILED_HARD,
  };
}
