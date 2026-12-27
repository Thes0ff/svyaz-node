import { t as tr } from "../i18n.ts";
import { useEffect } from "react";
import type { ReactNode } from "react";
import { BOOSTY_URL } from "../projectLinks";
import {
  BOOSTY_PERKS,
  SUPPORT_CTA,
  SUPPORT_TEXT,
  SUPPORT_TITLE,
  openSupportProject,
} from "../support";
import BrandLogo from "./BrandLogo";
import Icon from "./Icon";
import { HeartIcon } from "./icons";

/**
 * The shared opener creates a new tab in PWA and uses the system browser
 * in Tauri. Keep the safe anchor for copying and context-menu actions.
 */
export function SupportProjectLink({
  className = "support-cta",
  children = SUPPORT_CTA,
}: {
  className?: string;
  children?: ReactNode;
}) {
  return (
    <a
      className={className}
      href={BOOSTY_URL}
      target="_blank"
      rel="noopener noreferrer"
      onClick={(event) => {
        event.preventDefault();
        openSupportProject();
      }}
    >
      {children}
    </a>
  );
}

/** Compact modal opened from the sidebar button. */
export default function SupportProjectModal({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  if (!open) return null;

  return (
    <div
      className="modal-backdrop support-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={SUPPORT_TITLE}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div className="modal support-modal">
        <div className="modal-head">
          <BrandLogo size={36} />
          <h3>{SUPPORT_TITLE}</h3>
          <button type="button" className="icon" onClick={onClose} aria-label={tr("CallStartModal216")}>
            <Icon name="x" size={18} />
          </button>
        </div>
        <p className="support-text">{SUPPORT_TEXT}</p>
        <div className="support-actions">
          <SupportProjectLink />
          <button type="button" className="ghost" onClick={onClose}>
            {tr("CallStartModal216")}
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * «Связь на Boosty»: what the project page is for. The same `BOOSTY_URL` powers
 * every entry point — there is no second donation link anywhere in the client.
 */
export function BoostyPerksCard() {
  return (
    <div className="card settings-row">
      <HeartIcon size={20} />
      <span className="muted small">{BOOSTY_PERKS.join(" · ")}</span>
      <button className="primary" onClick={openSupportProject}>{SUPPORT_TITLE}</button>
    </div>
  );
}
