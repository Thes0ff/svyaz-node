import { t as tr, subscribeLanguage } from "./i18n.ts";
export type RatchetStatus =
  | "legacy"
  | "available"
  | "pending"
  | "trust"
  | "active"
  | "waiting"
  | "locked"
  | "lost"
  | "unsupported";
export type SecureRow = { id: string; seq: number; body: string; mine: boolean; sender: string };
export type SecureView = { status: RatchetStatus; rows?: SecureRow[] };
export type Preview = { challenge: string; fingerprints: string[]; devices: number };
function makerecoveryWarning() { return tr("ratchet1731"); }
export let recoveryWarning =
  makerecoveryWarning();
subscribeLanguage(() => { recoveryWarning = makerecoveryWarning(); });
function makeofflineWarning() { return tr("ratchet1732"); }
export let offlineWarning = makeofflineWarning();
subscribeLanguage(() => { offlineWarning = makeofflineWarning(); });
function makeratchetLabels(): Record<RatchetStatus, string> { return {
  legacy: "",
  available: tr("ratchet1733"),
  pending: tr("ratchet1734"),
  active: tr("ratchet1735"),
  waiting: tr("ratchet1736"),
  trust: tr("ratchet1737"),
  locked: tr("ratchet1738"),
  lost: tr("ratchet1739"),
  unsupported: tr("ratchet1740"),
}; }
export let ratchetLabels: Record<RatchetStatus, string> = makeratchetLabels();
subscribeLanguage(() => { ratchetLabels = makeratchetLabels(); });
