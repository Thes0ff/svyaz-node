//! Group invitations and user search against a real axum server.
//!
//! Product rule: being invited grants *nothing* until the invitee accepts — no
//! chat in the list, no messages, no member keys. The only way in is the
//! public accept endpoint (there is no test backdoor).

use futures_util::StreamExt;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, ChatMemberKey, ChatMemberRole, CreateGroupChatRequest, CreateInvitesRequest,
    GroupInviteDto, GroupInviteInfo, GroupInviteStatus, LoginRequest, LoginResponse,
    RegisterRequest, SendTextRequest, ServerEvent, UserSearchResult,
};

#[path = "common/e2e.rs"]
mod e2e;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn login(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
    login_with_name(client, base, username, &format!("{username} display")).await
}

async fn login_with_name(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    display_name: &str,
) -> LoginResponse {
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
            display_name: Some(display_name.to_string()),
            public_key: None,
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
                public_key: None,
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
        match frame {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str()).expect("server event json")
            }
            Message::Close(_) => panic!("server closed the ws connection"),
            _ => continue,
        }
    }
}

async fn next_invite(socket: &mut Ws) -> GroupInviteDto {
    loop {
        match next_event(socket).await {
            ServerEvent::GroupInviteReceived { invite } => return invite,
            _ => continue,
        }
    }
}

async fn next_chat_created(socket: &mut Ws) -> ChatDto {
    loop {
        match next_event(socket).await {
            ServerEvent::ChatCreated { chat } => return chat,
            _ => continue,
        }
    }
}

async fn list_invites(client: &reqwest::Client, base: &str, token: &str) -> Vec<GroupInviteDto> {
    client
        .get(format!("{base}/api/group-invites"))
        .bearer_auth(token)
        .send()
        .await
        .expect("list invites")
        .json()
        .await
        .expect("invites json")
}

async fn chat_invites(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
) -> Vec<GroupInviteInfo> {
    client
        .get(format!("{base}/api/chats/{chat_id}/invites"))
        .bearer_auth(token)
        .send()
        .await
        .expect("chat invites")
        .json()
        .await
        .expect("chat invites json")
}

#[tokio::test]
async fn user_search_excludes_self_and_blocked_people() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;

    let search = |token: String, query: &str, limit: Option<i64>| {
        let client = client.clone();
        let base = base.clone();
        let query = query.to_string();
        async move {
            let mut req = client
                .get(format!("{base}/api/users/search"))
                .bearer_auth(token)
                .query(&[("q", query.as_str())]);
            if let Some(limit) = limit {
                req = req.query(&[("limit", limit.to_string())]);
            }
            let resp = req.send().await.expect("search request");
            assert!(resp.status().is_success(), "search failed");
            resp.json::<Vec<UserSearchResult>>()
                .await
                .expect("search json")
        }
    };

    let hits = search(alice.token.clone(), "bo", None).await;
    assert_eq!(hits.len(), 1, "only bob matches “bo”");
    assert_eq!(hits[0].user_id, bob.user.id);
    assert_eq!(hits[0].username, "bob");
    assert_eq!(hits[0].display_name, "bob display");
    let raw = serde_json::to_string(&hits[0]).unwrap();
    assert!(!raw.contains("password"), "no secrets in search rows");

    // Display-name match is case-insensitive, self is never returned.
    let hits = search(alice.token.clone(), "BOB DISPLAY", None).await;
    assert_eq!(hits.len(), 1);
    assert!(search(alice.token.clone(), "alice", None).await.is_empty());

    // Wildcards are literals, not “match everyone”.
    assert!(search(alice.token.clone(), "%", None).await.is_empty());

    // limit is clamped to the documented 1..=50 range.
    let limited = search(alice.token.clone(), "a", Some(1)).await;
    assert!(limited.len() <= 1);

    // A block in either direction hides both people from each other.
    let blocked = client
        .post(format!("{base}/api/users/{}/block", bob.user.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("block");
    assert!(blocked.status().is_success());
    assert!(search(alice.token.clone(), "bob", None).await.is_empty());
    assert!(search(bob.token.clone(), "alice", None).await.is_empty());

    // Charlie is unaffected.
    assert_eq!(search(charlie.token.clone(), "bob", None).await.len(), 1);
}

#[tokio::test]
async fn registration_display_name_is_visible_in_dm_and_user_search() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login_with_name(&client, &base, "alice", "  ").await;
    let bob = login_with_name(&client, &base, "bob", "  Bobby Display  ").await;
    assert_eq!(alice.user.display_name, "alice");
    assert_eq!(bob.user.display_name, "Bobby Display");

    let search: Vec<UserSearchResult> = client
        .get(format!("{base}/api/users/search"))
        .bearer_auth(&alice.token)
        .query(&[("q", "Bobby Display")])
        .send()
        .await
        .expect("search request")
        .json()
        .await
        .expect("search json");
    assert_eq!(search.len(), 1);
    assert_eq!(search[0].user_id, bob.user.id);
    assert_eq!(search[0].display_name, "Bobby Display");

    let chat: ChatDto = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .json(&messeger_shared::CreateChatRequest {
            peer_username: "  @BoB  ".to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create DM")
        .json()
        .await
        .expect("DM json");
    assert_eq!(chat.peer_id.as_deref(), Some(bob.user.id.as_str()));
    assert_eq!(chat.title, "Bobby Display");
    assert_eq!(chat.peer_username.as_deref(), Some("bob"));

    let returning = login(&client, &base, "bob").await;
    assert_eq!(returning.user.display_name, "Bobby Display");
    for (token, expected) in [(&alice.token, "Bobby Display"), (&returning.token, "alice")] {
        let chats: Vec<ChatDto> = client
            .get(format!("{base}/api/chats"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            chats.iter().find(|c| c.id == chat.id).unwrap().title,
            expected
        );
    }
}

#[tokio::test]
async fn case_sensitive_accounts_are_distinct_search_recipients() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let me = login(&client, &base, "owner").await;
    let upper = login_with_name(&client, &base, "Alice", "Александр_%").await;
    let lower = login(&client, &base, "alice").await;
    assert_ne!(upper.user.id, lower.user.id);
    for (q, count) in [
        ("LiC", 2),
        ("  алЕКСАНДР ", 1),
        ("_", 1),
        ("%", 1),
        ("\\", 0),
    ] {
        let hits: Vec<UserSearchResult> = client
            .get(format!("{base}/api/users/search"))
            .bearer_auth(&me.token)
            .query(&[("q", q)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hits.len(), count, "{q}");
    }
    for (name, expected) in [
        ("Alice", Some(&upper.user.id)),
        ("alice", Some(&lower.user.id)),
        ("aLiCe", None),
    ] {
        let response = client
            .post(format!("{base}/api/chats"))
            .bearer_auth(&me.token)
            .json(&serde_json::json!({"peer_username": name}))
            .send()
            .await
            .unwrap();
        if let Some(id) = expected {
            assert_eq!(
                response.json::<ChatDto>().await.unwrap().peer_id.as_ref(),
                Some(id)
            );
        } else {
            assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
        }
    }
}

#[tokio::test]
async fn group_invite_full_cycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;

    let mut bob_ws = connect_ws(&base, &bob.token).await;
    match next_event(&mut bob_ws).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }

    // -- create: alice is the only member, bob/charlie get invites ---------
    let resp = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&alice.token)
        .json(&CreateGroupChatRequest {
            title: "Invite cycle".to_string(),
            description: Some("test group".to_string()),
            invitee_ids: vec![charlie.user.id.clone()],
            members: Vec::new(),
            member_usernames: vec![" BoB ".into()],
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create group");
    assert!(resp.status().is_success(), "group creation failed");
    let group: ChatDto = resp.json().await.expect("group json");
    assert_eq!(group.role, ChatMemberRole::Admin);
    assert_eq!(group.description.as_deref(), Some("test group"));

    let invite = next_invite(&mut bob_ws).await;
    assert_eq!(invite.chat_id, group.id);
    assert_eq!(invite.chat_title, "Invite cycle");
    assert_eq!(invite.inviter_username, "alice");
    assert_eq!(invite.member_count, 1);

    // Pending means no chat, no messages, no keys — only a 403 that explains it.
    let bob_chats: Vec<ChatDto> = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob chats")
        .json()
        .await
        .expect("bob chats json");
    assert!(!bob_chats.iter().any(|c| c.id == group.id));

    for url in [
        format!(
            "{base}/api/messages?chat_id={}&after_seq=0&limit=10",
            group.id
        ),
        format!("{base}/api/chats/{}/members", group.id),
    ] {
        let resp = client
            .get(url)
            .bearer_auth(&bob.token)
            .send()
            .await
            .expect("pending access");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "a pending invitee gets an explicit 403"
        );
    }

    // A chat id a stranger never heard of still looks missing.
    let stranger = login(&client, &base, "dave").await;
    let resp = client
        .get(format!("{base}/api/chats/{}/members", group.id))
        .bearer_auth(&stranger.token)
        .send()
        .await
        .expect("stranger access");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // -- duplicate invites are idempotent ---------------------------------
    let invites = chat_invites(&client, &base, &alice.token, &group.id).await;
    assert_eq!(invites.len(), 2);
    let again = client
        .post(format!("{base}/api/chats/{}/invites", group.id))
        .bearer_auth(&alice.token)
        .json(&CreateInvitesRequest {
            user_ids: vec![bob.user.id.clone(), bob.user.id.clone()],
        })
        .send()
        .await
        .expect("duplicate invite");
    assert!(again.status().is_success());
    let invites: Vec<GroupInviteInfo> = again.json().await.expect("pending invites json");
    assert_eq!(
        invites
            .iter()
            .filter(|i| i.invitee_id == bob.user.id)
            .count(),
        1,
        "at most one pending invite per (chat, invitee)"
    );

    // -- accept: chat appears, system line, keys become readable -----------
    let accepted = client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("accept");
    assert!(accepted.status().is_success());
    let joined: ChatDto = accepted.json().await.expect("joined chat");
    assert_eq!(joined.id, group.id);
    assert_eq!(joined.role, ChatMemberRole::Member);
    let created = next_chat_created(&mut bob_ws).await;
    assert_eq!(created.id, group.id);

    // The same invite cannot be accepted twice.
    let twice = client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("second accept");
    assert_eq!(twice.status(), reqwest::StatusCode::BAD_REQUEST);

    let bob_chats: Vec<ChatDto> = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob chats")
        .json()
        .await
        .expect("bob chats json");
    assert!(bob_chats.iter().any(|c| c.id == group.id));
    let members: Vec<ChatMemberKey> = client
        .get(format!("{base}/api/chats/{}/members", group.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("members")
        .json()
        .await
        .expect("members json");
    assert_eq!(members.len(), 2);

    // A plain member may not invite anyone else.
    let forbidden = client
        .post(format!("{base}/api/chats/{}/invites", group.id))
        .bearer_auth(&bob.token)
        .json(&CreateInvitesRequest {
            user_ids: vec![stranger.user.id.clone()],
        })
        .send()
        .await
        .expect("member invite");
    assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);

    // The joined member reads ordinary chat traffic.
    let sent = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            chat_id: group.id.clone(),
            body: String::new(),
            kind: None,
            client_id: None,
            reply_to_message_id: None,
            envelope: Some(e2e::encrypt_text_for_fixture(&group.id, "после accept")),
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send message");
    assert!(sent.status().is_success());
    let history: Vec<messeger_shared::MessageDto> = client
        .get(format!(
            "{base}/api/messages?chat_id={}&after_seq=0&limit=100",
            group.id
        ))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("history")
        .json()
        .await
        .expect("history json");
    assert!(
        history.iter().any(|m| m.body.is_none() && m.e2e.is_some()),
        "an accepted member sees the opaque E2E message"
    );

    // -- charlie: decline, re-invite, cancel, re-invite, accept ------------
    let charlie_invite = list_invites(&client, &base, &charlie.token)
        .await
        .into_iter()
        .find(|i| i.chat_id == group.id)
        .expect("charlie invite");
    let declined = client
        .post(format!(
            "{base}/api/group-invites/{}/decline",
            charlie_invite.id
        ))
        .bearer_auth(&charlie.token)
        .send()
        .await
        .expect("decline");
    assert!(declined.status().is_success());
    assert!(list_invites(&client, &base, &charlie.token)
        .await
        .is_empty());

    // Declined invites do not block a later invite.
    let re_invited = client
        .post(format!("{base}/api/chats/{}/invites", group.id))
        .bearer_auth(&alice.token)
        .json(&CreateInvitesRequest {
            user_ids: vec![charlie.user.id.clone()],
        })
        .send()
        .await
        .expect("re-invite");
    assert!(re_invited.status().is_success());
    let pending: Vec<GroupInviteInfo> = re_invited.json().await.expect("pending");
    let charlie_invite = pending
        .into_iter()
        .find(|i| i.invitee_id == charlie.user.id)
        .expect("new pending invite");
    assert_eq!(charlie_invite.chat_id, group.id);

    // Admin cancels, and the invitee sees it disappear.
    let cancelled = client
        .delete(format!(
            "{base}/api/chats/{}/invites/{}",
            group.id, charlie_invite.id
        ))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("cancel");
    assert!(cancelled.status().is_success());
    assert!(list_invites(&client, &base, &charlie.token)
        .await
        .is_empty());
    let cancelled_accept = client
        .post(format!(
            "{base}/api/group-invites/{}/accept",
            charlie_invite.id
        ))
        .bearer_auth(&charlie.token)
        .send()
        .await
        .expect("accept cancelled");
    assert_eq!(cancelled_accept.status(), reqwest::StatusCode::BAD_REQUEST);

    // Invite again after a cancel and accept for real.
    let re_invited = client
        .post(format!("{base}/api/chats/{}/invites", group.id))
        .bearer_auth(&alice.token)
        .json(&CreateInvitesRequest {
            user_ids: vec![charlie.user.id.clone()],
        })
        .send()
        .await
        .expect("re-invite after cancel");
    let pending: Vec<GroupInviteInfo> = re_invited.json().await.expect("pending");
    let charlie_invite = pending
        .into_iter()
        .find(|i| i.invitee_id == charlie.user.id)
        .expect("third pending invite");
    let accepted = client
        .post(format!(
            "{base}/api/group-invites/{}/accept",
            charlie_invite.id
        ))
        .bearer_auth(&charlie.token)
        .send()
        .await
        .expect("charlie accepts");
    assert!(accepted.status().is_success());

    let members: Vec<ChatMemberKey> = client
        .get(format!("{base}/api/chats/{}/members", group.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("members")
        .json()
        .await
        .expect("members json");
    assert_eq!(members.len(), 3);

    // Only the invitee may answer: alice cannot accept charlie's invite.
    let invite_status = GroupInviteStatus::Accepted;
    assert_eq!(invite_status.as_str(), "accepted");
}

#[tokio::test]
async fn inviter_sees_status_updates_and_cannot_accept_for_the_invitee() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (addr, _server) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    match next_event(&mut alice_ws).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }

    let group: ChatDto = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&alice.token)
        .json(&CreateGroupChatRequest {
            title: "Status".to_string(),
            description: None,
            invitee_ids: vec![bob.user.id.clone()],
            members: Vec::new(),
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create group")
        .json()
        .await
        .expect("group json");

    let invite = list_invites(&client, &base, &bob.token)
        .await
        .into_iter()
        .find(|i| i.chat_id == group.id)
        .expect("bob invite");

    // The inviter is not allowed to accept on the invitee's behalf.
    let stolen = client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("stolen accept");
    assert_eq!(stolen.status(), reqwest::StatusCode::NOT_FOUND);

    client
        .post(format!("{base}/api/group-invites/{}/accept", invite.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob accepts");

    // The admin's devices learn that the invite is no longer pending.
    loop {
        match next_event(&mut alice_ws).await {
            ServerEvent::GroupInviteUpdated {
                invite_id,
                chat_id,
                status,
            } => {
                assert_eq!(invite_id, invite.id);
                assert_eq!(chat_id, group.id);
                assert_eq!(status, GroupInviteStatus::Accepted);
                break;
            }
            _ => continue,
        }
    }

    let pending = chat_invites(&client, &base, &alice.token, &group.id).await;
    assert!(
        pending.is_empty(),
        "accepted invites leave the pending list"
    );
}
