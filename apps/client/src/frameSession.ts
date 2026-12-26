import { validateFrameKey, type FrameKey } from './frameCrypto.ts';

export type { FrameKey } from './frameCrypto.ts';

type Endpoint = RTCRtpSender | RTCRtpReceiver;
type TransformEndpoint = Endpoint & { transform?: RTCRtpScriptTransform | null };
const ACK_TIMEOUT_MS = 5_000;

export class FrameSession {
  private readonly onError: () => void;
  private readonly onRekey: () => void;
  private worker: Worker | null = null;
  private initialized = false;
  private closed = false;
  private paused = true;
  private heartbeat?: ReturnType<typeof globalThis.setInterval>;
  private lastPong = 0;
  private readonly slots = new Set<string>();
  private readonly keys = new Map<string, FrameKey>();
  private readonly pending = new Map<number, { resolve: () => void; reject: (error: Error) => void; timer: ReturnType<typeof globalThis.setTimeout> }>();
  private nextRequest = 1;

  constructor(onError: () => void, onRekey: () => void) {
    this.onError = onError;
    this.onRekey = onRekey;
  }

  static supported(): boolean {
    return globalThis.isSecureContext === true && !!globalThis.crypto?.subtle &&
      typeof globalThis.Worker === 'function' && typeof globalThis.RTCRtpScriptTransform === 'function' &&
      typeof globalThis.RTCRtpSender === 'function' && typeof globalThis.RTCRtpReceiver === 'function' &&
      'transform' in globalThis.RTCRtpSender.prototype && 'transform' in globalThis.RTCRtpReceiver.prototype;
  }

  async init(): Promise<void> {
    if (this.closed) throw new Error('FrameSession is closed');
    if (this.initialized) return;
    if (!FrameSession.supported()) throw new Error('ScriptTransform frame encryption is unavailable');
    const worker = new Worker(new URL('./frameWorker.ts', import.meta.url), { type: 'module', name: 'svyaz-frame-1' });
    this.worker = worker;
    worker.addEventListener('message', this.onWorkerMessage);
    worker.addEventListener('error', this.onWorkerFailure);
    await new Promise<void>((resolve, reject) => {
      const timer = globalThis.setTimeout(() => {
        const request = this.pending.get(0);
        this.pending.delete(0);
        if (request) request.reject(new Error('Frame worker self-test timed out'));
        else reject(new Error('Frame worker self-test timed out'));
        worker.removeEventListener('message', this.onWorkerMessage);
        worker.removeEventListener('error', this.onWorkerFailure);
        worker.terminate();
        this.worker = null;
      }, ACK_TIMEOUT_MS);
      this.pending.set(0, {
        resolve: () => { globalThis.clearTimeout(timer); resolve(); },
        reject: error => { globalThis.clearTimeout(timer); reject(error); },
        timer,
      });
      worker.postMessage({ type: 'selftest' });
    });
    this.initialized = true;
    this.lastPong = performance.now();
    this.heartbeat = globalThis.setInterval(() => {
      if (this.closed) return;
      if (performance.now() - this.lastPong > ACK_TIMEOUT_MS) {
        this.onWorkerFailure();
        return;
      }
      this.worker?.postMessage({ type: 'ping' });
    }, 1000);
  }

  attach(senderOrReceiver: Endpoint, slot: string): void {
    if (!this.initialized || this.closed || !this.worker) throw new Error('FrameSession not initialized');
    if (!slot || !/:(audio|camera|screen)$/.test(slot)) throw new Error('Invalid frame slot');
    if (!(senderOrReceiver instanceof RTCRtpSender) && !(senderOrReceiver instanceof RTCRtpReceiver)) {
      throw new Error('Expected RTCRtpSender or RTCRtpReceiver');
    }
    const endpoint = senderOrReceiver as TransformEndpoint;
    endpoint.transform = new RTCRtpScriptTransform(this.worker, {
      slot,
      direction: senderOrReceiver instanceof RTCRtpSender ? 'send' : 'receive',
    });
    this.slots.add(slot);
  }

  pause(): void {
    if (this.closed || this.paused) return;
    this.paused = true;
    this.worker?.postMessage({ type: 'pause' });
  }

  async install(keys: FrameKey[]): Promise<void> {
    if (this.closed) throw new Error('FrameSession is closed');
    if (!this.initialized || !this.worker) throw new Error('FrameSession not initialized');
    const next = new Map<string, FrameKey>();
    const ids = new Set<string>();
    for (const key of keys) {
      validateFrameKey(key);
      const identity = `${key.instance}\0${key.keyId}`;
      const slotIdentity = `${key.slot}\0${key.keyId}`;
      if (next.has(slotIdentity) || ids.has(identity)) throw new Error('Duplicate frame key ID');
      next.set(slotIdentity, { ...key, secret: key.secret.slice() });
      ids.add(identity);
    }
    for (const old of this.keys.values()) old.secret.fill(0);
    this.keys.clear();
    for (const [identity, key] of next) this.keys.set(identity, key);
    this.paused = true;
    this.worker.postMessage({ type: 'pause' });
    const id = this.nextRequest++;
    await new Promise<void>((resolve, reject) => {
      const timer = globalThis.setTimeout(() => {
        this.pending.delete(id);
        reject(new Error('Frame worker key install timed out'));
        this.onError();
      }, ACK_TIMEOUT_MS);
      this.pending.set(id, {
        resolve: () => { globalThis.clearTimeout(timer); resolve(); },
        reject: error => { globalThis.clearTimeout(timer); reject(error); },
        timer,
      });
      this.postKeys(id);
    });
  }

  resume(): void {
    if (this.closed) throw new Error('FrameSession is closed');
    if (!this.initialized) throw new Error('FrameSession not initialized');
    // A departed peer's receive transceiver can outlive its key. Its transform
    // remains installed and drops all frames until the SFU retires the m-line.
    if (this.keys.size === 0 || [...this.slots].some(slot => slot.startsWith('self:') && ![...this.keys.values()].some(key => key.slot === slot))) {
      throw new Error('No frame key installed for every attached slot');
    }
    if (!this.paused) return;
    this.paused = false;
    this.worker?.postMessage({ type: 'resume' });
  }

  close(): void {
    if (this.closed) return;
    this.closed = true;
    globalThis.clearInterval(this.heartbeat);
    for (const key of this.keys.values()) key.secret.fill(0);
    this.keys.clear();
    this.slots.clear();
    for (const request of this.pending.values()) {
      globalThis.clearTimeout(request.timer);
      request.reject(new Error('FrameSession is closed'));
    }
    this.pending.clear();
    if (this.worker) {
      this.worker.removeEventListener('message', this.onWorkerMessage);
      this.worker.removeEventListener('error', this.onWorkerFailure);
      this.worker.postMessage({ type: 'close' });
      this.worker.terminate();
      this.worker = null;
    }
  }

  private readonly onWorkerMessage = (event: MessageEvent) => {
    const message = event.data;
    if (message?.type === 'pong') this.lastPong = performance.now();
    else if (message?.type === 'ready') this.resolvePending(0);
    else if (message?.type === 'ack' && Number.isInteger(message.id)) this.resolvePending(message.id);
    else if (message?.type === 'error') {
      this.rejectPending(Number.isInteger(message.id) ? message.id : -1, new Error('Frame worker operation failed'));
      if (message.id === 0) {
        this.worker?.terminate();
        this.worker = null;
      }
      this.onError();
    } else if (message?.type === 'rekey') this.onRekey();
  };

  private readonly onWorkerFailure = () => {
    if (this.closed) return;
    globalThis.clearInterval(this.heartbeat);
    for (const request of this.pending.values()) {
      globalThis.clearTimeout(request.timer);
      request.reject(new Error('Frame worker failed'));
    }
    this.pending.clear();
    this.worker?.terminate();
    this.worker = null;
    this.onError();
  };

  private resolvePending(id: number): void {
    const request = this.pending.get(id);
    if (!request) return;
    this.pending.delete(id);
    request.resolve();
  }

  private rejectPending(id: number, error: Error): void {
    const request = this.pending.get(id);
    if (!request) return;
    this.pending.delete(id);
    globalThis.clearTimeout(request.timer);
    request.reject(error);
  }

  private postKeys(id?: number): void {
    if (!this.worker) return;
    const workerKeys = [...this.keys.values()].map(key => ({ ...key, secret: key.secret.slice() }));
    for (const key of this.keys.values()) key.secret.fill(0);
    this.worker.postMessage({ type: 'install', id, keys: workerKeys }, workerKeys.map(key => key.secret.buffer));
  }
}
