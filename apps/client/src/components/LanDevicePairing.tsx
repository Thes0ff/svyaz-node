import { t as tr } from "../i18n.ts";
import { useEffect, useRef, useState } from "react";
import { isTauri } from "../bridge";
import { captureMedia, isAccessError } from "../permissions";
import { getBarcodeDetector } from "../qrScanner";
import { lanPairCancel, lanPairPoll, lanPairStart, type LanPairSession } from "../localServer";

const MAX_PAIR_CODE_LENGTH = 1024;

export default function LanDevicePairing({ onApproved }: { onApproved: () => Promise<unknown> | unknown }) {
  const [code, setCode] = useState("");
  const [session, setSession] = useState<LanPairSession | null>(null);
  const [busy, setBusy] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState("");
  const video = useRef<HTMLVideoElement>(null);
  const stream = useRef<MediaStream | null>(null);
  const activeSessionId = useRef<string | null>(null);
  const mounted = useRef(false);
  const onApprovedRef = useRef(onApproved);
  onApprovedRef.current = onApproved;

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      stream.current?.getTracks().forEach(track => track.stop());
      const id = activeSessionId.current;
      activeSessionId.current = null;
      if (id) void lanPairCancel(id).catch(() => undefined);
    };
  }, []);

  useEffect(() => {
    if (!session || session.status !== "pending") return;
    const id = session.id;
    let active = true;
    let timer = 0;
    async function poll() {
      try {
        const next = await lanPairPoll(id);
        if (!active || activeSessionId.current !== id) return;
        setError("");
        setSession(next);
        if (next.status === "approved") {
          activeSessionId.current = null;
          try { await onApprovedRef.current(); }
          catch (reason) { if (active) setError(tr("LanDevicePairing588", { v0: String(reason) })); }
        } else if (next.status !== "pending") {
          activeSessionId.current = null;
        }
        if (active && next.status === "pending") timer = window.setTimeout(poll, 2_000);
      } catch (reason) {
        if (active && activeSessionId.current === id) {
          if (Date.now() >= session!.expires_at) {
            activeSessionId.current = null;
            setSession({ ...session!, status: "expired" });
            void lanPairCancel(id).catch(() => undefined);
            return;
          }
          setError(String(reason));
          timer = window.setTimeout(poll, 2_000);
        }
      }
    }
    timer = window.setTimeout(poll, 2_000);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [session?.id]);

  function stopCamera() {
    stream.current?.getTracks().forEach(track => track.stop());
    stream.current = null;
    setScanning(false);
  }

  useEffect(() => {
    if (!scanning) return;
    const current = stream.current;
    const element = video.current;
    const Detector = getBarcodeDetector();
    if (!current || !element || !Detector) return;
    element.srcObject = current;
    void element.play().catch(() => undefined);
    const detector = new Detector({ formats: ["qr_code"] });
    let active = true;
    let timer = 0;
    async function scan() {
      if (!active) return;
      try {
        const value = (await detector.detect(element!))[0]?.rawValue;
        if (active && value) {
          if (value.length > MAX_PAIR_CODE_LENGTH) setError(tr("LanDevicePairing589"));
          else setCode(value);
          stopCamera();
          return;
        }
      } catch { /* camera frame is not ready */ }
      if (active) timer = window.setTimeout(scan, 350);
    }
    timer = window.setTimeout(scan, 400);
    return () => { active = false; window.clearTimeout(timer); };
  }, [scanning]);

  async function beginScan() {
    setError("");
    if (!navigator.mediaDevices?.getUserMedia || !getBarcodeDetector()) {
      setError(tr("LanDevicePairing590")); return;
    }
    try {
      const camera = await captureMedia({ video: { facingMode: "environment" }, audio: false });
      if (!mounted.current || stream.current) {
        camera.getTracks().forEach(track => track.stop());
        return;
      }
      stream.current = camera;
      setScanning(true);
    } catch (reason) {
      if (!isAccessError(reason)) setError(tr("LanDevicePairing591"));
    }
  }

  async function submit() {
    const submitted = code.trim();
    if (!submitted || submitted.length > MAX_PAIR_CODE_LENGTH || busy) return;
    stopCamera();
    setBusy(true); setError("");
    try {
      const next = await lanPairStart(submitted);
      if (!mounted.current) {
        if (next.status === "pending") void lanPairCancel(next.id).catch(() => undefined);
        return;
      }
      setSession(next);
      setCode("");
      activeSessionId.current = next.status === "pending" ? next.id : null;
    } catch (reason) { if (mounted.current) setError(String(reason)); }
    finally { if (mounted.current) setBusy(false); }
  }

  async function cancel() {
    const id = activeSessionId.current;
    if (!id) { reset(); return; }
    activeSessionId.current = null;
    setSession(null);
    setCode("");
    setError("");
    try { await lanPairCancel(id); }
    catch (reason) { if (mounted.current) setError(String(reason)); }
  }

  function reset() {
    activeSessionId.current = null;
    setSession(null); setCode(""); setError("");
  }

  if (!isTauri()) return null;
  return <section className="card" aria-label={tr("LanDevicePairing592")}>
    <div className="setting-title">{tr("LanDevicePairing593")}</div>
    {!session && <>
    <p className="muted small">{tr("LanDevicePairing594")}</p>
    <label className="field"><span className="muted small">{tr("LanDevicePairing595")}</span><input value={code} maxLength={MAX_PAIR_CODE_LENGTH} onChange={event => { setCode(event.target.value); setError(""); }} placeholder={tr("LanDevicePairing596")} spellCheck={false} /></label>
    <div className="node-connect-actions">
      <button type="button" className="ghost small-btn" disabled={busy || scanning} onClick={() => void beginScan()}>{tr("LanDevicePairing597")}</button>
      <button type="button" className="primary small-btn" disabled={!code.trim() || busy || !!session} onClick={() => void submit()}>{busy ? tr("LanDevicePairing598") : tr("LanDevicePairing599")}</button>
    </div>
    {scanning && <div><video ref={video} muted playsInline style={{width: "100%", maxHeight: 280}} /><button type="button" className="ghost small-btn" onClick={stopCamera}>{tr("LanDevicePairing600")}</button></div>}
    </>}
    {session && <div className="node-note">
      <p>{tr("LanDevicePairing601")} <strong className="node-fingerprint">{session.sas}</strong> {tr("LanDevicePairing602")} <strong>{session.user_id}</strong>.</p>
      <p className="muted small">{session.status === "pending" ? tr("LanDevicePairing603") : session.status === "approved" ? tr("LanDevicePairing604", { v0: session.user_id }) : session.status === "rejected" ? tr("LanDevicePairing605") : tr("LanDevicePairing606")}</p>
      {session.status === "pending" ? <button type="button" className="ghost small-btn" onClick={() => void cancel()}>{tr("LanDevicePairing607")}</button> : <button type="button" className="ghost small-btn" onClick={reset}>{tr("LanDevicePairing608")}</button>}
    </div>}
    {error && <div className="login-error" role="alert">{error}</div>}
  </section>;
}
