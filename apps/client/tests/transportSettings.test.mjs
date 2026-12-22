// «Сеть и транспорт» presentational rules and the web/native split.
//
// The browser build can only speak HTTPS/WSS, so it must show a short note
// instead of a selector that cannot work; the native shells get the full
// cascade. These tests pin the labels, the status line and that contract.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  TRANSPORT_MODE_OPTIONS,
  activeTransportLabel,
  bleLabel,
  connectionDot,
  formatRtt,
  transportHint,
  transportSectionBody,
  transportStatusLine,
} from "../src/transportSettings.ts";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const settings = readFileSync(join(root, "src/components/SettingsScreen.tsx"), "utf8");
const commands = readFileSync(join(root, "src/web/commands.ts"), "utf8");

test("BLE: nearby count, recovery states and inert web commands", () => {
  assert.equal(bleLabel({state: "connected", peers: 3}), "На связи по Bluetooth (3 рядом)");
  for (const [state, expected] of Object.entries({ disabled: /выключен/i, bluetooth_off: /включите Bluetooth/i,
    permission_required: /разрешения/, unsupported: /не поддерживается/i, scanning: /поиск/i, error: /ошибка/i })) {
    assert.match(bleLabel({state, peers: 0}), expected);
  }
  assert.match(commands, /case "ble_status":\s+case "ble_set_enabled":\s+return \{ state: "unsupported", peers: 0 \}/);
});

test("mode options are the auto cascade first, then the pinned modes", () => {
  assert.deepEqual(
    TRANSPORT_MODE_OPTIONS.map((option) => option.value),
    ["auto", "dpi_quic", "https"],
  );
  assert.equal(TRANSPORT_MODE_OPTIONS[0].label, "Авто (QUIC → HTTPS)");
  assert.equal(TRANSPORT_MODE_OPTIONS[1].label, "Только QUIC (UDP)");
  assert.equal(TRANSPORT_MODE_OPTIONS[2].label, "Только HTTPS");
});

test("browser gets a note, native shells get the selector", () => {
  assert.equal(transportSectionBody(true), "controls");
  assert.equal(transportSectionBody(false), "web-note");
});

test("active transport labels and dots", () => {
  assert.equal(activeTransportLabel("dpi_quic"), "QUIC (UDP)");
  assert.equal(activeTransportLabel("https"), "HTTPS (резерв)");
  assert.equal(activeTransportLabel("disconnected"), "Нет соединения");

  assert.equal(connectionDot("dpi_quic"), "online");
  assert.equal(connectionDot("https"), "connecting");
  assert.equal(connectionDot("disconnected"), "offline");
});

test("RTT is shown only when it is a positive number", () => {
  assert.equal(formatRtt(42.4), "42 мс");
  assert.equal(formatRtt(0), null);
  assert.equal(formatRtt(undefined), null);
  assert.equal(formatRtt(Number.NaN), null);

  assert.equal(
    transportStatusLine({ active_transport: "dpi_quic", rtt_ms: 18.6 }),
    "QUIC (UDP) · 19 мс",
  );
  assert.equal(
    transportStatusLine({ active_transport: "https" }),
    "HTTPS (резерв)",
  );
});

test("hint follows the selected mode and what the server offers", () => {
  const base = {
    active_transport: "https",
    server_dpi_available: true,
  };
  assert.match(
    transportHint({ ...base, mode: "https" }),
    /не используется/,
  );
  assert.match(
    transportHint({ ...base, mode: "auto", server_dpi_available: false }),
    /не публикует/,
  );
  assert.match(
    transportHint({
      mode: "auto",
      active_transport: "dpi_quic",
      server_dpi_available: true,
    }),
    /устойчив к нестабильным сетям/,
  );
  assert.match(transportHint({ ...base, mode: "auto" }), /HTTPS/);
  assert.match(transportHint({ ...base, mode: "dpi_quic" }), /Проверяется/);
});

test("settings screen mounts the transport card", () => {
  assert.match(settings, /import TransportSettingsCard, \{ HomeNodeSettings \} from "\.\/TransportSettings"/);
  assert.match(settings, /page === "lan" && isTauri\(\) && <HomeNodeSettings \/>/);
  assert.match(settings, /<TransportSettingsCard \/>/);
});

test("web command contract answers HTTPS-only without throwing", () => {
  const block = commands.slice(commands.indexOf("function webTransportSettings"));
  assert.match(block, /mode: "https"/);
  assert.match(block, /active_transport: "https"/);
  assert.match(block, /server_dpi_available: false/);
  assert.match(commands, /case "get_transport_settings":/);
  assert.match(commands, /case "set_transport_mode":/);
});
