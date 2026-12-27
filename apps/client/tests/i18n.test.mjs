import assert from 'node:assert/strict';
import test from 'node:test';
import { ru, en, locale, setLanguage, plural, resolveLanguage, t } from '../src/i18n.ts';
import { formatBytes, formatDayLabel, systemText } from '../src/format.ts';
import { parseSshPaste } from '../src/sshDeployModel.ts';
import { readFileSync, readdirSync } from 'node:fs';
import ts from 'typescript';
import { serverMessage } from '../src/i18n.ts';
import { buildCloudInit } from '../src/localServerModel.ts';
import { commentsCountLabel, subscriberLabel } from '../src/channels.ts';
import { formatRecordClock } from '../src/recordGestures.ts';

test('complete catalogs with matching interpolation variables', () => {
  assert.deepEqual(Object.keys(en).sort(), Object.keys(ru).sort());
  const vars = s => [...s.matchAll(/{{(\w+)}}/g)].map(m => m[1]).sort();
  for (const [k,v] of Object.entries(ru)) {
    assert.ok(v.trim() && en[k].trim(), k);
    assert.doesNotMatch(en[k], /[а-яё]/i, k);
    assert.deepEqual(vars(v), vars(en[k]), k);
  }
});

test('both locales explain independent media limits and avoid Boosty service promises', () => {
  for (const labels of [ru, en]) {
    assert.match(labels.SettingsScreen1095, /media_retention_days/);
    assert.doesNotMatch(Object.values(labels).join('\n'), /Админ-пак|под ключ|admin pack|turnkey|offers a tier|we can set up your server/i);
  }
});

test('switch in place, keep drafts and parse hoster mail in either language', () => {
  const store = new Map([['draft','hello']]);
  globalThis.localStorage = { setItem: (k,v) => store.set(k,v) };
  globalThis.document = { documentElement: {} };
  assert.equal(resolveLanguage('auto','ru-RU'), 'ru');
  assert.equal(resolveLanguage('auto','es'), 'en');
  setLanguage('en');
  assert.equal(document.title,'Svyaz');
  assert.equal(locale(),'en');
  assert.equal(serverMessage('media_expired', 'legacy'), 'File retention period expired on server');
  assert.match(buildCloudInit('node.example.org'), /export SVYAZ_LANG=en/);
  assert.equal(formatBytes(1536),'1.5 KB');
  assert.equal(commentsCountLabel(1), '1 comment');
  assert.equal(subscriberLabel(1021), '1,021 subscribers');
  assert.equal(formatRecordClock(1230), '0:01.23');
  assert.equal(systemText('alice изменил(а) название на «Мой чат»'), 'alice changed the group name to ‘Мой чат’');
  assert.equal(systemText('alice принял(а) приглашение в канал'), 'alice joined via an invitation to the channel');
  assert.equal(formatDayLabel(Date.now()),'Today');
  assert.equal(parseSshPaste('IP: 192.0.2.1\nЛогин: admin').user,'admin');
  assert.deepEqual([0,1,2,5,21].map(plural), ['other','one','other','other','other']);
  setLanguage('ru');
  assert.equal(document.documentElement.lang,'ru');
  assert.match(buildCloudInit('node.example.org'), /export SVYAZ_LANG=ru/);
  assert.equal(document.title,'Связь');
  assert.equal(systemText('alice made bob an administrator'), 'alice назначил(а) bob администратором');
  assert.equal(systemText('Unknown event'), 'Unknown event');
  assert.equal(formatBytes(1536),'1,5 КБ');
  assert.equal(formatDayLabel(Date.now()),'Сегодня');
  assert.equal(parseSshPaste('IP: 192.0.2.1\nUser: admin').user,'admin');
  assert.deepEqual([0,1,2,5,11,21,22,25].map(plural), ['many','one','few','many','many','one','few','many']);
  assert.equal(store.get('draft'),'hello');
  assert.equal(store.get('svyaz-node-language'),'ru');
  assert.equal(t('count',{n:'$&'}),'Количество: $&');
});

test('UI literals are in the catalogs; bilingual input regexes stay independent', () => {
  const root = new URL('../src/', import.meta.url);
  const found = [];
  for (const path of readdirSync(root, {recursive:true})) {
    if (!/\.tsx?$/.test(path) || /^(catalog|i18n|benchFeed|fileCardProbe)\.|\.test\.ts$/.test(path)) continue;
    const source = ts.createSourceFile(path, readFileSync(new URL(path.replaceAll('\\','/'),root),'utf8'), ts.ScriptTarget.Latest);
    function check(node) {
      if ((ts.isJsxText(node) || ts.isStringLiteralLike(node) || ts.isTemplateLiteralToken(node)) && /[а-яё]/i.test(node.text)) {
        if (!(path.endsWith('LanguageSelect.tsx') && node.text === 'Русский')) found.push(`${path}: ${node.text}`);
      }
      ts.forEachChild(node, check);
    }
    check(source);
  }
  assert.deepEqual(found, []);
});

test('native UI has no Russian literals outside translations, storage paths and tests', () => {
  const root = new URL('../src-tauri/src/', import.meta.url);
  const found = [];
  for (const path of readdirSync(root, {recursive:true})) {
    if (!path.endsWith('.rs') || path === 'language.rs') continue;
    const source = readFileSync(new URL(path.replaceAll('\\','/'),root),'utf8').split(/#\[cfg\(test\)\]\s*mod tests/)[0];
    for (const line of source.split('\n')) {
      if (line.trimStart().startsWith('//') || line.includes('.join("Связь")')) continue;
      if (/"[^"\n]*[а-яё]/i.test(line)) found.push(`${path}: ${line.trim()}`);
    }
  }
  assert.deepEqual(found, []);
});
