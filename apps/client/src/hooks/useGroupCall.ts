import { t as tr } from "../i18n.ts";
import { playCallSignal, unlockCallSounds } from "../audio";
// Owns one group-call SFU session for the local user.
//
// Unlike a 1-on-1 call the browser never offers: the SFU always sends the
// offer and the browser answers (it is ICE-Lite). The SFU also publishes three
// fixed receive m-lines — `audio`, `camera`, `screen` — and the browser binds
// its own microphone/camera tracks to those transceivers with `replaceTrack`,
// so toggling the camera never renegotiates.
//
// Stage 3Б-2б: an audio-only group call may instead run on the native
// `str0m` media plane. The Rust session speaks the same SFU signalling
// (`group_call_sdp` / `group_call_ice`) through Tauri commands, so this hook
// only forwards SDP/ICE and never touches `getUserMedia` in that mode.
//
// Remote tracks arrive in streams named `svyaz-<peer_id>`; that id is the key
// back to the participant snapshot rendered in the overlay.

import { useCallback, useEffect, useRef, useState } from "react";
import { captureMedia, isAccessError, requestAccess, reportPermissionError } from "../permissions.ts";
import { isAndroidShell } from "../androidNative";
import { invoke, isTauri, listen } from "../bridge";
import { CallSecurity, guestWarning, paused, unsupported, type Channel } from '../callSecurity';
import { FrameSession } from '../frameSession';
import {
  createGroupCallRegistry,
  createSdpQueue,
  isGroupCallEligible,
  mergeIceServers,
  mergeParticipants,
  normalizeIceServers,
  parseOfferSlots,
  peerIdFromStreamId,
  resolveIceServers,
  slotTransceiverIndex,
  type GroupCallState,
  type SendSlot,
} from "../groupCall";
import {
  selectCallTransport,
  startNativeCall,
  toNativeIceServers,
  type CallTransport,
  type NativeCallEvent,
  type NativeCallSessionHandle,
} from "../nativeCall";
import type {
  ChatE2eInfo,
  ChatView,
  EngineEvent,
  GroupCallInfo,
  GroupCallParticipant,
  IceConfigResponse,
} from "../types";
import { createCallEndDeduper, createCallSessionId } from "../callEnd";

async function callChannel(chatId: string): Promise<Channel> {
  if (!isTauri()) return invoke<Channel>('group_call_channel', { chatId });
  const { device, head, members } = await invoke<{
    device: string; head: string; members: {device: string; generation: number}[];
  }>('group_call_crypto', { chatId, action: 'init', data: {} });
  function run<T>(action: string, data: object): Promise<T> {
    return invoke<T>('group_call_crypto', { chatId, action, data: { head, ...data } });
  }
  return {
    device,
    trusted: (id, generation) => members.some(m => m.device === id && m.generation === generation),
    exchange: request => run('exchange', { request }),
    open: packet => run('open', { packet }),
    seal: (target, event) => run('seal', { target, event }),
  };
}

export interface GroupCallController {
  security: string;
  state: GroupCallState;
  /** Chat whose overlay is on screen. */
  chatId: string | null;
  participants: GroupCallParticipant[];
  /** Remote media per SFU peer id (audio + camera). */
  streams: Record<number, MediaStream>;
  /** Local microphone/camera preview. */
  localStream: MediaStream | null;
  micOn: boolean;
  cameraOn: boolean;
  minimized: boolean;
  error: string | null;
  /** Which media plane carries this call (stage 3Б-2б). */
  transport: CallTransport;
  nativeSessionId: number | null;
  /** Owner node hosting the SFU of a federated group call (stage 3B). */
  ownerNodeName: string | null;
  /** Device id of this client, used to find our own SFU peer row. */
  ownDeviceId: string | null;
  /** Participant lists of rooms we are *not* in (banner state). */
  activeCalls: Record<string, GroupCallParticipant[]>;
  join: (chatId: string) => Promise<void>;
  leave: () => Promise<void>;
  toggleMic: () => void;
  toggleCamera: () => Promise<void>;
  toggleMinimize: () => void;
  clearError: () => void;
  /** Re-read the SFU room of a chat (called when it opens). */
  refresh: (chatId: string) => Promise<void>;
  /** Forget the cached banner state of a chat without a network request. */
  clearChat: (chatId: string) => void;
}

const SEND_SLOTS: SendSlot[] = ["audio", "camera", "screen"];

/** A muted, 0.05 s WAV used only to unlock playback inside a click gesture. */
const SILENT_WAV_B64 =
  "UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAIA+AAACABAAZGF0YQAAAAA=";

/** Blob URL keeps the clip under the PWA's `media-src 'self' blob:` CSP. */
function silentWavBlobUrl(): string | null {
  if (typeof URL === "undefined" || typeof URL.createObjectURL !== "function") return null;
  try {
    const raw = atob(SILENT_WAV_B64);
    const bytes = new Uint8Array(raw.length);
    for (let index = 0; index < raw.length; index += 1) bytes[index] = raw.charCodeAt(index);
    return URL.createObjectURL(new Blob([bytes], { type: "audio/wav" }));
  } catch {
    return null;
  }
}

let audioUnlocked = false;

/**
 * iOS Safari (and the standalone PWA) only allows playback after a real user
 * gesture. Called synchronously at the top of `join()`: resuming an
 * `AudioContext` and playing a silent clip while the click is still on the
 * stack unlocks the later SFU <audio> elements.
 */
function unlockAudioPlayback(): void {
  if (audioUnlocked || typeof window === "undefined") return;
  audioUnlocked = true;
  try {
    unlockCallSounds();
  } catch {
    /* no WebAudio: the silent element below still helps */
  }
  const source = silentWavBlobUrl();
  if (!source) return;
  try {
    const element = document.createElement("audio");
    element.src = source;
    element.setAttribute("playsinline", "true");
    const release = () => {
      try {
        URL.revokeObjectURL(source);
      } catch {
        /* already revoked */
      }
    };
    void element
      .play()
      .then(() => {
        element.pause();
        release();
      })
      .catch(release);
  } catch {
    try {
      URL.revokeObjectURL(source);
    } catch {
      /* already revoked */
    }
  }
}

function parseManualIce(raw: string | null): RTCIceServer[] {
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

export function useGroupCall(meId: string | null, notifySound = true): GroupCallController {
  const soundEnabled = useRef(notifySound);
  soundEnabled.current = notifySound;
  const [state, setState] = useState<GroupCallState>("idle");
  const [chatId, setChatId] = useState<string | null>(null);
  const [participants, setParticipants] = useState<GroupCallParticipant[]>([]);
  const secure = useRef<CallSecurity | null>(null);
  const [security, setSecurity] = useState(tr("useGroupCall1560"));
  const [streams, setStreams] = useState<Record<number, MediaStream>>({});
  const [localStream, setLocalStream] = useState<MediaStream | null>(null);
  const [micOn, setMicOn] = useState(true);
  const [cameraOn, setCameraOn] = useState(false);
  const [minimized, setMinimized] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [transport, setTransport] = useState<CallTransport>("webrtc");
  const [nativeSessionId, setNativeSessionId] = useState<number | null>(null);
  const [ownDeviceId, setOwnDeviceId] = useState<string | null>(null);
  const [ownerNodeName, setOwnerNodeName] = useState<string | null>(null);
  const [activeCalls, setActiveCalls] = useState<Record<string, GroupCallParticipant[]>>({});

  const pcRef = useRef<RTCPeerConnection | null>(null);
  const chatRef = useRef<string | null>(null);
  const stateRef = useRef<GroupCallState>("idle");
  const participantsRef = useRef<GroupCallParticipant[]>([]);
  const localStreamRef = useRef<MediaStream | null>(null);
  const cameraTrackRef = useRef<MediaStreamTrack | null>(null);
  const audioTrackRef = useRef<MediaStreamTrack | null>(null);
  const streamsRef = useRef<Record<number, MediaStream>>({});
  const sdpQueueRef = useRef(createSdpQueue());
  const slotsRef = useRef<ReturnType<typeof parseOfferSlots>>([]);
  const registryRef = useRef(createGroupCallRegistry());
  const offerTimerRef = useRef<number | null>(null);
  const meRef = useRef<string | null>(meId);
  const micOnRef = useRef(true);
  const transportRef = useRef<CallTransport>("webrtc");
  const cameraBusyRef = useRef(false);

  // Native session state. `joined` gates outgoing ICE until the SFU has
  // accepted us; offers/candidates that arrive earlier are buffered.
  const nativeRef = useRef<NativeCallSessionHandle | null>(null);
  const nativeIceTimerRef = useRef<number | null>(null);
  const nativeConnectedRef = useRef(false);
  const nativeFallbackRef = useRef(false);
  const joinedRef = useRef(false);
  const groupIceRef = useRef<RTCIceServer[]>([]);
  const pendingNativeOfferRef = useRef<string | null>(null);
  const pendingNativeIceRef = useRef<string[]>([]);
  const pendingLocalIceRef = useRef<string[]>([]);
  // Set by the native event handler, called from `joinNative`: the indirection
  // keeps the callback captured by Rust from going stale across renders.
  const fallbackRef = useRef<(reason: string) => void>(() => undefined);
  const ownDeviceIdRef = useRef<string | null>(null);

  meRef.current = meId;
  stateRef.current = state;
  chatRef.current = chatId;
  participantsRef.current = participants;
  micOnRef.current = micOn;

  const clearOfferTimer = () => {
    if (offerTimerRef.current !== null) {
      window.clearTimeout(offerTimerRef.current);
      offerTimerRef.current = null;
    }
  };

  const clearNativeIceTimer = () => {
    if (nativeIceTimerRef.current !== null) {
      window.clearTimeout(nativeIceTimerRef.current);
      nativeIceTimerRef.current = null;
    }
  };

  const publishActiveCalls = () => {
    setActiveCalls(Object.fromEntries(registryRef.current.entries()));
  };

  /**
   * Rebuilds the local preview from the current microphone track plus an
   * optional camera track. The SFU gets tracks through `replaceTrack`, but the
   * own tile shows `localStream`, so the camera has to live inside it too.
   */
  const publishLocalStream = (videoTrack: MediaStreamTrack | null) => {
    const audio = localStreamRef.current?.getAudioTracks() ?? [];
    const tracks: MediaStreamTrack[] = [...audio];
    if (videoTrack) tracks.push(videoTrack);
    const stream = new MediaStream(tracks);
    localStreamRef.current = stream;
    setLocalStream(stream);
  };

  const generation = useRef(0);
  // Unlike joinedRef, this survives a native → WebRTC handoff in the same room.
  const soundSession = useRef<string | null>(null);
  const endedSessionsRef = useRef(createCallEndDeduper());
  const teardown = useCallback(() => {
    generation.current++;
    soundSession.current = null;
    secure.current?.close();
    secure.current = null;
    setSecurity(tr("useGroupCall1560"));
    stateRef.current = "idle";
    clearOfferTimer();
    clearNativeIceTimer();
    const native = nativeRef.current;
    nativeRef.current = null;
    if (native) void native.stop();
    nativeFallbackRef.current = false;
    nativeConnectedRef.current = false;
    joinedRef.current = false;
    pendingNativeOfferRef.current = null;
    pendingNativeIceRef.current = [];
    pendingLocalIceRef.current = [];
    transportRef.current = "webrtc";
    setTransport("webrtc");
    ownDeviceIdRef.current = null;
    setOwnDeviceId(null);
    setOwnerNodeName(null);
    if (pcRef.current) {
      pcRef.current.onicecandidate = null;
      pcRef.current.ontrack = null;
      pcRef.current.onconnectionstatechange = null;
      try {
        pcRef.current.close();
      } catch {
        /* already closed */
      }
      pcRef.current = null;
    }
    for (const track of localStreamRef.current?.getTracks() ?? []) {
      track.stop();
    }
    cameraTrackRef.current?.stop();
    audioTrackRef.current?.stop();
    localStreamRef.current = null;
    cameraTrackRef.current = null;
    audioTrackRef.current = null;
    streamsRef.current = {};
    slotsRef.current = [];
    sdpQueueRef.current = createSdpQueue();
    setLocalStream(null);
    setStreams({});
    setCameraOn(false);
    setParticipants([]);
  }, []);

  const finish = useCallback(
    (notifyServer: boolean, signal: "ended" | "dropped" = "ended") => {
      const current = chatRef.current;
      const sessionId = soundSession.current;
      if (sessionId && !endedSessionsRef.current.claim(sessionId)) return;
      if (sessionId && soundEnabled.current) playCallSignal(signal);
      if (notifyServer && current) {
        void invoke("group_call_leave", { chatId: current }).catch(() => undefined);
      }
      if (current) {
        if (notifyServer) {
          // We are leaving a room that may still be running: keep the banner
          // for the others instead of clearing the whole call registry. Only
          // our own device row goes away — our other devices, and everyone
          // else, must stay visible.
          const own = ownDeviceIdRef.current;
          const remaining = (registryRef.current.get(current) ?? []).filter(
            (participant) =>
              participant.user_id !== meRef.current ||
              (own !== null && participant.device_id !== own),
          );
          if (remaining.length > 0) registryRef.current.set(current, remaining);
          else registryRef.current.clear(current);
        } else {
          registryRef.current.clear(current);
        }
      }
      teardown();
      chatRef.current = null;
      setChatId(null);
      setState("idle");
      setMinimized(false);
      publishActiveCalls();
      void invoke("set_call_active", { active: false }).catch(() => undefined);
    },
    [teardown],
  );

  const handleOffer = useCallback(
    async (chat: string, sdp: string) => {
      const pc = pcRef.current;
      if (!pc || chatRef.current !== chat) return;
      await sdpQueueRef.current.run(async () => {
        if (pcRef.current !== pc) return;
        const protection = secure.current;
        if (protection) {
          sdp = sdp.replace(/^a=extmap:[^\r\n]*ssrc-audio-level[^\r\n]*\r?\n/gm, '');
          if (/^a=(?:simulcast|rid):/m.test(sdp)) throw Error();
        }
        await pc.setRemoteDescription({ type: "offer", sdp });
        if (pcRef.current !== pc) return;
        const slots = parseOfferSlots(sdp);
        slotsRef.current = slots;
        const transceivers = pc.getTransceivers();
        if (protection) {
          const sections = sdp.split(/^m=/m).slice(1);
          if (sections.length !== transceivers.length || !SEND_SLOTS.every((slot,i) => slots[i] === slot)) throw Error();
          for (const [i,t] of transceivers.entries()) {
            const section = sections[i];
            if (/^a=inactive\s*$/m.test(section) || /^(audio|video) 0 /.test(section) && !section.includes('a=bundle-only')) {
              if (i < 3) throw Error();
              continue;
            }
            const audio = section.startsWith('audio ');
            const codecs = RTCRtpSender.getCapabilities(audio ? 'audio' : 'video')?.codecs.filter(c =>
              c.mimeType.toLowerCase() === (audio ? 'audio/opus' : 'video/vp8'));
            if (!codecs?.length || !new RegExp(`^a=rtpmap:\\d+ ${audio ? 'opus/48000' : 'VP8/90000'}`, 'im').test(section)) throw Error();
            t.setCodecPreferences(codecs);
            if (i < 3) {
              if (!/^a=recvonly\s*$/m.test(section)) throw Error();
              protection.attach(t.sender, `self:${slots[i]}`);
            } else {
              const source = /^a=msid:svyaz-(\d+) (audio|camera|screen)\s*$/m.exec(section);
              if (!source || (source[2] === 'audio') !== audio || !/^a=sendonly\s*$/m.test(section)) throw Error();
              t.direction = 'recvonly';
              protection.attach(t.receiver, `${source[1]}:${source[2]}`);
            }
          }
        }
        // The SFU offers `recvonly` slots. An answer without an explicit
        // `sendonly` may be rendered as `inactive` by Safari/WebView, which
        // silently stops our RTP — set the direction before createAnswer().
        for (const slot of SEND_SLOTS) {
          const transceiver = transceivers[slotTransceiverIndex(slots, slot)];
          if (transceiver) transceiver.direction = "sendonly";
        }
        // Bind the microphone to the `audio` m-line.
        const audioTrack = audioTrackRef.current;
        if (audioTrack) {
          const transceiver = transceivers[slotTransceiverIndex(slots, "audio")];
          if (transceiver && transceiver.sender.track !== audioTrack) await transceiver.sender.replaceTrack(audioTrack);
        }
        const cameraTrack = cameraTrackRef.current;
        if (cameraTrack) {
          const transceiver = transceivers[slotTransceiverIndex(slots, "camera")];
          if (transceiver && transceiver.sender.track !== cameraTrack) await transceiver.sender.replaceTrack(cameraTrack);
        }
        const answer = await pc.createAnswer();
        if (protection && (!answer.sdp || /a=rtpmap:\d+ (?!opus\/48000|VP8\/90000|rtx\/90000)/i.test(answer.sdp))) throw Error();
        await pc.setLocalDescription(answer);
        await invoke("group_call_sdp", {
          chatId: chat,
          sdp: answer.sdp ?? "",
          kind: "answer",
        });
      });
    },
    [],
  );

  /** WebRTC path for the SFU room (also used after a native fallback). */
  const joinWebRtc = useCallback(
    async (target: string, iceServers: RTCIceServer[], rejoin: boolean) => {
      const attempt = generation.current;
      transportRef.current = "webrtc";
      setTransport("webrtc");
      if (rejoin) {
        // The SFU only offers after a join; leave first so it treats this as a
        // fresh peer instead of a duplicate m-line set.
        await invoke("group_call_leave", { chatId: target }).catch(() => undefined);
        if (attempt !== generation.current) return;
      }
      pcRef.current?.close();
      pcRef.current = null;
      joinedRef.current = false;

      const local = localStreamRef.current ?? await captureMedia({ audio: true });
      if (attempt !== generation.current) {
        for (const track of local.getTracks()) track.stop();
        return;
      }
      const audioTrack = local.getAudioTracks()[0] ?? null;
      localStreamRef.current = local;
      audioTrackRef.current = audioTrack;
      setLocalStream(local);
      setMicOn(audioTrack?.enabled ?? true);
      micOnRef.current = audioTrack?.enabled ?? true;
      publishLocalStream(null);

      const pc = new RTCPeerConnection({ iceServers });
      pcRef.current = pc;
      chatRef.current = target;
      setChatId(target);
      slotsRef.current = [];
      sdpQueueRef.current = createSdpQueue();

      pc.onicecandidate = (event) => {
        const candidate = event.candidate?.candidate;
        if (!candidate) return;
        void invoke("group_call_ice", { chatId: target, candidate }).catch(() => undefined);
      };
      pc.ontrack = (event) => {
        const stream = event.streams[0];
        const peerId = peerIdFromStreamId(stream?.id);
        if (peerId === null) return;
        const target2 = streamsRef.current[peerId] ?? stream ?? new MediaStream();
        const tracks = stream ? stream.getTracks() : [event.track];
        for (const track of tracks) {
          if (!target2.getTracks().includes(track)) target2.addTrack(track);
        }
        streamsRef.current = { ...streamsRef.current, [peerId]: target2 };
        setStreams(streamsRef.current);
      };
      pc.onconnectionstatechange = () => {
        if (pcRef.current !== pc) return;
        if (pc.connectionState === "connected") {
          clearOfferTimer();
          setState("active");
        } else if (pc.connectionState === 'disconnected') {
          clearOfferTimer();
          offerTimerRef.current = window.setTimeout(() => {
            if (pcRef.current === pc && pc.connectionState === 'disconnected') finish(true, 'dropped');
          }, 15_000);
        } else if (pc.connectionState === "failed" || pc.connectionState === 'closed') {
          setError(tr("useGroupCall1561"));
          finish(true, "dropped");
        }
      };

      secure.current?.start();
      await invoke("group_call_join", { chatId: target, challenge: secure.current?.challenge });
      if (attempt !== generation.current) return;
      joinedRef.current = true;
      soundSession.current = createCallSessionId(target, attempt);
      void invoke("set_call_active", { active: true }).catch(() => undefined);
      clearOfferTimer();
      offerTimerRef.current = window.setTimeout(() => {
        if (pcRef.current === pc && pc.connectionState !== 'connected') {
          setError(tr("useGroupCall1562"));
          finish(true, "dropped");
        }
      }, 15_000);
    },
    [finish],
  );

  const handleNativeEvent = useCallback((target: string, event: NativeCallEvent) => {
    switch (event.type) {
      case "local_sdp":
        void invoke("group_call_sdp", {
          chatId: target,
          sdp: event.sdp,
          kind: event.kind,
        }).catch(() => undefined);
        break;
      case "local_ice":
        if (joinedRef.current) {
          void invoke("group_call_ice", { chatId: target, candidate: event.candidate }).catch(
            () => undefined,
          );
        } else {
          pendingLocalIceRef.current.push(event.candidate);
        }
        break;
      case "ice_state":
        if (event.state === "connected" || event.state === "completed") {
          nativeConnectedRef.current = true;
          clearNativeIceTimer();
          if (stateRef.current !== "active") setState("active");
        } else if (event.state === 'disconnected' && nativeConnectedRef.current) {
          clearNativeIceTimer();
          nativeIceTimerRef.current = window.setTimeout(() => fallbackRef.current(tr('useCall1552')), 7000);
        } else if (event.state === 'failed' || event.state === 'closed' || event.state === 'disconnected') {
          fallbackRef.current(tr("useCall1552"));
        }
        break;
      case "error":
        fallbackRef.current(event.message || tr("useCall1553"));
        break;
      case "audio_level":
        break;
    }
  }, []);

  const fallbackFromNative = useCallback(
    async (reason: string) => {
      if (nativeFallbackRef.current) return;
      const attempt = generation.current;
      nativeFallbackRef.current = true;
      clearNativeIceTimer();
      const native = nativeRef.current;
      nativeRef.current = null;
      if (native) await native.stop();
      if (attempt !== generation.current) return;
      // Stopping the native plane must not look like the end of the call: the
      // WebRTC SFU room below continues, so keep the cold-tray guard set (N1).
      void invoke("set_call_active", { active: true }).catch(() => undefined);
      joinedRef.current = false;
      pendingNativeOfferRef.current = null;
      pendingNativeIceRef.current = [];
      pendingLocalIceRef.current = [];
      transportRef.current = "webrtc";
      setTransport("webrtc");
      setError(
        tr("useCall1554", { v0: reason }),
      );
      const target = chatRef.current;
      if (!target) return;
      try {
        await joinWebRtc(target, groupIceRef.current, true);
      } catch {
        if (attempt === generation.current) finish(true, 'dropped');
      }
    },
    [finish, joinWebRtc],
  );

  fallbackRef.current = (reason: string) => {
    void fallbackFromNative(reason);
  };

  /** Native plane for the SFU room: Rust owns mic/speakers and str0m. */
  const joinNative = useCallback(
    async (target: string, iceServers: RTCIceServer[]) => {
      const attempt = generation.current;
      transportRef.current = "native";
      setTransport("native");
      nativeFallbackRef.current = false;
      nativeConnectedRef.current = false;
      joinedRef.current = false;
      pendingNativeOfferRef.current = null;
      pendingNativeIceRef.current = [];
      pendingLocalIceRef.current = [];

      const handle = await startNativeCall({
        mode: "sfu",
        iceServers: toNativeIceServers(iceServers),
        onEvent: (event) => {
          if (attempt === generation.current) handleNativeEvent(target, event);
        },
      }).catch(() => null);
      if (attempt !== generation.current) {
        if (handle && !nativeRef.current) await handle.stop();
        return;
      }
      if (!handle) {
        // The Rust plane did not start at all: the room can still run on
        // WebRTC, so nobody loses the call over a broken beta switch.
        nativeFallbackRef.current = true;
        transportRef.current = "webrtc";
        setTransport("webrtc");
        setError(tr("useGroupCall1563"));
        await joinWebRtc(target, iceServers, false);
        return;
      }
      // The user left (or the room switched) while Rust was starting; a stale
      // stop would kill the session that replaced this one.
      if (chatRef.current !== target || stateRef.current === "idle") {
        if (nativeRef.current === null) await handle.stop();
        return;
      }
      nativeRef.current = handle;
      setNativeSessionId(handle.sessionId);
      nativeIceTimerRef.current = window.setTimeout(() => {
        if (!nativeConnectedRef.current) {
          void fallbackFromNative(tr("useCall1555"));
        }
      }, 7_000);

      await invoke("group_call_join", { chatId: target });
      if (attempt !== generation.current) return;
      joinedRef.current = true;
      soundSession.current = createCallSessionId(target, attempt);

      // The SFU offer can arrive while `group_call_join` is still in flight.
      const offer = pendingNativeOfferRef.current;
      pendingNativeOfferRef.current = null;
      if (offer) await handle.applySdp("offer", offer).catch(() => undefined);
      if (attempt !== generation.current) return;
      for (const candidate of pendingNativeIceRef.current) {
        void handle.addIce(candidate).catch(() => undefined);
      }
      pendingNativeIceRef.current = [];
      for (const candidate of pendingLocalIceRef.current) {
        void invoke("group_call_ice", { chatId: target, candidate }).catch(() => undefined);
      }
      pendingLocalIceRef.current = [];

      void invoke("set_call_active", { active: true }).catch(() => undefined);
      clearOfferTimer();
      offerTimerRef.current = window.setTimeout(() => {
        if (stateRef.current !== "active") {
          setError(tr("useGroupCall1562"));
          finish(true, "dropped");
        }
      }, 15_000);
    },
    [fallbackFromNative, finish, handleNativeEvent, joinWebRtc],
  );

  const join = useCallback(
    async (target: string) => {
      if (stateRef.current !== "idle") return;
      const attempt = ++generation.current;
      stateRef.current = "joining";
      // Must run synchronously in the click handler for iOS Safari PWA.
      unlockAudioPlayback();
      setState("joining");
      setError(null);
      setMinimized(false);
      nativeFallbackRef.current = false;
      nativeConnectedRef.current = false;
      joinedRef.current = false;
      transportRef.current = "webrtc";
      setTransport("webrtc");
      ownDeviceIdRef.current = null;
      setOwnDeviceId(null);
      setOwnerNodeName(null);
      let requiresProtection = false;
      try {
        const info = await invoke<GroupCallInfo>('get_group_call', { chatId: target });
        requiresProtection = !!info.requires_frame_e2ee;
        if (attempt !== generation.current) return;
        if (info.requires_frame_e2ee) {
          if (!FrameSession.supported()) throw Error(unsupported);
          const channel = await callChannel(target);
          if (attempt !== generation.current) return;
          const fail = () => {
            if (attempt !== generation.current) return;
            finish(true, "dropped");
            setError(paused);
          };
          const frames = new FrameSession(fail, () => secure.current?.rekey());
          secure.current = new CallSecurity(channel, frames, setSecurity, fail);
          await frames.init();
          if (attempt !== generation.current) return;
        } else {
          if (!window.confirm(tr("useGroupCall1564", { v0: guestWarning }))) { teardown(); setState('idle'); return; }
          setSecurity(guestWarning);
        }
        let fromServer = [] as IceConfigResponse["ice_servers"];
        try {
          const config = await invoke<IceConfigResponse>("ice_config");
          fromServer = config.ice_servers ?? [];
        } catch {
          /* fall back to the manual list */
        }
        if (attempt !== generation.current) return;
        const manual = parseManualIce(
          await invoke<string | null>("get_setting", { key: "ice_servers" }).catch(() => null),
        );
        if (attempt !== generation.current) return;
        // Stage 3B: a federated group call is relayed by the owner node, whose
        // ephemeral TURN credentials are not in `ice_config` of this node. Fetch
        // the room from this node (which proxies an S2S `group_call.config`) so
        // the peer connection is built with the right relay the first time.
        const ownerIce = info.ice_servers ?? [];
        setOwnerNodeName(info.owner_node_name ?? null);
        if (attempt !== generation.current) return;
        const iceServers = mergeIceServers(
          resolveIceServers(fromServer, manual),
          normalizeIceServers(ownerIce),
        );
        groupIceRef.current = iceServers;

        chatRef.current = target;
        setChatId(target);

        // Own SFU row is matched by device id (one user may have several
        // devices in the room); the best-effort lookup never blocks the join.
        void invoke<ChatE2eInfo>("chat_e2e_info", { chatId: target })
          .then((info) => {
            if (attempt !== generation.current || chatRef.current !== target) return;
            const own = info.members
              .find((member) => member.is_me)
              ?.devices.find((device) => device.is_me)?.device_id;
            ownDeviceIdRef.current = own ?? null;
            setOwnDeviceId(own ?? null);
          })
          .catch(() => undefined);

        const nativeEnabled =
          isTauri() && (await invoke<boolean>("native_call_get_enabled").catch(() => false));
        if (attempt !== generation.current) return;
        const choice = selectCallTransport({
          isTauri: isTauri(),
          nativeEnabled,
          isVideo: false,
          isScreenShare: false,
          isGroupSfu: true,
          isLegacyMesh: false,
        });

        if (choice === "native" && !secure.current) {
          if (isAndroidShell()) {
            const permission = await requestAccess("microphone");
            if (attempt !== generation.current) return;
            if (permission !== "granted") {
              reportPermissionError("microphone", permission);
              throw new Error("Permission denied");
            }
          }
          await joinNative(target, iceServers);
        } else {
          await joinWebRtc(target, iceServers, false);
        }
      } catch (reason) {
        if (attempt !== generation.current) return;
        teardown();
        chatRef.current = null;
        setChatId(null);
        setState("idle");
        if (isAccessError(reason)) return;
        const message =
          reason instanceof Error ? reason.message : tr("useGroupCall1565");
        setError(
          /Permission|NotAllowed|Security/i.test(message)
            ? tr("useGroupCall1566")
            : requiresProtection ? unsupported : tr("useGroupCall1567"),
        );
      }
    },
    [joinNative, joinWebRtc, teardown, finish],
  );

  const leave = useCallback(async () => {
    if (stateRef.current === "idle") return;
    finish(true);
  }, [finish]);

  const toggleMic = useCallback(() => {
    const current = chatRef.current;
    if (transportRef.current === "native") {
      const next = !micOnRef.current;
      micOnRef.current = next;
      setMicOn(next);
      const native = nativeRef.current;
      if (native) void native.setMuted(!next);
      if (current) {
        void invoke("group_call_state", {
          chatId: current,
          muted: !next,
          video: null,
          screen: null,
          audioLevel: null,
        }).catch(() => undefined);
      }
      return;
    }
    const track = audioTrackRef.current;
    if (!track) return;
    track.enabled = !track.enabled;
    micOnRef.current = track.enabled;
    setMicOn(track.enabled);
    if (current) {
      void invoke("group_call_state", {
        chatId: current,
        muted: !track.enabled,
        video: null,
        screen: null,
        audioLevel: null,
      }).catch(() => undefined);
    }
  }, []);

  const toggleCamera = useCallback(async () => {
    if (transportRef.current === "native") {
      setError(tr("GroupCallOverlay519"));
      return;
    }
    // Double-tapping the camera button used to open two getUserMedia streams
    // and leak one of them; one toggle at a time is enough.
    if (cameraBusyRef.current) return;
    const pc = pcRef.current;
    const current = chatRef.current;
    if (!pc || !current) return;
    cameraBusyRef.current = true;
    try {
      if (cameraTrackRef.current) {
        const cameraTrack = cameraTrackRef.current;
        const transceiver = pc.getTransceivers()[slotTransceiverIndex(slotsRef.current, "camera")];
        if (transceiver) transceiver.direction = "sendonly";
        secure.current?.rekey();
        await transceiver?.sender.replaceTrack(null).catch(() => undefined);
        cameraTrack.stop();
        cameraTrackRef.current = null;
        publishLocalStream(null);
        setCameraOn(false);
        void invoke("group_call_state", {
          chatId: current,
          muted: null,
          video: false,
          screen: null,
          audioLevel: null,
        }).catch(() => undefined);
        return;
      }
      const media = await captureMedia({ video: true });
      if (pcRef.current !== pc) {
        media.getTracks().forEach(track => track.stop());
        return;
      }
      const track = media.getVideoTracks()[0];
      if (!track) throw new Error(tr("PhotoCameraModal898"));
      cameraTrackRef.current = track;
      const transceiver = pc.getTransceivers()[slotTransceiverIndex(slotsRef.current, "camera")];
      if (transceiver) {
        // Keep the negotiated m-line sending; only the track changes.
        transceiver.direction = "sendonly";
        secure.current?.rekey();
        await transceiver.sender.replaceTrack(track);
      } else {
        if (secure.current) { track.stop(); throw Error(); }
        pc.addTrack(track, media);
      }
      publishLocalStream(track);
      setCameraOn(true);
      void invoke("group_call_state", {
        chatId: current,
        muted: null,
        video: true,
        screen: null,
        audioLevel: null,
      }).catch(() => undefined);
    } catch (error) {
      cameraTrackRef.current?.stop();
      cameraTrackRef.current = null;
      publishLocalStream(null);
      setCameraOn(false);
      if (!isAccessError(error)) setError(tr("GuestCall555"));
    } finally {
      cameraBusyRef.current = false;
    }
  }, []);

  const toggleMinimize = useCallback(() => setMinimized((value) => !value), []);
  const clearError = useCallback(() => setError(null), []);

  const refresh = useCallback(async (target: string) => {
    try {
      const info = await invoke<GroupCallInfo>("get_group_call", { chatId: target });
      if (info.active && info.participants.length > 0) {
        registryRef.current.set(target, info.participants);
        if (chatRef.current === target) {
          setParticipants((prev) => mergeParticipants(prev, info.participants));
        }
      } else {
        registryRef.current.clear(target);
      }
      publishActiveCalls();
    } catch {
      /* offline or a direct chat — no banner */
    }
  }, []);

  const clearChat = useCallback((target: string) => {
    registryRef.current.clear(target);
    publishActiveCalls();
  }, []);

  // Engine events: SFU signalling for our room, participant snapshots for every
  // chat we are watching.
  useEffect(() => {
    const unlisten = listen<EngineEvent>("engine-event", (event) => {
      const e = event.payload;
      switch (e.type) {
        case 'connection':
          // The SFU membership belongs to this WebSocket session.
          if (!e.data.online && chatRef.current) finish(false, 'dropped');
          break;
        case "group_call_participants": {
          const target = e.data.chat_id;
          const list = e.data.participants;
          registryRef.current.set(target, list);
          if (chatRef.current === target) {
            secure.current?.participants(list);
            setParticipants((prev) => mergeParticipants(prev, list));
          }
          // A participant that left must not keep its MediaStream (and its
          // decoders) alive in the overlay map.
          const alive = new Set(list.map((participant) => participant.peer_id));
          let removed = false;
          for (const key of Object.keys(streamsRef.current)) {
            const peerId = Number(key);
            if (alive.has(peerId)) continue;
            for (const track of streamsRef.current[peerId]?.getTracks() ?? []) {
              try {
                track.stop();
              } catch {
                /* already ended */
              }
            }
            delete streamsRef.current[peerId];
            removed = true;
          }
          if (removed) setStreams({ ...streamsRef.current });
          publishActiveCalls();
          break;
        }
        case "group_call_config": {
          // The owner node of a federated group call mints per-call TURN
          // credentials; a rejoin (`handleOffer`) reuses `groupIceRef`, so keep
          // it in sync and surface the owner badge.
          setOwnerNodeName(e.data.owner_node_name ?? null);
          const extra = normalizeIceServers(e.data.ice_servers ?? []);
          if (extra.length > 0) {
            groupIceRef.current = mergeIceServers(groupIceRef.current, extra);
          }
          break;
        }
        case "group_call_sdp": {
          if (e.data.chat_id !== chatRef.current) return;
          if (e.data.kind !== "offer") return;
          if (transportRef.current === "native") {
            const handle = nativeRef.current;
            if (handle) {
              void handle
                .applySdp("offer", e.data.sdp)
                .catch(() => setError(tr("useGroupCall1568")));
            } else {
              pendingNativeOfferRef.current = e.data.sdp;
            }
            return;
          }
          const attempt = generation.current;
          void handleOffer(e.data.chat_id, e.data.sdp).catch(() => {
            if (attempt !== generation.current) return;
            if (secure.current) { finish(true, "dropped"); setError(paused); return; }
            setError(tr("useGroupCall1568"));
          });
          break;
        }
        case "group_call_ice": {
          if (e.data.chat_id !== chatRef.current) return;
          if (transportRef.current === "native") {
            const handle = nativeRef.current;
            if (handle) void handle.addIce(e.data.candidate).catch(() => undefined);
            else pendingNativeIceRef.current.push(e.data.candidate);
            return;
          }
          const pc = pcRef.current;
          if (!pc) return;
          // The relay forwards only the candidate line. With BUNDLE every
          // candidate belongs to m-line 0, and passing both `sdpMid` and
          // `sdpMLineIndex` as null makes Chrome throw a TypeError.
          void pc
            .addIceCandidate({ candidate: e.data.candidate, sdpMLineIndex: 0 })
            .catch(() => undefined);
          break;
        }
        case "group_call_ended": {
          const target = e.data.chat_id;
          registryRef.current.clear(target);
          publishActiveCalls();
          if (chatRef.current === target) {
            finish(false, "ended");
            setError(tr("useGroupCall1569"));
          }
          break;
        }
        case "group_call_error": {
          // The server refused the room (a channel, a direct chat, a disabled
          // SFU). Stop waiting immediately instead of letting the 15 s join
          // timeout report «Сервер не ответил» for a clear server refusal.
          if (stateRef.current === "idle") break;
          const message = e.data.message || tr("useGroupCall1570");
          setError(secure.current || message.includes('<') ? unsupported : message);
          finish(false, "dropped");
          break;
        }
        default:
          break;
      }
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [finish, handleOffer]);

  // Leaving the account always drops the session.
  useEffect(() => {
    if (!meId && stateRef.current !== "idle") finish(false);
  }, [meId, finish]);

  useEffect(() => () => teardown(), [teardown]);

  return {
    state,
    security,
    chatId,
    participants,
    streams,
    localStream,
    micOn,
    cameraOn,
    minimized,
    error,
    transport,
    nativeSessionId,
    ownDeviceId,
    ownerNodeName,
    activeCalls,
    join,
    leave,
    toggleMic,
    toggleCamera,
    toggleMinimize,
    clearError,
    refresh,
    clearChat,
  };
}

/** Convenience for the banner: only groups may show a call at all. */
export function chatSupportsGroupCall(chat: Pick<ChatView, "kind" | "is_official"> | null): boolean {
  return !!chat && isGroupCallEligible(chat);
}
