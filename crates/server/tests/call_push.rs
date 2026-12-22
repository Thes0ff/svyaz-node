//! Out-of-band call and message delivery (FCM data messages + urgent Web Push
//! series). No real network: FCM is pointed at a local capture server through
//! `FcmConfig.test_endpoint`, and Web Push goes to a local mock push service.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::fcm::FcmConfig;
use messeger_server::spawn_test_server;
use messeger_server::webpush::sample_subscription_keys;
use messeger_shared::{
    CallKind, ChatDto, ClientEvent, CreateChatRequest, LoginResponse, PushTokenRequest,
    RegisterRequest, SendTextRequest, ServerEvent, WebPushSubscribeRequest,
};

#[path = "common/e2e.rs"]
mod e2e;
use reqwest::StatusCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";

#[derive(Debug, Clone)]
struct Captured {
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("captured json body")
    }
}

type Log = Arc<Mutex<Vec<Captured>>>;

/// Minimal HTTP server that records every request and answers `status`.
async fn capture_server(status: u16) -> (String, Log, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind capture server");
    let addr = listener.local_addr().expect("capture addr");
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let sink = sink.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                let (head_end, content_length) = loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while data.len() < head_end + content_length {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    data.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&data[..head_end]).to_string();
                let mut lines = head.lines();
                let path = lines
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let headers = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    .collect();
                sink.lock().unwrap().push(Captured {
                    path,
                    headers,
                    body: data[head_end..].to_vec(),
                });
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{{}}"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), log, handle)
}

async fn wait_for<F: Fn(&[Captured]) -> bool>(log: &Log, pred: F) -> Vec<Captured> {
    for _ in 0..100 {
        {
            let guard = log.lock().unwrap();
            if pred(&guard) {
                return guard.clone();
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let guard = log.lock().unwrap();
    panic!("condition not met; captured: {:?}", *guard);
}

fn fcm_types(log: &[Captured]) -> Vec<String> {
    log.iter()
        .filter_map(|c| {
            c.json()["message"]["data"]["type"]
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

async fn register(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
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
            public_key: Some(format!("{username}-key")),
            invite_code: None,
            device_name: Some(format!("{username}-device")),
            device_id: Some(format!("{username}-device-id")),
        })
        .send()
        .await
        .expect("register");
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
        .expect("create chat");
    assert!(resp.status().is_success(), "create chat: {}", resp.status());
    resp.json().await.expect("chat json")
}

#[path = "common/ws.rs"]
mod ws;

async fn connect_ws(base: &str, token: &str) -> Ws {
    ws::connect(base, token, false).await
}

async fn next_event(socket: &mut Ws) -> ServerEvent {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("timed out waiting for ws event")
            .expect("ws stream closed")
            .expect("ws frame error");
        if let Message::Text(text) = frame {
            return serde_json::from_str(text.as_str()).expect("server event json");
        }
    }
}

async fn expect_ready(socket: &mut Ws) {
    match next_event(socket).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }
}

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let text = serde_json::to_string(event).expect("encode");
    socket
        .send(Message::Text(text))
        .await
        .expect("send client event");
}

async fn start_call(socket: &mut Ws, chat_id: &str, invitee: &str, kind: CallKind) -> String {
    send_client(
        socket,
        &ClientEvent::StartCall {
            chat_id: chat_id.to_string(),
            kind,
            invitee_ids: vec![invitee.to_string()],
        },
    )
    .await;
    loop {
        if let ServerEvent::CallUpdated { call } = next_event(socket).await {
            return call.call_id;
        }
    }
}

fn token_body(platform: &str, token: &str) -> PushTokenRequest {
    PushTokenRequest {
        platform: platform.to_string(),
        token: token.to_string(),
        sandbox: false,
    }
}

fn prepare_push_env() {
    std::env::remove_var("MESSEGER_VAPID_DISABLE");
    std::env::set_var("MESSEGER_VAPID_ALLOW_HTTP", "1");
    std::env::set_var("MESSEGER_VAPID_TEST_LOOPBACK", "1");
}

#[tokio::test]
async fn fcm_is_accepted_as_android_and_bad_platforms_are_rejected() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let bob = register(&client, &base, "bob").await;

    for platform in ["fcm", "android"] {
        let resp = client
            .post(format!("{base}/api/devices/push-token"))
            .bearer_auth(&bob.token)
            .json(&token_body(platform, &format!("tok-{platform}")))
            .send()
            .await
            .expect("push token");
        assert!(resp.status().is_success(), "{platform}: {}", resp.status());
    }
    let db = messeger_server::db::Db::open(dir.path().join("server.db")).expect("db");
    let tokens = db.push_tokens_for_user(&bob.user.id).expect("tokens");
    assert_eq!(tokens.len(), 1, "one row per device");
    assert_eq!(tokens[0].platform, "android", "fcm is stored as android");
    assert_eq!(tokens[0].token, "tok-android");

    let bad = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&bob.token)
        .json(&token_body("symbian", "x"))
        .send()
        .await
        .expect("bad platform");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn call_and_message_reach_android_through_fcm_data_messages() {
    let (fcm_base, fcm_log, fcm_handle) = capture_server(200).await;
    let dir = tempfile::tempdir().expect("dir");
    let mut config = default_test_config(dir.path());
    config.call_ring_timeout_secs = 0;
    config.fcm = Some(FcmConfig {
        service_account_path: None,
        test_endpoint: Some(fcm_base),
    });
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let chat = direct_chat(&client, &base, &alice.token, "bob").await;
    let resp = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&bob.token)
        .json(&token_body("fcm", "bob-fcm-token"))
        .send()
        .await
        .expect("register token");
    assert!(resp.status().is_success());

    // Ordinary message: blind `message_new`, never the text.
    let sent = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            client_id: Some("m1".to_string()),
            chat_id: chat.id.clone(),
            body: String::new(),
            envelope: Some(e2e::encrypt_text_for_fixture(&chat.id, "секретный текст")),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send");
    assert!(sent.status().is_success(), "send: {}", sent.status());
    let captured = wait_for(&fcm_log, |l| fcm_types(l).contains(&"message_new".into())).await;
    let message = captured
        .iter()
        .find(|c| c.json()["message"]["data"]["type"] == "message_new")
        .expect("message_new");
    assert_eq!(message.path, "/v1/projects/test-project/messages:send");
    assert_eq!(message.header("authorization"), Some("Bearer test-token"));
    let body = message.json();
    assert_eq!(body["message"]["token"], "bob-fcm-token");
    assert_eq!(body["message"]["data"]["chat_id"], chat.id.as_str());
    assert_eq!(body["message"]["data"]["sender_name"], "alice");
    assert!(
        !String::from_utf8_lossy(&message.body).contains("секретный"),
        "message text must never reach FCM"
    );

    // Incoming call: data-only, HIGH priority, 45 s TTL, full lock-screen data.
    let mut alice_ws = connect_ws(&base, &alice.token).await;
    expect_ready(&mut alice_ws).await;
    let call_id = start_call(&mut alice_ws, &chat.id, &bob.user.id, CallKind::Video).await;
    let captured = wait_for(&fcm_log, |l| fcm_types(l).contains(&"call_incoming".into())).await;
    let incoming = captured
        .iter()
        .find(|c| c.json()["message"]["data"]["type"] == "call_incoming")
        .expect("call_incoming");
    let body = incoming.json();
    assert!(body["message"].get("notification").is_none(), "data-only");
    assert_eq!(body["message"]["android"]["priority"], "HIGH");
    assert_eq!(body["message"]["android"]["ttl"], "45s");
    let data = &body["message"]["data"];
    assert_eq!(data["call_id"], call_id.as_str());
    assert_eq!(data["chat_id"], chat.id.as_str());
    assert_eq!(data["caller_name"], "alice");
    assert_eq!(data["has_video"], "true");
    assert!(data["ts"].as_str().is_some_and(|v| !v.is_empty()));

    // The caller hangs up: the ringtone must be stopped with `call_ended`.
    send_client(
        &mut alice_ws,
        &ClientEvent::LeaveCall {
            call_id: call_id.clone(),
        },
    )
    .await;
    let captured = wait_for(&fcm_log, |l| fcm_types(l).contains(&"call_ended".into())).await;
    let ended = captured
        .iter()
        .find(|c| c.json()["message"]["data"]["type"] == "call_ended")
        .expect("call_ended");
    assert_eq!(ended.json()["message"]["data"]["call_id"], call_id.as_str());

    fcm_handle.abort();
}

#[tokio::test]
async fn unregistered_fcm_token_is_dropped_from_the_database() {
    let (fcm_base, fcm_log, fcm_handle) = capture_server(404).await;
    let dir = tempfile::tempdir().expect("dir");
    let mut config = default_test_config(dir.path());
    config.fcm = Some(FcmConfig {
        service_account_path: None,
        test_endpoint: Some(fcm_base),
    });
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let chat = direct_chat(&client, &base, &alice.token, "bob").await;
    client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&bob.token)
        .json(&token_body("fcm", "stale"))
        .send()
        .await
        .expect("register token");

    client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            client_id: Some("m1".to_string()),
            chat_id: chat.id.clone(),
            body: String::new(),
            envelope: Some(e2e::encrypt_text_for_fixture(&chat.id, "hi")),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send");
    wait_for(&fcm_log, |l| !l.is_empty()).await;

    let db = messeger_server::db::Db::open(dir.path().join("server.db")).expect("db");
    let mut left = 1;
    for _ in 0..50 {
        left = db.push_tokens_for_user(&bob.user.id).expect("tokens").len();
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(left, 0, "404 from FCM must delete the token");
    fcm_handle.abort();
}

#[tokio::test]
async fn call_web_push_series_is_urgent_and_stops_when_the_call_ends() {
    prepare_push_env();
    let (push_base, push_log, push_handle) = capture_server(201).await;
    let dir = tempfile::tempdir().expect("dir");
    let mut config = default_test_config(dir.path());
    config.call_ring_timeout_secs = 0;
    config.call_push_schedule_ms = vec![0, 700, 1400];
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let chat = direct_chat(&client, &base, &alice.token, "bob").await;
    let (p256dh, auth) = sample_subscription_keys(7);
    let sub = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&bob.token)
        .json(&WebPushSubscribeRequest {
            endpoint: format!("{push_base}/push/bob"),
            p256dh,
            auth,
            wake_only: false,
        })
        .send()
        .await
        .expect("subscribe");
    assert_eq!(sub.status(), StatusCode::OK);

    // Bob has no live socket, so the series starts immediately.
    let mut alice_ws = connect_ws(&base, &alice.token).await;
    expect_ready(&mut alice_ws).await;
    let call_id = start_call(&mut alice_ws, &chat.id, &bob.user.id, CallKind::Audio).await;
    let first = wait_for(&push_log, |l| !l.is_empty()).await;
    assert_eq!(first[0].header("urgency"), Some("high"));
    assert_eq!(first[0].header("ttl"), Some("45"));
    assert!(first[0].path.starts_with("/push/bob"));

    // Cancel before the 2nd and 3rd shots: nothing else may arrive.
    send_client(&mut alice_ws, &ClientEvent::LeaveCall { call_id }).await;
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(
        push_log.lock().unwrap().len(),
        1,
        "the series must stop as soon as the call ends"
    );
    push_handle.abort();
}

#[tokio::test]
async fn call_web_push_series_sends_three_urgent_pushes_when_nobody_answers() {
    prepare_push_env();
    let (push_base, push_log, push_handle) = capture_server(201).await;
    let dir = tempfile::tempdir().expect("dir");
    let mut config = default_test_config(dir.path());
    config.call_ring_timeout_secs = 0;
    config.call_push_schedule_ms = vec![0, 300, 600];
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let chat = direct_chat(&client, &base, &alice.token, "bob").await;
    let (p256dh, auth) = sample_subscription_keys(9);
    client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&bob.token)
        .json(&WebPushSubscribeRequest {
            endpoint: format!("{push_base}/push/bob"),
            p256dh,
            auth,
            wake_only: false,
        })
        .send()
        .await
        .expect("subscribe");

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    expect_ready(&mut alice_ws).await;
    start_call(&mut alice_ws, &chat.id, &bob.user.id, CallKind::Video).await;
    let all = wait_for(&push_log, |l| l.len() >= 3).await;
    assert_eq!(all.len(), 3);
    for shot in &all {
        assert_eq!(shot.header("urgency"), Some("high"));
        assert_eq!(shot.header("ttl"), Some("45"));
        assert_eq!(shot.header("content-encoding"), Some("aes128gcm"));
    }
    push_handle.abort();
}
