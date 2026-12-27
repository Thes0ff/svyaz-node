import { t as tr } from "../i18n.ts";
import { useEffect, useRef, useState } from "react";
import { claimPlayback, releasePlayback } from "../audio";
import { formatDuration } from "../format";
import Icon from "./Icon";

/** Compact player for regular audio files (music/podcast), as opposed to a
 *  recorded voice note which uses the waveform player. */
export default function AudioFilePlayer({
  id,
  url,
  fileName,
  mime,
  sizeBytes,
}: {
  id: string;
  url: string;
  fileName?: string | null;
  mime?: string | null;
  sizeBytes?: number | null;
}) {
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [current, setCurrent] = useState(0);
  const [duration, setDuration] = useState(0);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    return () => {
      releasePlayback(id);
    };
  }, [id]);

  function toggle() {
    const el = audioRef.current;
    if (!el) return;
    if (playing) {
      el.pause();
      return;
    }
    claimPlayback(id, () => {
      el.pause();
      setPlaying(false);
    });
    void el
      .play()
      .then(() => setPlaying(true))
      .catch(() => setFailed(true));
  }

  function seek(event: React.ChangeEvent<HTMLInputElement>) {
    const el = audioRef.current;
    if (!el) return;
    const value = Number(event.target.value);
    if (Number.isFinite(value)) el.currentTime = value;
    setCurrent(value);
  }

  const title = fileName?.trim() || tr("AudioFilePlayer121");
  const progress = duration > 0 ? Math.min(100, (current / duration) * 100) : 0;

  return (
    <div className={`audio-file ${failed ? "failed" : ""}`}>
      <audio
        ref={audioRef}
        src={url}
        preload="metadata"
        onLoadedMetadata={(event) => {
          const el = event.currentTarget;
          if (Number.isFinite(el.duration) && el.duration > 0) setDuration(el.duration);
        }}
        onDurationChange={(event) => {
          const el = event.currentTarget;
          if (Number.isFinite(el.duration) && el.duration > 0) setDuration(el.duration);
        }}
        onTimeUpdate={(event) => setCurrent(event.currentTarget.currentTime)}
        onPlay={() => setPlaying(true)}
        onPause={() => setPlaying(false)}
        onEnded={() => {
          setPlaying(false);
          setCurrent(0);
          releasePlayback(id);
        }}
        onError={() => setFailed(true)}
      />
      <button
        type="button"
        className="audio-play"
        onClick={toggle}
        aria-label={playing ? tr("AudioFilePlayer122") : tr("AudioFilePlayer123")}
        title={playing ? tr("AudioFilePlayer122") : tr("AudioFilePlayer123")}
      >
        {playing ? <Icon name="pause" size={16} /> : <Icon name="play" size={16} />}
      </button>
      <div className="audio-main">
        <div className="audio-title" title={title}>
          <Icon name="music" size={13} /> {title}
        </div>
        <div className="audio-track">
          <input
            type="range"
            min={0}
            max={duration || 0}
            step={0.1}
            value={Math.min(current, duration || 0)}
            onChange={seek}
            style={{ "--audio-progress": `${progress}%` } as React.CSSProperties}
            aria-label={tr("AudioFilePlayer124")}
          />
          <div className="audio-times muted small">
            <span>{formatDuration(Math.floor((current || 0) * 1000))}</span>
            <span>{duration > 0 ? formatDuration(Math.floor(duration * 1000)) : "--:--"}</span>
          </div>
        </div>
        <div className="audio-sub muted small">
          {mime ?? "audio"}
          {sizeBytes ? tr("AudioFilePlayer125", { v0: Math.max(1, Math.round(sizeBytes / 1024)) }) : ""}
        </div>
      </div>
    </div>
  );
}
