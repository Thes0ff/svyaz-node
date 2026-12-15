//! Group-chat photos across the relay.
//!
//! A group photo is stored once under a content-addressed `avatar_id`, and the
//! chat row only carries `(avatar_id, avatar_hash)`. These tests pin the whole
//! contract against a real axum relay and a real WebSocket:
//!
//! * an admin uploads, replaces and deletes the photo; the old blob disappears;
//! * members see the new pointer live (`ChatUpdated`) and after a cold
//!   `GET /api/chats`;
//! * a plain member gets `403`, an outsider gets `404`;
//! * bytes come back with the stored MIME type and an `ETag`.

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    AvatarUploadResponse, ChatDto, CreateGroupChatRequest, LoginResponse, RegisterRequest,
    ServerEvent,
};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";
const JPEG: &str = "image/jpeg";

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
            device_id: Some(format!("{username}-device")),
        })
        .send()
        .await
        .expect("register request");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("register json")
}

async fn create_group(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    title: &str,
    invitee_ids: Vec<String>,
) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(token)
        .json(&CreateGroupChatRequest {
            title: title.to_string(),
            description: None,
            invitee_ids,
            members: Vec::new(),
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: true,
        })
        .send()
        .await
        .expect("create group");
    assert!(
        resp.status().is_success(),
        "create group: {}",
        resp.status()
    );
    resp.json().await.expect("group json")
}

async fn accept_first_invite(client: &reqwest::Client, base: &str, token: &str) -> ChatDto {
    let list = client
        .get(format!("{base}/api/group-invites"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list invites");
    assert!(
        list.status().is_success(),
        "list invites: {}",
        list.status()
    );
    let invites: Vec<messeger_shared::GroupInviteDto> = list.json().await.expect("invites json");
    let invite = invites.first().expect("an incoming invite").clone();
    let resp = client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(token)
        .send()
        .await
        .expect("accept invite");
    assert!(resp.status().is_success(), "accept: {}", resp.status());
    resp.json().await.expect("accepted chat")
}

async fn upload(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    bytes: &[u8],
) -> reqwest::Response {
    client
        .post(format!("{base}/api/chats/{chat_id}/avatar"))
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, JPEG)
        .body(bytes.to_vec())
        .send()
        .await
        .expect("upload avatar")
}

async fn chats(client: &reqwest::Client, base: &str, token: &str) -> Vec<ChatDto> {
    let resp = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list chats");
    assert!(resp.status().is_success(), "list chats: {}", resp.status());
    resp.json().await.expect("chats json")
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

/// Wait for the member snapshot carrying `avatar_id`; unrelated frames (system
/// message, member list, device keys) are skipped.
async fn wait_chat_avatar(socket: &mut Ws, chat_id: &str, avatar_id: Option<&str>) {
    loop {
        match next_event(socket).await {
            ServerEvent::ChatUpdated { chat } if chat.id == chat_id => {
                if chat.avatar_id.as_deref() == avatar_id {
                    // The hash is meaningless without the id and vice versa.
                    assert_eq!(chat.avatar_hash.is_some(), avatar_id.is_some());
                    return;
                }
            }
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

#[tokio::test]
async fn group_photo_is_admin_only_and_syncs_to_members() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let eve = register(&client, &base, "eve").await;

    let group = create_group(
        &client,
        &base,
        &alice.token,
        "Команда",
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;

    // Bob is online while the admin edits the photo.
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    match next_event(&mut bob_ws).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }

    let first_bytes = b"\xff\xd8\xff\xe0first-photo".to_vec();
    let uploaded: AvatarUploadResponse =
        upload(&client, &base, &alice.token, &group.id, &first_bytes)
            .await
            .json()
            .await
            .expect("upload json");
    assert!(!uploaded.avatar_id.is_empty(), "a fresh opaque id");
    assert_eq!(uploaded.avatar_hash.len(), 64, "sha256 hex");
    wait_chat_avatar(&mut bob_ws, &group.id, Some(&uploaded.avatar_id)).await;

    // Members can fetch the bytes with the stored type and an ETag.
    let fetched = client
        .get(format!("{base}/api/avatars/{}", uploaded.avatar_id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("get avatar");
    assert_eq!(fetched.status(), reqwest::StatusCode::OK);
    assert_eq!(
        fetched
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some(JPEG)
    );
    let etag = fetched
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .expect("etag")
        .to_string();
    assert!(
        etag.contains(&uploaded.avatar_hash),
        "etag carries the hash"
    );
    assert_eq!(fetched.bytes().await.expect("bytes").as_ref(), first_bytes);

    // A cold list (offline device, app restart) carries the same pointer.
    let bob_chats = chats(&client, &base, &bob.token).await;
    let seen = bob_chats
        .iter()
        .find(|chat| chat.id == group.id)
        .expect("bob has the group");
    assert_eq!(seen.avatar_id.as_deref(), Some(uploaded.avatar_id.as_str()));
    assert_eq!(
        seen.avatar_hash.as_deref(),
        Some(uploaded.avatar_hash.as_str())
    );

    // A plain member may not change or clear the photo.
    let refused = upload(&client, &base, &bob.token, &group.id, b"member-photo").await;
    assert_eq!(refused.status(), reqwest::StatusCode::FORBIDDEN);
    let refused_delete = client
        .delete(format!("{base}/api/chats/{}/avatar", group.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("delete as member");
    assert_eq!(refused_delete.status(), reqwest::StatusCode::FORBIDDEN);

    // An outsider cannot even learn that the chat exists.
    let outsider = upload(&client, &base, &eve.token, &group.id, b"eve-photo").await;
    assert_eq!(outsider.status(), reqwest::StatusCode::NOT_FOUND);
    let outsider_delete = client
        .delete(format!("{base}/api/chats/{}/avatar", group.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("delete as outsider");
    assert_eq!(outsider_delete.status(), reqwest::StatusCode::NOT_FOUND);

    // Replacing the photo invalidates the old blob immediately.
    let second_bytes = b"\xff\xd8\xff\xe0second-photo".to_vec();
    let replaced: AvatarUploadResponse =
        upload(&client, &base, &alice.token, &group.id, &second_bytes)
            .await
            .json()
            .await
            .expect("replace json");
    assert_ne!(
        replaced.avatar_id, uploaded.avatar_id,
        "new content address"
    );
    assert_ne!(replaced.avatar_hash, uploaded.avatar_hash);
    wait_chat_avatar(&mut bob_ws, &group.id, Some(&replaced.avatar_id)).await;

    let stale = client
        .get(format!("{base}/api/avatars/{}", uploaded.avatar_id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("get stale avatar");
    assert_eq!(
        stale.status(),
        reqwest::StatusCode::NOT_FOUND,
        "the old row is deleted together with the photo"
    );

    // Deletion is broadcast too, and the chat falls back to initials.
    let deleted = client
        .delete(format!("{base}/api/chats/{}/avatar", group.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("delete avatar");
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    wait_chat_avatar(&mut bob_ws, &group.id, None).await;

    let cleared = client
        .get(format!("{base}/api/avatars/{}", replaced.avatar_id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("get deleted avatar");
    assert_eq!(cleared.status(), reqwest::StatusCode::NOT_FOUND);
    let after = chats(&client, &base, &bob.token).await;
    let row = after
        .iter()
        .find(|chat| chat.id == group.id)
        .expect("group after delete");
    assert_eq!(row.avatar_id, None);
    assert_eq!(row.avatar_hash, None);
}
