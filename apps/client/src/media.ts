// Cross-platform media helpers shared by the Tauri shell and the PWA.
//
// The relay only stores opaque `application/octet-stream` blobs, and the same
// message can be recorded on iPhone (MP4/AAC), Android WebView (MP4 or WebM) or
// Windows WebView2 (Chromium). Two things therefore have to be very explicit:
//
//  * recording must never hand MediaRecorder a MIME type it does not support
//    (Safari silently produces a broken container otherwise), and
//  * playback must resolve the real MIME type from metadata, filename or the
//    magic bytes before the Blob is handed to `<audio>`/`<video>` — iOS will not
//    sniff a Blob served over a `blob:` URL.
//
// Everything in this file except `WavVoiceRecorder` is pure and unit-tested by
// `media.test.ts` (Node's built-in test runner, no browser required).

export type RecorderKind = "audio" | "video";

/**
 * Formats we *want* to record, best first. MP4/avc1+AAC is the only container
 * that Safari, Chromium and Android WebView can all play, so it is always the
 * first choice. WebM is only a video fallback because iOS cannot play it.
 */
export const AUDIO_MIME_CANDIDATES = ["audio/mp4;codecs=mp4a.40.2", "audio/mp4"] as const;

export const VIDEO_MIME_CANDIDATES = [
  "video/mp4;codecs=avc1.42E01E,mp4a.40.2",
  "video/mp4;codecs=avc1,mp4a.40.2",
  "video/mp4",
  "video/webm;codecs=vp8,opus",
  "video/webm",
] as const;

/** Pick the best MIME the recorder supports. `""` means “let the browser decide”. */
export function pickMediaMime(
  kind: RecorderKind,
  isSupported: (mime: string) => boolean,
): string {
  const candidates: readonly string[] =
    kind === "audio" ? AUDIO_MIME_CANDIDATES : VIDEO_MIME_CANDIDATES;
  for (const candidate of candidates) {
    let supported = false;
    try {
      supported = isSupported(candidate);
    } catch {
      supported = false;
    }
    if (supported) return candidate;
  }
  return "";
}

function recorderSupport(mime: string): boolean {
  return (
    typeof MediaRecorder !== "undefined" &&
    typeof MediaRecorder.isTypeSupported === "function" &&
    MediaRecorder.isTypeSupported(mime)
  );
}

/**
 * Voice notes: MP4/AAC only. When the browser cannot record MP4 (some Android
 * WebViews), the caller must use `WavVoiceRecorder` instead of WebM so the note
 * stays playable on iPhone.
 */
export function pickAudioMime(): string {
  return pickMediaMime("audio", recorderSupport);
}

/** Video notes: MP4 first, WebM only when MP4 is genuinely unavailable. */
export function pickVideoMime(): string {
  return pickMediaMime("video", recorderSupport);
}

export function isMp4Mime(mime: string | null | undefined): boolean {
  return Boolean(mime && /mp4|m4a|m4v/i.test(mime));
}

/** File extension for a recorded blob; keeps `download`/relay names honest. */
export function extensionForMime(mime: string | null | undefined, kind: RecorderKind): string {
  const value = (mime ?? "").toLowerCase();
  if (value.includes("wav")) return "wav";
  if (value.includes("mpeg") || value.includes("mp3")) return "mp3";
  if (value.includes("ogg")) return "ogg";
  if (value.includes("webm")) return "webm";
  if (value.includes("mp4") || value.includes("m4a") || value.includes("aac")) {
    return kind === "audio" ? "m4a" : "mp4";
  }
  return kind === "audio" ? "m4a" : "mp4";
}

// --- MIME resolution --------------------------------------------------------

const MIME_BY_EXTENSION: Record<string, string> = {
  mp4: "video/mp4",
  m4v: "video/mp4",
  m4a: "audio/mp4",
  aac: "audio/mp4",
  mov: "video/quicktime",
  webm: "video/webm",
  wav: "audio/wav",
  ogg: "audio/ogg",
  oga: "audio/ogg",
  opus: "audio/ogg",
  mp3: "audio/mpeg",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  png: "image/png",
  gif: "image/gif",
  webp: "image/webp",
  pdf: "application/pdf",
};

const GENERIC_MIMES = new Set([
  "",
  "application/octet-stream",
  "binary/octet-stream",
  "application/binary",
  "application/unknown",
  "*/*",
]);

function ascii(bytes: Uint8Array, start: number, length: number): string {
  let out = "";
  for (let i = start; i < start + length && i < bytes.length; i += 1) {
    out += String.fromCharCode(bytes[i]);
  }
  return out;
}

/** `audio/mp4` vs `video/mp4` — the family is what matters for sniffing. */
function mimeFamily(mime: string): string {
  const base = mime.split(";")[0].trim().toLowerCase();
  const slash = base.indexOf("/");
  return slash >= 0 ? base.slice(slash + 1) : base;
}

function alignmentFamily(mime: string): string {
  const family = mimeFamily(mime);
  if (family === "m4a" || family === "m4b" || family === "aac") return "mp4";
  return family;
}

export function cleanDeclaredMime(declared: string | null | undefined): string {
  const value = (declared ?? "").trim();
  if (!value) return "";
  const base = value.split(";")[0].trim().toLowerCase();
  if (GENERIC_MIMES.has(base)) return "";
  return value;
}

/** Detect the container from the first bytes. `null` when it is unknown. */
export function sniffMime(bytes: Uint8Array | null | undefined): string | null {
  if (!bytes || bytes.length < 12) return null;

  if (ascii(bytes, 0, 4) === "RIFF") {
    const kind = ascii(bytes, 8, 4);
    if (kind === "WAVE") return "audio/wav";
    if (kind === "WEBP") return "image/webp";
    if (kind === "AVI ") return "video/x-msvideo";
  }
  if (bytes[0] === 0x1a && bytes[1] === 0x45 && bytes[2] === 0xdf && bytes[3] === 0xa3) {
    // Matroska/WebM: both start with the EBML header. DocType is a little
    // further in; every recorder here writes WebM.
    return "video/webm";
  }
  if (ascii(bytes, 0, 4) === "OggS") return "audio/ogg";
  if (ascii(bytes, 0, 3) === "ID3") return "audio/mpeg";
  if (bytes[0] === 0xff && (bytes[1] & 0xe0) === 0xe0) return "audio/mpeg";

  if (ascii(bytes, 4, 4) === "ftyp") {
    // ISO-BMFF brand lives right after `ftyp`; audio-only files use M4A/M4B.
    const brand = ascii(bytes, 8, 4);
    const brands = ascii(bytes, 8, Math.min(32, bytes.length - 8));
    if (brand === "M4A " || brand === "M4B " || brands.includes("M4A ") || brands.includes("M4B ")) {
      return "audio/mp4";
    }
    if (brand === "qt  ") return "video/quicktime";
    return "video/mp4";
  }

  if (bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return "image/jpeg";
  if (ascii(bytes, 0, 8) === "\x89PNG\r\n\x1a\n") return "image/png";
  if (ascii(bytes, 0, 6) === "GIF87a" || ascii(bytes, 0, 6) === "GIF89a") return "image/gif";
  if (ascii(bytes, 0, 4) === "%PDF") return "application/pdf";

  return null;
}

function mimeFromFilename(filename: string | null | undefined): string {
  const name = (filename ?? "").trim().toLowerCase();
  const dot = name.lastIndexOf(".");
  if (dot < 0 || dot === name.length - 1) return "";
  return MIME_BY_EXTENSION[name.slice(dot + 1)] ?? "";
}

function alignWithKind(mime: string, kind: string | null | undefined): string {
  const normalizedKind = (kind ?? "").toLowerCase();
  const family = alignmentFamily(mime);
  if ((normalizedKind === "voice" || normalizedKind === "audio") && family === "mp4") {
    return "audio/mp4";
  }
  if (
    (normalizedKind === "video_note" || normalizedKind === "video") &&
    family === "mp4"
  ) {
    return "video/mp4";
  }
  return mime;
}

function defaultMimeForKind(kind: string | null | undefined): string {
  switch ((kind ?? "").toLowerCase()) {
    case "voice":
    case "audio":
      return "audio/mp4";
    case "video_note":
    case "video":
      return "video/mp4";
    case "photo":
      return "image/jpeg";
    default:
      return "application/octet-stream";
  }
}

export interface ResolveMimeInput {
  declared?: string | null;
  filename?: string | null;
  kind?: string | null;
  bytes?: Uint8Array | null;
}

/**
 * Resolve the MIME type that goes into `new Blob([...], { type })`.
 *
 * Order: declared (if specific) → magic bytes (authoritative when they
 * disagree) → filename extension → kind default. The result is never empty and
 * never `application/octet-stream` for playable media.
 */
export function resolveMediaMime(input: ResolveMimeInput): string {
  const declared = cleanDeclaredMime(input.declared);
  const sniffed = input.bytes ? sniffMime(input.bytes) : null;

  if (declared && sniffed && alignmentFamily(declared) !== alignmentFamily(sniffed)) {
    // A generic/wrong Content-Type must not win over the actual container.
    return alignWithKind(sniffed, input.kind);
  }
  if (declared) return alignWithKind(declared, input.kind);
  if (sniffed) return alignWithKind(sniffed, input.kind);

  const fromName = mimeFromFilename(input.filename);
  if (fromName) return alignWithKind(fromName, input.kind);
  return defaultMimeForKind(input.kind);
}

export function base64ToBytes(value: string): Uint8Array {
  const binary = typeof atob === "function" ? atob(value) : "";
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/** TS widens Uint8Array's buffer to ArrayBufferLike; Blob only accepts ArrayBuffer. */
export function bytesBlobPart(bytes: Uint8Array): BlobPart {
  return bytes as unknown as BlobPart;
}

// --- playback diagnostics ---------------------------------------------------

/** True when iOS refused `play()` because the user gesture was already gone. */
export function isPlaybackBlockedError(error: unknown): boolean {
  const name = (error as { name?: string } | null)?.name;
  return name === "NotAllowedError" || name === "SecurityError";
}

function friendlyFormat(mime: string | null | undefined): string {
  const value = (mime ?? "").toLowerCase();
  if (value.includes("webm")) return "WebM";
  if (value.includes("mp4") || value.includes("m4a")) return "MP4";
  if (value.includes("wav")) return "WAV";
  if (value.includes("ogg")) return "OGG";
  if (value.includes("mpeg")) return "MP3";
  return "этого файла";
}

/**
 * Human-readable playback failure with a short technical code. `error` may be
 * a `MediaError` from the element or a rejected `play()` promise.
 */
export function describePlaybackFailure(
  mime: string | null | undefined,
  error: unknown,
): { message: string; detail: string } {
  if (isPlaybackBlockedError(error)) {
    return {
      message: "Нажмите ещё раз для воспроизведения",
      detail: "iOS заблокировал автозапуск после расшифровки",
    };
  }
  const mediaError = error as { code?: number; message?: string; name?: string } | null;
  const code = typeof mediaError?.code === "number" ? mediaError.code : null;
  if (code === 4) {
    return {
      message: `Формат ${friendlyFormat(mime)} не поддерживается на этом устройстве`,
      detail: "MEDIA_ERR_SRC_NOT_SUPPORTED (4)",
    };
  }
  if (code === 3) {
    return {
      message: "Файл повреждён или запись прервалась",
      detail: "MEDIA_ERR_DECODE (3)",
    };
  }
  if (code === 2) {
    return { message: "Не удалось загрузить медиа", detail: "MEDIA_ERR_NETWORK (2)" };
  }
  const name = mediaError?.name;
  if (name) {
    return { message: `Не удалось воспроизвести (${name})`, detail: name };
  }
  return { message: "Не удалось воспроизвести файл", detail: "unknown" };
}

// --- WAV fallback recorder --------------------------------------------------

/**
 * Encode mono/stereo float samples as 16-bit PCM WAV. Pure, so the header layout
 * is unit-tested without an AudioContext.
 */
export function encodeWavPcm16(channels: Float32Array[], sampleRate: number): Uint8Array {
  const channelCount = Math.max(1, channels.length);
  const frameCount = channels[0]?.length ?? 0;
  const bytesPerSample = 2;
  const dataBytes = frameCount * channelCount * bytesPerSample;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);

  const writeAscii = (offset: number, text: string) => {
    for (let i = 0; i < text.length; i += 1) view.setUint8(offset + i, text.charCodeAt(i));
  };

  writeAscii(0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(8, "WAVE");
  writeAscii(12, "fmt ");
  view.setUint32(16, 16, true); // PCM chunk size
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, channelCount, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * channelCount * bytesPerSample, true);
  view.setUint16(32, channelCount * bytesPerSample, true);
  view.setUint16(34, 16, true);
  writeAscii(36, "data");
  view.setUint32(40, dataBytes, true);

  let offset = 44;
  for (let frame = 0; frame < frameCount; frame += 1) {
    for (let channel = 0; channel < channels.length; channel += 1) {
      const sample = channels[channel][frame] ?? 0;
      const clamped = sample < -1 ? -1 : sample > 1 ? 1 : sample;
      view.setInt16(offset, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
      offset += bytesPerSample;
    }
  }
  return new Uint8Array(buffer);
}

type AudioContextCtor = typeof AudioContext;

function audioContextCtor(): AudioContextCtor | null {
  if (typeof window === "undefined") return null;
  const w = window as unknown as {
    AudioContext?: AudioContextCtor;
    webkitAudioContext?: AudioContextCtor;
  };
  return w.AudioContext ?? w.webkitAudioContext ?? null;
}

/**
 * Voice-note recorder for browsers without `MediaRecorder` MP4 support.
 *
 * Records 16 kHz mono PCM through Web Audio and wraps it in a WAV container.
 * Safari opens WAV natively, so an Android note remains playable on iPhone even
 * when the WebView can only produce WebM.
 */
export class WavVoiceRecorder {
  private readonly stream: MediaStream;
  private context: AudioContext | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private processor: ScriptProcessorNode | null = null;
  private sink: GainNode | null = null;
  private chunks: Float32Array[] = [];

  constructor(stream: MediaStream) {
    this.stream = stream;
  }

  static isAvailable(): boolean {
    const Ctor = audioContextCtor();
    return Boolean(Ctor && Ctor.prototype.createScriptProcessor);
  }

  async start(): Promise<void> {
    const Ctor = audioContextCtor();
    if (!Ctor) throw new Error("audio-context-missing");
    let context: AudioContext;
    try {
      context = new Ctor({ sampleRate: 16_000 });
    } catch {
      context = new Ctor();
    }
    await context.resume().catch(() => undefined);
    this.context = context;

    this.source = context.createMediaStreamSource(this.stream);
    this.processor = context.createScriptProcessor(4096, 1, 1);
    this.processor.onaudioprocess = (event) => {
      // The buffer is reused by the engine, so keep a copy.
      this.chunks.push(new Float32Array(event.inputBuffer.getChannelData(0)));
    };
    // Silent sink: ScriptProcessor only fires while connected to the graph.
    this.sink = context.createGain();
    this.sink.gain.value = 0;
    this.source.connect(this.processor);
    this.processor.connect(this.sink);
    this.sink.connect(context.destination);
  }

  stop(): { blob: Blob; durationMs: number; mime: string } {
    const context = this.context;
    const sampleRate = context?.sampleRate ?? 16_000;
    const total = this.chunks.reduce((sum, chunk) => sum + chunk.length, 0);
    const merged = new Float32Array(total);
    let offset = 0;
    for (const chunk of this.chunks) {
      merged.set(chunk, offset);
      offset += chunk.length;
    }
    this.chunks = [];

    try {
      if (this.processor) this.processor.onaudioprocess = null;
      this.source?.disconnect();
      this.processor?.disconnect();
      this.sink?.disconnect();
    } catch {
      /* already detached */
    }
    this.source = null;
    this.processor = null;
    this.sink = null;
    this.context = null;
    void context?.close().catch(() => undefined);

    const bytes = encodeWavPcm16([merged], sampleRate);
    return {
      blob: new Blob([bytesBlobPart(bytes)], { type: "audio/wav" }),
      durationMs: Math.round((merged.length / sampleRate) * 1000),
      mime: "audio/wav",
    };
  }
}
