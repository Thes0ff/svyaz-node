import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { PermissionKind, PermissionsStatus } from "../androidNative";
import {
  accessChanged,
  currentEnvironment,
  finishWizard,
  guidance,
  hintEvent,
  hintIncoming,
  incomingLimited,
  isAccessError,
  openSettings,
  readAccess,
  requestAccess,
  rows,
  watchForeground,
  wizardDue,
  type AccessHint,
} from "../permissions";
import { invoke } from "../bridge";

const labels = {
  granted: "Разрешено ✓",
  prompt: "Можно запросить",
  denied: "Нет доступа",
  permanently_denied: "Запрещено в настройках",
  unsupported: "Недоступно",
};

function useAccess() {
  const [status, setStatus] = useState<PermissionsStatus>();
  const [failed, setFailed] = useState(false);
  const revision = useRef(0);
  const refresh = useCallback(() => {
    const id = ++revision.current;
    void readAccess().then(
      (next) => {
        if (revision.current !== id) return;
        setFailed(false);
        setStatus(next);
      },
      () => {
        if (revision.current === id) setFailed(true);
      },
    );
  }, []);
  useEffect(() => {
    refresh();
    const stop = watchForeground(refresh);
    window.addEventListener(accessChanged, refresh);
    return () => {
      revision.current++;
      stop();
      window.removeEventListener(accessChanged, refresh);
    };
  }, [refresh]);
  return { status, failed };
}

function Dialog({ title, children, close }: { title: string; children: ReactNode; close: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current!;
    if (dialog.showModal) dialog.showModal();
    else dialog.setAttribute("open", "");
    return () => dialog.close?.();
  }, []);
  return createPortal(
    <dialog ref={ref} aria-label={title} className="modal perms-wizard" onCancel={close}>
      <h3>{title}</h3>
      {children}
    </dialog>,
    document.body,
  );
}

function AccessRows({
  hint,
  wizard,
  close,
}: {
  hint?: AccessHint;
  wizard?: boolean;
  close?: () => void;
}) {
  const env = currentEnvironment();
  const { status, failed } = useAccess();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [visited, setVisited] = useState<PermissionKind[]>([]);
  const items = rows(env).filter(({ kind }) => !hint || hint.kinds.includes(kind));

  async function act(kind: PermissionKind, settings = false) {
    setBusy(true);
    setMessage("");
    setVisited((old) => (old.includes(kind) ? old : [...old, kind]));
    try {
      if (settings) {
        await openSettings(kind);
        return;
      }
      const state = await requestAccess(kind);
      if (state !== "granted") {
        setMessage(guidance(kind, state, env).text);
        return;
      }
      if (kind === "notifications" && env === "android" && !hint && !wizard) hintIncoming();
      if (kind === "notifications" && env !== "android" && env !== "desktop") {
        try {
          await invoke("enable_web_push");
          window.dispatchEvent(new Event("svyaz-node-push-changed"));
        } catch {
          setMessage(
            "Разрешение получено. Не удалось подключить Web Push. Повторите в разделе «Уведомления».",
          );
          return;
        }
      }
      if (hint && hint.kinds.every((k) => k === kind || status?.[k] === "granted")) close?.();
    } catch (error) {
      if (isAccessError(error)) {
        setMessage(guidance(kind, "denied", env, error).text);
        return;
      }
      setMessage(
        settings
          ? "Не удалось открыть настройки. Откройте настройки приложения вручную."
          : "Не удалось получить доступ. Проверьте настройки и повторите попытку.",
      );
    } finally {
      setBusy(false);
    }
  }

  // Advance one step per tap: Safari requires a fresh gesture for each prompt.
  const next =
    status &&
    items.find(
      ({ kind }) =>
        !visited.includes(kind) && status[kind] !== "granted" && status[kind] !== "unsupported",
    );
  return (
    <>
      {failed && <p role="alert">Не удалось проверить разрешения.</p>}
      {!status && !failed && <p role="status">Проверяем разрешения…</p>}
      {status && (
        <ul className="perms-list">
          {items.map(({ kind, title, text }) => {
            const state = status[kind];
            const granted = state === "granted";
            const help = guidance(kind, state, env, hint?.error);
            const instructions = help.action === "instructions";
            const retry =
              kind !== "notifications" &&
              ((!!hint && (help.busy || granted)) ||
                (instructions && (state === "denied" || state === "prompt")));
            const resolved = granted && !help.busy;
            return (
              <li className="perm-row" key={kind}>
                <div className="perm-text">
                  <div className="setting-title">{title}</div>
                  {(wizard || hint || (!resolved && instructions)) && <div className="muted small">
                    {!resolved && (hint || (instructions && state !== "unsupported")) ? help.text : text}
                  </div>}
                  <div className="perm-sub small" data-state={state}>{labels[state]}</div>
                </div>
                <div className="perm-buttons">
                  {granted && !wizard && !hint && env === "android" && (
                    <button
                      className="ghost small-btn"
                      disabled={busy}
                      onClick={() => void act(kind, true)}
                    >
                      Открыть настройки
                    </button>
                  )}
                  {!resolved && !instructions && (
                    <button
                      className="primary small-btn"
                      disabled={busy}
                      onClick={() => void act(kind, help.action === "settings")}
                    >
                      {help.action === "settings" ? "Открыть настройки" : "Разрешить"}
                    </button>
                  )}
                  {retry && (
                    <button className="ghost small-btn" disabled={busy} onClick={() => void act(kind)}>
                      Повторить попытку
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {message && (
        <p className="small" role="status">
          {message}
        </p>
      )}
      {wizard && next && (
        <button
          className="primary"
          disabled={busy}
          onClick={() => {
            const help = guidance(next.kind, status![next.kind], env);
            if (help.action === "instructions") {
              setVisited((old) => [...old, next.kind]);
              setMessage(help.text);
            } else void act(next.kind, help.action === "settings");
          }}
        >
          {visited.length ? "Далее" : "Настроить по порядку"}: {next.title}
        </button>
      )}
      {((!wizard && !hint) || failed) && (
        <button
          className="ghost small-btn"
          onClick={() => window.dispatchEvent(new Event(accessChanged))}
        >
          Обновить статус
        </button>
      )}
    </>
  );
}

function Wizard({ close }: { close: () => void }) {
  const finish = (result: "later" | "done") => {
    finishWizard(result);
    close();
  };
  return (
    <Dialog title="Настроим «Связь»" close={() => finish("later")}>
      <p className="muted small">Выберите нужные разрешения. Их можно изменить позже в настройках.</p>
      <AccessRows wizard />
      <div className="perms-actions">
        <button className="primary" onClick={() => finish("done")}>
          Готово
        </button>
        <button className="ghost" onClick={() => finish("later")}>
          Настроить позже
        </button>
      </div>
    </Dialog>
  );
}

export function FirstRunPermissions() {
  const [open, setOpen] = useState(() => wizardDue());
  return open ? <Wizard close={() => setOpen(false)} /> : null;
}

function AndroidWarning() {
  const { status } = useAccess();
  const [open, setOpen] = useState(false);
  return (
    <>
      {status && incomingLimited(status) && (
        <div className="card small">
          Когда приложение свёрнуто, входящие звонки могут не отображаться. Проверьте уведомления, показ
          поверх экрана и ограничения батареи.
          <button className="ghost small-btn" onClick={() => setOpen(true)}>
            Настроить разрешения
          </button>
        </div>
      )}
      {open && <Wizard close={() => setOpen(false)} />}
    </>
  );
}
export function IncomingWarning() {
  return currentEnvironment() === "android" ? <AndroidWarning /> : null;
}

export function PermissionPanel() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <h3 className="section-title">Разрешения</h3>
      <div className="card device-settings-card permission-panel">
        <AccessRows />
        <button className="ghost small-btn" onClick={() => setOpen(true)}>
          Открыть мастер настройки
        </button>
      </div>
      {open && <Wizard close={() => setOpen(false)} />}
    </>
  );
}

export function PermissionHints() {
  const [hint, setHint] = useState<AccessHint>();
  useEffect(() => {
    const show = (event: Event) => setHint((event as CustomEvent<AccessHint>).detail);
    window.addEventListener(hintEvent, show);
    return () => window.removeEventListener(hintEvent, show);
  }, []);
  const close = () => setHint(undefined);
  return hint ? (
    <Dialog title="Проверьте разрешения" close={close}>
      <AccessRows hint={hint} close={close} />
      <button className="ghost" onClick={close}>
        Закрыть
      </button>
    </Dialog>
  ) : null;
}
