// CDP driver for the desktop feed benchmark.
//
// Usage (Vite dev server must be running):
//   pnpm --dir apps/client exec vite --port 5199 --strictPort
//   node scripts/bench-desktop-frames.mjs http://127.0.0.1:5199/bench-feed.html [rounds]
//
// Launches headless Edge (1280x720, CPU throttled by BENCH_CPU, default x4),
// opens apps/client/bench-feed.html (332-row feed built from the real CSS
// classes), and measures:
//   * main-thread frame intervals while the feed scrolls and while its viewport
//     height is animated - with the desktop performance layer on and with the
//     old blur surfaces re-enabled (`data-bench-mode=off`);
//   * full-viewport raster cost per painted frame (CDP screenshot), the same
//     DOM with and without `backdrop-filter`;
//   * layout invariants (scrollWidth == innerWidth) and the computed
//     `backdrop-filter` of the chrome.
// Prints one JSON document on stdout.

import { spawn } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const EDGE = "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe";
const url = process.argv[2];
const rounds = Number(process.argv[3] ?? 2);
const port = 9333 + Math.floor(Math.random() * 200);
const profile = mkdtempSync(join(tmpdir(), "svyaz-bench-"));

const edge = spawn(
  EDGE,
  [
    "--headless=new",
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${profile}`,
    "--window-size=1280,720",
    "--force-device-scale-factor=1",
    "--hide-scrollbars",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
    "--disable-frame-rate-limit",
    "--disable-gpu-vsync",
    "about:blank",
  ],
  { stdio: "ignore" },
);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function waitForDevtools() {
  for (let i = 0; i < 60; i += 1) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (res.ok) return (await res.json()).webSocketDebuggerUrl;
    } catch {
      /* not up yet */
    }
    await sleep(250);
  }
  throw new Error("devtools endpoint never appeared");
}

class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.next = 1;
    this.pending = new Map();
    ws.addEventListener("message", (event) => {
      const msg = JSON.parse(event.data);
      if (!msg.id) return;
      const entry = this.pending.get(msg.id);
      if (!entry) return;
      this.pending.delete(msg.id);
      if (msg.error) entry.reject(new Error(`${msg.error.message} (${msg.error.code})`));
      else entry.resolve(msg.result);
    });
  }

  static async connect(wsUrl) {
    const ws = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener("open", resolve, { once: true });
      ws.addEventListener("error", reject, { once: true });
    });
    return new Cdp(ws);
  }

  send(method, params = {}, sessionId) {
    const id = this.next++;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    this.ws.send(JSON.stringify(payload));
    return new Promise((resolve, reject) => this.pending.set(id, { resolve, reject }));
  }
}

const BROWSER_CSS = `
  [data-bench-mode="off"] .chat-head,
  [data-bench-mode="off"] .composer {
    background: var(--bg-glass);
    -webkit-backdrop-filter: blur(16px) saturate(140%);
    backdrop-filter: blur(16px) saturate(140%);
  }
  [data-bench-mode="off"] .day-divider span {
    background: rgba(21, 26, 37, 0.72);
    -webkit-backdrop-filter: blur(8px);
    backdrop-filter: blur(8px);
  }
  [data-bench-mode="off"] .bubble.bubble-visual .bubble-foot,
  [data-bench-mode="off"] .bubble.bubble-note .bubble-foot {
    background: rgba(11, 14, 20, 0.58);
    -webkit-backdrop-filter: blur(8px);
    backdrop-filter: blur(8px);
  }
  [data-bench-mode="off"] .photo-zoom,
  [data-bench-mode="off"] .video-note-duration {
    background: rgba(11, 14, 20, 0.58);
    -webkit-backdrop-filter: blur(8px);
    backdrop-filter: blur(8px);
  }
  [data-bench-mode="off"] .video-note-play svg {
    background: rgba(11, 14, 20, 0.55);
    -webkit-backdrop-filter: blur(6px);
    backdrop-filter: blur(6px);
    filter: drop-shadow(0 2px 6px rgba(0, 0, 0, 0.5));
  }
`;

async function main() {
  const wsUrl = await waitForDevtools();
  const cdp = await Cdp.connect(wsUrl);
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  await cdp.send("Runtime.enable", {}, sessionId);
  await cdp.send("Page.enable", {}, sessionId);
  await cdp.send("Emulation.setCPUThrottlingRate", { rate: Number(process.env.BENCH_CPU ?? 4) }, sessionId);
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 720,
    deviceScaleFactor: 1,
    mobile: false,
  }, sessionId);
  await cdp.send("Page.navigate", { url }, sessionId);

  const evaluate = async (expression, awaitPromise = false) => {
    const result = await cdp.send(
      "Runtime.evaluate",
      { expression, awaitPromise, returnByValue: true, timeout: 120000 },
      sessionId,
    );
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description ?? "evaluate failed");
    }
    return result.result.value;
  };

  for (let i = 0; i < 80; i += 1) {
    const ready = await evaluate("Boolean(window.__bench && window.__bench.ready)").catch(() => false);
    if (ready) break;
    await sleep(250);
  }

  await evaluate(`(() => {
    const style = document.createElement("style");
    style.textContent = ${JSON.stringify(BROWSER_CSS)};
    document.head.appendChild(style);
    return true;
  })()`);

  const info = await evaluate("window.__bench.info()");
  const result = { info, rounds: [] };

  // Raster cost of one painted frame: a screenshot forces full paint of the
  // visible viewport, so the same DOM/CSS differs only by backdrop-filter.
  const shot = async (mode) => {
    const samples = [];
    const base = await evaluate("document.getElementById('messages').scrollTop");
    for (let i = 0; i < 24; i += 1) {
      await evaluate(`document.documentElement.dataset.benchMode = '${mode}'`);
      await evaluate(`document.getElementById('messages').scrollTop = ${base} + ${i * 37}`);
      const started = performance.now();
      await cdp.send("Page.captureScreenshot", { format: "jpeg", quality: 70 }, sessionId);
      samples.push(performance.now() - started);
    }
    // Drop the first four (font/image decode + first paint after scroll reset).
    const warm = samples.slice(4).sort((a, b) => a - b);
    return {
      mode,
      samples: warm.map((value) => Number(value.toFixed(1))),
      median: Number(warm[Math.floor(warm.length / 2)].toFixed(1)),
      mean: Number((warm.reduce((sum, value) => sum + value, 0) / warm.length).toFixed(1)),
      p95: Number(warm[Math.floor(warm.length * 0.95)].toFixed(1)),
    };
  };
  result.rasterOff = await shot("off");
  result.rasterOn = await shot("on");
  result.rasterOn2 = await shot("on");
  result.rasterOff2 = await shot("off");

  for (let round = 0; round < rounds; round += 1) {
    const entry = { round: round + 1 };
    entry.scrollOn = await evaluate("window.__bench.scroll('on', 3000)", true);
    entry.scrollOff = await evaluate("window.__bench.scroll('off', 3000)", true);
    entry.resizeOn = await evaluate("window.__bench.resize('on', 3000)", true);
    entry.resizeOff = await evaluate("window.__bench.resize('off', 3000)", true);
    result.rounds.push(entry);
  }

  result.after = await evaluate("window.__bench.info()");
  console.log(JSON.stringify(result, null, 2));
  edge.kill();
}

main().catch((error) => {
  console.error(error);
  edge.kill();
  process.exit(1);
});
