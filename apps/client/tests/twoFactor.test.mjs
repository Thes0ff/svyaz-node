import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";
import { ru, en } from "../src/i18n.ts";

function compile(code) {
  const { outputText } = ts.transpileModule(code, { compilerOptions: { target: ts.ScriptTarget.ES2022 } });
  return Function("isApiFailure", outputText + "\nreturn run;")(v => v instanceof Error && "status" in v);
}

test("PWA 2FA retry reuses the same challenge and code after identity conflict", async () => {
  const source = readFileSync(new URL("../src/web/engine.ts", import.meta.url), "utf8");
  const start = source.search(/^  async loginTwoFactor\(/m);
  assert.ok(start >= 0);
  const run = compile(
    "class Target {\n" + source.slice(start, source.indexOf("\n  }", start) + 4)
      + "\n}\nconst run = Target.prototype.loginTwoFactor",
  );
  for (const code of ["123456", "ABCD-EFGH"]) {
    const calls = [];
    const identity = { public_b64: "device-pub" };
    const ctx = {
      requireIdentity: () => identity,
      store: { getSetting: () => "alice" },
      identityBindFields: async () => ({
        identity_pubkey: "root",
        identity_bind_timestamp: 1,
        identity_bind_signature: "sig",
      }),
      api: {
        post: async (path, body) => {
          calls.push([path, body]);
          if (calls.length === 1) {
            const error = new Error("bound");
            error.status = 409;
            error.code = "identity_already_bound";
            throw error;
          }
          return { token: "t", user: { username: "alice" }, device_id: "d" };
        },
      },
      deviceName: "dev",
      deviceId: "id",
      finishAuth: async data => data.user,
    };
    const user = await run.call(ctx, "challenge-1", code);
    assert.equal(user.username, "alice");
    assert.equal(calls.length, 2);
    assert.equal(calls[0][0], "/api/auth/login/2fa");
    assert.equal(calls[0][1].challenge_token, "challenge-1");
    assert.equal(calls[0][1].code, code);
    assert.equal(calls[0][1].identity_pubkey, "root");
    assert.equal(calls[1][1].challenge_token, "challenge-1");
    assert.equal(calls[1][1].code, code);
    assert.equal(calls[1][1].identity_pubkey, undefined);
  }
});

test("admin reset warning explains inaccessible encrypted history in both locales", () => {
  assert.match(ru.ForgotPasswordModal500, /Доступ к аккаунту восстановлен/);
  assert.match(ru.ForgotPasswordModal500, /зашифрованная переписка недоступна/);
  assert.match(ru.ForgotPasswordModal501, /личного ключа восстановления/);
  assert.match(en.ForgotPasswordModal500, /Account access is restored/);
  assert.match(en.ForgotPasswordModal500, /encrypted history is unavailable/);
  assert.match(en.ForgotPasswordModal501, /personal recovery key/);
  for (const text of [ru.ForgotPasswordModal500, ru.ForgotPasswordModal501, en.ForgotPasswordModal500, en.ForgotPasswordModal501]) {
    assert.doesNotMatch(text, /\bTLS\b/);
  }
});
