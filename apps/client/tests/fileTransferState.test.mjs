// Attachment card state machine.
//
// The whole point of the feature is that the bubble never lies: one exclusive
// phase at a time, «Скачать» only when the bytes are really remote, «Открыть»
// only once the plaintext is on disk. These tests pin every transition and every
// platform label, including the decimal comma in the progress line.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";
import * as i18n from "../src/i18n.ts";
import * as format from "../src/format.ts";

import {
  detectFilePlatform,
  formatTransferProgress,
  platformSecondAction,
  resolveFileTransfer,
  runDeferredDownload,
  inlineTransfer,
  storageLocation,
  transferPercent,
} from "../src/fileTransferState.ts";

const SIZE = 274 * 1024 * 1024;

test("remounted video card renders the current transfer and then the inline player", () => {
  const require = createRequire(import.meta.url);
  const source = readFileSync(new URL("../src/components/MessageBubble.tsx", import.meta.url), "utf8");
  const js = ts.transpile(source + "\nexport { MediaContent };", {
    module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX,
  }, "MessageBubble.tsx");
  const exports = {};
  new Function("exports", "require", js)(exports, id => {
    if (id.startsWith("react")) return require(id);
    if (id === "../i18n.ts") return i18n;
    if (id === "../format") return format;
    return { default: () => null };
  });
  const render = (state, media) => renderToStaticMarkup(createElement(exports.MediaContent, {
    m: { id: "v", media_kind: "video", media_state: media ? "local" : "deferred" },
    media, fileTransfer: state && inlineTransfer(state),
  }));
  assert.match(render(), /Загрузить/);
  const partial = { stage: "downloading", received: 1024, total: 4096 };
  assert.match(render(partial), /<progress[^>]*value="25"/);
  assert.doesNotMatch(render(partial), /<button/);
  const unknown = render({ ...partial, total: 0 });
  assert.match(unknown, /<progress/);
  assert.match(unknown, /1,0 КБ/);
  assert.doesNotMatch(unknown, /value=|0%|NaN|Infinity/);
  assert.match(render({ stage: "decrypting" }), /Расшифровка/);
  assert.match(render({ stage: "failed" }), /Не удалось.*Повторить/);
  assert.match(render(null, { status: "local", url: "blob:clip" }), /<video[^>]*src="blob:clip"/);
});

test("inline video: immediate progress, remount, one request, decrypt and play", async () => {
  const active = new Set();
  let state, finish, requests = 0;
  const click = () => runDeferredDownload(active, "video", SIZE, () => {
    requests++;
    return new Promise(resolve => { finish = resolve; });
  }, next => { state = next; });
  const pending = click();
  assert.equal(inlineTransfer(state).percent, 0);
  state = { stage: "downloading", received: SIZE / 2, total: SIZE };
  assert.equal(inlineTransfer(state).percent, 50);
  await click();
  assert.equal(requests, 1);
  assert.match(inlineTransfer(state).progress, /50%/);
  state = { stage: "decrypting", received: SIZE, total: SIZE };
  assert.match(inlineTransfer(state).status, /Расшифровка|Decrypting/);
  assert.equal(inlineTransfer(state).progress, null);
  finish({ status: "local" });
  assert.equal(await pending, "local");
  assert.equal(state, null);
  assert.equal(active.size, 0);
});

test("inline media: indeterminate size still counts bytes", () => {
  for (const total of [0, undefined, Infinity, NaN]) {
    const view = inlineTransfer({ stage: "downloading", received: 1024 * 1024, total });
    assert.equal(view.total, 0);
    assert.match(view.progress, /1[.,]0/);
    assert.doesNotMatch(view.progress, /%|NaN|Infinity/);
  }
});

test("inline media: silent failure and decryption rejection both allow retry", async () => {
  const active = new Set();
  let state;
  const click = request => runDeferredDownload(active, "v", 0, request, next => { state = next; });
  for (const request of [async () => ({ status: "deferred" }), async () => { throw Error("decrypt"); }]) {
    await click(request);
    assert.equal(state.stage, "failed");
    assert.ok(inlineTransfer(state).error);
    assert.equal(inlineTransfer(state).primary.action, "download");
  }
  assert.equal(await click(async () => ({ status: "local" })), "local");
  assert.equal(state, null);
});

function resolve(input, platform = "windows") {
  return resolveFileTransfer(input, platform);
}

test("remote file offers exactly one download button", () => {
  const view = resolve({ mediaState: "local", mediaSize: SIZE });
  assert.equal(view.phase, "remote");
  assert.equal(view.primary?.action, "download");
  assert.equal(view.primary?.label, "Скачать");
  assert.equal(view.secondary, null);
  assert.equal(view.progress, null);
});

test("deferred and evicted files still download from the relay", () => {
  for (const state of ["deferred", "evicted", "relay"]) {
    const view = resolve({ mediaState: state, mediaSize: SIZE });
    assert.equal(view.phase, "remote", state);
    assert.equal(view.primary?.action, "download", state);
  }
});

test("an outgoing upload owns the card and never shows «Скачать»", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    upload: { stage: "uploading", state: "uploading", sent: 1024 * 1024, total: SIZE },
  });
  assert.equal(view.phase, "uploading");
  assert.equal(view.primary?.action, "cancel_upload");
  assert.equal(view.primary?.label, "Отменить");
  assert.equal(view.secondary, null);
  assert.equal(view.percent, 0);
  assert.match(view.status, /Отправка/);
});

test("a failed upload offers a resumable retry only", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    upload: { stage: "failed", state: "failed", sent: 512 * 1024 * 1024, total: SIZE },
  });
  assert.equal(view.phase, "upload_failed");
  assert.equal(view.primary?.action, "resume_upload");
  assert.equal(view.primary?.label, "Повторить");
  assert.equal(view.primary?.hint, "Продолжит с места обрыва");
  assert.equal(view.secondary, null);
  assert.match(view.status, /Не удалось отправить/);
});

test("a finished upload row falls back to the saved state", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    fileDownloaded: true,
    fileSavedName: "archive.zip",
    upload: { stage: "done", state: "done", sent: SIZE, total: SIZE },
  });
  assert.equal(view.phase, "ready");
});

test("downloading shows real bytes, percent and a cancel button", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    download: { stage: "downloading", received: 42.5 * 1024 * 1024, total: SIZE },
  });
  assert.equal(view.phase, "downloading");
  assert.equal(view.percent, 16);
  assert.equal(view.progress, "42,5 / 274,0 МБ · 16%");
  assert.equal(view.primary?.action, "cancel_download");
  assert.equal(view.primary?.label, "Отменить");
  assert.equal(view.secondary, null);
});

test("progress rounds to the nearest percent and never exceeds 100%", () => {
  assert.equal(transferPercent(1, 3), 33);
  assert.equal(transferPercent(0, 0), 0);
  assert.equal(transferPercent(500, 100), 100);
  assert.equal(transferPercent(99.7, 100), 99);
  assert.equal(formatTransferProgress(0, 0), "0,0 МБ");
  assert.equal(formatTransferProgress(3 * 1024 * 1024 * 1024, 0), "3072,0 МБ");
});

test("decrypting keeps the bar but names the real stage", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    download: { stage: "decrypting", received: SIZE, total: SIZE },
  });
  assert.equal(view.phase, "downloading");
  assert.equal(view.percent, 100);
  assert.equal(view.status, "Расшифровка…");
  assert.equal(view.primary?.action, "cancel_download");
});

test("a failed download returns to «Повторить» with the server message", () => {
  const view = resolve({
    mediaState: "local",
    mediaSize: SIZE,
    download: { stage: "failed", received: 10, total: SIZE, error: "сеть недоступна" },
  });
  assert.equal(view.phase, "remote");
  assert.equal(view.primary?.action, "download");
  assert.equal(view.primary?.label, "Повторить");
  assert.equal(view.error, "сеть недоступна");
});

test("ready on Windows opens the file and reveals it in Explorer", () => {
  const view = resolve(
    { mediaState: "local", mediaSize: SIZE, fileDownloaded: true, fileSavedName: "YouTube-Music-3.12.0.exe" },
    "windows",
  );
  assert.equal(view.phase, "ready");
  assert.equal(view.primary?.action, "open");
  assert.equal(view.primary?.label, "Открыть");
  assert.deepEqual(view.secondary, { action: "reveal", label: "Открыть папку" });
  assert.equal(view.savedName, "YouTube-Music-3.12.0.exe");
  // No button may download again once the file is local.
  for (const button of [view.primary, view.secondary]) {
    assert.notEqual(button?.action, "download");
  }
});

test("ready on Android opens and shares instead of revealing app storage", () => {
  const view = resolve({ mediaState: "local", fileDownloaded: true }, "android");
  assert.deepEqual(view.secondary, { action: "share", label: "Поделиться" });
});

test("ready on iPhone saves into Files through the share sheet", () => {
  const view = resolve({ mediaState: "local", fileDownloaded: true }, "ios");
  assert.deepEqual(view.secondary, { action: "share", label: "В Файлы" });
});

test("ready in a browser downloads the cached blob", () => {
  const view = resolve({ mediaState: "local", fileDownloaded: true }, "web");
  assert.deepEqual(view.secondary, { action: "save", label: "Сохранить" });
});

test("a saved name alone does not pretend the file is on disk", () => {
  const view = resolve({ mediaState: "local", fileSavedName: "old.zip" });
  assert.equal(view.phase, "remote");
  assert.equal(view.primary?.action, "download");
});

test("expired and missing files show a status without dead buttons", () => {
  const expired = resolve({ mediaState: "expired", mediaSize: SIZE });
  assert.equal(expired.phase, "expired");
  assert.equal(expired.primary, null);
  assert.equal(expired.secondary, null);
  assert.match(expired.status, /истёк/);

  for (const state of ["missing", "none"]) {
    const view = resolve({ mediaState: state });
    assert.equal(view.phase, "missing", state);
    assert.equal(view.primary, null, state);
    assert.equal(view.secondary, null, state);
  }
});

test("an upload in flight wins over a stored download of the same message", () => {
  const view = resolve({
    mediaState: "local",
    fileDownloaded: true,
    download: { stage: "downloading", received: 1, total: 10 },
    upload: { stage: "uploading", sent: 5, total: 10 },
  });
  assert.equal(view.phase, "uploading");
});

test("platform detection follows the shell, then the user agent", () => {
  assert.equal(detectFilePlatform({ isTauri: true, os: "windows" }), "windows");
  assert.equal(detectFilePlatform({ isTauri: true, os: "android" }), "android");
  assert.equal(detectFilePlatform({ isTauri: true, os: "ios" }), "ios");
  assert.equal(detectFilePlatform({ isTauri: true, os: "macos" }), "desktop");
  assert.equal(detectFilePlatform({ isTauri: true, os: "linux" }), "desktop");
  // Before `current_platform` answers, the WebView user agent still keeps an
  // Android phone away from the desktop “Открыть папку” wording.
  assert.equal(
    detectFilePlatform({
      isTauri: true,
      userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 8) AppleWebKit/537.36",
    }),
    "android",
  );
  assert.equal(
    detectFilePlatform({
      isTauri: true,
      userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/131.0",
    }),
    "windows",
  );
  assert.equal(
    detectFilePlatform({ userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)" }),
    "ios",
  );
  assert.equal(
    detectFilePlatform({ userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", standalone: true }),
    "web",
  );
});

test("every platform has a human storage location", () => {
  for (const platform of ["windows", "desktop", "android", "ios", "web"]) {
    assert.ok(storageLocation(platform).length > 3, platform);
    assert.ok(platformSecondAction(platform).label.length > 2, platform);
  }
  assert.match(storageLocation("windows"), /Загрузки/);
});
