// Browser crypto facade.
//
// Everything here is a thin wrapper around the Rust module compiled to
// `wasm32-unknown-unknown` from the *same* `messeger-crypto` crate the native
// Windows/Android clients use. Envelopes, media blobs, backups and recovery
// packages therefore stay byte-for-byte compatible across all clients.

import init, {
  blake3_hex,
  chunk_frame_ranges_json,
  decrypt_media_bytes,
  decrypt_message_json,
  decrypt_account_snapshot_json,
  decrypt_account_snapshot_with_recovery_json,
  encrypt_account_snapshot_json,
  encrypt_account_snapshot_with_recovery_json,
  encrypt_media_bytes,
  encrypt_media_chunked_bytes,
  encrypt_message_json,
  export_backup_json,
  export_backup_with_root_json,
  export_sync_bundle_json,
  hash_pin_json,
  identity_generate,
  identity_public,
  identity_root_fingerprint,
  identity_root_generate,
  identity_root_id,
  identity_root_public,
  identity_root_sign_migration_cert,
  identity_root_signed_bind,
  import_backup_json,
  import_sync_bundle_json,
  is_chunked_media,
  new_recovery_key,
  open_sealed_history,
  public_fingerprint,
  recovery_verifier,
  verify_migration_cert_json,
  sanitize_avatar,
  sanitize_image,
  seal_developer_feedback,
  seal_history_for_device,
  sha256_hex,
  unwrap_identity_with_recovery_json,
  verify_pin_json,
  wrap_identity_for_recovery_json,
  wrap_identity_for_recovery_with_root_json,
} from "./wasm/messeger_crypto.js";
import type { E2eEnvelope } from "./envelope";
import type { SanitizedImageJs } from "./wasm/messeger_crypto.js";
import { diag } from "../diagnostics";

export interface Recipient {
  user_id: string;
  device_id: string;
  public_key: string;
}

export interface EncryptedMedia {
  ciphertext: Uint8Array;
  key_b64: string;
  nonce_b64: string;
}

let ready: Promise<void> | null = null;

/** Load and instantiate the WASM module once per tab. */
export function initCrypto(): Promise<void> {
  if (!ready) {
    const url = new URL("./wasm/messeger_crypto_bg.wasm", import.meta.url);
    ready = init({ module_or_path: url }).then(() => undefined);
  }
  return ready;
}

export async function sealDeveloperFeedback(publicKey: string, kid: string, payload: string): Promise<string> {
  await initCrypto();
  return seal_developer_feedback(publicKey, kid, payload);
}

export async function generateIdentity(): Promise<{ secret_b64: string; public_b64: string }> {
  await initCrypto();
  return JSON.parse(identity_generate()) as { secret_b64: string; public_b64: string };
}

export async function derivePublic(secretB64: string): Promise<string> {
  await initCrypto();
  return identity_public(secretB64);
}

export async function encryptMessage(
  chatId: string,
  payload: Record<string, unknown>,
  recipients: Recipient[],
): Promise<E2eEnvelope> {
  await initCrypto();
  return JSON.parse(
    encrypt_message_json(chatId, JSON.stringify(payload), JSON.stringify(recipients)),
  ) as E2eEnvelope;
}

/** Keep the WASM error code separate from the message displayed by the UI. */
export async function decryptMessage(
  secretB64: string,
  chatId: string,
  meId: string,
  deviceId: string,
  envelope: E2eEnvelope,
): Promise<Record<string, unknown>> {
  await initCrypto();
  try {
    return JSON.parse(
      decrypt_message_json(secretB64, chatId, meId, deviceId, JSON.stringify(envelope)),
    ) as Record<string, unknown>;
  } catch (error) {
    const prefix = "no_wrapped_key: ";
    if (typeof error !== "string" || !error.startsWith(prefix)) throw error;
    throw Object.assign(new Error(error.slice(prefix.length)), { code: "no_wrapped_key" });
  }
}

export async function encryptMedia(bytes: Uint8Array): Promise<EncryptedMedia> {
  await initCrypto();
  const media = encrypt_media_bytes(bytes);
  try {
    return {
      ciphertext: media.ciphertext,
      key_b64: media.key_b64,
      nonce_b64: media.nonce_b64,
    };
  } finally {
    media.free();
  }
}

export async function decryptMedia(
  ciphertext: Uint8Array,
  keyB64: string,
  nonceB64: string,
): Promise<Uint8Array> {
  await initCrypto();
  return decrypt_media_bytes(ciphertext, keyB64, nonceB64);
}

/** Same as `encryptMedia`, but produces a `SVYZCH01` content-defined container. */
export async function encryptMediaChunked(bytes: Uint8Array): Promise<EncryptedMedia> {
  await initCrypto();
  const media = encrypt_media_chunked_bytes(bytes);
  try {
    return {
      ciphertext: media.ciphertext,
      key_b64: media.key_b64,
      nonce_b64: media.nonce_b64,
    };
  } finally {
    media.free();
  }
}

export interface ChunkRange {
  start: number;
  end: number;
}

/** Uploadable frame ranges; the first one includes the container header. */
export async function chunkFrameRanges(container: Uint8Array): Promise<ChunkRange[]> {
  await initCrypto();
  return JSON.parse(chunk_frame_ranges_json(container)) as ChunkRange[];
}

export async function blake3Hex(bytes: Uint8Array): Promise<string> {
  await initCrypto();
  return blake3_hex(bytes);
}

/** True when a stored blob uses the resumable chunked container. */
export async function isChunkedMedia(bytes: Uint8Array): Promise<boolean> {
  await initCrypto();
  return is_chunked_media(bytes);
}

export async function sha256(bytes: Uint8Array): Promise<string> {
  await initCrypto();
  return sha256_hex(bytes);
}

export async function fingerprint(publicB64: string): Promise<string> {
  await initCrypto();
  return public_fingerprint(publicB64);
}

export async function exportBackup(
  password: string,
  deviceId: string,
  secretB64: string,
): Promise<string> {
  await initCrypto();
  return export_backup_json(password, deviceId, secretB64);
}

export interface ImportedBackup {
  device_id: string;
  secret_b64: string;
  identity_root_secret?: string;
}

export async function importBackup(backup: string, password: string): Promise<ImportedBackup> {
  await initCrypto();
  return JSON.parse(import_backup_json(backup, password)) as ImportedBackup;
}

// -- stage 4A: portable identity root, encrypted snapshot, migration cert ----

export interface GeneratedIdentityRoot {
  secret_b64: string;
  public_b64: string;
  fingerprint: string;
  identity_id: string;
}

export async function generateIdentityRoot(): Promise<GeneratedIdentityRoot> {
  await initCrypto();
  return JSON.parse(identity_root_generate()) as GeneratedIdentityRoot;
}

export async function deriveIdentityRootPublic(secretB64: string): Promise<string> {
  await initCrypto();
  return identity_root_public(secretB64);
}

export async function identityRootFingerprint(publicB64: string): Promise<string> {
  await initCrypto();
  return identity_root_fingerprint(publicB64);
}

export async function identityRootId(publicB64: string): Promise<string> {
  await initCrypto();
  return identity_root_id(publicB64);
}

export async function signIdentityBind(
  secretB64: string,
  username: string,
  nodeId: string,
  timestamp: number,
): Promise<string> {
  await initCrypto();
  return identity_root_signed_bind(secretB64, username, nodeId, timestamp);
}

export async function signMigrationCert(
  secretB64: string,
  cert: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  await initCrypto();
  return JSON.parse(
    identity_root_sign_migration_cert(secretB64, JSON.stringify(cert)),
  ) as Record<string, unknown>;
}

export async function verifyMigrationCert(cert: Record<string, unknown>): Promise<void> {
  await initCrypto();
  verify_migration_cert_json(JSON.stringify(cert));
}

export async function encryptAccountSnapshot(
  password: string,
  snapshot: Record<string, unknown>,
): Promise<string> {
  await initCrypto();
  return encrypt_account_snapshot_json(password, JSON.stringify(snapshot));
}

export async function decryptAccountSnapshot(
  file: string,
  password: string,
): Promise<Record<string, unknown>> {
  await initCrypto();
  return JSON.parse(decrypt_account_snapshot_json(file, password)) as Record<string, unknown>;
}

export async function encryptAccountSnapshotWithRecovery(
  recoveryKey: string,
  snapshot: Record<string, unknown>,
): Promise<string> {
  await initCrypto();
  return encrypt_account_snapshot_with_recovery_json(recoveryKey, JSON.stringify(snapshot));
}

export async function decryptAccountSnapshotWithRecovery(
  file: string,
  recoveryKey: string,
): Promise<Record<string, unknown>> {
  await initCrypto();
  return JSON.parse(
    decrypt_account_snapshot_with_recovery_json(file, recoveryKey),
  ) as Record<string, unknown>;
}

export async function exportBackupWithRoot(
  password: string,
  deviceId: string,
  secretB64: string,
  rootSecretB64: string,
): Promise<string> {
  await initCrypto();
  return export_backup_with_root_json(password, deviceId, secretB64, rootSecretB64);
}

export async function wrapIdentityForRecoveryWithRoot(
  key: string,
  deviceId: string,
  secretB64: string,
  rootSecretB64: string,
): Promise<string> {
  await initCrypto();
  return wrap_identity_for_recovery_with_root_json(key, deviceId, secretB64, rootSecretB64);
}

export async function createRecoveryKey(): Promise<string> {
  await initCrypto();
  return new_recovery_key();
}

export async function recoveryVerifier(key: string): Promise<string> {
  await initCrypto();
  return recovery_verifier(key);
}

export async function wrapIdentityForRecovery(
  key: string,
  deviceId: string,
  secretB64: string,
): Promise<string> {
  await initCrypto();
  return wrap_identity_for_recovery_json(key, deviceId, secretB64);
}

export async function unwrapIdentityWithRecovery(
  key: string,
  wrapped: string,
): Promise<ImportedBackup> {
  await initCrypto();
  return JSON.parse(unwrap_identity_with_recovery_json(key, wrapped)) as ImportedBackup;
}

export async function sealHistory(publicKey: string, payload: string): Promise<string> {
  await initCrypto();
  return seal_history_for_device(publicKey, payload);
}

export async function openSealedHistory(secretB64: string, sealed: string): Promise<string> {
  await initCrypto();
  return open_sealed_history(secretB64, sealed);
}

export async function exportSyncBundle(passphrase: string, payload: string): Promise<string> {
  await initCrypto();
  return export_sync_bundle_json(passphrase, payload);
}

export async function importSyncBundle(bundle: string, passphrase: string): Promise<string> {
  await initCrypto();
  return import_sync_bundle_json(bundle, passphrase);
}

export async function hashPin(pin: string): Promise<{ salt_b64: string; hash_b64: string }> {
  await initCrypto();
  return JSON.parse(hash_pin_json(pin)) as { salt_b64: string; hash_b64: string };
}

export async function verifyPin(pin: string, saltB64: string, hashB64: string): Promise<boolean> {
  await initCrypto();
  return verify_pin_json(pin, saltB64, hashB64);
}

// -- small base64 helpers ---------------------------------------------------

export function bytesToB64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export function b64ToBytes(value: string): Uint8Array {
  const binary = atob(value);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

export function bytesToDataUrl(bytes: Uint8Array, mime: string): string {
  return `data:${mime};base64,${bytesToB64(bytes)}`;
}

// -- local photo sanitizing -------------------------------------------------

/** Longest edge of an outgoing photo, matching the native client. */
export const PHOTO_MAX_DIMENSION = 2048;
/** JPEG quality for opaque photos. */
export const PHOTO_JPEG_QUALITY = 82;
/** Stage 2D: longest edge of the encrypted preview thumbnail. */
export const PREVIEW_MAX_DIMENSION = 320;
/** Stage 2D: JPEG quality of the preview (tens of kilobytes). */
export const PREVIEW_JPEG_QUALITY = 70;

export interface SanitizedImageResult {
  bytes: Uint8Array;
  mime: string;
  width: number;
  height: number;
  originalSize: number;
  sanitizedSize: number;
  strippedMetadata: boolean;
  animated: boolean;
}

function readSanitized(value: SanitizedImageJs): SanitizedImageResult {
  try {
    return {
      bytes: value.bytes,
      mime: value.mime,
      width: value.width,
      height: value.height,
      originalSize: value.originalSize,
      sanitizedSize: value.sanitizedSize,
      strippedMetadata: value.strippedMetadata,
      animated: value.animated,
    };
  } finally {
    value.free();
  }
}

/**
 * Strip EXIF/GPS/XMP/IPTC and re-encode a photo before it is encrypted.
 * Returns `null` for anything the sanitizer cannot decode, so the caller can
 * safely fall back to relaying the original bytes (documents, HEIC, …).
 */
export async function sanitizePhoto(bytes: Uint8Array): Promise<SanitizedImageResult | null> {
  await initCrypto();
  try {
    return readSanitized(sanitize_image(bytes, PHOTO_MAX_DIMENSION, PHOTO_JPEG_QUALITY, false));
  } catch (error) {
    diag.warn("media", "photo sanitize skipped", {
      error: error instanceof Error ? error.message : String(error),
    });
    return null;
  }
}

/** Sanitize an avatar into a JPEG no larger than 512 px / 120 KiB. */
export async function sanitizeAvatarPhoto(bytes: Uint8Array): Promise<SanitizedImageResult | null> {
  await initCrypto();
  try {
    return readSanitized(sanitize_avatar(bytes));
  } catch (error) {
    diag.warn("media", "avatar sanitize skipped", {
      error: error instanceof Error ? error.message : String(error),
    });
    return null;
  }
}

/** Stage 2D: a ≈320 px JPEG thumbnail for the encrypted preview blob. */
export async function sanitizePreview(bytes: Uint8Array): Promise<SanitizedImageResult | null> {
  await initCrypto();
  try {
    const result = readSanitized(
      sanitize_image(bytes, PREVIEW_MAX_DIMENSION, PREVIEW_JPEG_QUALITY, true),
    );
    // A still preview cannot represent an animation; skip rather than show a
    // misleading frame.
    return result.animated ? null : result;
  } catch (error) {
    diag.warn("media", "preview sanitize skipped", {
      error: error instanceof Error ? error.message : String(error),
    });
    return null;
  }
}
