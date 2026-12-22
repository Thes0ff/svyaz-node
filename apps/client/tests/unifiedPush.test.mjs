import test from "node:test";
import assert from "node:assert/strict";
import { settingsResults } from "../src/settingsNavigation.ts";
import { readFile } from "node:fs/promises";

test("unified push search terms are available only on Android", () => {
  for (const query of ["UnifiedPush", "пуш", "push", "ntfy", "фон"]) {
    assert.ok(!settingsResults(query, false, false, false, false, false).some((item) => item.page === "unified-push"), query);
    const [result] = settingsResults(query, false, false, false, false, true);
    assert.equal(result?.category, "appearance", query);
    assert.equal(result?.page, "unified-push", query);
  }
});

test("unified push UI uses the agreed exact labels and command actions", async () => {
  const source = await readFile(new URL("../src/components/UnifiedPushSettings.tsx", import.meta.url), "utf8");
  const screen = await readFile(new URL("../src/components/SettingsScreen.tsx", import.meta.url), "utf8");
  for (const action of ["getStatus", "enable", "disable", "sendTestPush", "listDistributors"]) {
    assert.match(source, new RegExp(`"${action}"`));
  }
  assert.match(source, /requestAccess\("notifications"\)/);
  assert.match(source, /state === "pending"/);
  assert.match(source, /unified-push-compact/);
  for (const text of ["Фоновые уведомления (UnifiedPush)", "Выключено", "Не найден дистрибьютор", "Ошибка регистрации", "Выбрать дистрибьютор", "Проверить доставку", "Отключить", "ntfy", "NextPush"]) {
    assert.ok(source.includes(text), text);
  }
  assert.match(source, /window\.addEventListener\("focus"/);
  assert.match(source, /window\.addEventListener\("pageshow"/);
  assert.match(source, /current\.state === "missing"\s*\?\s*\[\]/);
  assert.match(screen, /platform === "android" && <UnifiedPushSettings\s*\/>/);
  assert.match(screen, /page === "unified-push" && platform === "android"/);
});
