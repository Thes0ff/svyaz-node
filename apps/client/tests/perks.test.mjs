import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import ts from 'typescript';
import { activePerk, watchExpiry, perkError, changePerk, supporterNames } from '../src/perks.ts';

for (const [tier, label] of [['spark','Искра'], ['beacon','Маяк'], ['architect','Архитектор Связи']]) {
  test(`active ${tier}`, () => {
    for (const end of [null, undefined, 101]) {
      assert.equal(activePerk({perk_tier:tier, perk_expires_at:end}, 100)?.label, label);
    }
    for (const end of [99, 100]) assert.equal(activePerk({perk_tier:tier, perk_expires_at:end}, 100), null);
  });
}
test('unknown tiers and absent profiles have no badge', () => {
  for (const perk_tier of ['unknown','constructor','__proto__',undefined]) assert.equal(activePerk({perk_tier}), null);
  assert.equal(activePerk(null), null);
});
test('live expiry: nearest deadline, unsubscribe, no overflow or early redraw', t => {
  t.mock.timers.enable({apis:['Date','setTimeout'], now:100});
  const events = [];
  const far = 2 ** 31 + 200;
  const stop = watchExpiry(far, () => events.push('far'));
  const cancel = watchExpiry(105, () => events.push('gone'));
  watchExpiry(110, () => events.push('near'));
  cancel();
  t.mock.timers.tick(9);
  assert.deepEqual(events, []);
  t.mock.timers.tick(1);
  assert.deepEqual(events, ['near']);
  t.mock.timers.tick(2147483647);
  assert.deepEqual(events, ['near']);
  t.mock.timers.tick(far - Date.now());
  assert.deepEqual(events, ['near','far']);
  stop();
});

const token = claims => `svyaz-perk-1.${Buffer.from(JSON.stringify(claims)).toString('base64url')}.sig`;
test('empty activation never resets, submit trims, reset is explicit', async () => {
  const calls = [];
  const send = async value => { calls.push(value); return {id:'me'}; };
  await assert.rejects(changePerk('  ', send), /Введите/);
  await assert.rejects(changePerk('bad', send), /формат/);
  assert.deepEqual(await changePerk(` ${token({})} `, send), {id:'me'});
  await changePerk(null, send);
  assert.deepEqual(calls, [token({}), '']);
});
test('rejection hints only after refusal; never echo token or server body', () => {
  const refused = 'Токен недействителен, истёк или выдан другому аккаунту';
  assert.match(perkError(refused, token({expires_at:1}), 'me'), /истёк/);
  assert.match(perkError(refused, token({subject:'other'}), 'me'), /ID/);
  assert.match(perkError(refused, token({subject:'me'}), 'me'), /подпись/);
  assert.match(perkError(refused, 'svyaz-perk-1.x.y', 'me'), /формат/);
  assert.match(perkError('Не задан ключ проверки PERK_SIGNING_PUBKEY_B64', '', 'me'), /отключена/);
  for (const err of ['HTTP 404',{status:405}]) assert.match(perkError(err, '', 'me'), /не поддерживает/);
  assert.doesNotMatch(perkError('secret', token({}), 'me'), /secret|svyaz-perk/);
});
test('thanks: old node, empty feed and plain names in feed order', () => {
  assert.deepEqual(supporterNames(undefined), []);
  assert.deepEqual(supporterNames([]), []);
  assert.deepEqual(supporterNames([' Катя ', {}, null, ' ', 'Саша']), ['Катя','Саша']);
});

// Render the real TSX without loading the native bridge or a browser engine.
const require = createRequire(import.meta.url);
function component(name, deps = {}) {
  const source = readFileSync(new URL(`../src/components/${name}.tsx`, import.meta.url), 'utf8');
  const { outputText } = ts.transpileModule(source, {compilerOptions: {
    jsx: ts.JsxEmit.ReactJSX, module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022,
  }});
  const exports = {};
  const load = id => deps[id] ?? (id === '../i18n.ts' ? require('../src/i18n.ts') : id === '../perks' ? require('../src/perks.ts') : require(id));
  new Function('exports', 'require', outputText)(exports, load);
  return exports;
}

test('settings render the account ID and only offer reset for an active perk', () => {
  const badge = component('PerkBadge');
  const settings = component('PerkSettings', {
    './PerkBadge': badge, '../bridge': {}, '../logExport': {}, '../stage5': {}, '../support': {},
  });
  const render = end => renderToStaticMarkup(createElement(settings.default, {
    me: {id:'account-777', perk_tier:'beacon', perk_expires_at:end},
  }));
  const inactive = render(1);
  for (const text of ['account-777','Скопировать','Активировать','Благодарности','Нет активного значка']) {
    assert.ok(inactive.includes(text));
  }
  assert.doesNotMatch(inactive, /Сбросить значок|data-perk=/);
  const active = render(null);
  assert.match(active, /Маяк · бессрочно/);
  assert.match(active, /Сбросить значок/);
  assert.match(render(Date.now() + 60000), /Маяк · до /);
});

test('initials get a frame with no extra avatar wrapper, hidden after expiry', () => {
  const avatar = component('Avatar', {
    './PerkBadge': component('PerkBadge'), '../bridge': {}, '../chatAvatar': require('../src/chatAvatar.ts'),
  });
  const render = end => renderToStaticMarkup(createElement(avatar.default, {
    name:'Алиса', user:{perk_tier:'architect', perk_expires_at:end},
  }));
  assert.match(render(null), /data-perk="architect"/);
  assert.match(render(null), />АЛ<\/span>/);
  assert.equal(render(null).match(/<span/g).length, 1);
  assert.doesNotMatch(render(1), /data-perk=/);
});
