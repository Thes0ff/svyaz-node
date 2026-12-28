//! Stage 2D: encrypted previews, local cache repair and server retention.
//!
//! The relay keeps opaque bytes under a retention policy and returns `410 Gone`
//! once a blob is retired. These tests pin the client side of that contract:
//!
//! * a sent photo carries a separate encrypted ≈320 px preview;
//! * the preview survives `clear_cache` and can be fetched again after the local
//!   thumbnail file was wiped;
//! * refetching an evicted original restores the plaintext;
//! * real server-side removal flips the message to `expired` while the preview
//!   stays readable, so the UI never shows «срок хранения истёк» for a local
//!   cache miss alone.

use messeger_client_core::{Engine, EngineConfig, MediaPayload, MessageView};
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

/// A noisy 800×600 JPEG that survives the sanitizer and is clearly bigger than
/// the generated thumbnail.
fn photo_fixture() -> Vec<u8> {
    let mut img = image::RgbImage::new(800, 600);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([
            (x % 256) as u8,
            (y % 256) as u8,
            ((x * 7 + y * 13) % 256) as u8,
        ]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .expect("encode fixture jpeg");
    out.into_inner()
}

fn decoded(payload: &MediaPayload) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(payload.data_b64.as_deref().expect("base64 payload"))
        .expect("base64 decode")
}

fn preview_files(engine: &Engine) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(engine.cache().media_dir().join("previews"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_file())
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

async fn wait_until<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("condition was not met in time");
}

#[tokio::test]
async fn album_survives_e2e_delivery_but_not_individual_forwarding() {
    let server = tempfile::tempdir().unwrap();
    let (addr, _handle) = spawn_test_server(default_test_config(server.path()))
        .await
        .unwrap();
    let alice_dir = tempfile::tempdir().unwrap();
    let bob_dir = tempfile::tempdir().unwrap();
    let alice = engine(alice_dir.path(), "alice", format!("http://{addr}"));
    let bob = engine(bob_dir.path(), "bob", format!("http://{addr}"));
    alice
        .register("alice", "password-123", None, None)
        .await
        .unwrap();
    bob.register("bob", "password-123", None, None)
        .await
        .unwrap();
    let chat = alice.create_chat("bob").await.unwrap();
    bob.sync_all().await.unwrap();
    bob.set_auto_download_max_bytes(0).unwrap();
    let quote = alice.send_text(&chat.id, "quote", None).await.unwrap();
    let mut ids = Vec::new();
    for first in [true, false] {
        let sent = alice
            .send_media_with_options(
                &chat.id,
                MediaKind::Photo,
                "photo.jpg".into(),
                "image/jpeg".into(),
                photo_fixture(),
                None,
                first.then_some("caption"),
                Some("album-1"),
                first.then_some(quote.id.as_str()),
            )
            .await
            .unwrap();
        assert_eq!(sent.album_id.as_deref(), Some("album-1"));
        ids.push(sent.id);
    }
    let forwarded = alice.forward_message(&ids[0], &chat.id).await.unwrap();
    assert_eq!(forwarded.album_id, None);
    bob.sync_all().await.unwrap();
    wait_until(|| async {
        let rows = bob.messages(&chat.id, 100).unwrap();
        ids.iter().all(|id| {
            rows.iter()
                .any(|m| &m.id == id && m.media_state == "deferred")
        })
    })
    .await;
    for (index, id) in ids.iter().enumerate() {
        let received = find(bob.messages(&chat.id, 100).unwrap(), id).unwrap();
        assert_eq!(received.album_id.as_deref(), Some("album-1"));
        assert_eq!(
            received.reply_to_message_id.as_deref(),
            (index == 0).then_some(quote.id.as_str())
        );
        assert_eq!(
            received.body.as_deref().unwrap_or_default(),
            if index == 0 { "caption" } else { "" }
        );
    }
}

#[tokio::test]
async fn photo_preview_survives_cache_loss_and_flags_real_server_deletion() {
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
    // Manual-only: the original stays deferred so the preview is the only copy.
    bob.set_auto_download_max_bytes(0).expect("threshold");

    let photo = alice
        .send_media(
            &chat.id,
            MediaKind::Photo,
            "photo.jpg".into(),
            "image/jpeg".into(),
            photo_fixture(),
            None,
            None,
        )
        .await
        .expect("send photo");

    // Alice caches her own thumbnail before the server assigns the media id.
    assert_eq!(alice.preview_payload(&photo.id).unwrap().status, "local");

    bob.sync_all().await.expect("bob sync photo");
    // The live socket and the history pull race to store the message; wait for
    // the deferred decision rather than sampling that in-between state.
    wait_until(|| async {
        find(bob.messages(&chat.id, 100).unwrap(), &photo.id)
            .map(|view| view.media_state == "deferred")
            .unwrap_or(false)
            && bob.preview_payload(&photo.id).unwrap().status == "local"
    })
    .await;
    let view = find(bob.messages(&chat.id, 100).unwrap(), &photo.id).expect("message on bob");
    assert_eq!(view.media_state, "deferred", "only the preview is fetched");

    // The preview arrived without the original: a small JPEG, not the full photo.
    let preview = bob.preview_payload(&photo.id).expect("preview payload");
    assert_eq!(
        preview.status, "local",
        "the preview is cached next to the debt"
    );
    let preview_bytes = decoded(&preview);
    assert_eq!(&preview_bytes[..2], &[0xFF, 0xD8], "preview is a JPEG");
    assert!(preview_bytes.len() < 60 * 1024, "thumbnail stays small");
    let original_len = alice
        .media_bytes(&photo.id)
        .expect("alice bytes")
        .expect("alice copy")
        .len();
    assert!(
        preview_bytes.len() < original_len,
        "preview {} must be smaller than the original {}",
        preview_bytes.len(),
        original_len
    );

    // A wiped preview file is repaired lazily from the server.
    for path in preview_files(&bob) {
        std::fs::remove_file(path).expect("drop local preview");
    }
    assert_eq!(bob.preview_payload(&photo.id).unwrap().status, "missing");
    let repaired = bob
        .download_media_preview(&photo.id)
        .await
        .expect("refetch preview");
    assert_eq!(repaired.status, "local");
    assert_eq!(
        decoded(&repaired),
        preview_bytes,
        "same thumbnail, verified"
    );

    // Clearing the media cache drops the original but keeps the thumbnail.
    bob.clear_cache().expect("clear cache");
    assert_eq!(
        bob.preview_payload(&photo.id).unwrap().status,
        "local",
        "cache cleanup must not throw the preview away"
    );
    assert_eq!(
        find(bob.messages(&chat.id, 100).unwrap(), &photo.id)
            .unwrap()
            .media_state,
        "deferred",
        "clearing the cache leaves an uncached original deferred"
    );

    // The original can be fetched again while the node still has it.
    let restored = bob
        .download_deferred_media(&photo.id)
        .await
        .expect("refetch original");
    assert_eq!(restored.status, "local");
    assert_eq!(
        decoded(&restored),
        alice.media_bytes(&photo.id).unwrap().unwrap(),
        "refetched ciphertext decrypts to the original photo"
    );

    // Real server-side retention: the node answers 410 and the card flips to
    // `expired` — not to a generic local miss.
    if let Ok(entries) = std::fs::read_dir(server_dir.path().join("blobs")) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    bob.clear_cache().expect("clear cache again");
    let gone = bob
        .download_deferred_media(&photo.id)
        .await
        .expect("download attempt is a status, not an error");
    assert_eq!(gone.status, "expired");
    let view = find(bob.messages(&chat.id, 100).unwrap(), &photo.id).unwrap();
    assert_eq!(view.media_state, "expired");
    assert_eq!(
        bob.preview_payload(&photo.id).unwrap().status,
        "local",
        "the preview still renders after the server removed the original"
    );

    // Keep the helper exercised under a real await point.
    wait_until(|| async { true }).await;
}
