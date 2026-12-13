//! Stage 7.2: auto-download threshold, deferred media and relay expiry.
//!
//! With “только вручную” (`auto_download_max_bytes = 0`) every incoming blob
//! stays in the relay: the message is stored with `media_state = deferred`, no
//! `MEDIA_DELIVERED` is sent, and the user must request the download. If the
//! relay no longer has the blob, the message flips to `expired` instead of
//! pretending the media is merely missing.

use messeger_client_core::{Engine, EngineConfig, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::MediaKind;
use std::path::Path;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

fn find(list: Vec<MessageView>, id: &str) -> Option<MessageView> {
    list.into_iter().find(|m| m.id == id)
}

fn relay_files(server_dir: &Path) -> usize {
    std::fs::read_dir(server_dir.join("blobs"))
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0)
}

#[tokio::test]
async fn deferred_media_needs_manual_download_and_expires_when_blob_is_gone() {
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
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");

    // Manual-only mode: nothing is downloaded automatically.
    assert_eq!(alice.set_auto_download_max_bytes(0).unwrap(), 0);

    let payload = (0..2048u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    let media = bob
        .send_media(
            &chat.id,
            MediaKind::File,
            "manual.bin".into(),
            "application/octet-stream".into(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("bob sends");

    alice.sync_all().await.expect("alice sync");
    let view = find(alice.messages(&chat.id, 100).unwrap(), &media.id).expect("message stored");
    assert_eq!(view.media_state, "deferred", "not downloaded automatically");
    assert_eq!(alice.media_payload(&media.id).unwrap().status, "deferred");
    assert_eq!(
        relay_files(server_dir.path()),
        1,
        "the blob is still in the relay (no ack yet)"
    );

    // Manual download: decrypt, cache and acknowledge.
    let got = alice
        .download_deferred_media(&media.id)
        .await
        .expect("manual download");
    assert_eq!(got.status, "local");
    assert_eq!(
        relay_files(server_dir.path()),
        1,
        "the blob stays in the permanent store after the ack"
    );
    assert_eq!(
        find(alice.messages(&chat.id, 100).unwrap(), &media.id)
            .unwrap()
            .media_state,
        "local"
    );

    // -- expired blob ------------------------------------------------------
    let lost = bob
        .send_media(
            &chat.id,
            MediaKind::File,
            "lost.bin".into(),
            "application/octet-stream".into(),
            payload,
            None,
            None,
        )
        .await
        .expect("bob sends the second file");
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        find(alice.messages(&chat.id, 100).unwrap(), &lost.id)
            .unwrap()
            .media_state,
        "deferred"
    );

    // Simulate a storage wipe / retention deletion of the blob.
    if let Ok(entries) = std::fs::read_dir(server_dir.path().join("blobs")) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let gone = alice
        .download_deferred_media(&lost.id)
        .await
        .expect("download attempt");
    assert_eq!(gone.status, "expired");
    assert_eq!(
        find(alice.messages(&chat.id, 100).unwrap(), &lost.id)
            .unwrap()
            .media_state,
        "expired"
    );
}
