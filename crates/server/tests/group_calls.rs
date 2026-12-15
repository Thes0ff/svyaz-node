//! Group calls over the embedded SFU: room discovery, participant snapshots and
//! the membership gate around `GET /api/chats/:id/call`.
//!
//! The SFU is a real UDP/str0m worker bound on `127.0.0.1:0`, so the join frame
//! travels the same path production uses (WS -> SfuHandle -> worker -> hub).
//! The TURN relay itself is covered by `crates/media-sfu/tests/turn.rs`; here we
//! assert the relay contract the browser client depends on.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ChatDto, ClientEvent, CreateGroupChatRequest, GroupCallInfo, GroupCallParticipant,
    GroupInviteDto, LoginRequest, LoginResponse, RegisterRequest, ServerEvent,
};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn login(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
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

async fn create_group(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    title: &str,
    members: &[&str],
) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(token)
        .json(&CreateGroupChatRequest {
            title: title.to_string(),
            description: None,
            invitee_ids: Vec::new(),
            members: members.iter().map(|m| m.to_string()).collect(),
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create group request");
    assert!(resp.status().is_success(), "create group failed");
    resp.json().await.expect("group json")
}

async fn create_direct_chat(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    peer: &str,
) -> ChatDto {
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

/// Accept every pending group invite of the given users through the public API.
async fn accept_group_invites(client: &reqwest::Client, base: &str, tokens: &[&str]) {
    for token in tokens {
        let invites: Vec<GroupInviteDto> = client
            .get(format!("{base}/api/group-invites"))
            .bearer_auth(token)
            .send()
            .await
            .expect("list invites")
            .json()
            .await
            .expect("invites json");
        for invite in invites {
            let resp = client
                .post(format!("{base}/api/group-invites/{}/accept", invite.id))
                .bearer_auth(token)
                .send()
                .await
                .expect("accept invite");
            assert!(
                resp.status().is_success(),
                "accepting an invite must succeed"
            );
        }
    }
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

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let text = serde_json::to_string(event).expect("encode client event");
    socket
        .send(Message::Text(text))
        .await
        .expect("send client event");
}

async fn expect_ready(socket: &mut Ws) {
    match next_event(socket).await {
        ServerEvent::Ready { .. } => {}
        other => panic!("expected Ready, got {other:?}"),
    }
}

/// Wait for a participant snapshot of `chat_id` that `pred` accepts. Offer/ICE
/// frames interleave with snapshots, so unrelated events are skipped.
async fn wait_participants<F>(socket: &mut Ws, chat_id: &str, pred: F) -> Vec<GroupCallParticipant>
where
    F: Fn(&[GroupCallParticipant]) -> bool,
{
    loop {
        match next_event(socket).await {
            ServerEvent::GroupCallParticipants {
                chat_id: from,
                participants,
            } if from == chat_id && pred(&participants) => return participants,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn wait_ended(socket: &mut Ws, chat_id: &str) {
    loop {
        match next_event(socket).await {
            ServerEvent::GroupCallEnded { chat_id: from } if from == chat_id => return,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn expect_error(socket: &mut Ws, expected: &str) {
    loop {
        match next_event(socket).await {
            ServerEvent::Error { code, .. } => {
                assert_eq!(code, expected, "unexpected error code");
                return;
            }
            _ => continue,
        }
    }
}

async fn call_info(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    chat_id: &str,
) -> GroupCallInfo {
    let resp = client
        .get(format!("{base}/api/chats/{chat_id}/call"))
        .bearer_auth(token)
        .send()
        .await
        .expect("call info request");
    assert!(resp.status().is_success(), "call info failed");
    resp.json().await.expect("call info json")
}

fn sorted_user_ids(participants: &[GroupCallParticipant]) -> Vec<String> {
    let mut ids: Vec<String> = participants.iter().map(|p| p.user_id.clone()).collect();
    ids.sort();
    ids
}

async fn create_channel(client: &reqwest::Client, base: &str, token: &str, title: &str) -> ChatDto {
    let resp = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(token)
        .json(&CreateGroupChatRequest {
            title: title.to_string(),
            description: None,
            invitee_ids: Vec::new(),
            members: Vec::new(),
            member_usernames: Vec::new(),
            is_channel: true,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create channel request");
    assert!(resp.status().is_success(), "create channel failed");
    resp.json().await.expect("channel json")
}

async fn find_official_channel(client: &reqwest::Client, base: &str, token: &str) -> ChatDto {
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
        .find(|chat| chat.is_official)
        .expect("official channel exists")
}

#[tokio::test]
async fn joining_and_leaving_updates_the_room_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.sfu_bind_addr = Some("127.0.0.1:0".to_string());
    config.sfu_public_ip = Some("127.0.0.1".to_string());
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob"]).await;
    accept_group_invites(&client, &base, &[&bob.token]).await;

    // An idle room is discoverable but empty.
    let idle = call_info(&client, &base, &alice.token, &group.id).await;
    assert!(!idle.active, "a fresh room must not claim to be active");
    assert!(idle.participants.is_empty());
    assert!(idle.max_participants >= 2);

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    let snapshot = wait_participants(&mut alice_ws, &group.id, |p| p.len() == 1).await;
    assert_eq!(snapshot[0].user_id, alice.user.id);
    assert_eq!(snapshot[0].device_id, alice.device_id);
    assert!(
        snapshot[0].peer_id > 0,
        "peer_id is what maps forwarded tracks back to a participant"
    );

    let active = call_info(&client, &base, &bob.token, &group.id).await;
    assert!(active.active);
    assert_eq!(active.participants.len(), 1);
    assert_eq!(active.participants[0].user_id, alice.user.id);

    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    let both = wait_participants(&mut alice_ws, &group.id, |p| p.len() == 2).await;
    assert_eq!(sorted_user_ids(&both), {
        let mut ids = vec![alice.user.id.clone(), bob.user.id.clone()];
        ids.sort();
        ids
    });
    wait_participants(&mut bob_ws, &group.id, |p| p.len() == 2).await;

    // Media flags travel through the same room snapshot.
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallState {
            chat_id: group.id.clone(),
            muted: Some(true),
            camera_on: Some(true),
            screen_sharing: Some(false),
            audio_level: Some(0.5),
        },
    )
    .await;
    let updated = wait_participants(&mut alice_ws, &group.id, |p| {
        p.iter()
            .any(|item| item.user_id == bob.user.id && item.muted && item.camera_on)
    })
    .await;
    let bob_state = updated
        .iter()
        .find(|item| item.user_id == bob.user.id)
        .expect("bob is in the snapshot");
    assert!(bob_state.camera_on);
    assert!((bob_state.audio_level - 0.5).abs() < f32::EPSILON);

    // Leaving one peer keeps the room alive for the other.
    send_client(
        &mut alice_ws,
        &ClientEvent::GroupCallLeave {
            chat_id: group.id.clone(),
        },
    )
    .await;
    let remaining = wait_participants(&mut bob_ws, &group.id, |p| p.len() == 1).await;
    assert_eq!(remaining[0].user_id, bob.user.id);
    assert!(
        call_info(&client, &base, &alice.token, &group.id)
            .await
            .active
    );

    // The last one out ends the room for every remaining socket.
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallLeave {
            chat_id: group.id.clone(),
        },
    )
    .await;
    wait_ended(&mut bob_ws, &group.id).await;
    let empty = call_info(&client, &base, &bob.token, &group.id).await;
    assert!(!empty.active);
    assert!(empty.participants.is_empty());
}

#[tokio::test]
async fn call_info_rejects_direct_chats_pending_invites_and_strangers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let dave = login(&client, &base, "dave").await;
    let stranger = login(&client, &base, "eve").await;

    let direct = create_direct_chat(&client, &base, &alice.token, "bob").await;
    let direct_resp = client
        .get(format!("{base}/api/chats/{}/call", direct.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("direct call info");
    assert_eq!(direct_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // `dave` is only invited, so the chat exists for him but is not his yet.
    let group = create_group(&client, &base, &alice.token, "team", &["dave"]).await;
    let pending = client
        .get(format!("{base}/api/chats/{}/call", group.id))
        .bearer_auth(&dave.token)
        .send()
        .await
        .expect("pending call info");
    assert_eq!(pending.status(), reqwest::StatusCode::FORBIDDEN);

    let unknown = client
        .get(format!("{base}/api/chats/{}/call", group.id))
        .bearer_auth(&stranger.token)
        .send()
        .await
        .expect("stranger call info");
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);

    // After accepting, the invitee sees the same room as everyone else.
    accept_group_invites(&client, &base, &[&dave.token]).await;
    let accepted = call_info(&client, &base, &dave.token, &group.id).await;
    assert_eq!(accepted.chat_id, group.id);
    assert!(!accepted.active);
}

#[tokio::test]
async fn join_frames_are_gated_by_membership_and_chat_kind() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    // SFU intentionally off: the membership/kind checks must run first and the
    // "disabled" answer must be distinct from "forbidden".
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let stranger = login(&client, &base, "eve").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob"]).await;
    accept_group_invites(&client, &base, &[&bob.token]).await;
    let direct = create_direct_chat(&client, &base, &alice.token, "bob").await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut stranger_ws = connect_ws(&base, &stranger.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut stranger_ws).await;

    send_client(
        &mut stranger_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    expect_error(&mut stranger_ws, "group_call_forbidden").await;

    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: direct.id.clone(),
        },
    )
    .await;
    expect_error(&mut bob_ws, "group_call_unavailable").await;

    send_client(
        &mut alice_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    expect_error(&mut alice_ws, "group_calls_disabled").await;

    // A bad SDP kind is rejected before it can reach the worker.
    send_client(
        &mut alice_ws,
        &ClientEvent::GroupCallSdp {
            chat_id: group.id.clone(),
            sdp: "v=0".to_string(),
            kind: "answerer".to_string(),
        },
    )
    .await;
    match next_event(&mut alice_ws).await {
        ServerEvent::Error { code, .. } => assert_eq!(code, "bad_event"),
        other => panic!("expected bad_event, got {other:?}"),
    }
}

#[tokio::test]
async fn channels_reject_group_calls_before_the_sfu() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    // SFU on, so the rejection comes from the channel check and not from
    // "group calls are disabled on this server".
    config.sfu_bind_addr = Some("127.0.0.1:0".to_string());
    config.sfu_public_ip = Some("127.0.0.1".to_string());
    config.official_channel = true;
    config.official_channel_admins = vec!["alice".to_string()];
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let channel = create_channel(&client, &base, &alice.token, "news").await;
    let official = find_official_channel(&client, &base, &alice.token).await;

    // A broadcast channel — the official one included — cannot become a
    // conference even for its admin.
    for chat_id in [&channel.id, &official.id] {
        let resp = client
            .get(format!("{base}/api/chats/{chat_id}/call"))
            .bearer_auth(&alice.token)
            .send()
            .await
            .expect("channel call info");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "GET /call must be refused for channel {chat_id}"
        );
    }

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    expect_ready(&mut alice_ws).await;
    for chat_id in [channel.id.clone(), official.id.clone()] {
        send_client(&mut alice_ws, &ClientEvent::GroupCallJoin { chat_id }).await;
        expect_error(&mut alice_ws, "group_call_unavailable").await;
    }
}

#[tokio::test]
async fn kick_member_evicts_the_device_from_the_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.sfu_bind_addr = Some("127.0.0.1:0".to_string());
    config.sfu_public_ip = Some("127.0.0.1".to_string());
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob"]).await;
    accept_group_invites(&client, &base, &[&bob.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    wait_participants(&mut alice_ws, &group.id, |p| p.len() == 1).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    wait_participants(&mut alice_ws, &group.id, |p| p.len() == 2).await;
    wait_participants(&mut bob_ws, &group.id, |p| p.len() == 2).await;

    let kicked = client
        .delete(format!(
            "{base}/api/chats/{}/members/{}",
            group.id, bob.user.id
        ))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("kick member");
    assert!(kicked.status().is_success(), "kick must succeed");

    // The kicked device is torn down immediately, while the room keeps the
    // remaining participant and stays active.
    wait_ended(&mut bob_ws, &group.id).await;
    let remaining = wait_participants(&mut alice_ws, &group.id, |p| p.len() == 1).await;
    assert_eq!(remaining[0].user_id, alice.user.id);

    let info = call_info(&client, &base, &alice.token, &group.id).await;
    assert!(info.active);
    assert_eq!(info.participants.len(), 1);
    assert_eq!(info.participants[0].user_id, alice.user.id);
}

#[tokio::test]
async fn closing_a_stale_socket_keeps_the_session_in_the_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.sfu_bind_addr = Some("127.0.0.1:0".to_string());
    config.sfu_public_ip = Some("127.0.0.1".to_string());
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob"]).await;
    accept_group_invites(&client, &base, &[&bob.token]).await;

    // Two sockets of the same login session (reconnect racing the old socket).
    let mut alice_stale = connect_ws(&base, &alice.token).await;
    let mut alice_live = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_stale).await;
    expect_ready(&mut alice_live).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_stale,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    wait_participants(&mut alice_stale, &group.id, |p| p.len() == 1).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: group.id.clone(),
        },
    )
    .await;
    wait_participants(&mut alice_stale, &group.id, |p| p.len() == 2).await;

    // The old socket goes away while the newer one is still open: the session
    // is online, so its SFU peer must survive.
    alice_stale.close(None).await.expect("close stale socket");
    drop(alice_stale);
    tokio::time::sleep(Duration::from_millis(400)).await;

    send_client(
        &mut alice_live,
        &ClientEvent::GroupCallState {
            chat_id: group.id.clone(),
            muted: Some(true),
            camera_on: None,
            screen_sharing: None,
            audio_level: None,
        },
    )
    .await;
    let updated = wait_participants(&mut alice_live, &group.id, |p| {
        p.iter()
            .any(|item| item.user_id == alice.user.id && item.muted)
    })
    .await;
    assert_eq!(updated.len(), 2, "both media peers must still be present");

    let info = call_info(&client, &base, &alice.token, &group.id).await;
    assert!(info.active, "the room must stay active");
    assert_eq!(info.participants.len(), 2);
}
