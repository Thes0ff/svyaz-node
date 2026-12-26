import { useCallback, useEffect, useRef, useState } from "react";
import { createSdpQueue, normalizeIceServers, parseOfferSlots, slotTransceiverIndex } from "../groupCall";
import type { IceServerConfig } from "../types";
import { parseNodeAddress } from "../nodeSetup.ts";
import { captureMedia, isAccessError } from "../permissions.ts";

type Participant = {
  peer_id: number;
  user_id: string;
  display_name: string;
  muted: boolean;
  camera_on: boolean;
  screen_sharing: boolean;
};

type RoomInfo = {
  node_name: string;
  active: boolean;
  guest_calls_enabled: boolean;
  room_id: string;
};

const buttonStyle: React.CSSProperties = {
  border: "1px solid #ffffff30", borderRadius: 999, padding: "12px 18px",
  color: "inherit", background: "#ffffff12", font: "inherit", cursor: "pointer",
};

/** A deliberately isolated PWA guest surface: it never touches account state or storage. */
export default function GuestCall({ base, token }: { base: string; token: string }) {
  const [room, setRoom] = useState<RoomInfo | null>(null);
  const [name, setName] = useState("");
  const [participants, setParticipants] = useState<Participant[]>([]);
  const [remoteStreams, setRemoteStreams] = useState<Record<number, MediaStream>>({});
  const [localStream, setLocalStream] = useState<MediaStream | null>(null);
  const [micOn, setMicOn] = useState(true);
  const [cameraOn, setCameraOn] = useState(false);
  const [joined, setJoined] = useState(false);
  const [logoUrl, setLogoUrl] = useState("");
  // The guest surface stays self-contained: the documents are rendered as
  // pre-wrapped plain text, so a hostile operator body cannot inject markup.
  const [legal, setLegal] = useState<{ version: number; contact: string; terms_markdown: string; privacy_markdown: string } | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const localRef = useRef<MediaStream | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const cameraIndex = useRef(1);
  const meter = useRef<HTMLMeterElement>(null);
  const activeRoom = useRef("");

  const endpoint = (path: string) => {
    const address = parseNodeAddress(base);
    if (!address) throw new Error("Для публичного узла требуется HTTPS.");
    return `${address}${path}`;
  };
  const request = async <T,>(path: string, init?: RequestInit): Promise<T> => {
    const response = await fetch(endpoint(path), { ...init, redirect: "error" });
    if (!response.ok) {
      const body = await response.json().catch(() => null) as { message?: string; error?: string } | null;
      throw new Error(body?.message ?? body?.error ?? `Ошибка сервера (${response.status})`);
    }
    return response.json() as Promise<T>;
  };

  useEffect(() => {
    let disposed = false;
    void request<RoomInfo>(`/api/guest/calls/${encodeURIComponent(token)}`).then((info) => {
      if (disposed) return;
      setRoom(info);
    }).catch((reason: unknown) => {
      if (!disposed) setError(reason instanceof Error ? reason.message : "Не удалось загрузить звонок");
    });
    void request<{ branding?: { logo_url?: string | null } }>("/api/node/info").then((node) => {
      if (disposed) return;
      const logo = node.branding?.logo_url;
      if (logo === "/api/node/logo") setLogoUrl(endpoint(logo));
    }).catch(() => undefined);
    void request<{ version?: number; contact?: string; terms_markdown?: string; privacy_markdown?: string }>("/api/node/legal").then((docs) => {
      if (disposed) return;
      const terms = typeof docs.terms_markdown === "string" ? docs.terms_markdown : "";
      const privacy = typeof docs.privacy_markdown === "string" ? docs.privacy_markdown : "";
      if (!terms && !privacy) return;
      setLegal({
        version: typeof docs.version === "number" ? docs.version : 0,
        contact: typeof docs.contact === "string" ? docs.contact : "",
        terms_markdown: terms,
        privacy_markdown: privacy,
      });
    }).catch(() => undefined);
    return () => { disposed = true; };
  }, [base, token]);

  useEffect(() => {
    const video = videoRef.current;
    if (video && localStream) {
      video.srcObject = localStream;
      void video.play().catch(() => undefined);
    }
  }, [localStream, cameraOn]);

  useEffect(() => {
    if (!localStream || joined || !window.AudioContext) return;
    const context = new AudioContext();
    const analyser = context.createAnalyser();
    context.createMediaStreamSource(localStream).connect(analyser);
    const samples = new Float32Array(analyser.fftSize);
    const timer = window.setInterval(() => {
      analyser.getFloatTimeDomainData(samples);
      if (meter.current) meter.current.value = Math.sqrt(samples.reduce((sum, v) => sum + v * v, 0) / samples.length);
    }, 100);
    return () => { clearInterval(timer); void context.close(); };
  }, [localStream, joined]);

  const cleanup = useCallback((notify: boolean) => {
    const ws = wsRef.current;
    if (notify && ws?.readyState === WebSocket.OPEN && activeRoom.current) {
      ws.send(JSON.stringify({ type: "group_call_leave", data: { chat_id: activeRoom.current } }));
    }
    wsRef.current = null;
    ws?.close();
    pcRef.current?.close();
    pcRef.current = null;
    for (const track of localRef.current?.getTracks() ?? []) track.stop();
    localRef.current = null;
    setBusy(false);
    setCameraOn(false);
    setMicOn(true);
    activeRoom.current = "";
    setLocalStream(null);
    setParticipants([]);
    setRemoteStreams({});
    setJoined(false);
  }, []);

  useEffect(() => () => cleanup(false), [cleanup]);

  const startPreview = async (video: boolean) => {
    try {
      setError("");
      const stream = await captureMedia({ audio: true, video });
      for (const track of localRef.current?.getTracks() ?? []) track.stop();
      localRef.current = stream;
      setLocalStream(stream);
      setMicOn(stream.getAudioTracks()[0]?.enabled ?? true);
      setCameraOn(stream.getVideoTracks().length > 0);
    } catch (reason) {
      const reported = isAccessError(reason);
      if (!reported) setError(reason instanceof Error ? reason.message : "Не удалось получить доступ к микрофону или камере");
    }
  };

  const join = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!room || busy || joined || wsRef.current) return;
    setBusy(true); setError("");
    try {
      const media = localRef.current ?? await captureMedia({ audio: true, video: false });
      localRef.current = media;
      setLocalStream(media);
      const result = await request<{ token: string; guest_id: string; room_id: string; exp: number }>(
        `/api/guest/calls/${encodeURIComponent(token)}/join`,
        { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ display_name: name.trim() }) },
      );
      const ice = await request<{ ice_servers: IceServerConfig[] }>(
        `/api/guest/rooms/${encodeURIComponent(result.room_id)}/ice`,
        { headers: { Authorization: `Bearer ${result.token}` } },
      );
      const socketUrl = new URL(endpoint(`/ws/guest/${encodeURIComponent(result.room_id)}`));
      socketUrl.protocol = socketUrl.protocol === "https:" ? "wss:" : "ws:";
      const ws = new WebSocket(socketUrl);
      wsRef.current = ws;
      activeRoom.current = result.room_id;
      const pc = new RTCPeerConnection({ iceServers: normalizeIceServers(ice.ice_servers) });
      const queue = createSdpQueue();
      pcRef.current = pc;
      pc.onicecandidate = (e) => {
        if (e.candidate && ws.readyState === WebSocket.OPEN) {
          ws.send(JSON.stringify({ type: "group_call_ice", data: { chat_id: result.room_id, candidate: e.candidate.candidate } }));
        }
      };
      pc.ontrack = (e) => {
        const stream = e.streams[0] ?? new MediaStream([e.track]);
        const match = /svyaz-(\d+)/.exec(stream.id);
        if (match) {
          const peerId = Number(match[1]);
          setRemoteStreams((current) => ({ ...current, [peerId]: stream }));
        }
      };
      pc.onconnectionstatechange = () => {
        if (pc.connectionState === "failed") setError("Не удалось установить защищённое медиасоединение");
      };
      ws.onopen = () => {
        ws.send(JSON.stringify({ token: result.token }));
        ws.send(JSON.stringify({ type: "group_call_join", data: { chat_id: result.room_id } }));
        ws.send(JSON.stringify({ type: "group_call_state", data: {
          chat_id: result.room_id, muted: !(media.getAudioTracks()[0]?.enabled ?? true),
          camera_on: media.getVideoTracks().length > 0, screen_sharing: false, audio_level: null,
        } }));
      };
      ws.onmessage = (message) => {
        let event: { type?: string; data?: Record<string, unknown> };
        try { event = JSON.parse(String(message.data)); } catch { return; }
        const data = event.data ?? {};
        if (data.chat_id && data.chat_id !== result.room_id) return;
        if (event.type === "group_call_participants") {
          const ownId = result.guest_id.startsWith("guest:") ? result.guest_id : `guest:${result.guest_id}`;
          const next = (data.participants as Participant[] ?? []).filter((p) => p.user_id !== ownId);
          setParticipants(next);
        } else if (event.type === "group_call_sdp" && data.kind === "offer" && typeof data.sdp === "string") {
          const sdp = data.sdp;
          void queue.run(async () => {
            await pc.setRemoteDescription({ type: "offer", sdp });
            const transceivers = pc.getTransceivers();
            const slots = parseOfferSlots(sdp);
            cameraIndex.current = slotTransceiverIndex(slots, "camera");
            for (const slot of ["audio", "camera", "screen"] as const) {
              const transceiver = transceivers[slotTransceiverIndex(slots, slot)];
              if (!transceiver) continue;
              transceiver.direction = "sendonly";
              const track = slot === "audio" ? localRef.current?.getAudioTracks()[0]
                : slot === "camera" ? localRef.current?.getVideoTracks()[0] : undefined;
              await transceiver.sender.replaceTrack(track ?? null);
            }
            const answer = await pc.createAnswer();
            await pc.setLocalDescription(answer);
            ws.send(JSON.stringify({ type: "group_call_sdp", data: { chat_id: result.room_id, sdp: answer.sdp ?? "", kind: "answer" } }));
            setJoined(true);
            setBusy(false);
          }).catch(() => { if (wsRef.current === ws) { cleanup(true); setError("Не удалось согласовать медиапоток"); } });
        } else if (event.type === "group_call_ice" && typeof data.candidate === "string") {
          const candidate = data.candidate;
          void queue.run(() => pc.addIceCandidate({ candidate, sdpMLineIndex: 0 })).catch(() => undefined);
        } else if (event.type === "group_call_ended" || event.type === "group_call_error") {
          setError(event.type === "group_call_ended" ? "Звонок завершён" : String(data.message ?? "Не удалось войти в звонок"));
          cleanup(false);
        } else if (event.type === "error") {
          setError(String(data.message ?? "Гостевой доступ к звонку отклонён"));
          cleanup(false);
        }
      };
      ws.onerror = () => setError("Соединение с узлом прервано");
      ws.onclose = () => { if (wsRef.current === ws) { cleanup(false); setError("Соединение с узлом закрыто"); } };
    } catch (reason) {
      cleanup(false);
      if (!isAccessError(reason)) setError(reason instanceof Error ? reason.message : "Не удалось подключиться к звонку");
    }
  };

  const toggleMic = () => {
    const track = localRef.current?.getAudioTracks()[0];
    if (!track) return;
    track.enabled = !track.enabled; setMicOn(track.enabled);
    wsRef.current?.send(JSON.stringify({ type: "group_call_state", data: { chat_id: activeRoom.current, muted: !track.enabled, camera_on: null, screen_sharing: null, audio_level: null } }));
  };
  const toggleCamera = async () => {
    if (!localRef.current) return;
    if (cameraOn) {
      const track = localRef.current.getVideoTracks()[0];
      if (track) {
        const cameraSlot = pcRef.current?.getTransceivers()[cameraIndex.current];
        if (cameraSlot) await cameraSlot.sender.replaceTrack(null).catch(() => undefined);
        track.stop(); localRef.current.removeTrack(track);
      }
      setCameraOn(false); setLocalStream(new MediaStream(localRef.current.getTracks()));
    } else {
      try {
        const video = await captureMedia({ video: true, audio: false });
        const track = video.getVideoTracks()[0];
        if (!track) return;
        localRef.current.addTrack(track);
        const cameraSlot = pcRef.current?.getTransceivers()[cameraIndex.current];
        if (cameraSlot) await cameraSlot.sender.replaceTrack(track);
        setCameraOn(true); setLocalStream(new MediaStream(localRef.current.getTracks()));
      } catch (error) { if (!isAccessError(error)) setError("Не удалось включить камеру"); return; }
    }
    wsRef.current?.send(JSON.stringify({ type: "group_call_state", data: { chat_id: activeRoom.current, muted: null, camera_on: !cameraOn, screen_sharing: null, audio_level: null } }));
  };

  const title = room?.node_name || "Гостевой звонок";
  return <main style={{ height: "100dvh", overflow: "auto", boxSizing: "border-box", padding: 24, display: "grid", placeItems: "center", color: "#fff", background: "radial-gradient(ellipse at top, #203b72, #101827 65%)", fontFamily: "system-ui, sans-serif" }}>
    <section style={{ width: "min(100%, 720px)", textAlign: "center" }}>
      {logoUrl && <img src={logoUrl} alt="" onError={() => setLogoUrl("")} style={{ width: 64, height: 64, objectFit: "contain", borderRadius: 16 }} />}
      <h1 style={{ margin: "16px 0 4px" }}>Гостевой звонок</h1><p style={{ opacity: .75, marginTop: 0 }}>{title}</p>
      {error && <p role="alert" style={{ color: "#ffb4ab" }}>{error}</p>}
      {!room ? <p>Проверяем приглашение…</p> : !room.guest_calls_enabled ? <p>Гостевые звонки отключены на этом узле.</p> : !room.active ? <p>Это приглашение больше не действует.</p> : <>
        <div style={{ position: "relative", minHeight: 240, display: "grid", placeItems: "center", borderRadius: 24, background: "#070d18", overflow: "hidden", margin: "24px 0" }}>
          {cameraOn && localStream ? <video ref={videoRef} autoPlay muted playsInline style={{ width: "100%", maxHeight: 420, objectFit: "cover", transform: "scaleX(-1)" }} /> : <div style={{ opacity: .8 }}>Предпросмотр микрофона{joined ? " · участник звонка" : " · можно подключиться без камеры"}</div>}
          {joined && <span style={{ position: "absolute", top: 12, left: 12, background: "#111c", borderRadius: 99, padding: "7px 12px" }}>Гость · {name}</span>}
        </div>
        {!joined ? <form onSubmit={join} style={{ display: "grid", gap: 14, maxWidth: 420, margin: "auto" }}>
          <label style={{ textAlign: "left" }}>Имя для звонка<input aria-label="Имя для звонка" value={name} onChange={(e) => setName(e.target.value)} required maxLength={48} autoComplete="name" style={{ display: "block", width: "100%", boxSizing: "border-box", marginTop: 6, padding: 12, borderRadius: 10, border: "1px solid #ffffff40", background: "#101827", color: "white", font: "inherit" }} /></label>
          <div style={{ display: "flex", justifyContent: "center", gap: 10, flexWrap: "wrap" }}>
            <button type="button" style={buttonStyle} onClick={() => void startPreview(cameraOn)}>Проверить микрофон</button>
            <button type="button" style={buttonStyle} onClick={() => void startPreview(!cameraOn)}>{cameraOn ? "Выключить камеру" : "Предпросмотр камеры"}</button>
            {localStream && <meter ref={meter} aria-label="Уровень микрофона" max={0.3} />}
            <button type="submit" disabled={busy || !name.trim()} style={{ ...buttonStyle, background: "#3569ed", borderColor: "transparent" }}>{busy ? "Подключаем…" : "Войти в звонок"}</button>
          </div>
        </form> : <div style={{ display: "flex", justifyContent: "center", gap: 12 }}>
          <button type="button" style={buttonStyle} onClick={toggleMic}>{micOn ? "Выключить микрофон" : "Включить микрофон"}</button>
          <button type="button" style={buttonStyle} onClick={() => void toggleCamera()}>{cameraOn ? "Выключить камеру" : "Включить камеру"}</button>
          <button type="button" style={{ ...buttonStyle, background: "#a52828" }} onClick={() => cleanup(true)}>Выйти</button>
        </div>}
      <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))", gap: 12, marginTop: 16 }}>
        {participants.map((participant) => {
          const stream = remoteStreams[participant.peer_id];
          return <article key={participant.peer_id} style={{ position: "relative", minHeight: 140, overflow: "hidden", borderRadius: 16, background: "#070d18", display: "grid", placeItems: "center" }}>
            {participant.camera_on && stream?.getVideoTracks().length ? <video autoPlay muted playsInline ref={(element) => { if (element && element.srcObject !== stream) element.srcObject = stream; }} style={{ width: "100%", height: "100%", maxHeight: 260, objectFit: "cover" }} /> : <span>{participant.display_name}</span>}
            {stream && <audio autoPlay playsInline ref={(element) => { if (element && element.srcObject !== stream) element.srcObject = stream; }} />}
            <span style={{ position: "absolute", left: 8, bottom: 8, background: "#111c", borderRadius: 99, padding: "5px 9px" }}>{participant.display_name}{participant.user_id.startsWith("guest:") ? " · гость" : ""}</span>
          </article>;
        })}
      </div>
         <p role="note" style={{ marginTop: 26, padding: 12, border: "1px solid #ffc85770", borderRadius: 12, background: "#ffc85712", color: "#ffe2a0", fontSize: 13 }}>Гостевой доступ к звонку не обеспечивает сквозное шифрование. DTLS-SRTP защищает аудио и видео только до SFU узла; оператор узла может получить доступ к медиапотоку.</p>
         {legal && <details style={{ marginTop: 8, textAlign: "left", opacity: .8, fontSize: 13 }}>
           <summary style={{ cursor: "pointer", textAlign: "center" }}>Условия использования и политика конфиденциальности{legal.version ? ` (ред. ${legal.version})` : ""}</summary>
           {legal.terms_markdown && <><strong>Условия использования</strong><p style={{ whiteSpace: "pre-wrap" }}>{legal.terms_markdown}</p></>}
           {legal.privacy_markdown && <><strong>Политика конфиденциальности</strong><p style={{ whiteSpace: "pre-wrap" }}>{legal.privacy_markdown}</p></>}
           {legal.contact && <p style={{ opacity: .8 }}>Контакт оператора: {legal.contact}</p>}
         </details>}
      </>}
    </section>
  </main>;
}
