import assert from "node:assert/strict";
import test from "node:test";

import {
  attachSurface,
  isIosWeb,
  mediaKindForFile,
  readAttachEnv,
} from "../src/attach.ts";

const IPHONE_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 " +
  "(KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
const IPAD_UA =
  "Mozilla/5.0 (iPad; CPU OS 16_6 like Mac OS X) AppleWebKit/605.1.15 " +
  "(KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1";
const ANDROID_UA =
  "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) " +
  "Chrome/126.0.0.0 Mobile Safari/537.36";
const WINDOWS_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) " +
  "Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0";

test("attachSurface: iPhone/iPad get the native picker, Tauri iOS keeps the menu", () => {
  assert.equal(attachSurface({ userAgent: IPHONE_UA, platform: "iPhone" }), "ios");
  assert.equal(attachSurface({ userAgent: IPAD_UA, platform: "iPad" }), "ios");
  // iPadOS 13+ masquerades as a Mac; the touch count is the tell.
  assert.equal(attachSurface({ userAgent: WINDOWS_UA, platform: "MacIntel", maxTouchPoints: 5 }), "ios");
  // A real Intel Mac has no touch screen.
  assert.equal(
    attachSurface({ userAgent: WINDOWS_UA, platform: "MacIntel", maxTouchPoints: 0 }),
    "desktop",
  );
  // The native iOS app is hosted by Tauri and keeps our own menu.
  assert.equal(
    attachSurface({ userAgent: IPHONE_UA, platform: "iPhone", isTauri: true }),
    "desktop",
  );
});

test("attachSurface: Android (browser and app) shows the camera entry", () => {
  assert.equal(attachSurface({ userAgent: ANDROID_UA, platform: "Linux armv8l" }), "android");
  assert.equal(attachSurface({ userAgent: ANDROID_UA, isTauri: true }), "android");
  assert.equal(isIosWeb({ userAgent: ANDROID_UA }), false);
});

test("attachSurface: desktop stays with the three original entries", () => {
  assert.equal(attachSurface({ userAgent: WINDOWS_UA, platform: "Win32" }), "desktop");
  assert.equal(attachSurface({ userAgent: "", platform: "" }), "desktop");
});

test("readAttachEnv tolerates a missing navigator", () => {
  assert.equal(attachSurface(readAttachEnv(null, false)), "desktop");
  assert.deepEqual(readAttachEnv({ userAgent: "X", platform: "Y", maxTouchPoints: 2 }, true), {
    userAgent: "X",
    platform: "Y",
    maxTouchPoints: 2,
    isTauri: true,
  });
});

test("mediaKindForFile: iOS photos arrive as HEIC with or without a type", () => {
  assert.equal(mediaKindForFile({ name: "IMG_0001.HEIC", type: "image/heic" }), "photo");
  assert.equal(mediaKindForFile({ name: "IMG_0001.HEIC", type: "" }), "photo");
  assert.equal(mediaKindForFile({ name: "photo.heif", type: "image/heif" }), "photo");
  assert.equal(mediaKindForFile({ name: "IMG_0002.JPG", type: "" }), "photo");
  assert.equal(mediaKindForFile({ name: "shot.jpeg", type: "image/jpeg" }), "photo");
  assert.equal(mediaKindForFile({ name: "shot.png", type: "image/png" }), "photo");
  assert.equal(mediaKindForFile({ name: "shot.webp", type: "" }), "photo");
});

test("mediaKindForFile: QuickTime and MP4 videos", () => {
  assert.equal(mediaKindForFile({ name: "clip.mov", type: "video/quicktime" }), "video");
  assert.equal(mediaKindForFile({ name: "clip.MOV", type: "" }), "video");
  assert.equal(mediaKindForFile({ name: "clip.mp4", type: "video/mp4" }), "video");
  assert.equal(mediaKindForFile({ name: "clip.m4v", type: "" }), "video");
});

test("mediaKindForFile: m4a is audio even when reported as a video container", () => {
  assert.equal(mediaKindForFile({ name: "voice.m4a", type: "audio/x-m4a" }), "audio");
  assert.equal(mediaKindForFile({ name: "voice.m4a", type: "audio/mp4" }), "audio");
  assert.equal(mediaKindForFile({ name: "voice.m4a", type: "" }), "audio");
  // Android WebView sometimes labels the m4a container as video/mp4.
  assert.equal(mediaKindForFile({ name: "voice.m4a", type: "video/mp4" }), "audio");
  assert.equal(mediaKindForFile({ name: "track.mp3", type: "" }), "audio");
  assert.equal(mediaKindForFile({ name: "track.ogg", type: "audio/ogg" }), "audio");
  assert.equal(mediaKindForFile({ name: "track.wav", type: "" }), "audio");
});

test("mediaKindForFile: documents and unknown files stay files", () => {
  assert.equal(mediaKindForFile({ name: "contract.pdf", type: "application/pdf" }), "file");
  assert.equal(mediaKindForFile({ name: "contract.pdf", type: "" }), "file");
  assert.equal(mediaKindForFile({ name: "archive.zip", type: "application/zip" }), "file");
  assert.equal(mediaKindForFile({ name: "README", type: "" }), "file");
  assert.equal(mediaKindForFile({ name: ".heic", type: "" }), "file");
});
