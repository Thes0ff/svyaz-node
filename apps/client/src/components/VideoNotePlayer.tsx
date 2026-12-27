import { t as tr } from "../i18n.ts";
import { useEffect, useRef, useState } from "react";
import { claimPlayback, releasePlayback } from "../audio";
import { formatDuration } from "../format";
import Icon from "./Icon";
import { describePlaybackFailure } from "../media";
import { videoNoteProgress } from "../videoNoteProgress";

export default function VideoNotePlayer({
  id,
  url,
  durationMs,
  mime,
}: {
  id: string;
  url: string;
  durationMs: number;
  mime?: string | null;
}) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [progress, setProgress] = useState(0);
  const [failure, setFailure] = useState<{ message: string; detail: string } | null>(null);

  const idRef = useRef(id);
  idRef.current = id;

  useEffect(() => {
    setFailure(null);
    setProgress(0);
  }, [url]);

  // iOS fires `timeupdate` inconsistently for blob-backed video and may report
  // `duration` as NaN/Infinity, which froze the ring on a dot at 12 o'clock.
  // A rAF loop reads `currentTime` every frame while playing; the fallback
  // duration comes from the sender's metadata.
  useEffect(() => {
    if (!playing || typeof requestAnimationFrame === "undefined") return;
    let frame = 0;
    const tick = () => {
      const video = videoRef.current;
      if (video) {
        setProgress(videoNoteProgress(video.currentTime, video.duration, durationMs));
      }
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(frame);
  }, [playing, durationMs]);

  useEffect(() => {
    return () => releasePlayback(idRef.current);
  }, []);

  // Scrolling a playing note out of view pauses it. `releasePlayback` runs from
  // `onPause`, so another player can take over immediately.
  useEffect(() => {
    const video = videoRef.current;
    if (!video || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting && !video.paused) video.pause();
        }
      },
      { threshold: 0.15 },
    );
    observer.observe(video);
    return () => observer.disconnect();
  }, [url]);

  function pause() {
    videoRef.current?.pause();
  }

  /** Re-read the clock after metadata/seek events; harmless before playback. */
  function syncProgress() {
    const video = videoRef.current;
    if (!video) return;
    setProgress(videoNoteProgress(video.currentTime, video.duration, durationMs));
  }

  function toggle() {
    const video = videoRef.current;
    if (!video) return;
    if (video.paused) {
      claimPlayback(id, pause);
      video.play().then(
        () => setFailure(null),
        (error) => {
          // iOS may reject the first play() after an async decrypt; the blob
          // URL is still attached, so the next tap works.
          setFailure(describePlaybackFailure(mime, error));
          setPlaying(false);
        },
      );
    } else {
      video.pause();
    }
  }

  return (
    <div className={`video-note-block ${playing ? "playing" : ""} ${failure ? "failed" : ""}`}>
      <div
        className="video-note-wrap"
        role="button"
        tabIndex={0}
        aria-label={playing ? tr("AudioFilePlayer122") : tr("VideoNotePlayer1497")}
        title={failure ? `${failure.message} (${failure.detail})` : undefined}
        onClick={toggle}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            toggle();
          }
        }}
      >
        <svg className="video-note-ring" viewBox="0 0 100 100" aria-hidden="true">
          <circle className="video-note-ring-bg" cx="50" cy="50" r="48" />
          {/* Before playback the dash has zero length; with `round` caps that
              renders as a stray green dot at 12 o'clock, so hide it. */}
          <circle
            className="video-note-ring-fg"
            cx="50"
            cy="50"
            r="48"
            pathLength={100}
            strokeDasharray="100"
            strokeDashoffset={100 - progress * 100}
            style={{ opacity: progress > 0 ? 1 : 0 }}
          />
        </svg>
        <video
          ref={videoRef}
          className="video-note"
          src={url}
          playsInline
          preload="metadata"
          {...{ "webkit-playsinline": "true" }}
          onPlay={() => {
            setPlaying(true);
            syncProgress();
          }}
          onPause={() => {
            setPlaying(false);
            syncProgress();
            releasePlayback(id);
          }}
          onEnded={() => {
            setPlaying(false);
            setProgress(0);
            releasePlayback(id);
          }}
          onLoadedMetadata={syncProgress}
          onDurationChange={syncProgress}
          onSeeked={syncProgress}
          onTimeUpdate={syncProgress}
          onError={(event) => {
            setFailure(describePlaybackFailure(mime, event.currentTarget.error));
            setPlaying(false);
          }}
        />
        {!playing && (
          <span className="video-note-play" aria-hidden="true">
            <Icon name={failure ? "alert" : "play"} size={22} />
          </span>
        )}
        <span className="video-note-duration">
          {formatDuration(durationMs)}
        </span>
      </div>
      {failure && (
        <div className="media-error-note" role="status">
          {failure.message}
          <span className="media-error-code">{failure.detail}</span>
        </div>
      )}
    </div>
  );
}
