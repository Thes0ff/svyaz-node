// Shared Web Audio helpers: waveform extraction, "only one player" arbitration
// and the notification chime. No external files or fonts are involved.

let audioContext: AudioContext | null = null;

type AudioContextCtor = typeof AudioContext;

function contextCtor(): AudioContextCtor | null {
  const w = window as unknown as {
    AudioContext?: AudioContextCtor;
    webkitAudioContext?: AudioContextCtor;
  };
  return w.AudioContext ?? w.webkitAudioContext ?? null;
}

export function ensureAudioContext(): AudioContext | null {
  if (audioContext) return audioContext;
  const Ctor = contextCtor();
  if (!Ctor) return null;
  try {
    audioContext = new Ctor();
  } catch {
    audioContext = null;
  }
  return audioContext;
}

/** Deterministic pseudo-waveform so a bar is never empty if decoding fails. */
export function fallbackWaveform(seed: string, bars = 32): number[] {
  let hash = 2166136261;
  for (let i = 0; i < seed.length; i += 1) {
    hash ^= seed.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const out: number[] = [];
  for (let i = 0; i < bars; i += 1) {
    hash ^= hash << 13;
    hash ^= hash >>> 17;
    hash ^= hash << 5;
    const value = ((hash >>> 0) % 1000) / 1000;
    // Smooth envelope: quieter at the edges, speech-like in the middle.
    const envelope = 0.45 + 0.55 * Math.sin((Math.PI * (i + 0.5)) / bars);
    out.push(Math.min(1, Math.max(0.14, 0.22 + value * 0.8 * envelope)));
  }
  return out;
}

/** Decode an audio blob into ~32 normalised peak values. */
export async function computeWaveform(url: string, bars = 32): Promise<number[]> {
  const ctx = ensureAudioContext();
  if (!ctx) return fallbackWaveform(url, bars);
  try {
    const response = await fetch(url);
    const buffer = await response.arrayBuffer();
    // decodeAudioData detaches the buffer on some WebViews, so hand over a copy.
    const audio = await ctx.decodeAudioData(buffer.slice(0));
    const channel = audio.getChannelData(0);
    if (!channel.length) return fallbackWaveform(url, bars);
    const bucket = Math.max(1, Math.floor(channel.length / bars));
    const peaks: number[] = [];
    for (let i = 0; i < bars; i += 1) {
      const start = i * bucket;
      const end = Math.min(channel.length, start + bucket);
      let peak = 0;
      for (let j = start; j < end; j += 1) {
        const abs = Math.abs(channel[j]);
        if (abs > peak) peak = abs;
      }
      peaks.push(peak);
    }
    const max = Math.max(...peaks, 0.0001);
    return peaks.map((p) => Math.min(1, Math.max(0.12, (p / max) ** 0.7)));
  } catch {
    return fallbackWaveform(url, bars);
  }
}

// --- single active playback -------------------------------------------------

interface ActivePlayer {
  id: string;
  pause: () => void;
}

let active: ActivePlayer | null = null;

/** Pause whatever else is playing, then remember this player as active. */
export function claimPlayback(id: string, pause: () => void): void {
  if (active && active.id !== id) {
    try {
      active.pause();
    } catch {
      /* the old element may already be gone */
    }
  }
  active = { id, pause };
}

export function releasePlayback(id: string): void {
  if (active?.id === id) active = null;
}

// --- notification chime -----------------------------------------------------

export function playNotificationChime(): void {
  const ctx = ensureAudioContext();
  if (!ctx) return;
  void ctx.resume().catch(() => undefined);
  const now = ctx.currentTime;
  const gain = ctx.createGain();
  gain.gain.setValueAtTime(0.0001, now);
  gain.gain.exponentialRampToValueAtTime(0.12, now + 0.015);
  gain.gain.exponentialRampToValueAtTime(0.0001, now + 0.42);
  gain.connect(ctx.destination);

  const first = ctx.createOscillator();
  first.type = "sine";
  first.frequency.setValueAtTime(880, now);
  first.frequency.exponentialRampToValueAtTime(1180, now + 0.16);
  first.connect(gain);
  first.start(now);
  first.stop(now + 0.2);

  const second = ctx.createOscillator();
  second.type = "sine";
  second.frequency.setValueAtTime(1320, now + 0.16);
  second.connect(gain);
  second.start(now + 0.16);
  second.stop(now + 0.44);

  window.setTimeout(() => gain.disconnect(), 600);
}

export type CallSignalKind = "ended" | "dropped";

/** Resume on the initiating click, while WebKit still grants user activation. */
export function unlockCallSounds(): void {
  if (typeof window !== 'undefined') void ensureAudioContext()?.resume().catch(() => undefined);
}

/** Short, distinct call lifecycle cues, generated locally without media assets. */
export function playCallSignal(kind: CallSignalKind): void {
  try { scheduleCallSignal(kind); } catch { /* Playback must never block teardown. */ }
}

function scheduleCallSignal(kind: CallSignalKind): void {
  const ctx = ensureAudioContext();
  if (!ctx) return;
  void ctx.resume().catch(() => undefined);
  const now = ctx.currentTime;
  const notes = kind === "ended" ? [990, 660] : [880, 440];
  for (const [index, frequency] of notes.entries()) {
    const start = now + index * 0.14;
    const gain = ctx.createGain();
    gain.gain.setValueAtTime(0.0001, start);
    gain.gain.exponentialRampToValueAtTime(0.075, start + 0.012);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + 0.12);
    gain.connect(ctx.destination);
    const oscillator = ctx.createOscillator();
    oscillator.onended = () => gain.disconnect();
    oscillator.type = "sine";
    oscillator.frequency.setValueAtTime(frequency, start);
    oscillator.connect(gain);
    oscillator.start(start);
    oscillator.stop(start + 0.12);
  }
}

// --- incoming-call ringtone -------------------------------------------------

interface Ringtone {
  stop: () => void;
}

let activeRingtone: Ringtone | null = null;

/**
 * Looping two-tone ring. Returns a handle whose `stop()` releases everything.
 * Safe to call when the AudioContext is unavailable — it just does nothing.
 */
export function startRingtone(): Ringtone {
  stopRingtone();
  const ctx = ensureAudioContext();
  if (!ctx) return { stop: () => undefined };
  void ctx.resume().catch(() => undefined);

  let timer: number | null = null;
  let disposed = false;
  const media = 0.16;
  const gain = ctx.createGain();
  gain.gain.value = 0.0001;
  gain.connect(ctx.destination);

  const burst = () => {
    if (disposed) return;
    const now = ctx.currentTime;
    gain.gain.cancelScheduledValues(now);
    gain.gain.setValueAtTime(0.0001, now);
    gain.gain.exponentialRampToValueAtTime(0.14, now + 0.03);
    gain.gain.setValueAtTime(0.14, now + media);
    gain.gain.exponentialRampToValueAtTime(0.0001, now + media + 0.12);

    const tone = (freq: number, start: number, length: number) => {
      const osc = ctx.createOscillator();
      osc.type = "sine";
      osc.frequency.setValueAtTime(freq, start);
      osc.connect(gain);
      osc.start(start);
      osc.stop(start + length);
    };
    tone(740, now, media);
    tone(988, now + media + 0.02, media);
  };

  burst();
  timer = window.setInterval(burst, 1400);

  activeRingtone = {
    stop: () => {
      disposed = true;
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
      try {
        gain.disconnect();
      } catch {
        /* already disconnected */
      }
    },
  };
  return activeRingtone;
}

export function stopRingtone(): void {
  if (!activeRingtone) return;
  try {
    activeRingtone.stop();
  } catch {
    /* ignore */
  }
  activeRingtone = null;
}
