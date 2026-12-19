import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import { copyToClipboard } from "../logExport";
import { changePerk, levels, perkError, supporterNames } from "../perks";
import { stage5 } from "../stage5";
import type { UserDto } from "../types";
import PerkBadge, { usePerk } from "./PerkBadge";
import { openSupportProject, SUPPORT_TITLE } from "../support";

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
      <p className="small">Спасибо всем, кто помогает развивать «Связь»! Поддержка добровольная. Значки меняют только оформление, все функции доступны каждому.</p>
      <ul className="perk-levels small">
        {levels.map(level => <li key={level.tier}>
          <PerkBadge user={{ perk_tier: level.tier }} /> {level.label} — {level.description}
        </li>)}
      </ul>
      <strong>Нас поддержали</strong>
      {names?.length ? (
        <ul className="perk-names small">
          {names.map((name, i) => <li key={i}><bdi>{name}</bdi></li>)}
        </ul>
      ) : <p className="small muted" role="status">{failed ? "Не удалось загрузить список. Откройте раздел ещё раз." :
        names ? "В ленте пока нет опубликованных имён." : "Загружаем список…"}</p>}
      <button type="button" className="primary support-cta" onClick={openSupportProject}>{SUPPORT_TITLE}</button>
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
      <div className="setting-title">Значок поддержки</div>
      <div role="status" className="small">
        {level ? <><PerkBadge user={me} /> {level.label} · {me.perk_expires_at == null ? "бессрочно" :
          `до ${new Date(me.perk_expires_at).toLocaleString("ru-RU")}`}</> : "Нет активного значка"}
      </div>
      <p className="small muted">Чтобы получить персональный токен, отправьте свой ID автору проекта на Boosty.</p>
      <div className="perk-actions">
        <code>{me.id}</code>
        <button type="button" className="ghost small-btn" onClick={async () => {
          setCopyStatus(await copyToClipboard(me.id) ? "ID скопирован" : "Выделите ID и скопируйте вручную.");
        }}>Скопировать</button>
        {copyStatus && <span role="status" className="small muted">{copyStatus}</span>}
      </div>
      <form className="support-card" onSubmit={event => { event.preventDefault(); void submit(token); }}>
        <label className="field compact">
          <span className="small muted">Токен значка</span>
          <input value={token} placeholder="svyaz-perk-1…" autoComplete="off" spellCheck={false}
            autoCapitalize="none" disabled={busy} onChange={event => { setToken(event.target.value); setError(""); }} />
        </label>
        <div className="perk-actions">
          <button type="submit" className="primary" disabled={busy}>Активировать</button>
          {level && <button type="button" className="ghost" disabled={busy} onClick={() => void submit(null)}>Сбросить значок</button>}
        </div>
        {error && <div role="alert" className="error small">{error}</div>}
      </form>
      <details onToggle={event => setOpen(event.currentTarget.open)}>
        <summary className="setting-title">Благодарности</summary>
        {open && <Thanks />}
      </details>
    </section>
  );
}
