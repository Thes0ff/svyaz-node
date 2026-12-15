import assert from "node:assert/strict";
import test from "node:test";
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
  const pack = normalizePack({ policies: {
    registration_mode: "closed", guest_calls_enabled: false, max_upload_mb: 99999,
    federation_policy: "blocklist", media_retention_days: null, max_users: null,
  } });
  assert.deepEqual(pack.policies, {
    registration_mode: "closed", guest_calls_enabled: false, max_upload_mb: 200,
    federation_policy: "blocklist", media_retention_days: null, max_users: null,
  });
});
