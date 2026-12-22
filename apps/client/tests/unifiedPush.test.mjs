import test from "node:test";
import assert from "node:assert/strict";
import { settingsResults } from "../src/settingsNavigation.ts";
import { readFile } from "node:fs/promises";

test("unified push is findable from settings search", () => {
  const results = settingsResults("единые push", false, false);
  assert.equal(results[0]?.category, "appearance");
  assert.match(results[0]?.title ?? "", /push/i);
});

test("unified push UI uses the agreed command actions and requests permission", async () => {
  const source = await readFile(new URL("../src/components/UnifiedPushSettings.tsx", import.meta.url), "utf8");
  for (const action of ["getStatus", "enable", "disable", "sendTestPush", "listDistributors"]) {
    assert.match(source, new RegExp(`"${action}"`));
  }
  assert.match(source, /requestAccess\("notifications"\)/);
  assert.match(source, /state === "pending"/);
  assert.match(source, /unified-push-compact/);
});
