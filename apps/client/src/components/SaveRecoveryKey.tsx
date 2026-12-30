import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '../bridge';
import { t as tr } from '../i18n.ts';
import { downloadText } from '../logExport';

type Purpose = 'register' | 'exchange' | 'replace';

// Keep the secret out of application state, diagnostics and persistent storage.
// A modal dialog also makes the underlying login/settings form inert.
export async function saveRecoveryKey(purpose: Purpose): Promise<string | null> {
  const key = await invoke<string>('generate_recovery_key');
  if (!key?.trim()) throw new Error(tr('recoveryInvalid'));
  const dialog = document.createElement('dialog');
  dialog.className = 'modal recovery-save';
  dialog.setAttribute('aria-label', tr('recoverySave'));
  document.body.appendChild(dialog);
  const root = createRoot(dialog);
  try {
    dialog.showModal();
    return await new Promise<string | null>(resolve => {
      dialog.oncancel = () => resolve(null);
      root.render(<SaveKey value={key} purpose={purpose} finish={resolve} />);
    });
  } finally {
    root.unmount();
    dialog.close();
    dialog.remove();
  }
}

function SaveKey({ value, purpose, finish }: {
  value: string; purpose: Purpose; finish: (value: string | null) => void;
}) {
  const [repeat, setRepeat] = useState('');
  const [saved, setSaved] = useState(false);
  const valid = saved && repeat.trim() === value;
  return <form autoComplete="off" onSubmit={event => {
    event.preventDefault();
    if (valid) finish(value);
  }}>
    <h3>{tr('recoverySave')}</h3>
    <p>{tr(purpose === 'register' ? 'recoveryDefault' : purpose === 'exchange' ? 'recoverySwap' : 'recoveryScope')}</p>
    <p className="notice warning">{tr('recoveryLoss')}</p>
    <code className="mono" dir="ltr">{value}</code>
    <p className="small muted">{tr('recoveryPrivate')}</p>
    <button type="button" className="ghost" onClick={() => downloadText('svyaz-recovery.txt', value)}>
      {tr('recoveryExport')}
    </button>
    <label className="field">{tr('recoveryRepeat')}
      <input type="password" autoComplete="off" spellCheck={false} value={repeat}
        onChange={event => setRepeat(event.target.value)} />
    </label>
    <label className="checkbox-row">
      <input type="checkbox" checked={saved} onChange={event => setSaved(event.target.checked)} />
      {tr('recoveryConfirm')}
    </label>
    <div className="modal-actions">
      <button type="button" onClick={() => finish(null)}>{tr('ChatInfoModal289')}</button>
      <button type="submit" className="primary" disabled={!valid}>{tr('ForgotPasswordModal508')}</button>
    </div>
  </form>;
}
