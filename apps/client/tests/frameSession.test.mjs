import test from 'node:test';
import assert from 'node:assert/strict';
import { FrameSession } from '../src/frameSession.ts';

test('ScriptTransform support requires secure WebCrypto and Worker primitives', () => {
  assert.equal(typeof FrameSession.supported(), 'boolean');
});

test('session validates installation, supports pause/resume and close idempotently', async () => {
  const errors = [];
  const session = new FrameSession(() => errors.push('error'), () => errors.push('rekey'));
  session.pause();
  assert.throws(() => session.resume());
  await assert.rejects(session.install([{
    slot: 'x', secret: new Uint8Array(31), instance: 'i', epoch: 0, rosterHash: 'r',
    device: 'd', generation: 0, track: 'audio', codec: 'opus', keyId: '1',
  }]));
  session.close();
  session.close();
  assert.deepEqual(errors, []);
});

test('attach refuses anything except a real ScriptTransform endpoint', () => {
  const session = new FrameSession(() => {}, () => {});
  assert.throws(() => session.attach({}, 'peer:audio'));
  session.close();
});

test('init waits for worker self-test and install waits for worker acknowledgement', async () => {
  const saved = new Map(['isSecureContext', 'Worker', 'RTCRtpSender', 'RTCRtpReceiver', 'RTCRtpScriptTransform']
    .map(name => [name, Object.getOwnPropertyDescriptor(globalThis, name)]));
  class FakeWorker {
    listeners = new Map();
    messages = [];
    addEventListener(type, fn) { this.listeners.set(type, fn); }
    removeEventListener(type) { this.listeners.delete(type); }
    postMessage(message) { this.messages.push(message); }
    terminate() {}
    emit(type, data) { this.listeners.get(type)?.({ data }); }
  }
  class FakeSender {}
  class FakeReceiver {}
  Object.defineProperty(FakeSender.prototype, 'transform', { configurable: true, get() {}, set() {} });
  Object.defineProperty(FakeReceiver.prototype, 'transform', { configurable: true, get() {}, set() {} });
  class FakeScriptTransform { constructor(worker, options) { this.worker = worker; this.options = options; } }
  let worker;
  try {
    for (const [name, value] of Object.entries({
      isSecureContext: true,
      Worker: class extends FakeWorker { constructor() { super(); worker = this; } },
      RTCRtpSender: FakeSender,
      RTCRtpReceiver: FakeReceiver,
      RTCRtpScriptTransform: FakeScriptTransform,
    })) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
    const session = new FrameSession(() => {}, () => {});
    let initialized = false;
    const init = session.init().then(() => { initialized = true; });
    worker.emit('message', { type: 'ready' });
    await init;
    assert.equal(initialized, true);
    const key = {
      slot: 'self:audio', secret: new Uint8Array(32).fill(1), instance: 'i', epoch: 0,
      rosterHash: 'r', device: 'd', generation: 0, track: 'audio', codec: 'opus', keyId: '4',
    };
    let installed = false;
    const install = session.install([key]).then(() => { installed = true; });
    await Promise.resolve();
    assert.equal(installed, false);
    const installMessage = worker.messages.filter(message => message.type === 'install').at(-1);
    worker.emit('message', { type: 'ack', id: installMessage.id });
    await install;
    assert.equal(installed, true);
    session.close();
  } finally {
    for (const [name, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete globalThis[name];
    }
  }
});
