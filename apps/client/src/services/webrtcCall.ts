import { t as tr } from "../i18n.ts";
// P2P WebRTC mesh for one call room.
//
// The relay only carries signalling (SDP + ICE strings) and room membership; all
// audio/video flows directly between browsers/WebViews. One `WebRtcCall` owns the
// local MediaStream, one `RTCPeerConnection` per remote participant and the
// cleanup that stops every track when the call ends.
//
// Glare-free rule: among two joined participants, only the one with the smaller
// `user_id` creates the initial Offer. Screen-sharing renegotiation from either
// side is resolved with the same tie-breaker: on a local/remote offer collision
// the smaller id keeps its offer and the larger one rolls back and answers.

import { fallbackWaveform } from "../audio";
import {
  androidScreenCaptureSupported,
  startAndroidScreenCapture,
} from "./androidScreenCapture";
import type { CallKind, CallPeerView, CallSignal } from "../types";
import { diag } from "../diagnostics";
import { switchCameraTrack, type Facing } from "./cameraSwitch";
import { captureMedia, isAccessError } from "../permissions.ts";

export interface RtcSnapshot {
  peers: CallPeerView[];
  localStream: MediaStream | null;
  screenStream: MediaStream | null;
  screenSharing: boolean;
  cameraAvailable: boolean;
  audioEnabled: boolean;
  videoEnabled: boolean;
  /** Loudest remote participant right now (null when everyone is silent). */
  activeSpeakerId: string | null;
  /** Which camera is active; the preview is mirrored only for `user`. */
  facingMode: Facing;
}

export interface RtcDebugPeer {
  userId: string;
  connectionState: string;
  iceConnectionState: string;
  iceGatheringState: string;
  signalingState: string;
  senders: (string | null)[];
  receivers: string[];
}

export interface RtcDebugInfo {
  callId: string;
  kind: CallKind;
  screenSharing: boolean;
  localTracks: { kind: string; enabled: boolean; readyState: string }[];
  peers: RtcDebugPeer[];
}

export interface CallMediaFlags {
  muted: boolean;
  camera_on: boolean;
  screen_sharing: boolean;
}

interface Handlers {
  onSignal: (toUserId: string, signal: CallSignal) => void;
  onChange: (snapshot: RtcSnapshot) => void;
  onError: (message: string) => void;
  onMediaState: (flags: CallMediaFlags) => void;
}

interface Options {
  initialCapture?: Promise<MediaStream>;
  callId: string;
  myId: string;
  kind: CallKind;
  iceServers: RTCIceServer[];
  /** Pinned microphone / camera device id (optional). */
  audioDeviceId?: string;
  videoDeviceId?: string;
  handlers: Handlers;
}

export interface RtcPeerStats {
  userId: string;
  connection: string;
  rttMs: number | null;
  packetLoss: number | null;
}

interface PeerMedia {
  audio: boolean;
  video: boolean;
}

/**
 * `getUserMedia` normally settles in well under a second. A stalled camera (host
 * webcam unplugged, driver busy, emulator frame source gone) can leave the promise
 * pending forever, which would freeze the whole call before any peer is created.
 * Bail out and let the caller fall back to audio + receive-only video.
 */
const MEDIA_TIMEOUT_MS = 8_000;

/** The user dismissed the OS screen picker: do not retry or show an error. */
function isCaptureCancelled(err: unknown): boolean {
  const name =
    typeof err === "object" && err !== null && "name" in err
      ? String((err as { name: unknown }).name)
      : "";
  return name === "NotAllowedError" || name === "AbortError";
}

function videoConstraints(facingMode?: "user" | "environment"): MediaTrackConstraints {
  const base: MediaTrackConstraints = {
    width: { ideal: 640 },
    height: { ideal: 480 },
    frameRate: { ideal: 24 },
  };
  if (facingMode) base.facingMode = { ideal: facingMode };
  return base;
}

function callConstraints(kind: CallKind, mic?: string, camera?: string): MediaStreamConstraints {
  return {
    audio: mic ? { deviceId: { exact: mic } } : true,
    video: kind !== "video" ? false : camera
      ? { ...videoConstraints(), deviceId: { exact: camera } }
      : videoConstraints(),
  };
}

// WebKit needs the user gesture before ICE and room setup. Hand ownership to
// exactly one matching call, or release late tracks if setup fails or stalls.
export function beginCallCapture(chatId: string, kind: CallKind, mic?: string, camera?: string) {
  const capture = captureMedia(callConstraints(kind, mic, camera));
  void capture.catch(() => undefined);
  let pending = true;
  const timer = window.setTimeout(dispose, 15000);
  function dispose() {
    if (!pending) return;
    pending = false;
    window.clearTimeout(timer);
    void capture.then(stream => stream.getTracks().forEach(t => t.stop()), () => undefined);
  }
  return {
    dispose,
    take(chat: string, requested: CallKind) {
      if (!pending || chat !== chatId || requested !== kind) return undefined;
      pending = false;
      window.clearTimeout(timer);
      return capture;
    },
  };
}

function screenConstraints(): MediaStreamConstraints {
  return {
    video: { frameRate: { ideal: 20, max: 30 } },
    audio: true,
  };
}

// Old clients can accept an m=video for screen sharing but hide cameras in
// audio calls. Advertise UI support separately, using an optional SDP attribute.
const CAMERA_CAPABILITY = "a=x-svyaz-camera:1";

function advertiseCamera(sdp: string, enabled: boolean): string {
  return enabled && /^m=video /m.test(sdp) ? sdp.replace(/^m=/m, `${CAMERA_CAPABILITY}\r\nm=`) : sdp;
}

export class WebRtcCall {
  readonly callId: string;
  readonly kind: CallKind;

  private readonly myId: string;
  private readonly iceServers: RTCIceServer[];
  private readonly handlers: Handlers;
  private audioDeviceId?: string;
  private videoDeviceId?: string;

  private localStream: MediaStream | null = null;
  private readonly pcs = new Map<string, RTCPeerConnection>();
  private readonly remoteStreams = new Map<string, MediaStream>();
  private readonly pendingCandidates = new Map<string, RTCIceCandidateInit[]>();
  private readonly offered = new Set<string>();
  private readonly negotiating = new Set<string>();
  private readonly peerMedia = new Map<string, PeerMedia>();
  private readonly cameraPeers = new WeakSet<RTCPeerConnection>();

  private audioEnabled = true;
  private videoEnabled = true;
  private cameraAvailable = true;
  private facingMode: Facing = "user";
  private switchingCamera = false;
  private switchingMicrophone = false;
  private stopped = false;
  private readonly mediaReady: Promise<void>;

  private screenStream: MediaStream | null = null;
  private screenTrack: MediaStreamTrack | null = null;
  private screenStop: (() => void) | null = null;
  private screenStarting = false;
  private cameraTrackBeforeShare: MediaStreamTrack | null = null;
  private cameraWasEnabled = true;

  // Active-speaker detection: one analyser per remote audio track. The server
  // never sees any of this; levels stay in the browser.
  private audioCtx: AudioContext | null = null;
  private readonly analysers = new Map<
    string,
    { analyser: AnalyserNode; source: MediaStreamAudioSourceNode; buffer: Float32Array<ArrayBuffer> }
  >();
  private speakerTimer: number | null = null;
  private activeSpeakerId: string | null = null;

  constructor(options: Options) {
    this.callId = options.callId;
    this.kind = options.kind;
    this.myId = options.myId;
    this.iceServers = options.iceServers;
    this.handlers = options.handlers;
    this.audioDeviceId = options.audioDeviceId;
    this.videoDeviceId = options.videoDeviceId;
    this.videoEnabled = options.kind === "video";
    this.mediaReady = this.acquireMedia(options.initialCapture);
  }

  /** Resolves once getUserMedia has settled (successfully or with a fallback). */
  async start(): Promise<void> {
    await this.mediaReady;
    // Announce the initial mic/camera flags to the relay room. A freshly
    // accepted member otherwise looks camera-on=false to the others.
    this.emitMediaState();
    this.emit();
  }

  /** The 32-bar deterministic fallback is handy for stable UI tests. */
  static fallbackBars(seed: string): number[] {
    return fallbackWaveform(seed, 32);
  }

  /** Create/update the peer connection. `shouldOffer` follows the smaller-id rule. */
  async ensurePeer(peerId: string, shouldOffer: boolean): Promise<void> {
    await this.mediaReady;
    if (this.stopped) return;
    let pc = this.pcs.get(peerId);
    const created = !pc;
    if (!pc) pc = this.buildPeer(peerId);
    if (shouldOffer && !this.offered.has(peerId)) {
      await this.negotiate(peerId);
    }
    if (created) this.emit();
  }

  /** Live peer connection ids (the caller resolves names from the call DTO). */
  peerIds(): string[] {
    return [...this.pcs.keys()];
  }

  removePeer(peerId: string): void {
    const pc = this.pcs.get(peerId);
    if (!pc) return;
    this.dropAnalyser(peerId);
    this.pcs.delete(peerId);
    this.remoteStreams.delete(peerId);
    this.pendingCandidates.delete(peerId);
    this.offered.delete(peerId);
    this.negotiating.delete(peerId);
    this.peerMedia.delete(peerId);
    try {
      pc.ontrack = null;
      pc.onicecandidate = null;
      pc.onconnectionstatechange = null;
      pc.close();
    } catch {
      /* already closed */
    }
    this.emit();
  }

  async handleSignal(fromUserId: string, signal: CallSignal): Promise<void> {
    await this.mediaReady;
    if (this.stopped) return;

    if (signal.type === "media_state") {
      this.peerMedia.set(fromUserId, {
        audio: signal.data.audio_enabled,
        video: signal.data.video_enabled,
      });
      this.emit();
      return;
    }

    let pc = this.pcs.get(fromUserId);
    if (!pc) pc = this.buildPeer(fromUserId);

    try {
      if (signal.type === "offer") {
        // Collision (e.g. both sides toggled screen share): the smaller id wins
        // and the larger id rolls its own offer back before answering.
        if (pc.signalingState === "have-local-offer") {
          if (this.myId < fromUserId) return;
          await pc.setLocalDescription({ type: "rollback" });
        }
        if (pc.signalingState !== "stable" && pc.signalingState !== "have-remote-offer") {
          return;
        }
        await pc.setRemoteDescription({ type: "offer", sdp: signal.data.sdp });
        const upgrade = this.kind === "audio" && signal.data.sdp.split(/\r?\n/).includes(CAMERA_CAPABILITY);
        // Use the transceiver associated by setRemoteDescription. Pre-creating
        // one on the answering side can leave it on a second, unused m-line.
        const slot = pc.getTransceivers().find(t => t.receiver.track.kind === "video");
        if (upgrade && slot) slot.direction = "sendrecv";
        await this.flushCandidates(fromUserId, pc);
        const answer = await pc.createAnswer();
        await pc.setLocalDescription(answer);
        if (upgrade) this.cameraPeers.add(pc);
        this.emit();
        this.handlers.onSignal(fromUserId, {
          type: "answer",
          data: { sdp: advertiseCamera(answer.sdp ?? "", upgrade) },
        });
      } else if (signal.type === "answer") {
        if (pc.signalingState === "have-local-offer") {
          await pc.setRemoteDescription({ type: "answer", sdp: signal.data.sdp });
          if (signal.data.sdp.split(/\r?\n/).includes(CAMERA_CAPABILITY)) this.cameraPeers.add(pc);
          await this.flushCandidates(fromUserId, pc);
          this.emit();
        }
      } else {
        const candidate: RTCIceCandidateInit = {
          candidate: signal.data.candidate,
          sdpMid: signal.data.sdp_mid,
          sdpMLineIndex: signal.data.sdp_mline_index,
        };
        if (pc.remoteDescription) {
          await pc.addIceCandidate(candidate).catch(() => undefined);
        } else {
          const queue = this.pendingCandidates.get(fromUserId) ?? [];
          queue.push(candidate);
          this.pendingCandidates.set(fromUserId, queue);
        }
      }
    } catch (err) {
      this.handlers.onError(`WebRTC: ${String(err)}`);
    }
  }

  setAudioEnabled(enabled: boolean): void {
    if (enabled && !this.localStream?.getAudioTracks().some(t => t.readyState === "live")) {
      void this.setAudioDevice(this.audioDeviceId, true);
      return;
    }
    this.audioEnabled = enabled;
    for (const track of this.localStream?.getAudioTracks() ?? []) {
      track.enabled = enabled;
    }
    this.broadcastPeerMediaState();
    this.emitMediaState();
    this.emit();
  }

  async setVideoEnabled(enabled: boolean): Promise<void> {
    if (this.stopped || this.screenTrack || this.screenStarting || this.switchingCamera) return;
    if (enabled === this.videoEnabled) return;
    if (enabled) return this.setVideoDevice(this.videoDeviceId, true);

    this.switchingCamera = true;
    try {
      for (const track of this.localStream?.getVideoTracks() ?? []) {
        track.stop();
        this.localStream?.removeTrack(track);
      }
      this.videoEnabled = false;
      this.publishCamera();
      await Promise.all([...this.pcs.values()].map(pc => this.videoSender(pc)?.replaceTrack(null)));
    } catch {
      if (!this.stopped) this.handlers.onError(tr("callCameraFailed"));
    } finally {
      this.switchingCamera = false;
    }
  }

  private publishCamera(): void {
    this.broadcastPeerMediaState();
    this.emitMediaState();
    this.emit();
  }

  private watchCamera(track: MediaStreamTrack): void {
    // Explicit stop() does not fire ended. A revoked permission or unplugged
    // device does; leave the negotiated sender available for a later retry.
    track.onended = () => {
      if (this.stopped || !this.localStream?.getVideoTracks().includes(track)) return;
      this.localStream.removeTrack(track);
      this.videoEnabled = false;
      this.cameraAvailable = false;
      this.publishCamera();
      this.handlers.onError(tr("callCameraLost"));
    };
  }

  /** Switch microphone without restarting the call. */
  async setAudioDevice(deviceId?: string, enable = false): Promise<void> {
    if (this.switchingMicrophone) return;
    this.switchingMicrophone = true;
    this.audioDeviceId = deviceId;
    try {
      const stream = await captureMedia({
        audio: deviceId ? { deviceId: { exact: deviceId } } : true,
        video: false,
      });
      const track = stream.getAudioTracks()[0];
      if (!track) return;
      if (this.stopped) { track.stop(); return; }
      this.localStream ??= new MediaStream();
      const old = this.localStream.getAudioTracks()[0];
      if (enable) this.audioEnabled = true;
      track.enabled = this.audioEnabled;
      if (old) this.localStream.removeTrack(old);
      this.localStream.addTrack(track);
      old?.stop();
      for (const [peerId, pc] of this.pcs) {
        const sender = pc.getSenders().find(s => s.track?.kind === "audio");
        if (sender) await sender.replaceTrack(track);
        else {
          pc.addTrack(track, this.localStream);
          await this.negotiate(peerId);
        }
      }
      this.broadcastPeerMediaState();
      this.emitMediaState();
      this.emit();
    } catch (err) {
      if (!isAccessError(err)) this.handlers.onError(tr("webrtcCall1751", { v0: String(err) }));
    } finally {
      this.switchingMicrophone = false;
    }
  }

  /** Switch camera device by id (desktop device picker). */
  async setVideoDevice(deviceId?: string, enable = false): Promise<void> {
    this.videoDeviceId = deviceId;
    if (this.stopped || this.screenTrack || this.screenStarting || this.switchingCamera) return;
    if (!enable && !this.videoEnabled) return;
    if (this.kind === "audio" && !this.canSendCamera()) {
      this.handlers.onError(tr(this.pcs.size === 0 ? "callCameraConnecting" : "callCameraUnsupported"));
      return;
    }
    this.switchingCamera = true;
    let track: MediaStreamTrack | undefined;
    try {
      const stream = await this.getUserMediaWithTimeout(captureMedia({
        audio: false,
        video: deviceId
          ? { ...videoConstraints(this.facingMode), deviceId: { exact: deviceId } }
          : videoConstraints(this.facingMode),
      }));
      track = stream.getVideoTracks()[0];
      if (!track) throw new Error();
      if (this.stopped || this.screenTrack || (this.kind === "audio" && !this.canSendCamera())) {
        track.stop();
        return;
      }
      this.localStream ??= new MediaStream();
      const old = this.localStream.getVideoTracks()[0];
      await this.setOutgoingVideoTrack(track, this.localStream, true);
      if (this.stopped) { track.stop(); return; }
      if (track.readyState === "ended") throw new Error();
      if (old) this.localStream.removeTrack(old);
      this.localStream.addTrack(track);
      this.watchCamera(track);
      old?.stop();
      this.videoEnabled = true;
      this.cameraAvailable = true;
      this.publishCamera();
    } catch {
      track?.stop();
      if (!this.stopped) this.handlers.onError(tr("callCameraFailed"));
    } finally {
      this.switchingCamera = false;
    }
  }

  /** RTT / packet loss per peer for the diagnostics panel. */
  async stats(): Promise<RtcPeerStats[]> {
    const out: RtcPeerStats[] = [];
    for (const [userId, pc] of this.pcs) {
      let rttMs: number | null = null;
      let packetLoss: number | null = null;
      try {
        const reports = await pc.getStats();
        reports.forEach((report) => {
          const r = report as unknown as Record<string, unknown>;
          if (r.type === "candidate-pair" && r.state === "succeeded") {
            const rtt = Number(r.currentRoundTripTime);
            if (Number.isFinite(rtt)) rttMs = Math.round(rtt * 1000);
          }
          if (r.type === "inbound-rtp" && r.kind === "audio") {
            const lost = Number(r.packetsLost ?? 0);
            const received = Number(r.packetsReceived ?? 0);
            if (received + lost > 0) {
              packetLoss = Math.round((lost / (received + lost)) * 1000) / 10;
            }
          }
        });
      } catch {
        /* stats are best-effort */
      }
      out.push({ userId, connection: pc.connectionState, rttMs, packetLoss });
    }
    return out;
  }

  /** Force an ICE restart on every peer (recovery from a dead route). */
  async restartIce(): Promise<void> {
    for (const [peerId, pc] of this.pcs) {
      try {
        pc.restartIce();
        this.offered.delete(peerId);
        await this.negotiate(peerId);
      } catch (err) {
        this.handlers.onError(`ICE restart: ${String(err)}`);
      }
    }
  }

  /** Front/back camera swap on mobile: replace the outgoing video track. */
  async switchCamera(): Promise<void> {
    if (!this.cameraAvailable || this.screenTrack || this.switchingCamera) return;
    const current = this.localStream?.getVideoTracks()[0];
    if (!current) return;
    this.switchingCamera = true;
    try {
      const result = await switchCameraTrack(current, this.facingMode, {
        getUserMedia: captureMedia,
        enumerateDevices: () => navigator.mediaDevices.enumerateDevices(),
        senders: () =>
          [...this.pcs.values()]
            .map((pc) => this.videoSender(pc))
            .filter((s): s is RTCRtpSender => Boolean(s)),
        baseConstraints: videoConstraints(),
      });
      if (this.stopped) {
        result.track?.stop();
        return;
      }
      this.localStream?.removeTrack(current);
      if (result.track) {
        this.localStream?.addTrack(result.track);
        this.watchCamera(result.track);
      }
      this.facingMode = result.facing;
      if (result.ok) this.videoDeviceId = undefined;
      if (!result.track) {
        this.cameraAvailable = false;
        this.videoEnabled = false;
        this.publishCamera();
      }
      diag.info("webrtc", "camera switch", { ok: result.ok, facing: result.facing });
      if (!result.ok && result.error) this.handlers.onError(result.error);
      this.emit();
    } finally {
      this.switchingCamera = false;
    }
  }

  /** Start sharing the screen (Windows picker or Android MediaProjection bridge). */
  async startScreenShare(): Promise<void> {
    if (this.screenTrack || this.screenStarting || this.switchingCamera || this.stopped) return;
    this.screenStarting = true;
    let stream: MediaStream | null = null;
    let stopNative: (() => void) | null = null;
    try {
      if (androidScreenCaptureSupported()) {
        const source = await startAndroidScreenCapture(() => {
          // System UI "Остановить доступ" / service death: drop the dead track
          // and tell the peers the share ended.
          void this.stopScreenShare();
        });
        stream = source.stream;
        stopNative = source.stop;
      } else if (navigator.mediaDevices && "getDisplayMedia" in navigator.mediaDevices) {
        try {
          stream = await navigator.mediaDevices.getDisplayMedia(screenConstraints());
        } catch (err) {
          if (isCaptureCancelled(err)) throw err;
          // Some Windows setups have no system-audio loopback; retry video-only.
          stream = await navigator.mediaDevices.getDisplayMedia({
            video: { frameRate: { ideal: 20, max: 30 } },
            audio: false,
          });
        }
      }
    } catch (err) {
      this.screenStarting = false;
      if (isCaptureCancelled(err)) return;
      this.handlers.onError(tr("webrtcCall1753", { v0: String(err) }));
      return;
    }
    if (!stream || this.stopped) {
      for (const track of stream?.getTracks() ?? []) track.stop();
      stopNative?.();
      this.screenStarting = false;
      return;
    }
    const track = stream.getVideoTracks()[0];
    if (!track) {
      for (const t of stream.getTracks()) t.stop();
      stopNative?.();
      this.screenStarting = false;
      this.handlers.onError(tr("webrtcCall1754"));
      return;
    }
    this.screenStream = stream;
    this.screenTrack = track;
    this.screenStop = stopNative;
    this.cameraTrackBeforeShare = this.localStream?.getVideoTracks()[0] ?? null;
    this.cameraWasEnabled = this.videoEnabled;
    track.onended = () => {
      void this.stopScreenShare();
    };

    try {
      await this.setOutgoingVideoTrack(track, stream);
      this.emitMediaState();
      this.emit();
    } finally {
      this.screenStarting = false;
    }
  }

  /** Stop screen sharing and restore the camera (or audio-only receive mode). */
  async stopScreenShare(restoreCamera = true): Promise<void> {
    const screenTrack = this.screenTrack;
    if (!screenTrack) return;
    this.screenTrack = null;
    const screenStream = this.screenStream;
    this.screenStream = null;
    screenTrack.onended = null;

    // Put the camera back (or demote the m-line to receive-only) *before*
    // stopping the screen tracks so peers never see the call drop.
    const camera = this.cameraTrackBeforeShare;
    this.cameraTrackBeforeShare = null;
    const restore =
      restoreCamera &&
      this.cameraAvailable &&
      camera !== null &&
      camera.readyState === "live";
    if (restore && camera) {
      camera.enabled = this.cameraWasEnabled;
      if (this.localStream && !this.localStream.getVideoTracks().includes(camera)) {
        this.localStream.addTrack(camera);
      }
      await this.setOutgoingVideoTrack(camera, this.localStream);
    } else {
      await this.setOutgoingVideoTrack(null, null);
    }

    this.screenStop?.();
    this.screenStop = null;
    for (const track of screenStream?.getTracks() ?? []) {
      try {
        track.stop();
      } catch {
        /* already stopped */
      }
    }
    this.emitMediaState();
    this.emit();
  }

  get screenSharing(): boolean {
    return Boolean(this.screenTrack);
  }

  /** Stop every track and close every peer connection. Idempotent. */
  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.teardownAudioAnalysis();
    this.screenStop?.();
    this.screenStop = null;
    for (const track of this.screenStream?.getTracks() ?? []) {
      try {
        track.stop();
      } catch {
        /* already stopped */
      }
    }
    this.screenStream = null;
    this.screenTrack = null;
    for (const pc of this.pcs.values()) {
      try {
        pc.ontrack = null;
        pc.onicecandidate = null;
        pc.onconnectionstatechange = null;
        pc.close();
      } catch {
        /* already closed */
      }
    }
    this.pcs.clear();
    this.remoteStreams.clear();
    this.pendingCandidates.clear();
    this.offered.clear();
    this.negotiating.clear();
    this.peerMedia.clear();
    for (const track of this.localStream?.getTracks() ?? []) {
      try {
        track.stop();
      } catch {
        /* already stopped */
      }
    }
    this.localStream = null;
  }

  debug(): RtcDebugInfo {
    return {
      callId: this.callId,
      kind: this.kind,
      screenSharing: this.screenSharing,
      localTracks: (this.localStream?.getTracks() ?? []).map((track) => ({
        kind: track.kind,
        enabled: track.enabled,
        readyState: track.readyState,
      })),
      peers: [...this.pcs.entries()].map(([userId, pc]) => ({
        userId,
        connectionState: pc.connectionState,
        iceConnectionState: pc.iceConnectionState,
        iceGatheringState: pc.iceGatheringState,
        signalingState: pc.signalingState,
        senders: pc.getSenders().map((sender) => sender.track?.kind ?? null),
        receivers: pc.getReceivers().map((receiver) => receiver.track.kind),
      })),
    };
  }

  private acquireMedia(initialCapture?: Promise<MediaStream>): Promise<void> {
    const run = async () => {
      const constraints = callConstraints(this.kind, this.audioDeviceId, this.videoDeviceId);
      // A late capture (call already ended) must not keep the camera/mic open.
      const take = (stream: MediaStream): MediaStream | null => {
        if (!this.stopped) return stream;
        for (const track of stream.getTracks()) track.stop();
        return null;
      };
      if (this.stopped) return;
      try {
        const stream = take(await this.getUserMediaWithTimeout(initialCapture ?? captureMedia(constraints)));
        if (!stream) return;
        this.localStream = stream;
      } catch (err) {
        if (this.stopped) return;
        const permissionReported = isAccessError(err);
        if (this.kind === "video") {
          // No usable webcam (desktop without a camera, camera busy, stalled
          // frame source): keep the call alive as audio + receive-only video.
          try {
            const stream = take(
              await this.getUserMediaWithTimeout(captureMedia({ audio: constraints.audio, video: false })),
            );
            if (!stream) return;
            this.localStream = stream;
          } catch {
            this.localStream = null;
          }
          if (!permissionReported) this.handlers.onError(
            tr("webrtcCall1755", { v0: String(err) }),
          );
        } else {
          this.localStream = null;
          if (!permissionReported) this.handlers.onError(
            tr("webrtcCall1756", { v0: String(err) }),
          );
        }
      }
      this.audioEnabled = Boolean(this.localStream?.getAudioTracks().length);
      this.cameraAvailable = Boolean(this.localStream?.getVideoTracks().length);
      this.videoEnabled = this.cameraAvailable;
      for (const track of this.localStream?.getVideoTracks() ?? []) this.watchCamera(track);
    };
    return run();
  }

  /** `getUserMedia` bounded by `MEDIA_TIMEOUT_MS`; late results are released. */
  private getUserMediaWithTimeout(capture: Promise<MediaStream>): Promise<MediaStream> {
    return new Promise<MediaStream>((resolve, reject) => {
      let settled = false;
      const timer = window.setTimeout(() => {
        if (settled) return;
        settled = true;
        reject(new Error(tr("webrtcCall1757")));
      }, MEDIA_TIMEOUT_MS);
      capture.then(
        (stream) => {
          if (settled) {
            // The call already moved on: never leak a late camera/mic capture.
            for (const track of stream.getTracks()) track.stop();
            return;
          }
          settled = true;
          window.clearTimeout(timer);
          resolve(stream);
        },
        (err) => {
          if (settled) return;
          settled = true;
          window.clearTimeout(timer);
          reject(err);
        },
      );
    });
  }

  private canSendCamera(): boolean {
    return this.pcs.size > 0 && [...this.pcs.values()].every(pc =>
      this.cameraPeers.has(pc) && pc.getTransceivers().some(t =>
        t.receiver.track.kind === "video" && t.currentDirection === "sendrecv"));
  }

  private videoSender(pc: RTCPeerConnection): RTCRtpSender | null {
    for (const transceiver of pc.getTransceivers()) {
      if (
        transceiver.sender.track?.kind === "video" ||
        transceiver.receiver.track?.kind === "video"
      ) {
        return transceiver.sender;
      }
    }
    return null;
  }

  private buildPeer(peerId: string): RTCPeerConnection {
    const pc = new RTCPeerConnection({ iceServers: this.iceServers });
    this.pcs.set(peerId, pc);
    this.pendingCandidates.set(peerId, []);

    const remote = new MediaStream();
    this.remoteStreams.set(peerId, remote);

    pc.ontrack = (event) => {
      const stream = event.streams[0];
      const tracks = stream ? stream.getTracks() : [event.track];
      for (const track of tracks) {
        if (!remote.getTracks().some((existing) => existing.id === track.id)) {
          remote.addTrack(track);
        }
      }
      this.monitorRemoteAudio(peerId, remote);
      this.emit();
    };
    pc.onicecandidate = (event) => {
      if (!event.candidate) return;
      this.handlers.onSignal(peerId, {
        type: "ice_candidate",
        data: {
          candidate: event.candidate.candidate,
          sdp_mid: event.candidate.sdpMid,
          sdp_mline_index: event.candidate.sdpMLineIndex,
        },
      });
    };
    pc.onconnectionstatechange = () => {
      this.emit();
    };

    const stream = this.localStream;
    const video = this.screenTrack ?? stream?.getVideoTracks()[0] ?? null;
    if (stream) {
      for (const track of stream.getAudioTracks()) pc.addTrack(track, stream);
    }
    if (video) {
      const outgoing = this.screenTrack ? (this.screenStream ?? stream) : stream;
      pc.addTrack(video, outgoing ?? new MediaStream([video]));
    } else if (this.kind === "video") {
      // Audio-only fallback in a video call: still receive the peer's camera
      // (and, later, their shared screen).
      pc.addTransceiver("video", { direction: "recvonly" });
    }
    if (!stream && !video) {
      // No local devices at all: listen/watch without sending.
      pc.addTransceiver("audio", { direction: "recvonly" });
    }

    this.emit();
    // Announce current mic/camera state so the peer can show badges immediately.
    this.handlers.onSignal(peerId, {
      type: "media_state",
      data: { audio_enabled: this.audioEnabled, video_enabled: this.videoEnabled },
    });
    return pc;
  }

  private async negotiate(peerId: string): Promise<void> {
    const pc = this.pcs.get(peerId);
    if (!pc || this.stopped || this.negotiating.has(peerId)) return;
    this.offered.add(peerId);
    this.negotiating.add(peerId);
    try {
      if (this.kind === "audio" && !this.videoSender(pc)) {
        // A sender with no track negotiates both directions without capture.
        pc.addTransceiver("video", { direction: "sendrecv" });
      }
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      this.emit();
      this.handlers.onSignal(peerId, {
        type: "offer",
        data: { sdp: advertiseCamera(offer.sdp ?? "", this.kind === "audio") },
      });
    } catch (err) {
      this.handlers.onError(`WebRTC offer: ${String(err)}`);
    } finally {
      this.negotiating.delete(peerId);
    }
  }

  /**
   * Put `track` (screen or camera, or `null`) on the outgoing video m-line of
   * every peer. Adds a new m-line in audio calls and demotes it back to
   * receive-only when the share ends.
   */
  private async setOutgoingVideoTrack(
    track: MediaStreamTrack | null,
    stream: MediaStream | null,
    camera = false,
  ): Promise<void> {
    for (const [peerId, pc] of this.pcs) {
      try {
        let transceiver = pc
          .getTransceivers()
          .find(
            (t) =>
              t.sender.track?.kind === "video" || t.receiver.track.kind === "video",
          );
        if (!transceiver) {
          if (!track) continue;
          pc.addTrack(track, stream ?? new MediaStream([track]));
          await this.negotiate(peerId);
          continue;
        }
        let renegotiate = false;
        if (track) {
          if (transceiver.direction === "recvonly" || transceiver.direction === "inactive") {
            transceiver.direction = "sendrecv";
            renegotiate = true;
          }
          await transceiver.sender.replaceTrack(track);
        } else {
          if (transceiver.sender.track) {
            await transceiver.sender.replaceTrack(null);
          }
          if (transceiver.direction === "sendrecv" && !this.cameraPeers.has(pc)) {
            transceiver.direction = "recvonly";
            renegotiate = true;
          }
        }
        if (renegotiate) await this.negotiate(peerId);
      } catch (err) {
        if (camera) throw err;
        this.handlers.onError(tr("webrtcCall1758", { v0: String(err) }));
      }
    }
  }

  private async flushCandidates(peerId: string, pc: RTCPeerConnection): Promise<void> {
    const queue = this.pendingCandidates.get(peerId) ?? [];
    this.pendingCandidates.set(peerId, []);
    for (const candidate of queue) {
      await pc.addIceCandidate(candidate).catch(() => undefined);
    }
  }

  private broadcastPeerMediaState(): void {
    for (const peerId of this.pcs.keys()) {
      this.handlers.onSignal(peerId, {
        type: "media_state",
        data: { audio_enabled: this.audioEnabled, video_enabled: this.videoEnabled },
      });
    }
  }

  private emitMediaState(): void {
    this.handlers.onMediaState({
      muted: !this.audioEnabled,
      camera_on: this.cameraAvailable && this.videoEnabled,
      screen_sharing: this.screenSharing,
    });
  }

  private emit(): void {
    if (this.stopped) return;
    const peers: CallPeerView[] = [...this.pcs.entries()].map(([userId, pc]) => {
      const stream = this.remoteStreams.get(userId) ?? null;
      const media = this.peerMedia.get(userId);
      return {
        userId,
        connection: pc.connectionState,
        hasVideo: Boolean(stream && stream.getVideoTracks().length > 0),
        stream,
        audioEnabled: media?.audio ?? true,
        videoEnabled: media?.video ?? this.kind === "video",
      };
    });
    this.handlers.onChange({
      peers,
      localStream: this.localStream,
      screenStream: this.screenStream,
      screenSharing: this.screenSharing,
      cameraAvailable: this.cameraAvailable,
      audioEnabled: this.audioEnabled,
      videoEnabled: this.videoEnabled,
      activeSpeakerId: this.activeSpeakerId,
      facingMode: this.facingMode,
    });
  }

  /** Track who is speaking loudest; called once per remote audio stream. */
  private monitorRemoteAudio(peerId: string, stream: MediaStream): void {
    if (this.analysers.has(peerId)) return;
    if (!stream.getAudioTracks().length) return;
    try {
      if (!this.audioCtx) {
        const Ctor =
          window.AudioContext ??
          (window as unknown as { webkitAudioContext?: typeof AudioContext })
            .webkitAudioContext;
        if (!Ctor) return;
        this.audioCtx = new Ctor();
      }
      const analyser = this.audioCtx.createAnalyser();
      analyser.fftSize = 512;
      const source = this.audioCtx.createMediaStreamSource(stream);
      source.connect(analyser);
      this.analysers.set(peerId, {
        analyser,
        source,
        buffer: new Float32Array(new ArrayBuffer(analyser.fftSize * 4)),
      });
      if (this.speakerTimer === null) {
        this.speakerTimer = window.setInterval(() => this.pollSpeaker(), 400);
      }
    } catch {
      /* analyser is best-effort */
    }
  }

  private pollSpeaker(): void {
    if (this.stopped) return;
    let loudest: string | null = null;
    let loudestLevel = 0.02;
    for (const [peerId, entry] of this.analysers) {
      entry.analyser.getFloatTimeDomainData(entry.buffer);
      let sum = 0;
      for (const sample of entry.buffer) sum += sample * sample;
      const rms = Math.sqrt(sum / entry.buffer.length);
      if (rms > loudestLevel) {
        loudestLevel = rms;
        loudest = peerId;
      }
    }
    if (loudest !== this.activeSpeakerId) {
      this.activeSpeakerId = loudest;
      this.emit();
    }
  }

  private dropAnalyser(peerId: string): void {
    const entry = this.analysers.get(peerId);
    if (!entry) return;
    try {
      entry.source.disconnect();
      entry.analyser.disconnect();
    } catch {
      /* already gone */
    }
    this.analysers.delete(peerId);
    if (this.activeSpeakerId === peerId) this.activeSpeakerId = null;
  }

  private teardownAudioAnalysis(): void {    if (this.speakerTimer !== null) {
      window.clearInterval(this.speakerTimer);
      this.speakerTimer = null;
    }
    for (const entry of this.analysers.values()) {
      try {
        entry.source.disconnect();
        entry.analyser.disconnect();
      } catch {
        /* already gone */
      }
    }
    this.analysers.clear();
    this.activeSpeakerId = null;
    if (this.audioCtx) {
      void this.audioCtx.close().catch(() => undefined);
      this.audioCtx = null;
    }
  }

  /** Kept private but referenced by the deterministic-id helper below. */
  static offersFor(myId: string, peerId: string): boolean {
    return myId < peerId;
  }
}
