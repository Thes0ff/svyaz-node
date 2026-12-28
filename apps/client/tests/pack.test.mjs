import { russianSource } from './localizedSource.mjs';
import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";

test("official news switch defaults on and preserves both choices", () => {
  const ui = russianSource(readFileSync(new URL("../src/components/SettingsScreen.tsx", import.meta.url), "utf8")).replace(/\s+/g, " ");
  assert.match(ui, /checked=\{pack.policies.official_news_enabled\}[\s\S]{0,250}official_news_enabled: checked[\s\S]{0,60}Получать официальные новости Связи/);
  assert.equal(normalizePack({}).policies.official_news_enabled, true);
  for (const enabled of [false, true]) {
    const pack = normalizePack({ policies: { official_news_enabled: enabled } });
    assert.equal(pack.policies.official_news_enabled, enabled);
  }
});
import {
  PACK_PRESETS,
  applyPackPreset,
  normalizePack,
  policySummary,
} from "../src/pack.ts";

test("pack presets provide safe baseline and open federation configurations", () => {
  assert.deepEqual(PACK_PRESETS.map((preset) => preset.id), ["private", "community", "open"]);
  const baseline = applyPackPreset("private");
  assert.equal(baseline.registration_mode, "invite_only");
  assert.equal(baseline.guest_calls_enabled, true);
  assert.equal(applyPackPreset("open").registration_mode, "open");
  assert.match(PACK_PRESETS[0].preview, /небольшие лимиты/);
});

test("normalizes partial or untrusted public pack without unsafe markup fields", () => {
  const pack = normalizePack({ branding: { display_name: "<img src=x>", logo_url: "javascript:alert(1)", support_url: "javascript:alert(1)", accent_color: "red" } });
  assert.equal(pack.branding.display_name, "<img src=x>");
  assert.equal(pack.branding.logo_url, "");
  assert.equal(pack.branding.support_url, "");
  assert.equal(pack.branding.accent_color, "#5b8def");
  assert.equal(pack.policies.registration_mode, "invite_only");
  assert.deepEqual(pack.federation_rules, []);
});

test("policy summary explains the effective registration and federation policy", () => {
  assert.match(policySummary({ registration_mode: "invite_only", federation_policy: "allowlist" }), /приглаш/);
  assert.match(policySummary({ registration_mode: "closed", federation_policy: "disabled" }), /закрыта/);
});

test("normalizes every full policy field and preserves unlimited values", () => {
  assert.equal(normalizePack({ policies: { developer_feedback_enabled: false } }).policies.developer_feedback_enabled, false);
  const pack = normalizePack({ policies: {
    registration_mode: "closed", guest_calls_enabled: false, max_upload_mb: 99999,
    federation_policy: "blocklist", media_retention_days: null, max_users: null,
  } });
  assert.deepEqual(pack.policies, {
    developer_feedback_enabled: true,
    registration_mode: "closed", guest_calls_enabled: false, official_news_enabled: true, max_upload_mb: 32768,
    federation_policy: "blocklist", media_retention_days: null, max_users: null,
  });
});
