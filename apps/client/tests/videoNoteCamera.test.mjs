// Rules behind the video-note camera switch.
//
// The studio records from a canvas, so a flip only has to replace the hidden
// `<video>` source — but Android WebView will not open the second lens while
// the first one is still live. These cases pin the order (stop → enumerate →
// try deviceId → exact facing → ideal facing → rollback), the mirror rule and
// the button state, all without a camera.

import assert from "node:assert/strict";
import test from "node:test";

import {
  CAMERA_VIDEO_BASE,
  cameraDevices,
  flipButtonState,
  hasMultipleCameras,
  oppositeFacing,
  pickOtherCamera,
  restoreConstraints,
  shouldMirrorCamera,
  switchConstraints,
  switchVideoNoteCamera,
  trackDeviceId,
  trackTorchSupported,
} from "../src/videoNoteCamera.ts";

function fakeTrack(deviceId, options = {}) {
  const track = {
    readyState: "live",
    stopped: false,
    applied: [],
    stop() {
      track.stopped = true;
    },
    getSettings: () => ({ deviceId }),
    getCapabilities: () => options.capabilities ?? {},
    applyConstraints: async (constraints) => {
      track.applied.push(constraints);
    },
  };
  return track;
}

function fakeStream(tracks) {
  return { getVideoTracks: () => tracks };
}

function device(deviceId, label = "") {
  return { kind: "videoinput", deviceId, label };
}

test("opposite facing and mirroring follow the selfie rule", () => {
  assert.equal(oppositeFacing("user"), "environment");
  assert.equal(oppositeFacing("environment"), "user");
  assert.equal(shouldMirrorCamera("user"), true);
  assert.equal(shouldMirrorCamera("environment"), false);
});

test("only real video inputs with an id count as cameras", () => {
  const devices = [
    device("front", "Front Camera"),
    device("back", "Back Camera"),
    { kind: "audioinput", deviceId: "mic", label: "Mic" },
    { kind: "videoinput", deviceId: "", label: "Placeholder" },
  ];
  assert.deepEqual(
    cameraDevices(devices).map((item) => item.deviceId),
    ["front", "back"],
  );
  assert.equal(hasMultipleCameras(devices), true);
  assert.equal(hasMultipleCameras([device("front")]), false);
  assert.equal(hasMultipleCameras([]), false);
});

test("the other lens is picked by label first, then by elimination", () => {
  const devices = [
    device("front", "Front Camera"),
    device("back", "Back Ultra Wide Camera"),
    device("tele", "Telephoto"),
  ];
  assert.equal(pickOtherCamera(devices, "front", "environment"), "back");
  // No label hints: any camera that is not the current one.
  assert.equal(pickOtherCamera(devices, "back", "user"), "front");
  assert.equal(pickOtherCamera([device("front")], "front", "environment"), null);
  assert.equal(pickOtherCamera(devices, undefined, "environment"), "back");
});

test("constraints try deviceId, then exact facing, then ideal facing", () => {
  const attempts = switchConstraints("environment", "back-1");
  assert.equal(attempts.length, 3);
  assert.equal(attempts[0].deviceId.exact, "back-1");
  assert.equal(attempts[1].facingMode.exact, "environment");
  assert.equal(attempts[2].facingMode, "environment");
  // A camera that only offers 16:9 must not be rejected by an exact square.
  assert.deepEqual(attempts[0].width, { ideal: 640 });
  assert.deepEqual(attempts[0].height, { ideal: 640 });
  assert.equal("exact" in attempts[0].width, false);

  const withoutDevice = switchConstraints("user", null);
  assert.equal(withoutDevice.length, 2);
  assert.equal(withoutDevice[0].facingMode.exact, "user");

  assert.deepEqual(restoreConstraints("user", "front-1"), switchConstraints("user", "front-1"));
  assert.deepEqual(CAMERA_VIDEO_BASE.frameRate, { ideal: 30, max: 30 });
});

test("track helpers survive WebKit throwing from getCapabilities", () => {
  const track = fakeTrack("back-1");
  assert.equal(trackDeviceId(track), "back-1");
  assert.equal(trackDeviceId(undefined), undefined);

  assert.equal(trackTorchSupported(undefined, "environment"), false);
  assert.equal(trackTorchSupported(track, "user"), false);
  assert.equal(trackTorchSupported(track, "environment"), false);
  assert.equal(
    trackTorchSupported(fakeTrack("back-1", { capabilities: { torch: true } }), "environment"),
    true,
  );
  const broken = {
    getCapabilities: () => {
      throw new Error("not supported");
    },
  };
  assert.equal(trackTorchSupported(broken, "environment"), false);
});

test("the flip chip exists only with two cameras and locks while switching", () => {
  assert.deepEqual(flipButtonState(1, false, "recording"), { visible: false, disabled: false });
  assert.deepEqual(flipButtonState(2, false, "recording"), { visible: true, disabled: false });
  assert.deepEqual(flipButtonState(2, true, "recording"), { visible: true, disabled: true });
  assert.deepEqual(flipButtonState(2, false, "sending"), { visible: true, disabled: true });
  assert.deepEqual(flipButtonState(2, false, "error"), { visible: true, disabled: true });
  assert.equal(flipButtonState(Number.NaN, false, "recording").visible, false);
});

test("a successful switch stops the old lens before asking for the new one", async () => {
  const order = [];
  const previousTrack = fakeTrack("front-1");
  const previous = fakeStream([previousTrack]);
  const nextTrack = fakeTrack("back-1");
  const next = fakeStream([nextTrack]);
  const requests = [];
  const applied = [];

  const result = await switchVideoNoteCamera({
    currentFacing: "user",
    currentDeviceId: "front-1",
    stopCurrentVideo: () => {
      order.push("stop");
      previousTrack.stop();
    },
    enumerateDevices: async () => {
      order.push("enumerate");
      return [device("front-1", "Front Camera"), device("back-1", "Back Camera")];
    },
    requestStream: async (constraints) => {
      order.push("request");
      requests.push(constraints);
      return next;
    },
    applyStream: async (stream, facing) => {
      order.push("apply");
      applied.push([stream, facing]);
    },
  });

  assert.equal(result.ok, true);
  assert.equal(result.facing, "environment");
  assert.equal(result.stream, next);
  assert.deepEqual(order, ["stop", "enumerate", "request", "apply"]);
  assert.equal(previousTrack.stopped, true);
  assert.equal(requests.length, 1);
  assert.equal(requests[0].deviceId.exact, "back-1");
  assert.deepEqual(applied, [[next, "environment"]]);
});

test("a refused deviceId falls through to the facingMode attempts", async () => {
  const requests = [];
  const next = fakeStream([fakeTrack("back-2")]);
  const result = await switchVideoNoteCamera({
    currentFacing: "user",
    currentDeviceId: "front-1",
    stopCurrentVideo: () => {},
    enumerateDevices: async () => [device("front-1", "Front"), device("back-2", "Back")],
    requestStream: async (constraints) => {
      requests.push(constraints);
      if (requests.length === 1) throw new Error("OverconstrainedError");
      return next;
    },
    applyStream: async () => {},
  });

  assert.equal(result.ok, true);
  assert.equal(requests.length, 2);
  assert.equal(requests[1].facingMode.exact, "environment");
});

test("a WebView that ignores facingMode and returns the same lens is rejected", async () => {
  const rejected = fakeTrack("front-1");
  const rejectedStream = fakeStream([rejected]);
  const accepted = fakeStream([fakeTrack("back-3")]);
  let calls = 0;

  const result = await switchVideoNoteCamera({
    currentFacing: "user",
    currentDeviceId: "front-1",
    stopCurrentVideo: () => {},
    enumerateDevices: async () => [device("front-1", "Front"), device("back-3", "Back")],
    requestStream: async () => {
      calls += 1;
      return calls === 1 ? rejectedStream : accepted;
    },
    applyStream: async () => {},
  });

  assert.equal(result.ok, true);
  assert.equal(result.stream, accepted);
  assert.equal(calls, 2);
  assert.equal(rejected.stopped, true);
});

test("a failed switch restores the previous camera and keeps the take", async () => {
  const requests = [];
  const restored = fakeStream([fakeTrack("environment-1")]);
  const applied = [];

  const result = await switchVideoNoteCamera({
    currentFacing: "environment",
    currentDeviceId: "environment-1",
    stopCurrentVideo: () => {},
    enumerateDevices: async () => [device("environment-1", "Back"), device("user-1", "Front")],
    requestStream: async (constraints) => {
      requests.push(constraints);
      // front lens never opens (hardware busy / permission quirk)
      if (requests.length <= 3) throw new Error("NotReadableError");
      return restored;
    },
    applyStream: async (stream, facing) => {
      applied.push([stream, facing]);
    },
  });

  assert.equal(result.ok, false);
  assert.equal(result.facing, "environment");
  assert.equal(result.stream, restored);
  assert.match(result.error, /прежняя/);
  assert.equal(requests.length, 4);
  assert.deepEqual(applied, [[restored, "environment"]]);
});

test("when nothing opens the result reports failure without a stream", async () => {
  const result = await switchVideoNoteCamera({
    currentFacing: "user",
    currentDeviceId: "front-1",
    stopCurrentVideo: () => {},
    enumerateDevices: async () => {
      throw new Error("enumerate failed");
    },
    requestStream: async () => {
      throw new Error("NotReadableError");
    },
    applyStream: async () => {},
  });

  assert.equal(result.ok, false);
  assert.equal(result.facing, "user");
  assert.equal(result.stream, null);
  assert.match(result.error, /Не удалось переключить камеру/);
});
