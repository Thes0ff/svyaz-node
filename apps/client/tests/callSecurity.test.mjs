import test from 'node:test';
import assert from 'node:assert/strict';
import { CallSecurity, rosterHash } from '../src/callSecurity.ts';

// Transport and worker doubles only. Real signed Olm and WebRTC are covered
// by call_live.py, which uses two isolated Chromium profiles and str0m.
function fixture() {
  const sent = [], installed = [];
  const observations = { resumed: 0, paused: 0 };
  const channel = {
    device: 'a', trusted: id => ['a','b'].includes(id),
    exchange: async req => ({hash:req.hash}),
    open: async raw => JSON.parse(raw).payload,
    seal: async (target, packet) => { sent.push({target,packet}); return 'opaque'; },
  };
  const frames = {
    pause: () => observations.paused++, resume: () => observations.resumed++,
    install: async keys => installed.push(structuredClone(keys)),
  };
  const ctl = new CallSecurity(channel,frames,()=>{},assert.fail);
  const round = async (ids, previous) => {
    const r = {instance:'0'.repeat(32),epoch:previous ? previous.epoch+1 : 1,
      previous:previous?.hash ?? '',members:ids.map((id,i)=>[id,i+1,id==='a'?ctl.challenge:'remote',1]),packets:[]};
    r.hash = await rosterHash(r);
    ctl.observed = JSON.stringify(ids.map((id,i)=>[id,i+1]));
    return r;
  };
  return {ctl,observations,sent,installed,round};
}

test('no secrets before signed presence, no media before matching ACK; leave replaces every key', async () => {
  const {ctl,observations,sent,installed,round} = fixture();
  const solo = await round(['a']);
  await ctl.accept(solo);
  const pair = await round(['a','b'],solo);
  await ctl.accept(pair);
  assert.equal(observations.paused,1);
  assert.equal(sent.length,1);
  assert.deepEqual(sent[0].packet,{hash:pair.hash,present:true});
  const deliver = payload => ctl.accept({...pair, packets:[JSON.stringify({sender_device:'b',payload:{hash:pair.hash,...payload}})]});
  await deliver({present:true});
  assert.equal(sent[1].packet.offer.secret.length,32);
  await deliver({offer:{ids:['10','11','12'],secret:Array(32).fill(1)}});
  assert.equal(observations.resumed,1);
  assert.equal(sent.length, 2, 'initiator waits for the other ACKs before committing');
  await deliver({ack:ctl.transcript});
  assert.equal(sent[2].packet.ack,ctl.transcript);
  assert.equal(observations.resumed,2);
  await ctl.accept(await round(['a'],pair));
  assert.deepEqual(installed.map(k=>k.length),[3,6,3]);
  assert.notDeepEqual(installed[0][0].secret,installed[1][0].secret);
  assert.notDeepEqual(installed[1][0].secret,installed[2][0].secret);
  await assert.rejects(ctl.accept(pair));
});

test('untrusted device, tampered epoch and replayed join challenge block publication', async () => {
  const {ctl,observations,sent,round} = fixture();
  await assert.rejects(ctl.accept(await round(['a','unknown'])));
  const r = await round(['a']);
  await assert.rejects(ctl.accept({...r,epoch:2}));
  r.members[0][2]='stale';
  r.hash=await rosterHash(r);
  await assert.rejects(ctl.accept(r));
  assert.equal(observations.resumed,0);
  assert.equal(sent.length,0);
});
