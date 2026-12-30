import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { albumLayout, groupAlbums, planMedia, validAlbumId } from '../src/mediaAlbum.ts';
import { deliveryState } from '../src/federationDelivery.ts';

test('federated delivery needs positive acknowledgement for every item', () => {
  const rows = [{id:'a'}, {id:'b'}];
  assert.equal(deliveryState(rows, undefined), undefined);
  assert.equal(deliveryState(rows, {a:'delivered'}), 'unknown');
  for (const state of ['pending', 'retry', 'dead', 'delivered']) {
    assert.equal(deliveryState(rows, {a:'delivered', b:state}), state);
  }
  assert.equal(deliveryState(rows, {a:'pending', b:'dead'}), 'dead');
});

const photo = { kind: 'media', media_kind: 'photo', sender_id: 'a', chat_id: 'room',
  album_id: 'album', created_at: new Date(2026, 3, 10, 12).getTime() };
const items = n => Array.from({ length: n }, (_, id) => ({ ...photo, id, media_kind: id % 2 ? 'video' : 'photo' }));
const sizes = rows => rows.map(row => row.album?.length ?? 1);

test('shipped WASM retains the ID inside ciphertext only and omits invalid metadata', async () => {
  const wasm = await import('../src/web/wasm/messeger_crypto.js');
  const bytes = await readFile(new URL('../src/web/wasm/messeger_crypto_bg.wasm', import.meta.url));
  await wasm.default({ module_or_path: bytes });
  const identity = JSON.parse(wasm.identity_generate());
  const recipients = JSON.stringify([{user_id:'user', device_id:'device', public_key:identity.public_b64}]);
  for (const album_id of ['my-album', undefined, ' ', 'x'.repeat(65), 7]) {
    const json = JSON.stringify({body:'caption', album_id});
    const envelope = wasm.encrypt_message_json('chat', json, recipients);
    assert.ok(!envelope.includes('album_id') && !envelope.includes('my-album'));
    const plain = wasm.decrypt_message_json(identity.secret_b64, 'chat', 'user', 'device', envelope);
    assert.equal(plain, album_id === 'my-album' ? json : '{"body":"caption"}');
  }
});

test('one action per album, caption and quote only once, stable order and hard cap', () => {
  for (const [n, expected] of [[1,[1]], [2,[2]], [10,[10]], [11,[10,1]], [12,[10,2]], [24,[10,10,4]]]) {
    const input = items(n).map(m => ({kind: m.media_kind, id: m.id}));
    const plan = planMedia(input, 'caption', 'reply');
    assert.deepEqual(plan.map(p => p.item), input);
    assert.deepEqual(plan.filter(p => p.caption).map(p => p.item.id), [0]);
    assert.deepEqual(plan.filter(p => p.replyTo).map(p => p.item.id), n === 1 ? [] : [0]);
    const rows = groupAlbums(plan.map(({item,albumId,caption,replyTo}) => ({...photo, id:item.id,
      media_kind:item.kind, album_id:albumId, body:caption, reply_to_message_id:replyTo})));
    assert.deepEqual(sizes(rows), expected);
    assert.deepEqual(rows.flatMap(r => r.album ?? [r.message]).map(m => m.id), input.map(i => i.id));
    assert.equal(new Set(plan.map(p => p.albumId).filter(Boolean)).size, expected.filter(x => x > 1).length);
    if (n % 10 === 1) assert.equal(plan.at(-1).albumId, null);
    assert.deepEqual(sizes(groupAlbums(items(n))), expected);
  }
});

test('adjacent sends stay separate even at identical timestamps', () => {
  const sent = n => planMedia(items(n).map(m => ({kind:m.media_kind})), '').map(p => ({...photo, album_id:p.albumId}));
  assert.deepEqual(sizes(groupAlbums([...sent(3), ...sent(4)])), [3,4]);
  assert.deepEqual(sizes(groupAlbums([photo, {...photo,created_at:photo.created_at+120000}])), [2]);
});

test('legacy messages, non-media, invalid IDs and boundaries', () => {
  for (const id of [undefined, null, '', '  ', 'a'.repeat(65), 7, {}]) {
    assert.equal(validAlbumId(id), null);
    assert.deepEqual(sizes(groupAlbums(items(2).map(m => ({...m,album_id:id})))), [1,1]);
  }
  for (const kind of ['file','zip','voice','audio','video_note']) {
    assert.deepEqual(sizes(groupAlbums([photo, {...photo, media_kind:kind}, photo])), [1,1,1]);
    assert.deepEqual(planMedia([{kind:'photo'}, {kind}, {kind:'video'}], '').map(p => p.albumId), [null,null,null]);
  }
  for (const change of [{sender_id:'b'}, {chat_id:'other'}, {thread_root_id:'post'}, {kind:'text'},
    {created_at:photo.created_at+86400000}, {reply_to_message_id:'b'}, {body:'another'}, {deleted:true}, {decrypt_error:'failed'}]) {
    assert.deepEqual(sizes(groupAlbums([{...photo,body:'caption',reply_to_message_id:'a'}, {...photo,...change}])), [1,1]);
  }
  assert.deepEqual(sizes(groupAlbums(items(4),2)), [2,2]);
});

test('grid has no holes or overlaps in every orientation', () => {
  for (let n=2; n<=10; n++) for (const orientation of ['portrait','landscape','mixed']) {
    const layout = albumLayout(items(n).map((m,i) => ({...m, media_height:100,
      media_width:orientation === 'landscape' || (orientation === 'mixed' && i%2===0) ? 160 : 70})));
    const width=layout.columns.split(' ').length, height=layout.rows.split(' ').length;
    const grid=Array.from({length:height}, () => Array(width).fill(0));
    assert.equal(layout.cells.length,n);
    for (const cell of layout.cells) {
      const [x,endX]=cell.gridColumn.split('/').map(Number), [y,endY]=cell.gridRow.split('/').map(Number);
      assert.ok(x<endX && y<endY && endX<=width+1 && endY<=height+1);
      for (let row=y;row<endY;row++) for (let col=x;col<endX;col++) grid[row-1][col-1]++;
    }
    assert.ok(grid.flat().every(v => v===1));
    assert.ok(layout.aspectRatio>0);
    if (n===4) assert.equal(orientation==='landscape' ? height : width, 2);
  }
});
