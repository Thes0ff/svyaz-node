export interface UnifiedPushStatus {
  state: "disabled" | "missing" | "connected" | "pending" | "error";
  distributor: string;
  distributors: { id: string; name: string }[];
}

export function unifiedPushLabel(status: UnifiedPushStatus | null): string {
  if (!status) return "Проверка…";
  switch (status.state) {
    case "disabled": return "Выключено";
    case "missing": return "Не найден дистрибьютор";
    case "connected": return `Подключено (${status.distributor || "дистрибьютор"})`;
    case "pending": return "Подключение…";
    case "error": return "Ошибка регистрации";
  }
}
