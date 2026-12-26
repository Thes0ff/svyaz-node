import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke, isTauri, listen } from "../bridge";
import { isIos } from "../permissions";
import { buildInstallCommand, parseServerAddress } from "../localServerModel";
import { parseSetupLink, type SetupLink } from "../nodeSetup";
import { copyToClipboard } from "../logExport";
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
  return <details className="ssh-manual small">
    <summary>Установка на VPS · SSH доступен в Desktop и Android</summary>
    <label className="field">Домен узла
      <input placeholder="chat.example.org" value={address} onChange={e => { setAddress(e.target.value); setCopied(false); }} />
    </label>
    {command && parseServerAddress(address || "chat.example.org")?.kind === "domain" ? <>
      <code>{command}</code>
      <button type="button" className="ghost small-btn" onClick={async () => setCopied(await copyToClipboard(command))}>
        {copied ? "Скопировано" : "Копировать команду install.sh"}
      </button>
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
  const [fingerprint, setFingerprint] = useState("");
  const [trusted, setTrusted] = useState(false);
  const [privateKey, setPrivateKey] = useState(false);
  const [stage, setStage] = useState("");
  const [error, setError] = useState("");
  const [result, setResult] = useState<SetupLink | null>(null);

  useEffect(() => {
    const el = dialog.current!;
    el.showModal();
    const stop = listen<[string, string]>("ssh-progress", ({ payload: [id, message] }) => {
      if (active.current === id) setStage(message);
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
    if (!node || !/^\d{1,5}$/.test(port) || +port < 1 || +port > 65535) {
      setError("Укажите домен или публичный IPv4 узла и порт SSH от 1 до 65535.");
      return;
    }
    const target = { host: host.trim(), user: user.trim(), port: +port, mode: node.kind, address: node.host };
    const id = crypto.getRandomValues(new Uint32Array(4)).join("-");
    active.current = id;
    setError("");
    try {
      if (!fingerprint) {
        setStage("Получение ключа SSH…");
        setFingerprint(await invoke<string>("ssh_probe", { id, target }));
      } else if (trusted) {
        const field = privateKey ? key.current! : password.current!;
        const request = invoke<string>("ssh_install", { id, target, fingerprint, privateKey, secret: field.value });
        field.value = "";
        setStage("Сверка ключа SSH…");
        const link = parseSetupLink(await request);
        if (!link || link.url !== node.origin) throw "Не удалось проверить ссылку настройки";
        setResult(link);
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
        <span className="muted small">{result || (fingerprint && stage) ? 3 : fingerprint ? 2 : 1} из 3</span>
      </div>
      {result ? <>
        <div className="node-note ok">Узел готов · {result.url}</div>
        <button type="button" className="primary" onClick={() => { close(); onSetup(result); }}>
          Подключиться и создать администратора
        </button>
      </> : stage ? <>
        <strong role="status">{stage}</strong>
        <progress />
        <span className="muted small">До 15 минут. Отмена не откатит уже внесённые изменения.</span>
      </> : !fingerprint ? <>
        <span className="muted small">Чистый Debian или Ubuntu с curl, root или sudo без пароля. Откройте TCP 80/443 для HTTPS и направьте домен на VPS.</span>
        <label className="field">Хост SSH<input required autoCapitalize="none" value={host} onChange={e => setHost(e.target.value)} placeholder="IP или домен" /></label>
        <div className="ssh-row">
          <label className="field">Пользователь<input required autoCapitalize="none" value={user} onChange={e => setUser(e.target.value)} /></label>
          <label className="field">Порт<input required inputMode="numeric" value={port} onChange={e => setPort(e.target.value)} /></label>
        </div>
        <label className="field">Домен или публичный IPv4 узла<input autoCapitalize="none" value={address} onChange={e => setAddress(e.target.value)} placeholder={host || "Как у хоста SSH"} /></label>
        <span className="muted small">Установщик настроит Nginx и примет условия Let’s Encrypt. Для IPv4 нужен доступ к PyPI.</span>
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
          </> : <input ref={password} required type="password" autoComplete="new-password" placeholder="Пароль SSH" />}
          <button className="primary">Установить на {address || host}</button>
        </>}
        <button type="button" className="ghost" onClick={() => { setFingerprint(""); setTrusted(false); setError(""); }}>Изменить параметры</button>
      </>}
      {error && <div role="alert" className="login-error">{error}</div>}
      <button type="button" className="ghost" onClick={close}>{result ? "Закрыть" : "Отмена"}</button>
    </form>
  </dialog>;
}
