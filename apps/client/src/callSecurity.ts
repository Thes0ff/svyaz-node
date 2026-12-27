import { t as tr, subscribeLanguage } from "./i18n.ts";
import type { FrameKey, FrameSession } from './frameSession.ts';
import type { WebRatchet } from './web/ratchet';

export type Channel = ReturnType<WebRatchet['callChannel']>;
type Member = [device: string, peer: number, challenge: string, generation: number];
export type Round = { instance: string; epoch: number; previous: string; hash: string; members: Member[]; packets: string[] };
type Offer = { secret: number[]; ids: string[] };
export type Announcement = { hash: string; present?: boolean; offer?: Offer; ack?: string };
function makeguestWarning() { return tr("callSecurity76"); }
export let guestWarning = makeguestWarning();
subscribeLanguage(() => { guestWarning = makeguestWarning(); });
function makeunsupported() { return tr("callSecurity77"); }
export let unsupported = makeunsupported();
subscribeLanguage(() => { unsupported = makeunsupported(); });
function makepaused() { return tr("callSecurity78"); }
export let paused = makepaused();
subscribeLanguage(() => { paused = makepaused(); });
const tracks = ['audio', 'camera', 'screen'];

async function digest(input: unknown) {
  const bytes = new TextEncoder().encode(JSON.stringify(input));
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  return Array.from(hash, b => b.toString(16).padStart(2, '0')).join('');
}

export function rosterHash(r: Round) {
  return digest(['svyaz-frame-1', r.instance, r.epoch, r.previous, r.members, 'opus/20ms,vp8/1']);
}

function membership(list: [string, number][]) {
  return JSON.stringify(list.sort(([a], [b]) => a.localeCompare(b)));
}

/** Each endpoint checks the same transcript. ACKs commit to every sender's
 * announcement, so inconsistent fanout cannot satisfy the publication barrier. */
export class CallSecurity {
  readonly challenge = crypto.randomUUID();
  private readonly channel: Channel;
  readonly frames: FrameSession;
  private readonly report: (text: string) => void;
  private readonly fail: () => void;
  private round?: Round;
  private present = new Set<string>();
  private offers = new Map<string, Offer>();
  private acks = new Map<string, string>();
  private used = new Set<string>();
  private transcript = '';
  private active = false;
  private rotate = false;
  private closed = false;
  private expected = '';
  private observed = '';
  private deadline = 0;
  private lastResponse = 0;
  private timer?: number;
  private initial?: number;
  private watchdog?: number;
  private attached = new WeakMap<object, string>();

  constructor(channel: Channel, frames: FrameSession, report: (text: string) => void, fail: () => void) {
    this.channel = channel;
    this.frames = frames;
    this.report = report;
    this.fail = fail;
  }

  attach(endpoint: RTCRtpSender | RTCRtpReceiver, slot: string) {
    const previous = this.attached.get(endpoint);
    if (previous === slot) return;
    if (previous || this.closed) throw Error();
    this.frames.attach(endpoint, slot);
    this.attached.set(endpoint, slot);
  }

  start() {
    this.initial = window.setTimeout(() => { if (!this.closed && !this.watchdog) this.fail(); }, 15000);
  }

  participants(list: {device_id: string; peer_id: number}[]) {
    this.observed = membership(list.map(p => [p.device_id, p.peer_id]));
    if (this.expected && this.expected !== this.observed) this.pause();
    if (!this.watchdog && !this.closed) {
      this.lastResponse = performance.now();
      this.deadline = this.lastResponse + 15000;
      this.watchdog = window.setInterval(() => {
        const now = performance.now();
        if (now - this.lastResponse > 5000 || (!this.active && now > this.deadline)) this.fail();
      }, 500);
      void this.poll();
    }
  }

  private pause() {
    if (this.active) this.deadline = performance.now() + 15000;
    this.active = false;
    this.frames.pause();
    this.report(tr("callSecurity79"));
  }

  rekey() {
    if (this.closed || !this.round) return;
    this.pause();
    this.rotate = true;
  }

  private clear() {
    this.present.clear();
    for (const offer of this.offers.values()) offer.secret.fill(0);
    this.offers.clear();
    this.acks.clear();
    this.transcript = '';
  }

  close() {
    this.closed = true;
    window.clearTimeout(this.timer);
    window.clearTimeout(this.initial);
    window.clearInterval(this.watchdog);
    this.frames.close();
    this.clear();
  }

  private async poll() {
    try {
      const received = [...Array.from(this.present, id => `${id}:0`), ...Array.from(this.offers.keys(), id => `${id}:1`), ...Array.from(this.acks.keys(), id => `${id}:2`)];
      const rotate = this.rotate;
      this.rotate = false;
      const r = await this.channel.exchange({ hash: this.round?.hash ?? '', rotate, received });
      if (this.closed) return;
      this.lastResponse = performance.now();
      if (rotate && r.hash === this.round?.hash) throw Error();
      await this.accept(r);
      if (!this.closed) this.timer = window.setTimeout(() => void this.poll(), this.active ? 1000 : 180);
    } catch { if (!this.closed) this.fail(); }
  }

  private async broadcast(event: Announcement, r: Round) {
    for (const [device] of r.members) {
      if (device === this.channel.device) continue;
      if (this.closed) return false;
      const packet = await this.channel.seal(device, event);
      if (this.closed) return false;
      const result = await this.channel.exchange({ hash: r.hash, packet, phase: event.present ? 0 : event.offer ? 1 : 2 });
      if (result.hash !== r.hash) return false;
      this.lastResponse = performance.now();
    }
    return !this.closed;
  }

  private async accept(r: Round) {
    const me = this.channel.device;
    if (await rosterHash(r) !== r.hash || !Number.isSafeInteger(r.epoch) || r.epoch < 1 ||
        !/^[0-9a-f]{32}$/.test(r.instance) || !r.members.some(([id,,nonce]) => id === me && nonce === this.challenge) ||
        new Set(r.members.map(m => m[0])).size !== r.members.length || new Set(r.members.map(m => m[1])).size !== r.members.length ||
        r.members.some(([id,peer,,gen]) => !this.channel.trusted(id,gen) || !Number.isSafeInteger(peer) || peer < 1)) throw Error();
    if (this.closed) return;
    if (this.round?.hash !== r.hash) {
      if (this.round && (this.round.instance !== r.instance || r.previous !== this.round.hash || r.epoch !== this.round.epoch + 1)) throw Error();
      if (this.round) this.pause(); else this.report(tr("callSecurity80"));
      this.clear();
      this.expected = membership(r.members.map(([device,peer]) => [device,peer]));
      this.round = { ...r, packets: [] };
      this.present.add(me);
      if (!await this.broadcast({hash: r.hash, present: true}, r)) return;
    }
    for (const packet of r.packets) {
      const sender = JSON.parse(packet).sender_device;
      if (sender === me || !r.members.some(m => m[0] === sender)) throw Error();
      const message = await this.channel.open(packet);
      if (this.closed) return;
      if (message.hash !== r.hash) throw Error();
      const offer = message.offer;
      if (message.present === true && !offer && !message.ack && !this.present.has(sender)) this.present.add(sender);
      else if (offer && !message.ack && !this.offers.has(sender) && offer.ids.length === 3 &&
          offer.secret.length === 32 && offer.secret.every(n => Number.isInteger(n) && n >= 0 && n <= 255)) this.offers.set(sender, offer);
      else if (!offer && message.ack && !this.acks.has(sender)) this.acks.set(sender, message.ack);
      else throw Error();
    }
    if (this.active || this.rotate || this.expected !== this.observed || this.present.size !== r.members.length) return;
    // The pinned certificate alone does not establish that its owner joined.
    // Require a signed response to this roster (including our fresh nonce).
    if (!this.offers.has(me)) {
      const offer = { secret: Array.from(crypto.getRandomValues(new Uint8Array(32))),
        ids: Array.from(crypto.getRandomValues(new BigUint64Array(3)), String) };
      this.offers.set(me, offer);
      if (!await this.broadcast({hash: r.hash, offer}, r)) return;
    }
    if (this.offers.size !== r.members.length) return;
    if (!this.transcript) {
      this.transcript = await digest([r.hash, ...r.members.map(([id]) => {
        const o = this.offers.get(id)!;
        return [id, o.ids, o.secret];
      })]);
      const keys: FrameKey[] = [];
      for (const [device,peer,,generation] of r.members) {
        const offer = this.offers.get(device)!;
        for (const [index,track] of tracks.entries()) {
          const keyId = offer.ids[index];
          if (this.used.has(keyId)) throw Error();
          this.used.add(keyId);
          keys.push({ slot: `${device === me ? 'self' : peer}:${track}`, track, device, generation,
            keyId, instance: r.instance, epoch: r.epoch, rosterHash: r.hash,
            secret: Uint8Array.from(offer.secret), codec: index ? 'vp8' : 'opus' });
        }
      }
      try { await this.frames.install(keys); }
      finally { for (const k of keys) k.secret.fill(0); }
      for (const offer of this.offers.values()) offer.secret.fill(0);
    }
    if ([...this.acks.values()].some(ack => ack !== this.transcript)) throw Error();
    if (!this.acks.has(me)) {
      // The earliest live peer leads. Its final ACK commits the signed roster;
      // losing this peer changes the roster and elects a new leader on rekey.
      const leader = r.members.reduce((a,b) => a[1] < b[1] ? a : b)[0];
      if (me === leader && this.acks.size !== r.members.length - 1) return;
      if (!await this.broadcast({hash: r.hash, ack: this.transcript}, r)) return;
      this.acks.set(me, this.transcript);
    }
    if (this.closed || this.rotate || this.expected !== this.observed || this.acks.size !== r.members.length) return;
    this.frames.resume();
    this.active = true;
    this.report(tr("callSecurity81", { v0: r.members.length }));
  }
}
