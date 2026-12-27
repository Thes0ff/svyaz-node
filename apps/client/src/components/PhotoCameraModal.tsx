import { t as tr } from "../i18n.ts";
// In-app photo camera for the Android `+` menu.
//
// A `<input type="file" accept="image/*" capture="environment">` is unreliable
// inside an Android WebView: WRY usually drops `capture` and opens the document
// picker, and the native project (`gen/android`) is generated, untracked and not
// patched by any build script — a Kotlin `ACTION_IMAGE_CAPTURE` handler would be
// lost on the next `tauri android init`. So the camera is a small React overlay
// on top of `getUserMedia`: a live viewfinder, flip, torch / screen light and a
// shutter that returns one JPEG `File`. From there the ordinary composer
// pipeline takes over (preview chip → EXIF/GPS stripping → E2E upload).

import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

import { mediaErrorInfo, mediaErrorMessage, type MediaErrorInfo } from "../mediaErrors";
import { captureMedia } from "../permissions";
import Icon from "./Icon";

type Facing = "user" | "environment";

export interface PhotoCameraModalProps {
  onCaptured: (file: File) => void;
  onClose: () => void;
  onError: (message: string) => void;
}

interface Shot {
  url: string;
  file: File;
}

export default function PhotoCameraModal({ onCaptured, onClose, onError }: PhotoCameraModalProps) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const streamRef = useRef<MediaStream | null>(null);
  const facingRef = useRef<Facing>("environment");
  const shotUrlRef = useRef<string | null>(null);
  const shotRef = useRef<Shot | null>(null);
  const closedRef = useRef(false);
  const flippingRef = useRef(false);

  const [phase, setPhase] = useState<"loading" | "ready" | "error">("loading");
  const [error, setError] = useState<MediaErrorInfo | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [facing, setFacing] = useState<Facing>("environment");
  const [torch, setTorch] = useState(false);
  const [torchSupported, setTorchSupported] = useState(false);
  const [light, setLight] = useState(false);
  const [canFlip, setCanFlip] = useState(false);
  const [shot, setShot] = useState<Shot | null>(null);

  const stopStream = useCallback(() => {
    const stream = streamRef.current;
    streamRef.current = null;
    if (stream) stream.getTracks().forEach((track) => track.stop());
    if (videoRef.current) videoRef.current.srcObject = null;
    setTorch(false);
    setTorchSupported(false);
  }, []);

  const revokeShot = useCallback(() => {
    if (shotUrlRef.current) {
      URL.revokeObjectURL(shotUrlRef.current);
      shotUrlRef.current = null;
    }
    shotRef.current = null;
    setShot(null);
  }, []);

  const close = useCallback(() => {
    if (closedRef.current) return;
    closedRef.current = true;
    stopStream();
    onClose();
  }, [onClose, stopStream]);

  // Attach a stream to the (always mounted) viewfinder and probe the hardware.
  const showStream = useCallback(async (stream: MediaStream, target: Facing) => {
    streamRef.current = stream;
    const video = videoRef.current;
    if (video) {
      video.srcObject = stream;
      video.muted = true;
      await video.play().catch(() => undefined);
    }
    facingRef.current = target;
    setFacing(target);
    const track = stream.getVideoTracks()[0];
    let torchCapable = false;
    try {
      const capabilities = track?.getCapabilities?.() as { torch?: boolean } | undefined;
      torchCapable = target === "environment" && Boolean(capabilities?.torch);
    } catch {
      torchCapable = false;
    }
    setTorchSupported(torchCapable);
  }, []);

  const openCamera = useCallback(async () => {
    const candidates: MediaTrackConstraints[] = [
      {
        facingMode: { ideal: "environment" },
        width: { ideal: 1920 },
        height: { ideal: 1080 },
      },
      { width: { ideal: 1280 }, height: { ideal: 720 } },
      {},
    ];
    let lastError: unknown = null;
    for (const video of candidates) {
      try {
        return await captureMedia({ audio: false, video });
      } catch (candidateError) {
        lastError = candidateError;
        const name = (candidateError as { name?: string } | null)?.name ?? "";
        if (name === "NotAllowedError" || name === "SecurityError" || name === "NotReadableError") {
          throw candidateError;
        }
      }
    }
    throw lastError ?? new Error("camera-unavailable");
  }, []);

  // Mount: open the rear camera once the Android grant is in place.
  useEffect(() => {
    let cancelled = false;
    closedRef.current = false;
    setPhase("loading");
    setError(null);
    void (async () => {
      try {
        if (typeof window !== "undefined" && !window.isSecureContext) {
          throw new Error("insecure-context");
        }
        if (!navigator.mediaDevices?.getUserMedia) throw new Error("media-devices-missing");
        const stream = await openCamera();
        if (cancelled) {
          stream.getTracks().forEach((track) => track.stop());
          return;
        }
        await showStream(stream, "environment");
        if (!cancelled) setPhase("ready");
      } catch (openError) {
        if (cancelled) return;
        setError(mediaErrorInfo(openError));
        setPhase("error");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [attempt, openCamera, showStream]);

  // Which cameras exist? One webcam (a laptop, some tablets) hides the flip.
  useEffect(() => {
    if (!navigator.mediaDevices?.enumerateDevices) return;
    let cancelled = false;
    void navigator.mediaDevices
      .enumerateDevices()
      .then((devices) => {
        if (!cancelled) setCanFlip(devices.filter((device) => device.kind === "videoinput").length > 1);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  // Leaving the app releases the camera. A finished shot survives the trip.
  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState !== "hidden") return;
      // Nothing open yet: the OS permission sheet can briefly hide the WebView,
      // and closing here would kill the overlay before the viewfinder appears.
      if (!streamRef.current && !shotRef.current) return;
      stopStream();
      if (!shotRef.current) close();
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, [close, stopStream]);

  // Unmount: no track and no object URL may outlive the overlay.
  useEffect(() => {
    return () => {
      closedRef.current = true;
      const stream = streamRef.current;
      streamRef.current = null;
      if (stream) stream.getTracks().forEach((track) => track.stop());
      if (shotUrlRef.current) URL.revokeObjectURL(shotUrlRef.current);
      shotUrlRef.current = null;
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        close();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [close]);

  async function flipCamera() {
    if (flippingRef.current || !streamRef.current) return;
    flippingRef.current = true;
    const target: Facing = facingRef.current === "user" ? "environment" : "user";
    try {
      const stream = await captureMedia({
        audio: false,
        video: {
          facingMode: { exact: target },
          width: { ideal: 1920 },
          height: { ideal: 1080 },
        },
      });
      // Stop the old track only after the new camera is live, otherwise some
      // WebViews refuse to open the second lens.
      const previous = streamRef.current;
      previous?.getTracks().forEach((track) => track.stop());
      setLight(false);
      await showStream(stream, target);
    } catch {
      // Keep the current camera; flipping is never worth an error banner.
    } finally {
      flippingRef.current = false;
    }
  }

  async function toggleFlash() {
    if (facingRef.current === "environment") {
      const next = !torch;
      setTorch(next);
      const track = streamRef.current?.getVideoTracks()[0];
      if (!track) return;
      try {
        await track.applyConstraints({
          advanced: [{ torch: next } as unknown as MediaTrackConstraintSet],
        });
      } catch {
        // No hardware torch behind this lens: the toggle simply stays a no-op.
      }
      return;
    }
    // Front camera: the screen itself is the softbox (a real white veil over
    // the viewfinder), which is what phone camera apps do.
    setLight((value) => !value);
  }

  function takePhoto() {
    const video = videoRef.current;
    if (!video || !video.videoWidth || !video.videoHeight) return;
    const naturalWidth = video.videoWidth;
    const naturalHeight = video.videoHeight;
    const scale = Math.min(1, 1920 / Math.max(naturalWidth, naturalHeight));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(naturalWidth * scale));
    canvas.height = Math.max(1, Math.round(naturalHeight * scale));
    const context = canvas.getContext("2d");
    if (!context) return;
    try {
      // The frame is saved unmirrored (what the sensor saw), the preview alone
      // is flipped for the front camera.
      context.drawImage(video, 0, 0, canvas.width, canvas.height);
      canvas.toBlob(
        (blob) => {
          if (!blob) {
            const message = mediaErrorMessage(new Error(tr("PhotoCameraModal896")));
            onError(message);
            return;
          }
          revokeShot();
          const file = new File([blob], `photo-${Date.now()}.jpg`, { type: "image/jpeg" });
          const url = URL.createObjectURL(file);
          shotUrlRef.current = url;
          const next: Shot = { url, file };
          shotRef.current = next;
          setShot(next);
        },
        "image/jpeg",
        0.92,
      );
    } catch (captureError) {
      onError(mediaErrorMessage(captureError));
    }
  }

  function retake() {
    revokeShot();
    // The camera may have been released while the app was in the background;
    // re-open it so the next shutter press has live frames.
    if (!streamRef.current) setAttempt((value) => value + 1);
  }

  function sendShot() {
    const current = shotRef.current;
    if (!current) return;
    stopStream();
    revokeShot();
    onCaptured(current.file);
    close();
  }

  const flashOn = facing === "environment" ? torch : light;
  const showTorchButton = facing === "user" || torchSupported;

  return createPortal(
    <div
      className="note-studio photo-studio"
      role="dialog"
      aria-modal="true"
      aria-label={tr("CallOverlay190")}
    >
      <div className="note-studio-head">
        <span className="note-studio-brand">
          <span className="note-studio-brand-dot" />
          {tr("CallOverlay190")}
        </span>
        <button type="button" className="note-studio-close" aria-label={tr("CallStartModal216")} onClick={close}>
          <Icon name="x" size={20} />
        </button>
      </div>

      <div className="photo-studio-stage">
        <div className="photo-studio-frame">
          <video
            ref={videoRef}
            className={`photo-studio-video${facing === "user" ? " mirrored" : ""}`}
            autoPlay
            muted
            playsInline
            {...{ "webkit-playsinline": "true" }}
          />
          {shot && <img className="photo-studio-shot" src={shot.url} alt={tr("PhotoCameraModal897")} />}
          {phase === "loading" && <div className="note-studio-skeleton" />}
          {phase === "error" && (
            <div className="note-studio-error">
              <Icon name="alert" size={26} />
              <strong>{error?.title ?? tr("PhotoCameraModal898")}</strong>
              <span>{error?.hint}</span>
              <div className="note-studio-error-actions">
                <button
                  type="button"
                  onClick={() => {
                    stopStream();
                    setAttempt((value) => value + 1);
                  }}
                >
                  {tr("MessageBubble796")}
                </button>
                <button type="button" onClick={close}>
                  {tr("CallStartModal216")}
                </button>
              </div>
            </div>
          )}
          {light && !shot && <div className="photo-studio-light" aria-hidden="true" />}
        </div>
      </div>

      {shot ? (
        <div className="note-studio-bar photo-studio-bar is-shot">
          <button
            type="button"
            className="note-studio-chip"
            aria-label={tr("PhotoCameraModal899")}
            title={tr("PhotoCameraModal899")}
            onClick={retake}
          >
            <Icon name="refresh" size={20} />
          </button>
          <span className="photo-studio-note">{tr("PhotoCameraModal900")}</span>
          <button
            type="button"
            className="note-studio-send"
            aria-label={tr("PhotoCameraModal901")}
            title={tr("ChannelComments242")}
            onClick={sendShot}
          >
            <Icon name="send-up" size={22} />
          </button>
        </div>
      ) : (
        <div className="note-studio-bar photo-studio-bar">
          <div className="photo-studio-tools">
            {canFlip && (
              <button
                type="button"
                className="note-studio-chip"
                aria-label={tr("CallOverlay204")}
                title={tr("CallOverlay204")}
                onClick={() => void flipCamera()}
              >
                <Icon name="camera-flip" size={20} />
              </button>
            )}
            {showTorchButton && (
              <button
                type="button"
                className={`note-studio-chip${flashOn ? " is-on" : ""}`}
                aria-label={facing === "user" ? tr("PhotoCameraModal902") : tr("PhotoCameraModal903")}
                title={facing === "user" ? tr("PhotoCameraModal902") : tr("PhotoCameraModal903")}
                onClick={() => void toggleFlash()}
              >
                <Icon name={flashOn ? "flash-off" : "flash"} size={20} />
              </button>
            )}
          </div>
          <button
            type="button"
            className="photo-studio-shutter"
            aria-label={tr("PhotoCameraModal904")}
            title={tr("PhotoCameraModal904")}
            disabled={phase !== "ready" || Boolean(shot)}
            onClick={takePhoto}
          >
            <span />
          </button>
          <span className="photo-studio-tail" aria-hidden="true" />
        </div>
      )}
    </div>,
    document.body,
  );
}
