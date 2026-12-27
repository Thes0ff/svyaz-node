import { t as tr } from "../i18n.ts";
// Full-screen “studio” recorder for video circles (video notes).
//
// The camera never feeds `MediaRecorder` directly: the live picture is drawn on
// an offscreen 480×480 canvas (1:1 centre crop, mirrored for the front camera)
// and the recorder captures `canvas.captureStream(30)` plus the microphone
// track. That indirection is what makes the studio possible without ever
// interrupting the recording:
//
//   * flipping the camera swaps the hidden `<video>` source, while the canvas
//     stream that the recorder already holds keeps running;
//   * a pause is a native `MediaRecorder.pause()` (Safari-safe, one continuous
//     container) and the circle shows a best-effort preview of what was
//     recorded so far;
//   * the filmstrip is just 64×64 JPEG snapshots taken from the same canvas.
//
// The component is mounted only while the overlay is open, and every track,
// timer, animation frame and object URL is released on close, on `Escape` and
// when the app goes to the background, so the camera indicator never sticks.

import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { extensionForMime, pickVideoMime } from "../media";
import { mediaErrorInfo, type MediaErrorInfo } from "../mediaErrors";
import { captureMedia } from "../permissions";
import {
  FILMSTRIP_INTERVAL_MS,
  FILMSTRIP_MAX_FRAMES,
  MIN_SEND_MS,
  RECORD_LIMIT_MS,
  cancelSlide,
  clampElapsed,
  formatRecordClock,
  lockPull,
  recordProgress,
  shouldSendOnRelease,
  type Facing,
} from "../recordGestures";
import { beginTouchHold, clearTextSelectionDeferred, endTouchHold } from "../selection";
import {
  flipButtonState,
  switchVideoNoteCamera,
  trackDeviceId,
  trackTorchSupported,
} from "../videoNoteCamera";
import Icon from "./Icon";

export interface VideoNoteGesture {
  active: boolean;
  dx: number;
  dy: number;
}

export interface VideoNoteRecorderHandle {
  /** Pointer released without locking: send a real take, drop a short nudge. */
  release: () => void;
  /** Swipe up crossed the lock threshold: keep recording hands-free. */
  lock: () => void;
  /** Swipe left crossed the cancel threshold: stop without sending. */
  cancel: () => void;
}

interface Props {
  gesture: VideoNoteGesture;
  onRecorded: (file: File, durationMs: number) => void;
  onError: (message: string) => void;
  onClose: () => void;
  onPickFile: () => void;
}

type Phase = "loading" | "ready" | "recording" | "paused" | "sending" | "error";

/** SVG ring geometry: r = 48 in a 100×100 viewBox. */
const RING_LENGTH = 2 * Math.PI * 48;
const CANVAS_SIZE = 480;

function elapsedSince(startedAt: number, pausedMs: number, pausedAt: number | null): number {
  const pausedNow = pausedAt ? Date.now() - pausedAt : 0;
  return clampElapsed(Date.now() - startedAt - pausedMs - pausedNow);
}

const VideoNoteRecorder = forwardRef<VideoNoteRecorderHandle, Props>(function VideoNoteRecorder(
  { gesture, onRecorded, onError, onClose, onPickFile },
  ref,
) {
  const callbacksRef = useRef({ onRecorded, onError, onClose, onPickFile });
  callbacksRef.current = { onRecorded, onError, onClose, onPickFile };

  const [phase, setPhase] = useState<Phase>("loading");
  const phaseRef = useRef<Phase>("loading");
  const updatePhase = useCallback((next: Phase) => {
    phaseRef.current = next;
    setPhase(next);
  }, []);

  const [elapsed, setElapsed] = useState(0);
  const elapsedRef = useRef(0);
  const [locked, setLocked] = useState(false);
  const lockedRef = useRef(false);
  const [facing, setFacing] = useState<Facing>("user");
  const facingRef = useRef<Facing>("user");
  const mirrorRef = useRef(true);
  const [flash, setFlash] = useState(false);
  const flashRef = useRef(false);
  const ringLight = flash && facing === "user";
  const [cameraCount, setCameraCount] = useState(0);
  const [switching, setSwitching] = useState(false);
  const [flipNotice, setFlipNotice] = useState<string | null>(null);
  const [error, setError] = useState<MediaErrorInfo | null>(null);
  const [frames, setFrames] = useState<string[]>([]);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);
  const [previewPlayable, setPreviewPlayable] = useState(true);
  const [previewMuted, setPreviewMuted] = useState(true);
  const [attempt, setAttempt] = useState(0);

  const videoRef = useRef<HTMLVideoElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const previewRef = useRef<HTMLVideoElement | null>(null);

  const streamsRef = useRef<MediaStream[]>([]);
  const cameraStreamRef = useRef<MediaStream | null>(null);
  const micTracksRef = useRef<MediaStreamTrack[]>([]);
  const canvasStreamRef = useRef<MediaStream | null>(null);
  const recorderRef = useRef<MediaRecorder | null>(null);
  const chunksRef = useRef<Blob[]>([]);
  const startedAtRef = useRef(0);
  const pausedMsRef = useRef(0);
  const pausedAtRef = useRef<number | null>(null);
  const discardRef = useRef(false);
  const sentRef = useRef(false);
  const closedRef = useRef(false);
  const flippingRef = useRef(false);
  const flipNoticeTimerRef = useRef<number | null>(null);
  const previewUrlRef = useRef<string | null>(null);
  const rafRef = useRef<number | null>(null);
  const timerRef = useRef<number | null>(null);
  const filmstripRef = useRef<number | null>(null);

  const stopTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearInterval(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const stopFilmstrip = useCallback(() => {
    if (filmstripRef.current !== null) {
      window.clearInterval(filmstripRef.current);
      filmstripRef.current = null;
    }
  }, []);

  const stopRenderLoop = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
  }, []);

  const revokePreview = useCallback(() => {
    if (previewUrlRef.current) {
      URL.revokeObjectURL(previewUrlRef.current);
      previewUrlRef.current = null;
    }
    setPreviewUrl(null);
  }, []);

  const closeStudio = useCallback(() => {
    if (closedRef.current) return;
    closedRef.current = true;
    callbacksRef.current.onClose();
  }, []);

  const teardown = useCallback(() => {
    stopTimer();
    stopFilmstrip();
    stopRenderLoop();
    const recorder = recorderRef.current;
    recorderRef.current = null;
    if (recorder && recorder.state !== "inactive") {
      recorder.ondataavailable = null;
      recorder.onstop = null;
      try {
        recorder.stop();
      } catch {
        /* already stopping */
      }
    }
    for (const stream of streamsRef.current) {
      stream.getTracks().forEach((track) => track.stop());
    }
    streamsRef.current = [];
    micTracksRef.current.forEach((track) => track.stop());
    micTracksRef.current = [];
    cameraStreamRef.current = null;
    canvasStreamRef.current = null;
    if (videoRef.current) videoRef.current.srcObject = null;
    if (previewRef.current) previewRef.current.removeAttribute("src");
    revokePreview();
    chunksRef.current = [];
  }, [revokePreview, stopFilmstrip, stopRenderLoop, stopTimer]);

  const drawFrame = useCallback(() => {
    const video = videoRef.current;
    const canvas = canvasRef.current;
    if (video && canvas && video.readyState >= 2 && video.videoWidth && video.videoHeight) {
      const context = canvas.getContext("2d");
      if (context) {
        const size = canvas.width;
        const scale = Math.max(size / video.videoWidth, size / video.videoHeight);
        const width = video.videoWidth * scale;
        const height = video.videoHeight * scale;
        context.save();
        if (mirrorRef.current) {
          context.translate(size, 0);
          context.scale(-1, 1);
        }
        context.drawImage(video, (size - width) / 2, (size - height) / 2, width, height);
        context.restore();
      }
    }
    rafRef.current = requestAnimationFrame(drawFrame);
  }, []);

  const startRenderLoop = useCallback(() => {
    stopRenderLoop();
    rafRef.current = requestAnimationFrame(drawFrame);
  }, [drawFrame, stopRenderLoop]);

  const captureMiniature = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const thumb = document.createElement("canvas");
    thumb.width = 64;
    thumb.height = 64;
    const context = thumb.getContext("2d");
    if (!context) return;
    context.drawImage(canvas, 0, 0, 64, 64);
    let url = "";
    try {
      url = thumb.toDataURL("image/jpeg", 0.6);
    } catch {
      return;
    }
    setFrames((current) => {
      const next = [...current, url];
      return next.length > FILMSTRIP_MAX_FRAMES
        ? next.slice(next.length - FILMSTRIP_MAX_FRAMES)
        : next;
    });
  }, []);

  const startFilmstrip = useCallback(() => {
    stopFilmstrip();
    filmstripRef.current = window.setInterval(captureMiniature, FILMSTRIP_INTERVAL_MS);
  }, [captureMiniature, stopFilmstrip]);

  const startTimer = useCallback(() => {
    stopTimer();
    timerRef.current = window.setInterval(() => {
      const value = elapsedSince(startedAtRef.current, pausedMsRef.current, pausedAtRef.current);
      elapsedRef.current = value;
      setElapsed(value);
      if (value >= RECORD_LIMIT_MS) {
        stopTimer();
        stopFilmstrip();
        sendNowRef.current();
      }
    }, 100);
  }, [stopFilmstrip, stopTimer]);

  /** `onstop` of the recorder: one valid container, then send or drop it. */
  const finalize = useCallback(
    (type: string) => {
      const duration = elapsedRef.current;
      const blob = new Blob(chunksRef.current, { type });
      chunksRef.current = [];
      recorderRef.current = null;
      stopTimer();
      stopFilmstrip();
      if (discardRef.current || sentRef.current) {
        if (discardRef.current) closeStudio();
        return;
      }
      if (duration < MIN_SEND_MS || blob.size === 0) {
        closeStudio();
        return;
      }
      sentRef.current = true;
      updatePhase("sending");
      const extension = extensionForMime(type, "video");
      const file = new File([blob], `note-${Date.now()}.${extension}`, { type });
      callbacksRef.current.onRecorded(file, duration);
      closeStudio();
    },
    [closeStudio, stopFilmstrip, stopTimer, updatePhase],
  );

  /** Stop the recorder and send the take, whatever state it is in. */
  const sendNow = useCallback(() => {
    const phaseNow = phaseRef.current;
    if (phaseNow === "loading" || phaseNow === "ready" || phaseNow === "error") {
      closeStudio();
      return;
    }
    elapsedRef.current = elapsedSince(startedAtRef.current, pausedMsRef.current, pausedAtRef.current);
    const recorder = recorderRef.current;
    stopTimer();
    stopFilmstrip();
    updatePhase("sending");
    if (!recorder) {
      finalize("video/mp4");
      return;
    }
    if (recorder.state === "inactive") {
      finalize(recorder.mimeType || "video/mp4");
      return;
    }
    try {
      recorder.stop();
    } catch {
      finalize(recorder.mimeType || "video/mp4");
    }
  }, [closeStudio, finalize, stopFilmstrip, stopTimer, updatePhase]);
  const sendNowRef = useRef(sendNow);
  sendNowRef.current = sendNow;

  const startRecording = useCallback(() => {
    if (recorderRef.current) return;
    const phaseNow = phaseRef.current;
    if (phaseNow !== "ready") return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const micTracks = micTracksRef.current.filter((track) => track.readyState === "live");
    let combined: MediaStream;
    let canvasStream: MediaStream | null = null;
    const capture = (canvas as HTMLCanvasElement & { captureStream?: (fps?: number) => MediaStream })
      .captureStream;
    if (typeof capture === "function") {
      try {
        canvasStream = canvas.captureStream(30);
      } catch {
        canvasStream = null;
      }
    }
    if (canvasStream && canvasStream.getVideoTracks().length > 0) {
      canvasStreamRef.current = canvasStream;
      streamsRef.current.push(canvasStream);
      combined = new MediaStream([...canvasStream.getVideoTracks(), ...micTracks]);
    } else {
      const camera = cameraStreamRef.current;
      if (!camera) return;
      combined = camera;
    }
    const mime = pickVideoMime();
    let recorder: MediaRecorder;
    try {
      recorder = mime
        ? new MediaRecorder(combined, {
            mimeType: mime,
            videoBitsPerSecond: 1_400_000,
            audioBitsPerSecond: 64_000,
          })
        : new MediaRecorder(combined);
    } catch {
      try {
        recorder = new MediaRecorder(combined);
      } catch (recordError) {
        const info = mediaErrorInfo(recordError);
        setError(info);
        updatePhase("error");
        callbacksRef.current.onError(info.title);
        return;
      }
    }
    chunksRef.current = [];
    recorder.ondataavailable = (event) => {
      if (event.data.size > 0) chunksRef.current.push(event.data);
    };
    recorder.onstop = () => finalize(recorder.mimeType || mime || "video/mp4");
    recorderRef.current = recorder;
    startedAtRef.current = Date.now();
    pausedMsRef.current = 0;
    pausedAtRef.current = null;
    elapsedRef.current = 0;
    discardRef.current = false;
    sentRef.current = false;
    setElapsed(0);
    setFrames([]);
    try {
      // No timeslice: WebKit writes a valid MP4 only when the recording is
      // finalised in stop(), and `requestData()` covers the paused preview.
      recorder.start();
    } catch (startError) {
      recorderRef.current = null;
      const info = mediaErrorInfo(startError);
      setError(info);
      updatePhase("error");
      callbacksRef.current.onError(info.title);
      return;
    }
    updatePhase("recording");
    startTimer();
    startFilmstrip();
  }, [finalize, startFilmstrip, startTimer, updatePhase]);

  const pauseRecording = useCallback(() => {
    const recorder = recorderRef.current;
    if (!recorder || recorder.state !== "recording") return;
    if (pausedAtRef.current === null) pausedAtRef.current = Date.now();
    elapsedRef.current = elapsedSince(startedAtRef.current, pausedMsRef.current, null);
    setElapsed(elapsedRef.current);
    stopTimer();
    try {
      recorder.pause();
    } catch {
      // Extremely old WebViews: no pause support, the take simply keeps going.
      pausedAtRef.current = null;
      startTimer();
      return;
    }
    updatePhase("paused");
    try {
      // Ask for the bytes recorded so far; the effect below turns them into a
      // best-effort looping preview. The final file is unaffected.
      recorder.requestData();
    } catch {
      /* preview will fall back to the frozen canvas frame */
    }
  }, [startTimer, stopTimer, updatePhase]);

  const resumeRecording = useCallback(() => {
    const recorder = recorderRef.current;
    if (!recorder) return;
    if (recorder.state !== "paused") return;
    if (pausedAtRef.current !== null) {
      pausedMsRef.current += Date.now() - pausedAtRef.current;
      pausedAtRef.current = null;
    }
    revokePreview();
    setPreviewPlayable(true);
    try {
      recorder.resume();
    } catch {
      return;
    }
    updatePhase("recording");
    startTimer();
    startFilmstrip();
  }, [revokePreview, startFilmstrip, startTimer, updatePhase]);

  const discardRecording = useCallback(() => {
    discardRef.current = true;
    stopTimer();
    stopFilmstrip();
    const recorder = recorderRef.current;
    if (recorder && recorder.state !== "inactive") {
      try {
        recorder.stop();
        return;
      } catch {
        /* fall through to a hard close */
      }
    }
    recorderRef.current = null;
    closeStudio();
  }, [closeStudio, stopFilmstrip, stopTimer]);

  const release = useCallback(() => {
    const phaseNow = phaseRef.current;
    if (phaseNow === "recording" || phaseNow === "paused") {
      elapsedRef.current = elapsedSince(startedAtRef.current, pausedMsRef.current, pausedAtRef.current);
      if (shouldSendOnRelease(elapsedRef.current)) sendNow();
      else discardRecording();
      return;
    }
    closeStudio();
  }, [closeStudio, discardRecording, sendNow]);

  /**
   * Clicking the big button is an explicit “stop”: keep a real take, drop an
   * accidental 300 ms stab instead of sending a useless half-second clip.
   */
  const stopFromButton = useCallback(() => {
    const duration = elapsedSince(startedAtRef.current, pausedMsRef.current, pausedAtRef.current);
    elapsedRef.current = duration;
    if (duration < MIN_SEND_MS) discardRecording();
    else sendNow();
  }, [discardRecording, sendNow]);

  const lock = useCallback(() => {
    // A swipe can cross the lock threshold while the camera is still opening:
    // keep the take and show the hands-free bar as soon as recording starts.
    const phaseNow = phaseRef.current;
    if (phaseNow === "sending" || phaseNow === "error") return;
    lockedRef.current = true;
    setLocked(true);
  }, []);

  const cancel = useCallback(() => {
    discardRecording();
  }, [discardRecording]);

  useImperativeHandle(ref, () => ({ release, lock, cancel }), [cancel, lock, release]);

  const toggleFlash = useCallback(async () => {
    const next = !flashRef.current;
    flashRef.current = next;
    setFlash(next);
    const track = cameraStreamRef.current?.getVideoTracks()[0];
    if (!track || facingRef.current !== "environment") return;
    try {
      await track.applyConstraints({
        advanced: [{ torch: next } as unknown as MediaTrackConstraintSet],
      });
    } catch {
      // No hardware torch: the button stays a no-op on the back camera.
    }
  }, []);

  const refreshCameras = useCallback(async () => {
    if (!navigator.mediaDevices?.enumerateDevices) return;
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      setCameraCount(devices.filter((device) => device.kind === "videoinput").length);
    } catch {
      /* keep the last known count */
    }
  }, []);

  const showFlipNotice = useCallback((message: string | null) => {
    setFlipNotice(message);
    if (flipNoticeTimerRef.current !== null) {
      window.clearTimeout(flipNoticeTimerRef.current);
      flipNoticeTimerRef.current = null;
    }
    if (!message) return;
    flipNoticeTimerRef.current = window.setTimeout(() => {
      flipNoticeTimerRef.current = null;
      setFlipNotice(null);
    }, 2400);
  }, []);

  const flipCamera = useCallback(async () => {
    if (flippingRef.current) return;
    const previous = cameraStreamRef.current;
    if (!previous || !navigator.mediaDevices?.getUserMedia) return;
    flippingRef.current = true;
    setSwitching(true);
    showFlipNotice(null);
    const from = facingRef.current;
    const currentDeviceId = trackDeviceId(previous.getVideoTracks()[0]);
    try {
      const result = await switchVideoNoteCamera({
        currentFacing: from,
        currentDeviceId,
        // Android WebView refuses to open the second lens while the first one
        // is still live. Only the camera track is stopped here: the microphone
        // and the canvas stream owned by the recorder keep running, so the
        // take has no gap and `MediaRecorder` is never restarted.
        stopCurrentVideo: () => {
          previous.getVideoTracks().forEach((track) => {
            try {
              track.stop();
            } catch {
              /* already stopped */
            }
          });
          streamsRef.current = streamsRef.current.filter((item) => item !== previous);
        },
        enumerateDevices: async () => {
          // Labels are only filled in after the microphone/camera permission
          // has been granted, which is why this runs after `getUserMedia`.
          const devices = await navigator.mediaDevices.enumerateDevices();
          return devices.map((device) => ({
            kind: device.kind,
            deviceId: device.deviceId,
            label: device.label,
          }));
        },
        requestStream: (constraints) =>
          captureMedia({ audio: false, video: constraints }),
        applyStream: async (stream, nextFacing) => {
          const media = stream as unknown as MediaStream;
          const video = videoRef.current;
          if (video) {
            video.srcObject = media;
            video.muted = true;
            await video.play().catch(() => undefined);
          }
          cameraStreamRef.current = media;
          streamsRef.current.push(media);
          facingRef.current = nextFacing;
          mirrorRef.current = nextFacing === "user";
          setFacing(nextFacing);
          // The torch belongs to the back lens: after a switch either turn it
          // back on for the new one or drop the button state when unsupported.
          const track = stream.getVideoTracks()[0];
          if (nextFacing !== "environment" || !trackTorchSupported(track, nextFacing)) {
            flashRef.current = false;
            setFlash(false);
          } else if (flashRef.current) {
            try {
              await track.applyConstraints?.({
                advanced: [{ torch: true } as unknown as MediaTrackConstraintSet],
              });
            } catch {
              flashRef.current = false;
              setFlash(false);
            }
          }
        },
      });
      if (!result.ok) showFlipNotice(result.error ?? tr("VideoNoteRecorder1498"));
      await refreshCameras();
    } finally {
      flippingRef.current = false;
      setSwitching(false);
    }
  }, [refreshCameras, showFlipNotice]);

  const retry = useCallback(() => {
    setError(null);
    setAttempt((value) => value + 1);
  }, []);

  // Ask the browser whether a second camera exists. Before the permission is
  // granted the list can be incomplete on Android, so this is also re-read
  // after every successful camera open and every switch.
  useEffect(() => {
    void refreshCameras();
  }, [refreshCameras]);

  // Open the camera and, on the first successful frame, start recording: the
  // overlay is only mounted by a hold, so a ready camera always means “record”.
  useEffect(() => {
    let cancelled = false;
    closedRef.current = false;
    updatePhase("loading");
    setError(null);
    setFrames([]);
    setLocked(false);
    lockedRef.current = false;

    void (async () => {
      try {
        if (typeof window !== "undefined" && !window.isSecureContext) {
          throw new Error("insecure-context");
        }
        if (!navigator.mediaDevices?.getUserMedia) throw new Error("media-devices-missing");
        const stream = await requestCamera(facingRef.current);
        if (cancelled) {
          stream.getTracks().forEach((track) => track.stop());
          return;
        }
        cameraStreamRef.current = stream;
        streamsRef.current.push(stream);
        micTracksRef.current = stream.getAudioTracks();
        const video = videoRef.current;
        if (video) {
          video.srcObject = stream;
          video.muted = true;
          await video.play().catch(() => undefined);
        }
        startRenderLoop();
        updatePhase("ready");
        startRecording();
        void refreshCameras();
      } catch (openError) {
        if (cancelled) return;
        const info = mediaErrorInfo(openError);
        setError(info);
        updatePhase("error");
      }
    })();

    return () => {
      cancelled = true;
      teardown();
    };
  }, [attempt, refreshCameras, startRecording, startRenderLoop, teardown, updatePhase]);

  // Build the paused preview once `requestData()` delivered its chunk.
  useEffect(() => {
    if (phase !== "paused") return;
    let cancelled = false;
    const handle = window.setTimeout(() => {
      if (cancelled) return;
      const recorder = recorderRef.current;
      const type = recorder?.mimeType || "video/mp4";
      const blob = new Blob(chunksRef.current.slice(), { type });
      if (blob.size === 0) {
        setPreviewPlayable(false);
        return;
      }
      const url = URL.createObjectURL(blob);
      previewUrlRef.current = url;
      setPreviewPlayable(true);
      setPreviewUrl(url);
    }, 140);
    return () => {
      cancelled = true;
      window.clearTimeout(handle);
    };
  }, [phase]);

  // Leaving the app (home button, app switcher) must release the camera.
  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState !== "hidden") return;
      discardRecording();
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, [discardRecording]);

  // Space pauses a hands-free take — but it also works while the hold is
  // still active on a desktop, so it checks the phase instead of the lock.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        discardRecording();
      } else if (event.key === "Enter") {
        event.preventDefault();
        sendNow();
      } else if (event.code === "Space") {
        const phaseNow = phaseRef.current;
        if (phaseNow !== "recording" && phaseNow !== "paused") return;
        event.preventDefault();
        if (phaseNow === "recording") pauseRecording();
        else resumeRecording();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [discardRecording, pauseRecording, resumeRecording, sendNow]);

  // Unmuting iOS revokes the “muted autoplay” allowance, so restart the loop
  // explicitly from the same tap.
  useEffect(() => {
    const el = previewRef.current;
    if (!el || previewMuted) return;
    void el.play().catch(() => undefined);
  }, [previewMuted]);

  const progress = recordProgress(elapsed);
  const frameIndex =
    frames.length > 0
      ? Math.min(frames.length - 1, Math.floor(elapsed / FILMSTRIP_INTERVAL_MS))
      : -1;
  const pull = gesture.active && !locked ? lockPull(gesture.dy) : 0;
  const slide = gesture.active && !locked ? cancelSlide(gesture.dx) : 0;
  const recording = phase === "recording" || phase === "paused";
  const flipState = flipButtonState(cameraCount, switching, phase);

  // Native selection stays off for the whole take: a long hold on a phone
  // otherwise starts a range (and the iOS "Скопировать | Найти | Перевести"
  // bar) behind the controls. The composer holds the same guard during the
  // press; the counter keeps both balanced.
  useEffect(() => {
    beginTouchHold();
    clearTextSelectionDeferred();
    return () => {
      endTouchHold();
      if (flipNoticeTimerRef.current !== null) {
        window.clearTimeout(flipNoticeTimerRef.current);
        flipNoticeTimerRef.current = null;
      }
    };
  }, []);

  return createPortal(
    <div
      className={`note-studio${ringLight ? " ring-light" : ""}${locked ? " is-locked" : ""}`}
      role="dialog"
      aria-modal="true"
      aria-label={tr("VideoNoteRecorder1499")}
      onContextMenu={(event) => event.preventDefault()}
      {...{
        onSelectStart: (event: { preventDefault: () => void }) => event.preventDefault(),
      }}
    >
      <div className="note-studio-head">
        <span className="note-studio-brand">
          <span className="note-studio-brand-dot" />
          {tr("VideoNoteRecorder1500")}
        </span>
        <button
          type="button"
          className="note-studio-close"
          aria-label={tr("CallStartModal216")}
          onClick={cancel}
        >
          <Icon name="x" size={20} />
        </button>
      </div>

      <div className="note-studio-stage">
        <div className="note-studio-circle-wrap">
          <div className="note-studio-circle">
            <video
              ref={videoRef}
              className="note-studio-source"
              autoPlay
              muted
              playsInline
              {...{ "webkit-playsinline": "true" }}
            />
            <canvas
              ref={canvasRef}
              className="note-studio-canvas"
              width={CANVAS_SIZE}
              height={CANVAS_SIZE}
            />
            {phase === "paused" && previewUrl && previewPlayable && (
              <video
                ref={previewRef}
                className="note-studio-preview"
                src={previewUrl}
                autoPlay
                loop
                muted={previewMuted}
                playsInline
                onError={() => setPreviewPlayable(false)}
                {...{ "webkit-playsinline": "true" }}
              />
            )}
            {phase === "loading" && <div className="note-studio-skeleton" />}
            {phase === "sending" && (
              <div className="note-studio-sending">
                <span className="note-studio-spinner" />
                {tr("LanDevicePairing598")}
              </div>
            )}
            {phase === "error" && (
              <div className="note-studio-error">
                <Icon name="alert" size={26} />
                <strong>{error?.title ?? tr("PhotoCameraModal898")}</strong>
                <span>{error?.hint}</span>
                <div className="note-studio-error-actions">
                  <button type="button" onClick={retry}>
                    {tr("MessageBubble796")}
                  </button>
                  <button type="button" onClick={onPickFile}>
                    {tr("VideoNoteRecorder1501")}
                  </button>
                </div>
              </div>
            )}
            {phase === "paused" && previewUrl && previewPlayable && (
              <button
                type="button"
                className="note-studio-volume"
                aria-label={previewMuted ? tr("ChatView342") : tr("VideoNoteRecorder1502")}
                onClick={() => setPreviewMuted((value) => !value)}
              >
                <Icon name={previewMuted ? "volume-x" : "volume-2"} size={18} />
              </button>
            )}
          </div>
          <svg className="note-studio-ring" viewBox="0 0 100 100" aria-hidden="true">
            <circle className="note-studio-ring-track" cx="50" cy="50" r="48" />
            <circle
              className="note-studio-ring-progress"
              cx="50"
              cy="50"
              r="48"
              strokeDasharray={RING_LENGTH}
              strokeDashoffset={RING_LENGTH * (1 - progress)}
            />
          </svg>
        </div>
        {phase === "paused" && !previewPlayable && (
          <div className="note-studio-preview-hint">
            {tr("VideoNoteRecorder1503")}
          </div>
        )}
        {flipNotice && (
          <div className="note-studio-flip-error" role="status">
            {flipNotice}
          </div>
        )}
      </div>

      {phase !== "error" && (
        <>
          {phase === "paused" && (
            <div className="note-studio-preview-bar">
              <button
                type="button"
                className="note-studio-chip danger"
                aria-label={tr("BridgeSettings167")}
                onClick={discardRecording}
              >
                <Icon name="trash" size={20} />
              </button>
              <div className="note-studio-filmstrip">
                {frames.length === 0 && <span className="note-studio-filmstrip-empty" />}
                {frames.map((frame, index) => (
                  <span
                    key={`${index}-${frame.slice(-12)}`}
                    className={`note-studio-frame${index === frameIndex ? " active" : ""}`}
                  >
                    <img src={frame} alt="" />
                  </span>
                ))}
              </div>
              <button
                type="button"
                className="note-studio-chip"
                aria-label={tr("VideoNoteRecorder1504")}
                onClick={resumeRecording}
              >
                <Icon name="video-note" size={20} />
              </button>
              <button
                type="button"
                className="note-studio-send"
                aria-label={tr("ChannelComments242")}
                onClick={sendNow}
              >
                <Icon name="send-up" size={22} />
              </button>
            </div>
          )}

          <div className="note-studio-bar">
            <div className="note-studio-side">
              <div className="note-studio-tools">
                {flipState.visible && (
                  <button
                    type="button"
                    className={`note-studio-chip${switching ? " is-switching" : ""}`}
                    aria-label={tr("CallOverlay204")}
                    title={tr("CallOverlay204")}
                    disabled={flipState.disabled}
                    onClick={() => void flipCamera()}
                  >
                    <Icon name="camera-flip" size={20} />
                  </button>
                )}
                <button
                  type="button"
                  className={`note-studio-chip${flash ? " is-on" : ""}`}
                  aria-label={tr("PhotoCameraModal902")}
                  title={tr("PhotoCameraModal902")}
                  onClick={() => void toggleFlash()}
                >
                  <Icon name={flash ? "flash-off" : "flash"} size={20} />
                </button>
              </div>
              <div className="note-studio-readout">
                <span className="note-studio-dot" />
                <span className="note-studio-clock">{formatRecordClock(elapsed)}</span>
                {locked ? (
                  <button
                    type="button"
                    className="note-studio-cancel-link"
                    onClick={discardRecording}
                  >
                    {tr("ChatInfoModal289")}
                  </button>
                ) : (
                  <span
                    className="note-studio-cancel-hint"
                    style={{
                      transform: `translateX(${(-slide * 18).toFixed(1)}px)`,
                      opacity: 0.55 + slide * 0.45,
                    }}
                  >
                    <Icon name="chevron-left" size={14} />
                    {tr("Composer373")}
                  </span>
                )}
              </div>
            </div>

            <div className="note-studio-actions">
              {!locked && recording && (
                <div
                  className="note-studio-lock"
                  style={{
                    transform: `translateY(${(-10 * pull).toFixed(1)}px)`,
                    opacity: 0.45 + pull * 0.55,
                  }}
                >
                  <span className="note-studio-lock-badge">
                    <Icon name="lock" size={15} />
                  </span>
                  <span>{tr("VideoNoteRecorder1505")}</span>
                </div>
              )}
              {locked && phase === "recording" && (
                <button
                  type="button"
                  className="note-studio-chip large"
                  aria-label={tr("AudioFilePlayer122")}
                  title={tr("AudioFilePlayer122")}
                  onClick={pauseRecording}
                >
                  <Icon name="pause" size={22} />
                </button>
              )}
              {locked && phase === "paused" && (
                <button
                  type="button"
                  className="note-studio-chip large"
                  aria-label={tr("ForgotPasswordModal508")}
                  title={tr("ForgotPasswordModal508")}
                  onClick={resumeRecording}
                >
                  <Icon name="play" size={22} />
                </button>
              )}
              {locked ? (
                <button
                  type="button"
                  className="note-studio-send"
                  aria-label={tr("ChannelComments242")}
                  title={tr("ChannelComments242")}
                  onClick={sendNow}
                >
                  <Icon name="send-up" size={24} />
                </button>
              ) : (
                <button
                  type="button"
                  className="note-studio-record"
                  aria-label={tr("VideoNoteRecorder1506")}
                  title={tr("VideoNoteRecorder1507")}
                  onClick={stopFromButton}
                >
                  <span />
                </button>
              )}
            </div>
          </div>
        </>
      )}
    </div>,
    document.body,
  );
});

export default VideoNoteRecorder;

/**
 * Open the camera with progressively looser constraints. iOS refuses some
 * `ideal` combinations with `OverconstrainedError`, and a desktop webcam may
 * have no microphone at all — neither must block the video note.
 */
async function requestCamera(facing: Facing): Promise<MediaStream> {
  const audio: MediaTrackConstraints = { echoCancellation: true, noiseSuppression: true };
  const candidates: MediaTrackConstraints[] = [
    {
      facingMode: facing,
      width: { ideal: 640 },
      height: { ideal: 640 },
      frameRate: { ideal: 30, max: 30 },
    },
    { facingMode: facing },
    {},
  ];
  let lastError: unknown = null;
  for (const video of candidates) {
    try {
      return await captureMedia({ audio, video });
    } catch (error) {
      lastError = error;
      const name = (error as { name?: string } | null)?.name ?? "";
      if (name === "NotAllowedError" || name === "SecurityError" || name === "NotReadableError") {
        throw error;
      }
      if (name === "NotFoundError") {
        try {
          return await captureMedia({ audio: false, video });
        } catch (videoError) {
          lastError = videoError;
          const videoName = (videoError as { name?: string } | null)?.name ?? "";
          if (
            videoName === "NotAllowedError" ||
            videoName === "SecurityError" ||
            videoName === "NotReadableError"
          ) {
            throw videoError;
          }
        }
      }
    }
  }
  throw lastError ?? new Error("camera-unavailable");
}
