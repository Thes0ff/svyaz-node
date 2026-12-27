import { t as tr } from "../i18n.ts";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke, isTauri, listen } from "../bridge";
import { isIos } from "../permissions";
import { buildCloudInit, buildInstallCommand, parseServerAddress, type VpsTlsMode } from "../localServerModel";
import { parseSetupLink, type SetupLink } from "../nodeSetup";
import { copyToClipboard } from "../logExport";
import { parseSshPaste, safeSshStage } from "../sshDeployModel";
import "./sshDeploy.css";

type Props = { onSetup: (link: SetupLink) => void; disabled?: boolean };

export default function SshDeploy({ onSetup, disabled = false }: Props) {
  const [open, setOpen] = useState(false);
  if (!isTauri() || isIos()) return <ManualInstall />;
  return <>
    <button type="button" className="ghost small-btn" disabled={disabled} onClick={() => setOpen(true)}>
      {tr("SshDeploy1353")}
    </button>
    {open && createPortal(<Wizard onSetup={onSetup} close={() => setOpen(false)} />, document.body)}
  </>;
}

function ManualInstall() {
  const [address, setAddress] = useState("");
  const [copied, setCopied] = useState(false);
  const command = buildInstallCommand(address || "chat.example.org");
  const cloudInit = buildCloudInit(address || "chat.example.org");
  return <details className="ssh-manual small">
    <summary>{tr("SshDeploy1354")}</summary>
    <label className="field">{tr("SshDeploy1355")}
      <input placeholder="chat.example.org" value={address} onChange={e => { setAddress(e.target.value); setCopied(false); }} />
    </label>
    {command ? <>
      <code>{command}</code>
      <button type="button" className="ghost small-btn" onClick={async () => setCopied(await copyToClipboard(command))}>
        {copied ? tr("CreateServerWizard443") : tr("SshDeploy1356")}
      </button>
      {cloudInit && <details><summary>{tr("SshDeploy1357")}</summary><pre>{cloudInit}</pre></details>}
    </> : tr("SshDeploy1358")}
  </details>;
}

function Wizard({ onSetup, close }: Props & { close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const active = useRef<string | null>(null);
  const password = useRef<HTMLInputElement>(null);
  const key = useRef<HTMLTextAreaElement>(null);
  const [host, setHost] = useState("");
  const [user, setUser] = useState("root");
  const [port, setPort] = useState("22");
  const [address, setAddress] = useState("");
  const [tlsMode, setTlsMode] = useState<VpsTlsMode>("domain");
  const [externalTurn, setExternalTurn] = useState("");
  const [fingerprint, setFingerprint] = useState("");
  const [trusted, setTrusted] = useState(false);
  const [privateKey, setPrivateKey] = useState(false);
  const [stage, setStage] = useState("");
  const [error, setError] = useState("");
  const [events, setEvents] = useState<string[]>([]);
  const [pasteNotice, setPasteNotice] = useState("");
  const [pendingPassword, setPendingPassword] = useState("");
  const [tokenFile, setTokenFile] = useState("");
  const [copiedCloudInit, setCopiedCloudInit] = useState(false);

  const cloudInit = buildCloudInit(address || host, tlsMode, tokenFile || undefined);
  const stages = [
    tr("SshDeploy1359"),
    tr("SshDeploy1360"),
    tr("SshDeploy1361"),
    tr("SshDeploy1362"),
    tr("SshDeploy1363"),
  ];

  useEffect(() => {
    const el = dialog.current!;
    el.showModal();
    const stop = listen<[string, string]>("ssh-progress", ({ payload: [id, message] }) => {
      if (active.current !== id) return;
      const safe = safeSshStage(message);
      if (safe) {
        setStage(safe);
        setEvents(previous => previous[previous.length - 1] === safe ? previous : [...previous, safe].slice(-10));
      } else if ([tr("SshDeploy1364"), tr("SshDeploy1365"), tr("SshDeploy1366")].includes(message)) {
        setStage(message);
      }
    });
    return () => {
      el.close();
      void stop.then(fn => fn()).catch(() => {});
      const id = active.current;
      active.current = null;
      if (id) void invoke("ssh_cancel", { id });
    };
  }, []);

  async function submit() {
    if (active.current) return;
    const node = parseServerAddress(address || host);
    const mode = tlsMode;
    const addressValid = mode === "domain" ? node?.kind === "domain" : node?.kind === "ip";
    if (!node || !addressValid || !/^\d{1,5}$/.test(port) || +port < 1 || +port > 65535) {
      setError(tr("SshDeploy1367"));
      return;
    }
    const target = { host: host.trim(), user: user.trim(), port: +port, mode, address: node.host, externalTurn: externalTurn.trim() };
    const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
    active.current = id;
    setError("");
    setEvents([]);
    try {
      if (!fingerprint) {
        setStage(tr("SshDeploy1368"));
        setFingerprint(await invoke<string>("ssh_probe", { id, target }));
      } else if (trusted) {
        setEvents([]);
        const field = privateKey ? key.current! : password.current!;
        const bytes = crypto.getRandomValues(new Uint8Array(32));
        const setupToken = Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
        const request = invoke<string>("ssh_install", { id, target, fingerprint, credentials: { privateKey, secret: field.value, setupToken } });
        field.value = "";
        setPendingPassword("");
        setStage(tr("SshDeploy1369"));
        const link = parseSetupLink(await request);
        const expectedHost = mode === "sslip" ? `${node.host}.sslip.io` : node.host;
        if (!link || link.url !== `https://${expectedHost}`) throw tr("SshDeploy1370");
        close();
        onSetup({ ...link, fromSsh: true });
      }
    } catch (e) {
      setError(typeof e === "string" && !e.startsWith("invalid args") ? e : tr("SshDeploy1371"));
    } finally {
      active.current = null;
      setStage("");
    }
  }

  return <dialog ref={dialog} className="modal ssh-dialog" onCancel={close} aria-label={tr("SshDeploy1372")}>
    <form autoComplete="off" onSubmit={e => { e.preventDefault(); e.stopPropagation(); void submit(); }}>
      <div className="modal-head"><h3>{tr("SshDeploy1372")}</h3>
        <span className="muted small">{stage ? 3 : fingerprint ? 2 : 1} {tr("SshDeploy1373")}</span>
      </div>
      {stage ? <>
        <strong role="status">{stage}</strong>
        <ol className="ssh-stages" aria-label={tr("SshDeploy1374")}>
          {stages.map(label => <li key={label} className={label === stage ? "current" : events.includes(label) ? "done" : ""}>{label}</li>)}
        </ol>
        <progress max={stages.length} value={stages.indexOf(stage) + 1} />
        <span className="muted small">{tr("SshDeploy1375")}</span>
      </> : !fingerprint ? <>
        <span className="muted small">{tr("SshDeploy1376")}</span>
        <label className="field">{tr("SshDeploy1377")}<input required autoCapitalize="none" value={host} onChange={e => { setHost(e.target.value); setPasteNotice(""); setPendingPassword(""); }} onPaste={event => {
          const text = event.clipboardData.getData("text");
          const parsed = parseSshPaste(text);
          if (!parsed) {
            if (/\s|@/.test(text)) {
              event.preventDefault();
              setPendingPassword("");
              setPasteNotice(tr("SshDeploy1378"));
            }
            return;
          }
          event.preventDefault();
          setHost(parsed.host);
          if (!address && parseServerAddress(parsed.host)?.kind === "ip") setTlsMode("ip");
          setUser(parsed.user);
          setPort(String(parsed.port));
          setPendingPassword(parsed.password ?? "");
          setPasteNotice(tr("SshDeploy1379"));
        }} placeholder={tr("SshDeploy1380")} /></label>
        {pasteNotice && <span className="muted small" role="status">{pasteNotice}</span>}
        <div className="ssh-row">
          <label className="field">{tr("SshDeploy1381")}<input required autoCapitalize="none" value={user} onChange={e => setUser(e.target.value)} /></label>
          <label className="field">{tr("SshDeploy1382")}<input required inputMode="numeric" value={port} onChange={e => setPort(e.target.value)} /></label>
        </div>
        <label className="field">{tr("SshDeploy1383")}<select value={tlsMode} onChange={e => setTlsMode(e.target.value as VpsTlsMode)}><option value="domain">{tr("SshDeploy1384")}</option><option value="ip">{tr("SshDeploy1385")}</option><option value="sslip">{tr("SshDeploy1386")}</option></select></label>
        <label className="field">{tlsMode === "domain" ? tr("SshDeploy1387") : tr("SshDeploy1388")}<input autoCapitalize="none" value={address} onChange={e => setAddress(e.target.value)} placeholder={host || (tlsMode === "domain" ? "chat.example.org" : "203.0.113.10")} /></label>
        <span className="muted small">{tr("SshDeploy1389")}</span>
        {tlsMode === "sslip" && <div className="node-note warn">{tr("SshDeploy1390")}</div>}
        <label className="field">{tr("SshDeploy1391")}<input value={externalTurn} onChange={e => setExternalTurn(e.target.value)} placeholder="turns:turn.example.org:443?transport=tcp" autoCapitalize="none" /></label>
        {externalTurn && <small>{tr("SshDeploy1392")}</small>}
        {cloudInit && <details className="ssh-cloud-init"><summary>{tr("SshDeploy1393")}</summary>
          <p>{tr("SshDeploy1394")}</p>
          <label className="node-trust"><input type="checkbox" checked={Boolean(tokenFile)} onChange={event => {
            if (!event.target.checked) { setTokenFile(""); return; }
            const bytes = crypto.getRandomValues(new Uint8Array(32));
            setTokenFile(Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join(""));
          }} /> {tr("SshDeploy1395")}</label>
          {tokenFile && <div className="node-note warn">{tr("SshDeploy1396")}</div>}
          <pre>{cloudInit}</pre>
          <button type="button" className="ghost small-btn" onClick={async () => setCopiedCloudInit(await copyToClipboard(cloudInit))}>{copiedCloudInit ? tr("CreateServerWizard443") : tr("SshDeploy1397")}</button>
        </details>}
        <button className="primary">{tr("SshDeploy1398")}</button>
      </> : <>
        <strong>{user}@{host}:{port}</strong>
        <code>{fingerprint}</code>
        <span className="muted small">{tr("SshDeploy1399")}</span>
        <label className="node-trust"><input type="checkbox" checked={trusted} onChange={e => setTrusted(e.target.checked)} /> {tr("SshDeploy1400")}</label>
        {trusted && <>
          <div className="segmented">
            <button type="button" className={!privateKey ? "active" : ""} onClick={() => setPrivateKey(false)}>{tr("LoginScreen759")}</button>
            <button type="button" className={privateKey ? "active" : ""} onClick={() => setPrivateKey(true)}>{tr("SshDeploy1401")}</button>
          </div>
          {privateKey ? <>
            <textarea required rows={3} ref={key} spellCheck={false} autoCorrect="off" autoCapitalize="none" placeholder={tr("SshDeploy1402")} />
            <input type="file" aria-label={tr("SshDeploy1403")} onChange={async e => {
              const file = e.target.files?.[0];
              e.target.value = "";
              if (!file) return;
              const field = key.current!;
              field.value = "";
              try {
                if (file.size > 65536) throw new Error();
                field.value = await file.text();
                setError("");
              } catch { setError(tr("SshDeploy1404")); }
            }} />
          </> : <input ref={password} required type="password" autoComplete="new-password" value={pendingPassword} onChange={event => setPendingPassword(event.target.value)} placeholder={tr("SshDeploy1405")} />}
          <button className="primary">{tr("SshDeploy1406")} {address || host}</button>
        </>}
        <button type="button" className="ghost" onClick={() => { setFingerprint(""); setTrusted(false); setError(""); }}>{tr("SshDeploy1407")}</button>
      </>}
      {error && <div role="alert" className="login-error">{error}</div>}
      {events.length > 0 && <details className="ssh-event-log"><summary>{tr("SshDeploy1408")}</summary><ul>{events.map((event, index) => <li key={`${event}-${index}`}>{event}</li>)}</ul></details>}
      <button type="button" className="ghost" onClick={close}>{tr("ChatInfoModal289")}</button>
    </form>
  </dialog>;
}
