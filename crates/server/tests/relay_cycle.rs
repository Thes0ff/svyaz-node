//! End-to-end relay cycle against a real axum server:
//!
//! Permanent media storage: `UPLOADED -> DELIVERED -> RETAINED`, a blob that
//! survives acknowledgements, plus the delivery bookkeeping the clients rely on.
//! Stage 2D replaced the “delete after the last ack” buffer with a store whose
//! lifetime follows the node retention policy.
//! offline path where media is only discovered when the recipient reconnects.

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, DeliveredResponse, LoginRequest, LoginResponse, MediaInfo, MessageDto,
    RegisterRequest, ServerEvent, UserDto, RELAY_TTL_SECS,
};
use reqwest::multipart::{Form, Part};
use reqwest::StatusCode;
use std::path::Path;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn login(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
    const PASSWORD: &str = "password-123";
    let reg = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: None,
        })
        .send()
        .await
        .expect("register request");
    if reg.status() == reqwest::StatusCode::CONFLICT {
        let resp = client
            .post(format!("{base}/api/auth/login"))
            .json(&LoginRequest {
                identity_pubkey: None,
                identity_bind_timestamp: None,
                identity_bind_signature: None,
                username: username.to_string(),
                password: PASSWORD.to_string(),
                public_key: None,
                device_name: Some("test".to_string()),
                device_id: None,
                no_device: false,
            })
            .send()
            .await
            .expect("login request");
        assert!(resp.status().is_success(), "login {} failed", username);
        return resp.json().await.expect("login json");
    }
    assert!(reg.status().is_success(), "register {} failed", username);
    reg.json().await.expect("register json")
}

async fn create_chat(client: &reqwest::Client, base: &str, token: &str, peer: &str) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(token)
        .json(&messeger_shared::CreateChatRequest {
            peer_username: peer.to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create chat request");
    assert!(resp.status().is_success(), "create chat failed");
    resp.json().await.expect("chat json")
}

async fn connect_ws(base: &str, token: &str) -> Ws {
    let url = format!(
        "{}/ws?token={}",
        base.replacen("http://", "ws://", 1),
        token
    );
    let (socket, _) = connect_async(url).await.expect("ws connect");
    socket
}

async fn next_event(socket: &mut Ws) -> ServerEvent {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("timed out waiting for ws event")
            .expect("ws stream closed")
            .expect("ws frame error");
        match frame {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str()).expect("server event json")
            }
            Message::Close(_) => panic!("server closed the ws connection"),
            _ => continue,
        }
    }
}

/// Wait for the `MediaAvailable` event (the preceding `NewMessage` is skipped).
async fn wait_media_available(socket: &mut Ws) -> MediaInfo {
    loop {
        match next_event(socket).await {
            ServerEvent::MediaAvailable { media, .. } => return media,
            ServerEvent::Error { code, message } => panic!("server error {code}: {message}"),
            _ => continue,
        }
    }
}

fn count_relay_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .count()
        })
        .unwrap_or(0)
}

async fn upload_media(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    message_id: &str,
    bytes: &[u8],
) -> MessageDto {
    let part = Part::bytes(bytes.to_vec())
        .file_name("photo.jpg")
        .mime_str("image/jpeg")
        .expect("mime");
    let form = Form::new()
        .text("chat_id", chat_id.to_string())
        .text("message_id", message_id.to_string())
        .text("kind", "photo")
        .text("mime", "image/jpeg")
        .text("width", "1280")
        .text("height", "853")
        .text("duration_ms", "0")
        .part("file", part);
    let resp = client
        .post(format!("{base}/api/media/upload"))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .expect("upload request");
    assert!(
        resp.status().is_success(),
        "upload failed: {}",
        resp.status()
    );
    resp.json().await.expect("upload json")
}

async fn download(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    media_id: &str,
) -> reqwest::Response {
    client
        .get(format!("{base}/api/media/{media_id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("download request")
}

async fn ack(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    media_id: &str,
) -> DeliveredResponse {
    let resp = client
        .post(format!("{base}/api/media/{media_id}/delivered"))
        .bearer_auth(token)
        .send()
        .await
        .expect("ack request");
    assert!(resp.status().is_success(), "ack failed: {}", resp.status());
    resp.json().await.expect("ack json")
}

#[tokio::test]
async fn upload_deliver_delete_full_cycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    let (addr, _server) = spawn_test_server(config.clone())
        .await
        .expect("spawn test server");
    let base = format!("http://{addr}");
    let relay_dir = dir.path().join("blobs");
    let client = reqwest::Client::new();

    let alice: LoginResponse = login(&client, &base, "alice").await;
    let bob: LoginResponse = login(&client, &base, "bob").await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;

    // Bob is online before Alice sends: he gets both NewMessage and MediaAvailable.
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    match next_event(&mut bob_ws).await {
        ServerEvent::Ready { protocol, .. } => {
            assert_eq!(protocol, messeger_shared::PROTOCOL_VERSION)
        }
        other => panic!("expected ready, got {other:?}"),
    }

    let payload = b"this-is-a-fake-jpeg-payload".to_vec();
    let message_id = "itest-message-1";
    let message = upload_media(&client, &base, &alice.token, &chat.id, message_id, &payload).await;
    let media = message.media.expect("server assigned media metadata");
    assert_eq!(media.size_bytes, payload.len() as i64);
    assert_eq!(media.kind, messeger_shared::MediaKind::Photo);

    // The permanent store physically holds the blob.
    assert_eq!(count_relay_files(&relay_dir), 1);

    let announced = wait_media_available(&mut bob_ws).await;
    assert_eq!(announced.media_id, media.media_id);

    let resp = download(&client, &base, &bob.token, &media.media_id).await;
    assert!(resp.status().is_success(), "download failed");
    let downloaded = resp.bytes().await.expect("bytes").to_vec();
    assert_eq!(downloaded, payload, "relay returned different bytes");

    let done = ack(&client, &base, &bob.token, &media.media_id).await;
    assert_eq!(done.remaining, 0);
    assert!(
        !done.deleted,
        "delivery no longer deletes: retention policy owns the blob"
    );

    // Still downloadable, still on disk.
    let after = download(&client, &base, &bob.token, &media.media_id).await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(after.bytes().await.unwrap().to_vec(), payload);
    assert_eq!(
        count_relay_files(&relay_dir),
        1,
        "blob stays until the retention policy removes it"
    );
}

#[tokio::test]
async fn offline_recipient_gets_pending_media_on_reconnect() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.ttl_secs = RELAY_TTL_SECS;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let relay_dir = dir.path().join("blobs");
    let client = reqwest::Client::new();

    let alice: LoginResponse = login(&client, &base, "alice").await;
    let bob: LoginResponse = login(&client, &base, "bob").await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;

    // Bob is offline while the upload happens.
    let message = upload_media(
        &client,
        &base,
        &alice.token,
        &chat.id,
        "itest-offline-1",
        b"offline-payload",
    )
    .await;
    let media = message.media.expect("media metadata");
    assert_eq!(count_relay_files(&relay_dir), 1);

    // On reconnect the server tells Bob what he still owes an ack for.
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let pending = loop {
        match next_event(&mut bob_ws).await {
            ServerEvent::PendingMedia { items } => break items,
            _ => continue,
        }
    };
    assert_eq!(pending.len(), 1, "one pending blob expected");
    let item = &pending[0];
    assert_eq!(item.media.media_id, media.media_id);
    assert_eq!(item.chat_id, chat.id);

    let resp = download(&client, &base, &bob.token, &media.media_id).await;
    assert!(resp.status().is_success());
    assert_eq!(resp.bytes().await.unwrap().to_vec(), b"offline-payload");

    let done = ack(&client, &base, &bob.token, &media.media_id).await;
    assert!(!done.deleted);
    assert_eq!(count_relay_files(&relay_dir), 1);
    let again = download(&client, &base, &bob.token, &media.media_id).await;
    assert!(again.status().is_success(), "blob remains after the ack");

    let _: UserDto = alice.user; // token/user shape sanity check
}

#[tokio::test]
async fn cors_allows_tauri_webview_origin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Preflight exactly as sent by the WebView2 page served from http://tauri.localhost.
    let resp = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/media/upload"))
        .header("Origin", "http://tauri.localhost")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "authorization,content-type",
        )
        .header("Access-Control-Request-Private-Network", "true")
        .send()
        .await
        .expect("preflight");
    assert!(resp.status().is_success(), "preflight status");
    assert_eq!(
        resp.headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://tauri.localhost"),
        "custom-protocol origin must be allowed"
    );
    let allowed_headers = resp
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    assert!(allowed_headers.contains("authorization"));
    assert!(allowed_headers.contains("content-type"));
    assert_eq!(
        resp.headers()
            .get("access-control-allow-private-network")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );

    // An unknown website must not receive an allow-origin header.
    let evil = client
        .request(reqwest::Method::OPTIONS, format!("{base}/api/auth/login"))
        .header("Origin", "https://evil.example")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .expect("evil preflight");
    assert!(evil.headers().get("access-control-allow-origin").is_none());
}
