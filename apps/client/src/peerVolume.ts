export function clampVolume(value: number): number {
  return Number.isFinite(value) ? Math.min(200, Math.max(0, Math.round(value))) : 100;
}

export function volumeKey(node: string, user: string): string {
  try {
    const url = new URL(node);
    if (user && /^https?:$/.test(url.protocol)) return `svyaz-node-volume:${user}@${url.origin}`;
  } catch { /* No persistent setting without a known node. */ }
  return '';
}

type Store = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

export function readVolume(storage: Store | null, key: string): number {
  try {
    const raw = key ? storage?.getItem(key) : null;
    return raw ? clampVolume(Number(raw)) : 100;
  } catch { return 100; }
}

export function saveVolume(storage: Store | null, key: string, value: number) {
  if (!key) return;
  try {
    const percent = clampVolume(value);
    if (percent === 100) storage?.removeItem(key);
    else storage?.setItem(key, String(percent));
  } catch { /* Private browsing: retain the in-call value. */ }
}

export function supportsBoost(ua: string) {
  // WebKit can accept a remote MediaStream but output only silence.
  return !/AppleWebKit/.test(ua) || /(?:Chrome|Chromium)\//.test(ua);
}

type OutputContext = AudioContext & { setSinkId?: (id: string) => Promise<void> };

/** Keep Chromium's WebRTC element playing. Hand off only after observing PCM. */
export function playPeer(el: HTMLAudioElement, stream: MediaStream, sink: string, fallback: () => void) {
  let percent = 100;
  let context: OutputContext | undefined;
  let gain: GainNode | undefined;
  let timer: number | undefined;
  let routed = false;
  let disabled = !supportsBoost(navigator.userAgent) || !window.AudioContext;
  el.srcObject = stream;
  if (el.setSinkId) void el.setSinkId(sink).catch(() => undefined);

  function direct() {
    try { el.volume = Math.min(1, percent / 100); } catch { /* iOS hardware volume */ }
    el.muted = percent === 0;
  }

  function stopGraph() {
    window.clearInterval(timer);
    gain?.disconnect();
    if (context) {
      context.onstatechange = null;
      void context.close().catch(() => undefined);
    }
    context = gain = undefined;
    routed = false;
  }

  function fail() {
    stopGraph();
    disabled = true;
    direct();
    fallback();
  }

  async function boost(track: MediaStreamTrack) {
    let ctx: OutputContext | undefined;
    try {
      ctx = context = new AudioContext() as OutputContext;
      if (sink) {
        if (!ctx.setSinkId) return fail();
        await ctx.setSinkId(sink);
        if (ctx !== context) return;
      }
      const current = ctx;
      const source = ctx.createMediaStreamSource(new MediaStream([track]));
      const meter = ctx.createAnalyser();
      source.connect(meter);
      gain = ctx.createGain();
      source.connect(gain);
      const buffer = new Float32Array(meter.fftSize);
      const deadline = performance.now() + 3000;
      timer = window.setInterval(() => {
        if (!gain || context !== current) return;
        if (current.state !== 'running') {
          if (performance.now() > deadline) fail();
          return;
        }
        meter.getFloatTimeDomainData(buffer);
        if (!buffer.some(sample => Math.abs(sample) > 0.00001)) return;
        window.clearInterval(timer);
        try {
          source.disconnect(meter);
          el.muted = true;
          gain.gain.value = percent / 100;
          gain.connect(current.destination);
          routed = true;
        } catch { return fail(); }
        current.onstatechange = () => {
          if (context === current && current.state !== 'running') fail();
        };
      }, 100);
      await ctx.resume();
    } catch { if (ctx === context) fail(); }
  }

  function set(value: number) {
    percent = clampVolume(value);
    if (percent <= 100 && context) stopGraph();
    if (routed && gain) gain.gain.setTargetAtTime(percent / 100, gain.context.currentTime, 0.01);
    else direct();
    const track = stream.getAudioTracks().find(t => t.readyState === 'live');
    if (percent > 100 && !context && !disabled && track) void boost(track);
  }
  function refresh(event: MediaStreamTrackEvent) {
    if (event.track.kind !== 'audio') return;
    stopGraph();
    set(percent);
  }
  stream.addEventListener('addtrack', refresh);
  stream.addEventListener('removetrack', refresh);
  if (disabled) fallback();
  void el.play().catch(() => undefined);
  return { set, close() {
    stream.removeEventListener('addtrack', refresh);
    stream.removeEventListener('removetrack', refresh);
    stopGraph();
    el.pause();
    el.srcObject = null;
  } };
}
