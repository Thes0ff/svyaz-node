import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "../bridge";
import { ratchetLabels, recoveryWarning, offlineWarning, type Preview, type SecureView } from "../ratchet";

export function useRatchet(chatId: string, enabled: boolean) {
  const [snapshot, set] = useState<{ chatId: string; view: SecureView }>();
  const [open, show] = useState(false);
  const generation = useRef(0);
  const call = useCallback(
    <T,>(action: string, value?: string) => invoke<T>("ratchet_action", { action, chatId, value }),
    [chatId],
  );
  const refresh = useCallback(async () => {
    const n = ++generation.current;
    const view = await call<SecureView>("status").catch((): SecureView => ({ status: "locked" }));
    if (n === generation.current) set({ chatId, view });
  }, [chatId, call]);
  useEffect(() => {
    show(false);
    set(undefined);
    if (!enabled) return;
    void refresh();
    const timer = setInterval(() => {
      if (!document.hidden) void refresh();
    }, 3000);
    return () => {
      ++generation.current;
      clearInterval(timer);
    };
  }, [enabled, refresh]);
  const view: SecureView = enabled && snapshot?.chatId === chatId ? snapshot.view : { status: "legacy" };
  return { view, open, show, call, refresh, protected: !["legacy", "available"].includes(view.status) };
}

type Controls = ReturnType<typeof useRatchet>;
export function RatchetPanel({ controls: c }: { controls: Controls }) {
  const [preview, set] = useState<Preview>();
  const [busy, wait] = useState(false);
  const [error, fail] = useState("");
  const locked = ["legacy", "locked", "lost"].includes(c.view.status);
  async function run(action: string, value?: string) {
    wait(true);
    fail("");
    try {
      if (action === "preview") set(await c.call<Preview>(action));
      else {
        await c.call(action, value);
        set(undefined);
        await c.refresh();
        if (action !== "unlock") c.show(false);
      }
    } catch (e) {
      fail(String(e));
      set(undefined);
    } finally {
      wait(false);
    }
  }
  return (
    <div className="modal-backdrop">
      <div
        className="modal"
        role="dialog"
        aria-label="E2EE v3"
        style={{ width: "min(420px,92vw)", maxHeight: "90dvh", overflow: "auto", overflowWrap: "anywhere" }}
      >
        <div className="modal-head">
          <h3>Сквозное шифрование v3</h3>
          <button className="ghost" disabled={busy} onClick={() => c.show(false)}>
            Закрыть
          </button>
        </div>
        <p>{ratchetLabels[c.view.status]}</p>
        {locked ? (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              const input = e.currentTarget.elements.namedItem("password") as HTMLInputElement;
              void run("unlock", input.value);
              input.value = "";
            }}
          >
            <label>
              Локальный пароль · при первом входе придумайте его
              <input
                type="password"
                name="password"
                required
                minLength={8}
                autoComplete="off"
                placeholder="Не менее 8 символов"
              />
            </label>
            <button disabled={busy}>Разблокировать</button>
          </form>
        ) : (
          <>
            {preview ? (
              <>
                <p>Сверьте отпечатки с участниками по другому каналу. Устройств: {preview.devices}.</p>
                {preview.fingerprints.map((f) => (
                  <p key={f}>
                    <code>{f}</code>
                  </p>
                ))}
                <button disabled={busy} onClick={() => void run("approve", preview.challenge)}>
                  Отпечатки совпадают, подписать переход
                </button>
              </>
            ) : (
              ["available", "pending"].includes(c.view.status) && (
                <button disabled={busy} onClick={() => void run("preview")}>
                  Проверить устройства
                </button>
              )
            )}
            <button className="ghost" disabled={busy} onClick={() => void run("lock")}>
              Заблокировать хранилище
            </button>
          </>
        )}
        {error && <p role="alert">{error}</p>}
        <p className="muted small">{recoveryWarning}</p>
      </div>
    </div>
  );
}

export function SecureComposer({
  controls: c,
  home,
  onError,
}: {
  controls: Controls;
  home: boolean;
  onError: (s: string) => void;
}) {
  const [busy, wait] = useState(false);
  if (c.view.status !== "active" || home)
    return (
      <button className="ghost" onClick={() => c.show(true)}>
        {home ? offlineWarning : ratchetLabels[c.view.status]}
      </button>
    );
  return (
    <form
      style={{ display: "flex", gap: 8, padding: 10 }}
      onSubmit={async (e) => {
        e.preventDefault();
        if (busy) return;
        const field = e.currentTarget.elements.namedItem("text") as HTMLInputElement;
        if (!field.value.trim()) return;
        wait(true);
        try {
          const result = await c.call<SecureView>("send", field.value);
          if (result.status === "active") field.value = "";
          else onError(ratchetLabels[result.status]);
        } catch (error) {
          onError(String(error));
        } finally {
          await c.refresh();
          wait(false);
        }
      }}
    >
      <input
        style={{ flex: 1, minWidth: 0 }}
        name="text"
        placeholder="Сообщение · E2EE v3"
        maxLength={8192}
        autoComplete="off"
        disabled={busy}
      />
      <button disabled={busy}>Отправить</button>
    </form>
  );
}
