import { uploadHttpFailure } from "./uploadHttpFailure.ts";

// Single user-facing error formatter: never show the raw `Error: ` prefix.
export function errorMessage(error: unknown): string {
  const text =
    error instanceof Error
      ? error.message
      : String(error ?? "неизвестная ошибка");
  // Also cover older native engines that pass through proxy pages verbatim.
  const html = /<\s*(?:!doctype|\/?[a-z][\w:-]*\b)[^>]*>/i.test(text);
  const code = html ? text.match(/\b[45]\d{2}\b/)?.[0] : text.match(/^HTTP (\d{3})$/)?.[1];
  if (code) return uploadHttpFailure(Number(code))?.message ?? `Ошибка запроса (HTTP ${code}).`;
  if (html) return "Сервер или прокси вернул страницу ошибки.";
  if (text.includes("invalid_bridge_settings")) {
    return "Проверьте настройки моста. Укажите внешний HTTPS-адрес VPS без пути.";
  }
  return text.replace(/^Error:\s*/, "") || "неизвестная ошибка";
}
