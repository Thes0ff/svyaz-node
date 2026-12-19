import { useEffect, useState } from "react";
import { invoke } from "../bridge";
import type { Perk } from "../types";
import { usePerk } from "./PerkBadge";

// Content-addressed avatar cache: a re-upload changes the hash, so stale bytes
// are never shown and no explicit invalidation is needed.
const cache = new Map<string, string>();
const inflight = new Map<string, Promise<string>>();

export function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return "?";
  if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
  return `${parts[0][0] ?? ""}${parts[1][0] ?? ""}`.toUpperCase();
}

function colorFor(seed: string): string {
  let hash = 0;
  for (let i = 0; i < seed.length; i += 1) hash = (hash * 31 + seed.charCodeAt(i)) | 0;
  // Приглушённые градиенты: аватар не спорит с акцентом интерфейса и
  // одинаково читается на тёмной и светлой теме.
  const palette = [
    "linear-gradient(135deg, #2f66e6, #5b8def)",
    "linear-gradient(135deg, #6d5bd0, #8b7ae6)",
    "linear-gradient(135deg, #b3567f, #d1789b)",
    "linear-gradient(135deg, #b06a3a, #d18b57)",
    "linear-gradient(135deg, #2f8f88, #4fb3a9)",
    "linear-gradient(135deg, #5b7a4a, #7d9c6a)",
    "linear-gradient(135deg, #9c5157, #bd7076)",
  ];
  return palette[Math.abs(hash) % palette.length];
}

function loadAvatar(avatarId: string, hash: string): Promise<string> {
  const key = `${avatarId}:${hash}`;
  const cached = cache.get(key);
  if (cached) return Promise.resolve(cached);
  const running = inflight.get(key);
  if (running) return running;
  const promise = invoke<string>("avatar_data", { avatarId, hash })
    .then((url) => {
      cache.set(key, url);
      inflight.delete(key);
      return url;
    })
    .catch(() => {
      inflight.delete(key);
      return "";
    });
  inflight.set(key, promise);
  return promise;
}

/**
 * Resolve an avatar to a `data:` URL, or `""` while it loads / when absent.
 * Exported so the group-photo preview can reuse the same content-addressed
 * cache instead of downloading the bytes a second time.
 */
export function useAvatarUrl(avatarId?: string | null, hash?: string | null): string {
  const [url, setUrl] = useState("");

  useEffect(() => {
    let cancelled = false;
    if (avatarId && hash) {
      void loadAvatar(avatarId, hash).then((next) => {
        if (!cancelled) setUrl(next);
      });
    } else {
      setUrl("");
    }
    return () => {
      cancelled = true;
    };
  }, [avatarId, hash]);

  return url;
}

export default function Avatar({
  user,
  avatarId,
  hash,
  name,
  className,
  title,
}: {
  avatarId?: string | null;
  hash?: string | null;
  name: string;
  className?: string;
  title?: string;
  user?: Perk | null;
}) {
  const level = usePerk(user);
  const tooltip = level ? `${title ?? name} · ${level.label}` : title ?? name;
  const url = useAvatarUrl(avatarId, hash);
  const extra = className?.trim() ? ` ${className.trim()}` : "";

  if (url) {
    return (
      <span className={`avatar avatar-img-wrap${extra}`} data-perk={level?.tier} title={tooltip}>
        <img className="avatar-img" src={url} alt={name} />
      </span>
    );
  }

  return (
    <span
      className={`avatar avatar-initials${extra}`}
      style={{ background: colorFor(name || "?") }}
      data-perk={level?.tier}
      title={tooltip}
    >
      {initialsOf(name)}
    </span>
  );
}
