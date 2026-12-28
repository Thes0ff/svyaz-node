import { russianSource } from './localizedSource.mjs';
// Unit tests for the 0.1.3 audit helpers: diagnostic log sanitizing, WebSocket
// backoff, upload progress labels, the error banner auto-hide timer and the
// front/back camera switch sequence. Node strips the TypeScript types natively.

import assert from "node:assert/strict";
import test from "node:test";

import { readFileSync } from "node:fs";
import { DiagLog, DIAG_CAPACITY, sanitizeDetail, sanitizeText, sanitizeUrl } from "../src/diagnostics.ts";
import { errorMessage } from "../src/errorText.ts";
import { backoffDelay, WsClient } from "../src/web/ws.ts";
import { uploadLabel, uploadPercent } from "../src/uploadProgress.ts";
import { AutoHideTimer, ERROR_AUTO_HIDE_MS, isStickyError } from "../src/autoHide.ts";
import {
  oppositeFacing,
  pickFallbackCamera,
  shouldMirrorPreview,
  switchCameraTrack,
} from "../src/services/cameraSwitch.ts";

test("WS sends only the auth frame until Ready, then drains the queue", (t) => {
  const original = globalThis.WebSocket;
  const previousWindow = globalThis.window;
  let socket;
  const frames = [];
  globalThis.window = globalThis;
  globalThis.WebSocket = class {
    static OPEN = 1;
    readyState = 1;
    constructor(url) { this.url = url; socket = this; }
    send(frame) { frames.push(frame); }
    close() {}
  };
  const client = new WsClient("https://node.example", "secret", {
    onOpen() {}, onEvent() {}, onClose() {},
  });
  t.after(() => {
    client.close();
    globalThis.WebSocket = original;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  });
  client.connect();
  assert.equal(socket.url, "wss://node.example/ws");
  socket.onopen();
  client.send({ type: "ping" });
  assert.equal(client.connected, false);
  assert.deepEqual(frames, ["Bearer secret"]);
  socket.onmessage({ data: '{"type":"ready"}' });
  assert.equal(client.connected, true);
  assert.deepEqual(frames, ["Bearer secret", '{"type":"ping"}']);
});

test("WS retries a mismatch after 60s and ignores a probe overtaken by wake", async (t) => {
  const { WebSocket, window } = globalThis;
  const timers = new Map();
  let socket;
  globalThis.window = {
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; },
    clearTimeout(fn) { timers.delete(fn); },
    setInterval() { return 1; }, clearInterval() {},
  };
  globalThis.WebSocket = class {
    static OPEN = 1;
    readyState = 1;
    constructor() { socket = this; }
    close() {}
  };
  const client = new WsClient("http://127.0.0.1:8088", "test", {
    onOpen() {}, onEvent() {}, async onClose() { return 60_000; },
  });
  t.after(() => {
    client.close();
    globalThis.WebSocket = WebSocket;
    if (window === undefined) delete globalThis.window;
    else globalThis.window = window;
  });
  client.connect();
  socket.onclose({ code: 1006 });
  await Promise.resolve();
  assert.deepEqual([...timers.values()], [60_000]);
  const [retry] = timers.keys();
  timers.delete(retry);
  retry();
  socket.onclose({ code: 1006 });
  client.wake();
  socket.onmessage({ data: '{"type":"ready"}' });
  await Promise.resolve();
  assert.equal(client.connected, true);
  assert.equal(timers.size, 0);
});

// ---------------------------------------------------------------- diagnostics

test("nested and persisted diagnostic details are scrubbed", () => {
  const obj = { items: [{ body: "leak", recovery: ["leak"], private: "leak", status: 201 }] };
  obj.self = obj;
  const detail = sanitizeDetail(obj);
  assert.match(detail, /201/);
  assert.doesNotMatch(detail, /leak/);
  const storage = { getItem: () => JSON.stringify([{ t: 1, level: "warn", cat: "token=leak",
    msg: 'old data={"child":[{"text":"some \\"leak\\" here","content":"leak"}]} password=leak' }]) };
  const log = new DiagLog(storage);
  assert.match(log.format({}), /old data/);
  assert.doesNotMatch(JSON.stringify(log.list()) + log.format({}), /leak/);
});

test("bounded developer export retains header and complete recent UTF-8 lines", async () => {
  const { exportDiagLogBounded } = await import("../src/logExport.ts");
  const { diag } = await import("../src/diagnostics.ts");
  for (let i = 0; i < 400; i++) diag.info("ws", `${"ёж🦔".repeat(80)} end ${i}`);
  const text = await exportDiagLogBounded();
  diag.clear();
  assert.ok(Buffer.byteLength(text) <= 65536);
  assert.match(text, /^# app: .*\n# version: .*\n# platform: .*\n# online: .*\n# exported_at: .*\n\d{4}-/);
  assert.doesNotMatch(text, /user_agent|�|end 0\n/);
  assert.match(text, /end 399$/);
});

test("feedback routing, build config and isolated delivery", async (t) => {
  const { feedbackRoute, validateDeveloperConfig, postDeveloperEnvelope, developerPolicyEnabled } = await import("../src/developerFeedbackConfig.ts");
  assert.equal(developerPolicyEnabled({}), true);
  assert.equal(developerPolicyEnabled({ developer_feedback_enabled: false }), false);
  assert.throws(() => developerPolicyEnabled(null));
  const key = btoa("x".repeat(32));
  const url = "https://receiver.example";
  const config = validateDeveloperConfig(url, "key-1", key);
  assert.ok(config);
  assert.ok(validateDeveloperConfig("http://[::1]:8080", "test", key));
  for (const args of [[], [url, "bad id", key], [url, "ok", key, "false"], [url,"ok",btoa("\0".repeat(32))],
    [url,"ok",btoa("x")], ["http://receiver.example","ok",key], ["https://user@receiver.example","ok",key]]) {
    assert.equal(validateDeveloperConfig(...args), null);
  }
  assert.equal(feedbackRoute("complaint", null), "node");
  for (const kind of ["bug", "suggestion"]) {
    assert.equal(feedbackRoute(kind, { configured: true, enabled: true }), "developer");
    assert.equal(feedbackRoute(kind, { configured: true, enabled: false }), "disabled");
    assert.equal(feedbackRoute(kind, { configured: false, enabled: false }), "unconfigured");
  }
  const calls = [];
  let status = 201;
  t.mock.method(globalThis, "fetch", async (...args) => {
    calls.push(args);
    if (!status) throw new TypeError("blocked");
    return { status };
  });
  const any = AbortSignal.any;
  try {
    AbortSignal.any = undefined;
    await postDeveloperEnvelope(config, "sealed");
    for (const [code, error] of [[429,"rate_limited"],[413,"too_large"],[503,"unavailable"],[404,"unavailable"],[302,"network"],[0,"network"]]) {
      status = code;
      await assert.rejects(postDeveloperEnvelope(config, "sealed"), new RegExp(`feedback_${error}`));
    }
  } finally { AbortSignal.any = any; }
  assert.equal(calls.length, 7);
  for (const [path, init] of calls) {
    assert.equal(path, `${url}/api/developer-feedback`);
    assert.deepEqual(init.headers, { "Content-Type": "application/json" });
    assert.equal(init.method, "POST");
    assert.equal(init.body, "sealed");
    assert.equal(init.credentials, "omit");
    assert.equal(init.redirect, "error");
    assert.equal(init.referrerPolicy, "no-referrer");
  }
});

test("sanitizeUrl drops query strings and invite codes", () => {
  assert.equal(sanitizeUrl("wss://chat.example/ws?token=abc.def"), "wss://chat.example/ws");
  assert.equal(sanitizeUrl("https://chat.example/invite/ABCD1234#x"), "https://chat.example/invite/…");
});

test("sanitizeText masks bearer tokens, secrets, recovery keys and blobs", () => {
  const out = sanitizeText(
    'Bearer eyJhbGciOi.payload.sig password=hunter2 {"identity_secret":"c2VjcmV0"} ' +
      "ABCD-EFGH-IJKL-MNOP " +
      "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlq",
  );
  assert.ok(!out.includes("eyJhbGciOi"), out);
  assert.ok(!out.includes("hunter2"), out);
  assert.ok(!out.includes("c2VjcmV0"), out);
  assert.ok(!out.includes("ABCD-EFGH"), out);
  assert.ok(!out.includes("QUJDREVGR0hJSktMTU5P"), out);
});

test("sanitizeText keeps UUIDs readable", () => {
  const id = "3f2c1a9e-5b7d-4c11-9a0e-1234567890ab";
  assert.ok(sanitizeText(`device ${id}`).includes(id));
});

test("sanitizeDetail masks secret field names and message text", () => {
  const out = sanitizeDetail({
    status: 401,
    code: "invalid",
    access_token: "tok-123",
    password: "p",
    text: "привет, это секрет",
    body: "тело",
    recovery_key: "x",
  });
  assert.ok(out.includes("status=401"));
  assert.ok(out.includes("code=invalid"), "status/code are diagnostic, not secret");
  for (const leaked of ["tok-123", "привет", "тело"]) assert.ok(!out.includes(leaked), out);
  assert.ok(out.includes("password=***"));
});

test("DiagLog is a bounded ring buffer that persists and clears", () => {
  const store = new Map();
  const storage = {
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => store.set(k, v),
    removeItem: (k) => store.delete(k),
  };
  const log = new DiagLog(storage, 5);
  let notified = 0;
  log.subscribe(() => notified++);
  for (let i = 0; i < 8; i++) log.info("ws", `event ${i}`);
  assert.equal(log.list().length, 5);
  assert.equal(log.list()[0].msg, "event 3");
  assert.equal(notified, 8);
  log.flush();
  assert.equal(new DiagLog(storage, 5).list().length, 5, "survives reload");
  const text = log.format({ version: "0.1.2" });
  assert.ok(text.startsWith("# version: 0.1.2"));
  log.clear();
  assert.equal(log.list().length, 0);
  assert.equal(new DiagLog(storage, 5).list().length, 0);
  assert.equal(DIAG_CAPACITY, 400);
});

test("errorMessage strips the raw Error prefix", () => {
  assert.equal(errorMessage(new Error("Error: файл больше 1.0 МБ")), "файл больше 1.0 МБ");
  assert.equal(errorMessage("Error: нет связи"), "нет связи");
  assert.equal(errorMessage("обычная ошибка"), "обычная ошибка");
});

test("admin access list exposes ban/unban through node_management", () => {
  const settings = russianSource(readFileSync(new URL("../src/components/SettingsScreen.tsx", import.meta.url), "utf8"));
  assert.match(settings, /\"Забанить\"|Забанить/);
  assert.match(settings, /Разбанить/);
  assert.match(settings, /admin\/users\//);
  assert.match(settings, /user\.user_id !== meId/);
  assert.match(settings, /user\.banned/);
  assert.match(settings, /<AdminAccess meId=/);
  const engine = readFileSync(new URL("../../../crates/client-core/src/engine.rs", import.meta.url), "utf8");
  assert.match(engine, /\["", "api", "admin", "users", user_id, "ban"\]/);
});

test("DiagLog sanitizes what it stores", () => {
  const log = new DiagLog(null);
  log.error("http", "POST https://x/api/auth/login?token=zzz failed", { password: "pw" });
  const [entry] = log.list();
  assert.ok(!entry.msg.includes("zzz"));
  assert.ok(!entry.msg.includes("pw "));
  assert.ok(entry.msg.includes("password=***"));
});

// -------------------------------------------------------------------- backoff

test("backoffDelay grows exponentially, is capped and jittered", () => {
  const mid = () => 0.5;
  assert.equal(backoffDelay(1, mid), 800);
  assert.equal(backoffDelay(2, mid), 1600);
  assert.equal(backoffDelay(3, mid), 3200);
  assert.equal(backoffDelay(50, mid), 30000);
  assert.ok(backoffDelay(50, () => 1) <= 39000);
  assert.ok(backoffDelay(1, () => 0) >= 400);
});

// ------------------------------------------------------------ upload progress

test("upload progress label and percent", () => {
  assert.equal(uploadLabel({ stage: "encrypting", sent: 0, total: 0 }), "Шифрование…");
  const state = { stage: "uploading", sent: 3.2 * 1024 * 1024, total: 7.1 * 1024 * 1024 };
  assert.equal(uploadPercent(state), 45);
  assert.equal(uploadLabel(state), "Загрузка: 45% • 3,2 / 7,1 МБ");
  assert.equal(uploadPercent({ stage: "uploading", sent: 10, total: 0 }), 0);
  assert.equal(uploadPercent({ stage: "uploading", sent: 20, total: 10 }), 100);
  assert.equal(uploadLabel({ stage: "cancelled", sent: 0, total: 1 }), "Отменено");
});

// ------------------------------------------------------------ error auto-hide

function fakeTimers() {
  let now = 0;
  let seq = 0;
  const pending = new Map();
  return {
    api: {
      set: (fn, ms) => {
        const id = ++seq;
        pending.set(id, { fn, at: now + ms });
        return id;
      },
      clear: (id) => pending.delete(id),
    },
    advance(ms) {
      now += ms;
      for (const [id, t] of [...pending]) {
        if (t.at <= now) {
          pending.delete(id);
          t.fn();
        }
      }
    },
  };
}

test("error banner hides after 5 s and a new error restarts the timer", () => {
  const clock = fakeTimers();
  let hidden = 0;
  const timer = new AutoHideTimer(() => hidden++, ERROR_AUTO_HIDE_MS, clock.api);
  timer.show();
  clock.advance(4000);
  assert.equal(hidden, 0);
  timer.show(); // new error
  clock.advance(4000);
  assert.equal(hidden, 0, "countdown restarted");
  clock.advance(1000);
  assert.equal(hidden, 1);
  assert.equal(timer.pending, false);
});

test("hover pauses the banner; sticky errors never auto-hide", () => {
  const clock = fakeTimers();
  let hidden = 0;
  const timer = new AutoHideTimer(() => hidden++, 5000, clock.api);
  timer.show();
  timer.pause();
  clock.advance(10_000);
  assert.equal(hidden, 0);
  timer.resume();
  clock.advance(5000);
  assert.equal(hidden, 1);

  assert.ok(isStickyError("Нарушена проверка целостности сообщения"));
  assert.ok(!isStickyError("Не удалось отправить сообщение"));
  timer.show(true);
  clock.advance(60_000);
  assert.equal(hidden, 1);
});

// -------------------------------------------------------------- camera switch

class FakeTrack {
  constructor(deviceId) {
    this.kind = "video";
    this.deviceId = deviceId;
    this.enabled = true;
    this.stopped = false;
  }
  stop() {
    this.stopped = true;
  }
  getSettings() {
    return { deviceId: this.deviceId };
  }
}

function streamOf(track) {
  return { getVideoTracks: () => [track], getTracks: () => [track] };
}

const CAMERAS = [
  { kind: "videoinput", deviceId: "front", label: "Front camera" },
  { kind: "videoinput", deviceId: "back", label: "Back camera" },
  { kind: "audioinput", deviceId: "mic", label: "Mic" },
];

function deps({ open, senders = [] }) {
  const calls = [];
  return {
    calls,
    deps: {
      getUserMedia: async (constraints) => {
        calls.push(constraints.video);
        return open(constraints.video, calls.length);
      },
      enumerateDevices: async () => CAMERAS,
      senders: () => senders,
      baseConstraints: { width: { ideal: 640 } },
    },
  };
}

function fakeSender() {
  const sender = { track: null, replaceTrack: async (t) => void (sender.track = t) };
  return sender;
}

test("helpers: opposite facing, preview mirror, fallback device", () => {
  assert.equal(oppositeFacing("user"), "environment");
  assert.equal(shouldMirrorPreview("user"), true);
  assert.equal(shouldMirrorPreview("environment"), false);
  assert.equal(pickFallbackCamera(CAMERAS, "environment", "front"), "back");
  assert.equal(pickFallbackCamera(CAMERAS, "user", "back"), "front");
  assert.equal(pickFallbackCamera([CAMERAS[0]], "environment", "front"), null);
});

test("switch stops the old track first and replaces the sender track", async () => {
  const current = new FakeTrack("front");
  current.enabled = false;
  const sender = fakeSender();
  let stoppedBeforeOpen = null;
  const { deps: d, calls } = deps({
    senders: [sender],
    open: async () => {
      stoppedBeforeOpen = current.stopped;
      return streamOf(new FakeTrack("back"));
    },
  });
  const result = await switchCameraTrack(current, "user", d);
  assert.equal(stoppedBeforeOpen, true, "mobile WebViews need the camera released");
  assert.equal(result.ok, true);
  assert.equal(result.facing, "environment");
  assert.equal(sender.track, result.track);
  assert.equal(result.track.enabled, false, "muted video stays muted");
  assert.deepEqual(calls[0].facingMode, { exact: "environment" });
  assert.equal(calls[0].width.ideal, 640);
});

test("switch falls back to a deviceId when facingMode is refused", async () => {
  const current = new FakeTrack("front");
  const { deps: d, calls } = deps({
    open: async (video) => {
      if (video.facingMode) throw Object.assign(new Error("over"), { name: "OverconstrainedError" });
      return streamOf(new FakeTrack(video.deviceId.exact));
    },
  });
  const result = await switchCameraTrack(current, "user", d);
  assert.equal(result.ok, true);
  assert.equal(result.track.deviceId, "back");
  assert.deepEqual(calls[1].deviceId, { exact: "back" });
});

test("switch rejects the same camera returned for facingMode", async () => {
  const current = new FakeTrack("front");
  const { deps: d } = deps({
    open: async (video) => streamOf(new FakeTrack(video.deviceId?.exact ?? "front")),
  });
  const result = await switchCameraTrack(current, "user", d);
  assert.equal(result.ok, true);
  assert.equal(result.track.deviceId, "back");
});

test("switch rolls back to the previous camera with a clear message", async () => {
  const current = new FakeTrack("front");
  const sender = fakeSender();
  const { deps: d } = deps({
    senders: [sender],
    open: async (video) => {
      if (video.deviceId?.exact === "front") return streamOf(new FakeTrack("front"));
      throw Object.assign(new Error("busy"), { name: "NotReadableError" });
    },
  });
  const result = await switchCameraTrack(current, "user", d);
  assert.equal(result.ok, false);
  assert.equal(result.facing, "user");
  assert.equal(result.track.deviceId, "front");
  assert.equal(sender.track, result.track);
  assert.match(result.error, /прежняя/);
});

test("switch reports stopped video when nothing can be reopened", async () => {
  const current = new FakeTrack("front");
  const { deps: d } = deps({
    open: async () => {
      throw new Error("no camera");
    },
  });
  const result = await switchCameraTrack(current, "user", d);
  assert.equal(result.ok, false);
  assert.equal(result.track, null);
  assert.match(result.error, /видео остановлено/);
});
