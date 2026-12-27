// Self-hosted node identity: signature verification, the `svyaz-node://setup`
// link parser and the trust-on-first-use pin.
//
// The server answers `GET /api/node/info` with an Ed25519 signature over the
// canonical `svyaz-node-info-v1` payload (see
// `crates/shared/src/lib.rs::NodeInfoResponse::signing_payload`). This module
// reproduces that payload byte for byte, checks the signature with Rust or WebCrypto,
// recomputes `node_id`/`fingerprint` from `public_key` and only then lets the
// UI pin the node. Because it is plain TypeScript it runs unchanged in the
// Tauri WebView, in the PWA and in the Node test runner.
//
// The one-time setup token never leaves this module's return values: it is not
// logged, not persisted and never included in an error message.

/** Domain separator of the node commitment (must match `crates/server/src/node.rs`). */
const NODE_ID_DOMAIN = "svyaz-node-id-v1";
/** Readable prefix of every node id. */
const NODE_ID_PREFIX = "svyaz1";
/** Full node id: prefix + 26 lowercase base32 characters. */
const NODE_ID_RE = /^svyaz1[a-z2-7]{26}$/;
/** Accepted clock difference between this device and the node. */
export const NODE_CLOCK_SKEW_MS = 10 * 60 * 1000;
/** Deep-link schemes accepted on input (`svyaz-node` is the current one). */
const SETUP_LINK_SCHEMES = ["svyaz-node", "svyaz", "messeger"];
/** localStorage key of the pinned node. */
export function bridgePath(pathname: string): string {
  return pathname.match(/^\/bridge\/svyaz1[a-z2-7]{26}(?=\/|$)/)?.[0] ?? "";
}

export const pageBridge = typeof location === "undefined" ? "" : bridgePath(location.pathname);
export const PINNED_NODE_KEY = "svyaz-node-pinned" + pageBridge;

export function socketUrl(base: string): string {
  const address = parseNodeAddress(base);
  if (!address) throw new Error("Проверьте адрес узла. Для публичного узла требуется HTTPS.");
  const root = address.replace(/^http/, "ws");
  return `${root}/ws`;
}

export function inviteNodeAddress(raw: string): string | null {
  try {
    const url = new URL(raw);
    if (SETUP_LINK_SCHEMES.includes(url.protocol.slice(0, -1)) && url.host === "invite") {
      return parseNodeAddress(url.searchParams.get("url") ?? "");
    }
    const prefix = bridgePath(url.pathname);
    if (prefix && url.pathname.startsWith(`${prefix}/invite/`)) {
      return parseNodeAddress(raw.split("/invite/")[0]);
    }
  } catch { /* bare invite code */ }
  return null;
}

import type { Branding, LegalSummary, PublicPolicies } from "./pack";

export type RegistrationMode = "invite_only" | "open" | "closed";

interface NodeProfile {
  branding?: Branding;
  policies?: PublicPolicies;
  legal?: LegalSummary;
}

/** The public legal summary from the signed node profile; malformed input is dropped. */
function readLegalSummary(raw: unknown): LegalSummary | undefined {
  if (!isRecord(raw)) return undefined;
  if (typeof raw.version !== "number" || !Number.isFinite(raw.version) || raw.version < 0) return undefined;
  if (typeof raw.require_acceptance !== "boolean") return undefined;
  if (typeof raw.has_terms !== "boolean" || typeof raw.has_privacy !== "boolean") return undefined;
  if (typeof raw.contact !== "string") return undefined;
  return {
    version: Math.trunc(raw.version),
    require_acceptance: raw.require_acceptance,
    has_terms: raw.has_terms,
    has_privacy: raw.has_privacy,
    ...(raw.has_processing === true ? { has_processing: true } : {}),
    contact: raw.contact,
  };
}

function readProfile(raw: unknown): NodeProfile {
  if (!isRecord(raw) || !isRecord(raw.branding) || !isRecord(raw.policies)) return {};
  const { branding, policies } = raw;
  if (!["display_name", "description", "rules_markdown", "accent_color", "logo_url", "support_url", "support_label"]
        .every(key => typeof branding[key] === "string") ||
      (branding.logo_url !== "" && branding.logo_url !== "/api/node/logo") ||
      (branding.support_url !== "" && !/^https:\/\//.test(String(branding.support_url))) ||
      typeof policies.guest_calls_enabled !== "boolean" || typeof policies.max_upload_mb !== "number" ||
      !["open", "invite_only", "closed"].includes(String(policies.registration_mode)) ||
      !["open", "allowlist", "blocklist", "disabled"].includes(String(policies.federation_policy))) return {};
  const legal = readLegalSummary(raw.legal);
  return { branding, policies, ...(legal ? { legal } : {}) } as unknown as NodeProfile;
}

export interface NodeCapabilities {
  sfu: boolean;
  turn: boolean;
  quic: boolean;
  announcements: boolean;
}

/** The signed part of `GET /api/node/info`, already normalised. */
export interface NodeInfo extends NodeProfile {
  profile_signature?: string;
  node_id: string;
  public_key: string;
  fingerprint: string;
  node_name: string;
  version: string;
  registration_mode: RegistrationMode;
  federation_mode: string;
  capabilities: NodeCapabilities;
  setup_required: boolean;
  timestamp: number;
  signature: string;
}

/** A decoded `svyaz-node://setup?url=…&node_id=…&token=…` link. */
export interface SetupLink {
  /** Local provenance only; never parsed from or encoded into a URL. */
  fromSsh?: boolean;
  url: string;
  nodeId: string;
  token: string;
}

/** The locally trusted node (TOFU). */
export interface PinnedNode extends NodeProfile {
  url: string;
  nodeId: string;
  publicKey: string;
  fingerprint: string;
  nodeName: string;
  capabilities: NodeCapabilities;
  registrationMode: RegistrationMode;
  pinnedAt: number;
}

/** Minimal storage surface shared by `localStorage` and the unit tests. */
export interface PinStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export type NodeSetupCode =
  | "bad_response"
  | "bad_key"
  | "bad_signature"
  | "node_id_mismatch"
  | "fingerprint_mismatch"
  | "clock_skew"
  | "network"
  | "http"
  | "unsupported";

/** A verification failure with a stable code the UI/tests can switch on. */
export class NodeSetupError extends Error {
  readonly code: NodeSetupCode;

  constructor(code: NodeSetupCode, message: string) {
    super(message);
    this.name = "NodeSetupError";
    this.code = code;
  }
}

// -- BLAKE3 (single chunk) ---------------------------------------------------
//
// The node commitment hashes exactly 48 bytes (domain separator + public key),
// so only one chunk of at most 16 blocks is ever needed. Keeping the hash here
// avoids pulling the WASM crypto module into the native bundle just to check a
// 32-byte commitment.

const BLAKE3_IV = [
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];
const BLAKE3_PERMUTATION = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
const BLAKE3_CHUNK_START = 1;
const BLAKE3_CHUNK_END = 2;
const BLAKE3_ROOT = 8;

function rotr(value: number, bits: number): number {
  return (value >>> bits) | (value << (32 - bits));
}

function blake3G(
  state: Uint32Array,
  a: number,
  b: number,
  c: number,
  d: number,
  mx: number,
  my: number,
): void {
  state[a] = (state[a] + state[b] + mx) >>> 0;
  state[d] = rotr(state[d] ^ state[a], 16);
  state[c] = (state[c] + state[d]) >>> 0;
  state[b] = rotr(state[b] ^ state[c], 12);
  state[a] = (state[a] + state[b] + my) >>> 0;
  state[d] = rotr(state[d] ^ state[a], 8);
  state[c] = (state[c] + state[d]) >>> 0;
  state[b] = rotr(state[b] ^ state[c], 7);
}

function blake3Compress(
  cv: Uint32Array,
  block: Uint32Array,
  counter: number,
  blockLen: number,
  flags: number,
): Uint32Array {
  const state = new Uint32Array(16);
  for (let i = 0; i < 8; i += 1) state[i] = cv[i];
  state[8] = BLAKE3_IV[0];
  state[9] = BLAKE3_IV[1];
  state[10] = BLAKE3_IV[2];
  state[11] = BLAKE3_IV[3];
  state[12] = counter >>> 0;
  state[13] = Math.floor(counter / 0x1_0000_0000) >>> 0;
  state[14] = blockLen >>> 0;
  state[15] = flags >>> 0;
  let message = Uint32Array.from(block);
  for (let round = 0; round < 7; round += 1) {
    blake3G(state, 0, 4, 8, 12, message[0], message[1]);
    blake3G(state, 1, 5, 9, 13, message[2], message[3]);
    blake3G(state, 2, 6, 10, 14, message[4], message[5]);
    blake3G(state, 3, 7, 11, 15, message[6], message[7]);
    blake3G(state, 0, 5, 10, 15, message[8], message[9]);
    blake3G(state, 1, 6, 11, 12, message[10], message[11]);
    blake3G(state, 2, 7, 8, 13, message[12], message[13]);
    blake3G(state, 3, 4, 9, 14, message[14], message[15]);
    if (round < 6) {
      const permuted = new Uint32Array(16);
      for (let i = 0; i < 16; i += 1) permuted[i] = message[BLAKE3_PERMUTATION[i]];
      message = permuted;
    }
  }
  const out = new Uint32Array(16);
  for (let i = 0; i < 8; i += 1) {
    out[i] = (state[i] ^ state[i + 8]) >>> 0;
    out[i + 8] = (state[i + 8] ^ cv[i]) >>> 0;
  }
  return out;
}

function hex32(words: Uint32Array, count: number): string {
  let out = "";
  for (let i = 0; i < count; i += 1) {
    // BLAKE3 serialises each output word little-endian (the reference
    // implementation writes bytes, not word values).
    const word = words[i];
    for (let shift = 0; shift < 32; shift += 8) {
      out += ((word >>> shift) & 0xff).toString(16).padStart(2, "0");
    }
  }
  return out;
}

/** BLAKE3-256 of a single chunk (input up to 1024 bytes). */
export function blake3Hex(input: Uint8Array): string {
  if (input.length > 1024) {
    throw new Error("blake3: только однократные чанки (≤1024 байт)");
  }
  const blocks = Math.max(1, Math.ceil(input.length / 64));
  let cv = Uint32Array.from(BLAKE3_IV);
  for (let index = 0; index < blocks; index += 1) {
    const start = index * 64;
    const length = Math.min(64, input.length - start);
    const words = new Uint32Array(16);
    for (let i = 0; i < length; i += 1) {
      words[i >> 2] |= input[start + i] << ((i & 3) * 8);
    }
    const flags =
      (index === 0 ? BLAKE3_CHUNK_START : 0) |
      (index === blocks - 1 ? BLAKE3_CHUNK_END : 0);
    if (index === blocks - 1) {
      return hex32(blake3Compress(cv, words, 0, length, flags | BLAKE3_ROOT), 8);
    }
    cv = blake3Compress(cv, words, 0, length, flags).slice(0, 8);
  }
  throw new Error("blake3: пустой ввод");
}

// -- base32/base64 ----------------------------------------------------------

const BASE32_ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

/** RFC 4648 base32 without padding, lowercase. */
export function base32Lower(bytes: Uint8Array): string {
  let out = "";
  let buffer = 0;
  let bits = 0;
  for (const byte of bytes) {
    buffer = (buffer << 8) | byte;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out += BASE32_ALPHABET[(buffer >> bits) & 0x1f];
    }
  }
  if (bits > 0) out += BASE32_ALPHABET[(buffer << (5 - bits)) & 0x1f];
  return out;
}

function base64ToBytes(value: string): Uint8Array | null {
  const clean = value.trim();
  if (!clean || clean.length % 4 !== 0) return null;
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(clean)) return null;
  try {
    const binary = atob(clean);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

function utf8(value: string): Uint8Array {
  return new TextEncoder().encode(value);
}

// -- node commitment --------------------------------------------------------

function nodeCommitment(publicKey: Uint8Array): Uint8Array {
  const domain = utf8(NODE_ID_DOMAIN);
  const input = new Uint8Array(domain.length + publicKey.length);
  input.set(domain, 0);
  input.set(publicKey, domain.length);
  const digest = blake3Hex(input);
  const out = new Uint8Array(32);
  for (let i = 0; i < 32; i += 1) out[i] = Number.parseInt(digest.slice(i * 2, i * 2 + 2), 16);
  return out;
}

/** `svyaz1` + lowercase base32 of the first 16 commitment bytes. */
export function nodeIdForPublicKey(publicKey: Uint8Array): string {
  return NODE_ID_PREFIX + base32Lower(nodeCommitment(publicKey).slice(0, 16));
}

/** `A1B2-C3D4`: uppercase hex of the first four commitment bytes. */
export function fingerprintForPublicKey(publicKey: Uint8Array): string {
  let hex = "";
  for (const byte of nodeCommitment(publicKey).slice(0, 4)) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return `${hex.slice(0, 4)}-${hex.slice(4, 8)}`.toUpperCase();
}

// -- signed payload ---------------------------------------------------------

/** Enabled capabilities in the fixed alphabetical order the node signs. */
export function capabilityNames(capabilities: NodeCapabilities): string[] {
  const names: string[] = [];
  if (capabilities.announcements) names.push("announcements");
  if (capabilities.quic) names.push("quic");
  if (capabilities.sfu) names.push("sfu");
  if (capabilities.turn) names.push("turn");
  return names;
}

/** Canonical bytes signed by the node (field order is protocol). */
export function signingPayload(info: NodeInfo): string {
  return [
    "svyaz-node-info-v1",
    info.node_id,
    info.public_key,
    info.node_name,
    info.version,
    info.registration_mode,
    info.federation_mode,
    capabilityNames(info.capabilities).join(","),
    info.setup_required ? "1" : "0",
    String(info.timestamp),
  ].join("\n");
}

// -- verification -----------------------------------------------------------

/**
 * WebCrypto's `BufferSource` is typed against a plain `ArrayBuffer`, while a
 * `Uint8Array` view may in theory point at a `SharedArrayBuffer`. Copying the
 * few bytes involved gives the type checker a real `ArrayBuffer` and is
 * negligible next to the signature check.
 */
function asBuffer(bytes: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(bytes.length);
  copy.set(bytes);
  return copy.buffer;
}

async function verifyEd25519(
  publicKey: Uint8Array,
  signature: Uint8Array,
  payload: Uint8Array,
): Promise<boolean> {
  // Android WebView versions differ in WebCrypto Ed25519 support.
  if (nativeShell()) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<boolean>("verify_node_signature", {
      publicKey: Array.from(publicKey), signature: Array.from(signature), payload: Array.from(payload),
    });
  }
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) {
    throw new NodeSetupError(
      "unsupported",
      "Это устройство не умеет проверять подпись узла (нет WebCrypto).",
    );
  }
  let key: CryptoKey;
  try {
    key = await subtle.importKey("raw", asBuffer(publicKey), { name: "Ed25519" }, false, [
      "verify",
    ]);
  } catch {
    throw new NodeSetupError(
      "unsupported",
      "Это устройство не поддерживает Ed25519. Обновите браузер или приложение.",
    );
  }
  try {
    return await subtle.verify(
      { name: "Ed25519" },
      key,
      asBuffer(signature),
      asBuffer(payload),
    );
  } catch {
    return false;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function readCapabilities(raw: unknown): NodeCapabilities {
  if (!isRecord(raw)) {
    throw new NodeSetupError("bad_response", "Узел вернул некорректный список возможностей.");
  }
  return {
    sfu: raw.sfu === true,
    turn: raw.turn === true,
    quic: raw.quic === true,
    announcements: raw.announcements === true,
  };
}

/** Validate the response shape before anything is hashed or verified. */
export function normalizeNodeInfo(raw: unknown): NodeInfo {
  if (!isRecord(raw)) {
    throw new NodeSetupError("bad_response", "Узел вернул некорректный ответ.");
  }
  const text = (key: string): string => {
    const value = raw[key];
    if (typeof value !== "string" || !value.trim()) {
      throw new NodeSetupError("bad_response", "Узел вернул неполный ответ.");
    }
    return value;
  };
  const timestamp = raw.timestamp;
  if (typeof timestamp !== "number" || !Number.isFinite(timestamp)) {
    throw new NodeSetupError("bad_response", "Узел вернул некорректное время ответа.");
  }
  const mode = raw.registration_mode === "open" || raw.registration_mode === "closed" ? raw.registration_mode : "invite_only";
  return {
    ...readProfile(raw),
    ...(typeof raw.profile_signature === "string" ? {profile_signature: raw.profile_signature} : {}),
    node_id: text("node_id"),
    public_key: text("public_key"),
    fingerprint: text("fingerprint"),
    node_name: text("node_name"),
    version: text("version"),
    registration_mode: mode,
    federation_mode: typeof raw.federation_mode === "string" ? raw.federation_mode : "off",
    capabilities: readCapabilities(raw.capabilities),
    setup_required: raw.setup_required === true,
    timestamp,
    signature: text("signature"),
  };
}

/**
 * Verify a node-info answer and return it.
 *
 * Order matters: the key is decoded, the id and fingerprint are recomputed
 * from it (an unsigned `node_id` is never trusted), then the signature over the
 * canonical payload is checked, and only then the timestamp is compared with
 * this device's clock. Every failure is a {@link NodeSetupError}; the caller
 * must block the connection until the user explicitly trusts a changed key.
 */
export async function verifyNodeInfo(
  info: NodeInfo,
  options: { now?: number } = {},
): Promise<NodeInfo> {
  const publicKey = base64ToBytes(info.public_key);
  if (!publicKey || publicKey.length !== 32) {
    throw new NodeSetupError("bad_key", "Узел вернул некорректный публичный ключ.");
  }
  const signature = base64ToBytes(info.signature);
  if (!signature || signature.length !== 64) {
    throw new NodeSetupError("bad_signature", "Узел вернул некорректную подпись.");
  }
  if (!NODE_ID_RE.test(info.node_id)) {
    throw new NodeSetupError("node_id_mismatch", "Узел вернул некорректный идентификатор.");
  }
  if (nodeIdForPublicKey(publicKey) !== info.node_id) {
    throw new NodeSetupError(
      "node_id_mismatch",
      "Идентификатор узла не соответствует его ключу. Подключение заблокировано.",
    );
  }
  if (fingerprintForPublicKey(publicKey) !== info.fingerprint.toUpperCase()) {
    throw new NodeSetupError(
      "fingerprint_mismatch",
      "Отпечаток узла не соответствует его ключу. Подключение заблокировано.",
    );
  }
  const payload = utf8(signingPayload(info));
  if (!(await verifyEd25519(publicKey, signature, payload))) {
    throw new NodeSetupError(
      "bad_signature",
      "Подпись узла недействительна: ответ подменён или повреждён.",
    );
  }
  if (info.branding || info.policies || info.profile_signature) {
    const proof = base64ToBytes(info.profile_signature ?? "");
    const sorted = (value: object) => JSON.stringify(value, Object.keys(value).sort());
    // Stage 6 nodes sign a fourth component: the legal summary. Nodes without
    // documents still publish it (version 0), so a 3-part payload only verifies
    // for an older server that never sent `legal` at all.
    const payload = [
      "svyaz-node-profile-v1", info.signature, info.policies && sorted(info.policies),
      info.branding && sorted(info.branding),
      ...(info.legal ? [sorted(info.legal)] : []),
    ].join("\n");
    if (!info.policies || !info.branding || !proof || proof.length !== 64 ||
        !(await verifyEd25519(publicKey, proof, utf8(payload)))) {
      throw new NodeSetupError("bad_signature", "Подпись настроек узла недействительна.");
    }
  }
  const now = options.now ?? Date.now();
  if (Math.abs(now - info.timestamp) > NODE_CLOCK_SKEW_MS) {
    throw new NodeSetupError(
      "clock_skew",
      "Время на устройстве и на узле расходится больше чем на 10 минут. " +
        "Проверьте часы и повторите подключение.",
    );
  }
  return { ...info, fingerprint: info.fingerprint.toUpperCase() };
}

function nativeShell(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Fixed public endpoints only. Native requests never cross the WebView's mixed-content boundary. */
export async function nodeDocument(base: string, document: "info" | "legal", timeoutMs: number): Promise<Response> {
  const url = parseNodeAddress(base);
  if (!url) throw new NodeSetupError("bad_response", "Проверьте адрес. Для публичного узла требуется HTTPS.");
  try {
    if (nativeShell()) {
      const { invoke } = await import("@tauri-apps/api/core");
      const [status, body] = await invoke<[number, string]>("fetch_node_document", { url, document, timeoutMs });
      return new Response(body || null, { status });
    }
    return await fetch(`${url}/api/node/${document}`, {
      cache: "no-store", redirect: "error", credentials: "omit",
      headers: { Accept: "application/json" }, signal: AbortSignal.timeout(timeoutMs),
    });
  } catch {
    throw new NodeSetupError("network", isLocalOrPrivateHost(new URL(url).hostname)
      ? "Узел недоступен. Проверьте, что телефон и ПК в одном Wi-Fi, VPN отключён и порт 8088 на ПК открыт."
      : "Узел недоступен. Проверьте адрес и подключение к интернету.");
  }
}

/** Fetch, normalise and verify `GET <base>/api/node/info`. */
export async function fetchNodeInfo(
  baseUrl: string,
  options: { timeoutMs?: number; now?: number } = {},
): Promise<NodeInfo> {
  const response = await nodeDocument(baseUrl, "info", options.timeoutMs ?? 10_000);
  if (!response.ok) {
    throw new NodeSetupError(
      "http",
      response.status === 404
        ? "По этому адресу нет узла «Связь» (нет /api/node/info)."
        : `Узел ответил ошибкой ${response.status}.`,
    );
  }
  let raw: unknown;
  try {
    raw = await response.json();
  } catch {
    throw new NodeSetupError("bad_response", "Узел вернул не JSON.");
  }
  return verifyNodeInfoPayload(parseNodeAddress(baseUrl)!, raw, { now: options.now });
}

/**
 * Normalise and verify a raw `/api/node/info` JSON answer obtained through the
 * server-side migration proxy. Verification stays client-side: the proxy only
 * applies URL/SSRF rules and returns the JSON untouched.
 */
export async function verifyNodeInfoPayload(
  baseUrl: string,
  raw: unknown,
  options: { now?: number } = {},
): Promise<NodeInfo> {
  const base = baseUrl.trim().replace(/\/+$/, "");
  const info = normalizeNodeInfo(raw);
  let pathname = "";
  try {
    pathname = new URL(base).pathname;
  } catch {
    throw new NodeSetupError("bad_response", "Некорректный адрес узла.");
  }
  const expected = bridgePath(pathname);
  if (expected && expected !== `/bridge/${info.node_id}`) {
    throw new NodeSetupError("node_id_mismatch", "Идентификатор домашнего узла не совпадает с адресом моста.");
  }
  return verifyNodeInfo(info, { now: options.now ?? Date.now() });
}

// -- setup link / address parsing ------------------------------------------

/** Rebuild the canonical setup link from its parts (used by the PWA hand-off). */
export function buildSetupLink(link: SetupLink): string {
  const params = new URLSearchParams({
    url: link.url,
    node_id: link.nodeId,
    token: link.token,
  });
  return `svyaz-node://setup?${params.toString()}`;
}

function stripWrapping(raw: string): string {
  return raw
    .trim()
    .replace(/^[<"']+/, "")
    .replace(/[>"']+$/, "")
    .trim();
}

/** Keep in sync with client-core/node_url.rs. Check before WHATWG expands short/octal IPv4. */
export function isLocalOrPrivateHost(host: string): boolean {
  if (host === "::1" || host === "[::1]" || /^localhost$/i.test(host)) return true;
  if (host.length <= 253 && /\.local$/i.test(host)) {
    return host.split(".").every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(label));
  }
  const parts = host.split(".");
  if (parts.length !== 4 || !parts.every(part => /^(0|[1-9]\d{0,2})$/.test(part) && Number(part) <= 255)) return false;
  const [a, b] = parts.map(Number);
  return a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) || (a === 169 && b === 254);
}

export function localHttpRetry(base: string): string | null {
  const address = parseNodeAddress(base);
  if (!address?.startsWith("https://")) return null;
  const url = new URL(address);
  if (!isLocalOrPrivateHost(url.hostname)) return null;
  return parseNodeAddress(`${url.host}${url.pathname}`);
}

/** Normalised `scheme://host[:port][/path]` without credentials or hash. */
export function parseNodeAddress(raw: string): string | null {
  const text = stripWrapping(raw);
  if (!text || /[\s\\?#\x00-\x1f]/.test(text)) return null;
  const explicit = /^https?:\/\//i.test(text);
  const rest = text.replace(/^https?:\/\//i, "").replace(/^::1(?=\/|$)/, "[::1]");
  const authority = rest.split("/")[0];
  const match = /^(\[[^\]]+\]|[^:@%]+)(?::(\d+))?$/.exec(authority);
  if (!match || (match[2] && Number(match[2]) === 0)) return null;
  const local = isLocalOrPrivateHost(match[1]);
  const candidate = explicit ? text : `${local ? "http" : "https"}://${rest}`;
  let url: URL;
  try {
    url = new URL(candidate);
  } catch {
    return null;
  }
  if (!url.hostname || url.username || url.password || local !== isLocalOrPrivateHost(url.hostname)) return null;
  if (url.protocol === "http:" && !local) return null;
  if (!explicit && local && !match[2]) url.port = "8088";
  const path = url.pathname.replace(/\/+$/, "");
  if (path.startsWith("/bridge/") && bridgePath(path) !== path) return null;
  return `${url.origin}${path === "/" ? "" : path}`;
}

/**
 * Decode a first-run setup link. Returns `null` for anything that is not one:
 * the caller then tries {@link parseNodeAddress}. The token is validated but
 * never logged.
 */
export function parseSetupLink(raw: string): SetupLink | null {
  const text = stripWrapping(raw);
  if (!/^[a-z][a-z0-9+.-]*:\/\/setup\?[^#\s]+$/i.test(text) || text.length > 4096) return null;
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    return null;
  }
  const scheme = url.protocol.replace(/:$/, "").toLowerCase();
  if (!SETUP_LINK_SCHEMES.includes(scheme)) return null;
  if (url.host.toLowerCase() !== "setup" || url.username || url.password) return null;
  if (url.searchParams.size !== 3) return null;
  const target = url.searchParams.get("url")?.trim() ?? "";
  const nodeId = url.searchParams.get("node_id")?.trim() ?? "";
  const token = url.searchParams.get("token") ?? "";
  if (!target || !nodeId || !token) return null;
  if (!NODE_ID_RE.test(nodeId)) return null;
  if (!/^[A-Za-z0-9._~-]{8,256}$/.test(token)) return null;
  const normalized = parseNodeAddress(target);
  if (!normalized) return null;
  return { url: normalized, nodeId, token };
}

// -- trust on first use -----------------------------------------------------

/** Browser storage, or `null` when localStorage is unavailable. */
export function localStoragePinStorage(): PinStorage | null {
  try {
    return typeof window !== "undefined" ? window.localStorage : null;
  } catch {
    return null;
  }
}

export function loadPinnedNode(storage: PinStorage | null): PinnedNode | null {
  if (!storage) return null;
  let raw: unknown;
  try {
    const text = storage.getItem(PINNED_NODE_KEY);
    if (!text) return null;
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isRecord(raw)) return null;
  if (
    typeof raw.url !== "string" || !parseNodeAddress(raw.url) ||
    typeof raw.nodeId !== "string" ||
    typeof raw.publicKey !== "string" ||
    typeof raw.fingerprint !== "string" ||
    typeof raw.nodeName !== "string" ||
    typeof raw.pinnedAt !== "number"
  ) {
    return null;
  }
  return {
    url: raw.url,
    nodeId: raw.nodeId,
    publicKey: raw.publicKey,
    fingerprint: raw.fingerprint,
    nodeName: raw.nodeName,
    capabilities: readCapabilities(raw.capabilities),
    registrationMode: raw.registrationMode === "open" || raw.registrationMode === "closed" ? raw.registrationMode : "invite_only",
    ...readProfile(raw),
    pinnedAt: raw.pinnedAt,
  };
}

export function savePinnedNode(storage: PinStorage | null, node: PinnedNode): void {
  if (!storage) return;
  try {
    storage.setItem(PINNED_NODE_KEY, JSON.stringify(node));
  } catch {
    /* private mode / quota: the connection still works for this session */
  }
}

export function clearPinnedNode(storage: PinStorage | null): void {
  if (!storage) return;
  try {
    storage.removeItem(PINNED_NODE_KEY);
  } catch {
    /* ignore */
  }
}

/** Build the pin that should be stored for a just-verified node. */
export function pinnedFromInfo(url: string, info: NodeInfo, now = Date.now()): PinnedNode {
  return {
    url,
    nodeId: info.node_id,
    publicKey: info.public_key,
    fingerprint: info.fingerprint,
    nodeName: info.node_name,
    capabilities: info.capabilities,
    registrationMode: info.registration_mode,
    ...readProfile(info),
    pinnedAt: now,
  };
}

/**
 * Relations between a verified node and the stored pin:
 * * `first` — nothing pinned yet (or a genuinely different node): show the
 *   name and fingerprint for confirmation;
 * * `match` — same key, safe to connect (the address may have moved);
 * * `changed` — the same node (same id, or the same address) presents another
 *   key; block until the user explicitly trusts the new key.
 */
export type PinRelation = "first" | "match" | "changed";

export function checkPinnedNode(
  pinned: PinnedNode | null,
  info: NodeInfo,
  url = "",
): PinRelation {
  if (!pinned) return "first";
  if (pinned.publicKey === info.public_key && pinned.nodeId === info.node_id) return "match";
  // A different key is only alarming for the node the user already chose. A
  // second, unrelated node is a normal first contact (the pin is per device,
  // not per node), so it must not show the red key-change warning.
  const sameAddress = url !== "" && parseNodeAddress(pinned.url) === parseNodeAddress(url);
  if (pinned.nodeId === info.node_id || sameAddress) return "changed";
  return "first";
}

// -- setup claim errors -----------------------------------------------------

export interface ClaimFailure {
  status?: number;
  code?: string;
  message?: string;
}

export interface ClaimProblem {
  message: string;
  /** `login` means the node already has an administrator: go back to login. */
  action: "login" | "stay";
}

function asFailure(error: unknown): ClaimFailure {
  if (isRecord(error)) {
    return {
      status: typeof error.status === "number" ? error.status : undefined,
      code: typeof error.code === "string" ? error.code : undefined,
      message: typeof error.message === "string" ? error.message : undefined,
    };
  }
  return { message: error instanceof Error ? error.message : String(error ?? "") };
}

/** Russian explanation of a `POST /api/setup/claim` failure. */
export function claimProblem(error: unknown): ClaimProblem {
  const failure = asFailure(error);
  const status = failure.status ?? 0;
  if (status === 409) {
    return {
      message:
        "Узел уже настроен: администратор создан. Войдите с существующим аккаунтом.",
      action: "login",
    };
  }
  if (status === 410) {
    return {
      message:
        "Ссылка настройки уже использована. На сервере выполните " +
        "svyaz-server --print-setup и отсканируйте новую ссылку.",
      action: "stay",
    };
  }
  if (status === 403) {
    return {
      message:
        "Ссылка настройки недействительна или истекла. На сервере выполните " +
        "svyaz-server --print-setup и отсканируйте новую ссылку.",
      action: "stay",
    };
  }
  if (status === 429) {
    return {
      message: failure.message || "Слишком много попыток. Подождите и повторите.",
      action: "stay",
    };
  }
  if (status === 0) {
    return {
      message: failure.message || "Нет связи с узлом. Проверьте адрес и сеть.",
      action: "stay",
    };
  }
  return {
    message: failure.message || "Не удалось создать администратора.",
    action: "stay",
  };
}

/** Human label of a node capability. */
export function capabilityLabel(name: string): string {
  switch (name) {
    case "sfu":
      return "Групповые звонки";
    case "turn":
      return "Звонки через NAT";
    case "quic":
      return "Быстрый транспорт";
    case "announcements":
      return "Объявления узла";
    default:
      return name;
  }
}
