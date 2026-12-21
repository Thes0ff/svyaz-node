import assert from "node:assert/strict";
import test from "node:test";
import { getBarcodeDetector } from "../src/qrScanner.ts";

test("uses the host BarcodeDetector constructor and rejects unavailable values", () => {
  class Detector {}
  assert.equal(getBarcodeDetector({ BarcodeDetector: Detector }), Detector);
  assert.equal(getBarcodeDetector({ BarcodeDetector: {} }), null);
  assert.equal(getBarcodeDetector({}), null);
  assert.equal(getBarcodeDetector(undefined), null);
});
