import { locale } from "../i18n.ts";
import { t as tr } from "../i18n.ts";
import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { copyToClipboard } from "../logExport";
import { changePerk, levels, perkError, supporterNames } from "../perks";
import { stage5 } from "../stage5";
import type { UserDto } from "../types";
import PerkBadge, { usePerk } from "./PerkBadge";

function Thanks() {
  const [names, setNames] = useState<string[] | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let cancelled = false;
    void stage5<{ supporters?: string[] }>("GET", "/api/node/info")
      .then(info => { if (!cancelled) setNames(supporterNames(info.supporters)); })
      .catch(() => { if (!cancelled) setFailed(true); });
    return () => { cancelled = true; };
  }, []);

  return (
    <div className="support-card perk-thanks">
      <p className="small">{tr("PerkSettings856")}</p>
      <ul className="perk-levels small">
        {levels.map(level => <li key={level.tier}>
          <PerkBadge user={{ perk_tier: level.tier }} /> {level.label} — {level.description}
        </li>)}
      </ul>
      <strong>{tr("PerkSettings857")}</strong>
      {names?.length ? (
        <ul className="perk-names small">
          {names.map((name, i) => <li key={i}><bdi>{name}</bdi></li>)}
        </ul>
      ) : <p className="small muted" role="status">{failed ? tr("PerkSettings858") :
        names ? tr("PerkSettings859") : tr("PerkSettings860")}</p>}
    </div>
  );
}

export default function PerkSettings({ me, onUpdate }: { me: UserDto; onUpdate: (user: UserDto) => void }) {
  const level = usePerk(me);
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [copyStatus, setCopyStatus] = useState("");
  const [open, setOpen] = useState(false);

  async function submit(input: string | null) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const user = await changePerk(input, value => invoke<UserDto>("set_perk", { token: value }));
      onUpdate(user);
      setToken("");
    } catch (err) {
      setError(perkError(err, input ?? "", me.id));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="card support-card perk-settings">
      <div className="setting-title">{tr("PerkSettings861")}</div>
      <div role="status" className="small">
        {level ? <><PerkBadge user={me} /> {level.label} · {me.perk_expires_at == null ? tr("PerkSettings862") :
          tr("PerkSettings863", { v0: new Date(me.perk_expires_at).toLocaleString(locale()) })}</> : tr("PerkSettings864")}
      </div>
      <p className="small muted">{tr("PerkSettings865")}</p>
      <div className="perk-actions">
        <code>{me.id}</code>
        <button type="button" className="ghost small-btn" onClick={async () => {
          setCopyStatus(await copyToClipboard(me.id) ? tr("PerkSettings866") : tr("PerkSettings867"));
        }}>{tr("BridgeSettings149")}</button>
        {copyStatus && <span role="status" className="small muted">{copyStatus}</span>}
      </div>
      <form className="support-card" onSubmit={event => { event.preventDefault(); void submit(token); }}>
        <label className="field compact">
          <span className="small muted">{tr("PerkSettings868")}</span>
          <input value={token} placeholder="svyaz-perk-1…" autoComplete="off" spellCheck={false}
            autoCapitalize="none" disabled={busy} onChange={event => { setToken(event.target.value); setError(""); }} />
        </label>
        <div className="perk-actions">
          <button type="submit" className="primary" disabled={busy}>{tr("PerkSettings869")}</button>
          {level && <button type="button" className="ghost" disabled={busy} onClick={() => void submit(null)}>{tr("PerkSettings870")}</button>}
        </div>
        {error && <div role="alert" className="error small">{error}</div>}
      </form>
      <details onToggle={event => setOpen(event.currentTarget.open)}>
        <summary className="setting-title">{tr("PerkSettings871")}</summary>
        {open && <Thanks />}
      </details>
    </section>
  );
}
