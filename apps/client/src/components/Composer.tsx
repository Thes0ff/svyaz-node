import { useEffect, useRef, useState } from "react";
import { attachSurface, mediaKindForFile, readAttachEnv } from "../attach";
import { isTauri } from "../bridge";
import { extensionForMime, pickAudioMime, WavVoiceRecorder } from "../media";
import { mediaErrorMessage } from "../mediaErrors";
import { ensureAndroidMediaPermission } from "../mediaPermission";
import {
  HOLD_DELAY_MS,
  MIN_SEND_MS,
  RECORD_HINT_MS,
  RECORD_LIMIT_MS,
  RECORD_MODE_STORAGE_KEY,
  TAP_MAX_MOVE_PX,
  cancelSlide,
  classifySwipe,
  distanceMoved,
  formatVoiceClock,
  isTapGesture,
  lockPull,
  modeHint,
  readRecordMode,
  toggleRecordMode,
  type RecordMode,
} from "../recordGestures";
import { beginTouchHold, clearTextSelectionDeferred, endTouchHold } from "../selection";
import type { MediaKind, MessageView } from "../types";
import EmojiPicker from "./EmojiPicker";
import Icon from "./Icon";
import PhotoCameraModal from "./PhotoCameraModal";
import {
  CloseIcon,
  FileIcon,
  ImageIcon,
  MusicIcon,
  PlusCircleIcon,
  SendIcon,
  SmileIcon,
} from "./icons";
import VideoNoteRecorder, {
  type VideoNoteGesture,
  type VideoNoteRecorderHandle,
} from "./VideoNoteRecorder";

export interface PendingMedia {
  kind: MediaKind;
  file: File;
  durationMs?: number;
}

interface Attachment extends PendingMedia {
  id: string;
  previewUrl?: string;
}

/** Everything captured by one hold: the stream plus whichever recorder won. */
interface VoiceCapture {
  stream: MediaStream;
  recorder: MediaRecorder | null;
  wav: WavVoiceRecorder | null;
  chunks: Blob[];
  startedAt: number;
}

interface VoiceTake {
  blob: Blob;
  type: string;
  durationMs: number;
}

interface PressState {
  pointerId: number;
  startX: number;
  startY: number;
  at: number;
  mode: RecordMode;
  armed: boolean;
  cancelled: boolean;
  locked: boolean;
  holdTimer: number | null;
  target: HTMLButtonElement;
}

function newId(): string {
  return `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

function storedRecordMode(): RecordMode {
  try {
    return readRecordMode(window.localStorage.getItem(RECORD_MODE_STORAGE_KEY));
  } catch {
    return "voice";
  }
}

function releasePointer(target: HTMLButtonElement, pointerId: number) {
  try {
    if (target.hasPointerCapture(pointerId)) target.releasePointerCapture(pointerId);
  } catch {
    /* the element is already gone */
  }
}

/** Resolve a `MediaRecorder` stop into a finished blob (data lands first). */
function stopRecorder(recorder: MediaRecorder, chunks: Blob[]): Promise<Blob> {
  return new Promise((resolve) => {
    const done = () => {
      resolve(new Blob(chunks, { type: recorder.mimeType || "audio/mp4" }));
    };
    if (recorder.state === "inactive") {
      done();
      return;
    }
    recorder.addEventListener("stop", done, { once: true });
    try {
      recorder.stop();
    } catch {
      done();
    }
  });
}

export default function Composer({
  busy,
  replyTo,
  replyAuthor,
  onCancelReply,
  onSendText,
  onSendMedia,
  onTyping,
  onError,
  draft,
  draftKey,
  onSaveDraft,
  placeholder = "Сообщение",
}: {
  busy: boolean;
  replyTo: MessageView | null;
  replyAuthor?: string;
  onCancelReply: () => void;
  onSendText: (body: string) => Promise<boolean>;
  onSendMedia: (items: PendingMedia[], caption: string) => Promise<boolean>;
  onTyping: () => void;
  onError: (message: string) => void;
  draft: string;
  draftKey: string;
  onSaveDraft: (value: string) => void;
  /** Input placeholder; channels show «Опубликовать пост…». */
  placeholder?: string;
}) {
  const photoRef = useRef<HTMLInputElement | null>(null);
  const iosRef = useRef<HTMLInputElement | null>(null);
  const audioRef = useRef<HTMLInputElement | null>(null);
  const noteFileRef = useRef<HTMLInputElement | null>(null);
  const fileRef = useRef<HTMLInputElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const attachRef = useRef<HTMLDivElement | null>(null);
  const formRef = useRef<HTMLFormElement | null>(null);

  const [text, setText] = useState(draft);
  const [attachments, setAttachments] = useState<Attachment[]>([]);
  const [dragging, setDragging] = useState(false);
  const [emojiOpen, setEmojiOpen] = useState(false);
  const [attachOpen, setAttachOpen] = useState(false);
  const [cameraOpen, setCameraOpen] = useState(false);
  // iPhone/iPad (PWA or browser) already gets a system sheet from any file
  // input, so `+` must not stack our popover on top of it.
  const [surface] = useState(() =>
    attachSurface(
      readAttachEnv(typeof navigator === "undefined" ? null : navigator, isTauri()),
    ),
  );

  // --- unified record control ------------------------------------------------
  const [recordMode, setRecordMode] = useState<RecordMode>(storedRecordMode);
  const [hintNonce, setHintNonce] = useState(0);
  const [hintOpen, setHintOpen] = useState(false);
  const [gesture, setGesture] = useState<VideoNoteGesture>({ active: false, dx: 0, dy: 0 });
  const pressRef = useRef<PressState | null>(null);
  const hintTimerRef = useRef<number | null>(null);
  // A long hold must never start a native text selection (iOS shows its
  // "Скопировать | Найти | Перевести" bar over the recorder). The counter in
  // `selection.ts` is shared, so the studio's own lifetime hold and this one
  // are released independently.
  const selectionHoldRef = useRef(false);

  // --- voice notes -----------------------------------------------------------
  const [voicePhase, setVoicePhase] = useState<"idle" | "recording" | "preview" | "sending">(
    "idle",
  );
  const [voiceStarting, setVoiceStarting] = useState(false);
  const [voiceElapsed, setVoiceElapsed] = useState(0);
  const [voiceLevel, setVoiceLevel] = useState(0);
  const [voiceLocked, setVoiceLocked] = useState(false);
  const [voiceTake, setVoiceTake] = useState<VoiceTake | null>(null);
  const [voicePreviewUrl, setVoicePreviewUrl] = useState<string | null>(null);
  const [voicePlaying, setVoicePlaying] = useState(false);
  const voiceRef = useRef<VoiceCapture | null>(null);
  const voiceCancelledRef = useRef(false);
  const voiceTimerRef = useRef<number | null>(null);
  const levelRef = useRef<{ context: AudioContext; source: MediaStreamAudioSourceNode } | null>(
    null,
  );
  const levelRafRef = useRef<number | null>(null);
  const voicePreviewUrlRef = useRef<string | null>(null);
  const audioPreviewRef = useRef<HTMLAudioElement | null>(null);

  // --- video circles ---------------------------------------------------------
  const [noteOpen, setNoteOpen] = useState(false);
  const noteRef = useRef<VideoNoteRecorderHandle | null>(null);
  // A swipe that crosses the threshold before the studio has mounted: the
  // action must survive the React render, otherwise the take runs to 60 s.
  const pendingNoteActionRef = useRef<"cancel" | "release" | null>(null);

  // Drafts are local-only and per chat: restore on chat switch, then persist
  // with a short debounce while the user types.
  useEffect(() => {
    setText(draft);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draftKey]);

  useEffect(() => {
    const handle = window.setTimeout(() => onSaveDraft(text), 300);
    return () => window.clearTimeout(handle);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [text, draftKey]);

  // Publish the real composer height so floating UI (the PWA install hint) can
  // stay just above it — a fixed offset would be wrong once the field grows.
  useEffect(() => {
    const el = formRef.current;
    if (!el) return;
    const publish = () => {
      document.documentElement.style.setProperty(
        "--composer-height",
        `${Math.round(el.getBoundingClientRect().height)}px`,
      );
    };
    publish();
    const observer = new ResizeObserver(publish);
    observer.observe(el);
    window.addEventListener("resize", publish);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", publish);
      document.documentElement.style.removeProperty("--composer-height");
    };
  }, []);

  // The input grows from one line up to the CSS `max-height`; beyond that it
  // scrolls. The bounds come from CSS so the compact mobile pill and the roomier
  // desktop field share the same code.
  useEffect(() => {
    const el = inputRef.current;
    if (!el) return;
    el.style.height = "auto";
    const styles = window.getComputedStyle(el);
    const min = Number.parseFloat(styles.minHeight) || 0;
    const max = Number.parseFloat(styles.maxHeight) || Number.POSITIVE_INFINITY;
    const next = Math.min(Math.max(el.scrollHeight, min), max);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > max ? "auto" : "hidden";
  }, [text, voicePhase]);

  // The attachment sheet is a popover: close it on an outside tap or Escape so
  // it never traps the user on a phone.
  useEffect(() => {
    if (!attachOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (target && attachRef.current?.contains(target)) return;
      setAttachOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setAttachOpen(false);
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [attachOpen]);

  // --- voice helpers ---------------------------------------------------------

  function stopVoiceTimer() {
    if (voiceTimerRef.current !== null) {
      window.clearInterval(voiceTimerRef.current);
      voiceTimerRef.current = null;
    }
  }

  function stopLevelMeter() {
    if (levelRafRef.current !== null) {
      cancelAnimationFrame(levelRafRef.current);
      levelRafRef.current = null;
    }
    const meter = levelRef.current;
    levelRef.current = null;
    if (meter) {
      try {
        meter.source.disconnect();
      } catch {
        /* already detached */
      }
      void meter.context.close().catch(() => undefined);
    }
    setVoiceLevel(0);
  }

  /** Live microphone bar: RMS of the time-domain samples, 0..1. */
  function startLevelMeter(stream: MediaStream) {
    stopLevelMeter();
    const Ctor =
      window.AudioContext ??
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!Ctor) return;
    try {
      const context = new Ctor();
      const source = context.createMediaStreamSource(stream);
      const analyser = context.createAnalyser();
      analyser.fftSize = 512;
      analyser.smoothingTimeConstant = 0.6;
      source.connect(analyser);
      levelRef.current = { context, source };
      const data = new Uint8Array(analyser.fftSize);
      const tick = () => {
        analyser.getByteTimeDomainData(data);
        let sum = 0;
        for (let index = 0; index < data.length; index += 1) {
          const value = (data[index] - 128) / 128;
          sum += value * value;
        }
        const rms = Math.sqrt(sum / data.length);
        setVoiceLevel(Math.min(1, rms * 3.2));
        levelRafRef.current = requestAnimationFrame(tick);
      };
      tick();
    } catch {
      // The level meter is decorative; recording must not depend on it.
    }
  }

  function revokeVoicePreview() {
    if (audioPreviewRef.current) audioPreviewRef.current.pause();
    if (voicePreviewUrlRef.current) {
      URL.revokeObjectURL(voicePreviewUrlRef.current);
      voicePreviewUrlRef.current = null;
    }
    setVoicePreviewUrl(null);
    setVoicePlaying(false);
  }

  async function startVoiceRecording() {
    if (voiceRef.current) return;
    if (typeof window !== "undefined" && !window.isSecureContext) {
      onError(
        "Камера и микрофон работают только по HTTPS. Откройте «Связь» по HTTPS-адресу вашего сервера.",
      );
      return;
    }
    if (!navigator.mediaDevices?.getUserMedia) {
      onError("Запись звука недоступна в этом браузере.");
      return;
    }
    setVoiceStarting(true);
    await ensureAndroidMediaPermission();
    // The hold had to keep the finger down while the system asked for the
    // permission; a release in the meantime is a cancel, not a recording.
    if (!pressRef.current?.armed) {
      setVoiceStarting(false);
      return;
    }
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true },
      });
    } catch (error) {
      setVoiceStarting(false);
      onError(`Микрофон недоступен: ${mediaErrorMessage(error)}`);
      return;
    }
    // The permission dialog or a slow device can outlive the hold: a stream that
    // arrives after the finger is up must never start a take on its own.
    if (!pressRef.current?.armed) {
      stream.getTracks().forEach((track) => track.stop());
      setVoiceStarting(false);
      return;
    }
    setVoiceStarting(false);
    const capture: VoiceCapture = {
      stream,
      recorder: null,
      wav: null,
      chunks: [],
      startedAt: Date.now(),
    };
    voiceRef.current = capture;
    voiceCancelledRef.current = false;
    setVoiceElapsed(0);
    setVoiceLevel(0);
    setVoicePhase("recording");
    startLevelMeter(stream);

    const mimeType = pickAudioMime();
    if (!mimeType) {
      // Android WebView without MP4/AAC recording: WAV is the only format
      // that is guaranteed to play in iOS Safari.
      const wav = new WavVoiceRecorder(stream);
      try {
        await wav.start();
      } catch (error) {
        voiceRef.current = null;
        stopLevelMeter();
        stream.getTracks().forEach((track) => track.stop());
        setVoicePhase("idle");
        setVoiceStarting(false);
        onError(`Микрофон недоступен: ${mediaErrorMessage(error)}`);
        return;
      }
      capture.wav = wav;
    } else {
      let recorder: MediaRecorder;
      try {
        recorder = new MediaRecorder(stream, {
          mimeType,
          audioBitsPerSecond: 64_000,
        });
      } catch {
        // Never hand MediaRecorder an unsupported `mimeType` twice.
        recorder = new MediaRecorder(stream);
      }
      recorder.ondataavailable = (event) => {
        if (event.data.size > 0) capture.chunks.push(event.data);
      };
      capture.recorder = recorder;
      // No timeslice: WebKit only finalises a valid MP4 container on stop().
      recorder.start();
    }

    voiceTimerRef.current = window.setInterval(() => {
      const active = voiceRef.current;
      if (!active) return;
      const elapsed = Math.min(Date.now() - active.startedAt, RECORD_LIMIT_MS);
      setVoiceElapsed(elapsed);
      if (elapsed >= RECORD_LIMIT_MS) {
        void finishVoice("send");
      }
    }, 100);
  }

  /**
   * Stop the active take and either send it, open the preview (a locked note
   * the user wants to listen to first) or drop it. Always releases the mic.
   */
  async function finishVoice(mode: "send" | "preview" | "discard") {
    const capture = voiceRef.current;
    if (!capture) return;
    voiceRef.current = null;
    stopVoiceTimer();
    stopLevelMeter();
    setVoiceLocked(false);
    const duration = Math.min(Date.now() - capture.startedAt, RECORD_LIMIT_MS);

    let blob: Blob | null = null;
    let type = "audio/mp4";
    if (capture.wav) {
      const result = capture.wav.stop();
      blob = result.blob;
      type = result.mime;
    } else if (capture.recorder) {
      type = capture.recorder.mimeType || "audio/mp4";
      blob = await stopRecorder(capture.recorder, capture.chunks);
      capture.recorder = null;
    }
    capture.stream.getTracks().forEach((track) => track.stop());

    const cancelled = voiceCancelledRef.current;
    voiceCancelledRef.current = false;
    if (!blob || blob.size === 0) {
      if (mode !== "discard" && !cancelled) {
        onError("Запись получилась пустой — попробуйте ещё раз.");
      }
      setVoicePhase("idle");
      setVoiceElapsed(0);
      return;
    }
    if (mode === "discard" || cancelled) {
      setVoicePhase("idle");
      setVoiceElapsed(0);
      return;
    }
    if (mode === "preview") {
      revokeVoicePreview();
      const url = URL.createObjectURL(blob);
      voicePreviewUrlRef.current = url;
      setVoiceTake({ blob, type, durationMs: duration });
      setVoicePreviewUrl(url);
      setVoiceElapsed(duration);
      setVoicePhase("preview");
      return;
    }
    setVoicePhase("sending");
    const extension = extensionForMime(type, "audio");
    const file = new File([blob], `voice.${extension}`, { type });
    await onSendMedia([{ kind: "voice", file, durationMs: duration }], "");
    setVoicePhase("idle");
    setVoiceElapsed(0);
  }

  /** Pointer released without a lock: keep a real take, drop a nudge. */
  function releaseVoiceHold() {
    const capture = voiceRef.current;
    if (!capture) {
      setVoicePhase("idle");
      setVoiceStarting(false);
      return;
    }
    if (voiceCancelledRef.current) {
      void finishVoice("discard");
      return;
    }
    if (Date.now() - capture.startedAt < MIN_SEND_MS) {
      voiceCancelledRef.current = true;
      void finishVoice("discard");
      return;
    }
    void finishVoice("send");
  }

  function cancelVoiceNow() {
    voiceCancelledRef.current = true;
    void finishVoice("discard");
  }

  function discardVoicePreview() {
    revokeVoicePreview();
    setVoiceTake(null);
    setVoicePhase("idle");
    setVoiceElapsed(0);
  }

  async function sendVoicePreview() {
    const take = voiceTake;
    if (!take) return;
    revokeVoicePreview();
    setVoiceTake(null);
    setVoicePhase("sending");
    const extension = extensionForMime(take.type, "audio");
    const file = new File([take.blob], `voice.${extension}`, { type: take.type });
    await onSendMedia([{ kind: "voice", file, durationMs: take.durationMs }], "");
    setVoicePhase("idle");
    setVoiceElapsed(0);
  }

  function toggleVoicePlayback() {
    const audio = audioPreviewRef.current;
    if (!audio) return;
    if (voicePlaying) {
      audio.pause();
      setVoicePlaying(false);
      return;
    }
    audio.currentTime = 0;
    void audio
      .play()
      .then(() => setVoicePlaying(true))
      .catch(() => setVoicePlaying(false));
  }

  function lockVoice() {
    setVoiceLocked(true);
  }

  // --- unified press gestures ------------------------------------------------

  function clearHoldTimer(press: PressState) {
    if (press.holdTimer !== null) {
      window.clearTimeout(press.holdTimer);
      press.holdTimer = null;
    }
  }

  function beginSelectionHold() {
    if (selectionHoldRef.current) return;
    selectionHoldRef.current = true;
    beginTouchHold();
    clearTextSelectionDeferred();
  }

  function endSelectionHold() {
    if (!selectionHoldRef.current) return;
    selectionHoldRef.current = false;
    endTouchHold();
  }

  function resetPress() {
    const press = pressRef.current;
    if (press) {
      clearHoldTimer(press);
      releasePointer(press.target, press.pointerId);
    }
    pressRef.current = null;
    setGesture({ active: false, dx: 0, dy: 0 });
    endSelectionHold();
  }

  function cancelActiveRecording(press: PressState) {
    releasePointer(press.target, press.pointerId);
    if (press.mode === "voice") {
      if (voiceRef.current) cancelVoiceNow();
      setVoiceStarting(false);
      return;
    }
    if (noteRef.current) noteRef.current.cancel();
    else pendingNoteActionRef.current = "cancel";
  }

  function tapRecordMode() {
    setRecordMode((current) => {
      const next = toggleRecordMode(current);
      try {
        window.localStorage.setItem(RECORD_MODE_STORAGE_KEY, next);
      } catch {
        /* private mode quota */
      }
      return next;
    });
    setHintNonce((value) => value + 1);
    setHintOpen(true);
    if (hintTimerRef.current !== null) window.clearTimeout(hintTimerRef.current);
    hintTimerRef.current = window.setTimeout(() => {
      setHintOpen(false);
      hintTimerRef.current = null;
    }, RECORD_HINT_MS);
  }

  function onRecordPointerDown(event: React.PointerEvent<HTMLButtonElement>) {
    if (busy || voiceStarting) return;
    if (event.pointerType === "mouse" && event.button !== 0) return;
    if (voicePhase !== "idle" || noteOpen) return;
    const target = event.currentTarget;
    const mode = recordMode;
    const press: PressState = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      at: typeof performance !== "undefined" ? performance.now() : Date.now(),
      mode,
      armed: false,
      cancelled: false,
      locked: false,
      holdTimer: null,
      target,
    };
    pressRef.current = press;
    // Stop the browser from turning the 220 ms wait into a text selection.
    beginSelectionHold();
    try {
      target.setPointerCapture(event.pointerId);
    } catch {
      /* pointer capture is a nicety, not a requirement */
    }
    press.holdTimer = window.setTimeout(() => {
      if (pressRef.current !== press || press.cancelled || press.locked) return;
      press.armed = true;
      press.holdTimer = null;
      setGesture({ active: true, dx: 0, dy: 0 });
      setHintOpen(false);
      if (mode === "voice") void startVoiceRecording();
      else setNoteOpen(true);
    }, HOLD_DELAY_MS);
  }

  function onRecordPointerMove(event: React.PointerEvent<HTMLButtonElement>) {
    const press = pressRef.current;
    if (!press || press.pointerId !== event.pointerId) return;
    const dx = event.clientX - press.startX;
    const dy = event.clientY - press.startY;
    const moved = distanceMoved(dx, dy);
    if (!press.armed) {
      if (moved > TAP_MAX_MOVE_PX) {
        press.cancelled = true;
        clearHoldTimer(press);
      }
      return;
    }
    if (press.cancelled || press.locked) return;
    setGesture({ active: true, dx, dy });
    const action = classifySwipe(dx, dy);
    if (action === "cancel") {
      press.cancelled = true;
      cancelActiveRecording(press);
      resetPress();
      return;
    }
    if (action === "lock") {
      press.locked = true;
      if (press.mode === "voice") lockVoice();
      else noteRef.current?.lock();
      resetPress();
    }
  }

  function onRecordPointerUp(event: React.PointerEvent<HTMLButtonElement>) {
    const press = pressRef.current;
    if (!press || press.pointerId !== event.pointerId) return;
    const duration =
      (typeof performance !== "undefined" ? performance.now() : Date.now()) - press.at;
    const moved = distanceMoved(event.clientX - press.startX, event.clientY - press.startY);
    clearHoldTimer(press);
    pressRef.current = null;
    endSelectionHold();
    releasePointer(press.target, press.pointerId);
    setGesture({ active: false, dx: 0, dy: 0 });
    if (!press.armed) {
      if (isTapGesture(duration, moved)) tapRecordMode();
      return;
    }
    if (press.cancelled || press.locked) return;
    if (press.mode === "voice") releaseVoiceHold();
    else if (noteRef.current) noteRef.current.release();
    else pendingNoteActionRef.current = "release";
  }

  function onRecordPointerCancel(event: React.PointerEvent<HTMLButtonElement>) {
    const press = pressRef.current;
    if (!press || press.pointerId !== event.pointerId) return;
    const wasArmed = press.armed && !press.locked && !press.cancelled;
    resetPress();
    if (wasArmed) cancelActiveRecording(press);
  }

  // Voice notes keep the microphone live after the finger is up (locked take
  // or preview), so the visible panel must also hold the selection guard.
  useEffect(() => {
    if (voicePhase !== "recording" && voicePhase !== "preview") return;
    beginTouchHold();
    return () => endTouchHold();
  }, [voicePhase]);

  // Safety net: if pointer capture is unavailable and the finger leaves the
  // button, the local handlers never see `pointerup`. Releasing on the window
  // keeps the composer from blocking text selection forever.
  useEffect(() => {
    const release = () => endSelectionHold();
    window.addEventListener("pointerup", release);
    window.addEventListener("pointercancel", release);
    window.addEventListener("touchend", release);
    window.addEventListener("touchcancel", release);
    return () => {
      window.removeEventListener("pointerup", release);
      window.removeEventListener("pointercancel", release);
      window.removeEventListener("touchend", release);
      window.removeEventListener("touchcancel", release);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // A swipe or a release can race the overlay mount; honour it as soon as the
  // studio is on screen instead of letting the take run to the 60 s limit.
  useEffect(() => {
    if (!noteOpen) {
      pendingNoteActionRef.current = null;
      return;
    }
    const action = pendingNoteActionRef.current;
    if (!action) return;
    pendingNoteActionRef.current = null;
    if (action === "cancel") noteRef.current?.cancel();
    else noteRef.current?.release();
  }, [noteOpen]);

  // Hard guarantee: leaving the chat must never keep a camera or a microphone
  // alive. Switching chats also throws away an unsent preview.
  useEffect(() => {
    if (voiceRef.current) {
      voiceCancelledRef.current = true;
      void finishVoice("discard");
    }
    setVoiceStarting(false);
    if (noteOpen) {
      noteRef.current?.cancel();
      setNoteOpen(false);
    }
    discardVoicePreview();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draftKey]);

  // Background = release everything. A take cut short by the OS must not be
  // sent silently.
  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState !== "hidden") return;
      if (voiceRef.current) {
        voiceCancelledRef.current = true;
        void finishVoice("discard");
      }
      if (hintTimerRef.current !== null) {
        window.clearTimeout(hintTimerRef.current);
        hintTimerRef.current = null;
        setHintOpen(false);
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Release object URLs and every hardware resource when the composer unmounts.
  useEffect(() => {
    return () => {
      const press = pressRef.current;
      if (press) clearHoldTimer(press);
      pressRef.current = null;
      endSelectionHold();
      if (hintTimerRef.current !== null) window.clearTimeout(hintTimerRef.current);
      stopVoiceTimer();
      stopLevelMeter();
      const capture = voiceRef.current;
      voiceRef.current = null;
      if (capture) {
        if (capture.recorder) {
          capture.recorder.ondataavailable = null;
          try {
            if (capture.recorder.state !== "inactive") capture.recorder.stop();
          } catch {
            /* already stopped */
          }
        }
        capture.wav?.stop();
        capture.stream.getTracks().forEach((track) => track.stop());
      }
      if (audioPreviewRef.current) audioPreviewRef.current.pause();
      if (voicePreviewUrlRef.current) URL.revokeObjectURL(voicePreviewUrlRef.current);
      voicePreviewUrlRef.current = null;
      setAttachments((current) => {
        current.forEach((item) => item.previewUrl && URL.revokeObjectURL(item.previewUrl));
        return current;
      });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  function pick(ref: React.RefObject<HTMLInputElement | null>) {
    const el = ref.current;
    if (!el) return;
    el.value = "";
    el.click();
  }

  function addFiles(files: File[]) {
    if (files.length === 0) return;
    setAttachments((current) => {
      const next = [...current];
      for (const file of files) {
        const kind = mediaKindForFile(file);
        next.push({
          id: newId(),
          kind,
          file,
          previewUrl: kind === "photo" ? URL.createObjectURL(file) : undefined,
        });
      }
      return next;
    });
  }

  function removeAttachment(id: string) {
    setAttachments((current) => {
      const target = current.find((item) => item.id === id);
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl);
      return current.filter((item) => item.id !== id);
    });
  }

  function onPicked(event: React.ChangeEvent<HTMLInputElement>, kind: MediaKind) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (files.length === 0) return;
    if (kind === "photo" || kind === "video" || kind === "file") {
      addFiles(files.map((file) => file));
    } else {
      const file = files[0];
      void onSendMedia([{ kind, file }], "").then((ok) => {
        if (ok) setText("");
      });
    }
  }

  /** iOS system sheet: one picker, every file classified on arrival. */
  function onIosPicked(event: React.ChangeEvent<HTMLInputElement>) {
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    if (files.length === 0) return;
    addFiles(files);
  }

  function onDrop(event: React.DragEvent) {
    event.preventDefault();
    setDragging(false);
    const files = Array.from(event.dataTransfer?.files ?? []);
    if (files.length > 0) addFiles(files);
  }

  function onPaste(event: React.ClipboardEvent) {
    const items = Array.from(event.clipboardData?.items ?? []);
    const files: File[] = [];
    for (const item of items) {
      if (item.kind === "file") {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
    if (files.length > 0) {
      event.preventDefault();
      addFiles(files);
    }
  }

  async function sendCurrent() {
    if (busy) return;
    const caption = text.trim();
    if (attachments.length > 0) {
      const sending = attachments;
      const sentIds = new Set(sending.map((item) => item.id));
      const items: PendingMedia[] = sending.map(({ kind, file, durationMs }) => ({
        kind,
        file,
        durationMs,
      }));
      const ok = await onSendMedia(items, caption);
      if (ok) {
        sending.forEach((item) => item.previewUrl && URL.revokeObjectURL(item.previewUrl));
        // A file can be picked while the previous batch is still uploading.
        // Drop only what was actually sent, never the newcomer.
        setAttachments((current) => current.filter((item) => !sentIds.has(item.id)));
        setText("");
      }
      return;
    }
    if (!caption) return;
    const ok = await onSendText(caption);
    if (ok) setText("");
  }

  function submit(event: React.FormEvent) {
    event.preventDefault();
    void sendCurrent();
  }

  // Enter sends, Shift+Enter adds a line — the usual messenger behaviour for a
  // growing textarea. Never intercept while an IME is composing.
  function onKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key !== "Enter" || event.shiftKey) return;
    if (event.nativeEvent.isComposing) return;
    event.preventDefault();
    void sendCurrent();
  }

  function onChangeText(value: string) {
    setText(value);
    if (value.trim()) onTyping();
  }

  // Insert at the caret so the picker behaves like a normal emoji keyboard.
  function insertEmoji(emoji: string) {
    const el = inputRef.current;
    const start = el?.selectionStart ?? text.length;
    const end = el?.selectionEnd ?? text.length;
    const next = `${text.slice(0, start)}${emoji}${text.slice(end)}`;
    setText(next);
    window.setTimeout(() => {
      el?.focus();
      const pos = start + emoji.length;
      el?.setSelectionRange(pos, pos);
    }, 0);
  }

  const replyPreviewText = replyTo
    ? replyTo.kind === "text"
      ? replyTo.body ?? ""
      : replyTo.kind === "system"
        ? replyTo.body ?? ""
        : replyTo.media_kind === "photo"
          ? "Фото"
          : replyTo.media_kind === "video"
            ? "Видео"
            : replyTo.media_kind === "video_note"
              ? "Видеосообщение"
              : replyTo.media_kind === "voice"
                ? "Голосовое"
                : replyTo.media_name ?? "Файл"
    : "";

  const slide = gesture.active && !voiceLocked ? cancelSlide(gesture.dx) : 0;
  const pull = gesture.active && !voiceLocked ? lockPull(gesture.dy) : 0;
  const hasOutgoing = Boolean(text.trim()) || attachments.length > 0;
  const recordingVoice = voicePhase === "recording";
  const voiceBars = [0.4, 0.7, 1, 0.7, 0.4];

  function renderIdleInput() {
    return (
      <>
        <textarea
          ref={inputRef}
          name="message"
          rows={1}
          placeholder={placeholder}
          autoComplete="off"
          value={text}
          onChange={(event) => onChangeText(event.target.value)}
          onKeyDown={onKeyDown}
        />
        <button
          type="button"
          className={`composer-emoji ${emojiOpen ? "active" : ""}`}
          title="Эмодзи"
          aria-label="Эмодзи"
          onClick={() => {
            setEmojiOpen((value) => !value);
            setAttachOpen(false);
          }}
          disabled={busy}
        >
          <SmileIcon size={21} />
        </button>
      </>
    );
  }

  function renderVoiceStarting() {
    return (
      <>
        <span className="rec-dot" />
        <span className="voice-locked-label">Готовим микрофон…</span>
      </>
    );
  }

  function renderVoiceLive() {
    return (
      <>
        <span className="rec-dot" />
        <span className="voice-clock">{formatVoiceClock(voiceElapsed)}</span>
        <span className="voice-level" aria-hidden="true">
          {voiceBars.map((weight, index) => (
            <span
              key={index}
              style={{ transform: `scaleY(${(0.22 + voiceLevel * weight).toFixed(3)})` }}
            />
          ))}
        </span>
        {voiceLocked ? (
          <span className="voice-locked-label">Запись закреплена</span>
        ) : (
          <span
            className="voice-cancel-hint"
            style={{
              transform: `translateX(${(-slide * 14).toFixed(1)}px)`,
              opacity: 0.55 + slide * 0.45,
            }}
          >
            <Icon name="chevron-left" size={14} />
            Влево — отмена
          </span>
        )}
      </>
    );
  }

  function renderVoicePreview() {
    return (
      <>
        <button
          type="button"
          className="voice-preview-play"
          aria-label={voicePlaying ? "Пауза" : "Прослушать"}
          onClick={toggleVoicePlayback}
        >
          <Icon name={voicePlaying ? "pause" : "play"} size={18} />
        </button>
        <span className="voice-preview-wave" aria-hidden="true">
          {voiceBars.concat(voiceBars).map((weight, index) => (
            <span key={index} style={{ transform: `scaleY(${weight.toFixed(2)})` }} />
          ))}
        </span>
        <span className="voice-clock">{formatVoiceClock(voiceElapsed)}</span>
        <audio
          ref={audioPreviewRef}
          src={voicePreviewUrl ?? undefined}
          onEnded={() => setVoicePlaying(false)}
          hidden
        />
      </>
    );
  }

  return (
    <form
      ref={formRef}
      className={`composer ${dragging ? "dragging" : ""}${recordingVoice ? " is-recording" : ""}`}
      onSubmit={submit}
      onDragOver={(event) => {
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={(event) => {
        if (event.currentTarget === event.target) setDragging(false);
      }}
      onDrop={onDrop}
      onPaste={onPaste}
    >
      {replyTo && (
        <div className="reply-plate">
          <span className="reply-plate-arrow" aria-hidden="true">
            <Icon name="reply" size={16} />
          </span>
          <div className="reply-plate-body">
            <span className="reply-plate-author">{replyAuthor ?? "Сообщение"}</span>
            <span className="reply-plate-text">{replyPreviewText}</span>
          </div>
          <button
            type="button"
            className="reply-plate-cancel"
            onClick={onCancelReply}
            aria-label="Отменить ответ"
          >
            <CloseIcon size={14} />
          </button>
        </div>
      )}

      {attachments.length > 0 && (
        <div className="attach-strip">
          {attachments.map((item) => (
            <div className="attach-chip" key={item.id}>
              {item.previewUrl ? (
                <img src={item.previewUrl} alt={item.file.name} />
              ) : (
                <span className="attach-kind">
                  {item.kind === "video" ? (
                    <Icon name="video" size={16} />
                  ) : item.kind === "file" ? (
                    <FileIcon size={16} />
                  ) : item.kind === "audio" || item.kind === "voice" ? (
                    <MusicIcon size={16} />
                  ) : (
                    <ImageIcon size={16} />
                  )}
                </span>
              )}
              <span className="attach-name" title={item.file.name}>
                {item.file.name}
              </span>
              <button
                type="button"
                className="attach-remove"
                onClick={() => removeAttachment(item.id)}
                aria-label="Убрать вложение"
              >
                <CloseIcon size={12} />
              </button>
            </div>
          ))}
          <button
            type="button"
            className="attach-clear"
            onClick={() => {
              attachments.forEach(
                (item) => item.previewUrl && URL.revokeObjectURL(item.previewUrl),
              );
              setAttachments([]);
            }}
          >
            Очистить
          </button>
        </div>
      )}

      <div className="composer-row">
        <div className="attach-wrap" ref={attachRef}>
          <button
            type="button"
            className={`composer-icon-btn ${attachOpen ? "active" : ""}`}
            title="Прикрепить"
            aria-label="Прикрепить"
            aria-expanded={surface === "ios" ? undefined : attachOpen}
            onClick={() => {
              // iOS: one synchronous click in the same user gesture, straight
              // to the system sheet (“Медиатека / Снять фото / Файлы”).
              if (surface === "ios") {
                setAttachOpen(false);
                setEmojiOpen(false);
                pick(iosRef);
                return;
              }
              setAttachOpen((value) => !value);
              setEmojiOpen(false);
            }}
            disabled={busy || recordingVoice}
          >
            <PlusCircleIcon size={24} />
          </button>
          {attachOpen && (
            <div className="attach-menu" role="menu">
              {surface === "android" && (
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setAttachOpen(false);
                    setCameraOpen(true);
                  }}
                >
                  <Icon name="camera" size={20} />
                  <span>Камера</span>
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setAttachOpen(false);
                  pick(photoRef);
                }}
              >
                <ImageIcon size={20} />
                <span>Фото и видео</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setAttachOpen(false);
                  pick(fileRef);
                }}
              >
                <FileIcon size={20} />
                <span>Файл</span>
              </button>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  setAttachOpen(false);
                  pick(audioRef);
                }}
              >
                <MusicIcon size={20} />
                <span>Аудио / музыка</span>
              </button>
            </div>
          )}
        </div>

        <div
          className={`composer-input-wrap${recordingVoice ? " voice-live" : ""}${
            voicePhase === "preview" ? " voice-preview" : ""
          }${voiceStarting ? " voice-starting" : ""}`}
        >
          {voiceStarting && !recordingVoice
            ? renderVoiceStarting()
            : recordingVoice
              ? renderVoiceLive()
              : voicePhase === "preview"
                ? renderVoicePreview()
                : renderIdleInput()}
        </div>

        {voicePhase === "preview" ? (
          <div className="voice-actions">
            <button
              type="button"
              className="composer-icon-btn"
              aria-label="Удалить запись"
              title="Удалить"
              onClick={discardVoicePreview}
            >
              <Icon name="trash" size={20} />
            </button>
            <button
              type="button"
              className="send-round"
              aria-label="Отправить голосовое"
              title="Отправить"
              onClick={() => void sendVoicePreview()}
            >
              <Icon name="send-up" size={20} />
            </button>
          </div>
        ) : recordingVoice && voiceLocked ? (
          <div className="voice-actions">
            <button
              type="button"
              className="composer-icon-btn"
              aria-label="Удалить запись"
              title="Удалить"
              onClick={cancelVoiceNow}
            >
              <Icon name="trash" size={20} />
            </button>
            <button
              type="button"
              className="composer-icon-btn"
              aria-label="Прослушать перед отправкой"
              title="Прослушать"
              onClick={() => void finishVoice("preview")}
            >
              <Icon name="play" size={20} />
            </button>
            <button
              type="button"
              className="send-round"
              aria-label="Отправить голосовое"
              title="Отправить"
              onClick={() => void finishVoice("send")}
            >
              <Icon name="send-up" size={20} />
            </button>
          </div>
        ) : hasOutgoing && voicePhase === "idle" && !voiceStarting ? (
          <button type="submit" className="send-round" aria-label="Отправить" disabled={busy}>
            <SendIcon size={20} />
          </button>
        ) : (
          <button
            type="button"
            className={`record-toggle${gesture.active ? " is-arming" : ""}`}
            data-mode={recordMode}
            title={recordMode === "voice" ? "Голосовое сообщение" : "Видеокружок"}
            aria-label={recordMode === "voice" ? "Голосовое сообщение" : "Видеокружок"}
            disabled={busy || voicePhase === "sending" || voiceStarting}
            onPointerDown={onRecordPointerDown}
            onPointerMove={onRecordPointerMove}
            onPointerUp={onRecordPointerUp}
            onPointerCancel={onRecordPointerCancel}
            onTouchStart={beginSelectionHold}
            onTouchEnd={endSelectionHold}
            onTouchCancel={endSelectionHold}
            onContextMenu={(event) => event.preventDefault()}
            {...{
              onSelectStart: (event: { preventDefault: () => void }) => event.preventDefault(),
            }}
            onDragStart={(event) => event.preventDefault()}
          >
            <span key={hintNonce} className="record-toggle-glyph" data-mode={recordMode}>
              <Icon name={recordMode === "voice" ? "mic" : "video-note"} size={23} />
            </span>
          </button>
        )}
      </div>

      {recordingVoice && !voiceLocked && (
        <span
          className="voice-lock-float"
          aria-hidden="true"
          style={{
            transform: `translateY(${(-8 * pull).toFixed(1)}px)`,
            opacity: 0.5 + pull * 0.5,
          }}
        >
          <Icon name="lock" size={13} />
          Вверх
        </span>
      )}

      {hintOpen && (
        <div className="record-hint" role="status">
          {modeHint(recordMode)}
        </div>
      )}

      {noteOpen && (
        <VideoNoteRecorder
          ref={noteRef}
          gesture={gesture}
          onRecorded={(file, durationMs) => {
            void onSendMedia([{ kind: "video_note", file, durationMs }], "");
          }}
          onError={(message) => onError(message)}
          onClose={() => setNoteOpen(false)}
          onPickFile={() => {
            setNoteOpen(false);
            pick(noteFileRef);
          }}
        />
      )}

      {cameraOpen && (
        <PhotoCameraModal
          onCaptured={(file) => {
            setCameraOpen(false);
            addFiles([file]);
          }}
          onClose={() => setCameraOpen(false)}
          onError={(message) => onError(message)}
        />
      )}

      {emojiOpen && <EmojiPicker onPick={insertEmoji} onClose={() => setEmojiOpen(false)} />}

      <input
        ref={photoRef}
        type="file"
        accept="image/*,video/*"
        multiple
        hidden
        onChange={(event) => onPicked(event, "photo")}
      />
      <input
        ref={noteFileRef}
        type="file"
        accept="video/*"
        hidden
        onChange={(event) => onPicked(event, "video_note")}
      />
      <input
        ref={audioRef}
        type="file"
        accept="audio/*"
        multiple
        hidden
        onChange={(event) => onPicked(event, "audio")}
      />
      <input ref={fileRef} type="file" multiple hidden onChange={(event) => onPicked(event, "file")} />
      {/* iOS only: no `accept`, so Safari shows the whole system sheet. */}
      <input ref={iosRef} type="file" multiple hidden onChange={onIosPicked} />

      {dragging && <div className="drop-hint">Отпустите файлы, чтобы прикрепить</div>}
    </form>
  );
}
