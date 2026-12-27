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
      Развернуть на своём VPS по SSH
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
    <summary>Установка на VPS · SSH доступен в Desktop и Android</summary>
    <label className="field">Домен или IPv4 узла
      <input placeholder="chat.example.org" value={address} onChange={e => { setAddress(e.target.value); setCopied(false); }} />
    </label>
    {command ? <>
      <code>{command}</code>
      <button type="button" className="ghost small-btn" onClick={async () => setCopied(await copyToClipboard(command))}>
        {copied ? "Скопировано" : "Копировать команду install.sh"}
      </button>
      {cloudInit && <details><summary>Cloud-init (без токена)</summary><pre>{cloudInit}</pre></details>}
    </> : "Проверьте домен"}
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
    "Проверка узла",
    "Загрузка сервера",
    "Настройка HTTPS",
    "Настройка службы и портов",
    "Проверка готовности узла",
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
      } else if (["Вход по SSH", "Проверка ОС, прав, curl, места и доступа к GitHub", "Запуск install.sh"].includes(message)) {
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
      setError("Укажите адрес, соответствующий выбранному HTTPS-режиму, и порт SSH от 1 до 65535.");
      return;
    }
    const target = { host: host.trim(), user: user.trim(), port: +port, mode, address: node.host, externalTurn: externalTurn.trim() };
    const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
    active.current = id;
    setError("");
    setEvents([]);
    try {
      if (!fingerprint) {
        setStage("Получение ключа SSH…");
        setFingerprint(await invoke<string>("ssh_probe", { id, target }));
      } else if (trusted) {
        setEvents([]);
        const field = privateKey ? key.current! : password.current!;
        const bytes = crypto.getRandomValues(new Uint8Array(32));
        const setupToken = Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join("");
        const request = invoke<string>("ssh_install", { id, target, fingerprint, credentials: { privateKey, secret: field.value, setupToken } });
        field.value = "";
        setPendingPassword("");
        setStage("Сверка ключа SSH…");
        const link = parseSetupLink(await request);
        const expectedHost = mode === "sslip" ? `${node.host}.sslip.io` : node.host;
        if (!link || link.url !== `https://${expectedHost}`) throw "Не удалось проверить ссылку настройки";
        close();
        onSetup({ ...link, fromSsh: true });
      }
    } catch (e) {
      setError(typeof e === "string" && !e.startsWith("invalid args") ? e : "Не удалось выполнить команду SSH");
    } finally {
      active.current = null;
      setStage("");
    }
  }

  return <dialog ref={dialog} className="modal ssh-dialog" onCancel={close} aria-label="Установка на VPS">
    <form autoComplete="off" onSubmit={e => { e.preventDefault(); e.stopPropagation(); void submit(); }}>
      <div className="modal-head"><h3>Установка на VPS</h3>
        <span className="muted small">{stage ? 3 : fingerprint ? 2 : 1} из 3</span>
      </div>
      {stage ? <>
        <strong role="status">{stage}</strong>
        <ol className="ssh-stages" aria-label="Этапы установки">
          {stages.map(label => <li key={label} className={label === stage ? "current" : events.includes(label) ? "done" : ""}>{label}</li>)}
        </ol>
        <progress max={stages.length} value={stages.indexOf(stage) + 1} />
        <span className="muted small">До 15 минут. Отмена не откатит уже внесённые изменения.</span>
      </> : !fingerprint ? <>
        <span className="muted small">Debian или Ubuntu с systemd. Установщик работает по SSH, настраивает HTTPS и создаёт одноразовую ссылку настройки.</span>
        <label className="field">Вставить данные сервера<input required autoCapitalize="none" value={host} onChange={e => { setHost(e.target.value); setPasteNotice(""); setPendingPassword(""); }} onPaste={event => {
          const text = event.clipboardData.getData("text");
          const parsed = parseSshPaste(text);
          if (!parsed) {
            if (/\s|@/.test(text)) {
              event.preventDefault();
              setPendingPassword("");
              setPasteNotice("Не удалось разобрать данные. Введите хост, пользователя и порт отдельно.");
            }
            return;
          }
          event.preventDefault();
          setHost(parsed.host);
          if (!address && parseServerAddress(parsed.host)?.kind === "ip") setTlsMode("ip");
          setUser(parsed.user);
          setPort(String(parsed.port));
          setPendingPassword(parsed.password ?? "");
          setPasteNotice("Проверьте хост, пользователя и порт перед подключением.");
        }} placeholder="IP, домен или вставьте команду ssh …" /></label>
        {pasteNotice && <span className="muted small" role="status">{pasteNotice}</span>}
        <div className="ssh-row">
          <label className="field">Пользователь<input required autoCapitalize="none" value={user} onChange={e => setUser(e.target.value)} /></label>
          <label className="field">Порт<input required inputMode="numeric" value={port} onChange={e => setPort(e.target.value)} /></label>
        </div>
        <label className="field">HTTPS-режим<select value={tlsMode} onChange={e => setTlsMode(e.target.value as VpsTlsMode)}><option value="domain">Домен</option><option value="ip">Сертификат для IPv4</option><option value="sslip">IPv4 через sslip.io</option></select></label>
        <label className="field">{tlsMode === "domain" ? "Домен узла" : "Публичный IPv4 узла"}<input autoCapitalize="none" value={address} onChange={e => setAddress(e.target.value)} placeholder={host || (tlsMode === "domain" ? "chat.example.org" : "203.0.113.10")} /></label>
        <span className="muted small">Для выпуска сертификата откройте TCP 80/443 и направьте домен или IPv4 на VPS.</span>
        {tlsMode === "sslip" && <div className="node-note warn">sslip.io — сторонний DNS-сервис. Общий лимит сертификатов Let's Encrypt может быть исчерпан.</div>}
        <label className="field">Внешний TURN для SSH (необязательно)<input value={externalTurn} onChange={e => setExternalTurn(e.target.value)} placeholder="turns:turn.example.org:443?transport=tcp" autoCapitalize="none" /></label>
        {externalTurn && <small>Только URL. Ключ заранее разместите на VPS в /etc/svyaz-node/external-turn.key с правами 0600.</small>}
        {cloudInit && <details className="ssh-cloud-init"><summary>Без SSH · cloud-init для выбранного HTTPS</summary>
          <p>После установки прочтите /run/svyaz-setup.link в приватной консоли VPS и удалите файл.</p>
          <label className="node-trust"><input type="checkbox" checked={Boolean(tokenFile)} onChange={event => {
            if (!event.target.checked) { setTokenFile(""); return; }
            const bytes = crypto.getRandomValues(new Uint8Array(32));
            setTokenFile(Array.from(bytes, byte => byte.toString(16).padStart(2, "0")).join(""));
          }} /> Записать setup-токен в файл на VPS</label>
          {tokenFile && <div className="node-note warn">Setup-токен будет частью cloud-init user-data и может быть доступен через metadata провайдера. Файл на VPS создаётся с правами 0600.</div>}
          <pre>{cloudInit}</pre>
          <button type="button" className="ghost small-btn" onClick={async () => setCopiedCloudInit(await copyToClipboard(cloudInit))}>{copiedCloudInit ? "Скопировано" : "Копировать cloud-init"}</button>
        </details>}
        <button className="primary">Получить отпечаток SSH</button>
      </> : <>
        <strong>{user}@{host}:{port}</strong>
        <code>{fingerprint}</code>
        <span className="muted small">Сверьте SHA-256 с ключом в консоли провайдера. Если значения отличаются, отмените установку.</span>
        <label className="node-trust"><input type="checkbox" checked={trusted} onChange={e => setTrusted(e.target.checked)} /> Доверяю этому ключу</label>
        {trusted && <>
          <div className="segmented">
            <button type="button" className={!privateKey ? "active" : ""} onClick={() => setPrivateKey(false)}>Пароль</button>
            <button type="button" className={privateKey ? "active" : ""} onClick={() => setPrivateKey(true)}>SSH-ключ</button>
          </div>
          {privateKey ? <>
            <textarea required rows={3} ref={key} spellCheck={false} autoCorrect="off" autoCapitalize="none" placeholder="Приватный ключ без парольной фразы" />
            <input type="file" aria-label="Файл приватного ключа" onChange={async e => {
              const file = e.target.files?.[0];
              e.target.value = "";
              if (!file) return;
              const field = key.current!;
              field.value = "";
              try {
                if (file.size > 65536) throw new Error();
                field.value = await file.text();
                setError("");
              } catch { setError("Не удалось прочитать ключ. Выберите текстовый файл до 64 КиБ."); }
            }} />
          </> : <input ref={password} required type="password" autoComplete="new-password" value={pendingPassword} onChange={event => setPendingPassword(event.target.value)} placeholder="Временный пароль SSH" />}
          <button className="primary">Установить на {address || host}</button>
        </>}
        <button type="button" className="ghost" onClick={() => { setFingerprint(""); setTrusted(false); setError(""); }}>Изменить параметры</button>
      </>}
      {error && <div role="alert" className="login-error">{error}</div>}
      {events.length > 0 && <details className="ssh-event-log"><summary>Журнал этапов</summary><ul>{events.map((event, index) => <li key={`${event}-${index}`}>{event}</li>)}</ul></details>}
      <button type="button" className="ghost" onClick={close}>Отмена</button>
    </form>
  </dialog>;
}
