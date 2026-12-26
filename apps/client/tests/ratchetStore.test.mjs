import test from 'node:test';
import assert from 'node:assert/strict';
import { checkWriter } from '../src/web/ratchetStore.ts';

test('only the current fence and revision can commit a ratchet snapshot', () => {
  checkWriter(undefined,0,'');
  const row = {revision:2,fence:'b'};
  checkWriter(row,2,'b');
  assert.throws(()=>checkWriter(row,1,'b'));
  assert.throws(()=>checkWriter(row,2,'a'));
  assert.throws(()=>checkWriter(row,0,''));
  assert.throws(()=>checkWriter(undefined,2,'b'));
});
