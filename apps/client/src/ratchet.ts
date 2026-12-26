export type RatchetStatus =
  | "legacy"
  | "available"
  | "pending"
  | "trust"
  | "active"
  | "waiting"
  | "locked"
  | "lost"
  | "unsupported";
export type SecureRow = { id: string; seq: number; body: string; mine: boolean; sender: string };
export type SecureView = { status: RatchetStatus; rows?: SecureRow[] };
export type Preview = { challenge: string; fingerprints: string[]; devices: number };
export const recoveryWarning =
  "Обычная серверная резервная копия X25519 не восстанавливает старые сессии E2EE v3. Сохраните доступ к исходному устройству.";
export const offlineWarning = "Офлайн-маршрут BLE/LAN недоступен для чатов с обновлённым шифрованием";
export const ratchetLabels: Record<RatchetStatus, string> = {
  legacy: "",
  available: "Настроить E2EE v3",
  pending: "Переход на v3 · ждём подтверждений",
  active: "E2EE v3 включено",
  waiting: "E2EE v3 · ожидание ключа",
  trust: "Проверьте доверие к устройствам и цепочку переходов",
  locked: "E2EE v3 · разблокируйте хранилище",
  lost: "Право записи перешло в другую вкладку. Разблокируйте хранилище заново.",
  unsupported: "Узел или устройство не подтверждает v3/fed3. Отправка приостановлена.",
};
