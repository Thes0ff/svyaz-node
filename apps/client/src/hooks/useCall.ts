import { t as tr } from "../i18n.ts";
// Orchestrates one call room for the current user.
//
// Responsibilities:
//  * follow `CallIncoming` / `CallUpdated` / `CallEnded` from the engine and keep
//    a single `CallDto` plus the derived role (incoming vs active);
//  * own the `WebRtcCall` instance, create a peer connection per joined
//    participant and remove it when that participant leaves;
//  * route signalling both ways (`call_signal` in, `send_call_signal` out);
//  * play the ringtone only while an invite is on screen;
//  * relay mic/camera/screen-sharing flags to the other active participants.

import { useCallback, useEffect, useRef, useState } from "react";
import { invoke, isTauri, listen } from "../bridge";
import { playCallSignal, startRingtone, stopRingtone, unlockCallSounds } from "../audio";
import {
  nativeCallEnabled,
  selectCallTransport,
  startNativeCall,
  toNativeIceServers,
  type CallTransport,
  type NativeCallEvent,
  type NativeCallSessionHandle,
} from "../nativeCall";
import {
  cancelCallNotification,
  isDesktopWindowActive,
  isNativeAndroid,
  showDesktopToast,
} from "../native";
import { isAndroidShell } from "../androidNative";
import { reportPermissionError, requestAccess } from "../permissions";
import {
  WebRtcCall,
  beginCallCapture,
  type RtcDebugInfo,
  type RtcPeerStats,
  type RtcSnapshot,
} from "../services/webrtcCall";
import type { CallDto, CallKind, CallSignal, EngineEvent, IceConfigResponse, UserDto } from "../types";
import { mergeIceServers, normalizeIceServers } from "../groupCall";
import { createCallEndDeduper } from "../callEnd";

export type CallRole = "none" | "incoming" | "active";

export interface CallController {
  call: CallDto | null;
  role: CallRole;
  snapshot: RtcSnapshot | null;
  minimized: boolean;
  error: string | null;
  /** Media plane of the active call (stage 3Б-2б). */
  transport: CallTransport;
  nativeSessionId: number | null;
  start: (chatId: string, kind: CallKind, inviteeIds: string[]) => Promise<void>;
  accept: () => Promise<void>;
  decline: () => Promise<void>;
  /** Leave the call: group call stays alive for the others. */
  hangup: () => Promise<void>;
  /** Group admin only: end the call for everybody. */
  endCall: () => Promise<void>;
  toggleScreenShare: () => Promise<void>;
  toggleMic: () => void;
  toggleCamera: () => void;
  switchCamera: () => Promise<void>;
  /** Pinned call devices (persisted in local settings). */
  audioDeviceId: string | null;
  videoDeviceId: string | null;
  speakerDeviceId: string | null;
  setAudioDevice: (deviceId: string | null) => Promise<void>;
  setVideoDevice: (deviceId: string | null) => Promise<void>;
  setSpeakerDevice: (deviceId: string | null) => void;
  /** Live RTT / packet loss per peer for the diagnostics panel. */
  getStats: () => Promise<RtcPeerStats[]>;
  /** Force ICE restart on every peer. */
  restartIce: () => Promise<void>;
  minimize: () => void;
  expand: () => void;
  clearError: () => void;
}

/** Settings value: JSON array of STUN/TURN URLs, or empty for host candidates. */
function parseIceServers(raw: string | null): RTCIceServer[] {
  if (!raw) return [];
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((url): url is string => typeof url === "string" && url.trim().length > 0)
      .map((url) => ({ urls: url.trim() }));
  } catch {
    return [];
  }
}

export function useCall(
  me: UserDto | null,
  notifySound: boolean,
  onNotice?: (message: string) => void,
  onEnded?: (call: CallDto, initiatedHere: boolean) => void,
): CallController {
  const [call, setCall] = useState<CallDto | null>(null);
  const [snapshot, setSnapshot] = useState<RtcSnapshot | null>(null);
  const [minimized, setMinimized] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [audioDeviceId, setAudioDeviceIdState] = useState<string | null>(null);
  const [videoDeviceId, setVideoDeviceIdState] = useState<string | null>(null);
  const [speakerDeviceId, setSpeakerDeviceIdState] = useState<string | null>(null);
  const [transport, setTransport] = useState<CallTransport>("webrtc");
  const [nativeSessionId, setNativeSessionId] = useState<number | null>(null);
  const [nativeMicOn, setNativeMicOn] = useState(true);
  const [nativeEpoch, setNativeEpoch] = useState(0);

  const callRef = useRef<CallDto | null>(null);
  const meRef = useRef<string | null>(null);
  const notifyRef = useRef(true);
  const rtcRef = useRef<WebRtcCall | null>(null);
  const iceServersRef = useRef<RTCIceServer[]>([]);
  const iceReadyRef = useRef(false);
  const iceFetchedAtRef = useRef(0);
  const iceTtlSecsRef = useRef(3600);
  const [iceEpoch, setIceEpoch] = useState(0);
  const pendingSignals = useRef<Array<{ from: string; signal: CallSignal }>>([]);
  const noticeRef = useRef<((message: string) => void) | null>(null);
  const endedRef = useRef<((call: CallDto, initiatedHere: boolean) => void) | null>(null);
  const audioDeviceRef = useRef<string | null>(null);
  const videoDeviceRef = useRef<string | null>(null);

  // Native (str0m) audio session for a 1-on-1 call. Only one session exists at
  // a time; `nativeCallIdRef`/`nativePeerRef` keep a late start from adopting a
  // room that already ended.
  const nativeRef = useRef<NativeCallSessionHandle | null>(null);
  const nativeCallIdRef = useRef<string | null>(null);
  const nativePeerRef = useRef<string | null>(null);
  const nativeFallbackRef = useRef(false);
  const nativeConnectedRef = useRef(false);
  const nativeIceTimerRef = useRef<number | null>(null);
  const webRtcIceTimerRef = useRef<number | null>(null);
  const nativeMicOnRef = useRef(true);
  const nativeEnabledRef = useRef(false);
  const nativeReadyRef = useRef(false);
  // Handlers are routed through refs: `startNativeSession` needs them, while
  // they need `startNativeSession`'s state — a cycle `useCallback` cannot
  // express without stale closures.
  const nativeEventRef = useRef<
    (callId: string, peerId: string, event: NativeCallEvent) => void
  >(() => undefined);
  const nativeFallbackFnRef = useRef<(callId: string, reason: string) => void>(
    () => undefined,
  );
  // Which room this *window* actually started. The call-history card is written
  // once, by the initiator's originating session only — a passive tab of the
  // same account receives `CallUpdated`/`CallEnded` too but never pressed
  // “call”, so it must stay silent.
  const startedCallIdRef = useRef<string | null>(null);
  const pendingStartRef = useRef(false);
  // HTTP, account WS and native actions may report the same terminal state.
  const endedCallsRef = useRef(createCallEndDeduper());

  callRef.current = call;
  meRef.current = me?.id ?? null;
  notifyRef.current = notifySound;
  noticeRef.current = onNotice ?? null;
  endedRef.current = onEnded ?? null;
  audioDeviceRef.current = audioDeviceId;
  videoDeviceRef.current = videoDeviceId;

  // Restore the pinned call devices once per account.
  useEffect(() => {
    if (!me) return;
    void Promise.all([
      invoke<string | null>("get_setting", { key: "call_audio_device" }),
      invoke<string | null>("get_setting", { key: "call_video_device" }),
      invoke<string | null>("get_setting", { key: "call_speaker_device" }),
    ])
      .then(([audio, video, speaker]) => {
        setAudioDeviceIdState(audio || null);
        setVideoDeviceIdState(video || null);
        setSpeakerDeviceIdState(speaker || null);
      })
      .catch(() => undefined);
  }, [me?.id]);

  const role: CallRole = (() => {
    const mine = call?.participants.find((p) => p.user_id === me?.id);
    if (!call || !mine) return "none";
    if (mine.state === "joined") return "active";
    if (mine.state === "ringing" && call.initiator_id !== me?.id) return "incoming";
    return "none";
  })();

  const pendingCapture = useRef<ReturnType<typeof beginCallCapture>>();
  const prepareCapture = useCallback((chatId: string, kind: CallKind) => {
    if (isTauri()) return;
    pendingCapture.current?.dispose();
    pendingCapture.current = beginCallCapture(chatId, kind, audioDeviceRef.current ?? undefined, videoDeviceRef.current ?? undefined);
    return pendingCapture.current;
  }, []);

  const teardown = useCallback(() => {
    pendingCapture.current?.dispose();
    if (nativeIceTimerRef.current !== null) {
      window.clearTimeout(nativeIceTimerRef.current);
      nativeIceTimerRef.current = null;
    }
    if (webRtcIceTimerRef.current !== null) {
      window.clearTimeout(webRtcIceTimerRef.current);
      webRtcIceTimerRef.current = null;
    }
    const native = nativeRef.current;
    nativeRef.current = null;
    if (native) void native.stop();
    nativeCallIdRef.current = null;
    nativePeerRef.current = null;
    nativeFallbackRef.current = false;
    nativeConnectedRef.current = false;
    nativeMicOnRef.current = true;
    setNativeMicOn(true);
    setTransport("webrtc");
    rtcRef.current?.stop();
    rtcRef.current = null;
    pendingSignals.current = [];
    stopRingtone();
    setSnapshot(null);
    setMinimized(false);
  }, []);

  const handleEnded = useCallback(
    (callId: string, reason?: string) => {
      const current = callRef.current;
      if (!current || current.call_id !== callId) return;
      if (!endedCallsRef.current.claim(callId)) return;
      if (notifyRef.current) {
        const intentionalEnd =
          reason === undefined ||
          reason === "ended" ||
          reason === "declined" ||
          reason === "left" ||
          reason === "initiator_left" ||
          reason === "ended_by_admin";
        playCallSignal(intentionalEnd ? "ended" : "dropped");
      }
      // Everyone except the admin gets an explicit notice when the admin ends
      // the whole room; the admin pressed the button themselves.
      if (reason === "ended_by_admin" && current) {
        const mine = current.participants.find((p) => p.user_id === meRef.current);
        if (mine?.role !== "admin") {
          noticeRef.current?.(tr("useCall1551"));
        }
      }
      cancelCallNotification(callId);
      if (current) endedRef.current?.(current, startedCallIdRef.current === callId);
      if (startedCallIdRef.current === callId) startedCallIdRef.current = null;
      pendingStartRef.current = false;
      callRef.current = null;
      setCall(null);
      teardown();
    },
    [teardown],
  );

  // Live diagnostics from DevTools: `__messegerCallDebug()` returns the real
  // RTCPeerConnection states (useful when a call connects but shows no picture).
  useEffect(() => {
    const holder = window as unknown as {
      __messegerCallDebug?: () => RtcDebugInfo | null;
    };
    holder.__messegerCallDebug = () => rtcRef.current?.debug() ?? null;
    return () => {
      delete holder.__messegerCallDebug;
    };
  }, []);

  // Server credentials are valid for `ttl_seconds`; refresh after half of that
  // so a long-running app never hands coturn an expired username.
  const iceFresh = () =>
    iceReadyRef.current && Date.now() - iceFetchedAtRef.current < iceTtlSecsRef.current * 500;

  // Load call network config: server-issued STUN/TURN first, the manual
  // setting only as a fallback when the server returns an empty list.
  const loadIceServers = useCallback(async () => {
    let fromServer: RTCIceServer[] = [];
    try {
      const config = await invoke<IceConfigResponse>("ice_config");
      if (config.ttl_seconds > 0) iceTtlSecsRef.current = config.ttl_seconds;
      fromServer = config.ice_servers
        .filter((server) => server.urls.length > 0)
        .map((server) => ({
          urls: server.urls.length === 1 ? server.urls[0] : server.urls,
          username: server.username ?? undefined,
          credential: server.credential ?? undefined,
        }));
    } catch {
      /* offline: fall back to the manual setting */
    }
    let manual: RTCIceServer[] = [];
    try {
      const raw = await invoke<string | null>("get_setting", { key: "ice_servers" });
      manual = parseIceServers(raw);
    } catch {
      /* ignore */
    }
    iceServersRef.current = fromServer.length ? fromServer : manual;
    iceReadyRef.current = true;
    iceFetchedAtRef.current = Date.now();
    setIceEpoch((value) => value + 1);
  }, []);

  // Stage 3B: ephemeral TURN/STUN entries minted for *this* call by the peer's
  // node (1-on-1) or the group owner node travel inside the call DTO. Merging
  // them here means both sides can relay through strict NAT/CGNAT without the
  // client knowing which node issued the credential.
  const effectiveIceServers = useCallback((): RTCIceServer[] => {
    const extra = normalizeIceServers(callRef.current?.ice_servers ?? []);
    if (extra.length === 0) return iceServersRef.current;
    return mergeIceServers(iceServersRef.current, extra);
  }, []);

  // Prefetch once per account so the first call never waits on the network.
  useEffect(() => {
    if (!me) {
      iceReadyRef.current = false;
      iceFetchedAtRef.current = 0;
      iceServersRef.current = [];
      return;
    }
    void loadIceServers();
  }, [me?.id, loadIceServers]);

  // Restore an in-progress room after a UI reload / reconnect.
  useEffect(() => {
    if (!me) return;
    let disposed = false;
    void invoke<CallDto | null>("get_active_call")
      .then((current) => {
        if (!disposed && current && !endedCallsRef.current.has(current.call_id)) setCall(current);
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      if (callRef.current) cancelCallNotification(callRef.current.call_id);
      callRef.current = null;
      pendingStartRef.current = false;
      startedCallIdRef.current = null;
      setCall(null);
      teardown();
      void invoke("set_call_active", { active: false }).catch(() => undefined);
    };
  }, [me?.id, teardown]);

  // Rust must know a call is on screen: the Windows cold tray only unloads the
  // WebView when it is not, because destroying it would drop WebRTC.
  useEffect(() => {
    void invoke("set_call_active", { active: call !== null }).catch(() => undefined);
  }, [call?.call_id]);

  // Native preference is read once per account and refreshed on every new call
  // (a settings toggle applies to calls started afterwards).
  useEffect(() => {
    if (!me) {
      nativeEnabledRef.current = false;
      nativeReadyRef.current = false;
      return;
    }
    void nativeCallEnabled().then((enabled) => {
      nativeEnabledRef.current = enabled;
      nativeReadyRef.current = true;
      setNativeEpoch((value) => value + 1);
    });
  }, [me?.id]);

  const clearNativeIceTimer = useCallback(() => {
    if (nativeIceTimerRef.current !== null) {
      window.clearTimeout(nativeIceTimerRef.current);
      nativeIceTimerRef.current = null;
    }
  }, []);

  /** Sends a native plane's SDP/ICE into the call room. */
  const handleNativeEvent = useCallback(
    (callId: string, peerId: string, event: NativeCallEvent) => {
      switch (event.type) {
        case "local_sdp":
          void invoke("send_call_signal", {
            callId,
            toUserId: peerId,
            signal: { type: event.kind, data: { sdp: event.sdp } },
          }).catch(() => undefined);
          break;
        case "local_ice":
          // BUNDLE: every candidate belongs to m-line 0. The relay forwards the
          // candidate line as-is and the peer feeds it straight to str0m.
          void invoke("send_call_signal", {
            callId,
            toUserId: peerId,
            signal: {
              type: "ice_candidate",
              data: { candidate: event.candidate, sdp_mid: null, sdp_mline_index: 0 },
            },
          }).catch(() => undefined);
          break;
        case "ice_state":
          if (event.state === "connected" || event.state === "completed") {
            nativeConnectedRef.current = true;
            clearNativeIceTimer();
            setTransport("native");
          } else if (event.state === "disconnected" && nativeConnectedRef.current) {
            clearNativeIceTimer();
            nativeIceTimerRef.current = window.setTimeout(() => {
              if (nativeCallIdRef.current === callId) nativeFallbackFnRef.current(callId, tr("useCall1552"));
            }, 7000);
          } else if (event.state === "failed" || event.state === "closed" || event.state === "disconnected") {
            nativeFallbackFnRef.current(callId, tr("useCall1552"));
          }
          break;
        case "error":
          nativeFallbackFnRef.current(callId, event.message || tr("useCall1553"));
          break;
        case "audio_level":
          break;
      }
    },
    [clearNativeIceTimer],
  );

  /** Native plane failed: drop it and rebuild the call over WebRTC. */
  const fallbackFromNative = useCallback(
    (callId: string, reason: string) => {
      if (nativeFallbackRef.current) return;
      if (nativeCallIdRef.current !== callId) return;
      nativeFallbackRef.current = true;
      reportPermissionError("microphone", reason);
      clearNativeIceTimer();
      const native = nativeRef.current;
      nativeRef.current = null;
      nativePeerRef.current = null;
      nativeConnectedRef.current = false;
      if (native) void native.stop();
      // `native.stop()` reaches Rust, and a native stop must never decide that
      // the whole call is over: the WebRTC room below still runs. Re-assert the
      // flag in case an older shell cleared it in `native_call_stop` (N1).
      void invoke("set_call_active", { active: true }).catch(() => undefined);
      setTransport("webrtc");
      setError(
        tr("useCall1554", { v0: reason }),
      );
      // Re-run the mesh reconciliation, now with `nativeFallback` set.
      setNativeEpoch((value) => value + 1);
    },
    [clearNativeIceTimer],
  );

  nativeEventRef.current = handleNativeEvent;
  nativeFallbackFnRef.current = fallbackFromNative;

  /** Starts the Rust session and wires its events; falls back on any failure. */
  const startNativeSession = useCallback(
    async (callId: string, peerId: string, myId: string) => {
      nativeConnectedRef.current = false;
      nativeMicOnRef.current = true;
      setNativeMicOn(true);
      try {
        if (isAndroidShell()) {
          const access = await requestAccess("microphone");
          if (nativeCallIdRef.current !== callId || nativePeerRef.current !== peerId) return;
          if (access !== "granted") throw new Error("Microphone permission denied");
        }
        const handle = await startNativeCall({
          mode: myId < peerId ? "peer_offerer" : "peer_answerer",
          iceServers: toNativeIceServers(effectiveIceServers()),
          onEvent: (event) => nativeEventRef.current(callId, peerId, event),
        });
        // The call ended (or moved to another peer) while Rust was starting.
        // Only stop when no newer session owns the single Rust slot — stopping
        // blindly would kill the call that started in the meantime.
        if (nativeCallIdRef.current !== callId || nativePeerRef.current !== peerId) {
          if (nativeRef.current === null && nativeCallIdRef.current === null) {
            await handle.stop();
          }
          return;
        }
        nativeRef.current = handle;
        setNativeSessionId(handle.sessionId);
        nativeIceTimerRef.current = window.setTimeout(() => {
          if (!nativeConnectedRef.current && nativeCallIdRef.current === callId) {
            nativeFallbackFnRef.current(callId, tr("useCall1555"));
          }
        }, 7_000);
        void invoke("set_call_media_state", {
          callId,
          muted: false,
          cameraOn: false,
          screenSharing: false,
        }).catch(() => undefined);
      } catch (reason) {
        nativeFallbackFnRef.current(
          callId,
          reason instanceof Error ? reason.message : tr("useCall1556"),
        );
      }
    },
    [effectiveIceServers],
  );

  // Engine events.
  useEffect(() => {
    const unlisten = listen<EngineEvent>("engine-event", (event) => {
      const e = event.payload;
      switch (e.type) {
        case "connection":
          if (!e.data.online && callRef.current) handleEnded(callRef.current.call_id, 'ws_disconnect');
          break;
        case "call_incoming":
        case "call_updated": {
          if (endedCallsRef.current.has(e.data.call.call_id)) return;
          const mine = e.data.call.participants.find((p) => p.user_id === meRef.current);
          if (!mine) return;
          // The first update after *this* window pressed “call” binds the
          // originating session to the room for the call-history card.
          if (
            pendingStartRef.current &&
            e.data.call.initiator_id === meRef.current &&
            e.type === "call_updated"
          ) {
            pendingStartRef.current = false;
            startedCallIdRef.current = e.data.call.call_id;
          }
          if (mine.state === "declined" || mine.state === "left") {
            handleEnded(e.data.call.call_id);
            return;
          }
          callRef.current = e.data.call;
          setCall(e.data.call);
          const incoming =
            e.type === "call_incoming" &&
            mine.state === "ringing" &&
            e.data.call.initiator_id !== meRef.current;
          if (incoming) {
            const caller = e.data.call.participants.find(
              (p) => p.user_id === e.data.call.initiator_id,
            );
            const callerName = caller?.username ?? tr("useCall1557");
            const isVideo = e.data.call.kind === "video";
            // Android's CallsPlugin receives the event directly from Rust.
            if (!isNativeAndroid()) {
              // A hidden-to-tray window keeps reporting focus in WebView2, so the
              // OS-level check from Rust decides whether a corner card is needed.
              const callId = e.data.call.call_id;
              const chatId = e.data.call.chat_id;
              void isDesktopWindowActive().then((active) => {
                if (active) return;
                showDesktopToast({
                  id: `call-${callId}`,
                  chatId,
                  title: callerName,
                  body: isVideo ? tr("ChatView337") : tr("useCall1557"),
                  kind: "call",
                  callId,
                  isVideo,
                });
              });
            }
          } else if (mine.state !== "ringing") {
            cancelCallNotification(e.data.call.call_id);
          }
          break;
        }
        case "call_ended":
          handleEnded(e.data.call_id, e.data.reason);
          break;
        case "call_error": {
          // A federated peer node could not be reached or refused the call
          // (`remote_node_unreachable`, `request_pending`, ...). Drop whatever
          // local room was ringing and tell the user instead of leaving a stuck
          // overlay until the ring timeout.
          const message = e.data.message || tr("useCall1558");
          noticeRef.current?.(message);
          setError(message);
          const current = callRef.current;
          if (current) handleEnded(current.call_id, "remote_error");
          break;
        }
        case "call_media_state": {
          const media = e.data;
          setCall((current) => {
            if (!current || current.call_id !== media.call_id) return current;
            return {
              ...current,
              participants: current.participants.map((p) =>
                p.user_id === media.user_id
                  ? {
                      ...p,
                      muted: media.muted,
                      camera_on: media.camera_on,
                      screen_sharing: media.screen_sharing,
                    }
                  : p,
              ),
            };
          });
          break;
        }
        case "call_signal": {
          const native = nativeRef.current;
          if (native && nativeCallIdRef.current === e.data.call_id) {
            const signal = e.data.signal;
            if (signal.type === "offer" || signal.type === "answer") {
              void native
                .applySdp(signal.type, signal.data.sdp)
                .catch(() => setError(tr("useCall1559")));
            } else if (signal.type === "ice_candidate") {
              void native.addIce(signal.data.candidate).catch(() => undefined);
            }
            break;
          }
          const rtc = rtcRef.current;
          if (rtc && rtc.callId === e.data.call_id) {
            void rtc.handleSignal(e.data.from_user_id, e.data.signal);
          } else {
            pendingSignals.current.push({
              from: e.data.from_user_id,
              signal: e.data.signal,
            });
          }
          break;
        }
        default:
          break;
      }
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [handleEnded]);

  // Reconcile the RTC mesh with the current participant list.
  useEffect(() => {
    const c = call;
    const myId = me?.id;
    if (!c || !myId || callRef.current !== c) return;

    const mine = c.participants.find((p) => p.user_id === myId);
    if (!mine) return;

    if (mine.state === "declined" || mine.state === "left") {
      handleEnded(c.call_id);
      return;
    }
    if (mine.state !== "joined") {
      // Still ringing or awaiting accept — no media yet.
      return;
    }

    if (!iceFresh()) {
      void loadIceServers();
      return;
    }

    // Do not build a WebRTC mesh before the native preference is known: a
    // restored call would otherwise flip transports a second later.
    if (!nativeReadyRef.current) return;

    // Stage 3Б-2б: an audio-only 1-on-1 call may run on the native plane.
    // Video, screen sharing and a legacy mesh (>2 joined) stay on WebRTC.
    const joinedOthers = c.participants.filter(
      (p) => p.user_id !== myId && p.state === "joined",
    );
    const choice = selectCallTransport({
      isTauri: isTauri(),
      nativeEnabled: nativeEnabledRef.current,
      isVideo: c.kind === "video",
      isScreenShare: false,
      isGroupSfu: false,
      isLegacyMesh: joinedOthers.length > 1,
    });
    const wantNative =
      choice === "native" && joinedOthers.length === 1 && !nativeFallbackRef.current;

    if (wantNative) {
      const peerId = joinedOthers[0]!.user_id;
      if (rtcRef.current) {
        if (webRtcIceTimerRef.current !== null) window.clearTimeout(webRtcIceTimerRef.current);
        webRtcIceTimerRef.current = null;
        rtcRef.current.stop();
        rtcRef.current = null;
        pendingSignals.current = [];
        setSnapshot(null);
      }
      // `nativeCallIdRef`/`nativePeerRef` are set before the async start, so a
      // participant update during startup does not spawn a second session.
      const pendingStart =
        nativeCallIdRef.current === c.call_id && nativePeerRef.current === peerId;
      if (!pendingStart) {
        const previous = nativeRef.current;
        nativeRef.current = null;
        if (previous) void previous.stop();
        clearNativeIceTimer();
        nativeCallIdRef.current = c.call_id;
        nativePeerRef.current = peerId;
        nativeConnectedRef.current = false;
        setTransport("native");
        void startNativeSession(c.call_id, peerId, myId);
      }
      return;
    }

    // Leaving the native plane (video, screen sharing, a legacy mesh or a
    // fallback) tears the Rust session down so it cannot hold the microphone.
    if (nativeRef.current) {
      const previous = nativeRef.current;
      nativeRef.current = null;
      nativePeerRef.current = null;
      void previous.stop();
      clearNativeIceTimer();
      nativeConnectedRef.current = false;
      setTransport("webrtc");
    }

    if (!rtcRef.current || rtcRef.current.callId !== c.call_id) {
      rtcRef.current?.stop();
      const rtc = new WebRtcCall({
        initialCapture: pendingCapture.current?.take(c.chat_id, c.kind),
        callId: c.call_id,
        myId,
        kind: c.kind,
        iceServers: effectiveIceServers(),
        audioDeviceId: audioDeviceRef.current ?? undefined,
        videoDeviceId: videoDeviceRef.current ?? undefined,
        handlers: {
          onSignal: (toUserId, signal) => {
            void invoke("send_call_signal", {
              callId: c.call_id,
              toUserId,
              signal,
            }).catch(() => undefined);
          },
          onChange: (next) => {
            setSnapshot(next);
            if (!next.peers.length || next.peers.some((peer) => peer.connection === "connected")) {
              if (webRtcIceTimerRef.current !== null) {
                window.clearTimeout(webRtcIceTimerRef.current);
                webRtcIceTimerRef.current = null;
              }
            } else if (webRtcIceTimerRef.current === null) {
              webRtcIceTimerRef.current = window.setTimeout(() => {
                webRtcIceTimerRef.current = null;
                if (rtcRef.current !== rtc || callRef.current?.call_id !== c.call_id) return;
                setError(tr("useCall1552"));
                handleEnded(c.call_id, 'ice_timeout');
                void invoke('leave_call', { callId: c.call_id }).catch(() => undefined);
              }, 15_000);
            }
          },
          onError: (message) => setError(message),
          onMediaState: (flags) => {
            void invoke("set_call_media_state", {
              callId: c.call_id,
              muted: flags.muted,
              cameraOn: flags.camera_on,
              screenSharing: flags.screen_sharing,
            }).catch(() => undefined);
          },
        },
      });
      rtcRef.current = rtc;
      void rtc.start();
      for (const pending of pendingSignals.current) {
        void rtc.handleSignal(pending.from, pending.signal);
      }
      pendingSignals.current = [];
    }

    const rtc = rtcRef.current;
    if (!rtc) return;
    const joinedPeers = new Set(
      c.participants
        .filter((p) => p.user_id !== myId && p.state === "joined")
        .map((p) => p.user_id),
    );
    for (const peerId of joinedPeers) {
      void rtc.ensurePeer(peerId, myId < peerId);
    }
    for (const peerId of rtc.peerIds()) {
      if (!joinedPeers.has(peerId)) rtc.removePeer(peerId);
    }
  }, [
    call,
    me?.id,
    handleEnded,
    iceEpoch,
    loadIceServers,
    nativeEpoch,
    clearNativeIceTimer,
    startNativeSession,
  ]);

  // Ringtone follows the incoming role, honouring the notification setting.
  useEffect(() => {
    if (role === "incoming" && notifyRef.current) {
      const update = () => {
        if (isAndroidShell() && document.visibilityState !== "visible") stopRingtone();
        else startRingtone();
      };
      update();
      if (isAndroidShell()) document.addEventListener("visibilitychange", update);
      return () => {
        document.removeEventListener("visibilitychange", update);
        stopRingtone();
      };
    }
    stopRingtone();
    return undefined;
  }, [role]);

  const start = useCallback(
    async (chatId: string, kind: CallKind, inviteeIds: string[]) => {
      setError(null);
      const capture = prepareCapture(chatId, kind);
      if (notifyRef.current) unlockCallSounds();
      try {
        if (!iceFresh()) await loadIceServers();
        nativeFallbackRef.current = false;
        nativeEnabledRef.current = await nativeCallEnabled();
        nativeReadyRef.current = true;
        // Mark the pending start *before* the relay replies: the first
        // `CallUpdated` may beat the HTTP response.
        pendingStartRef.current = true;
        await invoke("start_call", { chatId, kind, inviteeIds });
      } catch (err) {
        capture?.dispose();
        pendingStartRef.current = false;
        setError(String(err));
      }
    },
    [loadIceServers, prepareCapture],
  );

  const accept = useCallback(async () => {
    const c = callRef.current;
    if (!c) return;
    stopRingtone();
    cancelCallNotification(c.call_id);
    const capture = prepareCapture(c.chat_id, c.kind);
    if (notifyRef.current) unlockCallSounds();
    try {
      if (!iceFresh()) await loadIceServers();
      nativeFallbackRef.current = false;
      nativeEnabledRef.current = await nativeCallEnabled();
      nativeReadyRef.current = true;
      await invoke("accept_call", { callId: c.call_id });
    } catch (err) {
      capture?.dispose();
      setError(String(err));
    }
  }, [loadIceServers, prepareCapture]);

  const decline = useCallback(async () => {
    const c = callRef.current;
    if (!c) return;
    cancelCallNotification(c.call_id);
    try {
      await invoke("decline_call", { callId: c.call_id });
    } catch (err) {
      setError(String(err));
    }
    handleEnded(c.call_id);
  }, [handleEnded]);

  // The private Android activity wakes the WebView. Consume a pending action
  // only for this room, after the engine has restored the call and user.
  useEffect(() => {
    if (!isAndroidShell() || !call || role === "none") return;
    const id = call.call_id;
    const consume = async () => {
      if (document.visibilityState !== "visible") return;
      const result = await invoke<{ action?: "open" | "answer" | "decline" }>("take_call_action", { id })
        .catch(() => null);
      if (!result?.action || callRef.current?.call_id !== id) return;
      setMinimized(false);
      if (role !== "incoming") return;
      if (result.action === "answer") await accept();
      if (result.action === "decline") await decline();
    };
    void consume();
    window.addEventListener("focus", consume);
    document.addEventListener("visibilitychange", consume);
    return () => {
      window.removeEventListener("focus", consume);
      document.removeEventListener("visibilitychange", consume);
    };
  }, [call?.call_id, role, accept, decline]);

  const hangup = useCallback(async () => {
    const c = callRef.current;
    if (!c) return;
    try {
      await invoke("leave_call", { callId: c.call_id });
    } catch (err) {
      setError(String(err));
    }
    handleEnded(c.call_id);
  }, [handleEnded]);

  const endCall = useCallback(async () => {
    const c = callRef.current;
    if (!c) return;
    try {
      await invoke("end_call", { callId: c.call_id });
      handleEnded(c.call_id);
    } catch (err) {
      setError(String(err));
    }
  }, [handleEnded]);

  const toggleMic = useCallback(() => {
    if (transport === "native") {
      const next = !nativeMicOnRef.current;
      nativeMicOnRef.current = next;
      setNativeMicOn(next);
      void nativeRef.current?.setMuted(!next);
      const current = callRef.current;
      if (current) {
        void invoke("set_call_media_state", {
          callId: current.call_id,
          muted: !next,
          cameraOn: false,
          screenSharing: false,
        }).catch(() => undefined);
      }
      return;
    }
    const rtc = rtcRef.current;
    if (!rtc || !snapshot) return;
    rtc.setAudioEnabled(!snapshot.audioEnabled);
  }, [snapshot, transport]);

  const toggleCamera = useCallback(() => {
    setError(null);
    if (transport === "native") {
      setError(tr("callCameraNative"));
      return;
    }
    const rtc = rtcRef.current;
    if (!rtc || !snapshot) return;
    void rtc.setVideoEnabled(!snapshot.videoEnabled);
  }, [snapshot, transport]);

  const switchCamera = useCallback(async () => {
    await rtcRef.current?.switchCamera();
  }, []);

  const setAudioDevice = useCallback(async (deviceId: string | null) => {
    setAudioDeviceIdState(deviceId);
    audioDeviceRef.current = deviceId;
    const change = rtcRef.current?.setAudioDevice(deviceId ?? undefined);
    try {
      await invoke("set_setting", {
        key: "call_audio_device",
        value: deviceId ?? "",
      });
    } catch {
      /* settings are best-effort */
    }
    await change;
  }, []);

  const setVideoDevice = useCallback(async (deviceId: string | null) => {
    setVideoDeviceIdState(deviceId);
    videoDeviceRef.current = deviceId;
    const change = rtcRef.current?.setVideoDevice(deviceId ?? undefined);
    try {
      await invoke("set_setting", {
        key: "call_video_device",
        value: deviceId ?? "",
      });
    } catch {
      /* settings are best-effort */
    }
    await change;
  }, []);

  const setSpeakerDevice = useCallback((deviceId: string | null) => {
    setSpeakerDeviceIdState(deviceId);
    void invoke("set_setting", {
      key: "call_speaker_device",
      value: deviceId ?? "",
    }).catch(() => undefined);
  }, []);

  const getStats = useCallback(async () => {
    return (await rtcRef.current?.stats()) ?? [];
  }, []);

  const restartIce = useCallback(async () => {
    await rtcRef.current?.restartIce();
  }, []);

  const toggleScreenShare = useCallback(async () => {
    if (transport === "native") {
      setError(tr("CallOverlay205"));
      return;
    }
    const rtc = rtcRef.current;
    if (!rtc) return;
    if (rtc.screenSharing) {
      await rtc.stopScreenShare();
    } else {
      await rtc.startScreenShare();
    }
  }, [transport]);

  const minimize = useCallback(() => setMinimized(true), []);
  const expand = useCallback(() => setMinimized(false), []);
  const clearError = useCallback(() => setError(null), []);

  // The native plane has no browser media tracks, so the overlay gets a small
  // synthetic snapshot: mic state comes from the Rust session, video is off.
  const displaySnapshot: RtcSnapshot | null =
    transport === "native"
      ? {
          peers: [],
          localStream: null,
          screenStream: null,
          screenSharing: false,
          cameraAvailable: false,
          audioEnabled: nativeMicOn,
          videoEnabled: false,
          activeSpeakerId: null,
          facingMode: "user",
        }
      : snapshot;

  return {
    call,
    role,
    snapshot: displaySnapshot,
    minimized,
    error,
    transport,
    nativeSessionId,
    start,
    accept,
    decline,
    hangup,
    endCall,
    toggleScreenShare,
    toggleMic,
    toggleCamera,
    switchCamera,
    audioDeviceId,
    videoDeviceId,
    speakerDeviceId,
    setAudioDevice,
    setVideoDevice,
    setSpeakerDevice,
    getStats,
    restartIce,
    minimize,
    expand,
    clearError,
  };
}
