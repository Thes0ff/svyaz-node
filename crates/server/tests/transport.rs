//! The whole HTTP surface served over the obfuscated QUIC transport.
//!
//! `spawn_test_server` opens both front doors: the ordinary TCP listener and,
//! when `dpi_udp_listen` is set, an obfuscated UDP/QUIC listener. These tests
//! drive the QUIC one exactly like a client would: `/api/transport` discovery,
//! `GET /api/health`, a chunked media upload with a `Range` read and the `/ws`
//! upgrade. A peer with the wrong transport key gets no handshake at all.

#[path = "common/e2e.rs"]
mod e2e;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::Bytes;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, CreateChatRequest, LoginResponse, MediaKind, MediaUploadInitRequest,
    MediaUploadInitResponse, MessageDto, RegisterRequest, ServerEvent, TransportInfo,
};
use messeger_transport::{
    client_config, client_endpoint, connect, parse_fingerprint_hex, parse_key_hex,
    ObfuscatedUdpSocket, QuicBiStream, QuicHttpClient,
};
use sha2::{Digest, Sha256};

const PASSWORD: &str = "password-123";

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

async fn create_direct(client: &reqwest::Client, base: &str, token: &str, peer: &str) -> ChatDto {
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

async fn discovered_info(base: &str) -> TransportInfo {
    let info: TransportInfo = reqwest::get(format!("{base}/api/transport"))
        .await
        .expect("transport request")
        .json()
        .await
        .expect("transport json");
    assert!(info.enabled, "test server must expose the QUIC listener");
    info
}

/// Dial the discovered endpoint with the advertised PSK and pinned certificate.
async fn dial(info: &TransportInfo) -> quinn::Connection {
    let key = parse_key_hex(info.key_hex.as_deref().expect("key_hex")).expect("valid key");
    let pin = parse_fingerprint_hex(info.cert_blake3.as_deref().expect("pin")).expect("valid pin");
    let socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), key)
        .await
        .expect("bind client UDP");
    let endpoint = client_endpoint(socket).expect("client endpoint");
    let addr = format!(
        "{}:{}",
        info.host.as_deref().expect("host"),
        info.udp_port.expect("udp port")
    )
    .parse()
    .expect("udp addr");
    let config = client_config(pin).expect("client config");
    tokio::time::timeout(Duration::from_secs(5), connect(&endpoint, &config, addr))
        .await
        .expect("handshake timeout")
        .expect("handshake")
}

async fn send(
    client: &QuicHttpClient,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    range: Option<&str>,
    body: Vec<u8>,
) -> (u16, hyper::HeaderMap, Bytes) {
    let mut builder = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1");
    if let Some(token) = bearer {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(range) = range {
        builder = builder.header("range", range);
    }
    if !body.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder.body(Full::new(Bytes::from(body))).expect("request");
    let (status, headers, body) = client.request_bytes(request).await.expect("quic request");
    (status.as_u16(), headers, body)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

#[tokio::test]
async fn health_transport_media_and_ws_all_work_over_obfuscated_quic() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.dpi_udp_listen = Some("127.0.0.1:0".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let info = discovered_info(&base).await;
    assert_eq!(info.protocol.as_deref(), Some("svyaz-quic-v1"));
    assert_eq!(info.key_hex.as_deref().map(str::len), Some(64));
    assert_eq!(info.cert_blake3.as_deref().map(str::len), Some(64));
    assert!(info.udp_port.is_some());
    assert_eq!(info.host.as_deref(), Some("127.0.0.1"));

    let connection = dial(&info).await;
    let quic = QuicHttpClient::new(connection.clone());

    // Plain REST.
    let (status, _headers, body) = send(&quic, "GET", "/api/health", None, None, Vec::new()).await;
    assert_eq!(status, 200);
    let health: serde_json::Value = serde_json::from_slice(&body).expect("health json");
    assert_eq!(health["ok"], true);

    // A real chunked upload and a byte-range read, with request bodies and
    // headers crossing the QUIC stream unchanged.
    let alice = register(&http, &base, "alice", "alice-pc").await;
    let _bob = register(&http, &base, "bob", "bob-phone").await;
    let chat = create_direct(&http, &base, &alice.token, "bob").await;
    let container = b"SVYZCH01-fake-container-for-quic-range-test".to_vec();
    let init = MediaUploadInitRequest {
        message_id: "quic-media-1".to_string(),
        chat_id: chat.id.clone(),
        kind: MediaKind::File,
        mime: "application/octet-stream".to_string(),
        width: None,
        height: None,
        duration_ms: None,
        size_bytes: container.len() as i64,
        chunk_count: 1,
        sha256: Some(sha256_hex(&container)),
        blake3: Some(blake3_hex(&container)),
        e2e: Some(e2e::media_envelope(&chat.id)),
        reply_to_message_id: None,
        thread_root_id: None,
        preview_media_id: None,
    };
    let (status, _headers, body) = send(
        &quic,
        "POST",
        "/api/media/uploads/init",
        Some(&alice.token),
        None,
        serde_json::to_vec(&init).unwrap(),
    )
    .await;
    assert_eq!(status, 200, "init: {}", String::from_utf8_lossy(&body));
    let init: MediaUploadInitResponse = serde_json::from_slice(&body).expect("init json");

    let chunk_path = format!("/api/media/uploads/{}/chunks/0", init.upload_id);
    let builder = hyper::Request::builder()
        .method("PUT")
        .uri(&chunk_path)
        .header("host", "127.0.0.1")
        .header("authorization", format!("Bearer {}", alice.token))
        .header("x-chunk-blake3", blake3_hex(&container));
    let request = builder
        .body(Full::new(Bytes::from(container.clone())))
        .expect("chunk request");
    let (status, _headers, body) = quic.request_bytes(request).await.expect("chunk");
    assert_eq!(
        status.as_u16(),
        200,
        "chunk: {}",
        String::from_utf8_lossy(&body)
    );

    let (status, _headers, body) = send(
        &quic,
        "POST",
        &format!("/api/media/uploads/{}/complete", init.upload_id),
        Some(&alice.token),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, 200, "complete: {}", String::from_utf8_lossy(&body));
    let message: MessageDto = serde_json::from_slice(&body).expect("message json");
    let media_id = message.media.as_ref().expect("media info").media_id.clone();

    let (status, headers, body) = send(
        &quic,
        "GET",
        &format!("/api/media/{media_id}"),
        Some(&alice.token),
        Some("bytes=2-6"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, 206, "range: {}", String::from_utf8_lossy(&body));
    assert_eq!(&body[..], &container[2..=6]);
    assert_eq!(
        headers
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        Some(format!("bytes 2-6/{}", container.len()))
    );

    // WebSocket upgrade over a separate bidirectional stream.
    let (send_stream, recv_stream) = connection.open_bi().await.expect("open ws stream");
    let stream = QuicBiStream::new(send_stream, recv_stream);
    let url = format!("ws://127.0.0.1:{}/ws", info.udp_port.unwrap());
    let (mut socket, _response) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::client_async(url, stream),
    )
    .await
    .expect("ws handshake timeout")
    .expect("ws handshake");
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(format!(
            "Bearer {}",
            alice.token
        )))
        .await
        .unwrap();

    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let frame = socket.next().await.expect("ws frame").expect("ws ok");
            if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
                return serde_json::from_str::<ServerEvent>(text.as_str()).expect("event");
            }
        }
    })
    .await
    .expect("ready timeout");
    assert!(matches!(ready, ServerEvent::Ready { .. }), "got {ready:?}");
    let _ = socket
        .send(tokio_tungstenite::tungstenite::Message::Close(None))
        .await;
}

#[tokio::test]
async fn a_wrong_transport_key_gets_no_handshake() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.dpi_udp_listen = Some("127.0.0.1:0".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");

    let info = discovered_info(&base).await;
    let pin = parse_fingerprint_hex(info.cert_blake3.as_deref().expect("pin")).expect("pin");
    let socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), [0x5Au8; 32])
        .await
        .expect("bind");
    let endpoint = client_endpoint(socket).expect("endpoint");
    let udp_addr = format!("127.0.0.1:{}", info.udp_port.expect("port"))
        .parse()
        .expect("addr");
    let config = client_config(pin).expect("config");

    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        connect(&endpoint, &config, udp_addr),
    )
    .await;
    match outcome {
        Err(_) => {}
        Ok(Err(_)) => {}
        Ok(Ok(_)) => panic!("a peer with the wrong PSK must not complete a handshake"),
    }

    // The TCP front door is unaffected.
    let health: serde_json::Value = reqwest::get(format!("{base}/api/health"))
        .await
        .expect("health request")
        .json()
        .await
        .expect("health json");
    assert_eq!(health["ok"], true);
}

#[tokio::test]
async fn transport_is_disabled_without_the_env_flag() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let info: TransportInfo = reqwest::get(format!("http://{addr}/api/transport"))
        .await
        .expect("transport request")
        .json()
        .await
        .expect("transport json");
    assert!(!info.enabled);
    assert!(info.key_hex.is_none());
    assert!(info.cert_blake3.is_none());
}
