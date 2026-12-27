import assert from "node:assert/strict";
import test from "node:test";

import { parseSshPaste, safeSshStage } from "../src/sshDeployModel.ts";

test("parses common pasted SSH commands and keeps option order irrelevant", () => {
  assert.deepEqual(parseSshPaste("ssh -p 2222 deploy@node.example.org"), {
    host: "node.example.org", user: "deploy", port: 2222,
  });
  assert.deepEqual(parseSshPaste("ssh -i ~/.ssh/id_ed25519 root@203.0.113.8 -p 2201"), {
    host: "203.0.113.8", user: "root", port: 2201,
  });
});

test("parses bracketed IPv6 and Russian-prefixed connection instructions", () => {
  assert.deepEqual(parseSshPaste("IP: 2001:0db8:0:0:0:0:0:8\nЛогин: root"), {
    host: "2001:0db8:0:0:0:0:0:8", user: "root", port: 22,
  });
  assert.deepEqual(parseSshPaste("Подключение к VPS: ssh admin@[2001:db8::8] -p 2200"), {
    host: "2001:db8::8", user: "admin", port: 2200,
  });
  assert.deepEqual(parseSshPaste("ssh root@2001:db8::8"), {
    host: "2001:db8::8", user: "root", port: 22,
  });
});

test("parses a hoster's temporary password and a single IP:port line", () => {
  assert.deepEqual(parseSshPaste("203.0.113.11:2207"), {
    host: "203.0.113.11", user: "root", port: 2207,
  });
  assert.deepEqual(parseSshPaste("Адрес: 203.0.113.12\nПорт: 22\nЛогин: deploy\nПароль: once; $only secret"), {
    host: "203.0.113.12", user: "deploy", port: 22, password: "once; $only secret",
  });
  assert.deepEqual(parseSshPaste("sshpass -p 'temporary-secret' ssh root@vps.example.org -p 2222"), {
    host: "vps.example.org", user: "root", port: 2222, password: "temporary-secret",
  });
});

test("rejects malformed or unsafe pasted commands", () => {
  for (const raw of ["", "ssh", "ssh root@host; touch /tmp/x", "ssh user@host -p 0", "ssh user@host -p nope"]) {
    assert.equal(parseSshPaste(raw), null, raw);
  }
});

test("only known fixed SSH stage labels enter the safe event journal", () => {
  assert.equal(safeSshStage("Проверка узла"), "Проверка узла");
  assert.equal(safeSshStage("Проверка готовности узла"), "Проверка готовности узла");
  assert.equal(safeSshStage("SVYAZ_STAGE=connect:running:token=secret"), null);
  assert.equal(safeSshStage("password=temporary-secret"), null);
});
