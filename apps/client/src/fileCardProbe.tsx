// Dev-only harness for the attachment card: renders one bubble per transfer
// state with the real CSS and the real `FileCard`, so a headless browser can
// prove the four phases fit 1280×720 and 390×844 without clipping.
//
// Not part of the product build (excluded from tsconfig, only reachable through
// `file-card-probe.html` in the Vite dev server).

import { createRoot } from "react-dom/client";
import "./styles.css";
import { FileCard } from "./components/MessageBubble";
import { resolveFileTransfer, type PlatformHints } from "./fileTransferState";
import type { MessageView, UploadState } from "./types";

const base = {
  id: "m1",
  chat_id: "c1",
  sender_id: "u1",
  kind: "media",
  media_kind: "file",
  media_mime: "application/vnd.android.package-archive",
  media_size: 287_309_824,
  media_state: "relay",
  body: null,
  created_at: 1_700_000_000_000,
  seq: 1,
  is_mine: false,
  status: "sent",
  file_downloaded: false,
  file_saved_name: null,
  media_protected: false,
} as unknown as MessageView;

function card(
  view: ReturnType<typeof resolveFileTransfer>,
  patch: Partial<MessageView> = {},
  upload?: UploadState,
) {
  const message = { ...base, ...patch } as MessageView;
  return (
    <div className={`bubble-row ${message.is_mine ? "mine" : "theirs"}`}>
      <div className={`bubble ${message.is_mine ? "mine" : "theirs"}`}>
        <FileCard m={message} view={view} onAction={() => undefined} />
        {upload ? <div className="probe-upload">{upload.state}</div> : null}
      </div>
    </div>
  );
}

const platform: PlatformHints = { isTauri: true, os: "windows" };

const uploadFailed = resolveFileTransfer(
  {
    mediaState: "local",
    mediaSize: 287_309_824,
    upload: { stage: "uploading", state: "failed", sent: 120_000_000, total: 287_309_824 },
  },
  platform,
);

const remote = resolveFileTransfer(
  { mediaState: "relay", mediaSize: 287_309_824 },
  platform,
);

const downloading = resolveFileTransfer(
  {
    mediaState: "relay",
    mediaSize: 287_309_824,
    download: { stage: "downloading", received: 44_556_800, total: 287_309_824 },
  },
  platform,
);

const ready = resolveFileTransfer(
  {
    mediaState: "relay",
    mediaSize: 287_309_824,
    fileDownloaded: true,
    fileSavedName: "YouTube-Music-3.12.0.exe",
  },
  platform,
);

const expired = resolveFileTransfer({ mediaState: "expired", mediaSize: 287_309_824 }, platform);

declare global {
  interface Window {
    __fileProbe?: () => unknown;
    __probeErrors?: string[];
  }
}

window.__probeErrors = [];
window.addEventListener("error", (event) => {
  window.__probeErrors?.push(String(event.message));
});
window.addEventListener("unhandledrejection", (event) => {
  window.__probeErrors?.push(String(event.reason));
});

const root = createRoot(document.getElementById("root") as HTMLElement);
root.render(
  <div className="app show-main">
    <main className="main">
      <header className="chat-head">
        <div className="chat-title">
          <div className="chat-head-main">
            <div className="chat-name">Файлы</div>
            <div className="chat-sub">состояния вложения</div>
          </div>
        </div>
      </header>
      <div className="messages-wrap">
        <div className="messages" id="probe-feed">
          <div className="messages-content">
            {card(uploadFailed, {
              is_mine: true,
              media_name: "YouTube-Music-3.12.0.exe",
              media_state: "local",
            })}
            {card(remote, { media_name: "YouTube-Music-3.12.0.exe" })}
            {card(downloading, { media_name: "YouTube-Music-3.12.0.exe" })}
            {card(ready, {
              media_name: "YouTube-Music-3.12.0.exe",
              file_downloaded: true,
              file_saved_name: "YouTube-Music-3.12.0.exe",
            })}
            {card(expired, { media_name: "отчёт-за-квартал.pdf", media_state: "expired" })}
          </div>
        </div>
      </div>
    </main>
  </div>,
);

declare global {
  interface Window {
    __fileProbe?: () => unknown;
  }
}

// Measured facts for the CDP driver: the document must never scroll sideways
// and each card's buttons must stay inside the bubble.
window.__fileProbe = () => {
  const doc = document.documentElement;
  const cards = [...document.querySelectorAll<HTMLElement>(".file-card")].map((node) => {
    const box = node.getBoundingClientRect();
    const buttons = [...node.querySelectorAll<HTMLElement>(".file-btn")].map((button) => {
      const btn = button.getBoundingClientRect();
      return { label: button.textContent?.trim() ?? "", right: btn.right, bottom: btn.bottom };
    });
    return {
      phase: [...node.classList].find((name) => name.startsWith("phase-")) ?? "",
      left: box.left,
      right: box.right,
      width: box.width,
      overflowX: node.scrollWidth > node.clientWidth + 1,
      buttons,
    };
  });
  const bubbles = [...document.querySelectorAll<HTMLElement>(".bubble")].map((node) => {
    const box = node.getBoundingClientRect();
    return { left: box.left, right: box.right, width: box.width };
  });
  return {
    viewport: { width: window.innerWidth, height: window.innerHeight },
    scrollWidth: doc.scrollWidth,
    clientWidth: doc.clientWidth,
    cards,
    bubbles,
  };
};
