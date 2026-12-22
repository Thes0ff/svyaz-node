import { useCallback, useEffect, useState } from "react";
import { invoke } from "../bridge";
import { errorMessage } from "../errorText";
import { requestAccess, reportPermissionError } from "../permissions.ts";

type State = "disabled" | "missing" | "connected" | "pending" | "error";
type Distributor = { id: string; name: string };
type Status = { state: State; distributor: string; distributors: Distributor[] };
type Action = "getStatus" | "enable" | "disable" | "sendTestPush" | "listDistributors";

const labels: Record<State, string> = {
  disabled: "Отключены",
  missing: "Нет доступного сервиса",
  connected: "Подключены",
  pending: "Подключение…",
  error: "Ошибка подключения",
};

export default function UnifiedPushSettings() {
  const [status, setStatus] = useState<Status | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  const run = useCallback(async (action: Action, distributor?: string) => {
    return invoke<Status>("unified_push", { action, ...(distributor ? { distributor } : {}) });
  }, []);

  const refresh = useCallback(async () => {
    try { setStatus(await run("getStatus")); } catch (error) { setMessage(errorMessage(error)); }
  }, [run]);

  useEffect(() => { void refresh(); }, [refresh]);
  useEffect(() => {
    if (status?.state !== "pending") return;
    const timer = window.setInterval(() => { void refresh(); }, 1500);
    return () => window.clearInterval(timer);
  }, [refresh, status?.state]);

  async function act(action: Exclude<Action, "getStatus">, distributor?: string) {
    setBusy(true);
    setMessage("");
    try {
      if (action === "enable" && (await requestAccess("notifications")) !== "granted") {
        reportPermissionError("notifications", "denied");
        setMessage("Разрешите уведомления в настройках устройства.");
        return;
      }
      const next = await run(action, distributor);
      setStatus(next);
      if (action === "sendTestPush") setMessage("Тестовое push-уведомление отправлено.");
    } catch (error) { setMessage(errorMessage(error)); }
    finally { setBusy(false); }
  }

  async function chooseDistributor(id: string) {
    await act("enable", id);
  }

  return <section className="unified-push-compact" aria-label="Единые push-уведомления">
    <div className="unified-push-head">
      <div><div className="setting-title">Единые push-уведомления</div>
        <div className="muted small">Доставка уведомлений через доступный сервис.</div></div>
      <span className={`unified-push-status state-${status?.state ?? "pending"}`} role="status">
        {status ? labels[status.state] : "Проверка…"}
      </span>
    </div>
    {status?.distributor && <div className="muted small">Сервис: {status.distributor}</div>}
    {status?.state === "missing" && status.distributors.length > 0 && <div className="unified-push-distributors">
      {status.distributors.map((item) => <button key={item.id} className="ghost small-btn" disabled={busy}
        onClick={() => void chooseDistributor(item.id)}>{item.name}</button>)}
    </div>}
    <div className="unified-push-actions">
      <button className={status?.state === "connected" ? "ghost small-btn" : "primary small-btn"}
        disabled={busy || status?.state === "pending" || status?.state === "missing"}
        onClick={() => void act(status?.state === "connected" ? "disable" : "enable")}>
        {busy ? "…" : status?.state === "connected" ? "Отключить" : "Включить"}
      </button>
      <button className="ghost small-btn" disabled={busy || status?.state !== "connected"}
        onClick={() => void act("sendTestPush")}>Тест</button>
      <button className="ghost small-btn" disabled={busy} onClick={() => void act("listDistributors")}>Обновить</button>
    </div>
    {message && <div className="muted small" role="status">{message}</div>}
  </section>;
}
