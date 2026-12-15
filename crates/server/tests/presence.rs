//! Presence fan-out: one account may hold several sockets.
//!
//! The header used to claim “был(а) в сети … назад” in the middle of an active
//! conversation. Two server-side causes are pinned here against a real axum
//! relay and real WebSockets:
//!
//! * every socket teardown announced `offline`, even when another device of the
//!   same account was still connected — and no later `online` followed;
//! * a freshly connected socket never received a presence snapshot, so a
//!   reconnected client waited for an unrelated event to learn a peer is online.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::db::Db;
use messeger_server::spawn_test_server;
use messeger_shared::{
    now_ms, ChatDto, ClientEvent, CreateChatRequest, LoginRequest, LoginResponse, PresenceStatus,
    RegisterRequest, SendTextRequest, ServerEvent,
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
        .expect("create chat request");
    assert!(resp.status().is_success(), "create chat: {}", resp.status());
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

async fn expect_ready(socket: &mut Ws) {
    match next_event(socket).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }
}

/// Read events until `user_id`'s presence matches `online`, returning its
/// timestamp. Unrelated events (snapshots, device-key notices) are skipped.
async fn wait_presence(socket: &mut Ws, user_id: &str, online: bool) -> i64 {
    loop {
        match next_event(socket).await {
            ServerEvent::PresenceUpdated {
                user_id: from,
                online: is_online,
                last_seen_at,
                ..
            } if from == user_id && is_online == online => return last_seen_at,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

/// Wait for one aggregated tri-state value. Also pins the 0.6.0 compatibility
/// contract: `online` is `true` for `away`, `false` only for `offline`.
async fn wait_status(socket: &mut Ws, user_id: &str, status: PresenceStatus) -> i64 {
    loop {
        match next_event(socket).await {
            ServerEvent::PresenceUpdated {
                user_id: from,
                online,
                presence_status,
                last_seen_at,
            } if from == user_id && presence_status == Some(status) => {
                assert_eq!(
                    online,
                    status.is_online(),
                    "the boolean must stay compatible with 0.6.0 clients"
                );
                return last_seen_at;
            }
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

/// Like [`wait_presence`], but ignores older snapshots: only an event stamped
/// at or after `min_ts` proves that something *just* refreshed the timestamp.
async fn wait_presence_since(socket: &mut Ws, user_id: &str, online: bool, min_ts: i64) -> i64 {
    loop {
        match next_event(socket).await {
            ServerEvent::PresenceUpdated {
                user_id: from,
                online: is_online,
                last_seen_at,
                ..
            } if from == user_id && is_online == online && last_seen_at >= min_ts => {
                return last_seen_at
            }
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

/// Wait up to `millis` for a *matching* presence event without failing on
/// unrelated traffic. Used to prove an event that must not happen really does
/// not happen.
async fn presence_within(socket: &mut Ws, user_id: &str, online: bool, millis: u64) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(millis);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        let Some(event) = try_next_event(socket, left).await else {
            return false;
        };
        if let ServerEvent::PresenceUpdated {
            user_id: from,
            online: is_online,
            ..
        } = event
        {
            if from == user_id && is_online == online {
                return true;
            }
        }
    }
}

async fn try_next_event(socket: &mut Ws, wait: Duration) -> Option<ServerEvent> {
    let fut = async {
        loop {
            let frame = socket.next().await?;
            match frame {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str::<ServerEvent>(text.as_str()).ok()
                }
                Ok(Message::Close(_)) => return None,
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    };
    tokio::time::timeout(wait, fut).await.unwrap_or_default()
}

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let text = serde_json::to_string(event).expect("encode client event");
    socket
        .send(Message::Text(text))
        .await
        .expect("send client event");
}

/// Two sockets, one account: closing the stale one must not announce `offline`.
#[tokio::test]
async fn closing_one_of_two_sockets_keeps_the_account_online() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", "alice-pc").await;
    let bob = register(&client, &base, "bob", "bob-phone").await;
    create_direct(&client, &base, &alice.token, "bob").await;

    let mut observer = connect_ws(&base, &alice.token).await;
    expect_ready(&mut observer).await;

    // First device: peers learn that bob is online.
    let mut phone = connect_ws(&base, &bob.token).await;
    expect_ready(&mut phone).await;
    let seen = wait_presence(&mut observer, &bob.user.id, true).await;
    assert!(seen > 0, "online event carries a timestamp");

    // Second device: the account was already online, so no duplicate broadcast
    // is required, but the socket must not be treated as the only one.
    let laptop = login(&client, &base, "bob", "bob-laptop").await;
    let mut laptop = connect_ws(&base, &laptop.token).await;
    expect_ready(&mut laptop).await;

    // Stale socket goes away: still online, so alice must not hear `offline`.
    phone.close(None).await.expect("close stale socket");
    assert!(
        !presence_within(&mut observer, &bob.user.id, false, 600).await,
        "closing a stale socket must not mark the account offline"
    );

    // Last socket goes away: now `offline` with a fresh timestamp is correct.
    laptop.close(None).await.expect("close last socket");
    let seen = wait_presence(&mut observer, &bob.user.id, false).await;
    assert!(seen > 0, "offline event is stamped with last_seen_at");
    let now = now_ms();
    assert!(
        (now - seen).abs() < 60_000,
        "last_seen_at should be fresh, got {seen} vs {now}"
    );
}

/// A fresh socket receives the current presence of its direct-chat peers
/// immediately after `Ready`, without waiting for an unrelated event.
#[tokio::test]
async fn a_reconnecting_observer_gets_a_presence_snapshot() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", "alice-pc").await;
    let bob = register(&client, &base, "bob", "bob-phone").await;
    create_direct(&client, &base, &alice.token, "bob").await;

    // Bob is already online before alice ever connects.
    let mut bob_socket = connect_ws(&base, &bob.token).await;
    expect_ready(&mut bob_socket).await;

    let mut observer = connect_ws(&base, &alice.token).await;
    expect_ready(&mut observer).await;
    let seen = wait_presence(&mut observer, &bob.user.id, true).await;
    assert!(seen > 0, "snapshot carries the peer's last_seen_at");
}

/// A message sent over HTTP while the socket is down is still activity: peers
/// receive a refreshed `last_seen_at`, and typing over the socket bumps it too.
#[tokio::test]
async fn activity_refreshes_last_seen_without_a_live_socket() {
    let dir = tempfile::tempdir().expect("server dir");
    let db_path = dir.path().join("server.db");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", "alice-pc").await;
    let bob = register(&client, &base, "bob", "bob-phone").await;
    let chat = create_direct(&client, &base, &alice.token, "bob").await;

    let mut observer = connect_ws(&base, &alice.token).await;
    expect_ready(&mut observer).await;

    let before = now_ms();
    let sent = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&bob.token)
        .json(&SendTextRequest {
            client_id: Some("presence-activity-1".into()),
            chat_id: chat.id.clone(),
            body: "hello".into(),
            envelope: None,
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send text");
    assert!(sent.status().is_success(), "send text: {}", sent.status());

    // Bob has no socket, so the touch reaches alice as `offline` + fresh stamp.
    // The connect snapshot (registration time) is older and must be skipped.
    let seen = wait_presence_since(&mut observer, &bob.user.id, false, before).await;
    assert!(
        seen >= before,
        "activity must bump last_seen_at ({seen} < {before})"
    );

    // Typing over a live socket also refreshes the stored timestamp.
    let mut bob_socket = connect_ws(&base, &bob.token).await;
    expect_ready(&mut bob_socket).await;
    let db = Db::open(&db_path).expect("open db");
    let before_typing = db.last_seen_at(&bob.user.id).expect("seen").unwrap_or(0);
    drop(db);

    send_client(
        &mut bob_socket,
        &ClientEvent::Typing {
            chat_id: chat.id.clone(),
            is_typing: true,
        },
    )
    .await;
    loop {
        if matches!(next_event(&mut observer).await, ServerEvent::Typing { .. }) {
            break;
        }
    }

    let db = Db::open(&db_path).expect("open db");
    let after_typing = db.last_seen_at(&bob.user.id).expect("seen").unwrap_or(0);
    assert!(
        after_typing >= before_typing,
        "typing keeps last_seen_at monotonic"
    );
}

/// One account, two devices: the aggregate follows `online` > `away` >
/// `offline`, and only real transitions reach the peer.
#[tokio::test]
async fn aggregated_presence_priority_across_devices() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", "alice-pc").await;
    let bob = register(&client, &base, "bob", "bob-phone").await;
    create_direct(&client, &base, &alice.token, "bob").await;

    let mut observer = connect_ws(&base, &bob.token).await;
    expect_ready(&mut observer).await;

    let mut pc = connect_ws(&base, &alice.token).await;
    expect_ready(&mut pc).await;
    wait_status(&mut observer, &alice.user.id, PresenceStatus::Online).await;

    // Second device of the same account.
    let phone_login = login(&client, &base, "alice", "alice-phone").await;
    let mut phone = connect_ws(&base, &phone_login.token).await;
    expect_ready(&mut phone).await;

    // Phone goes to the background: the PC is still online, so the peer must
    // not see any “offline” event at all.
    send_client(
        &mut phone,
        &ClientEvent::SetPresence {
            status: PresenceStatus::Offline,
        },
    )
    .await;
    assert!(
        !presence_within(&mut observer, &alice.user.id, false, 500).await,
        "hiding the phone must not mark the PC offline"
    );

    // Idle PC: the account becomes `away`, still `online: true` on the wire.
    send_client(
        &mut pc,
        &ClientEvent::SetPresence {
            status: PresenceStatus::Away,
        },
    )
    .await;
    let seen = wait_status(&mut observer, &alice.user.id, PresenceStatus::Away).await;
    assert!(seen > 0, "away keeps a usable timestamp");

    // The phone returns to the foreground: the aggregate is online again.
    send_client(
        &mut phone,
        &ClientEvent::SetPresence {
            status: PresenceStatus::Online,
        },
    )
    .await;
    wait_status(&mut observer, &alice.user.id, PresenceStatus::Online).await;

    // Phone hides again: the idle PC leaves the account at `away`.
    send_client(
        &mut phone,
        &ClientEvent::SetPresence {
            status: PresenceStatus::Offline,
        },
    )
    .await;
    wait_status(&mut observer, &alice.user.id, PresenceStatus::Away).await;

    // Last socket gone: offline with a fresh `last_seen_at`.
    pc.close(None).await.expect("close pc socket");
    let seen = wait_status(&mut observer, &alice.user.id, PresenceStatus::Offline).await;
    let now = now_ms();
    assert!(
        (now - seen).abs() < 60_000,
        "offline stamps a fresh last_seen_at, got {seen} vs {now}"
    );
}

/// The bug that made both users “immediately offline after writing”: the
/// `NewMessage` chat snapshot was a raw DB row (`peer_online: false`), so every
/// delivered message overwrote the recipient's live presence.
#[tokio::test]
async fn a_delivered_message_keeps_the_sender_online() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", "alice-pc").await;
    let bob = register(&client, &base, "bob", "bob-phone").await;
    let chat = create_direct(&client, &base, &alice.token, "bob").await;

    let mut observer = connect_ws(&base, &alice.token).await;
    expect_ready(&mut observer).await;
    let mut sender = connect_ws(&base, &bob.token).await;
    expect_ready(&mut sender).await;
    wait_status(&mut observer, &bob.user.id, PresenceStatus::Online).await;

    let sent = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&bob.token)
        .json(&SendTextRequest {
            client_id: Some("presence-bug-1".into()),
            chat_id: chat.id.clone(),
            body: "привет".into(),
            envelope: None,
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send text");
    assert!(sent.status().is_success(), "send text: {}", sent.status());

    loop {
        match next_event(&mut observer).await {
            ServerEvent::NewMessage {
                chat: Some(snapshot),
                ..
            } if snapshot.id == chat.id => {
                assert!(
                    snapshot.peer_online,
                    "the message snapshot must keep the sender online"
                );
                assert_eq!(
                    snapshot.peer_presence_status,
                    Some(PresenceStatus::Online),
                    "the snapshot carries the tri-state value"
                );
                break;
            }
            ServerEvent::PresenceUpdated {
                user_id,
                online: false,
                ..
            } if user_id == bob.user.id => {
                panic!("a message must not announce the sender offline")
            }
            _ => continue,
        }
    }
}
