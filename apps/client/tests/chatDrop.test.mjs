import test from 'node:test';
import assert from 'node:assert/strict';
import { dropZones, zoneAt, validateFiles, externalFiles, makeZip } from '../src/chatDrop.ts';

const photo = { kind: 'file', type: 'image/jpeg' };
const video = { kind: 'file', type: 'video/mp4' };
const doc = { kind: 'file', type: 'application/pdf' };
const file = (name, data = '123456789') => new File([data], name);

test('only external file transfers, ignoring links, text and page drags', () => {
  assert.equal(externalFiles(['Files'], false), true);
  assert.equal(externalFiles(['Files'], true), false);
  assert.equal(externalFiles(['text/plain', 'text/uri-list'], false), false);
});

test('media, mixed and protected drag data', () => {
  assert.deepEqual(dropZones([doc]), ['file']);
  assert.deepEqual(dropZones([]), ['file']);
  assert.deepEqual(dropZones([{ kind: 'file', type: '' }]), ['file']);
  assert.deepEqual(dropZones([photo]), ['media', 'file']);
  assert.deepEqual(dropZones([video, photo]), ['media', 'file', 'zip']);
  assert.deepEqual(dropZones([doc, photo]), ['file', 'zip']);
  assert.deepEqual(dropZones([video, { kind: 'string' }]), ['media', 'file']);
});

test('hit testing uses the visible zones and CSS pixels', () => {
  const zones = dropZones([video, photo]);
  assert.deepEqual([0, 99.5, 100, 199, 200, 299].map(y => zoneAt(zones, y, 300)),
    ['media', 'media', 'file', 'file', 'zip', 'zip']);
  assert.equal(zoneAt(['file'], 200, 300), 'file');
});

test('validation includes encryption overhead and checks each separate upload', () => {
  assert.throws(() => validateFiles([], 100), /файл/i);
  assert.throws(() => validateFiles([file('empty', '')], 100), /пуст/i);
  assert.throws(() => validateFiles([file('a')], 24), /лимит/i);
  assert.throws(() => validateFiles([{size: 1048577}], 1048700), /лимит/i);
  validateFiles([file('a'), file('b')], 25);
});

test('ZIP checks total including headers before reading; UTF-8 flat unique entries and CRC', async () => {
  await assert.rejects(makeZip([{ name: 'large', size: 0xffffffff }], 2 ** 33), /ZIP/);
  await assert.rejects(makeZip([file('a')], 1024, AbortSignal.abort()), { name: 'AbortError' });
  const files = [file('../тест.txt'), file('C:\\тест.txt'), file('..'), file('CON')];
  await assert.rejects(makeZip(files, 100), /лимит/i);
  const zip = await makeZip(files, 4096);
  assert.match(zip.name, /^files-\d{8}-\d{4}\.zip$/);
  const bytes = Buffer.from(await zip.arrayBuffer());
  const end = bytes.length - 22;
  assert.equal(bytes.readUInt32LE(end), 0x06054b50);
  let pos = bytes.readUInt32LE(end + 16);
  const names = new Set();
  for (const _ of files) {
    assert.equal(bytes.readUInt32LE(pos), 0x02014b50);
    const offset = bytes.readUInt32LE(pos + 42);
    assert.equal(bytes.readUInt32LE(offset), 0x04034b50);
    assert.equal(bytes.readUInt16LE(offset + 6), 0x800);
    assert.equal(bytes.readUInt32LE(offset + 14), 0xcbf43926);
    const size = bytes.readUInt16LE(pos + 28);
    const name = bytes.toString('utf8', pos + 46, pos + 46 + size);
    assert.doesNotMatch(name, /[\\/:]|^\.+$|^CON$/i);
    names.add(name);
    pos += 46 + size;
  }
  assert.ok(names.has('тест.txt'));
  assert.equal(names.size, files.length);
  assert.equal(pos, end);
});
