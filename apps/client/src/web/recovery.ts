import type { ImportedBackup } from './crypto';
import { t as tr } from '../i18n.ts';

type Crypto = Pick<typeof import('./crypto'), 'wrapIdentityForRecovery' | 'wrapIdentityForRecoveryWithRoot'
  | 'unwrapIdentityWithRecovery' | 'recoveryVerifier'>;
export type Package = { version: number; wrapped_backup: string };

function invalid(): never { throw new Error(tr('recoveryInvalid')); }

function same(a: ImportedBackup, b: ImportedBackup) {
  return a.device_id === b.device_id && a.secret_b64 === b.secret_b64 &&
    (a.identity_root_secret ?? null) === (b.identity_root_secret ?? null);
}

export function uniqueHistory(current: ImportedBackup, devices: ImportedBackup[]) {
  const seen = new Map([[current.device_id, current]]);
  const result: ImportedBackup[] = [];
  for (const device of devices) {
    if (!device.device_id?.trim() || !device.secret_b64 || device.identity_root_secret) invalid();
    const previous = seen.get(device.device_id);
    if (previous) {
      if (previous.secret_b64 !== device.secret_b64) invalid();
      continue;
    }
    seen.set(device.device_id, device);
    result.push(device);
  }
  return result;
}

// Reuse the native/WASM authenticated envelope. Its encrypted device label
// carries the v2 manifest, binding every nested v1 ciphertext to this device.
export async function openRecovery(crypto: Crypto, key: string, pkg: Package) {
  if (pkg.version !== 1 && pkg.version !== 2) invalid();
  const primary = await crypto.unwrapIdentityWithRecovery(key, pkg.wrapped_backup);
  if (pkg.version === 1) return { current: primary, history: [] };
  let manifest;
  try { manifest = JSON.parse(primary.device_id); } catch { invalid(); }
  if (manifest?.version !== 2 || typeof manifest.device_id !== 'string' || !manifest.device_id.trim()
      || !Array.isArray(manifest.history) || manifest.history.length > 64) invalid();
  const current = { ...primary, device_id: manifest.device_id as string };
  const devices: ImportedBackup[] = [];
  for (const blob of manifest.history) {
    if (typeof blob !== 'string') invalid();
    devices.push(await crypto.unwrapIdentityWithRecovery(key, blob));
  }
  const history = uniqueHistory(current, devices);
  if (devices.length !== history.length) invalid();
  return { current, history };
}

export async function packRecovery(crypto: Crypto, key: string, current: ImportedBackup, devices: ImportedBackup[]) {
  const history = uniqueHistory(current, devices);
  const blobs = await Promise.all(history.map(d => crypto.wrapIdentityForRecovery(key, d.device_id, d.secret_b64)));
  const manifest = JSON.stringify({ version: 2, device_id: current.device_id, history: blobs });
  const wrapped_backup = current.identity_root_secret
    ? await crypto.wrapIdentityForRecoveryWithRoot(key, manifest, current.secret_b64, current.identity_root_secret)
    : await crypto.wrapIdentityForRecovery(key, manifest, current.secret_b64);
  const pkg = { version: 2, wrapped_backup };
  const check = await openRecovery(crypto, key, pkg);
  if (!same(current, check.current) || history.length !== check.history.length ||
      history.some((d, i) => !same(d, check.history[i]))) invalid();
  return { ...pkg, auth_verifier: await crypto.recoveryVerifier(key), confirmed: true };
}

// Only the profile DB can be opened before login establishes an account ID.
export type PendingRecovery = {
  scope: string;
  userId?: string;
  current: ImportedBackup;
  history: ImportedBackup[];
};

export async function validateInstall(
  crypto: Pick<typeof import("./crypto"), "derivePublic" | "deriveIdentityRootPublic">,
  current: ImportedBackup, history: ImportedBackup[],
) {
  if (!Array.isArray(history) || history.length > 64) invalid();
  for (const item of [current, ...history]) {
    const id = item?.device_id;
    if (typeof id !== "string" || !id || id.trim() !== id || new TextEncoder().encode(id).length > 128 ||
        typeof item.secret_b64 !== "string" || item.secret_b64.length > 64) invalid();
    await crypto.derivePublic(item.secret_b64);
  }
  if (current.identity_root_secret != null) {
    if (typeof current.identity_root_secret !== "string" || current.identity_root_secret.length > 64) invalid();
    await crypto.deriveIdentityRootPublic(current.identity_root_secret);
  }
  if (uniqueHistory(current, history).length !== history.length) invalid();
}
