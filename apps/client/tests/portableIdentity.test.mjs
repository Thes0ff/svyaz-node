import { russianSource } from './localizedSource.mjs';
// Stage 4A frontend contract: portable identity and cryptographic migration.
//
// The heavy crypto and wire scenarios are covered by the Rust crypto,
// client-core and server integration suites. Here we pin the UI/bridge pieces
// that are easy to drop silently: the settings section and migration wizard,
// the compact ChatView notice, PWA command parity and the WASM facade names.

import assert from "node:assert/strict";
import test from "node:test";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const srcDir = join(here, "..", "src");

function read(relativePath) {
  return russianSource(readFileSync(join(srcDir, relativePath), "utf8"));
}

test("SecuritySettings exposes the portable identity card and migration wizard", () => {
  const source = read("components/SecuritySettings.tsx");
  assert.match(source, /Переносимая личность и переезд/);
  assert.match(source, /Отпечаток личности/);
  assert.match(source, /portable_identity_root/);
  assert.match(source, /identity_status/);
  assert.match(source, /bind_identity/);
  assert.match(source, /copyText\(root\.fingerprint\)/);
  assert.match(source, /export_account_snapshot/);
  assert.match(source, /export_account_snapshot_with_recovery_key/);
  assert.match(source, /import_account_snapshot/);
  assert.match(source, /import_account_snapshot_with_recovery_key/);
  assert.match(source, /issue_migration_cert/);
  assert.match(source, /account_migrate_out/);
  assert.match(source, /account_migrate_in/);
  assert.match(source, /migration_peer_hints/);
  assert.match(source, /probe_migration_node/);
  assert.match(source, /verifyNodeInfoPayload/);
  assert.doesNotMatch(source, /fetchNodeInfo\(/);
  assert.match(source, /Подписать и уведомить/);
  assert.match(source, /Подписать и подтвердить/);
  assert.match(source, /подтверждено/);
  assert.match(source, /в очереди на доставку/);
  assert.match(source, /Сменить узел/);
  assert.match(source, /onChangeNode/);
});

test("SettingsScreen wires the node switch callback into SecuritySettings", () => {
  const source = read("components/SettingsScreen.tsx");
  assert.match(source, /<SecuritySettings onChangeNode=\{onChangeNode\} page=\{page\} \/>/);
});

test("ChatView renders the compact verified-migration notice", () => {
  const chatView = read("components/ChatView.tsx");
  assert.match(chatView, /migrationNotice/);
  assert.match(chatView, /Собеседник переехал на узел/);
  assert.match(chatView, /криптографическая подпись личности подтверждена/);

  const app = read("App.tsx");
  assert.match(app, /case "contact_migrated"/);
  assert.match(app, /migrationNotice=\{\s*migrationNotice\?\.chatId === activeChat\.id/);
  const block = app.slice(
    app.indexOf('case "contact_migrated"'),
    app.indexOf('case "chat_removed"'),
  );
  assert.ok(block.includes("void refreshChats();"), "chat list refreshes after migration");
  assert.ok(!/setMessages\(\[\]\)/.test(block), "migration must not reset chat history");
});

test("shared frontend types carry the Stage 4A wire contract", () => {
  const types = read("types.ts");
  for (const name of [
    "MigrationCert",
    "IdentityStatus",
    "PortableIdentityRoot",
    "MigrationNodeStatus",
    "MigrationPeerHint",
    "MigrateOutResponse",
    "MigrateInResponse",
    "AccountSnapshotData",
  ]) {
    assert.match(types, new RegExp(`export interface ${name}\\b`), `${name} type`);
  }
  assert.match(types, /type: "contact_migrated"/);
  assert.match(types, /old_handle: string/);
  assert.match(types, /new_node_name: string/);
  assert.match(types, /migration_seq: number/);
});

test("registration and setup wizard import a snapshot before creating an account", () => {
  const login = read("components/LoginScreen.tsx");
  const setup = read("components/SetupWizard.tsx");
  const option = read("components/SnapshotImportOption.tsx");
  assert.match(login, /SnapshotImportOption/);
  assert.match(setup, /SnapshotImportOption/);
  assert.match(option, /Переезжаю с другого узла — импортировать снимок/);
  assert.match(option, /import_account_snapshot/);
  assert.match(option, /import_account_snapshot_with_recovery_key/);
  assert.match(option, /Ключ восстановления/);
});

test("PWA commands cover every Stage 4A Tauri command", () => {
  const commands = read("web/commands.ts");
  for (const name of [
    "probe_migration_node",
    "portable_identity_root",
    "identity_status",
    "bind_identity",
    "export_account_snapshot",
    "export_account_snapshot_with_recovery_key",
    "import_account_snapshot",
    "import_account_snapshot_with_recovery_key",
    "migration_peer_hints",
    "issue_migration_cert",
    "account_migrate_out",
    "account_migrate_in",
  ]) {
    assert.match(commands, new RegExp(`case "${name}"`), `${name} dispatch`);
  }
});

test("PWA engine binds the permanent root and handles ContactMigrated", () => {
  const engine = read("web/engine.ts");
  assert.match(engine, /identity_root_secret/);
  assert.match(engine, /generateIdentityRoot/);
  assert.match(engine, /signIdentityBind/);
  assert.match(engine, /identity_already_bound/);
  assert.match(engine, /ensureIdentityBound/);
  assert.match(engine, /encryptAccountSnapshot/);
  assert.match(engine, /decryptAccountSnapshot/);
  assert.match(engine, /signMigrationCert/);
  assert.match(engine, /migration_old_username/);
  assert.match(engine, /probeMigrationNode/);
  assert.match(engine, /account\/migration\/probe-node/);
  assert.match(engine, /async importAccountSnapshot[\s\S]*?await this\.init\(\)/);
  assert.match(engine, /async setupClaim[\s\S]*?identityBindFields/);
  assert.match(engine, /account\/migrate-out/);
  assert.match(engine, /account\/migrate-in/);
  assert.match(engine, /case "contact_migrated"/);
  assert.match(engine, /applyContactMigrated/);
  assert.match(engine, /packRecovery\(crypto,/);
  assert.match(read('web/recovery.ts'), /wrapIdentityForRecoveryWithRoot/);
  assert.match(engine, /exportBackupWithRoot/);
});

test("WebStore keeps local history when a contact migrates", () => {
  const db = read("web/db.ts");
  assert.match(db, /async applyContactMigrated\(/);
  assert.match(db, /chat\.kind !== "direct"/);
  assert.match(db, /peer_node_id: newNodeId/);
  assert.match(db, /this\.put\(STORE_CHATS, updated\)/);
});

test("WASM crypto facade exposes Stage 4A snapshot and identity helpers", () => {
  const crypto = read("web/crypto.ts");
  for (const name of [
    "generateIdentityRoot",
    "deriveIdentityRootPublic",
    "identityRootFingerprint",
    "identityRootId",
    "signIdentityBind",
    "signMigrationCert",
    "verifyMigrationCert",
    "encryptAccountSnapshot",
    "decryptAccountSnapshot",
    "encryptAccountSnapshotWithRecovery",
    "decryptAccountSnapshotWithRecovery",
    "exportBackupWithRoot",
    "wrapIdentityForRecoveryWithRoot",
  ]) {
    assert.match(crypto, new RegExp(`export async function ${name}\\(`), `${name} facade`);
  }
});
