import { t as tr } from "../i18n.ts";
// Local app lock. The PIN never leaves the device: only an Argon2id hash is
// stored in the profile SQLite, and the overlay simply gates the UI on launch.

import { useEffect, useRef, useState } from "react";
import { invoke } from "../bridge";
import Icon from "./Icon";

const PIN_LENGTHS = [4, 5, 6, 7, 8];

export default function PinLockOverlay({ onUnlock }: { onUnlock: () => void }) {
  const [pin, setPin] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  async function submit() {
    if (busy || pin.length < 4) return;
    setBusy(true);
    setError(null);
    try {
      const ok = await invoke<boolean>("verify_pin", { pin });
      if (ok) {
        onUnlock();
      } else {
        setError(tr("PinLockOverlay905"));
        setPin("");
        inputRef.current?.focus();
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="pin-lock" role="dialog" aria-modal="true" aria-label={tr("PinLockOverlay906")}>
      <div className="pin-lock-card">
        <div className="pin-lock-icon">
          <Icon name="lock" size={26} />
        </div>
        <h2>{tr("PinLockOverlay907")}</h2>
        <p className="muted small">{tr("PinLockOverlay908")}</p>
        <input
          ref={inputRef}
          className="pin-lock-input"
          type="password"
          inputMode="numeric"
          autoComplete="off"
          maxLength={8}
          value={pin}
          onChange={(event) => {
            const digits = event.target.value.replace(/\D/g, "").slice(0, 8);
            setPin(digits);
            setError(null);
            if (PIN_LENGTHS.includes(digits.length) && digits.length >= 4) {
              // Auto-submit at the shortest accepted length only when it matches
              // the stored hash; longer PINs still need the button.
              if (digits.length === 4) {
                void invoke<boolean>("verify_pin", { pin: digits })
                  .then((ok) => {
                    if (ok) onUnlock();
                  })
                  .catch(() => undefined);
              }
            }
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter") void submit();
          }}
        />
        <div className="pin-lock-dots" aria-hidden="true">
          {Array.from({ length: Math.max(4, pin.length) }).map((_, index) => (
            <span key={index} className={index < pin.length ? "filled" : ""} />
          ))}
        </div>
        {error && <div className="login-error">{error}</div>}
        <button className="primary" disabled={busy || pin.length < 4} onClick={() => void submit()}>
          {busy ? tr("PinLockOverlay909") : tr("chatMenu107")}
        </button>
      </div>
    </div>
  );
}
