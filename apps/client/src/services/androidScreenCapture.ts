// Android screen sharing bridge.
//
// The Android WebView has no `getDisplayMedia`, so the native side captures the
// screen through `MediaProjection`, encodes JPEG frames (max 720px short side)
// and streams them over a loopback WebSocket. Here we decode those frames onto a
// hidden canvas and expose the result as a regular `MediaStream` via
// `canvas.captureStream`, which the existing WebRTC mesh sends P2P.

export interface AndroidScreenSource {
  stream: MediaStream;
  stop: () => void;
}

interface AndroidScreenBridge {
  start: () => void;
  stop: () => void;
}

interface ScreenBridgeWindow extends Window {
  MessegerScreen?: AndroidScreenBridge;
  __messegerScreenReady?: (port: number) => void;
  __messegerScreenError?: (message: string) => void;
  __messegerScreenStopped?: () => void;
}

const READY_TIMEOUT_MS = 15_000;

export function androidScreenCaptureSupported(): boolean {
  const bridge = (window as ScreenBridgeWindow).MessegerScreen;
  return Boolean(bridge && typeof bridge.start === "function");
}

function waitForPort(): Promise<number> {
  return new Promise<number>((resolve, reject) => {
    const w = window as ScreenBridgeWindow;
    let settled = false;
    const cleanup = () => {
      delete w.__messegerScreenReady;
      delete w.__messegerScreenError;
      window.clearTimeout(timer);
    };
    const timer = window.setTimeout(() => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error("Android не открыл трансляцию экрана"));
    }, READY_TIMEOUT_MS);
    w.__messegerScreenReady = (port) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(port);
    };
    w.__messegerScreenError = (message) => {
      if (settled) return;
      settled = true;
      cleanup();
      reject(new Error(message || "не удалось начать трансляцию экрана"));
    };
    w.MessegerScreen?.start();
  });
}

export async function startAndroidScreenCapture(
  onStopped?: () => void,
): Promise<AndroidScreenSource> {
  const bridge = (window as ScreenBridgeWindow).MessegerScreen;
  if (!bridge) throw new Error("трансляция экрана недоступна на этом устройстве");

  const port = await waitForPort();
  const canvas = document.createElement("canvas");
  canvas.width = 1280;
  canvas.height = 720;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("canvas 2d недоступен");

  const ws = new WebSocket(`ws://127.0.0.1:${port}`);
  ws.binaryType = "arraybuffer";

  let closed = false;
  const stream = canvas.captureStream(15);
  const track = stream.getVideoTracks()[0] ?? null;

  const cleanup = () => {
    if (closed) return;
    closed = true;
    try {
      ws.close();
    } catch {
      /* already closed */
    }
    for (const t of stream.getTracks()) {
      try {
        t.stop();
      } catch {
        /* already stopped */
      }
    }
  };

  await new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error("нет соединения с трансляцией экрана")), 8_000);
    ws.onopen = () => {
      window.clearTimeout(timer);
      resolve();
    };
    ws.onerror = () => {
      window.clearTimeout(timer);
      reject(new Error("ошибка соединения с трансляцией экрана"));
    };
  }).catch((err) => {
    cleanup();
    throw err;
  });

  ws.onmessage = (event) => {
    if (closed || !(event.data instanceof ArrayBuffer)) return;
    void (async () => {
      try {
        const bitmap = await createImageBitmap(new Blob([event.data], { type: "image/jpeg" }));
        if (closed) {
          bitmap.close();
          return;
        }
        if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
          canvas.width = bitmap.width;
          canvas.height = bitmap.height;
        }
        ctx.drawImage(bitmap, 0, 0);
        bitmap.close();
      } catch {
        /* a torn/skipped frame is harmless */
      }
    })();
  };
  ws.onclose = () => {
    cleanup();
    if (track && track.readyState !== "ended") track.stop();
    onStopped?.();
  };

  (window as ScreenBridgeWindow).__messegerScreenStopped = () => {
    cleanup();
    if (track && track.readyState !== "ended") track.stop();
    onStopped?.();
  };

  const stop = () => {
    cleanup();
    try {
      bridge.stop();
    } catch {
      /* native already stopped */
    }
  };

  return { stream, stop };
}
