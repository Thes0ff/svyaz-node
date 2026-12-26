// Attachment transfer states — one honest machine for every platform.
//
// A file bubble must never claim something that is not true, and a button must
// never do something other than what it says. The rules live here (DOM-free, no
// React, no Tauri) so Node tests can pin every transition:
//
//   uploading ──► upload_failed ──► uploading …        (own outgoing file)
//   remote ──► downloading ──► ready                   (relay → local folder)
//   remote ──► expired                                 (relay dropped the blob)
//
// “Открыть” exists only in `ready` and always reads the local file: opening can
// never trigger a second network transfer.

export type FilePlatform = "windows" | "android" | "ios" | "web" | "desktop";

export type FilePhase =
  | "uploading"
  | "upload_failed"
  | "remote"
  | "downloading"
  | "ready"
  | "expired"
  | "missing";

export type FileAction =
  | "download"
  | "cancel_download"
  | "cancel_upload"
  | "resume_upload"
  | "open"
  | "reveal"
  | "share"
  | "save";

export interface FileActionButton {
  action: FileAction;
  label: string;
  hint?: string;
}

export interface FileTransferView {
  phase: FilePhase;
  /** 0..100, integer. */
  percent: number;
  received: number;
  total: number;
  /** «42,5 / 274,0 МБ · 16%» while bytes move, `null` otherwise. */
  progress: string | null;
  /** One short line under the name: «Скачивание…», «Готово», … */
  status: string;
  primary: FileActionButton | null;
  secondary: FileActionButton | null;
  savedName: string | null;
  error: string | null;
}

export interface FileUploadInput {
  stage?: string;
  state?: string;
  sent?: number;
  total?: number;
  error?: string | null;
}

export interface FileDownloadInput {
  stage?: string;
  received?: number;
  total?: number;
  error?: string | null;
  savedName?: string | null;
}

export interface FileTransferInput {
  mediaState?: string | null;
  fileDownloaded?: boolean;
  fileSavedName?: string | null;
  mediaSize?: number | null;
  upload?: FileUploadInput | null;
  download?: FileDownloadInput | null;
}

export interface PlatformHints {
  /** Running inside the Tauri shell rather than a browser tab. */
  isTauri?: boolean;
  /** `std::env::consts::OS` from the shell command, if known. */
  os?: string | null;
  userAgent?: string | null;
  /** Installed PWA (`display-mode: standalone`). */
  standalone?: boolean;
}

const MB = 1024 * 1024;

function mb(bytes: number): string {
  return (Math.max(0, bytes) / MB).toFixed(1).replace(".", ",");
}

function finite(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? Math.max(0, value) : 0;
}

export function transferPercent(received: number, total: number): number {
  if (!Number.isFinite(total) || total <= 0) return 0;
  const seen = Math.max(0, received);
  // Round for the human-readable label («16%»), but never claim 100% before
  // the last byte arrived: only a complete transfer is a complete bar.
  let percent = Math.min(100, Math.max(0, Math.round((seen / total) * 100)));
  if (percent >= 100 && seen < total) percent = 99;
  return percent;
}

/** «42,5 / 274,0 МБ · 16%» — decimal comma, real bytes, no fake spinner. */
export function formatTransferProgress(received: number, total: number): string {
  const seen = finite(received);
  const size = finite(total);
  if (size <= 0) return `${mb(seen)} МБ`;
  return `${mb(seen)} / ${mb(size)} МБ · ${transferPercent(seen, size)}%`;
}

/** Where the file goes on this device, as shown in the UI. */
export function storageLocation(platform: FilePlatform): string {
  switch (platform) {
    case "windows":
    case "desktop":
      return "Загрузки → Связь";
    case "android":
      return "Папка «Связь» в памяти устройства";
    case "ios":
      return "Файлы → Связь";
    default:
      return "Хранилище браузера";
  }
}

/**
 * Which buttons follow the primary «Открыть» on this platform.
 *
 * Windows opens Explorer with the file selected, Android cannot reveal app
 * storage at all (the share sheet is the useful action), and iPhone/PWA has no
 * file manager — the share sheet saves into «Файлы».
 */
export function platformSecondAction(platform: FilePlatform): FileActionButton {
  switch (platform) {
    case "windows":
    case "desktop":
      return { action: "reveal", label: "Открыть папку" };
    case "android":
      return { action: "share", label: "Поделиться" };
    case "ios":
      return { action: "share", label: "В Файлы" };
    default:
      return { action: "save", label: "Сохранить" };
  }
}

export function detectFilePlatform(hints: PlatformHints): FilePlatform {
  const os = (hints.os ?? "").toLowerCase();
  const ua = (hints.userAgent ?? "").toLowerCase();
  if (hints.isTauri) {
    if (os === "windows") return "windows";
    if (os === "android") return "android";
    if (os === "ios") return "ios";
    // The shell reports the OS once `current_platform` answers; before that (and
    // in a shell without the command) the WebView user agent is just as honest.
    // Android phones must never be labelled as a desktop folder.
    if (!os) {
      if (/android/.test(ua)) return "android";
      if (/iphone|ipad|ipod/.test(ua)) return "ios";
      if (/windows/.test(ua)) return "windows";
    }
    return "desktop";
  }
  if (/iphone|ipad|ipod/.test(ua)) return "ios";
  return "web";
}

function uploadView(input: FileTransferInput): FileTransferView | null {
  const upload = input.upload;
  if (!upload) return null;
  const stage = upload.stage ?? "";
  const state = upload.state ?? "";
  const sent = finite(upload.sent);
  const total = Math.max(finite(upload.total), finite(input.mediaSize));
  const failed = state === "failed" || stage === "failed";
  if (failed) {
    return {
      phase: "upload_failed",
      percent: transferPercent(sent, total),
      received: sent,
      total,
      progress: null,
      status: `Не удалось отправить · ${mb(sent)} / ${mb(total)} МБ`,
      primary: {
        action: "resume_upload",
        label: "Повторить",
        hint: "Продолжит с места обрыва",
      },
      secondary: null,
      savedName: null,
      error: upload.error ?? null,
    };
  }
  if (stage === "encrypting" || stage === "uploading" || state === "paused") {
    return {
      phase: "uploading",
      percent: transferPercent(sent, total),
      received: sent,
      total,
      progress: stage === "uploading" ? formatTransferProgress(sent, total) : null,
      status: stage === "encrypting" ? "Шифрование…" : "Отправка на сервер…",
      primary: { action: "cancel_upload", label: "Отменить" },
      secondary: null,
      savedName: null,
      error: null,
    };
  }
  // `done` / `cancelled`: the upload row disappears and the normal card returns.
  return null;
}

function downloadView(input: FileTransferInput): FileTransferView | null {
  const download = input.download;
  if (!download) return null;
  const stage = download.stage ?? "";
  if (stage !== "downloading" && stage !== "decrypting" && stage !== "failed") return null;
  const received = finite(download.received);
  const total = Math.max(finite(download.total), finite(input.mediaSize));
  if (stage === "failed") {
    return {
      phase: "remote",
      percent: transferPercent(received, total),
      received,
      total,
      progress: null,
      status: "Не удалось скачать файл",
      primary: { action: "download", label: "Повторить" },
      secondary: null,
      savedName: null,
      error: download.error ?? "Проверьте соединение и попробуйте снова",
    };
  }
  return {
    phase: "downloading",
    percent: transferPercent(received, total),
    received,
    total,
    progress: formatTransferProgress(received, total),
    status: stage === "decrypting" ? "Расшифровка…" : "Скачивание…",
    primary: { action: "cancel_download", label: "Отменить" },
    secondary: null,
    savedName: null,
    error: null,
  };
}

/**
 * Resolve the whole card. Order matters: an upload in progress owns the bubble
 * (no «Скачать» next to a file that is still being sent), a live download owns
 * it next, and only then do stored/local facts decide.
 */
export function resolveFileTransfer(
  input: FileTransferInput,
  platform: FilePlatform,
): FileTransferView {
  const uploading = uploadView(input);
  if (uploading) return uploading;

  // An expired relay blob wins over a stale failure row: the retry button
  // would only produce the same 404 again.
  if (input.mediaState === "expired") {
    return {
      phase: "expired",
      percent: 0,
      received: 0,
      total: finite(input.mediaSize),
      progress: null,
      status: "Срок хранения файла на сервере истёк",
      primary: null,
      secondary: null,
      savedName: null,
      error: null,
    };
  }
  if (input.mediaState === "missing" || input.mediaState === "none") {
    return {
      phase: "missing",
      percent: 0,
      received: 0,
      total: finite(input.mediaSize),
      progress: null,
      status: "Файл недоступен",
      primary: null,
      secondary: null,
      savedName: null,
      error: null,
    };
  }

  const downloading = downloadView(input);
  if (downloading) return downloading;

  const savedName = input.fileSavedName ?? null;
  if (input.fileDownloaded) {
    return {
      phase: "ready",
      percent: 100,
      received: finite(input.mediaSize),
      total: finite(input.mediaSize),
      progress: null,
      status: "Сохранено на устройстве",
      primary: { action: "open", label: "Открыть" },
      secondary: platformSecondAction(platform),
      savedName,
      error: null,
    };
  }

  return {
    phase: "remote",
    percent: 0,
    received: 0,
    total: finite(input.mediaSize),
    progress: null,
    status: "Файл на сервере",
    primary: { action: "download", label: "Скачать" },
    secondary: null,
    savedName,
    error: null,
  };
}
