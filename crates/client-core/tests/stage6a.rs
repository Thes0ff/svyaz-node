//! Stage 6A integration coverage against a real relay server:
//! replies, E2E edits, delete-for-me / delete-for-everyone, reactions,
//! group management (rename/add/kick/roles/admin transfer), arbitrary files
//! (server blindness + LRU eviction) and on-device plaintext search.

use base64::Engine as _;
use messeger_client_core::{Engine, EngineConfig, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{ChatMemberRole, MediaKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

fn server_conn(dir: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(dir.join("server.db")).expect("open server db")
}

fn relay_files(server_dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(server_dir.join("blobs"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default()
}

/// Poll a synchronous probe (DB/engine reads) until it yields a value.
async fn wait_until<T, F>(what: &str, mut probe: F) -> T
where
    F: FnMut() -> Option<T>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_relay(server_dir: &Path, want_files: bool, what: &str) -> Vec<PathBuf> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let files = relay_files(server_dir);
        if files.is_empty() != want_files {
            return files;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn find(list: Vec<MessageView>, id: &str) -> Option<MessageView> {
    list.into_iter().find(|m| m.id == id)
}

#[tokio::test]
async fn reply_edit_and_reactions_roundtrip() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    let bob_user = bob
        .register("bob", "password-123", None, None)
        .await
        .expect("bob login");

    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");

    // -- reply -------------------------------------------------------------
    let original = alice
        .send_text(&chat.id, "исходное сообщение", None)
        .await
        .expect("send original");
    let original_id = original.id.clone();
    wait_until("bob receives original", || {
        bob.message(&original_id).unwrap()
    })
    .await;

    let reply = alice
        .send_text(&chat.id, "это ответ", Some(&original_id))
        .await
        .expect("send reply");
    assert_eq!(
        reply.reply_to_message_id.as_deref(),
        Some(original_id.as_str()),
        "sender keeps the quoted id"
    );
    let bob_reply = wait_until("bob receives reply", || {
        bob.messages(&chat.id, 100)
            .unwrap()
            .into_iter()
            .find(|m| m.body.as_deref() == Some("это ответ"))
    })
    .await;
    assert_eq!(
        bob_reply.reply_to_message_id.as_deref(),
        Some(original_id.as_str()),
        "reply id survives the E2E envelope"
    );

    // Quoting a message from a different chat (or a ghost id) is rejected.
    assert!(
        alice
            .send_text(&chat.id, "ответ в пустоту", Some("no-such-message"))
            .await
            .is_err(),
        "server must validate the quoted message"
    );

    // -- E2E edit ----------------------------------------------------------
    let envelope_before: String = server_conn(server_dir.path())
        .query_row(
            "SELECT e2e_envelope FROM messages WHERE id = ?1",
            [&original_id],
            |row| row.get(0),
        )
        .expect("envelope before edit");

    let edited = alice
        .edit_message(&original_id, "обновлённый текст")
        .await
        .expect("author edit");
    assert_eq!(edited.body.as_deref(), Some("обновлённый текст"));
    assert!(edited.edited_at.is_some(), "edit is stamped");

    let bob_edited = wait_until("bob decrypts the edit", || {
        bob.message(&original_id)
            .unwrap()
            .filter(|m| m.body.as_deref() == Some("обновлённый текст"))
    })
    .await;
    assert!(bob_edited.encrypted, "edit keeps the E2E envelope");
    assert!(bob_edited.edited_at.is_some(), "receiver mirrors edited_at");

    {
        let conn = server_conn(server_dir.path());
        let body: Option<String> = conn
            .query_row(
                "SELECT body FROM messages WHERE id = ?1",
                [&original_id],
                |row| row.get(0),
            )
            .expect("edited body");
        assert!(body.is_none(), "server body must stay NULL after an edit");
        let envelope_after: String = conn
            .query_row(
                "SELECT e2e_envelope FROM messages WHERE id = ?1",
                [&original_id],
                |row| row.get(0),
            )
            .expect("envelope after edit");
        assert_ne!(
            envelope_before, envelope_after,
            "edit must replace the ciphertext"
        );
        assert!(envelope_after.contains("wrapped_keys"));
    }

    // Only the author may edit, and only text messages.
    assert!(
        bob.edit_message(&original_id, "взлом").await.is_err(),
        "a recipient cannot edit someone else's message"
    );

    // -- reactions ---------------------------------------------------------
    let reactions = bob
        .toggle_reaction(&original_id, "👍")
        .await
        .expect("bob reacts");
    assert_eq!(reactions.len(), 1);
    assert_eq!(reactions[0].emoji, "👍");
    assert!(reactions[0].user_ids.contains(&bob_user.id));

    let alice_sees = wait_until("alice sees bob's reaction", || {
        alice
            .message(&original_id)
            .unwrap()
            .filter(|m| !m.reactions.is_empty())
    })
    .await;
    assert_eq!(alice_sees.reactions[0].emoji, "👍");
    assert!(alice_sees.reactions[0].user_ids.contains(&bob_user.id));

    let removed = bob
        .toggle_reaction(&original_id, "👍")
        .await
        .expect("toggle off");
    assert!(removed.is_empty(), "second tap removes the reaction");
    wait_until("alice sees the reaction removed", || {
        alice
            .message(&original_id)
            .unwrap()
            .filter(|m| m.reactions.is_empty())
    })
    .await;

    assert!(
        bob.toggle_reaction(&original_id, "👎").await.is_err(),
        "only quick reactions are accepted"
    );

    // Reactions are stored per message and survive a fresh fetch.
    bob.toggle_reaction(&original_id, "🔥")
        .await
        .expect("react");
    let reloaded = find(bob.messages(&chat.id, 100).unwrap(), &original_id).expect("reloaded");
    assert_eq!(reloaded.reactions[0].emoji, "🔥");
}

#[tokio::test]
async fn delete_for_me_and_for_everyone() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");

    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");

    // -- delete for me keeps the message for everyone else -----------------
    let mine = alice
        .send_text(&chat.id, "удалить только у меня", None)
        .await
        .expect("send");
    wait_until("bob receives", || bob.message(&mine.id).unwrap()).await;

    bob.delete_message(&mine.id, false)
        .await
        .expect("delete for me");
    assert!(
        bob.message(&mine.id).unwrap().is_none(),
        "row dropped locally"
    );
    assert!(
        alice.message(&mine.id).unwrap().is_some(),
        "author still sees the message"
    );
    {
        let deleted: i64 = server_conn(server_dir.path())
            .query_row(
                "SELECT deleted FROM messages WHERE id = ?1",
                [&mine.id],
                |row| row.get(0),
            )
            .expect("row");
        assert_eq!(deleted, 0, "delete-for-me must not touch the relay");
    }

    // -- delete for everyone clears the text on both devices ---------------
    let shared = alice
        .send_text(&chat.id, "удалить для всех", None)
        .await
        .expect("send");
    wait_until("bob receives", || bob.message(&shared.id).unwrap()).await;

    alice
        .delete_message(&shared.id, true)
        .await
        .expect("delete for everyone");
    wait_until("bob drops the deleted message", || {
        bob.message(&shared.id).unwrap().is_none().then_some(())
    })
    .await;
    assert!(alice.message(&shared.id).unwrap().is_none());
    {
        let conn = server_conn(server_dir.path());
        let (deleted, body, envelope): (i64, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT deleted, body, e2e_envelope FROM messages WHERE id = ?1",
                [&shared.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("deleted row");
        assert_eq!(deleted, 1);
        assert!(body.is_none(), "plaintext body (if any) is wiped");
        assert!(envelope.is_none(), "ciphertext is wiped");
    }

    // -- media deletion purges the recipient's cache -----------------------
    let payload = vec![0x5Au8; 200_000];
    let media = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "cached.bin".into(),
            "application/octet-stream".into(),
            payload,
            None,
            None,
        )
        .await
        .expect("send media");

    let cached_path = wait_until("bob caches the file", || {
        bob.db()
            .media_row_by_message(&media.id)
            .unwrap()
            .map(|row| row.local_path)
    })
    .await;
    assert!(Path::new(&cached_path).exists(), "file is on disk");
    let bytes_before = bob.storage_stats().expect("stats").total_bytes;

    alice
        .delete_message(&media.id, true)
        .await
        .expect("delete media for everyone");
    wait_until("bob drops the cached media row", || {
        bob.message(&media.id).unwrap().is_none().then_some(())
    })
    .await;
    assert!(
        !Path::new(&cached_path).exists(),
        "delete-for-everyone must unlink the cached file"
    );
    assert_eq!(
        bob.media_payload(&media.id).expect("payload").status,
        "missing"
    );
    assert!(
        bob.storage_stats().expect("stats").total_bytes < bytes_before,
        "used-bytes counter drops after the purge"
    );

    // -- an undelivered relay blob is unlinked on delete-for-everyone ----
    bob.stop_ws();

    let pending = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "pending.bin".into(),
            "application/octet-stream".into(),
            vec![0x33u8; 64_000],
            None,
            None,
        )
        .await
        .expect("send media");
    let blobs = wait_relay(server_dir.path(), true, "a relay blob").await;
    assert!(!blobs.is_empty());

    alice
        .delete_message(&pending.id, true)
        .await
        .expect("delete pending media");
    let pending_media_id = pending.media_id.clone().expect("media id");
    wait_until("the pending blob to be marked deleted", || {
        server_conn(server_dir.path())
            .query_row(
                "SELECT status FROM media_blobs WHERE media_id = ?1",
                [&pending_media_id],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|status| status == "deleted")
    })
    .await;

    let status: String = server_conn(server_dir.path())
        .query_row(
            "SELECT status FROM media_blobs WHERE media_id = ?1",
            [&pending.media_id.clone().expect("media id")],
            |row| row.get(0),
        )
        .expect("media status");
    assert_eq!(status, "deleted");
}

#[tokio::test]
async fn group_management_roles_and_admin_transfer() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let charlie_dir = tempfile::tempdir().expect("charlie dir");
    let dave_dir = tempfile::tempdir().expect("dave dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    let charlie = engine(charlie_dir.path(), "charlie", url.clone());
    let dave = engine(dave_dir.path(), "dave", url);

    let alice_user = alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    let bob_user = bob
        .register("bob", "password-123", None, None)
        .await
        .expect("bob login");
    let charlie_user = charlie
        .register("charlie", "password-123", None, None)
        .await
        .expect("charlie login");
    let dave_user = dave
        .register("dave", "password-123", None, None)
        .await
        .expect("dave login");

    let group = alice
        .create_group_chat(
            "Stage 6A",
            None,
            &[bob_user.id.clone(), charlie_user.id.clone()],
        )
        .await
        .expect("create group");
    let gid = group.id.clone();
    for member in [&bob, &charlie] {
        let invite = member
            .group_invites()
            .await
            .expect("member invites")
            .into_iter()
            .find(|i| i.chat_id == gid)
            .expect("group invite");
        member
            .accept_group_invite(&invite.id)
            .await
            .expect("accept group invite");
    }
    bob.sync_all().await.expect("bob sync");
    charlie.sync_all().await.expect("charlie sync");

    // -- rename + system line ---------------------------------------------
    let renamed = alice
        .rename_chat(&gid, "Переименованная")
        .await
        .expect("admin rename");
    assert_eq!(renamed.title, "Переименованная");

    wait_until("bob sees the new title", || {
        bob.list_chats()
            .unwrap()
            .into_iter()
            .find(|c| c.id == gid && c.title == "Переименованная")
    })
    .await;

    let system = wait_until("rename system message", || {
        bob.messages(&gid, 100).unwrap().into_iter().find(|m| {
            m.kind == "system"
                && m.body
                    .as_deref()
                    .is_some_and(|body| body.contains("Переименованная"))
        })
    })
    .await;
    assert_eq!(system.sender_id, alice_user.id, "sender = actor");
    assert!(!system.encrypted, "server-generated events stay public");
    assert!(
        system.body.as_deref().unwrap().contains(
            if messeger_server::setup::language_is_russian() {
                "изменил"
            } else {
                "changed the group name"
            }
        ),
        "system text explains the rename: {:?}",
        system.body
    );

    // -- plain members are locked out of admin actions ---------------------
    assert!(
        bob.rename_chat(&gid, "hack").await.is_err(),
        "member cannot rename"
    );
    assert!(
        bob.add_member(&gid, "dave").await.is_err(),
        "member cannot add"
    );
    assert!(
        bob.kick_member(&gid, &charlie_user.id).await.is_err(),
        "member cannot kick"
    );
    assert!(
        bob.set_member_role(&gid, &charlie_user.id, ChatMemberRole::Admin)
            .await
            .is_err(),
        "member cannot promote"
    );

    // -- add a member: they must decrypt messages sent afterwards ----------
    alice
        .add_member(&gid, "dave")
        .await
        .expect("admin adds dave");
    let dave_invite = dave
        .group_invites()
        .await
        .expect("dave invites")
        .into_iter()
        .find(|i| i.chat_id == gid)
        .expect("dave group invite");
    dave.accept_group_invite(&dave_invite.id)
        .await
        .expect("dave accepts");
    wait_until("dave sees the group", || {
        dave.list_chats().unwrap().into_iter().find(|c| c.id == gid)
    })
    .await;

    let after_add = alice
        .send_text(&gid, "привет новому участнику", None)
        .await
        .expect("send after add");
    let dave_got = wait_until("dave decrypts the new message", || {
        dave.message(&after_add.id)
            .unwrap()
            .filter(|m| m.body.as_deref() == Some("привет новому участнику"))
    })
    .await;
    assert!(dave_got.encrypted, "new member reads the same E2E envelope");

    // -- kick: the removed member loses the chat and cannot send -----------
    alice
        .kick_member(&gid, &charlie_user.id)
        .await
        .expect("admin kicks charlie");
    wait_until("charlie loses the chat", || {
        (!charlie.list_chats().unwrap().iter().any(|c| c.id == gid)).then_some(())
    })
    .await;
    assert!(
        charlie
            .send_text(&gid, "я всё ещё тут", None)
            .await
            .is_err(),
        "kicked member cannot send into the group"
    );

    let after_kick = alice
        .send_text(&gid, "после исключения", None)
        .await
        .expect("send after kick");
    let bob_got = wait_until("bob decrypts after kick", || {
        bob.message(&after_kick.id)
            .unwrap()
            .filter(|m| m.body.as_deref() == Some("после исключения"))
    })
    .await;
    assert!(bob_got.encrypted);

    // Charlie's local history is gone and no event reaches him any more.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        charlie.message(&after_kick.id).unwrap().is_none(),
        "kicked member receives no new messages"
    );

    // -- last admin leaves -> admin transfers to the earliest member -------
    let pair = alice
        .create_group_chat("Передача прав", None, std::slice::from_ref(&bob_user.id))
        .await
        .expect("create transfer group");
    let pair_id = pair.id.clone();
    let pair_invite = bob
        .group_invites()
        .await
        .expect("pair invites")
        .into_iter()
        .find(|i| i.chat_id == pair_id)
        .expect("pair invite");
    bob.accept_group_invite(&pair_invite.id)
        .await
        .expect("bob accepts pair invite");
    bob.sync_all().await.expect("bob sync pair");

    // The only admin cannot demote themselves.
    assert!(
        alice
            .set_member_role(&pair_id, &alice_user.id, ChatMemberRole::Member)
            .await
            .is_err(),
        "last admin cannot be demoted"
    );

    alice.leave_group(&pair_id).await.expect("alice leaves");
    wait_until("alice drops the group", || {
        (!alice.list_chats().unwrap().iter().any(|c| c.id == pair_id)).then_some(())
    })
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let info = bob.chat_e2e_info(&pair_id).await.expect("e2e info");
        let role = info
            .members
            .iter()
            .find(|m| m.user_id == bob_user.id)
            .map(|m| m.role.clone());
        if role.as_deref() == Some("admin") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "bob never became admin: {role:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // -- the last member leaving closes the group entirely -----------------
    bob.leave_group(&pair_id).await.expect("bob leaves");
    wait_until("bob drops the closed group", || {
        (!bob.list_chats().unwrap().iter().any(|c| c.id == pair_id)).then_some(())
    })
    .await;
    let rows: i64 = server_conn(server_dir.path())
        .query_row(
            "SELECT COUNT(*) FROM chats WHERE id = ?1",
            [&pair_id],
            |r| r.get(0),
        )
        .expect("chat count");
    assert_eq!(rows, 0, "an empty group is deleted on the relay");

    let _ = dave_user;
}

#[tokio::test]
async fn arbitrary_files_stay_private_and_are_cache_managed() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");

    let chat = alice.create_chat("bob").await.expect("create chat");
    bob.sync_all().await.expect("bob sync");
    bob.stop_ws();

    let filename = "super-secret-plan.pdf";
    let marker = b"FILE-PLAINTEXT-MARKER-STAGE6A";
    let mut original = marker.to_vec();
    original.extend(std::iter::repeat_n(0x42u8, 120_000));

    let file = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            filename.to_string(),
            "application/pdf".to_string(),
            original.clone(),
            None,
            Some("подпись к файлу"),
        )
        .await
        .expect("send arbitrary file");

    // The permanent store is holding only opaque ciphertext for this message.
    let media_id = file.media_id.clone().expect("server media id");
    let blob_path = PathBuf::from(
        server_conn(server_dir.path())
            .query_row(
                "SELECT tmp_path FROM media_blobs WHERE media_id = ?1",
                [&media_id],
                |row| row.get::<_, String>(0),
            )
            .expect("blob path"),
    );
    let stored = std::fs::read(&blob_path).expect("read relay blob");
    assert!(
        !stored
            .windows(filename.len())
            .any(|w| w == filename.as_bytes()),
        "filename must never reach the relay"
    );
    assert!(
        !stored.windows(marker.len()).any(|w| w == marker),
        "file content must be ciphertext in the relay"
    );

    {
        let conn = server_conn(server_dir.path());
        let (mime, rel_path): (String, String) = conn
            .query_row(
                "SELECT mime, tmp_path FROM media_blobs WHERE media_id = ?1",
                [&media_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("media row");
        assert_eq!(mime, "application/octet-stream", "real MIME stays hidden");
        assert!(
            !rel_path.contains(filename),
            "relay path is an opaque uuid: {rel_path}"
        );

        let blob_text: String = conn
            .query_row(
                "SELECT COALESCE(body, '') || COALESCE(e2e_envelope, '') || kind
                 FROM messages WHERE id = ?1",
                [&file.id],
                |row| row.get(0),
            )
            .expect("message text");
        assert!(
            !blob_text.contains(filename),
            "DB rows must not contain the filename"
        );
        assert!(
            !blob_text.contains("super-secret"),
            "no plaintext file name leaks into SQLite"
        );
    }

    // Bob comes back, syncs and decrypts the original bytes and real MIME.
    bob.start_ws();
    bob.sync_all().await.expect("bob sync file");
    let received = wait_until("bob caches the file", || {
        bob.message(&file.id)
            .unwrap()
            .filter(|m| m.media_state == "local" && m.media_name.as_deref() == Some(filename))
    })
    .await;
    assert_eq!(received.kind, "media");
    assert_eq!(received.media_kind.as_deref(), Some("file"));
    assert_eq!(received.media_mime.as_deref(), Some("application/pdf"));
    assert_eq!(received.body.as_deref(), Some("подпись к файлу"));

    let payload = bob.media_payload(&file.id).expect("bob payload");
    assert_eq!(payload.status, "local");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.data_b64.expect("base64"))
        .expect("decode");
    assert_eq!(bytes, original, "bob recovers the exact file bytes");

    let stats = bob.storage_stats().expect("stats");
    let files_usage = stats
        .by_kind
        .iter()
        .find(|usage| usage.kind == "file")
        .expect("file category in storage settings");
    assert_eq!(files_usage.label, "Файлы");
    assert!(files_usage.bytes >= original.len() as u64);

    // -- LRU: over the limit the oldest file is evicted, rows survive ------
    bob.set_cache_limit(5 * 1024 * 1024).expect("5 MiB limit");

    let big_a = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "a.bin".into(),
            "application/octet-stream".into(),
            vec![0x11u8; 2_800_000],
            None,
            None,
        )
        .await
        .expect("send file a");
    wait_until("bob caches a.bin", || {
        bob.message(&big_a.id)
            .unwrap()
            .filter(|m| m.media_state == "local")
    })
    .await;

    let big_b = alice
        .send_media(
            &chat.id,
            MediaKind::File,
            "b.bin".into(),
            "application/octet-stream".into(),
            vec![0x22u8; 2_800_000],
            None,
            None,
        )
        .await
        .expect("send file b");
    wait_until("bob caches b.bin", || {
        bob.message(&big_b.id)
            .unwrap()
            .filter(|m| m.media_state == "local")
    })
    .await;

    assert_eq!(
        bob.media_payload(&big_b.id).expect("b payload").status,
        "local",
        "the newest file is protected from eviction"
    );
    wait_until("a.bin is evicted", || {
        (bob.media_payload(&big_a.id).expect("a payload").status == "evicted").then_some(())
    })
    .await;

    let stats = bob.storage_stats().expect("stats after eviction");
    assert!(stats.total_bytes <= 5 * 1024 * 1024);
    assert!(stats.evicted_count >= 1);
}

#[tokio::test]
async fn local_search_matches_decrypted_text_and_skips_deleted() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let charlie_dir = tempfile::tempdir().expect("charlie dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    let charlie = engine(charlie_dir.path(), "charlie", url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("alice login");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob login");
    charlie
        .register("charlie", "password-123", None, None)
        .await
        .expect("charlie login");

    let chat_bob = alice.create_chat("bob").await.expect("chat bob");
    let chat_charlie = alice.create_chat("charlie").await.expect("chat charlie");
    bob.sync_all().await.expect("bob sync");

    let alpha = alice
        .send_text(&chat_bob.id, "Уникальный Секрет Альфа", None)
        .await
        .expect("send alpha");
    let beta = alice
        .send_text(&chat_charlie.id, "Секрет Бета", None)
        .await
        .expect("send beta");

    // Chat-scoped and global, case-insensitive scanning on the sender.
    let scoped = alice
        .search_messages(Some(&chat_bob.id), "секрет", 50)
        .expect("scoped search");
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].message_id, alpha.id);
    assert_eq!(scoped[0].chat_id, chat_bob.id);

    let global = alice
        .search_messages(None, "СЕКРЕТ", 50)
        .expect("global search");
    assert_eq!(global.len(), 2, "both chats match: {global:?}");
    assert!(global.iter().any(|hit| hit.chat_id == chat_charlie.id));

    assert!(
        alice.search_messages(None, "   ", 50).unwrap().is_empty(),
        "blank query is not a scan"
    );

    // The recipient searches decrypted plaintext that never left the device.
    let bob_hits = wait_until("bob indexes the decrypted text", || {
        let hits = bob
            .search_messages(Some(&chat_bob.id), "секрет", 50)
            .unwrap();
        (!hits.is_empty()).then_some(hits)
    })
    .await;
    assert_eq!(bob_hits[0].snippet, "Уникальный Секрет Альфа");

    // Delete-for-me removes it from that device's index only.
    bob.delete_message(&alpha.id, false)
        .await
        .expect("delete for me");
    assert!(
        bob.search_messages(Some(&chat_bob.id), "секрет", 50)
            .unwrap()
            .is_empty(),
        "deleted-for-me text is not searchable"
    );
    assert_eq!(
        alice
            .search_messages(Some(&chat_bob.id), "секрет", 50)
            .unwrap()
            .len(),
        1,
        "the author still finds it"
    );

    // Delete-for-everyone drops the hit for the author too.
    alice
        .delete_message(&beta.id, true)
        .await
        .expect("delete beta for everyone");
    let remaining = alice.search_messages(None, "секрет", 50).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].chat_id, chat_bob.id);
}
