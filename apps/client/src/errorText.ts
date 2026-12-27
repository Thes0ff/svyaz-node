import { t as tr, serverMessage } from "./i18n.ts";
import { uploadHttpFailure } from "./uploadHttpFailure.ts";

// Single user-facing error formatter: never show the raw `Error: ` prefix.
export function errorMessage(error: unknown): string {
  const text =
    error instanceof Error
      ? error.message
      : String(error ?? tr("NodeConnectScreen814"));
  // Also cover older native engines that pass through proxy pages verbatim.
  const html = /<\s*(?:!doctype|\/?[a-z][\w:-]*\b)[^>]*>/i.test(text);
  const code = html ? text.match(/\b[45]\d{2}\b/)?.[0] : text.match(/^HTTP (\d{3})$/)?.[1];
  if (code) return uploadHttpFailure(Number(code))?.message ?? tr("errorText1514", { v0: code });
  if (html) return tr("errorText1515");
  if (text.includes("invalid_bridge_settings")) {
    return tr("errorText1516");
  }
  const key = error && typeof error === 'object' && 'code' in error ? String(error.code) : '';
  return serverMessage(key, text.replace(/^Error:\s*/, "")) || tr("NodeConnectScreen814");
}
