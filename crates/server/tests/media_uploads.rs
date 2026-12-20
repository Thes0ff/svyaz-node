//! Resumable chunked media uploads and HTTP range reads.
//!
//! The relay never parses the encrypted container: it only verifies that every
//! frame matches `X-Chunk-Blake3`, assembles the declared bytes and serves them
//! back with `Accept-Ranges`. These tests pin the resume contract (an
//! interrupted upload keeps its already-stored frames), the ownership check
//! (another account cannot touch the session) and the exact byte slices of
//! `Range` responses.

#[path = "common/e2e.rs"]
mod e2e;
use messeger_server::api::default_test_config;
use messeger_server::db::{Db, MediaUploadRow};
use messeger_server::spawn_test_server;
use messeger_shared::{
    now_ms, ChatDto, CreateChatRequest, LoginResponse, MediaKind, MediaUploadInitRequest,
    MediaUploadInitResponse, MediaUploadStatus, MessageDto, RegisterRequest, MEDIA_UPLOAD_TTL_MS,
};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

const PASSWORD: &str = "password-123";

fn client() -> reqwest::Client {
    reqwest::Client::builder().build().expect("client")
}

async fn register(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    device: &str,
) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: Some(format!("{device}-key")),
            invite_code: None,
            device_name: Some(device.to_string()),
            device_id: Some(device.to_string()),
        })
        .send()
        .await
        .expect("register request");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("register json")
}

async fn direct_chat(client: &reqwest::Client, base: &str, token: &str, peer: &str) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(token)
        .json(&CreateChatRequest {
            peer_username: peer.to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create chat request");
    assert!(resp.status().is_success(), "create chat: {}", resp.status());
    resp.json().await.expect("chat json")
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

async fn init_upload(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    message_id: &str,
    container: &[u8],
    chunk_count: u32,
) -> MediaUploadInitResponse {
    let resp = client
        .post(format!("{base}/api/media/uploads/init"))
        .bearer_auth(token)
        .json(&MediaUploadInitRequest {
            message_id: message_id.to_string(),
            chat_id: chat_id.to_string(),
            kind: MediaKind::File,
            mime: "application/octet-stream".to_string(),
            width: None,
            height: None,
            duration_ms: None,
            size_bytes: container.len() as i64,
            chunk_count,
            sha256: Some(sha256_hex(container)),
            blake3: Some(blake3_hex(container)),
            e2e: Some(e2e::media_envelope(chat_id)),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        })
        .send()
        .await
        .expect("init request");
    assert!(resp.status().is_success(), "init: {}", resp.status());
    resp.json().await.expect("init json")
}

async fn upload_status(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    upload_id: &str,
) -> MediaUploadStatus {
    let resp = client
        .get(format!("{base}/api/media/uploads/{upload_id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("status request");
    assert!(resp.status().is_success(), "status: {}", resp.status());
    resp.json().await.expect("status json")
}

async fn put_chunk(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    upload_id: &str,
    index: u32,
    body: &[u8],
) -> reqwest::Response {
    client
        .put(format!(
            "{base}/api/media/uploads/{upload_id}/chunks/{index}"
        ))
        .bearer_auth(token)
        .header("X-Chunk-Blake3", blake3_hex(body))
        .body(body.to_vec())
        .send()
        .await
        .expect("chunk request")
}

#[tokio::test]
async fn interrupted_upload_resumes_and_serves_exact_ranges() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = client();

    let alice = register(&http, &base, "alice", "pc").await;
    let bob = register(&http, &base, "bob", "phone").await;
    let chat = direct_chat(&http, &base, &alice.token, "bob").await;

    // Opaque “ciphertext”: the relay must not care about the format.
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let chunks: Vec<Vec<u8>> = payload.chunks(100_000).map(|c| c.to_vec()).collect();
    assert_eq!(chunks.len(), 3);
    let message_id = uuid::Uuid::new_v4().to_string();

    let init = init_upload(
        &http,
        &base,
        &alice.token,
        &chat.id,
        &message_id,
        &payload,
        chunks.len() as u32,
    )
    .await;
    assert_eq!(init.chunk_count, 3);
    let upload_id = init.upload_id.clone();

    // First frame only, then “crash”.
    let resp = put_chunk(&http, &base, &alice.token, &upload_id, 0, &chunks[0]).await;
    assert!(resp.status().is_success(), "chunk 0: {}", resp.status());
    let status = upload_status(&http, &base, &alice.token, &upload_id).await;
    assert_eq!(status.chunks, vec![0]);
    assert_eq!(status.received_bytes, chunks[0].len() as i64);

    // A matching session must not bypass envelope validation on retry.
    let invalid = http
        .post(format!("{base}/api/media/uploads/init"))
        .bearer_auth(&alice.token)
        .json(&serde_json::json!({
            "message_id": message_id, "chat_id": chat.id, "kind": "file",
            "mime": "application/octet-stream", "size_bytes": payload.len(),
            "chunk_count": chunks.len(), "e2e": "{}"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    // A retry of `init` for the same message returns the same session.
    let again = init_upload(
        &http,
        &base,
        &alice.token,
        &chat.id,
        &message_id,
        &payload,
        chunks.len() as u32,
    )
    .await;
    assert_eq!(again.upload_id, upload_id);
    let status = upload_status(&http, &base, &alice.token, &upload_id).await;
    assert_eq!(status.chunks, vec![0]);

    // A corrupted frame is rejected without poisoning the session.
    let broken = http
        .put(format!("{base}/api/media/uploads/{upload_id}/chunks/1"))
        .bearer_auth(&alice.token)
        .header("X-Chunk-Blake3", "0".repeat(64))
        .body(chunks[1].clone())
        .send()
        .await
        .expect("bad chunk request");
    assert_eq!(broken.status(), StatusCode::BAD_REQUEST);
    let status = upload_status(&http, &base, &alice.token, &upload_id).await;
    assert_eq!(status.chunks, vec![0]);

    // Another account cannot see or write the session.
    let foreign = http
        .get(format!("{base}/api/media/uploads/{upload_id}"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("foreign status");
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    let foreign_put = put_chunk(&http, &base, &bob.token, &upload_id, 1, &chunks[1]).await;
    assert_eq!(foreign_put.status(), StatusCode::NOT_FOUND);

    // Resume: send the frames that are still missing, then complete.
    for index in 1..chunks.len() as u32 {
        let resp = put_chunk(
            &http,
            &base,
            &alice.token,
            &upload_id,
            index,
            &chunks[index as usize],
        )
        .await;
        assert!(
            resp.status().is_success(),
            "chunk {index}: {}",
            resp.status()
        );
    }
    let status = upload_status(&http, &base, &alice.token, &upload_id).await;
    assert_eq!(status.chunks, vec![0, 1, 2]);
    assert!(status.received_bytes > 0);

    let resp = http
        .post(format!("{base}/api/media/uploads/{upload_id}/complete"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("complete request");
    assert!(resp.status().is_success(), "complete: {}", resp.status());
    let message: MessageDto = resp.json().await.expect("message json");
    let media = message.media.expect("media info");
    assert_eq!(media.size_bytes, payload.len() as i64);

    // Full download is byte-identical and advertises range support.
    let full = http
        .get(format!("{base}/api/media/{}", media.media_id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("download");
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(full.headers()["accept-ranges"], "bytes");
    assert_eq!(full.headers()["x-media-blake3"], blake3_hex(&payload));
    assert_eq!(
        full.bytes().await.expect("body").as_ref(),
        payload.as_slice()
    );

    // `bytes=100-199` is exactly 100 bytes at the requested offset.
    let ranged = http
        .get(format!("{base}/api/media/{}", media.media_id))
        .bearer_auth(&alice.token)
        .header("Range", "bytes=100-199")
        .send()
        .await
        .expect("ranged download");
    assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        ranged.headers()["content-range"],
        format!("bytes 100-199/{}", payload.len())
    );
    assert_eq!(ranged.headers()["content-length"], "100");
    assert_eq!(
        ranged.bytes().await.expect("range body").as_ref(),
        &payload[100..200]
    );

    // An open-ended suffix range works too.
    let tail = http
        .get(format!("{base}/api/media/{}", media.media_id))
        .bearer_auth(&alice.token)
        .header("Range", "bytes=299990-")
        .send()
        .await
        .expect("tail download");
    assert_eq!(tail.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        tail.headers()["content-range"],
        format!("bytes 299990-299999/{}", payload.len())
    );
    assert_eq!(
        tail.bytes().await.expect("tail body").as_ref(),
        &payload[299_990..]
    );

    // Beyond the end is 416 with the total size, not a silent full body.
    let miss = http
        .get(format!("{base}/api/media/{}", media.media_id))
        .bearer_auth(&alice.token)
        .header("Range", "bytes=999999-")
        .send()
        .await
        .expect("unsatisfiable download");
    assert_eq!(miss.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        miss.headers()["content-range"],
        format!("bytes */{}", payload.len())
    );

    // Completing twice is idempotent: same message, no new blob.
    let resp = http
        .post(format!("{base}/api/media/uploads/{upload_id}/complete"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("complete again");
    let again: MessageDto = resp.json().await.expect("message json");
    assert_eq!(again.id, message.id);
}

#[tokio::test]
async fn expired_upload_sessions_are_collected() {
    let dir = tempfile::tempdir().expect("dir");
    let db = Db::open(dir.path().join("server.db")).expect("db");
    let now = now_ms();
    let old = MediaUploadRow {
        upload_id: "upload-old".into(),
        user_id: "user-1".into(),
        session_id: Some("session-1".into()),
        device_id: Some("device-1".into()),
        message_id: "message-old".into(),
        chat_id: "chat-1".into(),
        kind: MediaKind::File,
        mime: "application/octet-stream".into(),
        width: None,
        height: None,
        duration_ms: None,
        size_bytes: 1024,
        chunk_count: 2,
        sha256: None,
        blake3: None,
        e2e_envelope: None,
        reply_to_message_id: None,
        thread_root_id: None,
        preview_media_id: None,
        created_at: now - MEDIA_UPLOAD_TTL_MS - 1000,
        expires_at: now - 1000,
        completed_media_id: None,
    };
    db.create_media_upload(&old).expect("create upload");
    let fresh = MediaUploadRow {
        upload_id: "upload-fresh".into(),
        message_id: "message-fresh".into(),
        created_at: now,
        expires_at: now + MEDIA_UPLOAD_TTL_MS,
        ..old
    };
    db.create_media_upload(&fresh).expect("create fresh upload");
    let expired = db.expired_media_uploads(now).expect("expired");
    assert!(expired.contains(&"upload-old".to_string()));
    assert!(!expired.contains(&"upload-fresh".to_string()));
}
