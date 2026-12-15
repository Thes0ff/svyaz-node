//! Server-side "blind relay" guarantees:
//! * `messages.body` never contains plaintext for an E2E message;
//! * `blobs` only ever holds opaque ciphertext (no JPEG/WebM signatures);
//! * the relay cannot learn the real MIME type.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, ChatKind, ChatMemberKey, CreateGroupChatRequest, E2eEnvelope, GroupInviteDto,
    LoginRequest, LoginResponse, MessageDto, RegisterRequest, SendTextRequest, WrappedKey,
    E2E_VERSION,
};
use reqwest::multipart::{Form, Part};
use sha2::Digest;

fn key_b64(seed: u8) -> String {
    B64.encode([seed; 32])
}

fn envelope(recipients: &[String]) -> E2eEnvelope {
    E2eEnvelope {
        e2e_version: E2E_VERSION,
        ephemeral_public: key_b64(7),
        // Random-looking opaque bytes, definitely not a JPEG/WebM header.
        ciphertext: B64.encode(vec![0x9e; 512]),
        nonce: B64.encode([3u8; 24]),
        wrapped_keys: recipients
            .iter()
            .map(|id| WrappedKey {
                user_id: id.clone(),
                device_id: None,
                wrapped_key: B64.encode(vec![0x42; 48]),
                key_nonce: B64.encode([4u8; 24]),
            })
            .collect(),
    }
}

async fn login(client: &reqwest::Client, base: &str, username: &str, seed: u8) -> LoginResponse {
    const PASSWORD: &str = "password-123";
    let reg = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: Some(key_b64(seed)),
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: None,
        })
        .send()
        .await
        .expect("register request");
    if reg.status() == reqwest::StatusCode::CONFLICT {
        let resp = client
            .post(format!("{base}/api/auth/login"))
            .json(&LoginRequest {
                identity_pubkey: None,
                identity_bind_timestamp: None,
                identity_bind_signature: None,
                username: username.to_string(),
                password: PASSWORD.to_string(),
                public_key: Some(key_b64(seed)),
                device_name: Some("test".to_string()),
                device_id: None,
                no_device: false,
            })
            .send()
            .await
            .expect("login request");
        assert!(resp.status().is_success(), "login {username} failed");
        return resp.json().await.expect("login json");
    }
    assert!(reg.status().is_success(), "register {username} failed");
    reg.json().await.expect("register json")
}

async fn create_chat(client: &reqwest::Client, base: &str, token: &str, peer: &str) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(token)
        .json(&messeger_shared::CreateChatRequest {
            peer_username: peer.to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create chat request");
    assert!(resp.status().is_success(), "create chat failed");
    resp.json().await.expect("chat json")
}

#[tokio::test]
async fn server_stores_no_plaintext_and_only_ciphertext_blobs() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice", 1).await;
    let bob = login(&client, &base, "bob", 2).await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;
    assert!(alice.user.public_key.is_some(), "alice key stored");

    // -- text message: plaintext must never reach the server -----------------
    let secret = "TOP-SECRET-PLAINTEXT-42";
    let msg_id = "e2e-text-1";
    let env = envelope(&[alice.user.id.clone(), bob.user.id.clone()]);
    let resp = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            client_id: Some(msg_id.to_string()),
            chat_id: chat.id.clone(),
            body: secret.to_string(),
            envelope: Some(env),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send text");
    assert!(resp.status().is_success(), "send text failed");
    let dto: MessageDto = resp.json().await.expect("message json");
    assert!(dto.body.is_none(), "E2E message must not echo plaintext");

    let conn = rusqlite::Connection::open(server_dir.path().join("server.db")).expect("open db");
    let body: Option<String> = conn
        .query_row("SELECT body FROM messages WHERE id = ?1", [msg_id], |r| {
            r.get(0)
        })
        .expect("query body");
    assert!(body.is_none(), "messages.body must be NULL, got {body:?}");
    let raw: String = conn
        .query_row(
            "SELECT e2e_envelope FROM messages WHERE id = ?1",
            [msg_id],
            |r| r.get(0),
        )
        .expect("query envelope");
    assert!(raw.contains("wrapped_keys"), "envelope persisted as JSON");

    let plaintext_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE body IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .expect("count bodies");
    assert_eq!(plaintext_rows, 0, "server must not store plaintext bodies");

    // -- media: the relay only receives opaque ciphertext --------------------
    let original: Vec<u8> = {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0]; // JPEG SOI/APP0
        v.extend(std::iter::repeat(0x11u8).take(4096));
        v
    };
    let ciphertext: Vec<u8> = (0..original.len())
        .map(|i| (i as u8).wrapping_mul(7))
        .collect();
    assert_ne!(ciphertext, original);

    let media_msg_id = "e2e-media-1";
    let env = envelope(&[alice.user.id.clone(), bob.user.id.clone()]);
    let form = Form::new()
        .text("chat_id", chat.id.clone())
        .text("message_id", media_msg_id.to_string())
        .text("kind", "photo")
        .text("width", "640")
        .text("height", "480")
        .text("e2e", serde_json::to_string(&env).unwrap())
        .part(
            "file",
            Part::bytes(ciphertext.clone())
                .mime_str("application/octet-stream")
                .unwrap(),
        );
    let resp = client
        .post(format!("{base}/api/media/upload"))
        .bearer_auth(&alice.token)
        .multipart(form)
        .send()
        .await
        .expect("upload media");
    assert!(resp.status().is_success(), "upload failed");
    let dto: MessageDto = resp.json().await.expect("upload json");
    let media = dto.media.expect("media info");
    assert_eq!(media.mime, "application/octet-stream");
    assert_eq!(media.size_bytes, ciphertext.len() as i64);

    let relay_dir = server_dir.path().join("blobs");
    let files = std::fs::read_dir(&relay_dir)
        .expect("relay dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1, "exactly one relay blob");
    let stored = std::fs::read(&files[0]).expect("read blob");
    assert_eq!(stored, ciphertext, "relay stores exactly the ciphertext");
    assert_ne!(stored, original, "relay file must differ from plaintext");
    assert!(
        !stored.starts_with(&[0xFF, 0xD8, 0xFF]),
        "no JPEG signature in relay"
    );
    assert!(
        !stored.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        "no WebM signature in relay"
    );
    assert!(
        !has_signature(&stored),
        "no open-format media signature anywhere in the relay blob"
    );

    // The database media row is equally blind.
    let (mime, sha): (String, String) = conn
        .query_row(
            "SELECT mime, sha256 FROM media_blobs WHERE media_id = ?1",
            [&media.media_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("media row");
    assert_eq!(mime, "application/octet-stream");
    assert_eq!(sha, hex::encode(sha2::Sha256::digest(&ciphertext)));
}

#[tokio::test]
async fn group_chat_creation_notifies_members_and_exposes_keys() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice", 1).await;
    let bob = login(&client, &base, "bob", 2).await;
    let charlie = login(&client, &base, "charlie", 3).await;

    let resp = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&alice.token)
        .json(&CreateGroupChatRequest {
            title: "Stage 4".to_string(),
            description: None,
            invitee_ids: Vec::new(),
            members: vec!["bob".to_string(), "charlie".to_string()],
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create group");
    assert!(resp.status().is_success(), "group creation failed");
    let group: ChatDto = resp.json().await.expect("group json");
    assert_eq!(group.kind, ChatKind::Group);
    assert_eq!(group.title, "Stage 4", "groups keep their own title");
    assert!(group.peer_id.is_none());

    // Invitees learn about the group but stay outside until they accept.
    for (token, expected_title) in [(&bob.token, "Stage 4"), (&charlie.token, "Stage 4")] {
        let chats: Vec<ChatDto> = client
            .get(format!("{base}/api/chats"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list chats")
            .json()
            .await
            .expect("chats json");
        assert!(
            !chats.iter().any(|c| c.id == group.id),
            "a pending invitee must not see the chat yet"
        );
        let invites: Vec<GroupInviteDto> = client
            .get(format!("{base}/api/group-invites"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list invites")
            .json()
            .await
            .expect("invites json");
        assert_eq!(invites.len(), 1);
        assert_eq!(invites[0].chat_id, group.id);
        assert_eq!(invites[0].chat_title, expected_title);
        assert_eq!(invites[0].inviter_username, "alice");

        // No membership means no access to the group's key material.
        let forbidden = client
            .get(format!("{base}/api/chats/{}/members", group.id))
            .bearer_auth(token)
            .send()
            .await
            .expect("members request");
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);
    }

    // Accepting the invite is the only way into the group.
    for token in [&bob.token, &charlie.token] {
        let invites: Vec<GroupInviteDto> = client
            .get(format!("{base}/api/group-invites"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list invites")
            .json()
            .await
            .expect("invites json");
        let joined: ChatDto = client
            .post(format!("{base}/api/group-invites/{}/accept", invites[0].id))
            .bearer_auth(token)
            .send()
            .await
            .expect("accept invite")
            .json()
            .await
            .expect("joined chat json");
        assert_eq!(joined.id, group.id);
    }

    // The group is visible to every member, with the same title.
    for (token, expected_title) in [
        (&bob.token, "Stage 4"),
        (&charlie.token, "Stage 4"),
        (&alice.token, "Stage 4"),
    ] {
        let chats: Vec<ChatDto> = client
            .get(format!("{base}/api/chats"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list chats")
            .json()
            .await
            .expect("chats json");
        let found = chats
            .iter()
            .find(|c| c.id == group.id)
            .expect("group in chat list");
        assert_eq!(found.title, expected_title);
        assert_eq!(found.kind, ChatKind::Group);
    }

    let members: Vec<ChatMemberKey> = client
        .get(format!("{base}/api/chats/{}/members", group.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("members request")
        .json()
        .await
        .expect("members json");
    assert_eq!(members.len(), 3, "creator + two members");
    assert!(members.iter().all(|m| m.public_key.is_some()));
    for name in ["alice", "bob", "charlie"] {
        assert!(members.iter().any(|m| m.username == name), "{name} listed");
    }

    // A nickname that never logged in rejects the whole group instead of
    // silently creating a partial chat.
    let bad = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&alice.token)
        .json(&CreateGroupChatRequest {
            title: "Broken".to_string(),
            description: None,
            invitee_ids: Vec::new(),
            members: vec!["bob".to_string(), "nobody".to_string()],
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("bad group request");
    assert_eq!(bad.status(), reqwest::StatusCode::NOT_FOUND);
    let text = bad.text().await.unwrap_or_default();
    assert!(
        text.contains("nobody"),
        "error names the missing user: {text}"
    );
}

fn has_signature(bytes: &[u8]) -> bool {
    const SIGS: &[&[u8]] = &[
        &[0xFF, 0xD8, 0xFF],       // JPEG
        &[0x1A, 0x45, 0xDF, 0xA3], // WebM/Matroska
        &[0x89, b'P', b'N', b'G'], // PNG
        b"GIF8",                   // GIF
        b"RIFF",                   // WAV/WebP
        b"OggS",                   // Ogg
        b"%PDF",                   // PDF
    ];
    SIGS.iter().any(|sig| bytes.starts_with(sig))
}
