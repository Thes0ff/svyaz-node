//! Resumable chunked uploads and local content-defined deduplication.
//!
//! The relay contract is covered in `crates/server/tests/media_uploads.rs`.
//! Here we pin the client side: an upload interrupted by a dead connection
//! survives a full client restart, resumes from the frames the relay already
//! holds (it does not re-send them), and identical large files share local
//! chunks instead of being written twice.

use base64::Engine as _;
use messeger_client_core::{Engine, EngineConfig, EngineEvent};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::MediaKind;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn engine(dir: &std::path::Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

/// Deterministic 2 MiB payload: several chunk boundaries, no compression for
/// `MediaKind::File`, so the relay really receives a multi-frame container.
/// A tiny xorshift keeps the bytes non-repeating: a uniform or periodic fill
/// would make FastCDC emit identical 1 MiB chunks and self-deduplicate.
fn big_file(size: usize) -> Vec<u8> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut out = Vec::with_capacity(size);
    for _ in 0..size {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push((x & 0xff) as u8);
    }
    out
}

/// A TCP relay that forwards to `target` until the client has sent `limit`
/// bytes, then closes every connection. Enough for the first frames, far less
/// than the whole container.
async fn limited_proxy(target: SocketAddr, limit: Arc<AtomicU64>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let addr = listener.local_addr().expect("proxy addr");
    let used = Arc::new(AtomicU64::new(0));
    tokio::spawn(async move {
        loop {
            let Ok((inbound, _)) = listener.accept().await else {
                break;
            };
            let used = used.clone();
            let limit = limit.load(Ordering::SeqCst);
            tokio::spawn(async move {
                if used.load(Ordering::SeqCst) >= limit {
                    let mut inbound = inbound;
                    let _ = inbound.shutdown().await;
                    return;
                }
                let Ok(outbound) = TcpStream::connect(target).await else {
                    return;
                };
                let (mut read_in, mut write_in) = inbound.into_split();
                let (mut read_out, mut write_out) = outbound.into_split();
                let counter = used.clone();
                let upload = tokio::spawn(async move {
                    let mut buf = vec![0u8; 32 * 1024];
                    loop {
                        let n = match read_in.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        let remaining = limit.saturating_sub(counter.load(Ordering::SeqCst));
                        if remaining == 0 {
                            break;
                        }
                        let take = n.min(remaining as usize);
                        if write_out.write_all(&buf[..take]).await.is_err() {
                            break;
                        }
                        counter.fetch_add(take as u64, Ordering::SeqCst);
                        if take < n {
                            break;
                        }
                    }
                    let _ = write_out.shutdown().await;
                });
                let _ = tokio::io::copy(&mut read_out, &mut write_in).await;
                let _ = write_in.shutdown().await;
                let _ = upload.await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn interrupted_upload_resumes_after_restart_without_reuploading() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let real_url = format!("http://{addr}");
    let limit = Arc::new(AtomicU64::new(1_300_000));
    let proxy = limited_proxy(addr, limit.clone()).await;

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", format!("http://{proxy}"));
    let bob = engine(bob_dir.path(), "bob", real_url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let chat = alice.create_chat("bob").await.expect("direct chat");
    alice.stop_ws();
    bob.stop_ws();
    drop(alice);

    let size = 2 * 1024 * 1024;
    let bytes = big_file(size);

    // Phase 1: the connection dies mid-container.
    let alice = engine(alice_dir.path(), "alice", format!("http://{proxy}"));
    alice.restore_session().await.expect("restore");
    let failed = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "report.bin".into(),
            "application/octet-stream".into(),
            bytes.clone(),
            None,
            None,
        )
        .await;
    assert!(
        failed.is_err(),
        "the limited proxy must interrupt the upload"
    );
    let pending = alice.pending_uploads().expect("pending uploads");
    let row = pending
        .iter()
        .find(|row| row.chat_id == chat.id)
        .expect("the interrupted upload stayed resumable");
    assert_eq!(row.state, "failed");
    assert!(row.upload_id.is_some(), "the relay session survived");
    let message_id = row.message_id.clone();
    let chunks_total = row.chunk_count;
    assert!(chunks_total > 1, "a 2 MiB file is split into frames");
    drop(alice);

    // Restore connectivity at the same pinned URL after the restart.
    limit.store(u64::MAX, Ordering::SeqCst);
    let alice = engine(alice_dir.path(), "alice", format!("http://{proxy}"));
    alice.restore_session().await.expect("restore again");
    let mut events = alice.subscribe();
    alice
        .resume_upload(&message_id)
        .await
        .expect("resume completes the upload");
    let mut all = Vec::new();
    while let Ok(event) = events.try_recv() {
        all.push(event);
    }
    let resumed_state = all.iter().find_map(|event| match event {
        EngineEvent::UploadProgress {
            chunks_done,
            chunks_total,
            bytes_sent,
            state,
            ..
        } if *state == "uploading" && *chunks_done > 0 => {
            Some((*chunks_done, *chunks_total, *bytes_sent))
        }
        _ => None,
    });
    let (done, total, sent) = resumed_state.expect("resume reported partial progress");
    assert!(
        done < total,
        "the relay already held {done} of {total} frames"
    );
    assert!(sent > 0, "resume counted the bytes already on the relay");

    let view = alice
        .messages(&chat.id, 100)
        .expect("messages")
        .into_iter()
        .find(|message| message.id == message_id)
        .expect("message row");
    assert_eq!(view.status, "sent");
    assert!(view.media_id.as_deref().is_some_and(|id| !id.is_empty()));
    assert!(alice.pending_uploads().expect("pending").is_empty());

    // The peer can fetch and decrypt the whole file.
    bob.sync_all().await.expect("bob sync");
    let payload = bob
        .download_deferred_media(&message_id)
        .await
        .expect("bob downloads");
    let data = base64::engine::general_purpose::STANDARD
        .decode(payload.data_b64.as_deref().expect("media bytes"))
        .expect("media base64");
    assert_eq!(data.len(), size);
    assert_eq!(data, bytes, "chunked container round-trips");
}

#[tokio::test]
async fn identical_large_files_are_deduplicated_locally() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("register");
    let chat = alice.create_saved_chat().await.expect("saved chat");
    alice.stop_ws();

    let size = 2 * 1024 * 1024;
    let bytes = big_file(size);
    let first = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "big.bin".into(),
            "application/octet-stream".into(),
            bytes.clone(),
            None,
            None,
        )
        .await
        .expect("first upload");
    let after_first = alice.storage_stats().expect("stats").saved_bytes;
    assert_eq!(after_first, 0, "nothing to deduplicate on the first copy");

    let second = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "copy.bin".into(),
            "application/octet-stream".into(),
            bytes.clone(),
            None,
            None,
        )
        .await
        .expect("second upload");
    assert_ne!(first.id, second.id);
    assert_ne!(
        first.media_id.clone(),
        second.media_id.clone(),
        "each send gets a fresh relay media id"
    );

    let saved = alice.storage_stats().expect("stats").saved_bytes;
    assert!(
        saved >= (size as u64) / 2,
        "identical chunks were written once (saved {saved} of {size})"
    );

    // Clearing the cache also wipes the chunk store, but the counter is monotonic.
    alice.clear_cache().expect("clear cache");
    let cleared = alice.storage_stats().expect("stats after clear");
    assert_eq!(cleared.saved_bytes, saved);
    assert_eq!(cleared.total_bytes, 0);
}
