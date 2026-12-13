// Native audio plane bridge (stage 3Б-2б).
//
// `messeger-native-call` owns the microphone/speakers through `str0m` on the
// Rust side. This module is the only place the React UI talks to it: one pure
// transport decision (unit-tested in Node) plus thin wrappers over
// `native_call_*` and the `native_call_event` stream.
//
// The Rust shell assigns a monotonic `session_id` to every started session and
// stamps each event with it. Events can beat the `native_call_start` promise
// (host/srflx candidates are produced immediately), so the gate buffers them
// until the id is known and then drops anything from a previous call.

export type CallTransport = "native" | "webrtc";

export interface CallTransportChoice {
  /** Running inside the Tauri shell (desktop or Android), not a browser tab. */
  isTauri: boolean;
  /** The profile's «Нативный аудиодвижок (бета)» switch. */
  nativeEnabled: boolean;
  isVideo: boolean;
  isScreenShare: boolean;
  /** Group SFU room (three fixed m-lines, SFU offers first). */
  isGroupSfu: boolean;
  /** Old 1-on-1 mesh with more than two participants. */
  isLegacyMesh: boolean;
}

/**
 * Native audio is allowed only for audio-only 1-on-1 and SFU calls started from
 * the Tauri shell. Video, screen sharing, browser/PWA and legacy mesh stay on
 * WebRTC, where the platform has the encoders and the viewport already works.
 */
export function selectCallTransport(choice: CallTransportChoice): CallTransport {
  if (!choice.isTauri || !choice.nativeEnabled) return "webrtc";
  if (choice.isVideo || choice.isScreenShare) return "webrtc";
  if (choice.isLegacyMesh) return "webrtc";
  return "native";
}

export type NativeCallMode = "peer_offerer" | "peer_answerer" | "sfu";

export interface NativeIceServer {
  urls: string | string[];
  username?: string | null;
  credential?: string | null;
}

export interface IceServerLike {
  urls: string | string[];
  username?: string;
  credential?: string;
}

/** `RTCIceServer[]` -> the shape `native_call_start` accepts. */
export function toNativeIceServers(servers: IceServerLike[]): NativeIceServer[] {
  const out: NativeIceServer[] = [];
  for (const server of servers) {
    const urls = Array.isArray(server.urls)
      ? server.urls.filter((url) => typeof url === "string" && url.trim().length > 0)
      : server.urls && server.urls.trim().length > 0
        ? [server.urls]
        : [];
    if (urls.length === 0) continue;
    out.push({
      urls: urls.length === 1 ? urls[0] : urls,
      username: server.username ?? null,
      credential: server.credential ?? null,
    });
  }
  return out;
}

interface NativeEventBase {
  session_id: number;
}

export interface NativeSdpEvent extends NativeEventBase {
  type: "local_sdp";
  kind: "offer" | "answer";
  sdp: string;
}

export interface NativeIceEvent extends NativeEventBase {
  type: "local_ice";
  candidate: string;
}

export type NativeIceState =
  | "new"
  | "checking"
  | "connected"
  | "completed"
  | "disconnected"
  | "failed"
  | "closed";

export interface NativeIceStateEvent extends NativeEventBase {
  type: "ice_state";
  state: NativeIceState;
}

export interface NativeAudioLevelEvent extends NativeEventBase {
  type: "audio_level";
  rms: number;
  peak: number;
  vad: number;
  denoised: boolean;
}

export interface NativeErrorEvent extends NativeEventBase {
  type: "error";
  message: string;
}

export type NativeCallEvent =
  | NativeSdpEvent
  | NativeIceEvent
  | NativeIceStateEvent
  | NativeAudioLevelEvent
  | NativeErrorEvent;

export interface NativeEventGate {
  /** Feed one event from the Tauri listener. */
  push(event: NativeCallEvent): void;
  /** Bind the id returned by `native_call_start` and flush matching events. */
  activate(sessionId: number): void;
  sessionId(): number | null;
}

/**
 * Buffers events until `native_call_start` resolves, then forwards only the
 * events of the active session. Late events from a stopped call are dropped.
 */
export function createNativeEventGate(
  onEvent: (event: NativeCallEvent) => void,
): NativeEventGate {
  let active: number | null = null;
  let buffered: NativeCallEvent[] = [];
  return {
    push(event: NativeCallEvent): void {
      if (active === null) {
        buffered.push(event);
        return;
      }
      if (event.session_id === active) onEvent(event);
    },
    activate(sessionId: number): void {
      active = sessionId;
      const ready = buffered.filter((event) => event.session_id === sessionId);
      buffered = [];
      for (const event of ready) onEvent(event);
    },
    sessionId(): number | null {
      return active;
    },
  };
}

export interface NativeCallOptions {
  mode: NativeCallMode;
  iceServers: NativeIceServer[];
  onEvent: (event: NativeCallEvent) => void;
}

export interface NativeCallSessionHandle {
  sessionId: number;
  stop(): Promise<void>;
  setMuted(muted: boolean): Promise<void>;
  applySdp(kind: "offer" | "answer", sdp: string): Promise<void>;
  addIce(candidate: string): Promise<void>;
}

/** Whether this profile opted into the native audio plane (Tauri only). */
export async function nativeCallEnabled(): Promise<boolean> {
  const { invoke, isTauri } = await import("./bridge");
  if (!isTauri()) return false;
  try {
    return await invoke<boolean>("native_call_get_enabled");
  } catch {
    return false;
  }
}

export async function nativeCallSetEnabled(enabled: boolean): Promise<boolean> {
  const { invoke, isTauri } = await import("./bridge");
  if (!isTauri()) return false;
  return invoke<boolean>("native_call_set_enabled", { enabled });
}

/**
 * Stop a session left behind by a previous WebView (cold-tray reload, crash).
 * Best-effort: the command is idempotent on the Rust side.
 */
export async function stopOrphanedNativeCall(): Promise<void> {
  const { invoke, isTauri } = await import("./bridge");
  if (!isTauri()) return;
  await invoke("native_call_stop").catch(() => undefined);
}

/**
 * Subscribe first, then start the session, so no early candidate is lost.
 * Resolves only after `native_call_start` returns the session id, which also
 * makes `stop()` safe to call from cleanup paths.
 */
export async function startNativeCall(
  options: NativeCallOptions,
): Promise<NativeCallSessionHandle> {
  const { invoke, listen } = await import("./bridge");
  const gate = createNativeEventGate(options.onEvent);
  const unlisten = await listen<NativeCallEvent>("native_call_event", (event) => {
    gate.push(event.payload);
  });

  let sessionId: number;
  try {
    sessionId = await invoke<number>("native_call_start", {
      mode: options.mode,
      iceServers: options.iceServers,
    });
  } catch (error) {
    unlisten();
    throw error;
  }
  gate.activate(sessionId);

  let stopped = false;
  return {
    sessionId,
    async stop(): Promise<void> {
      if (stopped) return;
      stopped = true;
      unlisten();
      await invoke("native_call_stop").catch(() => undefined);
    },
    async setMuted(muted: boolean): Promise<void> {
      await invoke("native_call_set_muted", { muted }).catch(() => undefined);
    },
    async applySdp(kind: "offer" | "answer", sdp: string): Promise<void> {
      await invoke("native_call_apply_sdp", { kind, sdp });
    },
    async addIce(candidate: string): Promise<void> {
      await invoke("native_call_add_ice", { candidate });
    },
  };
}
