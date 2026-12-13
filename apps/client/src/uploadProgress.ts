// Text for the outgoing media bubble while it is being sent.
import type { UploadState } from "./types";

const MB = 1024 * 1024;

function mb(bytes: number): string {
  return (bytes / MB).toFixed(1).replace(".", ",");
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
    return `Не удалось отправить • ${mb(state.sent)} / ${mb(state.total)} МБ`;
  }
  if (state.state === "paused") {
    return `Загрузка приостановлена • ${mb(state.sent)} / ${mb(state.total)} МБ`;
  }
  switch (state.stage) {
    case "encrypting":
      return "Шифрование…";
    case "uploading": {
      const chunks =
        state.chunksTotal && state.chunksTotal > 0
          ? ` • ${state.chunksDone ?? 0}/${state.chunksTotal} фрагм.`
          : "";
      return `Загрузка: ${uploadPercent(state)}% • ${mb(state.sent)} / ${mb(state.total)} МБ${chunks}`;
    }
    case "done":
      return "Отправлено";
    case "cancelled":
      return "Отменено";
  }
}

/** Small note under a paused/failed transfer. */
export function uploadHint(state: UploadState): string | null {
  if (state.state === "failed" || state.stage === "failed") {
    return "Повторить — продолжит с места обрыва";
  }
  if (state.state === "paused") {
    return "Продолжит с места обрыва";
  }
  return null;
}
