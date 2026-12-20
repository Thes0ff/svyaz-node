//! Channels, post comments and the built-in «Объявления узла» feed.
//!
//! Stage 1 is server-side only: the chat UI and the comments screen arrive
//! later, but the relay has to be correct now — otherwise the clients cannot
//! even be written against it. Pinned here against a real axum relay:
//!
//! * the official channel is created once, every account joins it, and only a
//!   server administrator may publish there;
//! * user channels stay end-to-end encrypted and only their owner/admin posts;
//! * comments never leak into the feed (`last_message`, `GET /api/messages`);
//! * views are counted once per account;
//! * official posts are visible to accounts registered *after* publication.

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server, ServerConfig};
use messeger_shared::{
    ChannelViewsResponse, ChatDto, CreateGroupChatRequest, E2eEnvelope, GroupInviteDto,
    LoginRequest, LoginResponse, MessageDto, OfficialNewsRequest, OfficialNewsResponse,
    RegisterRequest, SendTextRequest, ServerEvent, UpdateChannelSettingsRequest,
};
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[path = "common/e2e.rs"]
mod e2e;

const PASSWORD: &str = "password-123";

fn official_config(dir: PathBuf) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.official_channel = true;
    config.official_channel_admins = vec!["alice".to_string()];
    config
}

async fn register(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    seed: Option<u8>,
) -> LoginResponse {
    let key = seed.map(|seed| e2e::identity(seed).public_b64());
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
            public_key: key.clone(),
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: Some(format!("{username}-device")),
        })
        .send()
        .await
        .expect("register request");
    if resp.status() == reqwest::StatusCode::CONFLICT {
        let login = client
            .post(format!("{base}/api/auth/login"))
            .json(&LoginRequest {
                identity_pubkey: None,
                identity_bind_timestamp: None,
                identity_bind_signature: None,
                username: username.to_string(),
                password: PASSWORD.to_string(),
                public_key: key,
                device_name: Some("test".to_string()),
                device_id: Some(format!("{username}-device")),
                no_device: false,
            })
            .send()
            .await
            .expect("login request");
        assert!(login.status().is_success(), "login {username} failed");
        return login.json().await.expect("login json");
    }
    assert!(resp.status().is_success(), "register {username} failed");
    resp.json().await.expect("register json")
}

async fn fetch_chat(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
) -> Option<ChatDto> {
    let chats = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list chats")
        .json::<Vec<ChatDto>>()
        .await
        .expect("chats json");
    chats.into_iter().find(|chat| chat.id == chat_id)
}

async fn create_group(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    title: &str,
    is_channel: bool,
    comments_enabled: bool,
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
            is_channel,
            comments_enabled,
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

async fn send_text(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    body: &str,
    thread_root_id: Option<&str>,
    envelope: Option<E2eEnvelope>,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/messages"))
        .bearer_auth(token)
        .json(&SendTextRequest {
            client_id: None,
            chat_id: chat_id.to_string(),
            body: String::new(),
            envelope: Some(
                envelope.unwrap_or_else(|| e2e::encrypt_text_for_fixture(chat_id, body)),
            ),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: thread_root_id.map(str::to_string),
        })
        .send()
        .await
        .expect("send message")
}

async fn messages(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
) -> Vec<MessageDto> {
    client
        .get(format!("{base}/api/messages"))
        .bearer_auth(token)
        .query(&[("chat_id", chat_id)])
        .send()
        .await
        .expect("list messages")
        .json()
        .await
        .expect("messages json")
}

async fn comments(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
    post_id: &str,
) -> Vec<MessageDto> {
    client
        .get(format!(
            "{base}/api/chats/{chat_id}/posts/{post_id}/comments"
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("list comments")
        .json()
        .await
        .expect("comments json")
}

#[path = "common/ws.rs"]
mod ws;

async fn connect_ws(base: &str, token: &str) -> Ws {
    ws::connect(base, token, true).await
}

async fn next_thread_update(socket: &mut Ws) -> ServerEvent {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("timed out waiting for ThreadUpdated")
            .expect("ws stream closed")
            .expect("ws frame error");
        if let Message::Text(text) = frame {
            let event: ServerEvent = serde_json::from_str(text.as_str()).expect("event json");
            if matches!(event, ServerEvent::ThreadUpdated { .. }) {
                return event;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Official channel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn official_channel_is_created_once_and_every_account_joins() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(official_config(dir.path().to_path_buf()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    assert!(
        alice.user.is_server_admin,
        "first account is the server admin"
    );

    let channels = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("chats")
        .json::<Vec<ChatDto>>()
        .await
        .expect("chats json");
    let channel = channels
        .iter()
        .find(|chat| chat.is_official)
        .expect("official channel exists");
    assert!(channel.is_channel);
    assert!(channel.comments_enabled);
    assert_eq!(channel.title, "Объявления узла");
    assert_eq!(
        channel.description.as_deref(),
        Some("Объявления администратора этого узла")
    );
    // alice is one of the configured channel admins.
    assert_eq!(channel.role, messeger_shared::ChatMemberRole::Admin);

    // A later account joins automatically and sees the same single channel.
    let bob = register(&client, &base, "bob", Some(2)).await;
    let bob_channels = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob chats")
        .json::<Vec<ChatDto>>()
        .await
        .expect("bob chats json");
    let official: Vec<_> = bob_channels.iter().filter(|c| c.is_official).collect();
    assert_eq!(official.len(), 1, "exactly one official channel");
    assert_eq!(official[0].id, channel.id);
}

#[tokio::test]
async fn official_news_requires_a_server_admin_and_reaches_later_accounts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(official_config(dir.path().to_path_buf()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;
    let channel_id = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("chats")
        .json::<Vec<ChatDto>>()
        .await
        .expect("chats json")
        .into_iter()
        .find(|c| c.is_official)
        .map(|c| c.id)
        .expect("official channel id");

    let news_req = OfficialNewsRequest {
        text: "Мессенджер обновлён до 0.5.2".to_string(),
        title: Some("Обновление".to_string()),
        pin: true,
    };

    // No token -> 401, plain member -> 403.
    let anonymous = client
        .post(format!("{base}/api/admin/official-news"))
        .json(&news_req)
        .send()
        .await
        .expect("anonymous publish");
    assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);

    let forbidden = client
        .post(format!("{base}/api/admin/official-news"))
        .bearer_auth(&bob.token)
        .json(&news_req)
        .send()
        .await
        .expect("member publish");
    assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

    // The server admin publishes; the body is public plaintext.
    let published = client
        .post(format!("{base}/api/admin/official-news"))
        .bearer_auth(&alice.token)
        .json(&news_req)
        .send()
        .await
        .expect("admin publish");
    assert!(
        published.status().is_success(),
        "publish: {}",
        published.status()
    );
    let news: OfficialNewsResponse = published.json().await.expect("news json");
    assert_eq!(news.chat_id, channel_id);
    assert!(news.seq > 0);

    let feed = messages(&client, &base, &bob.token, &channel_id).await;
    let post = feed
        .iter()
        .find(|m| m.id == news.message_id)
        .expect("member sees the post");
    assert_eq!(
        post.body.as_deref(),
        Some("**Обновление**\nМессенджер обновлён до 0.5.2")
    );
    assert!(post.e2e.is_none(), "official posts are public");
    assert!(post.thread_root_id.is_none());

    let mixed = client.patch(format!("{base}/api/messages/{}", news.message_id))
        .bearer_auth(&alice.token)
        .json(&serde_json::json!({"body":"changed", "envelope":e2e::encrypt_text_for_fixture(&channel_id, "hidden")}))
        .send().await.unwrap();
    assert_eq!(mixed.status(), reqwest::StatusCode::BAD_REQUEST);

    // Pinning is reflected in the chat card.
    let channel = fetch_chat(&client, &base, &bob.token, &channel_id)
        .await
        .expect("channel card");
    assert_eq!(
        channel.pinned_message_id.as_deref(),
        Some(news.message_id.as_str())
    );
    assert_eq!(
        channel.last_message.as_deref(),
        Some("**Обновление**\nМессенджер обновлён до 0.5.2")
    );

    // Editing rewrites the stored plaintext in place.
    let edited = client
        .patch(format!(
            "{base}/api/admin/official-news/{}",
            news.message_id
        ))
        .bearer_auth(&alice.token)
        .json(&messeger_shared::EditOfficialNewsRequest {
            text: "Исправленный текст".to_string(),
            title: None,
        })
        .send()
        .await
        .expect("edit");
    assert!(edited.status().is_success());
    let edited: MessageDto = edited.json().await.expect("edited json");
    assert_eq!(edited.body.as_deref(), Some("Исправленный текст"));

    // An account registered after publication still receives the whole history.
    let dave = register(&client, &base, "dave", Some(3)).await;
    let dave_chat = fetch_chat(&client, &base, &dave.token, &channel_id)
        .await
        .expect("dave sees the channel");
    assert_eq!(
        dave_chat.last_message.as_deref(),
        Some("Исправленный текст")
    );
    let dave_feed = messages(&client, &base, &dave.token, &channel_id).await;
    assert!(
        dave_feed.iter().any(|m| m.id == news.message_id),
        "post published before registration is visible"
    );

    // The official channel is public: an E2E envelope is refused.
    let encrypted = send_text(
        &client,
        &base,
        &alice.token,
        &channel_id,
        "",
        None,
        Some(e2e::encrypt_text(
            &channel_id,
            "test encrypted official post",
            &[
                (&alice.user.id, "alice-device", &e2e::identity(1)),
                (&bob.user.id, "bob-device", &e2e::identity(2)),
            ],
        )),
    )
    .await;
    assert_eq!(encrypted.status(), reqwest::StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// User channels: permissions, feed, comments, views
// ---------------------------------------------------------------------------

#[tokio::test]
async fn channel_permission_matrix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;

    let channel = create_group(
        &client,
        &base,
        &alice.token,
        "Новости команды",
        true,
        false,
        vec![bob.user.id.clone()],
    )
    .await;
    assert!(channel.is_channel);
    assert!(!channel.comments_enabled);
    accept_first_invite(&client, &base, &bob.token).await;

    // Only the owner/admin may publish into the channel feed.
    let member_post = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "я пишу",
        None,
        None,
    )
    .await;
    assert_eq!(member_post.status(), reqwest::StatusCode::FORBIDDEN);

    let post = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "Первый пост",
        None,
        None,
    )
    .await;
    assert!(post.status().is_success(), "admin post: {}", post.status());
    let post: MessageDto = post.json().await.expect("post json");

    // Comments are off: even a well-formed comment is refused.
    let blocked_comment = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "комментарий",
        Some(&post.id),
        None,
    )
    .await;
    assert_eq!(blocked_comment.status(), reqwest::StatusCode::FORBIDDEN);

    // The admin enables comments; any member may now comment under a live post.
    let patched = client
        .patch(format!("{base}/api/chats/{}/channel", channel.id))
        .bearer_auth(&alice.token)
        .json(&UpdateChannelSettingsRequest {
            is_channel: None,
            comments_enabled: Some(true),
        })
        .send()
        .await
        .expect("patch channel");
    assert!(patched.status().is_success());
    let patched: ChatDto = patched.json().await.expect("patched json");
    assert!(patched.comments_enabled);

    // A member cannot toggle the settings.
    let member_patch = client
        .patch(format!("{base}/api/chats/{}/channel", channel.id))
        .bearer_auth(&bob.token)
        .json(&UpdateChannelSettingsRequest {
            is_channel: None,
            comments_enabled: Some(false),
        })
        .send()
        .await
        .expect("member patch");
    assert_eq!(member_patch.status(), reqwest::StatusCode::FORBIDDEN);

    let comment = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "Комментарий участника",
        Some(&post.id),
        None,
    )
    .await;
    assert!(
        comment.status().is_success(),
        "comment: {}",
        comment.status()
    );
    let comment: MessageDto = comment.json().await.expect("comment json");
    assert_eq!(comment.thread_root_id.as_deref(), Some(post.id.as_str()));

    // Commenting on a missing/foreign root is a bad request.
    let ghost = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "в пустоту",
        Some("no-such-post"),
        None,
    )
    .await;
    assert_eq!(ghost.status(), reqwest::StatusCode::BAD_REQUEST);

    // A regular group rejects a thread root: comments are a channel feature.
    let group = create_group(
        &client,
        &base,
        &alice.token,
        "Обычная группа",
        false,
        false,
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;
    let member_group_post =
        send_text(&client, &base, &bob.token, &group.id, "обычное", None, None).await;
    assert!(member_group_post.status().is_success());
    let threaded = send_text(
        &client,
        &base,
        &bob.token,
        &group.id,
        "ветка",
        Some(&post.id),
        None,
    )
    .await;
    assert_eq!(threaded.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn feed_and_comments_are_isolated_and_preview_uses_posts_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;
    let channel = create_group(
        &client,
        &base,
        &alice.token,
        "Канал",
        true,
        true,
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;

    let first: MessageDto = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "Первый",
        None,
        None,
    )
    .await
    .json()
    .await
    .expect("first json");
    let second = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "Второй",
        None,
        None,
    )
    .await
    .json::<MessageDto>()
    .await
    .expect("second json");

    let mut alice_ws = connect_ws(&base, &alice.token).await;

    let comment = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "Комментарий под первым",
        Some(&first.id),
        None,
    )
    .await;
    assert!(comment.status().is_success());
    let comment: MessageDto = comment.json().await.expect("comment json");

    // WS notifies the counter without re-sending the post.
    match next_thread_update(&mut alice_ws).await {
        ServerEvent::ThreadUpdated {
            chat_id,
            root_message_id,
            comments_count,
        } => {
            assert_eq!(chat_id, channel.id);
            assert_eq!(root_message_id, first.id);
            assert_eq!(comments_count, 1);
        }
        other => panic!("unexpected event {other:?}"),
    }

    // The feed contains only top-level posts, the first one carries the count.
    // (Accepting the invite also wrote a plaintext system line into the chat.)
    let feed = messages(&client, &base, &alice.token, &channel.id).await;
    assert!(feed.iter().all(|m| m.thread_root_id.is_none()));
    let posts: Vec<_> = feed
        .iter()
        .filter(|m| !matches!(m.kind, messeger_shared::MessageKind::System))
        .collect();
    assert_eq!(posts.len(), 2, "the comment never appears in the feed");
    assert!(posts.iter().any(|message| message.id == second.id));
    let first_view = posts.iter().find(|m| m.id == first.id).expect("first post");
    assert_eq!(first_view.comments_count, 1);

    // The comments endpoint returns exactly the thread, oldest last.
    let thread = comments(&client, &base, &alice.token, &channel.id, &first.id).await;
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].id, comment.id);
    assert_eq!(thread[0].thread_root_id.as_deref(), Some(first.id.as_str()));

    // A comment never becomes the sidebar preview.
    let card = fetch_chat(&client, &base, &bob.token, &channel.id)
        .await
        .expect("channel card");
    assert_eq!(card.last_message.as_deref(), Some("🔒 сообщение"));
    assert_eq!(card.last_message_at, second.created_at);

    // Deleting a comment drops the counter back to zero with another event.
    let deleted = client
        .delete(format!("{base}/api/messages/{}", comment.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("delete comment");
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    match next_thread_update(&mut alice_ws).await {
        ServerEvent::ThreadUpdated {
            root_message_id,
            comments_count,
            ..
        } => {
            assert_eq!(root_message_id, first.id);
            assert_eq!(comments_count, 0);
        }
        other => panic!("unexpected event {other:?}"),
    }
    let feed = messages(&client, &base, &alice.token, &channel.id).await;
    assert_eq!(
        feed.iter()
            .find(|m| m.id == first.id)
            .expect("first post")
            .comments_count,
        0
    );
}

#[tokio::test]
async fn views_are_counted_once_per_account() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;
    let channel = create_group(
        &client,
        &base,
        &alice.token,
        "Канал",
        true,
        false,
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;
    let post: MessageDto = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "Пост",
        None,
        None,
    )
    .await
    .json()
    .await
    .expect("post json");

    let mark = |token: String, ids: Vec<String>| {
        let client = client.clone();
        let base = base.clone();
        let chat_id = channel.id.clone();
        async move {
            let resp = client
                .post(format!("{base}/api/chats/{chat_id}/views"))
                .bearer_auth(token)
                .json(&messeger_shared::ChannelViewsRequest { message_ids: ids })
                .send()
                .await
                .expect("views");
            assert!(resp.status().is_success(), "views: {}", resp.status());
            resp.json::<ChannelViewsResponse>()
                .await
                .expect("views json")
        }
    };

    // Repeating the same view is a no-op; a second account adds one.
    let one = mark(bob.token.clone(), vec![post.id.clone()]).await;
    assert_eq!(one.views.len(), 1);
    assert_eq!(one.views[0].views_count, 1);
    let again = mark(bob.token.clone(), vec![post.id.clone()]).await;
    assert_eq!(again.views[0].views_count, 1);
    let two = mark(alice.token.clone(), vec![post.id.clone()]).await;
    assert_eq!(two.views[0].views_count, 2);

    // Unknown ids are silently skipped, the known one is still reported.
    let mixed = mark(
        bob.token.clone(),
        vec![post.id.clone(), "missing-post".to_string()],
    )
    .await;
    assert_eq!(mixed.views.len(), 1);
    assert_eq!(mixed.views[0].message_id, post.id);

    // The feed aggregates the same counter.
    let feed = messages(&client, &base, &bob.token, &channel.id).await;
    assert_eq!(
        feed.iter()
            .find(|m| m.id == post.id)
            .expect("post in feed")
            .views_count,
        2
    );
}

#[tokio::test]
async fn user_channel_keeps_e2e_for_posts_and_comments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;
    let channel = create_group(
        &client,
        &base,
        &alice.token,
        "Закрытый канал",
        true,
        true,
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;

    let secret = "СЕКРЕТНЫЙ ПОСТ КАНАЛА";
    let post = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "",
        None,
        Some(e2e::encrypt_text(
            &channel.id,
            secret,
            &[
                (&alice.user.id, "alice-device", &e2e::identity(1)),
                (&bob.user.id, "bob-device", &e2e::identity(2)),
            ],
        )),
    )
    .await;
    assert!(post.status().is_success(), "e2e post: {}", post.status());
    let post: MessageDto = post.json().await.expect("post json");
    assert!(post.body.is_none(), "server never stores the plaintext");
    assert!(post.e2e.is_some());

    let comment = send_text(
        &client,
        &base,
        &bob.token,
        &channel.id,
        "",
        Some(&post.id),
        Some(e2e::encrypt_text(
            &channel.id,
            "Комментарий канала",
            &[
                (&alice.user.id, "alice-device", &e2e::identity(1)),
                (&bob.user.id, "bob-device", &e2e::identity(2)),
            ],
        )),
    )
    .await;
    assert!(comment.status().is_success());
    let comment: MessageDto = comment.json().await.expect("comment json");
    assert!(comment.body.is_none());
    assert_eq!(comment.thread_root_id.as_deref(), Some(post.id.as_str()));

    let feed = messages(&client, &base, &bob.token, &channel.id).await;
    let feed: Vec<_> = feed
        .into_iter()
        .filter(|m| !matches!(m.kind, messeger_shared::MessageKind::System))
        .collect();
    assert_eq!(feed.len(), 1);
    assert!(feed[0].body.is_none());
    assert!(feed[0].e2e.is_some());
    assert!(
        !serde_json::to_string(&feed[0])
            .unwrap_or_default()
            .contains(secret),
        "plaintext never reaches the wire"
    );

    let thread = comments(&client, &base, &alice.token, &channel.id, &post.id).await;
    assert_eq!(thread.len(), 1);
    assert!(thread[0].body.is_none());
    assert!(thread[0].e2e.is_some());

    // The service line is a plaintext marker, not the message text.
    let card = fetch_chat(&client, &base, &bob.token, &channel.id)
        .await
        .expect("channel card");
    assert_eq!(card.last_message.as_deref(), Some("🔒 сообщение"));
    assert_ne!(card.last_message_at, 0);
}

#[tokio::test]
async fn local_chats_require_encryption_except_for_system_events() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let alice = register(&client, &base, "alice", Some(1)).await;
    let bob = register(&client, &base, "bob", Some(2)).await;
    let post = |path: &str| {
        client
            .post(format!("{base}/api/{path}"))
            .bearer_auth(&alice.token)
    };
    let direct = post("chats")
        .json(&serde_json::json!({"peer_username":"bob"}))
        .send()
        .await
        .unwrap()
        .json::<ChatDto>()
        .await
        .unwrap();
    let saved = post("chats/saved")
        .send()
        .await
        .unwrap()
        .json::<ChatDto>()
        .await
        .unwrap();
    let group = create_group(
        &client,
        &base,
        &alice.token,
        "Group",
        false,
        false,
        vec![bob.user.id.clone()],
    )
    .await;
    accept_first_invite(&client, &base, &bob.token).await;
    assert!(messages(&client, &base, &alice.token, &group.id)
        .await
        .iter()
        .any(|m| m.kind == messeger_shared::MessageKind::System
            && m.body.as_deref().is_some_and(|s| !s.is_empty())
            && m.e2e.is_none()));
    let channel = create_group(
        &client,
        &base,
        &alice.token,
        "Channel",
        true,
        true,
        vec![bob.user.id.clone()],
    )
    .await;
    let root = send_text(
        &client,
        &base,
        &alice.token,
        &channel.id,
        "root",
        None,
        None,
    )
    .await
    .json::<MessageDto>()
    .await
    .unwrap();
    let edit = client
        .patch(format!("{base}/api/messages/{}", root.id))
        .bearer_auth(&alice.token)
        .json(&serde_json::json!({"body": "plaintext"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edit.status(), reqwest::StatusCode::BAD_REQUEST);
    for (chat, thread) in [
        (&direct, None),
        (&group, None),
        (&saved, None),
        (&channel, None),
        (&channel, Some(&root.id)),
    ] {
        let response = post("messages")
            .json(
                &serde_json::json!({"chat_id":chat.id,"body":"plaintext","thread_root_id":thread}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{:?} channel={} thread={thread:?}",
            chat.kind,
            chat.is_channel
        );
    }
    let form = reqwest::multipart::Form::new()
        .text("chat_id", direct.id.clone())
        .text("kind", "file")
        .part(
            "file",
            reqwest::multipart::Part::bytes(b"plaintext".to_vec()),
        );
    assert_eq!(
        post("media/upload")
            .multipart(form)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    let init = serde_json::json!({"chat_id":direct.id, "message_id":"plain-file", "kind":"file", "mime":"text/plain", "size_bytes":9, "chunk_count":1});
    assert_eq!(
        post("media/uploads/init")
            .json(&init)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
}
