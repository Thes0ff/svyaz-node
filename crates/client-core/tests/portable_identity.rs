//! Stage 4A: portable Ed25519 identity, encrypted account snapshot and node
//! migration driven through the real client `Engine`.
//!
//! * a password-protected snapshot carries the permanent identity root, old
//!   address, accepted contacts with pinned identity keys and federated group
//!   hints; a wrong password is rejected and leaves the fresh profile intact;
//! * the same snapshot can be encrypted under the personal recovery key;
//! * importing it into a clean profile restores the root/device identity, then
//!   registering on a new node with the same root and signing a migration
//!   certificate succeeds on both the old (`migrate-out`) and new (`migrate-in`)
//!   nodes, and replaying the same sequence is rejected.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server, spawn_test_server_with_state};
use messeger_shared::{
    AccountSnapshotData, MigrationPeerHint, SnapshotChat, SnapshotContact, SnapshotGroup,
};
use std::path::Path;

const PASSWORD: &str = "password-123";
const SNAPSHOT_PASSWORD: &str = "snapshot-pass-123";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn node_id_of(url: &str) -> String {
    let info: serde_json::Value = reqwest::get(format!("{url}/api/node/info"))
        .await
        .expect("node info")
        .json()
        .await
        .expect("node info json");
    info["node_id"].as_str().expect("node_id field").to_string()
}

#[tokio::test]
async fn account_snapshot_roundtrip_wrong_password_and_peer_hints() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    alice
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");

    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");
    bob.send_text(&chat.id, "привет до переезда", None)
        .await
        .expect("send");

    // The account's permanent root was bound at registration.
    let status = alice.identity_status().await.expect("identity status");
    assert_eq!(
        status.identity_pubkey.as_deref(),
        Some(alice.identity_root_public_key().as_str()),
        "registration binds the permanent root key"
    );
    assert_eq!(status.migration_seq, 0);

    let snapshot_file = alice
        .export_account_snapshot(SNAPSHOT_PASSWORD)
        .await
        .expect("export snapshot");
    assert!(!snapshot_file.contains("alice"));
    assert!(!snapshot_file.contains("bob"));

    // -- clean installation after a lost computer --------------------------
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_new", url.clone());
    let fresh_root_before = fresh.identity_root_public_key();
    assert!(
        fresh
            .import_account_snapshot(&snapshot_file, "wrong-password-123")
            .await
            .is_err(),
        "a wrong password must be rejected"
    );
    assert_eq!(
        fresh.identity_root_public_key(),
        fresh_root_before,
        "a failed import must not touch the local root"
    );

    let imported = fresh
        .import_account_snapshot(&snapshot_file, SNAPSHOT_PASSWORD)
        .await
        .expect("import snapshot");
    assert_eq!(
        fresh.identity_root_public_key(),
        alice.identity_root_public_key()
    );
    assert_eq!(
        fresh.identity_root_fingerprint(),
        alice.identity_root_fingerprint()
    );
    assert_eq!(fresh.identity_public_key(), alice.identity_public_key());
    assert_eq!(fresh.device_id(), alice.device_id());
    assert_eq!(imported.old_username, "alice");
    assert!(!imported.old_node_id.is_empty());
    assert!(
        imported
            .contacts
            .iter()
            .any(|contact| contact.handle.starts_with("bob")),
        "the accepted local contact travels in the snapshot"
    );
    assert!(
        imported
            .chats
            .iter()
            .any(|item| item.chat_id == chat.id && item.accepted),
        "the accepted direct chat travels in the snapshot"
    );

    // Federated contacts and group owners become peer hints on the new node.
    let crafted = AccountSnapshotData {
        version: 1,
        old_username: "alice".into(),
        old_node_id: "svyaz1old".into(),
        old_node_url: "https://old.example".into(),
        migration_seq: 2,
        identity_root_secret: alice.identity_root().secret_b64(),
        identity_pubkey: alice.identity_root_public_key(),
        contacts: vec![SnapshotContact {
            handle: "carol@svyaz1carol".into(),
            display_name: "Carol".into(),
            identity_pubkey: Some("carol-root-key".into()),
            node_url: Some("https://node-b.example".into()),
            local_alias: Some("Кэрол".into()),
        }],
        chats: vec![SnapshotChat {
            chat_id: "fed-1".into(),
            kind: "direct".into(),
            title: "carol".into(),
            peer_handle: Some("carol@svyaz1carol".into()),
            peer_identity_pubkey: Some("carol-root-key".into()),
            accepted: true,
            local_alias: Some("Кэрол".into()),
        }],
        groups: vec![SnapshotGroup {
            chat_id: "fedgrp-1".into(),
            owner_node_id: "svyaz1owner".into(),
            owner_node_url: "https://owner.example".into(),
            title: "Совет".into(),
            key_epoch: 3,
        }],
        ..Default::default()
    };
    let hints_dir = tempfile::tempdir().expect("hints dir");
    let hints_engine = engine(hints_dir.path(), "alice_hints", url.clone());
    let applied = hints_engine
        .apply_account_snapshot(crafted.clone())
        .await
        .expect("apply crafted snapshot");
    assert_eq!(
        applied
            .contacts
            .first()
            .and_then(|contact| contact.local_alias.as_deref()),
        Some("Кэрол")
    );
    let hints = hints_engine.migration_peer_hints();
    assert!(hints.contains(&MigrationPeerHint {
        node_id: "svyaz1carol".into(),
        base_url: "https://node-b.example".into(),
    }));
    assert!(hints.contains(&MigrationPeerHint {
        node_id: "svyaz1owner".into(),
        base_url: "https://owner.example".into(),
    }));

    // The same snapshot encrypted under the personal recovery key.
    let recovery_key = messeger_client_core::crypto::generate_recovery_key();
    let recovery_file = alice
        .export_account_snapshot_with_recovery_key(&recovery_key)
        .await
        .expect("export recovery snapshot");
    let recovery_dir = tempfile::tempdir().expect("recovery dir");
    let recovery_engine = engine(recovery_dir.path(), "alice_recovery", url);
    assert!(recovery_engine
        .import_account_snapshot_with_recovery_key(&recovery_file, "WRONG-KEY")
        .await
        .is_err());
    let imported_recovery = recovery_engine
        .import_account_snapshot_with_recovery_key(&recovery_file, &recovery_key)
        .await
        .expect("import recovery snapshot");
    assert_eq!(
        recovery_engine.identity_root_public_key(),
        alice.identity_root_public_key()
    );
    assert_eq!(imported_recovery.old_username, "alice");
}

#[tokio::test]
async fn portable_identity_graceful_move_through_the_engine() {
    let old_server_dir = tempfile::tempdir().expect("old server dir");
    let (old_addr, _old_handle) = spawn_test_server(default_test_config(old_server_dir.path()))
        .await
        .expect("spawn old server");
    let old_url = format!("http://{old_addr}");
    let new_server_dir = tempfile::tempdir().expect("new server dir");
    let (new_addr, _new_handle, new_state) =
        spawn_test_server_with_state(default_test_config(new_server_dir.path()))
            .await
            .expect("spawn new server");
    let new_url = format!("http://{new_addr}");
    let setup_token = new_state
        .setup_token
        .clone()
        .expect("fresh node has a setup token");
    let old_node_id = node_id_of(&old_url).await;
    let new_node_id = node_id_of(&new_url).await;
    assert_ne!(old_node_id, new_node_id);

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let old = engine(alice_dir.path(), "alice", old_url.clone());
    old.register("alice", PASSWORD, None, None)
        .await
        .expect("register on old node");
    let root_public = old.identity_root_public_key();
    assert_eq!(
        old.identity_status()
            .await
            .expect("status")
            .identity_pubkey
            .as_deref(),
        Some(root_public.as_str())
    );

    let snapshot_file = old
        .export_account_snapshot(SNAPSHOT_PASSWORD)
        .await
        .expect("export snapshot");

    // -- new node: import the snapshot before the first-admin setup claim ---
    let new_dir = tempfile::tempdir().expect("new dir");
    let fresh = engine(new_dir.path(), "alice_new", new_url.clone());
    fresh
        .import_account_snapshot(&snapshot_file, SNAPSHOT_PASSWORD)
        .await
        .expect("import snapshot");
    assert_eq!(fresh.identity_root_public_key(), root_public);
    fresh
        .setup_claim(&setup_token, "alice", PASSWORD, Some("Alice"))
        .await
        .expect("setup_claim on new node");
    let new_status = fresh.identity_status().await.expect("new status");
    assert_eq!(
        new_status.identity_pubkey.as_deref(),
        Some(root_public.as_str()),
        "setup_claim binds the imported root, not a fresh key"
    );

    // -- graceful scenario A: sign the cert on the old node, migrate-out ----
    let cert_from_old = old
        .issue_migration_cert("alice", &new_node_id, &new_url)
        .await
        .expect("sign cert on old node");
    assert_eq!(cert_from_old.identity_pubkey, root_public);
    assert_eq!(cert_from_old.old_username, "alice");
    assert_eq!(cert_from_old.old_node_id, old_node_id);
    assert_eq!(cert_from_old.new_username, "alice");
    assert_eq!(cert_from_old.new_node_id, new_node_id);
    assert_eq!(cert_from_old.new_node_url, new_url);
    assert_eq!(cert_from_old.migration_seq, 1);
    messeger_crypto::verify_migration_cert(&cert_from_old).expect("cert verifies");
    let out = old.migrate_out(&cert_from_old).await.expect("migrate out");
    assert_eq!(out.migrated_to, cert_from_old.canonical_new_handle());
    assert_eq!(out.migration_seq, 1);
    let old_status = old.identity_status().await.expect("old status");
    assert_eq!(old_status.migration_seq, 1);
    assert_eq!(
        old_status.migrated_to.as_deref(),
        Some(cert_from_old.canonical_new_handle().as_str())
    );

    // -- the same certificate is re-issued from the snapshot metadata on the
    //    new node (disaster-recovery path) and accepted by migrate-in --------
    let cert_from_new = fresh
        .issue_migration_cert("alice", &new_node_id, &new_url)
        .await
        .expect("sign cert on new node");
    assert_eq!(cert_from_new.old_username, "alice");
    assert_eq!(cert_from_new.old_node_id, old_node_id);
    assert_eq!(cert_from_new.new_username, "alice");
    assert_eq!(cert_from_new.new_node_id, new_node_id);
    assert_eq!(cert_from_new.migration_seq, 1);
    messeger_crypto::verify_migration_cert(&cert_from_new).expect("cert verifies");
    let inbound = fresh
        .migrate_in_with_hints(&cert_from_new)
        .await
        .expect("migrate in");
    assert_eq!(inbound.migration_seq, 1);
    let migrated = fresh.identity_status().await.expect("new status");
    assert_eq!(migrated.migration_seq, 1);
    assert_eq!(
        migrated
            .migration_cert
            .as_ref()
            .map(|cert| cert.identity_pubkey.as_str()),
        Some(root_public.as_str())
    );

    // Replaying the same sequence is rejected on the new node.
    assert!(
        fresh.migrate_in_with_hints(&cert_from_new).await.is_err(),
        "a replayed migration certificate must be rejected"
    );
}
