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
      title: "Камера и микрофон работают только по HTTPS",
      hint: "Откройте «Связь» по HTTPS-адресу вашего сервера.",
    };
  }
  if (typeof navigator === "undefined" || !navigator.mediaDevices?.getUserMedia) {
    return {
      title: "Камера недоступна в этом браузере",
      hint: "Обновите браузер или откройте «Связь» в приложении.",
    };
  }
  if (name === "NotAllowedError" || name === "SecurityError") {
    return {
      title: "Нет доступа к камере и микрофону",
      hint: "Разрешите камеру и микрофон в настройках браузера.",
    };
  }
  if (name === "NotFoundError" || name === "OverconstrainedError") {
    return {
      title: "Камера или микрофон не найдены",
      hint: "Проверьте, что устройство подключено, и повторите.",
    };
  }
  if (name === "NotReadableError") {
    return {
      title: "Камера занята другим приложением",
      hint: "Закройте другое приложение с камерой и повторите.",
    };
  }
  return {
    title: "Не удалось включить камеру",
    hint: error instanceof Error ? error.message : String(error),
  };
}

export function mediaErrorMessage(error: unknown): string {
  const { title, hint } = mediaErrorInfo(error);
  return hint ? `${title}. ${hint}` : title;
}
