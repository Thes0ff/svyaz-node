// node crates/crypto-wasm/tests/worker.mjs <wasm-bindgen --target web output dir>
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { isMainThread, Worker, workerData } from 'node:worker_threads';

if (isMainThread) {
  for (const entropy of [true, false]) {
    await new Promise((ok, fail) => {
      const worker = new Worker(new URL(import.meta.url), {
        workerData: { dir: resolve(process.argv[2]), entropy },
      });
      worker.on('error', fail);
      worker.on('exit', code => code ? fail(new Error(`exit ${code}`)) : ok());
    });
  }
} else {
  const { dir, entropy } = workerData;
  if (!entropy) Object.defineProperty(globalThis, 'crypto', { value: undefined });
  const wasm = await import(pathToFileURL(resolve(dir, 'messeger_crypto.js')));
  await wasm.default({ module_or_path: await readFile(resolve(dir, 'messeger_crypto_bg.wasm')) });
  assert.equal(typeof wasm.identity_generate, 'function');
  assert.equal(typeof wasm.ratchet_self_test, 'function');
  assert.equal(wasm.ratchet_self_test(), entropy);
  if (entropy) {await roundTrip(wasm);await roundTrip(wasm,true);}
  const { root, bundle } = JSON.parse(await readFile(new URL('bundle.json', import.meta.url)));
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 1n), true);
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 2n), false);
  bundle.keys[0].key_id = 'substituted';
  assert.equal(wasm.ratchet_verify_bundle(root, JSON.stringify(bundle), 1n), false);
}

async function roundTrip(wasm,repair=false) {
  const roots = {};
  function device(name) {
    const root = JSON.parse(wasm.identity_root_generate());
    roots[root.identity_id] = root.public_b64;
    const address = { node_id:'node', device_id:name, generation:1, identity_id:root.identity_id };
    const salt=crypto.getRandomValues(new Uint8Array(16));
    const vault=new wasm.RatchetVault(name,'local passphrase',salt);
    let rev=0n, sealed='';
    function step(op,args={}) {
      const next=JSON.parse(vault.step(sealed,rev,JSON.stringify({chat:'chat',op,...args}),100n));
      sealed=next.sealed; rev++; return next.result;
    }
    const cert=step('init',{root:root.secret_b64,address});
    const bundle=step('publish',{available:0});
    assert.equal(wasm.ratchet_verify_bundle(root.public_b64,JSON.stringify(bundle),100n),true);
    step('ack',{keys:bundle.keys.map(k=>k.public)});
    const wrong=new wasm.RatchetVault(name,'wrong',salt);
    assert.throws(()=>wrong.step(sealed,rev,'{"op":"check"}',100n));
    wrong.free();
    return {step,cert,key:bundle.keys[0],vault};
  }
  const a=device('alice'),b=device('bob');
  const proposal={epoch:1,cutover:0,previous_commit_hash:null,roster:[[a.cert,'member'],[b.cert,'member']],roots};
  const signatures=[a,b].map(d=>d.step('approve',proposal));
  const blob=JSON.stringify({v:1,chat_id:'chat',epoch:1,cutover:0,previous_commit_hash:null,roster_hash:signatures[0].roster_hash,approvals:signatures.map(s=>s.approval)});
  for(const d of [a,b])d.step('install',{...proposal,blob});
  const event={type:'text',data:'secret'};
  const send=(op,group=false)=>a.step(op,{id:crypto.randomUUID(),group,keys:{bob:b.key},event});
  const dm=send('send');
  assert.ok(!dm.packet.includes('secret'));
  assert.deepEqual(b.step('receive',dm),event);
  assert.throws(()=>b.step('receive',dm));
  const media={hash:'call-epoch',secret:'memory-only-test-secret'};
  const call=a.step('call',{target:'bob',id:crypto.randomUUID(),event:media});
  assert.ok(!call.packet.includes(media.secret));
  assert.equal(JSON.parse(call.packet).payload.length,1);
  assert.throws(()=>b.step('receive',call));
  assert.deepEqual(b.step('receive',{...call,class:'call-key'}),media);
  assert.throws(()=>b.step('receive',{...call,class:'call-key'}));
  assert.throws(()=>a.step('call',{target:'outsider',id:crypto.randomUUID(),event:media}));
  const key=send('distribute',true);
  if(!repair)b.step('receive',{...key,class:'room-key'});
  assert.throws(()=>send('send',true));
  a.step('distributed',{id:'ack',session:key.session,group:true});
  const message=send('send',true);
  if(repair){
    assert.throws(()=>b.step('receive',message));
    const args={id:crypto.randomUUID(),target:'alice',session:key.session,packet:message.packet,seq:4};
    assert.throws(()=>b.step('request',{...args,seq:0}));
    const request=b.step('request',args);
    assert.throws(()=>b.step('request',args));
    const {answer}=a.step('receive',{...request,class:'key-control'});
    const reply=a.step('answer',{target:'bob',session:answer,id:crypto.randomUUID()});
    b.step('receive',{...reply,class:'key-control'});
  }
  assert.deepEqual(b.step('receive',message),event);
  a.vault.free();b.vault.free();
}
