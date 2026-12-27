import { t as tr } from "../i18n.ts";
import { useEffect, useRef, useState } from "react";
import { AutoHideTimer, ERROR_AUTO_HIDE_MS, ERROR_FADE_MS, isStickyError } from "../autoHide";
import Icon from "./Icon";

interface Props {
  message: string | null;
  /** Bumped by the parent for every new error, even when the text repeats. */
  revision: number;
  onClose: () => void;
}

/** Chat error banner: fades out after 5 s, ✕ closes, hover pauses. */
export function ErrorBanner({ message, revision, onClose }: Props) {
  const [fading, setFading] = useState(false);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;
  const timerRef = useRef<AutoHideTimer | null>(null);

  useEffect(() => {
    let fadeTimer: number | null = null;
    const timer = new AutoHideTimer(() => {
      setFading(true);
      fadeTimer = window.setTimeout(() => closeRef.current(), ERROR_FADE_MS);
    }, ERROR_AUTO_HIDE_MS);
    timerRef.current = timer;
    return () => {
      timer.cancel();
      if (fadeTimer !== null) window.clearTimeout(fadeTimer);
    };
  }, []);

  useEffect(() => {
    if (!message) {
      timerRef.current?.cancel();
      return;
    }
    setFading(false);
    timerRef.current?.show(isStickyError(message));
  }, [message, revision]);

  if (!message) return null;
  return (
    <div
      className={`toast error-banner${fading ? " fading" : ""}`}
      role="alert"
      onMouseEnter={() => timerRef.current?.pause()}
      onMouseLeave={() => timerRef.current?.resume()}
    >
      <span className="error-banner-text">{message}</span>
      <button type="button" className="error-banner-close" aria-label={tr("CallStartModal216")} onClick={onClose}>
        <Icon name="x" size={16} />
      </button>
    </div>
  );
}
