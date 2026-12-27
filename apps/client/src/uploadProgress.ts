import { locale } from "./i18n.ts";
import { t as tr } from "./i18n.ts";
// Text for the outgoing media bubble while it is being sent.
import type { UploadState } from "./types";

const MB = 1024 * 1024;

function mb(bytes: number): string {
  return (bytes / MB).toLocaleString(locale(), {minimumFractionDigits: 1, maximumFractionDigits: 1, useGrouping: false});
}

export function uploadPercent(state: UploadState): number {
  if (state.total <= 0) return 0;
  if (state.stage !== "uploading" && state.stage !== "failed" && state.state !== "paused") {
    return 0;
  }
  return Math.max(0, Math.min(100, Math.floor((state.sent / state.total) * 100)));
}

/** «Шифрование…» → «Загрузка: 45% • 3,2 / 7,1 МБ». */
export function uploadLabel(state: UploadState): string {
  if (state.state === "failed" || state.stage === "failed") {
    return tr("uploadProgress1869", { v0: mb(state.sent), v1: mb(state.total) });
  }
  if (state.state === "paused") {
    return tr("uploadProgress1870", { v0: mb(state.sent), v1: mb(state.total) });
  }
  switch (state.stage) {
    case "encrypting":
      return tr("fileTransferState1528");
    case "uploading": {
      const chunks =
        state.chunksTotal && state.chunksTotal > 0
          ? tr("uploadProgress1871", { v0: state.chunksDone ?? 0, v1: state.chunksTotal })
          : "";
      return tr("uploadProgress1872", { v0: uploadPercent(state), v1: mb(state.sent), v2: mb(state.total), v3: chunks });
    }
    case "done":
      return tr("MessageBubble789");
    case "cancelled":
      return tr("uploadProgress1873");
  }
}

/** Small note under a paused/failed transfer. */
export function uploadHint(state: UploadState): string | null {
  if (state.state === "failed" || state.stage === "failed") {
    return tr("uploadProgress1874");
  }
  if (state.state === "paused") {
    return tr("fileTransferState1527");
  }
  return null;
}
