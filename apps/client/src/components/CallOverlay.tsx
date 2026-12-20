import { useEffect, useMemo, useRef, useState } from "react";
import type { RtcPeerStats, RtcSnapshot } from "../services/webrtcCall";
import type { CallTransport } from "../nativeCall";
import type { CallDto, CallParticipant, CallPeerView } from "../types";
import {
  ChevronDownIcon,
  MicIcon,
  MicOffIcon,
  PhoneHangupIcon,
  ScreenShareIcon,
  SettingsIcon,
  SwitchCameraIcon,
  VideoIcon,
  VideoOffIcon,
} from "./icons";
import Icon from "./Icon";

function formatDuration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  const hours = Math.floor(minutes / 60);
  const mm = hours > 0 ? String(minutes % 60).padStart(2, "0") : String(minutes);
  return hours > 0
    ? `${hours}:${mm}:${String(seconds).padStart(2, "0")}`
    : `${mm}:${String(seconds).padStart(2, "0")}`;
}

/** Bind a MediaStream to a <video>; plays the picture only (audio is separate). */
function StreamVideo({
  stream,
  contain,
}: {
  stream: MediaStream | null;
  contain?: boolean;
}) {
  const ref = useRef<HTMLVideoElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (el.srcObject !== stream) el.srcObject = stream;
    if (stream) void el.play().catch(() => undefined);
  }, [stream]);
  return (
    <video
      ref={ref}
      autoPlay
      playsInline
      muted
      {...{ "webkit-playsinline": "true" }}
      style={contain ? { objectFit: "contain" } : undefined}
    />
  );
}

/** Remote audio always plays through an element that can target a speaker. */
function StreamAudio({
  stream,
  sinkId,
}: {
  stream: MediaStream | null;
  sinkId?: string | null;
}) {
  const ref = useRef<HTMLAudioElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (el.srcObject !== stream) el.srcObject = stream;
    if (stream) void el.play().catch(() => undefined);
  }, [stream]);
  useEffect(() => {
    const el = ref.current as
      | (HTMLAudioElement & { setSinkId?: (id: string) => Promise<void> })
      | null;
    if (!el?.setSinkId) return;
    void el.setSinkId(sinkId ?? "").catch(() => undefined);
  }, [sinkId]);
  return <audio ref={ref} autoPlay />;
}

function peerStatus(participant: CallParticipant, peer: CallPeerView | undefined): string {
  switch (participant.state) {
    case "ringing":
      return "Звоним…";
    case "declined":
      return "Отклонил";
    case "left":
      return "Вышел";
    case "joined":
      if (!peer || peer.connection === "connecting" || peer.connection === "new") {
        return "Подключение…";
      }
      if (peer.connection === "failed") return "Связь потеряна";
      if (peer.connection === "disconnected") return "Переподключение…";
      return "";
    default:
      return "";
  }
}

export default function CallOverlay({
  call,
  meId,
  title,
  isGroup,
  snapshot,
  minimized,
  transport,
  onExpand,
  onMinimize,
  onHangup,
  onEndCall,
  onToggleMic,
  onToggleCamera,
  onSwitchCamera,
  onToggleScreen,
  audioDeviceId,
  videoDeviceId,
  speakerDeviceId,
  onSelectAudioDevice,
  onSelectVideoDevice,
  onSelectSpeakerDevice,
  onGetStats,
  onRestartIce,
}: {
  call: CallDto;
  meId: string;
  title: string;
  isGroup: boolean;
  snapshot: RtcSnapshot | null;
  minimized: boolean;
  /** Media plane of this call; native hides WebRTC-only controls. */
  transport: CallTransport;
  onExpand: () => void;
  onMinimize: () => void;
  onHangup: () => void;
  onEndCall: () => void;
  onToggleMic: () => void;
  onToggleCamera: () => void;
  onSwitchCamera: () => void;
  onToggleScreen: () => void;
  audioDeviceId: string | null;
  videoDeviceId: string | null;
  speakerDeviceId: string | null;
  onSelectAudioDevice: (id: string | null) => void;
  onSelectVideoDevice: (id: string | null) => void;
  onSelectSpeakerDevice: (id: string | null) => void;
  onGetStats: () => Promise<RtcPeerStats[]>;
  onRestartIce: () => void;
}) {
  const [now, setNow] = useState(() => Date.now());
  const [expanded, setExpanded] = useState(false);
  const [devicesOpen, setDevicesOpen] = useState(false);
  const [devices, setDevices] = useState<MediaDeviceInfo[]>([]);
  const [stats, setStats] = useState<RtcPeerStats[] | null>(null);
  const [statsBusy, setStatsBusy] = useState(false);
  const spotlightRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);

  // Device labels need an active capture; the call already has one by now.
  useEffect(() => {
    if (!devicesOpen) return;
    void navigator.mediaDevices
      .enumerateDevices()
      .then((list) => setDevices(list.filter((d) => d.kind !== "audiooutput" || d.deviceId)))
      .catch(() => undefined);
  }, [devicesOpen]);

  const inputs = useMemo(() => devices.filter((d) => d.kind === "audioinput"), [devices]);
  const cameras = useMemo(() => devices.filter((d) => d.kind === "videoinput"), [devices]);
  const outputs = useMemo(() => devices.filter((d) => d.kind === "audiooutput"), [devices]);

  async function refreshStats() {
    setStatsBusy(true);
    try {
      setStats(await onGetStats());
    } finally {
      setStatsBusy(false);
    }
  }

  const peerMap = new Map<string, CallPeerView>();
  for (const peer of snapshot?.peers ?? []) peerMap.set(peer.userId, peer);

  const me = call.participants.find((p) => p.user_id === meId);
  const remotes = call.participants.filter((p) => p.user_id !== meId);
  const oneOnOne = call.participants.length === 2;
  const duration = formatDuration(now - call.started_at);

  const audioEnabled = snapshot?.audioEnabled ?? true;
  const videoEnabled = snapshot?.videoEnabled ?? false;
  const cameraAvailable = snapshot?.cameraAvailable ?? false;
  const localStream = snapshot?.localStream ?? null;
  const localScreenStream = snapshot?.screenStream ?? null;
  const screenSharing = snapshot?.screenSharing ?? false;
  const localHasVideo = Boolean(localStream?.getVideoTracks().length);

  const isGroupAdmin = isGroup && me?.role === "admin";

  // Spotlight the sharer. Own share wins so the sharer can verify what the
  // peers see; otherwise the first joined participant that shares.
  const remoteSharer = call.participants.find(
    (p) => p.user_id !== meId && p.state === "joined" && p.screen_sharing,
  );
  const spotlightId = screenSharing ? meId : (remoteSharer?.user_id ?? null);
  const spotlightParticipant = spotlightId
    ? call.participants.find((p) => p.user_id === spotlightId)
    : null;
  const spotlightIsMe = spotlightId === meId;
  const spotlightStream = spotlightIsMe
    ? (localScreenStream ?? localStream)
    : ((spotlightId ? peerMap.get(spotlightId)?.stream : null) ?? null);
  const spotlightName = spotlightIsMe ? "Вы" : (spotlightParticipant?.username ?? "Участник");

  function toggleExpanded() {
    const element = spotlightRef.current;
    if (expanded) {
      setExpanded(false);
      if (document.fullscreenElement) void document.exitFullscreen().catch(() => undefined);
      return;
    }
    setExpanded(true);
    if (element?.requestFullscreen) {
      void element.requestFullscreen().catch(() => undefined);
    }
  }

  if (minimized) {
    return (
      <button className="call-strip" onClick={onExpand} title="Развернуть звонок">
        <span className="call-strip-pulse" />
        <span className="call-strip-title">{title}</span>
        <span className="call-strip-time">{duration}</span>
        <span className="call-strip-hint">развернуть</span>
        <span
          className="call-strip-end"
          role="button"
          tabIndex={0}
          onClick={(event) => {
            event.stopPropagation();
            onHangup();
          }}
          onKeyDown={(event) => {
            if (event.key === "Enter" || event.key === " ") {
              event.stopPropagation();
              onHangup();
            }
          }}
        >
          <PhoneHangupIcon size={20} />
        </span>
      </button>
    );
  }

  function renderRemote(participant: CallParticipant, compact: boolean) {
    const peer = peerMap.get(participant.user_id);
    const status = peerStatus(participant, peer);
    const sharing = participant.state === "joined" && participant.screen_sharing;
    const showVideo =
      participant.state === "joined" &&
      Boolean(peer?.hasVideo) &&
      Boolean(peer?.stream) &&
      (sharing || (call.kind === "video" && peer?.videoEnabled !== false));
    const micOff = participant.state === "joined" && peer ? !peer.audioEnabled : false;
    const speaking = snapshot?.activeSpeakerId === participant.user_id;
    return (
      <div
        key={participant.user_id}
        className={`call-tile ${showVideo ? "has-video" : ""} ${compact ? "compact" : ""} ${speaking ? "speaking" : ""}`}
      >
        {showVideo && peer?.stream ? (
          <StreamVideo stream={peer.stream} contain={sharing} />
        ) : (
          <div className="call-tile-avatar">
            {participant.username.slice(0, 1).toUpperCase()}
          </div>
        )}
        <div className="call-tile-bar">
          <span className="call-tile-name">{participant.username}</span>
          {sharing && (
            <span className="call-tile-screen">
              <ScreenShareIcon size={14} />
            </span>
          )}
          {micOff && (
            <span className="call-tile-mute" title="Микрофон выключен">
              <MicOffIcon size={14} />
            </span>
          )}
          {status && <span className="call-tile-status">{status}</span>}
        </div>
      </div>
    );
  }

  function renderSelf(compact: boolean) {
    const showVideo = screenSharing
      ? Boolean(localScreenStream)
      : call.kind === "video" && videoEnabled && localHasVideo;
    const stream = screenSharing ? (localScreenStream ?? localStream) : localStream;
    return (
      <div
        className={`call-tile self ${showVideo ? "has-video" : ""} ${compact ? "compact" : ""} ${
          !screenSharing && (snapshot?.facingMode ?? "user") === "user" ? "mirrored" : ""
        }`}
      >
        {showVideo && stream ? (
          <StreamVideo stream={stream} contain={screenSharing} />
        ) : (
          <div className="call-tile-avatar">
            {call.kind === "video" && !cameraAvailable ? (
              <VideoOffIcon size={24} />
            ) : (
              (me?.username ?? "Я").slice(0, 1).toUpperCase()
            )}
          </div>
        )}
        <div className="call-tile-bar">
          <span className="call-tile-name">Вы</span>
          {screenSharing && (
            <span className="call-tile-screen">
              <ScreenShareIcon size={14} />
            </span>
          )}
          {!audioEnabled && (
            <span className="call-tile-mute" title="Микрофон выключен">
              <MicOffIcon size={14} />
            </span>
          )}
          {call.kind === "video" && !cameraAvailable && !screenSharing && (
            <span className="call-tile-status">камера недоступна</span>
          )}
        </div>
      </div>
    );
  }

  function renderSpotlight() {
    return (
      <div
        ref={spotlightRef}
        className={`call-spotlight ${expanded ? "expanded" : ""}`}
      >
        {spotlightStream ? (
          <StreamVideo stream={spotlightStream} contain />
        ) : (
          <div className="call-tile-avatar">
            {spotlightName.slice(0, 1).toUpperCase()}
          </div>
        )}
        <div className="call-spotlight-badge">
          <ScreenShareIcon size={13} /> Экран · {spotlightName}
        </div>
        <button
          className="call-spotlight-expand"
          onClick={toggleExpanded}
          title={expanded ? "Свернуть" : "На весь экран"}
        >
          {expanded ? <Icon name="minimize" size={16} /> : <Icon name="maximize" size={16} />}
        </button>
      </div>
    );
  }

  const remoteAudios = remotes.map((participant) => (
    <StreamAudio
      key={`audio-${participant.user_id}`}
      stream={peerMap.get(participant.user_id)?.stream ?? null}
      sinkId={speakerDeviceId}
    />
  ));

  const compactTiles = spotlightId
    ? [
        ...remotes
          .filter((participant) => participant.user_id !== spotlightId)
          .map((participant) => renderRemote(participant, true)),
        ...(spotlightIsMe ? [] : [renderSelf(true)]),
      ]
    : [];

  return (
    <div className="call-overlay">
      <header className="call-top">
        <div className="call-top-info">
          <div className="call-title">{title}</div>
          <div className="call-meta">
            <span className="call-secure">
              <Icon name="lock" size={13} /> Защищённый звонок
            </span>
            <span className="call-time">{duration}</span>
            <span
              className={`call-engine${transport === "native" ? " native" : ""}`}
              title={
                transport === "native"
                  ? "Звук идёт через нативный движок устройства"
                  : "Звук идёт через WebRTC"
              }
            >
              {transport === "native" ? "Нативный" : "WebRTC"}
            </span>
            {isGroup && (
              <span className="muted small">{call.participants.length} участников</span>
            )}
            {call.peer_node_name ? (
              <span
                className="muted small federation-mark"
                title="Узел собеседника в федерации"
              >
                {call.peer_node_name}
              </span>
            ) : null}
          </div>
        </div>
        <button
          className="icon call-min"
          onClick={onMinimize}
          title="Свернуть"
          aria-label="Свернуть"
        >
          <ChevronDownIcon size={22} />
        </button>
      </header>

      {devicesOpen && (
        <section className="call-devices">
          <div className="call-devices-row">
            <label>Микрофон</label>
            <select
              value={audioDeviceId ?? ""}
              onChange={(event) => onSelectAudioDevice(event.target.value || null)}
            >
              <option value="">По умолчанию</option>
              {inputs.map((device, index) => (
                <option key={device.deviceId} value={device.deviceId}>
                  {device.label || `Микрофон ${index + 1}`}
                </option>
              ))}
            </select>
          </div>
          <div className="call-devices-row">
            <label>Камера</label>
            <select
              value={videoDeviceId ?? ""}
              onChange={(event) => onSelectVideoDevice(event.target.value || null)}
            >
              <option value="">По умолчанию</option>
              {cameras.map((device, index) => (
                <option key={device.deviceId} value={device.deviceId}>
                  {device.label || `Камера ${index + 1}`}
                </option>
              ))}
            </select>
          </div>
          <div className="call-devices-row">
            <label>Динамики</label>
            <select
              value={speakerDeviceId ?? ""}
              onChange={(event) => onSelectSpeakerDevice(event.target.value || null)}
            >
              <option value="">По умолчанию</option>
              {outputs.map((device, index) => (
                <option key={device.deviceId} value={device.deviceId}>
                  {device.label || `Динамики ${index + 1}`}
                </option>
              ))}
            </select>
          </div>
          <div className="call-devices-stats">
            <button className="ghost" onClick={() => void refreshStats()} disabled={statsBusy}>
              {statsBusy ? "Проверяем…" : "Проверить связь"}
            </button>
            {stats && stats.length === 0 && <span className="muted small">Нет подключённых участников</span>}
            {stats?.map((entry) => (
              <span key={entry.userId} className="call-stat">
                {remotes.find((p) => p.user_id === entry.userId)?.username ?? "Участник"}:
                {" "}
                {entry.rttMs !== null ? `${entry.rttMs} мс` : "—"} · потери{" "}
                {entry.packetLoss !== null ? `${entry.packetLoss}%` : "—"}
              </span>
            ))}
          </div>
          <div className="call-devices-actions">
            <button className="ghost" onClick={onRestartIce}>
              Переподключить
            </button>
            <button className="ghost" onClick={() => setDevicesOpen(false)}>
              Скрыть
            </button>
          </div>
        </section>
      )}

      {spotlightId ? (
        <div className="call-stage spotlight">
          {renderSpotlight()}
          <div className="call-spotlight-strip">{compactTiles}</div>
        </div>
      ) : oneOnOne ? (
        <div className="call-stage solo">
          {remotes[0] ? renderRemote(remotes[0], false) : renderSelf(false)}
          <div className="call-pip">{renderSelf(true)}</div>
        </div>
      ) : (
        <div className="call-stage mesh">
          {remotes.map((participant) => renderRemote(participant, false))}
          {renderSelf(false)}
        </div>
      )}

      <footer className="call-controls">
        <button
          className={`call-ctrl ${audioEnabled ? "" : "off"}`}
          onClick={onToggleMic}
          title={audioEnabled ? "Выключить микрофон" : "Включить микрофон"}
          aria-label={audioEnabled ? "Выключить микрофон" : "Включить микрофон"}
        >
          {audioEnabled ? <MicIcon size={24} /> : <MicOffIcon size={24} />}
        </button>
        {call.kind === "video" && (
          <button
            className={`call-ctrl ${videoEnabled && cameraAvailable ? "" : "off"}`}
            onClick={onToggleCamera}
            disabled={!snapshot || screenSharing}
            title={videoEnabled ? "Выключить камеру" : "Включить камеру"}
            aria-label={videoEnabled ? "Выключить камеру" : "Включить камеру"}
          >
            {videoEnabled && cameraAvailable ? (
              <VideoIcon size={24} />
            ) : (
              <VideoOffIcon size={24} />
            )}
          </button>
        )}
        {call.kind === "video" && cameraAvailable && !screenSharing && (
          <button
            className="call-ctrl"
            onClick={onSwitchCamera}
            title="Сменить камеру"
            aria-label="Сменить камеру"
          >
            <SwitchCameraIcon size={24} />
          </button>
        )}
        <button
          className={`call-ctrl ${screenSharing ? "active" : ""}`}
          onClick={onToggleScreen}
          disabled={transport === "native"}
          title={
            transport === "native"
              ? "Экран доступен в режиме WebRTC"
              : screenSharing
                ? "Остановить трансляцию экрана"
                : "Показать экран"
          }
          aria-label={
            transport === "native"
              ? "Экран доступен в режиме WebRTC"
              : screenSharing
                ? "Остановить трансляцию экрана"
                : "Показать экран"
          }
        >
          <ScreenShareIcon size={24} />
        </button>
        <button
          className={`call-ctrl ${devicesOpen ? "active" : ""}`}
          onClick={() => setDevicesOpen((value) => !value)}
          title="Устройства и диагностика"
          aria-label="Устройства и диагностика"
        >
          <SettingsIcon size={22} />
        </button>
        {isGroupAdmin ? (
          <>
            <button className="call-end call-end-primary" onClick={onEndCall}>
              Завершить для всех
            </button>
            <button className="call-end call-end-secondary" onClick={onHangup}>
              Выйти
            </button>
          </>
        ) : (
          <button className="call-end call-end-primary" onClick={onHangup}>
            <PhoneHangupIcon size={20} />
            {isGroup ? "Выйти из звонка" : "Завершить звонок"}
          </button>
        )}
      </footer>

      <div className="call-audio-sink">{transport === "native" ? null : remoteAudios}</div>
    </div>
  );
}
