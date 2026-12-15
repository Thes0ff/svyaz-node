import test from 'node:test';
import assert from 'node:assert/strict';
import { guestRoute, guestLink } from '../src/guestLinks.ts';

for (const base of ['https://home.example', 'https://relay.example/bridge/svyaz1abc']) {
  test(`guest route keeps ${base}`, () => {
    const url = guestLink(`${base}/`, 'abc-123_X');
    assert.equal(url, `${base}/join/abc-123_X`);
    assert.deepEqual(guestRoute(new URL(url)), { base, token: 'abc-123_X' });
  });
}
test('only explicit guest routes bypass the account shell', () => {
  for (const path of ['/invite/foo', '/join/', '/join/foo/bar', '/other/join/foo', '/join/%2f']) {
    assert.equal(guestRoute(new URL(`https://host.example${path}`)), null);
  }
});
