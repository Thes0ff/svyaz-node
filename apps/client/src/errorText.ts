// Single user-facing error formatter: never show the raw `Error: ` prefix.
export function errorMessage(error: unknown): string {
  const text =
    error instanceof Error
      ? error.message
      : String(error ?? "неизвестная ошибка");
  if (text.includes("invalid_bridge_settings")) {
    return "Проверьте настройки моста. Укажите внешний HTTPS-адрес VPS без пути.";
  }
  return text.replace(/^Error:\s*/, "") || "неизвестная ошибка";
}
