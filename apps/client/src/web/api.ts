/// <reference types="vite/client" />
import { t as tr, locale, serverMessage } from "../i18n.ts";
// Thin same-origin HTTP client for the browser build.
//
// The relay serves both the PWA and `/api/*`, so no CORS handshake is needed in
// production. A dev override (`?server=` or `localStorage.svyaz-node-dev-server`)
// lets `vite` point at a local relay.

import { pageBridge, parseNodeAddress } from "../nodeSetup.ts";
import { apiBase } from "./sessionScope";
import type {
  ChatMemberRole,
  E2eDeviceInfo,
  GroupInviteDto,
  GroupInviteInfo,
  IceConfigResponse,
  MessageView,
  PresenceStatus,
  ReactionDto,
  RecoveryMode,
  ServerInfoResponse,
  UserDto,
  Perk,
} from "../types";
import type { E2eEnvelope } from "./envelope";
import { diag, sanitizeUrl } from "../diagnostics";
import { uploadHttpFailure } from "../uploadHttpFailure";

/** JSON calls that hang (frozen radio, captive portal) fail instead of spinning. */
const REQUEST_TIMEOUT_MS = 20_000;

export interface UploadProgress {
  sent: number;
  total: number;
}

export interface UploadHandle<T> {
  promise: Promise<T>;
  abort: () => void;
}

function failureFromBody(status: number, text: string): ApiFailure {
  const uploadFailure = uploadHttpFailure(status);
  if (uploadFailure) return new ApiFailure(status, uploadFailure.code, uploadFailure.message);
  let code = String(status);
  let message = tr("errorText1514", { v0: status });
  try {
    const body = JSON.parse(text) as { code?: string; message?: string };
    if (body.code) code = body.code;
    if (typeof body.message === "string" && !body.message.includes("<")) message = body.message;
  } catch {
    /* non-JSON error */
  }
  return new ApiFailure(status, code, serverMessage(code, message));
}

export interface ChatDto {
  id: string;
  kind: "direct" | "group" | "saved";
  title: string;
  peer_id: string | null;
  peer_username?: string | null;
  /** Direct chat with a user of another node (stage 2B federation badge). */
  peer_node_id?: string | null;
  peer_node_name?: string | null;
  /** Stage 3A: node that owns a federated group (absent/None = local group). */
  owner_node_id?: string | null;
  owner_node_name?: string | null;
  created_at: number;
  last_message_at: number;
  last_message: string | null;
  /** Sender of the plaintext preview (E2E chats leave it empty). */
  last_message_sender_id?: string | null;
  unread: number;
  role: ChatMemberRole;
  peer_online: boolean;
  /** Tri-state presence; absent on relays older than 0.6.1. */
  peer_presence_status?: PresenceStatus | null;
  peer_last_seen_at: number | null;
  pinned_message_id: string | null;
  avatar_id: string | null;
  avatar_hash: string | null;
  description: string | null;
  last_read_seq: number;
  peer_read_seq: number;
  /** This account's “Очистить историю” boundary from the relay (older relays omit it). */
  cleared_before_seq?: number;
  is_channel?: boolean;
  comments_enabled?: boolean;
  is_official?: boolean;
  /** Stage 2C: `none` | `incoming_request` | `outgoing_request`. */
  request_state?: string;
}

export interface MessageDto {
  id: string;
  chat_id: string;
  sender_id: string;
  seq: number;
  kind: string;
  body: string | null;
  created_at: number;
  media: MediaDto | null;
  e2e: E2eEnvelope | null;
  reply_to_message_id: string | null;
  edited_at: number | null;
  deleted: boolean;
  reactions: ReactionDto[];
  thread_root_id?: string | null;
  comments_count?: number;
  views_count?: number;
}

export interface MediaDto {
  media_id: string;
  kind: string;
  mime: string;
  size_bytes: number;
  sha256: string;
  width: number | null;
  height: number | null;
  duration_ms: number | null;
}

export interface ChatMemberDeviceDto {
  device_id: string;
  device_name: string;
  public_key: string | null;
}

export interface ChatMemberKeyDto extends Perk {
  user_id: string;
  username: string;
  display_name: string;
  public_key: string | null;
  role: ChatMemberRole;
  devices: ChatMemberDeviceDto[];
  avatar_id: string | null;
  avatar_hash: string | null;
}

export interface LoginResponseDto {
  token: string;
  user: UserDto;
  device_id: string;
}

export interface LoginChallengeDto {
  requires_2fa: boolean;
  challenge_token: string;
}

export interface RecoveryResponseDto {
  session: LoginResponseDto;
  wrapped_backup?: string | null;
  identity_backup?: { device_id: string; identity_secret: string } | null;
  server_backup_available: boolean;
  strict: boolean;
}

export interface PushSubscriptionDto {
  endpoint: string;
  p256dh: string;
  auth: string;
}

export interface VapidKeyDto {
  public_key: string;
  enabled: boolean;
}

export interface ChannelViewCount {
  message_id: string;
  views_count: number;
}

export interface ChannelViewsResponse {
  views: ChannelViewCount[];
}

/** Error text the UI can show verbatim (matches the native `EngineError`). */
export class ApiFailure extends Error {
  readonly status: number;
  readonly code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

export function isApiFailure(value: unknown): value is ApiFailure {
  return value instanceof ApiFailure;
}

export function resolveBaseUrl(): string {
  const base = parseNodeAddress(apiBase(window, pageBridge, import.meta.env.DEV));
  if (!base) throw new Error(tr("GuestCall543"));
  return base;
}

export class Api {
  readonly base = resolveBaseUrl();
  token: string | null = null;

  private headers(extra?: HeadersInit): Headers {
    const headers = new Headers(extra);
    headers.set('Accept-Language', locale());
    if (this.token) headers.set("Authorization", `Bearer ${this.token}`);
    return headers;
  }

  async json<T>(path: string, init: RequestInit = {}): Promise<T> {
    const headers = this.headers(init.headers);
    if (init.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json");
    }
    const method = init.method ?? "GET";
    const controller = new AbortController();
    const timeoutMs = init.body instanceof FormData ? REQUEST_TIMEOUT_MS * 15 : REQUEST_TIMEOUT_MS;
    const timer = window.setTimeout(() => controller.abort(), timeoutMs);
    let response: Response;
    try {
      response = await fetch(`${this.base}${path}`, {
        ...init, headers, redirect: "error",
        signal: init.signal ? AbortSignal.any([init.signal, controller.signal]) : controller.signal,
      });
    } catch (error) {
      const timedOut = controller.signal.aborted;
      diag.warn("http", timedOut ? "timeout" : "network error", {
        method,
        url: sanitizeUrl(path),
        online: navigator.onLine,
      });
      throw new ApiFailure(0, timedOut ? "timeout" : "network", timedOut ? tr("api1875") : tr("api1876"));
    } finally {
      window.clearTimeout(timer);
    }
    if (!response.ok) {
      const failure = failureFromBody(response.status, await response.text().catch(() => ""));
      diag.warn("http", "error", { method, url: sanitizeUrl(path), status: response.status, code: failure.code });
      throw failure;
    }
    if (response.status === 204) return undefined as T;
    return (await response.json()) as T;
  }

  async blob(path: string): Promise<{ bytes: Uint8Array; status: number }> {
    const response = await fetch(`${this.base}${path}`, { headers: this.headers(), redirect: "error" });
    return { bytes: new Uint8Array(await response.arrayBuffer()), status: response.status };
  }

  async bytes(path: string, extra?: HeadersInit, signal?: AbortSignal): Promise<Response> {
    const controller = new AbortController();
    const timer = window.setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS * 3);
    try {
      return await fetch(`${this.base}${path}`, {
        redirect: "error",
        headers: this.headers(extra),
        signal: signal ? AbortSignal.any([signal, controller.signal]) : controller.signal,
      });
    } catch (error) {
      if (signal?.aborted) throw error;
      const timedOut = controller.signal.aborted;
      diag.warn("http", timedOut ? "timeout" : "network error", {
        method: "GET",
        url: sanitizeUrl(path),
        online: navigator.onLine,
      });
      throw new ApiFailure(
        0,
        timedOut ? "timeout" : "network",
        timedOut ? tr("api1875") : tr("api1876"),
      );
    } finally {
      window.clearTimeout(timer);
    }
  }

  /**
   * Streamed GET with no artificial deadline: a 300 МБ attachment must be able
   * to take minutes, and the caller owns cancellation through `signal`.
   */
  stream(path: string, signal: AbortSignal, extra?: HeadersInit): Promise<Response> {
    return fetch(`${this.base}${path}`, { headers: this.headers(extra), signal, redirect: "error" });
  }

  /** Raw binary PUT (chunked media frames), unlike `put()` which sends JSON. */
  async putBytes<T>(path: string, body: Blob, extra?: HeadersInit, signal?: AbortSignal): Promise<T> {
    const controller = new AbortController();
    const timer = window.setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS * 3);
    let response: Response;
    try {
      response = await fetch(`${this.base}${path}`, {
        method: "PUT",
        redirect: "error",
        headers: this.headers(extra),
        body,
        signal: signal ? AbortSignal.any([signal, controller.signal]) : controller.signal,
      });
    } catch (error) {
      const timedOut = controller.signal.aborted;
      diag.warn("http", timedOut ? "timeout" : "network error", {
        method: "PUT",
        url: sanitizeUrl(path),
        online: navigator.onLine,
      });
      throw new ApiFailure(
        0,
        timedOut ? "timeout" : "network",
        timedOut ? tr("api1875") : tr("api1876"),
      );
    } finally {
      window.clearTimeout(timer);
    }
    if (!response.ok) {
      throw failureFromBody(response.status, await response.text().catch(() => ""));
    }
    if (response.status === 204) return undefined as T;
    return (await response.json()) as T;
  }

  get<T>(path: string, signal?: AbortSignal): Promise<T> {
    return this.json<T>(path, { signal });
  }

  /**
   * `fetch` cannot report request-body progress, so media uploads go through
   * XHR: `upload.onprogress` drives the «Загрузка: 45 %» bar and `abort()`
   * backs the cancel button.
   */
  upload<T>(path: string, form: FormData, onProgress: (progress: UploadProgress) => void): UploadHandle<T> {
    // XHR automatically follows 307/308 with the entire upload body.
    if (this.base.startsWith("http:")) {
      const controller = new AbortController();
      const promise = this.json<T>(path, { method: "POST", body: form, signal: controller.signal });
      return { promise, abort: () => controller.abort() };
    }
    const xhr = new XMLHttpRequest();
    const promise = new Promise<T>((resolve, reject) => {
      xhr.open("POST", `${this.base}${path}`);
      xhr.setRequestHeader('Accept-Language', locale());
      if (this.token) xhr.setRequestHeader("Authorization", `Bearer ${this.token}`);
      xhr.upload.onprogress = (event) => {
        if (event.lengthComputable) onProgress({ sent: event.loaded, total: event.total });
      };
      xhr.onload = () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            resolve((xhr.responseText ? JSON.parse(xhr.responseText) : undefined) as T);
          } catch {
            reject(new ApiFailure(xhr.status, "bad_json", tr("api1877")));
          }
          return;
        }
        const failure = failureFromBody(xhr.status, xhr.responseText);
        diag.warn("http", "upload error", { url: sanitizeUrl(path), status: xhr.status, code: failure.code });
        reject(failure);
      };
      xhr.onerror = () => {
        diag.warn("http", "upload network error", { url: sanitizeUrl(path), online: navigator.onLine });
        reject(new ApiFailure(0, "network", tr("api1876")));
      };
      xhr.onabort = () => reject(new ApiFailure(0, "cancelled", tr("App36")));
      xhr.send(form);
    });
    return { promise, abort: () => xhr.abort() };
  }

  post<T>(path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
    return this.json<T>(path, {
      signal,
      method: "POST",
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }

  put<T>(path: string, body?: unknown): Promise<T> {
    return this.json<T>(path, {
      method: "PUT",
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }

  patch<T>(path: string, body?: unknown): Promise<T> {
    return this.json<T>(path, {
      method: "PATCH",
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }

  delete<T>(path: string, body?: unknown): Promise<T> {
    return this.json<T>(path, {
      method: "DELETE",
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }
}

export type {
  GroupInviteDto,
  GroupInviteInfo,
  IceConfigResponse,
  MessageView,
  RecoveryMode,
  ServerInfoResponse,
  UserDto,
};

export type { E2eDeviceInfo };
