import assert from "node:assert/strict";
import test from "node:test";

import { resolveFileTransfer } from "../src/fileTransferState.ts";
import { uploadHttpFailure } from "../src/uploadHttpFailure.ts";
import { errorMessage } from "../src/errorText.ts";
import { formatBytes } from "../src/format.ts";

const FILE_TOO_LARGE =
  "Файл слишком большой: сервер или прокси (Nginx) отклонил запрос (HTTP 413). Проверьте лимит размера файлов и client_max_body_size.";

test("proxy HTML never reaches the notification", () => {
  for (const status of [413, 502, 503, 504, 422]) {
    const text = errorMessage(new Error(`<html><head><title>${status} Error</title></head><body>nginx</body></html>`));
    assert.equal(text, uploadHttpFailure(status)?.message ?? `Ошибка запроса (HTTP ${status}).`);
  }
  assert.doesNotMatch(errorMessage("<BODY>proxy failure"), /BODY|proxy/);
});

test("upload progress and failure use a single localized size", () => {
  const total = 11.5 * 1024 ** 2;
  assert.equal(formatBytes(total), "11,5 МБ");
  assert.equal(errorMessage("HTTP 413"), FILE_TOO_LARGE);
  const card = stage => resolveFileTransfer({ mediaState: "local", mediaSize: total, upload: {stage, sent: 0, total} }, "web");
  assert.equal(card("failed").status, "Не удалось отправить · 0,0 / 11,5 МБ");
  assert.equal(card("uploading").progress, "0,0 / 11,5 МБ · 0%");
});

test("HTML 413 response gets the actionable exact file-size toast", () => {
  const failure = uploadHttpFailure(413);
  assert.equal(failure?.code, "payload_too_large");
  assert.equal(failure?.message, FILE_TOO_LARGE);
});

test("HTML gateway failures explain transient 502, 503 and 504 responses", () => {
  for (const status of [502, 503, 504]) {
    const failure = uploadHttpFailure(status);
    assert.equal(failure?.code, `http_${status}`);
    assert.match(failure?.message ?? "", new RegExp(`HTTP ${status}`));
    assert.doesNotMatch(failure?.message ?? "", /<html/i);
  }
});

test("a failed upload card exposes its reason and retry action", () => {
  const view = resolveFileTransfer(
    {
      mediaState: "local",
      mediaSize: 10 * 1024 * 1024,
      upload: { stage: "failed", state: "failed", sent: 0, total: 10 * 1024 * 1024, error: FILE_TOO_LARGE },
    },
    "web",
  );
  assert.equal(view.phase, "upload_failed");
  assert.equal(view.error, FILE_TOO_LARGE);
  assert.equal(view.primary?.action, "resume_upload");
});
