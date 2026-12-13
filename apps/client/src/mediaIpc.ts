// Loading decrypted media for display.
//
// The desktop shell has two commands: `media_payload_meta` (status/mime/size)
// and `media_bytes` (raw `ArrayBuffer`). Base64 inside JSON inflated every file
// by 33 %, plus a UTF-8 string copy, which dominated the IPC bridge for photos
// and multi-megabyte videos. The browser build keeps the original single
// `media_payload` call because the web engine already holds the bytes in JS.
//
// `fetchMedia` returns a display entry with a `blob:` URL; callers own the URL
// and must hand it to the media LRU or revoke it themselves.

import { invoke, isTauri } from "./bridge";
import { base64ToBytes, bytesBlobPart, resolveMediaMime } from "./media";
import type { LoadedMedia, MediaPayload, MessageView } from "./types";

function statusEntry(payload: MediaPayload): LoadedMedia {
  if (payload.status === "evicted") {
    return { status: "evicted", mime: payload.mime, size: payload.size_bytes };
  }
  if (payload.status === "deferred") {
    return { status: "deferred", mime: payload.mime, size: payload.size_bytes };
  }
  if (payload.status === "expired") {
    return { status: "expired", mime: payload.mime, size: payload.size_bytes };
  }
  return { status: "missing" };
}

/**
 * Stage 2D: the encrypted preview as a display entry. `baseStatus` describes
 * the original (`deferred`, `evicted`, `expired`, `missing`) so the bubble can
 * still show the honest reason while the thumbnail is on screen.
 */
async function previewEntry(
  message: MessageView,
  baseStatus: LoadedMedia["status"],
): Promise<LoadedMedia | null> {
  if (message.media_kind !== "photo") return null;
  let payload: MediaPayload;
  try {
    payload = await invoke<MediaPayload>("media_preview_payload", { messageId: message.id });
  } catch {
    return null;
  }
  if (payload.status !== "local" || !payload.data_b64) {
    // The thumbnail vanished with the local storage (iOS PWA wipe): repair it
    // lazily instead of leaving a bare placeholder.
    try {
      payload = await invoke<MediaPayload>("download_media_preview", { messageId: message.id });
    } catch {
      return null;
    }
  }
  if (payload.status !== "local" || !payload.data_b64) return null;
  const bytes = base64ToBytes(payload.data_b64);
  if (bytes.byteLength === 0) return null;
  return {
    status: baseStatus,
    mime: payload.mime || "image/jpeg",
    size: payload.size_bytes || bytes.length,
    url: URL.createObjectURL(new Blob([bytesBlobPart(bytes)], { type: payload.mime || "image/jpeg" })),
    preview: true,
  };
}

function buildEntry(
  payload: MediaPayload,
  message: MessageView,
  bytes: Uint8Array,
): LoadedMedia {
  // The relay stores opaque octet-stream blobs, so the real type must come from
  // metadata/sniffing before the Blob reaches <audio>/<video>.
  const mime = resolveMediaMime({
    declared: payload.mime || message.media_mime,
    filename: message.media_name,
    kind: message.media_kind,
    bytes,
  });
  return {
    status: "local",
    mime,
    size: payload.size_bytes || bytes.length,
    url: URL.createObjectURL(new Blob([bytesBlobPart(bytes)], { type: mime })),
  };
}

/** Decrypted bytes without creating an object URL (thumbnails, previews). */
export async function fetchMediaBytes(
  message: MessageView,
): Promise<{ mime: string; bytes: Uint8Array } | null> {
  if (isTauri()) {
    const meta = await invoke<MediaPayload>("media_payload_meta", {
      messageId: message.id,
    });
    if (meta.status !== "local") return null;
    const raw = await invoke<ArrayBuffer>("media_bytes", { messageId: message.id });
    const bytes = new Uint8Array(raw);
    if (bytes.byteLength === 0) return null;
    return {
      mime: resolveMediaMime({
        declared: meta.mime || message.media_mime,
        filename: message.media_name,
        kind: message.media_kind,
        bytes,
      }),
      bytes,
    };
  }
  const payload = await invoke<MediaPayload>("media_payload", {
    messageId: message.id,
  });
  if (payload.status !== "local" || !payload.data_b64) return null;
  const bytes = base64ToBytes(payload.data_b64);
  return {
    mime: resolveMediaMime({
      declared: payload.mime || message.media_mime,
      filename: message.media_name,
      kind: message.media_kind,
      bytes,
    }),
    bytes,
  };
}

/** Display entry for one media message (blob URL included when local). */
export async function fetchMedia(message: MessageView): Promise<LoadedMedia> {
  if (isTauri()) {
    const meta = await invoke<MediaPayload>("media_payload_meta", {
      messageId: message.id,
    });
    if (meta.status !== "local") {
      return (await previewEntry(message, statusEntry(meta).status)) ?? statusEntry(meta);
    }
    const raw = await invoke<ArrayBuffer>("media_bytes", { messageId: message.id });
    const bytes = new Uint8Array(raw);
    // An empty body means the cached file vanished between the stat and the
    // read (cleanup ran in parallel); treat it as missing, not as a 0-byte file.
    if (bytes.byteLength === 0) return { status: "missing" };
    return buildEntry(meta, message, bytes);
  }
  const payload = await invoke<MediaPayload>("media_payload", {
    messageId: message.id,
  });
  if (payload.status === "local" && payload.data_b64) {
    return buildEntry(payload, message, base64ToBytes(payload.data_b64));
  }
  return (await previewEntry(message, statusEntry(payload).status)) ?? statusEntry(payload);
}
