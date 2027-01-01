/* tslint:disable */
/* eslint-disable */

/**
 * Media blob + its one-time key material, as raw bytes for the JS encoder.
 */
export class EncryptedMedia {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    readonly ciphertext: Uint8Array;
    readonly key_b64: string;
    readonly nonce_b64: string;
}

export class RatchetVault {
    free(): void;
    [Symbol.dispose](): void;
    constructor(scope: string, password: string, salt: Uint8Array | number[]);
    open_local(revision: bigint, raw: string): string;
    seal_local(revision: bigint, value: string): string;
    /**
     * The caller commits this candidate only if its revision and writer fence still match.
     */
    step(sealed: string, revision: bigint, request: string, now: bigint): string;
}

/**
 * Result of one sanitize run, exposed field-by-field so the browser never has
 * to base64-encode a multi-megabyte photo just to move it back into WASM.
 */
export class SanitizedImageJs {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    readonly animated: boolean;
    readonly bytes: Uint8Array;
    readonly height: number;
    readonly mime: string;
    readonly originalSize: number;
    readonly sanitizedSize: number;
    readonly strippedMetadata: boolean;
    readonly width: number;
}

export function blake3_hex(bytes: Uint8Array | number[]): string;

/**
 * Uploadable byte ranges; the first one carries the container header.
 */
export function chunk_frame_ranges_json(container: Uint8Array | number[]): string;

export function decrypt_account_snapshot_json(file: string, password: string): string;

export function decrypt_account_snapshot_with_recovery_json(file: string, recovery_key: string): string;

export function decrypt_media_bytes(ciphertext: Uint8Array | number[], key_b64: string, nonce_b64: string): Uint8Array;

/**
 * Decrypt an envelope addressed to this device. Returns the payload JSON.
 * Missing device keys throw `no_wrapped_key: <message>`. Keep the original
 * message for older clients that look for the Russian hint.
 */
export function decrypt_message_json(secret_b64: string, chat_id: string, me_id: string, device_id: string, envelope_json: string): string;

export function encrypt_account_snapshot_json(password: string, snapshot_json: string): string;

export function encrypt_account_snapshot_with_recovery_json(recovery_key: string, snapshot_json: string): string;

export function encrypt_media_bytes(plaintext: Uint8Array | number[]): EncryptedMedia;

/**
 * Encode a blob as a `SVYZCH01` content-defined container.
 */
export function encrypt_media_chunked_bytes(plaintext: Uint8Array | number[]): EncryptedMedia;

/**
 * Encrypt one message payload for every recipient device.
 * `recipients_json = [{ user_id, device_id, public_key }]`.
 */
export function encrypt_message_json(chat_id: string, payload_json: string, recipients_json: string): string;

export function export_backup_json(password: string, device_id: string, secret_b64: string): string;

/**
 * Stage 4A: backup that also embeds the permanent portable identity root.
 */
export function export_backup_with_root_json(password: string, device_id: string, secret_b64: string, root_secret_b64: string): string;

export function export_sync_bundle_json(passphrase: string, plaintext: string): string;

export function hash_pin_json(pin: string): string;

/**
 * Generate a new X25519 identity. Returns `{ secret_b64, public_b64 }`.
 */
export function identity_generate(): string;

/**
 * Derive the public key from a stored secret (used when restoring a profile).
 */
export function identity_public(secret_b64: string): string;

export function identity_root_fingerprint(public_b64: string): string;

export function identity_root_generate(): string;

export function identity_root_id(public_b64: string): string;

export function identity_root_public(secret_b64: string): string;

/**
 * Sign a migration certificate JSON with the permanent root key. The cert
 * must name the same `identity_pubkey` as the key generated from `secret_b64`.
 */
export function identity_root_sign_migration_cert(secret_b64: string, cert_json: string): string;

export function identity_root_signed_bind(secret_b64: string, username: string, node_id: string, timestamp: number): string;

export function import_backup_json(backup: string, password: string): string;

export function import_sync_bundle_json(bundle: string, passphrase: string): string;

export function is_chunked_media(container: Uint8Array | number[]): boolean;

export function new_recovery_key(): string;

export function open_sealed_history(secret_b64: string, sealed: string): string;

export function public_fingerprint(public_b64: string): string;

export function ratchet_capabilities(key: string, node: string, raw: string, now: bigint, federated: boolean): boolean;

/**
 * Worker startup probe. No key material crosses the JS boundary. A false
 * result disables the new suite, never silently downgrades a protected chat.
 */
export function ratchet_self_test(): boolean;

/**
 * Verify public material against a caller-pinned root. No private state is
 * returned to JavaScript or accepted as part of this strict DTO.
 */
export function ratchet_verify_bundle(root: string, json: string, now_ms: bigint): boolean;

export function recovery_verifier(recovery_key: string): string;

/**
 * Sanitize an avatar: JPEG, at most 512 px, under 120 KiB.
 */
export function sanitize_avatar(bytes: Uint8Array | number[]): SanitizedImageJs;

/**
 * Strip EXIF/GPS/XMP/IPTC, apply EXIF orientation and downscale a photo.
 * Throws a JS error for unsupported or hostile input; callers fall back to
 * sending the original bytes.
 */
export function sanitize_image(bytes: Uint8Array | number[], max_dimension: number, jpeg_quality: number, force_jpeg: boolean): SanitizedImageJs;

/**
 * Seal a strict developer-feedback payload for the pinned developer key.
 * `public_b64` is the raw 32-byte X25519 public key, standard base64 encoded.
 */
export function seal_developer_feedback(public_b64: string, kid: string, payload_json: string): string;

export function seal_history_for_device(public_key_b64: string, plaintext: string): string;

export function sha256_hex(bytes: Uint8Array | number[]): string;

export function unwrap_identity_with_recovery_json(recovery_key: string, wrapped: string): string;

export function verify_migration_cert_json(cert_json: string): void;

export function verify_pin_json(pin: string, salt_b64: string, hash_b64: string): boolean;

export function wrap_identity_for_recovery_json(recovery_key: string, device_id: string, secret_b64: string): string;

export function wrap_identity_for_recovery_with_root_json(recovery_key: string, device_id: string, secret_b64: string, root_secret_b64: string): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_encryptedmedia_free: (a: number, b: number) => void;
    readonly __wbg_ratchetvault_free: (a: number, b: number) => void;
    readonly __wbg_sanitizedimagejs_free: (a: number, b: number) => void;
    readonly blake3_hex: (a: number, b: number) => [number, number];
    readonly chunk_frame_ranges_json: (a: number, b: number) => [number, number, number, number];
    readonly decrypt_account_snapshot_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly decrypt_account_snapshot_with_recovery_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly decrypt_media_bytes: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly decrypt_message_json: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number, j: number) => [number, number, number, number];
    readonly encrypt_account_snapshot_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly encrypt_account_snapshot_with_recovery_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly encrypt_media_bytes: (a: number, b: number) => number;
    readonly encrypt_media_chunked_bytes: (a: number, b: number) => [number, number, number];
    readonly encrypt_message_json: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly encryptedmedia_ciphertext: (a: number) => [number, number];
    readonly encryptedmedia_key_b64: (a: number) => [number, number];
    readonly encryptedmedia_nonce_b64: (a: number) => [number, number];
    readonly export_backup_json: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly export_backup_with_root_json: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number, number, number];
    readonly export_sync_bundle_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly hash_pin_json: (a: number, b: number) => [number, number, number, number];
    readonly identity_generate: () => [number, number];
    readonly identity_public: (a: number, b: number) => [number, number, number, number];
    readonly identity_root_fingerprint: (a: number, b: number) => [number, number];
    readonly identity_root_generate: () => [number, number];
    readonly identity_root_id: (a: number, b: number) => [number, number];
    readonly identity_root_public: (a: number, b: number) => [number, number, number, number];
    readonly identity_root_sign_migration_cert: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly identity_root_signed_bind: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => [number, number, number, number];
    readonly import_backup_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly import_sync_bundle_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly is_chunked_media: (a: number, b: number) => number;
    readonly new_recovery_key: () => [number, number];
    readonly open_sealed_history: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly public_fingerprint: (a: number, b: number) => [number, number];
    readonly ratchet_capabilities: (a: number, b: number, c: number, d: number, e: number, f: number, g: bigint, h: number) => number;
    readonly ratchet_self_test: () => number;
    readonly ratchet_verify_bundle: (a: number, b: number, c: number, d: number, e: bigint) => number;
    readonly ratchetvault_new: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number];
    readonly ratchetvault_open_local: (a: number, b: bigint, c: number, d: number) => [number, number, number, number];
    readonly ratchetvault_seal_local: (a: number, b: bigint, c: number, d: number) => [number, number, number, number];
    readonly ratchetvault_step: (a: number, b: number, c: number, d: bigint, e: number, f: number, g: bigint) => [number, number, number, number];
    readonly recovery_verifier: (a: number, b: number) => [number, number, number, number];
    readonly sanitize_avatar: (a: number, b: number) => [number, number, number];
    readonly sanitize_image: (a: number, b: number, c: number, d: number, e: number) => [number, number, number];
    readonly sanitizedimagejs_animated: (a: number) => number;
    readonly sanitizedimagejs_bytes: (a: number) => [number, number];
    readonly sanitizedimagejs_height: (a: number) => number;
    readonly sanitizedimagejs_mime: (a: number) => [number, number];
    readonly sanitizedimagejs_originalSize: (a: number) => number;
    readonly sanitizedimagejs_sanitizedSize: (a: number) => number;
    readonly sanitizedimagejs_strippedMetadata: (a: number) => number;
    readonly sanitizedimagejs_width: (a: number) => number;
    readonly seal_developer_feedback: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly seal_history_for_device: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly sha256_hex: (a: number, b: number) => [number, number];
    readonly unwrap_identity_with_recovery_json: (a: number, b: number, c: number, d: number) => [number, number, number, number];
    readonly verify_migration_cert_json: (a: number, b: number) => [number, number];
    readonly verify_pin_json: (a: number, b: number, c: number, d: number, e: number, f: number) => number;
    readonly wrap_identity_for_recovery_json: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly wrap_identity_for_recovery_with_root_json: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => [number, number, number, number];
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
