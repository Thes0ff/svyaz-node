import { t as tr } from "./i18n.ts";
// Human-readable reasons for a failed `getUserMedia` call.
//
// Shared by the voice recorder in the composer and the full-screen video-note
// studio so both explain the same failure the same way. Safari only exposes the
// camera and the microphone in a secure context, so a page opened over plain
// HTTP fails before the permission prompt ever appears — saying that is far
// more useful than the raw “getUserMedia is not a function”. The browser build
// must never mention a WebView.

export interface MediaErrorInfo {
  title: string;
  hint: string;
}

export function mediaErrorInfo(error: unknown): MediaErrorInfo {
  const name = (error as { name?: string } | null)?.name ?? "";
  if (typeof window !== "undefined" && window.isSecureContext === false) {
    return {
      title: tr("mediaErrors1640"),
      hint: tr("mediaErrors1641"),
    };
  }
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.getUserMedia) {
    return {
      title: tr("mediaErrors1642"),
      hint: tr("mediaErrors1643"),
    };
  }
  if (name === "NotAllowedError" || name === "SecurityError") {
    return {
      title: tr("mediaErrors1644"),
      hint: tr("mediaErrors1645"),
    };
  }
  if (name === "NotFoundError" || name === "OverconstrainedError") {
    return {
      title: tr("mediaErrors1646"),
      hint: tr("mediaErrors1647"),
    };
  }
  if (name === "NotReadableError") {
    return {
      title: tr("mediaErrors1648"),
      hint: tr("mediaErrors1649"),
    };
  }
  return {
    title: tr("GuestCall555"),
    hint: error instanceof Error ? error.message : String(error),
  };
}

export function mediaErrorMessage(error: unknown): string {
  const { title, hint } = mediaErrorInfo(error);
  return hint ? `${title}. ${hint}` : title;
}
