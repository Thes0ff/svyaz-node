//! Delete for everyone: live fan-out and the offline tombstone cursor.
//!
//! The bubble used to survive on every other device of the author (the relay
//! skipped the whole account) and on every device that was offline at the time
//! (`messages?after_seq=` only returns live rows). Pinned here against a real
//! axum relay:
//!
//! * every session of every member — including the author's other devices —
//!   receives `MessageDeleted`, in direct chats, Saved and channels;
//! * `GET /api/chats/:id/deletions?after=` delivers old tombstones to a device
//!   that missed the frame, with strictly increasing stamps and idempotent
//!   repeats;
//! * the chat preview rewinds, the pin is dropped and a deleted channel comment
//!   lowers the thread counter.

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, CreateChatRequest, CreateGroupChatRequest, GroupInviteDto, LoginRequest,
    LoginResponse, MessageDeletionDto, MessageDto, PinMessageRequest, RegisterRequest,
    SendTextRequest, ServerEvent,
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
    thread_root_id: Option<&str>,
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
            thread_root_id: thread_root_id.map(str::to_string),
        })
        .send()
        .await
        .expect("send message");
    assert!(resp.status().is_success(), "send: {}", resp.status());
    resp.json().await.expect("message json")
}

async fn delete_for_everyone(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    message_id: &str,
) -> reqwest::StatusCode {
    client
        .delete(format!("{base}/api/messages/{message_id}"))
        .bearer_auth(token)
        .send()
        .await
        .expect("delete message")
        .status()
}

async fn deletions(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    after: i64,
) -> Vec<MessageDeletionDto> {
    client
        .get(format!("{base}/api/chats/{chat_id}/deletions"))
        .bearer_auth(token)
        .query(&[("after", after.to_string())])
        .send()
        .await
        .expect("list deletions")
        .json()
        .await
        .expect("deletions json")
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

/// Skip unrelated traffic (snapshots, presence) until this message is deleted.
async fn wait_message_deleted(socket: &mut Ws, message_id: &str) -> (i64, Option<String>) {
    loop {
        match next_event(socket).await {
            ServerEvent::MessageDeleted {
                message_id: id,
                deleted_at,
                thread_root_id,
                ..
            } if id == message_id => return (deleted_at, thread_root_id),
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn wait_thread_update(socket: &mut Ws, root_id: &str) -> i64 {
    loop {
        match next_event(socket).await {
            ServerEvent::ThreadUpdated {
                root_message_id,
                comments_count,
                ..
            } if root_message_id == root_id => return comments_count,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn accept_first_invite(client: &reqwest::Client, base: &str, token: &str) -> ChatDto {
    let invites = client
        .get(format!("{base}/api/group-invites"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list invites")
        .json::<Vec<GroupInviteDto>>()
        .await
        .expect("invites json");
    let invite = invites.first().expect("one pending invite");
    let resp = client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(token)
        .send()
        .await
        .expect("accept invite");
    assert!(resp.status().is_success(), "accept: {}", resp.status());
    resp.json().await.expect("accepted chat")
}

/// Every session of every member must drop the bubble, including the author's
/// second device that never issued the delete request.
#[tokio::test]
async fn delete_reaches_both_peers_and_the_authors_other_device() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice = register(&http, &base, "alice", "alice-pc").await;
    let alice_tablet = login(&http, &base, "alice", "alice-tablet").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;
    let chat = create_direct(&http, &base, &alice.token, "bob").await;

    let mut bob_socket = connect_ws(&base, &bob.token).await;
    expect_ready(&mut bob_socket).await;
    let mut tablet_socket = connect_ws(&base, &alice_tablet.token).await;
    expect_ready(&mut tablet_socket).await;
    let mut pc_socket = connect_ws(&base, &alice.token).await;
    expect_ready(&mut pc_socket).await;

    let message = send_text(&http, &base, &alice.token, &chat.id, "секрет", None).await;
    // Let the live `NewMessage` frames drain before the deletion.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let status = delete_for_everyone(&http, &base, &alice.token, &message.id).await;
    assert_eq!(status, reqwest::StatusCode::NO_CONTENT);

    for socket in [&mut bob_socket, &mut tablet_socket, &mut pc_socket] {
        let (deleted_at, root) = wait_message_deleted(socket, &message.id).await;
        assert!(deleted_at > 0, "tombstone must carry a stamp");
        assert_eq!(root, None, "a feed message has no thread root");
    }

    let live = messages(&http, &base, &bob.token, &chat.id, 0).await;
    assert!(
        live.iter().all(|row| row.id != message.id),
        "the relay must stop returning the row"
    );
    let tombstones = deletions(&http, &base, &bob.token, &chat.id, 0).await;
    assert_eq!(tombstones.len(), 1, "exactly one tombstone");
    assert_eq!(tombstones[0].message_id, message.id);
    assert_eq!(tombstones[0].chat_id, chat.id);

    // The preview must rewind instead of showing a message nobody has.
    let chat_now = chat_by_id(&http, &base, &bob.token, &chat.id).await;
    assert!(
        chat_now.last_message_at <= chat_now.created_at,
        "last_message_at must fall back to the chat creation time"
    );
}

/// A device that was offline learns about a deletion of a row it already had,
/// even though `messages?after_seq=` will never return that row again.
#[tokio::test]
async fn offline_device_catches_up_through_the_tombstone_cursor() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice = register(&http, &base, "alice", "alice-pc").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;
    let chat = create_direct(&http, &base, &alice.token, "bob").await;
    let message = send_text(&http, &base, &alice.token, &chat.id, "старое", None).await;

    // Bob synced while online, then went offline.
    let before = messages(&http, &base, &bob.token, &chat.id, 0).await;
    assert!(before.iter().any(|row| row.id == message.id));
    assert!(
        deletions(&http, &base, &bob.token, &chat.id, 0)
            .await
            .is_empty(),
        "nothing deleted yet"
    );

    delete_for_everyone(&http, &base, &alice.token, &message.id).await;

    // `.after_seq` cannot express this: the row is gone from the live feed.
    let after = messages(&http, &base, &bob.token, &chat.id, 0).await;
    assert!(after.iter().all(|row| row.id != message.id));

    let tombstones = deletions(&http, &base, &bob.token, &chat.id, 0).await;
    assert_eq!(tombstones.len(), 1);
    let stamp = tombstones[0].deleted_at;
    assert!(stamp > 0);

    // The cursor is stable and idempotent: nothing newer, nothing repeated.
    assert!(
        deletions(&http, &base, &bob.token, &chat.id, stamp)
            .await
            .is_empty(),
        "cursor must not replay the same tombstone"
    );

    // Repeating the delete does not mint a new stamp (also keeps the cursor).
    let again = delete_for_everyone(&http, &base, &alice.token, &message.id).await;
    assert_eq!(again, reqwest::StatusCode::NO_CONTENT);
    let repeated = deletions(&http, &base, &bob.token, &chat.id, stamp).await;
    assert!(repeated.is_empty(), "repeat must not create a tombstone");
}

/// Two deletes inside one millisecond: stamps stay strictly increasing per chat
/// and a pinned message that disappears is unpinned everywhere.
#[tokio::test]
async fn stamps_increase_and_a_pinned_message_is_unpinned() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice = register(&http, &base, "alice", "alice-pc").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;
    let chat = create_direct(&http, &base, &alice.token, "bob").await;
    let first = send_text(&http, &base, &alice.token, &chat.id, "первое", None).await;
    let second = send_text(&http, &base, &alice.token, &chat.id, "второе", None).await;

    let mut bob_socket = connect_ws(&base, &bob.token).await;
    expect_ready(&mut bob_socket).await;

    let pin = http
        .post(format!("{base}/api/chats/{}/pin", chat.id))
        .bearer_auth(&alice.token)
        .json(&PinMessageRequest {
            message_id: second.id.clone(),
        })
        .send()
        .await
        .expect("pin");
    assert!(pin.status().is_success(), "pin: {}", pin.status());

    delete_for_everyone(&http, &base, &alice.token, &second.id).await;
    delete_for_everyone(&http, &base, &alice.token, &first.id).await;

    let tombstones = deletions(&http, &base, &bob.token, &chat.id, 0).await;
    assert_eq!(tombstones.len(), 2);
    assert!(
        tombstones[1].deleted_at > tombstones[0].deleted_at,
        "stamps must strictly increase per chat"
    );

    let chat_now = chat_by_id(&http, &base, &bob.token, &chat.id).await;
    assert_eq!(chat_now.pinned_message_id, None, "pin must be dropped");
    assert!(chat_now.last_message_at <= chat_now.created_at);

    // The deletion of the pinned message also told the peer to clear the bar.
    let mut saw_pin_reset = false;
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_millis(500), next_event(&mut bob_socket)).await {
            Ok(ServerEvent::ChatPinUpdated {
                pinned_message_id, ..
            }) => {
                if pinned_message_id.is_none() {
                    saw_pin_reset = true;
                    break;
                }
            }
            Ok(_) => continue,
            _ => break,
        }
    }
    assert!(saw_pin_reset, "peer must see the pin bar disappear");
}

/// Saved chat and a channel comment: one is a private notes chat with a single
/// participant, the other updates the post counter for everybody.
#[tokio::test]
async fn saved_chat_and_channel_comment_tombstones() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice = register(&http, &base, "alice", "alice-pc").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;

    // -- Saved -----------------------------------------------------------------
    let saved: ChatDto = http
        .post(format!("{base}/api/chats/saved"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("saved chat")
        .json()
        .await
        .expect("saved json");
    let note = send_text(&http, &base, &alice.token, &saved.id, "заметка", None).await;
    delete_for_everyone(&http, &base, &alice.token, &note.id).await;
    let saved_tombstones = deletions(&http, &base, &alice.token, &saved.id, 0).await;
    assert_eq!(saved_tombstones.len(), 1);
    assert_eq!(saved_tombstones[0].message_id, note.id);

    // -- Channel comment -------------------------------------------------------
    let channel = http
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&alice.token)
        .json(&CreateGroupChatRequest {
            title: "Новости".into(),
            description: None,
            invitee_ids: vec![bob.user.id.clone()],
            members: Vec::new(),
            member_usernames: Vec::new(),
            is_channel: true,
            comments_enabled: true,
        })
        .send()
        .await
        .expect("channel")
        .json::<ChatDto>()
        .await
        .expect("channel json");
    accept_first_invite(&http, &base, &bob.token).await;

    let post = send_text(&http, &base, &alice.token, &channel.id, "пост", None).await;
    let comment = send_text(
        &http,
        &base,
        &bob.token,
        &channel.id,
        "комментарий",
        Some(&post.id),
    )
    .await;

    let mut alice_socket = connect_ws(&base, &alice.token).await;
    expect_ready(&mut alice_socket).await;

    let status = delete_for_everyone(&http, &base, &bob.token, &comment.id).await;
    assert_eq!(status, reqwest::StatusCode::NO_CONTENT, "comment delete");

    // The tombstone is fanned out before the counter update; drain it first so
    // the later wait is not left with an empty queue.
    let (_, root) = wait_message_deleted(&mut alice_socket, &comment.id).await;
    assert_eq!(root.as_deref(), Some(post.id.as_str()));
    let count = wait_thread_update(&mut alice_socket, &post.id).await;
    assert_eq!(count, 0, "the comment counter must drop");

    let remaining = http
        .get(format!(
            "{base}/api/chats/{}/posts/{}/comments",
            channel.id, post.id
        ))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("comments")
        .json::<Vec<MessageDto>>()
        .await
        .expect("comments json");
    assert!(remaining.is_empty(), "the comment must be gone");
}

/// “Delete for me” is purely local, so a non-author request is refused and the
/// peer keeps the message; a stranger cannot enumerate tombstones at all.
#[tokio::test]
async fn other_members_cannot_delete_and_strangers_get_404() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    let alice = register(&http, &base, "alice", "alice-pc").await;
    let bob = register(&http, &base, "bob", "bob-phone").await;
    let eve = register(&http, &base, "eve", "eve-pc").await;
    let chat = create_direct(&http, &base, &alice.token, "bob").await;
    let message = send_text(&http, &base, &alice.token, &chat.id, "моё", None).await;

    let status = delete_for_everyone(&http, &base, &bob.token, &message.id).await;
    assert_eq!(status, reqwest::StatusCode::FORBIDDEN);
    let live = messages(&http, &base, &alice.token, &chat.id, 0).await;
    assert!(
        live.iter().any(|row| row.id == message.id),
        "a refused delete must not remove the message"
    );

    let stranger = http
        .get(format!("{base}/api/chats/{}/deletions", chat.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("stranger deletions");
    assert_eq!(stranger.status(), reqwest::StatusCode::NOT_FOUND);

    let stranger_delete = delete_for_everyone(&http, &base, &eve.token, &message.id).await;
    assert_eq!(stranger_delete, reqwest::StatusCode::NOT_FOUND);
}
