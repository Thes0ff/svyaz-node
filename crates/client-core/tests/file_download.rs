//! Saving an attachment into the user's download folder.
//!
//! The card is a state machine: «Скачать» must move real bytes and the bar must
//! follow them, «Открыть» must never touch the network again, and a deleted copy
//! must honestly fall back to «Скачать». These tests pin all three against a real
//! relay, plus the two things that are easy to get wrong in a downloader:
//! cancellation that leaves a resumable part, and file names that cannot escape
//! the chosen folder.
//!
//! The relay is real, so the “never downloads twice” assertions are meaningful:
//! the blob is acked away after the first successful save.

use messeger_client_core::{DownloadedFile, Engine, EngineConfig, EngineEvent, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::MediaKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const PASSWORD: &str = "password-123";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn wait_file_message(engine: &Engine, chat_id: &str) -> MessageView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let found = engine.messages(chat_id, 200).ok().and_then(|rows| {
            rows.into_iter()
                .find(|m| m.media_kind.as_deref() == Some("file"))
        });
        if let Some(message) = found {
            return message;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the file message never arrived"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// One `file_download_progress` frame captured by [`drain_progress`].
type ProgressFrame = (
    String,
    u64,
    u64,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Drain everything the engine emitted while a download was running.
fn drain_progress(
    rx: &mut tokio::sync::broadcast::Receiver<EngineEvent>,
    message_id: &str,
) -> Vec<ProgressFrame> {
    let mut seen = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(EngineEvent::FileDownloadProgress {
                message_id: id,
                stage,
                received,
                total,
                saved_path,
                saved_name,
                error,
                ..
            }) if id == message_id => {
                seen.push((stage, received, total, saved_path, saved_name, error))
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    seen
}

fn stages(events: &[ProgressFrame]) -> Vec<&str> {
    events.iter().map(|event| event.0.as_str()).collect()
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default()
}

fn parts_in(engine: &Engine) -> Vec<PathBuf> {
    let cache = engine.cache();
    let dir = cache.media_dir();
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext == "download")
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Two fresh accounts, one direct chat, and a peer engine that never
/// auto-downloads (so every file is a manual «Скачать»).
async fn pair(
    server_dir: &tempfile::TempDir,
) -> (Engine, Engine, String, tempfile::TempDir, tempfile::TempDir) {
    let mut config = default_test_config(server_dir.path());
    config.port = 0;
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn server");
    let server_url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", server_url.clone());
    let bob = engine(bob_dir.path(), "bob", server_url);

    alice
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");
    // Manual only: nothing reaches Bob's cache behind the card's back.
    bob.set_auto_download_max_bytes(0).expect("threshold");

    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");
    (alice, bob, chat.id, alice_dir, bob_dir)
}

#[tokio::test]
async fn streams_a_remote_file_with_real_progress_and_never_saves_it_twice() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (alice, bob, chat_id, _alice_dir, _bob_dir) = pair(&server_dir).await;

    // A name with spaces and dots is the normal case, and the payload is big
    // enough to arrive in several chunks so the bar has something to show.
    let payload: Vec<u8> = (0..600_000u32).map(|i| (i % 251) as u8).collect();
    let sent = alice
        .send_media(
            &chat_id,
            MediaKind::File,
            "YouTube-Music-3.12.0.exe".to_string(),
            "application/octet-stream".to_string(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");

    let message = wait_file_message(&bob, &chat_id).await;
    assert_eq!(message.id, sent.id);
    assert_eq!(
        message.media_state, "deferred",
        "a manual-only client must not pull the blob before «Скачать»"
    );

    let download_dir = tempfile::tempdir().expect("download dir");
    let mut rx = bob.subscribe();
    let saved = bob
        .download_file_to(&message.id, download_dir.path())
        .await
        .expect("download file");

    let path = PathBuf::from(&saved.path);
    assert!(path.is_file(), "the file must exist at the reported path");
    assert_eq!(
        path.parent().and_then(Path::to_str),
        download_dir.path().to_str(),
        "the file must land in the requested folder"
    );
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("YouTube-Music-3.12.0.exe"),
        "the original name must survive"
    );
    assert_eq!(
        std::fs::read(&path).expect("read saved file"),
        payload,
        "the saved plaintext must match the original bytes"
    );

    // Real progress, not a fake animation: bytes were seen on the wire and the
    // final `ready` carries the path so the UI can switch to «Открыть».
    let events = drain_progress(&mut rx, &message.id);
    let order = stages(&events);
    assert!(
        order.contains(&"downloading"),
        "the download must report progress: {order:?}"
    );
    let download_ticks: Vec<_> = events
        .iter()
        .filter(|event| event.0 == "downloading")
        .collect();
    assert!(
        download_ticks.last().is_some_and(|tick| tick.1 > 0),
        "progress must carry received bytes: {order:?}"
    );
    assert!(
        order.contains(&"decrypting"),
        "decryption is its own stage: {order:?}"
    );
    let ready = events
        .iter()
        .find(|event| event.0 == "ready")
        .expect("a ready event");
    assert_eq!(ready.3.as_deref(), Some(saved.path.as_str()));
    assert_eq!(ready.4.as_deref(), Some("YouTube-Music-3.12.0.exe"));

    // The row is what makes «Открыть» safe across restarts.
    let stored = bob.downloaded_file(&message.id).expect("downloaded row");
    assert_eq!(
        stored.as_ref().map(|file| file.path.as_str()),
        Some(saved.path.as_str())
    );
    let view = bob
        .db()
        .message(&message.id)
        .expect("db read")
        .expect("message row");
    assert!(view.file_downloaded);
    assert_eq!(
        view.file_saved_name.as_deref(),
        Some("YouTube-Music-3.12.0.exe")
    );

    // A second press of «Скачать» (or a late duplicate click) reuses the saved
    // copy: a different folder is not even created and no bytes are fetched.
    let other_dir = tempfile::tempdir().expect("other dir");
    let mut rx = bob.subscribe();
    let again = bob
        .download_file_to(&message.id, other_dir.path())
        .await
        .expect("second download");
    assert_eq!(again.path, saved.path, "the saved copy must be reused");
    assert!(
        files_in(other_dir.path()).is_empty(),
        "a ready file must never be written twice"
    );
    let events = drain_progress(&mut rx, &message.id);
    assert_eq!(
        stages(&events),
        vec!["ready"],
        "re-opening must not re-download"
    );

    // The blob survives the ack now (stage 2D retention), so delete it from the
    // permanent store the way a retention sweep would. The retry must end at
    // `expired` — no dead «открыть» and no silent 404.
    std::fs::remove_file(&path).expect("delete saved file");
    assert!(
        bob.downloaded_file(&message.id)
            .expect("row check")
            .is_none(),
        "a missing file forgets its row"
    );
    let view = bob
        .db()
        .message(&message.id)
        .expect("db read")
        .expect("message row");
    assert!(!view.file_downloaded, "the card falls back to «Скачать»");

    // Server-side retention removed the ciphertext from the permanent store.
    if let Ok(entries) = std::fs::read_dir(server_dir.path().join("blobs")) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let error = bob
        .download_file_to(&message.id, download_dir.path())
        .await
        .expect_err("the blob is gone from the relay");
    assert!(
        error.to_string().contains("истёк"),
        "the error must explain the TTL: {error}"
    );
    let view = bob
        .db()
        .message(&message.id)
        .expect("db read")
        .expect("message row");
    assert_eq!(view.media_state, "expired");
    assert!(!view.file_downloaded);
}

#[tokio::test]
async fn cancellation_leaves_a_resumable_part_and_the_retry_finishes() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (alice, bob, chat_id, _alice_dir, _bob_dir) = pair(&server_dir).await;

    // 3 MiB: several frames, so cancelling on the first tick guarantees that the
    // part is incomplete and the retry really resumes with `Range`.
    let payload: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    let sent = alice
        .send_media(
            &chat_id,
            MediaKind::File,
            "архив.zip".to_string(),
            "application/zip".to_string(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");
    let message = wait_file_message(&bob, &chat_id).await;
    assert_eq!(message.id, sent.id);

    let download_dir = tempfile::tempdir().expect("download dir");
    let bob = Arc::new(bob);
    let mut rx = bob.subscribe();
    let canceller = bob.clone();
    let watched_id = message.id.clone();
    let cancel_task = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Ok(EngineEvent::FileDownloadProgress {
                    message_id,
                    stage,
                    received,
                    ..
                })) if message_id == watched_id && stage == "downloading" && received > 0 => {
                    canceller.cancel_file_download(&watched_id);
                    return true;
                }
                Ok(Ok(_)) => continue,
                _ => return false,
            }
        }
    });

    let error = bob
        .download_file_to(&message.id, download_dir.path())
        .await
        .expect_err("the user cancelled the download");
    assert!(
        error.to_string().contains("отменено"),
        "the error must say the download was cancelled: {error}"
    );
    assert!(
        cancel_task.await.expect("cancel task"),
        "the first progress tick must have been seen"
    );
    assert!(
        bob.downloaded_file(&message.id)
            .expect("row check")
            .is_none(),
        "a cancelled download is not a saved file"
    );
    assert!(
        files_in(download_dir.path()).is_empty(),
        "no half-written file may appear in the download folder"
    );
    let parts = parts_in(&bob);
    assert_eq!(parts.len(), 1, "a resumable part must stay behind");
    let partial = std::fs::metadata(&parts[0]).expect("part metadata").len();
    assert!(partial > 0, "the part must hold the bytes already received");

    // Pressing «Скачать» again continues from the part and produces the file.
    let mut rx = bob.subscribe();
    let saved = bob
        .download_file_to(&message.id, download_dir.path())
        .await
        .expect("resume the download");
    assert_eq!(
        std::fs::read(&saved.path).expect("read file"),
        payload,
        "a resumed download must still be byte-exact"
    );
    assert!(
        parts_in(&bob).is_empty(),
        "the part must be consumed by the successful save"
    );
    let events = drain_progress(&mut rx, &message.id);
    assert!(
        stages(&events).contains(&"ready"),
        "the resumed download ends ready: {:?}",
        stages(&events)
    );
}

#[tokio::test]
async fn own_file_is_copied_from_cache_and_recopied_after_deletion() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (alice, _bob, chat_id, _alice_dir, _bob_dir) = pair(&server_dir).await;

    let payload = b"sender keeps a local copy".to_vec();
    let sent = alice
        .send_media(
            &chat_id,
            MediaKind::File,
            "note.txt".to_string(),
            "text/plain".to_string(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");

    let download_dir = tempfile::tempdir().expect("download dir");
    let mut rx = alice.subscribe();
    let saved = alice
        .download_file_to(&sent.id, download_dir.path())
        .await
        .expect("save own file");
    assert_eq!(
        std::fs::read(&saved.path).expect("read file"),
        payload,
        "the sender copy must match what was sent"
    );
    // Own plaintext is already in the media cache: saving it is a local copy,
    // never a relay round trip.
    let events = drain_progress(&mut rx, &sent.id);
    assert_eq!(
        stages(&events),
        vec!["ready"],
        "an own file must not download anything: {:?}",
        stages(&events)
    );

    // Delete the saved copy: the row is forgotten but the cache still holds the
    // plaintext, so the card can re-materialise the file without the network.
    std::fs::remove_file(&saved.path).expect("delete saved file");
    assert!(alice
        .downloaded_file(&sent.id)
        .expect("row check")
        .is_none());
    // Park a foreign file under the original name first: re-materialising must
    // not overwrite something the user put there.
    let parked = download_dir.path().join("note.txt");
    std::fs::write(&parked, b"someone else").expect("park file");
    let again = alice
        .download_file_to(&sent.id, download_dir.path())
        .await
        .expect("restore from cache");
    assert!(Path::new(&again.path).is_file());
    assert_eq!(std::fs::read(&again.path).expect("read file"), payload);
    assert_eq!(
        std::fs::read(&parked).expect("read parked file"),
        b"someone else",
        "a foreign file must never be overwritten"
    );
    assert_eq!(
        Path::new(&again.path)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("note (1).txt")
    );
}

#[tokio::test]
async fn a_hostile_name_cannot_escape_the_folder_and_collisions_are_numbered() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (alice, _bob, chat_id, _alice_dir, _bob_dir) = pair(&server_dir).await;

    let payload = b"payload".to_vec();
    let sent = alice
        .send_media(
            &chat_id,
            MediaKind::File,
            "C:\\Users\\Public\\..\\..\\отчёт.pdf".to_string(),
            "application/pdf".to_string(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("send media");

    let root = tempfile::tempdir().expect("download root");
    let download_dir = root.path().join("Связь");
    let first: DownloadedFile = alice
        .download_file_to(&sent.id, &download_dir)
        .await
        .expect("save file");
    assert_eq!(
        Path::new(&first.path)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("отчёт.pdf"),
        "only the last path component survives"
    );
    assert_eq!(
        Path::new(&first.path).parent(),
        Some(download_dir.as_path()),
        "the file cannot climb out of the chosen folder"
    );
    assert_eq!(std::fs::read(&first.path).expect("read file"), payload);
    assert!(
        files_in(root.path()).is_empty(),
        "nothing may be written outside the chosen folder"
    );

    // Simulate a user who deleted the row but kept the file: the next save must
    // not overwrite it.
    alice
        .db()
        .clear_downloaded_file(&sent.id)
        .expect("forget row");
    let second = alice
        .download_file_to(&sent.id, &download_dir)
        .await
        .expect("save again");
    assert_eq!(
        Path::new(&second.path)
            .file_name()
            .and_then(|name| name.to_str()),
        Some("отчёт (1).pdf")
    );
    assert_eq!(
        files_in(&download_dir).len(),
        2,
        "the original file must stay untouched"
    );
}
