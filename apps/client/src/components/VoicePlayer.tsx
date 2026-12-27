import { t as tr } from "../i18n.ts";
import { useEffect, useMemo, useRef, useState } from "react";
import { claimPlayback, computeWaveform, fallbackWaveform, releasePlayback } from "../audio";
import { formatDuration } from "../format";
import { describePlaybackFailure } from "../media";
import Icon from "./Icon";

const BARS = 32;
const RATES = [1, 1.5, 2];

export default function VoicePlayer({
  id,
  url,
  durationMs,
  mime,
  mine,
}: {
  id: string;
  url: string;
  durationMs: number;
  mime?: string | null;
  mine?: boolean;
}) {
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [current, setCurrent] = useState(0);
  const [duration, setDuration] = useState(durationMs > 0 ? durationMs / 1000 : 0);
  const [rateIndex, setRateIndex] = useState(0);
  const [wave, setWave] = useState<number[]>(() => fallbackWaveform(id || url, BARS));
  const [failure, setFailure] = useState<{ message: string; detail: string } | null>(null);

  const idRef = useRef(id);
  idRef.current = id;

  useEffect(() => {
    setWave(fallbackWaveform(id || url, BARS));
    setFailure(null);
    let cancelled = false;
    void computeWaveform(url, BARS).then((bars) => {
      if (!cancelled) setWave(bars);
    });
    return () => {
      cancelled = true;
    };
  }, [id, url]);

  useEffect(() => {
    const audio = audioRef.current;
    if (audio) audio.playbackRate = RATES[rateIndex];
  }, [rateIndex]);

  useEffect(() => {
    return () => releasePlayback(idRef.current);
  }, []);

  const total = useMemo(() => {
    if (duration > 0) return duration;
    return durationMs > 0 ? durationMs / 1000 : 0;
  }, [duration, durationMs]);

  function pause() {
    audioRef.current?.pause();
  }

  async function toggle() {
    const audio = audioRef.current;
    if (!audio) return;
    if (audio.paused) {
      claimPlayback(id, pause);
      try {
        // Called synchronously inside the tap handler so iOS keeps the user
        // gesture. A blob URL created after decryption is already attached.
        await audio.play();
        setPlaying(true);
        setFailure(null);
      } catch (error) {
        // NotAllowedError means iOS dropped the gesture (slow decrypt). The URL
        // stays attached, so the next tap starts playback — never a red error.
        setFailure(describePlaybackFailure(mime, error));
        setPlaying(false);
      }
    } else {
      audio.pause();
    }
  }

  function seekToFraction(fraction: number) {
    const audio = audioRef.current;
    if (!audio || total <= 0) return;
    const target = Math.max(0, Math.min(1, fraction)) * total;
    try {
      audio.currentTime = target;
    } catch {
      /* stream may not be seekable yet */
    }
    setCurrent(target);
  }

  function onWaveClick(event: React.MouseEvent<HTMLDivElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    if (rect.width > 0) seekToFraction((event.clientX - rect.left) / rect.width);
  }

  const progress = total > 0 ? Math.min(1, current / total) : 0;

  return (
    <div className={`voice-player ${mine ? "mine" : ""} ${playing ? "playing" : ""}`}>
      <button
        type="button"
        className="voice-toggle"
        onClick={() => void toggle()}
        aria-label={playing ? tr("AudioFilePlayer122") : tr("VoicePlayer1508")}
      >
        {playing ? <Icon name="pause" size={16} /> : <Icon name="play" size={16} />}
      </button>
      <div className="voice-main">
        <div
          className="voice-wave"
          onClick={onWaveClick}
          role="slider"
          tabIndex={0}
          aria-label={tr("VoicePlayer1509")}
          aria-valuemin={0}
          aria-valuemax={Math.round(total)}
          aria-valuenow={Math.round(current)}
          onKeyDown={(event) => {
            if (event.key === "ArrowRight") {
              event.preventDefault();
              seekToFraction(progress + 0.05);
            } else if (event.key === "ArrowLeft") {
              event.preventDefault();
              seekToFraction(progress - 0.05);
            }
          }}
        >
          {wave.map((value, index) => (
            <span
              key={index}
              className={`voice-bar ${index / wave.length <= progress ? "played" : ""}`}
              style={{ height: `${Math.round(value * 100)}%` }}
            />
          ))}
        </div>
        <div className="voice-meta">
          <span>
            {formatDuration(current * 1000)} / {formatDuration(total * 1000)}
          </span>
          {failure && (
            <span className="voice-error" title={failure.detail}>
              {failure.message}
            </span>
          )}
        </div>
      </div>
      <button
        type="button"
        className="voice-rate"
        title={tr("VoicePlayer1510")}
        onClick={() => setRateIndex((index) => (index + 1) % RATES.length)}
      >
        {RATES[rateIndex]}x
      </button>
      <audio
        ref={audioRef}
        src={url}
        preload="metadata"
        onLoadedMetadata={(event) => {
          const value = event.currentTarget.duration;
          if (Number.isFinite(value) && value > 0) setDuration(value);
          else if (durationMs > 0) setDuration(durationMs / 1000);
        }}
        onTimeUpdate={(event) => setCurrent(event.currentTarget.currentTime)}
        onPlay={() => setPlaying(true)}
        onPause={() => {
          setPlaying(false);
          releasePlayback(id);
        }}
        onEnded={() => {
          setPlaying(false);
          setCurrent(0);
          releasePlayback(id);
        }}
        onError={(event) => {
          setFailure(describePlaybackFailure(mime, event.currentTarget.error));
          setPlaying(false);
        }}
      />
    </div>
  );
}
