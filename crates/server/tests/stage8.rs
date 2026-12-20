//! Stage 8.4: self-hosted update channel and protocol compatibility.
//!
//! The release channel is driven through the real HTTP router, and the
//! compatibility cases assert that frames/DTOs from a newer peer never break a
//! running client.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ClientEvent, LoginResponse, MessageKind, RegisterRequest, ReleaseInfo, ServerEvent,
    ServerInfoResponse, PROTOCOL_VERSION,
};
use reqwest::multipart::{Form, Part};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use std::time::Duration;
#[path = "common/ws.rs"]
mod ws;
use tokio_tungstenite::tungstenite::Message;

const PASSWORD: &str = "password-123";

async fn register_admin(client: &reqwest::Client, base: &str) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: "admin".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: None,
        })
        .send()
        .await
        .expect("register");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("login json")
}

fn release_form(payload: Vec<u8>) -> Form {
    let part = Part::bytes(payload)
        .file_name("messeger-setup.exe")
        .mime_str("application/octet-stream")
        .expect("part mime");
    Form::new()
        .text("platform", "windows")
        .text("version", "0.9.4")
        .text("notes", "stage 8")
        .text("filename", "messeger-setup.exe")
        .part("file", part)
}

#[tokio::test]
async fn admin_publishes_binary_and_clients_download_it() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let admin = register_admin(&client, &base).await;

    // Several megabytes exercise the streamed multipart path, not a tiny JSON
    // body: the server writes chunks to a temp file while hashing.
    let payload: Vec<u8> = (0..5 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let expected_sha = hex::encode(Sha256::digest(&payload));
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(&admin.token)
        .multipart(release_form(payload.clone()))
        .send()
        .await
        .expect("upload release");
    assert!(resp.status().is_success(), "upload: {}", resp.status());
    let release: ReleaseInfo = resp.json().await.expect("release json");
    assert_eq!(release.version, "0.9.4");
    assert_eq!(release.size, payload.len() as u64);
    assert_eq!(release.sha256, expected_sha);
    assert!(release.testflight_url.is_none());

    // Latest is public and filters by platform.
    let resp = client
        .get(format!("{base}/api/releases/latest?platform=windows"))
        .send()
        .await
        .expect("latest");
    let latest: Option<ReleaseInfo> = resp.json().await.expect("latest json");
    assert_eq!(latest.expect("some release").filename, "messeger-setup.exe");

    let resp = client
        .get(format!("{base}/api/releases/latest?platform=android"))
        .send()
        .await
        .expect("latest android");
    let none: Option<ReleaseInfo> = resp.json().await.expect("none json");
    assert!(none.is_none());

    // Download returns the exact bytes.
    let resp = client
        .get(format!("{base}/api/releases/download/messeger-setup.exe"))
        .send()
        .await
        .expect("download");
    assert!(resp.status().is_success());
    assert_eq!(
        resp.bytes().await.expect("bytes").as_ref(),
        payload.as_slice()
    );

    // Non-admin cannot publish. Keep this body small: the server rejects at
    // auth before reading a streamed file, and an early close aborts a large
    // in-flight upload at the client.
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth("not-a-token")
        .multipart(release_form(b"not-authorised".to_vec()))
        .send()
        .await
        .expect("anon upload");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn release_download_rejects_path_traversal() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    for evil in [
        "../server.db",
        "..%2Fserver.db",
        "sub/dir/app.exe",
        ".hidden",
        "bad name.exe",
    ] {
        let encoded = evil.replace('/', "%2F");
        let resp = client
            .get(format!("{base}/api/releases/download/{encoded}"))
            .send()
            .await
            .expect("traversal request");
        assert!(
            resp.status() == StatusCode::BAD_REQUEST || resp.status() == StatusCode::NOT_FOUND,
            "{evil} must not be served, got {}",
            resp.status()
        );
    }
}

#[tokio::test]
async fn unknown_kinds_and_events_do_not_break_a_socket() {
    // Unknown message kind from a newer peer: kept as an opaque row.
    let message: messeger_shared::MessageDto = serde_json::from_value(serde_json::json!({
        "id": "m1",
        "chat_id": "c1",
        "sender_id": "u1",
        "seq": 1,
        "kind": "poll",
        "created_at": 1
    }))
    .expect("unknown kind must deserialize");
    assert_eq!(message.kind, MessageKind::Unknown);

    // Unknown server event from a newer server: mapped to `Unknown` and
    // ignored, instead of breaking the socket loop.
    let event = ServerEvent::from_json(r#"{"type":"brand_new_feature","data":{"anything":true}}"#);
    assert!(matches!(event, ServerEvent::Unknown));

    // And the real server socket survives an event it does not know.
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let user = register_admin(&client, &base).await;

    let mut socket = ws::connect(&base, &user.token, true).await;
    socket
        .send(Message::Text(
            "{\"type\":\"brand_new_feature\",\"data\":{\"x\":1}}".to_string(),
        ))
        .await
        .expect("send unknown event");
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientEvent::Ping).expect("ping json"),
        ))
        .await
        .expect("send ping");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "server closed the socket after an unknown event"
        );
        let frame = tokio::time::timeout(left, socket.next())
            .await
            .expect("wait frame")
            .expect("socket closed")
            .expect("frame error");
        if let Message::Text(text) = frame {
            if matches!(
                serde_json::from_str::<ServerEvent>(&text).expect("event json"),
                ServerEvent::Pong
            ) {
                return;
            }
        }
    }
}

#[tokio::test]
async fn server_info_exposes_protocol_and_flags_unsupported_clients() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("{base}/api/server-info"))
        .send()
        .await
        .expect("server info");
    let info: ServerInfoResponse = resp.json().await.expect("info json");
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.ws_auth.as_deref(), Some("first_frame"));
    assert_eq!(info.min_client_version.as_deref(), Some("0.6.9"));
    let health: serde_json::Value = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ws_auth"], "first_frame");
    assert_eq!(health["min_client_version"], "0.6.9");
    assert!(info.client_is_supported(PROTOCOL_VERSION));

    // A server that moved on to v99 must be detected, not crash the client.
    let future = ServerInfoResponse {
        invite_required: false,
        bootstrap_open: false,
        turn_configured: false,
        version: "9.9.9".to_string(),
        protocol_version: 99,
        min_protocol_version: 99,
        ws_auth: None,
        min_client_version: None,
    };
    assert!(!future.client_is_supported(PROTOCOL_VERSION));
}
