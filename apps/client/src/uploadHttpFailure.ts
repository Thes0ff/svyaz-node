import { t as tr } from "./i18n.ts";
/** User-facing explanations for proxy/server errors returned during uploads. */
export function uploadHttpFailure(status: number): { code: string; message: string } | null {
  if (status === 413) {
    return {
      code: "payload_too_large",
      message:
        tr("uploadHttpFailure1865"),
    };
  }
  const messages: Record<number, string> = {
    502: tr("uploadHttpFailure1866"),
    503: tr("uploadHttpFailure1867"),
    504: tr("uploadHttpFailure1868"),
  };
  const message = messages[status];
  return message ? { code: `http_${status}`, message } : null;
}
