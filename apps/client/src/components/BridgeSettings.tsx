import { t as tr, subscribeLanguage } from "../i18n.ts";
import { useEffect, useRef, useState, type ReactNode } from "react";
import QRCode from "qrcode";
import { invoke } from "../bridge";
import { errorMessage } from "../errorText";
import { bridgeUpstreamInputState } from "../localServerModel";
import type { InviteCodeInfo } from "../types";

interface Network {
  lan_urls?: string[];
  local_ips?: string[];
  vpn_urls?: string[];
  node_id: string;
  bridge_status: string;
  bridge_public_url: string | null;
  bridge_error: string | null;
}
interface Settings {
  bridge_enabled: boolean;
  bridge_mode: "allowlist" | "open";
  bridge_client_enabled: boolean;
  bridge_upstream_url: string | null;
}
interface Home {
  node_id: string;
  label: string;
  status: string;
  requests: number;
  bytes: number;
  created_at: number | null;
}
function makelabels(): Record<string, string> { return {
  connected: tr("BridgeSettings140"), connecting: tr("BridgeSettings141"), disabled: tr("BridgeSettings142"),
  rejected: tr("BridgeSettings143"), error: tr("BridgeSettings144"),
}; }
let labels: Record<string, string> = makelabels();
subscribeLanguage(() => { labels = makelabels(); });
function admin<T>(action: string, data?: unknown) {
  return invoke<T>("admin_bridge", { action, data: data ?? null });
}

export function BridgeSection({status, children}: {status: string; children: ReactNode}) {
  const details = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    if (details.current && ["connected", "connecting", "rejected", "error"].includes(status)) {
      details.current.open = true;
    }
  }, [status]);
  return <details ref={details}>
    <summary className="setting-title" style={{cursor: "pointer"}}>{tr("BridgeSettings145")}</summary>
    {children}
  </details>;
}

export function BridgeClient({network, initial, persist, setup}: {
  network: Network; initial: string | null; setup?: boolean;
  persist?: (url: string | null) => Promise<void>;
}) {
  const [url, setUrl] = useState(initial ?? "");
  const input = bridgeUpstreamInputState(url, network);
  useEffect(() => { setUrl(initial ?? ""); }, [initial]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [invite, setInvite] = useState("");
  const [qr, setQr] = useState("");
  const base = network.bridge_public_url;
  const link = base && (invite ? `${base}/invite/${invite}` : `${base}/`);
  useEffect(() => {
    let active = true;
    setQr("");
    if (link) void QRCode.toDataURL(link, {width: 200, margin: 1})
      .then(value => { if (active) setQr(value); }).catch(() => undefined);
    return () => {active = false;};
  }, [link]);

  async function run(value: string | null, create = false) {
    setBusy(true);
    setError("");
    try {
      if (!setup) {
        if (persist && (await admin<Network>("network")).node_id !== network.node_id) {
          throw new Error(tr("BridgeSettings146"));
        }
        if (create) {
          const result = await invoke<InviteCodeInfo>("create_invite", {maxUses: 1, ttlHours: 24, label: null});
          setInvite(result.code);
          return;
        }
        await admin("update", {bridge_upstream_url: value, bridge_client_enabled: value !== null});
      }
      await persist?.(value);
      setInvite("");
    } catch (e) { setError(errorMessage(e)); }
    finally { setBusy(false); }
  }

  return <div className="local-server-form">
    <strong>{tr("BridgeSettings147")}</strong>
    <div className="settings-row">
      <code style={{overflowWrap: "anywhere"}}>{network.node_id}</code>
      <button type="button" onClick={() => void navigator.clipboard.writeText(network.node_id).catch(() => setError(tr("BridgeSettings148")))}>{tr("BridgeSettings149")}</button>
    </div>
    <label className="field">{tr("BridgeSettings150")}
      <input type="url" placeholder="https://…" value={url} onChange={e => { setUrl(e.target.value); setError(""); }} />
    </label>
    {url && !input.ok && <div className="login-error">{input.error}</div>}
    <div className="settings-row">
      <button type="button" disabled={busy || !input.ok} onClick={() => input.value && void run(input.value)}>{tr("BridgeSettings151")}</button>
      {(initial || network.bridge_status !== "disabled") && <button type="button" disabled={busy} onClick={() => void run(null)}>{tr("BridgeSettings152")}</button>}
    </div>
    <div role="status">{labels[network.bridge_status]}{network.bridge_status === "error" && network.bridge_error && `: ${errorMessage(network.bridge_error)}`}</div>
    {link && <>
      <code style={{overflowWrap: "anywhere"}}>{link}</code>
      {qr && <div className="local-qr"><img src={qr} alt={tr("BridgeSettings153")} width={200} height={200} /></div>}
      {!setup && !invite && <button type="button" disabled={busy} onClick={() => void run(null, true)}>{tr("BridgeSettings154")}</button>}
    </>}
    {error && <div role="alert">{error}</div>}
  </div>;
}

export default function BridgeSettings({ connect }: { connect: boolean }) {
  const [settings, setSettings] = useState<Settings>();
  const [network, setNetwork] = useState<Network>();
  const [nodes, setNodes] = useState<Home[]>([]);
  const [id, setId] = useState("");
  const [label, setLabel] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [version, refresh] = useState(0);
  useEffect(() => {
    let active = true;
    let timer: number;
    async function poll() {
      try {
        const [config, status, rows] = await Promise.all([admin<Settings>("settings"), admin<Network>("network"), admin<Home[]>("nodes")]);
        if (active) { setSettings(config); setNetwork(status); setNodes(rows); }
      } catch (e) { if (active) setError(errorMessage(e)); }
      if (active) timer = window.setTimeout(poll, 5000);
    }
    void poll();
    return () => { active = false; window.clearTimeout(timer); };
  }, [version]);
  async function change(action: string, data: unknown) {
    setBusy(true); setError("");
    try {
      await admin(action, data);
      if (action === "add") {setId(""); setLabel("");}
      refresh(n => n + 1);
    } catch (e) {setError(errorMessage(e));}
    finally {setBusy(false);}
  }
  if (connect) return <div className="card">
    {settings && network && <BridgeClient key={network.node_id} network={network} initial={settings.bridge_upstream_url} />}
    {error && <div role="alert">{error}</div>}
  </div>;
  return <>
    <div className="card">
      <div className="settings-row">
        <strong>{tr("BridgeSettings155")}</strong>
        <button type="button" aria-label={tr("BridgeSettings156")} role="switch" className={`switch ${settings?.bridge_enabled ? "on" : ""}`} aria-checked={!!settings?.bridge_enabled}
          disabled={busy || !settings} onClick={() => void change("update", {bridge_enabled: !settings?.bridge_enabled})}><span className="switch-knob" /></button>
      </div>
      {settings && <fieldset className="local-server-form" disabled={busy}>
        <select aria-label={tr("BridgeSettings157")} value={settings.bridge_mode} onChange={e => void change("update", {bridge_mode: e.target.value})}>
          <option value="allowlist">{tr("BridgeSettings158")}</option><option value="open">{tr("BridgeSettings159")}</option>
        </select>
        <label className="field">Node ID<input value={id} onChange={e => setId(e.target.value)} /></label>
        <label className="field">{tr("BridgeSettings160")}<input value={label} onChange={e => setLabel(e.target.value)} placeholder={tr("BridgeSettings161")} /></label>
        <button type="button" disabled={!id.trim()} onClick={() => void change("add", {node_id: id.trim(), label})}>{tr("BridgeSettings162")}</button>
        {nodes.map(row => <div className="settings-row" key={row.node_id}>
          <div style={{overflowWrap: "anywhere"}}>{row.label} · {row.status === "online" ? tr("BridgeSettings163") : tr("BridgeSettings164")}
            <div className="muted small">{row.node_id} {tr("BridgeSettings165")} {row.requests} · {row.bytes} {tr("BridgeSettings166")}</div>
          </div>
          {row.created_at && <button type="button" onClick={() => void change("remove", {node_id: row.node_id})}>{tr("BridgeSettings167")}</button>}
        </div>)}
      </fieldset>}
      {error && <div role="alert">{error}</div>}
    </div>
  </>;
}
