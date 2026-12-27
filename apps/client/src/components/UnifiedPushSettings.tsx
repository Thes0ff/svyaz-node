import { t as tr } from "../i18n.ts";
import { useCallback, useEffect, useState } from "react";
import { invoke } from "../bridge";
import { errorMessage } from "../errorText";
import { requestAccess, reportPermissionError } from "../permissions.ts";

import { unifiedPushLabel, type UnifiedPushStatus as Status } from "../unifiedPush";

type Action = "getStatus" | "enable" | "disable" | "sendTestPush" | "listDistributors";

export default function UnifiedPushSettings() {
  const [status, setStatus] = useState<Status | null>(null);
  const [selected, setSelected] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");

  const run = useCallback((action: Action, distributor?: string) =>
    invoke<Status>("unified_push", { action, ...(distributor ? { distributor } : {}) }), []);

  const refresh = useCallback(async () => {
    try {
      const current = await run("getStatus");
      setStatus(current);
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
        setMessage(tr("UnifiedPushSettings1468"));
        return;
      }
      const next = await run(action, distributor);
      setStatus(next);
      setSelected("");
      if (action === "sendTestPush") setMessage(tr("UnifiedPushSettings1469"));
    } catch (error) {
      if (action === "enable") setStatus((previous) => previous && { ...previous, state: "error" });
      if (action === "disable") await refresh();
      setMessage(errorMessage(error));
    } finally { setBusy(false); }
  }

  const state = status?.state ?? "pending";
  const distributors = status?.distributors ?? [];
  const choice = distributors.find((item) => item.id === selected)?.id;

  return <section className="unified-push-compact" aria-label={tr("UnifiedPushSettings1470")}>
    <div className="unified-push-head">
      <div className="setting-title">{tr("UnifiedPushSettings1470")}</div>
      <span className={`unified-push-status state-${state}`} role="status">{unifiedPushLabel(status)}</span>
    </div>
    {state === "missing" && <p className="muted small unified-push-hint">
      {tr("UnifiedPushSettings1471")}
    </p>}
    {distributors.length > 1 && state !== "pending" && <label className="unified-push-select">
      <select aria-label={tr("UnifiedPushSettings1472")} disabled={busy} value={choice ?? ""} onChange={(event) => setSelected(event.target.value)}>
        <option value="">{tr("UnifiedPushSettings1473")}</option>
        {distributors.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select>
    </label>}
    <div className="unified-push-actions">
      {state === "missing" ? <button className="ghost small-btn" disabled={busy}
        onClick={() => void act("listDistributors")}>{tr("MessageBubble794")}</button> : null}
      {status && (state === "connected" || state === "pending" || state === "error") ?
        <button className="ghost small-btn" disabled={busy} onClick={() => void act("disable")}>{tr("BridgeSettings152")}</button> : null}
      {(state === "disabled" || state === "error" || (state === "connected" && choice)) &&
        <button className="primary small-btn" disabled={busy || !distributors.length}
          onClick={() => void act("enable", choice)}>
          {state === "connected" ? tr("UnifiedPushSettings1474") : tr("SecuritySettings1031")}
        </button>}
      {state === "connected" && <button className="ghost small-btn" disabled={busy}
        onClick={() => void act("sendTestPush")}>{tr("UnifiedPushSettings1475")}</button>}
    </div>
    {message && <div className="muted small" role="status">{message}</div>}
  </section>;
}
