//! “Очистить историю” sync between the devices of one account.
//!
//! The relay stores only the integer boundary and mirrors it to the account's
//! *other* sessions. The peer must keep the full history and must never receive
//! the private clear event. Clearing again from `after_seq = 0` cannot bring the
//! wiped rows back.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, ClearChatHistoryRequest, ClientEvent, CreateChatRequest, LoginRequest, LoginResponse,
    MessageDto, RegisterRequest, SendTextRequest, ServerEvent,
};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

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

async fn login(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    device: &str,
) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            public_key: Some(format!("{device}-key")),
            device_name: Some(device.to_string()),
            device_id: Some(device.to_string()),
            no_device: false,
        })
        .send()
        .await
        .expect("login request");
    assert!(resp.status().is_success(), "login: {}", resp.status());
    resp.json().await.expect("login json")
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
        .expect("create chat");
    assert!(resp.status().is_success(), "create chat: {}", resp.status());
    resp.json().await.expect("chat json")
}

async fn send_text(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    body: &str,
) -> MessageDto {
    let resp = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(token)
        .json(&SendTextRequest {
            client_id: None,
            chat_id: chat_id.to_string(),
            body: body.to_string(),
            envelope: None,
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send message");
    assert!(resp.status().is_success(), "send: {}", resp.status());
    resp.json().await.expect("message json")
}

async fn clear_history(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    boundary: i64,
) -> reqwest::StatusCode {
    client
        .post(format!("{base}/api/chats/{chat_id}/clear"))
        .bearer_auth(token)
        .json(&ClearChatHistoryRequest {
            cleared_before_seq: boundary,
        })
        .send()
        .await
        .expect("clear history")
        .status()
}

async fn messages(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    after_seq: i64,
) -> Vec<MessageDto> {
    client
        .get(format!("{base}/api/messages"))
        .bearer_auth(token)
        .query(&[
            ("chat_id", chat_id.to_string()),
            ("after_seq", after_seq.to_string()),
        ])
        .send()
        .await
        .expect("list messages")
        .json()
        .await
        .expect("messages json")
}

async fn chat_by_id(client: &reqwest::Client, base: &str, token: &str, chat_id: &str) -> ChatDto {
    client
        .get(format!("{base}/api/chats"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list chats")
        .json::<Vec<ChatDto>>()
        .await
        .expect("chats json")
        .into_iter()
        .find(|chat| chat.id == chat_id)
        .expect("chat present")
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

async fn expect_ready(socket: &mut Ws) {
    match next_event(socket).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }
}

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let text = serde_json::to_string(event).expect("client event json");
    socket.send(Message::Text(text)).await.expect("ws send");
}

async fn wait_chat_cleared(socket: &mut Ws, chat_id: &str) -> i64 {
    loop {
        match next_event(socket).await {
            ServerEvent::ChatHistoryCleared {
                chat_id: id,
                cleared_before_seq,
            } if id == chat_id => return cleared_before_seq,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

/// The peer's socket is drained for a moment; a private clear event must not be
/// among its frames.
async fn assert_no_clear_event(socket: &mut Ws, chat_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(700);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, next_event(socket)).await {
            Ok(ServerEvent::ChatHistoryCleared { chat_id: id, .. }) if id == chat_id => {
                panic!("the peer must never receive ChatHistoryCleared")
            }
            Ok(_) | Err(_) => {}
        }
    }
}

#[tokio::test]
async fn clear_history_syncs_to_other_devices_but_not_to_the_peer() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice_pc = register(&http, &base, "alice", "alice-pc").await;
    let alice_tablet = login(&http, &base, "alice", "alice-tablet").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;
    let eve = register(&http, &base, "eve", "eve-pc").await;
    let chat = create_direct(&http, &base, &alice_pc.token, "bob").await;

    let first = send_text(&http, &base, &alice_pc.token, &chat.id, "первое").await;
    let second = send_text(&http, &base, &bob.token, &chat.id, "второе").await;
    let third = send_text(&http, &base, &bob.token, &chat.id, "третье").await;

    let mut tablet_socket = connect_ws(&base, &alice_tablet.token).await;
    expect_ready(&mut tablet_socket).await;
    let mut bob_socket = connect_ws(&base, &bob.token).await;
    expect_ready(&mut bob_socket).await;
    // Let the earlier live frames drain before the clear.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let boundary = second.seq;
    let status = clear_history(&http, &base, &alice_pc.token, &chat.id, boundary).await;
    assert!(status.is_success(), "clear: {status}");

    let delivered = wait_chat_cleared(&mut tablet_socket, &chat.id).await;
    assert_eq!(
        delivered, boundary,
        "the other device must learn the stored boundary"
    );
    assert_no_clear_event(&mut bob_socket, &chat.id).await;

    // The account that cleared the chat cannot fetch the wiped rows back.
    let after_clear = messages(&http, &base, &alice_tablet.token, &chat.id, 0).await;
    assert!(
        after_clear.iter().all(|row| row.seq > boundary),
        "cleared rows must stay hidden even for after_seq=0"
    );
    assert_eq!(after_clear.len(), 1, "only the newest row survives");
    assert_eq!(after_clear[0].id, third.id);
    assert!(
        after_clear
            .iter()
            .all(|row| row.id != first.id && row.id != second.id),
        "wiped rows must never be returned"
    );

    // The boundary is visible in the chat snapshot for this account only.
    let alice_chat = chat_by_id(&http, &base, &alice_tablet.token, &chat.id).await;
    assert_eq!(alice_chat.cleared_before_seq, boundary);
    let bob_chat = chat_by_id(&http, &base, &bob.token, &chat.id).await;
    assert_eq!(
        bob_chat.cleared_before_seq, 0,
        "the peer keeps its own cursor"
    );

    // The peer keeps the whole conversation.
    let bob_messages = messages(&http, &base, &bob.token, &chat.id, 0).await;
    assert_eq!(bob_messages.len(), 3, "the peer's history is untouched");
    assert!(bob_messages.iter().any(|row| row.id == first.id));
    assert!(bob_messages.iter().any(|row| row.id == second.id));

    // A stale, lower boundary is ignored (monotonic on the relay too).
    let status = clear_history(&http, &base, &alice_pc.token, &chat.id, 1).await;
    assert!(status.is_success());
    let alice_chat = chat_by_id(&http, &base, &alice_pc.token, &chat.id).await;
    assert_eq!(alice_chat.cleared_before_seq, boundary);

    // A stranger cannot probe or clear somebody else's chat.
    let stranger = clear_history(&http, &base, &eve.token, &chat.id, 99).await;
    assert_eq!(stranger, reqwest::StatusCode::NOT_FOUND);

    // The same boundary can be raised over the live socket: the clearing
    // session itself gets no echo, its other device does, and the peer stays
    // silent because the peer's own history is untouched.
    let mut pc_socket = connect_ws(&base, &alice_pc.token).await;
    expect_ready(&mut pc_socket).await;
    let ws_boundary = third.seq;
    send_client(
        &mut pc_socket,
        &ClientEvent::ClearChatHistory {
            chat_id: chat.id.clone(),
            cleared_before_seq: ws_boundary,
        },
    )
    .await;
    assert_eq!(
        wait_chat_cleared(&mut tablet_socket, &chat.id).await,
        ws_boundary
    );
    assert_no_clear_event(&mut bob_socket, &chat.id).await;

    let after_ws_clear = messages(&http, &base, &alice_tablet.token, &chat.id, 0).await;
    assert!(
        after_ws_clear.is_empty(),
        "nothing may be left at or below the newest boundary"
    );
    let bob_messages = messages(&http, &base, &bob.token, &chat.id, 0).await;
    assert_eq!(bob_messages.len(), 3, "the peer still sees the whole chat");

    // A stale lower boundary over the socket cannot roll the relay back either.
    send_client(
        &mut pc_socket,
        &ClientEvent::ClearChatHistory {
            chat_id: chat.id.clone(),
            cleared_before_seq: 1,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    let alice_chat = chat_by_id(&http, &base, &alice_pc.token, &chat.id).await;
    assert_eq!(alice_chat.cleared_before_seq, ws_boundary);
}
