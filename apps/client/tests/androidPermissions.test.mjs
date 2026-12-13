// Rules of the Android first-run permissions wizard: never on web/desktop, never
// again once the flag is set, auto-complete when every permission is granted.

import assert from "node:assert/strict";
import test from "node:test";

import {
  ANDROID_PERMS_DONE_KEY,
  allPermissionsGranted,
  parsePermissionsStatus,
  readPermsDone,
  runtimePermissionsGranted,
  shouldShowPermissionsWizard,
  writePermsDone,
} from "../src/androidPermissions.ts";

const NONE = parsePermissionsStatus({});
const ALL = {
  notifications: true,
  microphone: true,
  camera: true,
  full_screen_intent: true,
  battery_unrestricted: true,
};

function memoryStorage() {
  const data = new Map();
  return {
    getItem: (key) => (data.has(key) ? data.get(key) : null),
    setItem: (key, value) => void data.set(key, String(value)),
  };
}

test("the flag key is versioned", () => {
  assert.equal(ANDROID_PERMS_DONE_KEY, "svyaz-node-android-perms-done-v1");
});

test("wizard is never shown on web or desktop", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: false, doneFlag: false, status: NONE }), false);
});

test("wizard is shown on a fresh Android install with missing permissions", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: NONE }), true);
  assert.equal(
    shouldShowPermissionsWizard({
      isAndroid: true,
      doneFlag: false,
      status: { ...ALL, battery_unrestricted: false },
    }),
    true,
  );
});

test("wizard waits for the first status read and respects the done flag", () => {
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: null }), false);
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: true, status: NONE }), false);
});

test("nothing to ask when everything is already granted (auto-complete)", () => {
  assert.equal(allPermissionsGranted(ALL), true);
  assert.equal(shouldShowPermissionsWizard({ isAndroid: true, doneFlag: false, status: ALL }), false);
  assert.equal(allPermissionsGranted({ ...ALL, camera: false }), false);
});

test("runtime group ignores the two special accesses", () => {
  assert.equal(runtimePermissionsGranted({ ...ALL, full_screen_intent: false, battery_unrestricted: false }), true);
  assert.equal(runtimePermissionsGranted({ ...ALL, microphone: false }), false);
});

test("native status parsing is strict about booleans", () => {
  assert.deepEqual(parsePermissionsStatus(JSON.stringify(ALL)), ALL);
  assert.deepEqual(parsePermissionsStatus("not json"), NONE);
  assert.deepEqual(parsePermissionsStatus(null), NONE);
  assert.equal(parsePermissionsStatus({ notifications: "true" }).notifications, false);
});

test("done flag round-trips and survives a broken storage", () => {
  const storage = memoryStorage();
  assert.equal(readPermsDone(storage), false);
  writePermsDone(storage);
  assert.equal(readPermsDone(storage), true);
  const broken = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
  };
  assert.equal(readPermsDone(broken), false);
  assert.doesNotThrow(() => writePermsDone(broken));
  assert.equal(readPermsDone(null), false);
});