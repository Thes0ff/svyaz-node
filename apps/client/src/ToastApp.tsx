import { t as tr } from "./i18n.ts";
/**
 * Telegram-style desktop toast overlay.
 *
 * Rendered inside the dedicated, transparent, non-activating `toast` window on
 * Windows. Cards are driven by Rust: `desktop-toast` events carry new items and
 * the matching dismiss events remove them. The measured stack height is sent
 * back to Rust so the native window grows/shrinks with the queue and hides
 * completely at zero, never blocking clicks in the screen corner.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke, listen } from "./bridge";

export interface DesktopToast {
  id: string;
  chatId: string;
  title: string;
  body: string;
  avatarDataUrl?: string | null;
  kind: "message" | "invite" | "call";
  callId?: string | null;
  isVideo?: boolean | null;
}

const MAX_CARDS = 3;
const AUTO_DISMISS_MS = 6000;

function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return `${parts[0][0] ?? ""}${parts[1][0] ?? ""}`.toUpperCase();
}

function colorFor(seed: string): string {
  let hash = 0;
  for (let i = 0; i < seed.length; i += 1) hash = (hash * 31 + seed.charCodeAt(i)) | 0;
  const palette = ["#4f8cff", "#7c5cff", "#e056a0", "#e0803a", "#3aa9a0", "#8a9b3a"];
  return palette[Math.abs(hash) % palette.length];
}

function ToastCard({
  toast,
  onDismiss,
  onOpen,
  onCallAction,
}: {
  toast: DesktopToast;
  onDismiss: (id: string) => void;
  onOpen: (toast: DesktopToast) => void;
  onCallAction: (toast: DesktopToast, action: "accept" | "decline") => void;
}) {
  const timerRef = useRef<number | null>(null);

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const startTimer = useCallback(() => {
    clearTimer();
    if (toast.kind === "call") return;
    timerRef.current = window.setTimeout(() => onDismiss(toast.id), AUTO_DISMISS_MS);
  }, [clearTimer, onDismiss, toast.id, toast.kind]);

  useEffect(() => {
    startTimer();
    return clearTimer;
  }, [startTimer, clearTimer]);

  const call = toast.kind === "call";

  return (
    <div
      className={`toast-card ${call ? "call" : ""}`}
      role="button"
      tabIndex={0}
      onClick={() => onOpen(toast)}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") onOpen(toast);
      }}
      onMouseEnter={clearTimer}
      onMouseLeave={startTimer}
    >
      <div className="toast-avatar">
        {toast.avatarDataUrl ? (
          <img src={toast.avatarDataUrl} alt="" />
        ) : (
          <span style={{ background: colorFor(toast.title || "?") }}>
            {initialsOf(toast.title || "?")}
          </span>
        )}
      </div>
      <div className="toast-content">
        <div className="toast-title">{toast.title}</div>
        <div className="toast-text">{toast.body}</div>
        {call && (
          <div className="toast-call-actions" onClick={(event) => event.stopPropagation()}>
            <button
              type="button"
              className="toast-accept"
              onClick={() => onCallAction(toast, "accept")}
            >
              {tr("ToastApp50")}
            </button>
            <button
              type="button"
              className="toast-decline"
              onClick={() => onCallAction(toast, "decline")}
            >
              {tr("ToastApp51")}
            </button>
          </div>
        )}
      </div>
      <button
        type="button"
        className="toast-close"
        aria-label={tr("ToastApp52")}
        onClick={(event) => {
          event.stopPropagation();
          onDismiss(toast.id);
        }}
      >
        ×
      </button>
    </div>
  );
}

export default function ToastApp() {
  const [toasts, setToasts] = useState<DesktopToast[]>([]);
  const stackRef = useRef<HTMLDivElement | null>(null);

  const addToast = useCallback((toast: DesktopToast) => {
    setToasts((current) => {
      const without = current.filter((item) => item.id !== toast.id);
      return [...without, toast].slice(-MAX_CARDS);
    });
  }, []);

  const dismissLocal = useCallback((id: string) => {
    setToasts((current) => current.filter((item) => item.id !== id));
  }, []);

  const dismiss = useCallback(
    (id: string) => {
      dismissLocal(id);
      void invoke("dismiss_desktop_toast", { id }).catch(() => undefined);
    },
    [dismissLocal],
  );

  const open = useCallback((toast: DesktopToast) => {
    dismissLocal(toast.id);
    void invoke("toast_open_chat", { chatId: toast.chatId }).catch(() => undefined);
  }, [dismissLocal]);

  const callAction = useCallback((toast: DesktopToast, action: "accept" | "decline") => {
    if (!toast.callId) return;
    dismissLocal(toast.id);
    void invoke("toast_call_action", {
      callId: toast.callId,
      chatId: toast.chatId,
      action,
    }).catch(() => undefined);
  }, [dismissLocal]);

  // Catch items queued before this webview finished loading.
  useEffect(() => {
    void invoke<DesktopToast[]>("toast_sync_toasts")
      .then((list) => {
        if (Array.isArray(list) && list.length > 0) setToasts(list.slice(-MAX_CARDS));
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    const unlisten = Promise.all([
      listen<DesktopToast>("desktop-toast", (event) => addToast(event.payload)),
      listen<{ id: string }>("desktop-toast-dismiss", (event) =>
        dismissLocal(event.payload.id),
      ),
      listen<{ chatId: string }>("desktop-toast-dismiss-chat", (event) =>
        setToasts((current) => current.filter((item) => item.chatId !== event.payload.chatId)),
      ),
      listen<{ callId: string }>("desktop-toast-dismiss-call", (event) =>
        setToasts((current) => current.filter((item) => item.callId !== event.payload.callId)),
      ),
      // The shell clears the queue when the main window takes focus; without
      // this the stale cards would stay rendered (and briefly flash) the next
      // time the overlay is shown for a fresh message.
      listen("desktop-toast-clear", () => setToasts([])),
    ]);
    return () => {
      void unlisten.then((fns) => fns.forEach((fn) => fn()));
    };
  }, [addToast, dismissLocal]);

  // Report the real rendered height so the native window hugs the cards.
  useEffect(() => {
    const element = stackRef.current;
    const report = () => {
      // Read the live DOM instead of the captured `toasts.length`: a stale
      // ResizeObserver callback from the previous render must never re-show the
      // window after the last card has already disappeared.
      if (!element || !element.querySelector(".toast-card")) {
        void invoke("set_desktop_toast_height", { height: 0 }).catch(() => undefined);
        return;
      }
      const height = Math.ceil(element.getBoundingClientRect().height + 24);
      void invoke("set_desktop_toast_height", { height: Math.max(height, 1) }).catch(
        () => undefined,
      );
    };
    report();
    if (!element) return;
    const observer = new ResizeObserver(report);
    observer.observe(element);
    return () => observer.disconnect();
  }, [toasts.length]);

  return (
    <div className="toast-stack" ref={stackRef}>
      {toasts.map((toast) => (
        <ToastCard
          key={toast.id}
          toast={toast}
          onDismiss={dismiss}
          onOpen={open}
          onCallAction={callAction}
        />
      ))}
    </div>
  );
}
