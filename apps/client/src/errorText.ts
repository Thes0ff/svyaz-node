// Single user-facing error formatter: never show the raw `Error: ` prefix.
export function errorMessage(error: unknown): string {
  const text =
    error instanceof Error
      ? error.message
      : String(error ?? "неизвестная ошибка");
  return text.replace(/^Error:\s*/, "") || "неизвестная ошибка";
}
