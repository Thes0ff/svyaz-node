// Chunked media upload: the bubble must show honest progress, a resumable
// paused/failed state and the exact byte/chunk counters. These cases mirror the
// numbers the native engine and the browser engine emit for `SVYZCH01` uploads.

import assert from "node:assert/strict";
import test from "node:test";

import { uploadHint, uploadLabel, uploadPercent } from "../src/uploadProgress.ts";

const MB = 1024 * 1024;

test("uploadPercent: uploading bytes map to 0..100", () => {
  assert.equal(uploadPercent({ stage: "uploading", sent: 0, total: 4 * MB }), 0);
  assert.equal(uploadPercent({ stage: "uploading", sent: 1 * MB, total: 4 * MB }), 25);
  assert.equal(uploadPercent({ stage: "uploading", sent: 4 * MB, total: 4 * MB }), 100);
  // Never above 100 even if the relay reported an over-count.
  assert.equal(uploadPercent({ stage: "uploading", sent: 5 * MB, total: 4 * MB }), 100);
});

test("uploadPercent: encrypting/failed/paused keep the last bar value", () => {
  assert.equal(uploadPercent({ stage: "encrypting", sent: 0, total: 4 * MB }), 0);
  assert.equal(uploadPercent({ stage: "failed", sent: 2 * MB, total: 4 * MB }), 50);
  assert.equal(
    uploadPercent({ stage: "uploading", state: "paused", sent: 1 * MB, total: 4 * MB }),
    25,
  );
  // A zero total must not divide by zero.
  assert.equal(uploadPercent({ stage: "uploading", sent: 10, total: 0 }), 0);
});

test("uploadLabel: chunk counters are appended while uploading", () => {
  assert.equal(
    uploadLabel({
      stage: "uploading",
      sent: MB,
      total: 2 * MB,
      chunksDone: 2,
      chunksTotal: 5,
    }),
    "Загрузка: 50% • 1,0 / 2,0 МБ • 2/5 фрагм.",
  );
  // Without chunk info the label stays the plain byte form.
  assert.equal(
    uploadLabel({ stage: "uploading", sent: MB, total: 2 * MB }),
    "Загрузка: 50% • 1,0 / 2,0 МБ",
  );
});

test("uploadLabel: paused and failed are distinct, resumable states", () => {
  const paused = uploadLabel({
    stage: "uploading",
    state: "paused",
    sent: MB,
    total: 4 * MB,
  });
  assert.match(paused, /приостановлена/);
  assert.match(paused, /1,0 \/ 4,0 МБ/);

  const failed = uploadLabel({ stage: "failed", sent: 3 * MB, total: 4 * MB });
  assert.match(failed, /Не удалось отправить/);
  assert.match(failed, /3,0 \/ 4,0 МБ/);
});

test("uploadLabel: encryption / done / cancelled", () => {
  assert.equal(uploadLabel({ stage: "encrypting", sent: 0, total: 4 * MB }), "Шифрование…");
  assert.equal(uploadLabel({ stage: "done", sent: 4 * MB, total: 4 * MB }), "Отправлено");
  assert.equal(uploadLabel({ stage: "cancelled", sent: 0, total: 4 * MB }), "Отменено");
});

test("uploadHint: only paused/failed offer a resume affordance", () => {
  assert.match(
    uploadHint({ stage: "failed", sent: 1, total: 4 }) ?? "",
    /с места обрыва/,
  );
  assert.match(
    uploadHint({ stage: "uploading", state: "paused", sent: 1, total: 4 }) ?? "",
    /с места обрыва/,
  );
  assert.equal(uploadHint({ stage: "uploading", sent: 1, total: 4 }), null);
  assert.equal(uploadHint({ stage: "encrypting", sent: 0, total: 4 }), null);
});
