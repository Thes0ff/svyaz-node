import { t as tr } from "../i18n.ts";
// Full-screen (and collapsible) UI for a group call over the SFU.
//
// The SFU forwards every other participant’s microphone and camera into
// separate streams named `svyaz-<peer_id>`; `useGroupCall` turns those into
// `streams`. This file only draws: our own preview first, then one tile per
// participant, plus audio elements that actually play the forwarded sound.
//
// Video elements are always muted here — sound comes from the <audio> sink, so
// the grid never gets louder when a second tile is added.

import { useEffect, useRef } from "react";
import {
  groupCallCollapsedText,
  participantsWord,
  sortParticipants,
} from "../groupCall";
import type { CallTransport } from "../nativeCall";
import type { GroupCallParticipant } from "../types";
import Icon from "./Icon";
import GuestInvites from "./GuestInvites";
import { guestWarning } from '../callSecurity';

export interface GroupCallOverlayProps {
  security: string;
  roomId: string | null;
  serverUrl?: string;
  title: string;
  meId: string;
  participants: GroupCallParticipant[];
  streams: Record<number, MediaStream>;
  localStream: MediaStream | null;
  micOn: boolean;
  cameraOn: boolean;
  minimized: boolean;
  joining: boolean;
  /** Media plane of this call; the native one renders no <audio> sinks. */
  transport: CallTransport;
  /** This device's id, used to find our own SFU peer row. */
  ownDeviceId: string | null;
  /** Owner node of a federated group call: the SFU/TURN host (stage 3B). */
  ownerNodeName?: string | null;
  onToggleMic: () => void;
  onToggleCamera: () => void;
  onToggleMinimize: () => void;
  onLeave: () => void;
}

/** Picture-only `<video>`; the voice track is played by `RemoteAudio`. */
function TileVideo({ stream, mirrored }: { stream: MediaStream | null; mirrored?: boolean }) {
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
      className={mirrored ? "mirrored" : undefined}
      autoPlay
      playsInline
      muted
      preload="metadata"
      {...{ "webkit-playsinline": "true" }}
    />
  );
}

/** Remote voice. One element per participant, so nobody is heard twice. */
function RemoteAudio({ stream }: { stream: MediaStream | null }) {
  const ref = useRef<HTMLAudioElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (el.srcObject !== stream) el.srcObject = stream;
    if (stream) void el.play().catch(() => undefined);
  }, [stream]);
  if (!stream) return null;
  return <audio ref={ref} autoPlay playsInline {...{ "webkit-playsinline": "true" }} />;
}

function initials(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  const first = parts[0]?.[0] ?? "";
  const second = parts.length > 1 ? (parts[1]?.[0] ?? "") : "";
  return (first + second).toUpperCase();
}

function hasVideo(stream: MediaStream | undefined): boolean {
  return Boolean(stream && stream.getVideoTracks().length > 0);
}

export default function GroupCallOverlay({
  security,
  roomId,
  serverUrl,
  title,
  meId,
  participants,
  streams,
  localStream,
  micOn,
  cameraOn,
  minimized,
  joining,
  transport,
  ownDeviceId,
  ownerNodeName,
  onToggleMic,
  onToggleCamera,
  onToggleMinimize,
  onLeave,
}: GroupCallOverlayProps) {
  // The SFU also publishes *our* peer in the snapshot, but it never sends our
  // own media back. Match our row by device id when the shell knows it — a
  // user may have several devices in the room — and only fall back to the
  // "no forwarded stream yet" guess when the id is unavailable.
  const ownPeerId =
    (ownDeviceId !== null
      ? participants.find((p) => p.device_id === ownDeviceId)?.peer_id
      : participants.find((p) => p.user_id === meId && !streams[p.peer_id])?.peer_id) ?? null;
  const remote = sortParticipants(
    participants.filter((p) => p.peer_id !== ownPeerId),
    meId,
  );
  const tiles = remote.length + 1;
  // Sound sinks live outside the grid so collapsing the call does not stop the
  // audio (Safari drops a detached/stage-hidden <audio> otherwise). The native
  // plane plays through Rust; adding sinks there would double the voice.
  const audioSinks =
    transport === "native" ? null : (
      <div className="group-call-audio-sinks" aria-hidden="true">
        {remote.map((participant) => (
          <RemoteAudio
            key={participant.peer_id}
            stream={streams[participant.peer_id] ?? null}
          />
        ))}
      </div>
    );

  if (minimized) {
    return (
      <>
        {audioSinks}
        {/* A strip is a flex bar, not one big button: nesting the hang-up
            control inside a <button> produced invalid HTML and a nested
            interactive element that screen readers cannot navigate. */}
        <div className="group-call-strip">
          <button
            type="button"
            className="group-call-strip-main"
            onClick={onToggleMinimize}
            title={tr("GroupCallOverlay513")}
          >
            <span className="call-strip-pulse" />
            <span className="group-call-strip-title">{title}</span>
            <span className="group-call-strip-count">
              {groupCallCollapsedText(remote.length + 1)} · {security}
            </span>
          </button>
          <button
            type="button"
            className="group-call-strip-end"
            title={tr("CallOverlay211")}
            aria-label={tr("CallOverlay211")}
            onClick={onLeave}
          >
            <Icon name="phone-off" size={20} />
          </button>
        </div>
      </>
    );
  }

  return (
    <>
      {audioSinks}
      <div className="group-call" role="dialog" aria-label={tr("App25")}>
        <header className="group-call-head">
          <div className="group-call-head-text">
            <span className="group-call-title">{title}</span>
            <span className="group-call-state">
              {joining
                ? tr("BridgeSettings141")
                : `${remote.length + 1} ${participantsWord(remote.length + 1)}`}
            </span>
            <span className="group-call-state" role="status">{security}</span>
            {security.startsWith(tr("GroupCallOverlay514")) && <details className="group-call-state">
              <summary>{tr("GroupCallOverlay515")}</summary>
              {participants.map(p => <div key={p.peer_id}>{p.display_name} · {p.device_id}</div>)}
            </details>}
            {ownerNodeName ? (
              <span className="group-call-state" title={tr("GroupCallOverlay516")}>
                SFU: {ownerNodeName}
              </span>
            ) : null}
          </div>
          <span
            className={`group-call-engine${transport === "native" ? " native" : ""}`}
            title={
              transport === "native"
                ? tr("CallOverlay183")
                : tr("GroupCallOverlay517")
            }
          >
            {transport === "native" ? tr("CallOverlay185") : "WebRTC"}
          </span>
        </header>

        {roomId && !joining && security === guestWarning && <GuestInvites key={roomId} roomId={roomId} serverUrl={serverUrl} />}

        <div className={`group-call-grid tiles-${Math.min(tiles, 9)}`}>
          <div className={`group-call-tile self${cameraOn && localStream ? " video" : ""}`}>
            {cameraOn && localStream ? (
              <TileVideo stream={localStream} mirrored />
            ) : (
              <span className="group-call-avatar">
                <span className="group-call-initials">{tr("App26")}</span>
              </span>
            )}
            <span className="group-call-name">
              {!micOn && <Icon name="mic-off" size={13} />}
              {tr("App26")}
            </span>
          </div>

          {remote.map((participant) => {
            const stream = streams[participant.peer_id];
            const video = participant.camera_on && hasVideo(stream);
            return (
              <div
                key={participant.peer_id}
                className={`group-call-tile${video ? " video" : ""}${
                  participant.screen_sharing ? " screen" : ""
                }`}
              >
                {video ? (
                  <TileVideo stream={stream ?? null} />
                ) : (
                  <span className="group-call-avatar">
                    <span className="group-call-initials">
                      {initials(participant.display_name)}
                    </span>
                  </span>
                )}
                <span className="group-call-name">
                  {participant.muted && <Icon name="mic-off" size={13} />}
                  {participant.screen_sharing && <Icon name="screen-share" size={13} />}
                  {participant.user_id.startsWith("guest:") && <strong className="guest-mark">{tr("GroupCallOverlay518")}</strong>}
                  {participant.display_name}
                </span>
              </div>
            );
          })}
        </div>

        <footer className="group-call-controls">
          <button
            type="button"
            className={`group-call-btn${micOn ? "" : " off"}`}
            onClick={onToggleMic}
            title={micOn ? tr("CallOverlay200") : tr("CallOverlay201")}
            aria-label={micOn ? tr("CallOverlay200") : tr("CallOverlay201")}
          >
            <Icon name={micOn ? "mic" : "mic-off"} size={22} />
          </button>
          <button
            type="button"
            className={`group-call-btn${cameraOn ? "" : " off"}`}
            onClick={onToggleCamera}
            disabled={transport === "native"}
            title={
              transport === "native"
                ? tr("GroupCallOverlay519")
                : cameraOn
                  ? tr("CallOverlay202")
                  : tr("CallOverlay203")
            }
            aria-label={
              transport === "native"
                ? tr("GroupCallOverlay519")
                : cameraOn
                  ? tr("CallOverlay202")
                  : tr("CallOverlay203")
            }
          >
            <Icon name={cameraOn ? "video-cam" : "video-off"} size={22} />
          </button>
          <button
            type="button"
            className="group-call-btn"
            onClick={onToggleMinimize}
            title={tr("CallOverlay180")}
            aria-label={tr("GroupCallOverlay520")}
          >
            <Icon name="chevron-down" size={22} />
          </button>
          <button
            type="button"
            className="group-call-btn end"
            onClick={onLeave}
            title={tr("CallOverlay211")}
            aria-label={tr("CallOverlay211")}
          >
            <Icon name="phone-off" size={24} />
          </button>
        </footer>
      </div>
    </>
  );
}
