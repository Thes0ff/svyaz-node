// WebSocket transport for the browser client.
//
// Wire frames are the same `ServerEvent` JSON the native client consumes. The
// socket reconnects with a jittered exponential backoff and watches its own
// heartbeat: iOS freezes a backgrounded PWA without closing the socket, so a
// connection that stopped answering pings is torn down and re-opened instead
// of silently swallowing every `new_message` that arrives while it is "open".

import { socketUrl } from "../nodeSetup.ts";
export type RawServerEvent = Record<string, unknown> & { type?: string };

interface WsHandlers {
  onEvent: (event: RawServerEvent) => void;
  /** `reconnect` is true for every open after the first one. */
  onOpen: (reconnect: boolean) => void;
  onClose: () => number | void | Promise<number | void>;
  onDiag?: (event: string, detail?: string) => void;
}

const PING_INTERVAL_MS = 25_000;
/** No inbound frame for this long after a ping means the link is dead. */
const PONG_TIMEOUT_MS = 10_000;
const CONNECT_TIMEOUT_MS = 12_000;
const BASE_BACKOFF_MS = 800;
const MAX_BACKOFF_MS = 30_000;

/** Exponential backoff with ±30 % jitter (exported for unit tests). */
export function backoffDelay(attempt: number, random: () => number = Math.random): number {
  const exp = Math.min(MAX_BACKOFF_MS, BASE_BACKOFF_MS * 2 ** Math.max(0, Math.min(attempt - 1, 6)));
  const jitter = exp * 0.3 * (random() * 2 - 1);
  return Math.max(BASE_BACKOFF_MS / 2, Math.round(exp + jitter));
}

export class WsClient {
  private socket: WebSocket | null = null;
  private authenticated = false;
  private closed = false;
  private reconnectTimer: number | null = null;
  private pingTimer: number | null = null;
  private pongTimer: number | null = null;
  private connectTimer: number | null = null;
  private attempt = 0;
  private generation = 0;
  private opens = 0;
  private queue: string[] = [];

  private readonly base: string;
  private readonly token: string;
  private readonly handlers: WsHandlers;

  constructor(base: string, token: string, handlers: WsHandlers) {
    this.base = base;
    this.token = token;
    this.handlers = handlers;
  }

  get connected(): boolean {
    return this.authenticated && this.socket?.readyState === WebSocket.OPEN;
  }

  connect(): void {
    this.closed = false;
    this.open();
  }

  private url(): string {
    return socketUrl(this.base);
  }

  private open(): void {
    if (this.closed) return;
    this.generation += 1;
    let socket: WebSocket;
    try {
      socket = new WebSocket(this.url());
    } catch {
      void this.reconnectAfterClose();
      return;
    }
    this.socket = socket;
    this.authenticated = false;
    this.clearConnectTimer();
    this.connectTimer = window.setTimeout(() => {
      // A handshake that never finishes (captive portal, half-open radio).
      if (this.socket === socket && !this.connected) {
        this.handlers.onDiag?.("ws_connect_timeout");
        this.drop(socket);
      }
    }, CONNECT_TIMEOUT_MS);

    socket.onopen = () => {
      if (this.socket !== socket) return;
      try {
        socket.send(`Bearer ${this.token}`);
      } catch {
        this.drop(socket);
      }
    };

    const onReady = () => {
      this.authenticated = true;
      this.clearConnectTimer();
      this.attempt = 0;
      this.opens += 1;
      this.startHeartbeat();
      this.handlers.onDiag?.("ws_open", this.opens > 1 ? "reconnect" : "first");
      this.handlers.onOpen(this.opens > 1);
      const pending = this.queue;
      this.queue = [];
      for (const frame of pending) this.sendRaw(frame);
    };

    socket.onmessage = (message) => {
      if (this.socket !== socket) return;
      // Any inbound frame proves the link is alive.
      this.clearPongTimer();
      if (typeof message.data !== "string") return;
      let parsed: RawServerEvent;
      try {
        parsed = JSON.parse(message.data) as RawServerEvent;
      } catch {
        return;
      }
      if (!this.authenticated) {
        if (parsed?.type !== "ready") return this.drop(socket);
        onReady();
      }
      this.handlers.onEvent(parsed);
    };

    socket.onerror = () => {
      // `onclose` follows; nothing to do but let the reconnect path run.
    };

    socket.onclose = (event) => {
      if (this.socket !== socket) return;
      this.handlers.onDiag?.("ws_close", `code=${event.code}`);
      this.teardown();
      void this.reconnectAfterClose();
    };
  }

  /** Close a socket we no longer trust and go through the reconnect path. */
  private drop(socket: WebSocket): void {
    if (this.socket !== socket) return;
    socket.onclose = null;
    socket.onmessage = null;
    socket.onopen = null;
    try {
      socket.close();
    } catch {
      /* already closing */
    }
    this.teardown();
    void this.reconnectAfterClose();
  }

  private teardown(): void {
    this.authenticated = false;
    this.stopHeartbeat();
    this.clearConnectTimer();
    this.socket = null;
  }

  private async reconnectAfterClose(): Promise<void> {
    if (this.closed) return;
    const generation = this.generation;
    const delayOverride = await this.handlers.onClose();
    // wake() may have opened a new socket during the HTTP probe.
    if (this.closed || generation !== this.generation || this.reconnectTimer !== null) return;
    this.attempt += 1;
    const delay = typeof delayOverride === "number" ? delayOverride : backoffDelay(this.attempt);
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      this.open();
    }, delay);
  }

  /**
   * The app came back to the foreground or the network returned. A closed
   * socket reconnects right away (no backoff); an "open" one has to prove it is
   * alive with a quick ping, otherwise it is replaced.
   */
  wake(): void {
    if (this.closed) return;
    const socket = this.socket;
    if (!socket || socket.readyState === WebSocket.CLOSED || socket.readyState === WebSocket.CLOSING) {
      if (this.reconnectTimer !== null) {
        window.clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;
      }
      this.attempt = 0;
      if (socket) this.drop(socket);
      else this.open();
      return;
    }
    if (this.connected) this.ping(5_000);
  }

  send(event: unknown): void {
    const frame = JSON.stringify(event);
    if (this.connected) {
      this.sendRaw(frame);
    } else {
      // Keep the last few frames so a call start issued during a blip is not lost.
      this.queue.push(frame);
      if (this.queue.length > 20) this.queue.shift();
    }
  }

  private sendRaw(frame: string): void {
    try {
      this.socket?.send(frame);
    } catch {
      /* the reconnect loop will resend after the next open */
    }
  }

  private ping(timeoutMs = PONG_TIMEOUT_MS): void {
    const socket = this.socket;
    if (!socket || socket.readyState !== WebSocket.OPEN) return;
    this.sendRaw(JSON.stringify({ type: "ping" }));
    if (this.pongTimer !== null) return;
    this.pongTimer = window.setTimeout(() => {
      this.pongTimer = null;
      this.handlers.onDiag?.("ws_pong_timeout");
      this.drop(socket);
    }, timeoutMs);
  }

  private startHeartbeat(): void {
    this.stopHeartbeat();
    this.pingTimer = window.setInterval(() => this.ping(), PING_INTERVAL_MS);
  }

  private clearPongTimer(): void {
    if (this.pongTimer !== null) {
      window.clearTimeout(this.pongTimer);
      this.pongTimer = null;
    }
  }

  private clearConnectTimer(): void {
    if (this.connectTimer !== null) {
      window.clearTimeout(this.connectTimer);
      this.connectTimer = null;
    }
  }

  private stopHeartbeat(): void {
    if (this.pingTimer !== null) {
      window.clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
    this.clearPongTimer();
  }

  close(): void {
    this.closed = true;
    this.stopHeartbeat();
    this.clearConnectTimer();
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const socket = this.socket;
    this.socket = null;
    this.queue = [];
    if (socket) {
      socket.onclose = null;
      socket.onmessage = null;
      socket.onopen = null;
      socket.close();
    }
  }
}
