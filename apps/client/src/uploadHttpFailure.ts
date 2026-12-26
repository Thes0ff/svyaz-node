/** User-facing explanations for proxy/server errors returned during uploads. */
export function uploadHttpFailure(status: number): { code: string; message: string } | null {
  if (status === 413) {
    return {
      code: "payload_too_large",
      message:
        "Файл слишком большой: сервер или прокси (Nginx) отклонил запрос (HTTP 413). Проверьте лимит размера файлов и client_max_body_size.",
    };
  }
  const messages: Record<number, string> = {
    502: "Шлюз не получил ответ от сервера (HTTP 502). Попробуйте позже.",
    503: "Сервер временно недоступен (HTTP 503). Попробуйте позже.",
    504: "Истекло время ожидания ответа сервера (HTTP 504). Проверьте соединение и повторите.",
  };
  const message = messages[status];
  return message ? { code: `http_${status}`, message } : null;
}
