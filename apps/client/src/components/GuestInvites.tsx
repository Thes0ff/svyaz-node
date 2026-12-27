import { t as tr } from "../i18n.ts";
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
        if (await copyToClipboard(address)) setMessage(tr("GuestInvites575"));
        else setManual(address);
      } else if (action === "revoke" && id) {
        await stage5("DELETE", `${path}/${encodeURIComponent(id)}`);
        setMessage(tr("GuestInvites576"));
      }
      setLinks(await stage5<Link[]>("GET", path));
    } catch (error) {
      setMessage(errorMessage(error));
    } finally { setBusy(false); }
  }

  return <section className="guest-invites">
    <p role="note">{tr("GuestInvites577")}</p>
    <button disabled={busy} onClick={() => void update("create")}>
      {tr("GuestInvites578")}
    </button>
    {links && <>
      <button disabled={busy} onClick={() => { setLinks(null); setManual(""); setMessage(""); }}>{tr("GuestInvites579")}</button>
      {links.map(link => <div key={link.id}>
        <span>{link.label || tr("GroupCallOverlay518")} {tr("GuestInvites580")} {new Date(link.expires_at).toLocaleString()} {tr("GuestInvites581")} {link.use_count}/{link.max_uses ?? "∞"}</span>
        <button disabled={busy} onClick={() => void update("revoke", link.id)}>{tr("GuestInvites582")}</button>
      </div>)}
    </>}
    {manual && <input readOnly aria-label={tr("GuestInvites583")} value={manual} onFocus={e => e.target.select()} />}
    {message && <small role="status">{message}</small>}
  </section>;
}
