//! Super-admins (`SUPER_ADMIN_USERNAMES`, default `3pex`).
//!
//! A super-admin is a channel administrator of the built-in «Объявления узла»
//! feed even when `OFFICIAL_CHANNEL_ADMINS` does not list the account. The role
//! is granted at registration, on every login and on server start, so a restart
//! does not silently demote the account. With the role in hand the server-side
//! permission matrix is the ordinary group-admin one: post, edit any post
//! (including a post authored by another admin), pin and delete; ordinary
//! members are still read-only in the feed but may comment.

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server, ServerConfig};
use messeger_shared::{
    ChatDto, ChatMemberRole, EditMessageRequest, LoginRequest, LoginResponse, MessageDto,
    OfficialNewsRequest, OfficialNewsResponse, PinMessageRequest, RegisterRequest, SendTextRequest,
    ServerEvent,
};
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";

fn official_config(dir: PathBuf) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.official_channel = true;
    // The super-admin list is the production default (`3pex`); nothing else is
    // granted on purpose, so the role can only come from the super-admin path.
    config.official_channel_admins = Vec::new();
    config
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
            display_name: Some(format!("{username} display")),
            public_key: None,
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: Some(format!("{username}-device")),
        })
        .send()
        .await
        .expect("register request");
    assert!(
        resp.status().is_success(),
        "register {username}: {}",
        resp.status()
    );
    resp.json().await.expect("register json")
}

async fn login(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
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
            device_id: Some(format!("{username}-device")),
            no_device: false,
        })
        .send()
        .await
        .expect("login request");
    assert!(resp.status().is_success(), "login {username}");
    resp.json().await.expect("login json")
}

async fn chats(client: &reqwest::Client, base: &str, token: &str) -> Vec<ChatDto> {
    client
        .get(format!("{base}/api/chats"))
        .bearer_auth(token)
        .send()
        .await
        .expect("chats")
        .json()
        .await
        .expect("chats json")
}

async fn official_channel(client: &reqwest::Client, base: &str, token: &str) -> ChatDto {
    chats(client, base, token)
        .await
        .into_iter()
        .find(|chat| chat.is_official)
        .expect("official channel")
}

async fn connect_ws(base: &str, token: &str) -> Ws {
    let url = format!(
        "{}/ws?token={}",
        base.replacen("http://", "ws://", 1),
        token
    );
    connect_async(url).await.expect("ws connect").0
}

/// Wait for the next `MessageEdited` frame, ignoring presence/other events.
async fn next_message_edited(socket: &mut Ws) -> MessageDto {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("timed out waiting for MessageEdited")
            .expect("ws stream closed")
            .expect("ws frame error");
        if let Message::Text(text) = frame {
            let event: ServerEvent = serde_json::from_str(text.as_str()).expect("event json");
            if let ServerEvent::MessageEdited { message } = event {
                return message;
            }
        }
    }
}

async fn send_text(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    body: &str,
    thread_root_id: Option<&str>,
) -> reqwest::Response {
    client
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
        .expect("send message")
}

#[tokio::test]
async fn super_admin_is_granted_on_registration_and_survives_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = official_config(dir.path().to_path_buf());
    let (addr, handle) = spawn_test_server(config.clone()).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    assert!(
        alice.user.is_server_admin,
        "first account is the server admin"
    );

    // `3Pex` and `3pex` are different usernames but must both be recognised by
    // the case-insensitive super-admin list.
    let upper = register(&client, &base, "3Pex").await;
    let lower = register(&client, &base, "3pex").await;
    for (name, login) in [("3Pex", &upper), ("3pex", &lower)] {
        let channel = official_channel(&client, &base, &login.token).await;
        assert_eq!(
            channel.role,
            ChatMemberRole::Admin,
            "{name} must be a channel admin right after registration"
        );
    }

    // A plain account stays a member.
    let bob = register(&client, &base, "bob").await;
    let bob_channel = official_channel(&client, &base, &bob.token).await;
    assert_eq!(bob_channel.role, ChatMemberRole::Member);

    handle.abort();

    // Restart on the same data directory: the startup grant must restore the
    // role without a fresh login event.
    let (addr, handle) = spawn_test_server(config).await.expect("respawn");
    let base = format!("http://{addr}");

    // The old token is still a valid session; fetch the fresh chat list.
    let channel = official_channel(&client, &base, &upper.token).await;
    assert_eq!(
        channel.role,
        ChatMemberRole::Admin,
        "3Pex keeps admin after a restart"
    );
    let channel = official_channel(&client, &base, &lower.token).await;
    assert_eq!(
        channel.role,
        ChatMemberRole::Admin,
        "3pex keeps admin after a restart"
    );

    // A returning login is another grant path.
    let relogin = login(&client, &base, "3Pex").await;
    let channel = official_channel(&client, &base, &relogin.token).await;
    assert_eq!(channel.role, ChatMemberRole::Admin);

    handle.abort();
}

#[tokio::test]
async fn an_explicit_empty_super_admin_list_disables_the_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = official_config(dir.path().to_path_buf());
    config.super_admin_usernames = Vec::new();
    let (addr, handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let _alice = register(&client, &base, "alice").await;
    let pex = register(&client, &base, "3pex").await;
    let channel = official_channel(&client, &base, &pex.token).await;
    assert_eq!(
        channel.role,
        ChatMemberRole::Member,
        "an explicit empty list replaces the default"
    );

    handle.abort();
}

#[tokio::test]
async fn super_admin_moderates_the_feed_and_members_cannot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, handle) = spawn_test_server(official_config(dir.path().to_path_buf()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let pex = register(&client, &base, "3Pex").await;
    let bob = register(&client, &base, "bob").await;
    let channel = official_channel(&client, &base, &bob.token).await;
    assert_eq!(channel.role, ChatMemberRole::Member);
    assert!(
        channel.comments_enabled,
        "the official feed allows comments"
    );

    // The server admin (alice) publishes; the post belongs to her, not to 3Pex.
    let published = client
        .post(format!("{base}/api/admin/official-news"))
        .bearer_auth(&alice.token)
        .json(&OfficialNewsRequest {
            text: "Исходный текст".to_string(),
            title: None,
            pin: false,
        })
        .send()
        .await
        .expect("publish");
    assert!(published.status().is_success());
    let news: OfficialNewsResponse = published.json().await.expect("news json");
    assert_eq!(news.chat_id, channel.id);

    // -- ordinary member: read, react, comment only ------------------------
    let member_post = send_text(&client, &base, &bob.token, &channel.id, "я пишу", None).await;
    assert_eq!(member_post.status(), reqwest::StatusCode::FORBIDDEN);

    let member_edit = client
        .patch(format!("{base}/api/messages/{}", news.message_id))
        .bearer_auth(&bob.token)
        .json(&EditMessageRequest {
            envelope: None,
            body: Some("подмена".to_string()),
        })
        .send()
        .await
        .expect("member edit");
    assert_eq!(member_edit.status(), reqwest::StatusCode::FORBIDDEN);

    let member_pin = client
        .post(format!("{base}/api/chats/{}/pin", channel.id))
        .bearer_auth(&bob.token)
        .json(&PinMessageRequest {
            message_id: news.message_id.clone(),
        })
        .send()
        .await
        .expect("member pin");
    assert_eq!(member_pin.status(), reqwest::StatusCode::FORBIDDEN);

    let member_delete = client
        .delete(format!("{base}/api/messages/{}", news.message_id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("member delete");
    assert_eq!(member_delete.status(), reqwest::StatusCode::FORBIDDEN);

    let comment = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "Комментарий участника",
        Some(&news.message_id),
    )
    .await;
    assert!(comment.status().is_success(), "member comment");

    // -- super-admin (not the author, not the server admin) ----------------
    let mut bob_ws = connect_ws(&base, &bob.token).await;

    let edited = client
        .patch(format!("{base}/api/messages/{}", news.message_id))
        .bearer_auth(&pex.token)
        .json(&EditMessageRequest {
            envelope: None,
            body: Some("Обновлённый текст".to_string()),
        })
        .send()
        .await
        .expect("admin edit");
    assert!(
        edited.status().is_success(),
        "super-admin edits a foreign post: {}",
        edited.status()
    );
    let edited: MessageDto = edited.json().await.expect("edited json");
    assert_eq!(edited.body.as_deref(), Some("Обновлённый текст"));

    // The edit reaches another member live.
    let live = next_message_edited(&mut bob_ws).await;
    assert_eq!(live.id, news.message_id);
    assert_eq!(live.body.as_deref(), Some("Обновлённый текст"));

    // Offline sync reads the same plaintext from the feed.
    let feed = client
        .get(format!("{base}/api/messages"))
        .bearer_auth(&bob.token)
        .query(&[("chat_id", channel.id.as_str())])
        .send()
        .await
        .expect("feed")
        .json::<Vec<MessageDto>>()
        .await
        .expect("feed json");
    assert_eq!(
        feed.iter()
            .find(|m| m.id == news.message_id)
            .expect("post")
            .body
            .as_deref(),
        Some("Обновлённый текст")
    );

    // Publish a fresh post as the super-admin.
    let post = send_text(
        &client,
        &base,
        &pex.token,
        &channel.id,
        "Пост супер-админа",
        None,
    )
    .await;
    assert!(post.status().is_success(), "super-admin post");
    let post: MessageDto = post.json().await.expect("post json");

    // Pin and unpin through the ordinary group routes.
    let pinned = client
        .post(format!("{base}/api/chats/{}/pin", channel.id))
        .bearer_auth(&pex.token)
        .json(&PinMessageRequest {
            message_id: post.id.clone(),
        })
        .send()
        .await
        .expect("pin");
    assert_eq!(pinned.status(), reqwest::StatusCode::NO_CONTENT);
    let card = official_channel(&client, &base, &bob.token).await;
    assert_eq!(card.pinned_message_id.as_deref(), Some(post.id.as_str()));

    let unpinned = client
        .delete(format!("{base}/api/chats/{}/pin", channel.id))
        .bearer_auth(&pex.token)
        .send()
        .await
        .expect("unpin");
    assert_eq!(unpinned.status(), reqwest::StatusCode::NO_CONTENT);

    // Delete both the foreign post and her own.
    for message_id in [news.message_id.as_str(), post.id.as_str()] {
        let deleted = client
            .delete(format!("{base}/api/messages/{message_id}"))
            .bearer_auth(&pex.token)
            .send()
            .await
            .expect("admin delete");
        assert_eq!(
            deleted.status(),
            reqwest::StatusCode::NO_CONTENT,
            "super-admin deletes {message_id}"
        );
    }

    handle.abort();
}
