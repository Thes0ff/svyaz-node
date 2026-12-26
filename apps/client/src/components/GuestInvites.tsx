import { useState } from "react";
import { stage5 } from "../stage5";
import { guestLink } from "../guestLinks";
import { copyToClipboard } from "../logExport";
import { errorMessage } from "../errorText";
import "./GuestInvites.css";

type Link = { id: string; label?: string; max_uses?: number; use_count: number; expires_at: number };

export default function GuestInvites({ roomId, serverUrl }: { roomId: string; serverUrl?: string }) {
  const [links, setLinks] = useState<Link[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [manual, setManual] = useState("");
  const path = `/api/calls/${encodeURIComponent(roomId)}/guest-links`;

  async function update(action: "create" | "revoke", id?: string) {
    setBusy(true);
    setMessage("");
    setManual("");
    try {
      if (action === "create") {
        const { token, url } = await stage5<{ token: string; url: string }>("POST", path, { ttl_minutes: 60, max_uses: 1 });
        const address = serverUrl?.includes("/bridge/") ? guestLink(serverUrl, token) : url;
        if (await copyToClipboard(address)) setMessage("Ссылка скопирована. Один вход в течение часа.");
        else setManual(address);
      } else if (action === "revoke" && id) {
        await stage5("DELETE", `${path}/${encodeURIComponent(id)}`);
        setMessage("Ссылка отозвана");
      }
      setLinks(await stage5<Link[]>("GET", path));
    } catch (error) {
      setMessage(errorMessage(error));
    } finally { setBusy(false); }
  }

  return <section className="guest-invites">
    <p role="note">Гости смогут слышать и видеть участников звонка. DTLS-SRTP защищает медиапоток только до SFU узла; сквозного шифрования между участниками нет.</p>
    <button disabled={busy} onClick={() => void update("create")}>
      Пригласить гостя
    </button>
    {links && <>
      <button disabled={busy} onClick={() => { setLinks(null); setManual(""); setMessage(""); }}>Скрыть приглашения</button>
      {links.map(link => <div key={link.id}>
        <span>{link.label || "Гость"} · до {new Date(link.expires_at).toLocaleString()} · входов: {link.use_count}/{link.max_uses ?? "∞"}</span>
        <button disabled={busy} onClick={() => void update("revoke", link.id)}>Отозвать</button>
      </div>)}
    </>}
    {manual && <input readOnly aria-label="Ссылка для копирования" value={manual} onFocus={e => e.target.select()} />}
    {message && <small role="status">{message}</small>}
  </section>;
}
