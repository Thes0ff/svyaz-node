//! Client-core channel behaviour against a real relay.
//!
//! Stage 1 is the data plane: engines must store the channel flags, keep
//! comments out of the feed, ingest official posts as plaintext and keep user
//! channels fully end-to-end encrypted.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server, ServerConfig};
use messeger_shared::{LoginRequest, LoginResponse, OfficialNewsRequest, OfficialNewsResponse};
use std::path::Path;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

fn official_config(dir: &Path) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.official_channel = true;
    config.official_channel_admins = vec!["alice".to_string()];
    config
}

async fn admin_token(base: &str, username: &str) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: "password-123".to_string(),
            public_key: None,
            device_name: Some("admin-cli".to_string()),
            device_id: None,
            no_device: true,
        })
        .send()
        .await
        .expect("admin login");
    assert!(resp.status().is_success(), "admin login: {}", resp.status());
    let login: LoginResponse = resp.json().await.expect("admin login json");
    login.token
}

fn server_body(server_dir: &Path, message_id: &str) -> Option<String> {
    let conn = rusqlite::Connection::open(server_dir.join("server.db")).expect("server db");
    conn.query_row(
        "SELECT body FROM messages WHERE id = ?1",
        rusqlite::params![message_id],
        |row| row.get::<_, Option<String>>(0),
    )
    .expect("message row")
}

#[tokio::test]
async fn official_news_is_plaintext_and_enrolled_automatically() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(official_config(server_dir.path()))
        .await
        .expect("spawn");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");

    let channel = alice
        .list_chats()
        .expect("chats")
        .into_iter()
        .find(|chat| chat.is_official)
        .expect("official channel is enrolled at registration");
    assert!(channel.is_channel);
    assert!(channel.comments_enabled);
    assert_eq!(channel.title, "Объявления узла");

    // The second account joins too.
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let bob = engine(bob_dir.path(), "bob_phone", url.clone());
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    assert!(bob
        .list_chats()
        .expect("bob chats")
        .iter()
        .any(|chat| chat.is_official && chat.id == channel.id));

    // Server admin publishes through the public endpoint.
    let token = admin_token(&url, "alice").await;
    let resp = reqwest::Client::new()
        .post(format!("{url}/api/admin/official-news"))
        .bearer_auth(token)
        .json(&OfficialNewsRequest {
            text: "Новая версия уже доступна".to_string(),
            title: Some("Обновление".to_string()),
            pin: false,
        })
        .send()
        .await
        .expect("publish");
    assert!(resp.status().is_success(), "publish: {}", resp.status());
    let news: OfficialNewsResponse = resp.json().await.expect("news json");

    // Both engines ingest the post as plaintext (no decrypt attempt).
    for (name, engine) in [("alice", &alice), ("bob", &bob)] {
        engine.sync_all().await.expect("sync");
        let feed = engine.messages(&channel.id, 100).expect("messages");
        let post = feed
            .iter()
            .find(|message| message.id == news.message_id)
            .unwrap_or_else(|| panic!("{name} sees the official post"));
        assert_eq!(
            post.body.as_deref(),
            Some("**Обновление**\nНовая версия уже доступна")
        );
        assert!(post.decrypt_error.is_none(), "official posts never decrypt");
        assert!(!post.encrypted);
        assert!(post.thread_root_id.is_none());
    }
    assert_eq!(
        server_body(server_dir.path(), &news.message_id).as_deref(),
        Some("**Обновление**\nНовая версия уже доступна"),
        "the official channel is public by design"
    );

    // Views are idempotent and land in the local counter.
    let first = bob
        .mark_channel_views(&channel.id, std::slice::from_ref(&news.message_id))
        .await
        .expect("views");
    assert_eq!(first[0].views_count, 1);
    let second = bob
        .mark_channel_views(&channel.id, std::slice::from_ref(&news.message_id))
        .await
        .expect("views again");
    assert_eq!(second[0].views_count, 1);
    let post = bob
        .message(&news.message_id)
        .expect("message")
        .expect("stored post");
    assert_eq!(post.views_count, 1);
}

#[tokio::test]
async fn official_channel_sits_above_saved_and_never_archives() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(official_config(server_dir.path()))
        .await
        .expect("spawn");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");

    let official = alice
        .list_chats()
        .expect("chats")
        .into_iter()
        .find(|chat| chat.is_official)
        .expect("official channel is enrolled at registration");

    // “Избранное” gets a fresh note, so it wins on recency; the official channel
    // must still be the first row because its rank is fixed.
    let saved = alice.create_saved_chat().await.expect("saved chat");
    alice
        .send_text(&saved.id, "заметка", None)
        .await
        .expect("save a note");

    let chats = alice.list_chats().expect("chats");
    assert_eq!(
        chats[0].id, official.id,
        "the official channel is the very first row"
    );
    assert_eq!(chats[1].id, saved.id, "“Избранное” comes second");
    assert_eq!(chats[1].kind, "saved");
    assert!(
        chats[0].last_message_at <= chats[1].last_message_at,
        "rank wins over the newer note: {} vs {}",
        chats[0].last_message_at,
        chats[1].last_message_at
    );

    // Pinning is a no-op: the rank is already fixed and the pin mark is drawn
    // for `is_official` anyway.
    let pinned = alice
        .set_chat_pinned_chat(&official.id, true)
        .expect("pin is a no-op");
    assert!(pinned.is_official);
    assert!(
        !pinned.is_pinned_chat,
        "official channel is not user-pinned"
    );

    // Archiving is refused, and the row stays visible in the normal list.
    let err = alice
        .set_chat_archived(&official.id, true)
        .expect_err("official channel cannot be archived");
    assert!(
        err.to_string().contains("официальный канал"),
        "unexpected error: {err}"
    );
    let row = alice
        .list_chats()
        .expect("chats")
        .into_iter()
        .find(|chat| chat.id == official.id)
        .expect("official row still stored");
    assert!(!row.is_archived);

    // Un-archiving is harmless (keeps the flag at 0 for already-clean rows).
    alice
        .set_chat_archived(&official.id, false)
        .expect("unarchive is allowed");
}

#[tokio::test]
async fn user_channel_posts_and_comments_stay_encrypted_for_engines() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let alice = engine(alice_dir.path(), "alice_pc", url.clone());
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");

    let bob_dir = tempfile::tempdir().expect("bob dir");
    let bob = engine(bob_dir.path(), "bob_phone", url.clone());
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let bob_id = bob.current_user().expect("bob me").id;

    let channel = alice
        .create_group_chat_with_flags("Закрытый канал", None, &[bob_id], true, true)
        .await
        .expect("create channel");
    assert!(channel.is_channel && channel.comments_enabled && !channel.is_official);
    assert_eq!(channel.role, messeger_shared::ChatMemberRole::Admin);

    let invite = bob.group_invites().await.expect("invites").remove(0);
    bob.accept_group_invite(&invite.id).await.expect("accept");

    let post = alice
        .send_text(&channel.id, "Секретный пост", None)
        .await
        .expect("post");
    assert_eq!(post.body.as_deref(), Some("Секретный пост"));
    assert!(post.thread_root_id.is_none());

    // Bob pulls the history and decrypts the user-channel post locally.
    bob.sync_all().await.expect("bob sync");
    let feed = bob.messages(&channel.id, 100).expect("feed");
    let visible = feed
        .iter()
        .find(|message| message.id == post.id)
        .expect("bob sees the post");
    assert_eq!(visible.body.as_deref(), Some("Секретный пост"));
    assert!(visible.decrypt_error.is_none());
    assert_eq!(
        server_body(server_dir.path(), &post.id),
        None,
        "user channels stay E2E: no plaintext on the relay"
    );

    // Bob comments; Alice reads the thread back through the engine.
    let comment = bob
        .send_post_comment(&channel.id, &post.id, "Комментарий", None)
        .await
        .expect("comment");
    assert_eq!(comment.thread_root_id.as_deref(), Some(post.id.as_str()));
    assert_eq!(server_body(server_dir.path(), &comment.id), None);

    let thread = alice
        .get_post_comments(&channel.id, &post.id, None)
        .await
        .expect("comments");
    assert_eq!(thread.len(), 1);
    assert_eq!(thread[0].id, comment.id);
    assert_eq!(thread[0].body.as_deref(), Some("Комментарий"));

    // The feed itself never mixes comments in.
    let feed = alice.messages(&channel.id, 100).expect("feed");
    assert!(feed.iter().all(|message| message.thread_root_id.is_none()));
    assert!(!feed.iter().any(|message| message.id == comment.id));
    let post_row = feed
        .iter()
        .find(|message| message.id == post.id)
        .expect("post");
    assert_eq!(post_row.comments_count, 1);
}
