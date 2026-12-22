import { useCallback, useEffect, useState } from "react";
import { invoke } from "../bridge";
import { errorMessage } from "../errorText";
import { requestAccess, reportPermissionError } from "../permissions.ts";

type State = "disabled" | "missing" | "connected" | "pending" | "error";
type Distributor = { id: string; name: string };
type Status = { state: State; distributor: string; distributors: Distributor[] };
type Action = "getStatus" | "enable" | "disable" | "sendTestPush" | "listDistributors";

const labels: Record<State, string> = {
  disabled: "Выключено",
  missing: "Не найден дистрибьютор",
  connected: "Подключено",
  pending: "Подключение…",
  error: "Ошибка регистрации",
};

export default function UnifiedPushSettings() {
  const [status, setStatus] = useState<Status | null>(null);
  const [distributors, setDistributors] = useState<Distributor[]>([]);
  const [selected, setSelected] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  const run = useCallback((action: Action, distributor?: string) =>
    invoke<Status>("unified_push", { action, ...(distributor ? { distributor } : {}) }), []);

  const refresh = useCallback(async () => {
    try {
      const current = await run("getStatus");
      setStatus(current);
      setDistributors(current.state === "missing" ? [] : current.distributors);
    } catch (error) {
      setStatus((previous) => ({ state: "error", distributor: previous?.distributor ?? "", distributors: [] }));
      setMessage(errorMessage(error));
    }
  }, [run]);

  useEffect(() => {
    void refresh();
    const onFocus = () => { void refresh(); };
    window.addEventListener("focus", onFocus);
    window.addEventListener("pageshow", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("pageshow", onFocus);
    };
  }, [refresh]);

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
      setDistributors(next.state === "missing" ? [] : next.distributors);
      if (action === "sendTestPush") setMessage("Проверка доставки отправлена.");
    } catch (error) {
      setStatus((previous) => ({ state: "error", distributor: previous?.distributor ?? "", distributors: [] }));
      setMessage(errorMessage(error));
    } finally { setBusy(false); }
  }

  async function loadDistributors() {
    setBusy(true);
    setMessage("");
    try {
      const next = await run("listDistributors");
      setStatus(next);
      const available = next.state === "missing" ? [] : next.distributors;
      setDistributors(available);
      setSelected(available.length === 1 ? available[0].id : "");
    } catch (error) {
      setMessage(errorMessage(error));
    } finally { setBusy(false); }
  }

  const state = status?.state ?? "pending";
  const stateText = state === "connected"
    ? `Подключено (${status?.distributor || "дистрибьютор"})`
    : state === "pending" ? "Подключение…" : labels[state];

  return <section className="unified-push-compact" aria-label="Фоновые уведомления (UnifiedPush)">
    <div className="unified-push-head">
      <div className="setting-title">Фоновые уведомления (UnifiedPush)</div>
      <span className={`unified-push-status state-${state}`} role="status">{stateText}</span>
    </div>
    {state === "missing" && <p className="muted small unified-push-hint">
      Для фоновой доставки установите дистрибьютор, например ntfy или NextPush.
    </p>}
    {distributors.length > 1 && <label className="unified-push-select">
      <span className="muted small">Дистрибьютор</span>
      <select aria-label="Дистрибьютор" value={selected} onChange={(event) => setSelected(event.target.value)}>
        <option value="">Выберите дистрибьютор</option>
        {distributors.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select>
    </label>}
    <div className="unified-push-actions">
      {state === "missing" ? <button className="ghost small-btn" disabled={busy}
        onClick={() => void loadDistributors()}>Выбрать дистрибьютор</button> : null}
      {state === "connected" || state === "pending" || state === "error" ?
        <button className="ghost small-btn" disabled={busy} onClick={() => void act("disable")}>Отключить</button> : null}
      {(state === "disabled" || (state !== "missing" && distributors.length > 0)) &&
        <button className="primary small-btn" disabled={busy || (distributors.length > 1 && !selected)}
          onClick={() => void act("enable", selected || undefined)}>
          {distributors.length > 1 ? "Выбрать дистрибьютор" : "Включить"}
        </button>}
      {state === "connected" && <button className="ghost small-btn" disabled={busy}
        onClick={() => void act("sendTestPush")}>Проверить доставку</button>}
    </div>
    {message && <div className="muted small" role="status">{message}</div>}
  </section>;
}
