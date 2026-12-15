//! Call-room lifecycle against a real axum server + WebSocket clients.
//!
//! These cover the product-critical property of group calls: only the members
//! the initiator ticked receive `CallIncoming` and may join/signal; everyone
//! else in the group is a complete stranger to the room.

use futures_util::{SinkExt, StreamExt};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    CallDto, CallKind, CallParticipantState, CallSignal, ChatDto, ChatMemberKey, ChatMemberRole,
    ClientEvent, CreateGroupChatRequest, GroupInviteDto, LoginRequest, LoginResponse,
    RegisterRequest, ServerEvent,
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

/// Accept every pending group invite of the given users. Production has no
/// shortcut: a member only joins after the invitee says yes, so the tests must
/// do the same through the public API.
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

/// Read the next frame, but give up after `millis`. Used to prove an event that
/// must *not* happen really does not happen.
async fn try_next_event(socket: &mut Ws, millis: u64) -> Option<ServerEvent> {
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
    tokio::time::timeout(Duration::from_millis(millis), fut)
        .await
        .unwrap_or_default()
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

async fn expect_call_incoming(socket: &mut Ws) -> CallDto {
    loop {
        match next_event(socket).await {
            ServerEvent::CallIncoming { call } => return call,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn wait_call_updated<F: Fn(&CallDto) -> bool>(socket: &mut Ws, pred: F) -> CallDto {
    loop {
        match next_event(socket).await {
            ServerEvent::CallUpdated { call } if pred(&call) => return call,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn wait_call_ended(socket: &mut Ws) -> String {
    loop {
        match next_event(socket).await {
            ServerEvent::CallEnded { reason, .. } => return reason,
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

async fn wait_media_state(socket: &mut Ws, user_id: &str, screen_sharing: bool) -> (bool, bool) {
    loop {
        match next_event(socket).await {
            ServerEvent::CallMediaState {
                user_id: from,
                muted,
                camera_on,
                screen_sharing: screen,
                ..
            } if from == user_id && screen == screen_sharing => return (muted, camera_on),
            ServerEvent::Error { code, message } => panic!("unexpected error {code}: {message}"),
            _ => continue,
        }
    }
}

/// Consume unrelated room updates for a while and report whether a
/// `CallMediaState` for `user_id` ever arrived.
async fn got_media_state(socket: &mut Ws, user_id: &str, millis: u64) -> bool {
    loop {
        match try_next_event(socket, millis).await {
            None => return false,
            Some(ServerEvent::CallMediaState { user_id: from, .. }) if from == user_id => {
                return true
            }
            Some(_) => continue,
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

fn is_error_code(event: &ServerEvent, expected: &str) -> bool {
    matches!(event, ServerEvent::Error { code, .. } if code == expected)
}

#[tokio::test]
async fn direct_call_full_lifecycle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0; // deterministic: no sweeper during the test
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Video,
            invitee_ids: vec![bob.user.id.clone()],
        },
    )
    .await;

    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&alice.user.id) == Some(CallParticipantState::Joined)
            && c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    assert_eq!(started.kind, CallKind::Video);
    assert_eq!(started.participants.len(), 2);

    let incoming = expect_call_incoming(&mut bob_ws).await;
    assert_eq!(incoming.call_id, started.call_id);

    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;

    let joined = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;
    assert_eq!(
        joined.state_of(&alice.user.id),
        Some(CallParticipantState::Joined)
    );
    wait_call_updated(&mut bob_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // Offer is routed to the peer verbatim.
    send_client(
        &mut alice_ws,
        &ClientEvent::CallSignal {
            call_id: started.call_id.clone(),
            to_user_id: bob.user.id.clone(),
            signal: CallSignal::Offer {
                sdp: "v=0 offer".into(),
            },
        },
    )
    .await;
    match next_event(&mut bob_ws).await {
        ServerEvent::CallSignal {
            from_user_id,
            signal,
            ..
        } => {
            assert_eq!(from_user_id, alice.user.id);
            assert!(matches!(signal, CallSignal::Offer { .. }));
        }
        other => panic!("expected offer signal, got {other:?}"),
    }

    // Answer routes back.
    send_client(
        &mut bob_ws,
        &ClientEvent::CallSignal {
            call_id: started.call_id.clone(),
            to_user_id: alice.user.id.clone(),
            signal: CallSignal::Answer {
                sdp: "v=0 answer".into(),
            },
        },
    )
    .await;
    match next_event(&mut alice_ws).await {
        ServerEvent::CallSignal {
            from_user_id,
            signal,
            ..
        } => {
            assert_eq!(from_user_id, bob.user.id);
            assert!(matches!(signal, CallSignal::Answer { .. }));
        }
        other => panic!("expected answer signal, got {other:?}"),
    }

    // Initiator hangs up: the room ends for both.
    send_client(
        &mut alice_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    assert_eq!(wait_call_ended(&mut alice_ws).await, "initiator_left");
    assert_eq!(wait_call_ended(&mut bob_ws).await, "initiator_left");
}

#[tokio::test]
async fn group_call_only_reaches_invited_members() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let dave = login(&client, &base, "dave").await;
    let group = create_group(
        &client,
        &base,
        &alice.token,
        "team",
        &["bob", "charlie", "dave"],
    )
    .await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token, &dave.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    let mut dave_ws = connect_ws(&base, &dave.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;
    expect_ready(&mut dave_ws).await;

    // Only bob + charlie are invited, dave is intentionally left out.
    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;

    let started = wait_call_updated(&mut alice_ws, |c| {
        c.participants.len() == 3
            && c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
            && c.state_of(&charlie.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    assert!(
        started.participant(&dave.user.id).is_none(),
        "dave must not be a participant of the room"
    );

    let bob_invite = expect_call_incoming(&mut bob_ws).await;
    let charlie_invite = expect_call_incoming(&mut charlie_ws).await;
    assert_eq!(bob_invite.call_id, started.call_id);
    assert_eq!(charlie_invite.call_id, started.call_id);

    // Dave receives nothing at all.
    assert!(
        try_next_event(&mut dave_ws, 600).await.is_none(),
        "dave must not receive CallIncoming"
    );

    // ...and cannot force his way in.
    send_client(
        &mut dave_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    expect_error(&mut dave_ws, "not_invited").await;

    send_client(
        &mut dave_ws,
        &ClientEvent::CallSignal {
            call_id: started.call_id.clone(),
            to_user_id: alice.user.id.clone(),
            signal: CallSignal::Offer {
                sdp: "dave was here".into(),
            },
        },
    )
    .await;
    expect_error(&mut dave_ws, "not_invited").await;

    // Bob and Charlie join the mesh.
    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    send_client(
        &mut charlie_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    let three_joined = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
            && c.state_of(&charlie.user.id) == Some(CallParticipantState::Joined)
    })
    .await;
    assert!(three_joined.participant(&dave.user.id).is_none());

    // Dave still sees no room activity, and cannot hang up a call he never joined.
    assert!(try_next_event(&mut dave_ws, 400).await.is_none());
    send_client(
        &mut dave_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    expect_error(&mut dave_ws, "not_invited").await;

    // Stage 5.5: the initiator/admin leaving a *group* call only removes that
    // participant; bob + charlie keep talking.
    send_client(
        &mut alice_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut bob_ws, |c| {
        c.state_of(&alice.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    wait_call_updated(&mut charlie_ws, |c| {
        c.state_of(&alice.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    assert!(
        try_next_event(&mut bob_ws, 400).await.is_none(),
        "the group call must survive the initiator leaving"
    );

    // Charlie is the last one left when bob leaves, so the room finally ends.
    send_client(
        &mut bob_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    assert_eq!(wait_call_ended(&mut charlie_ws).await, "left");
    assert!(
        try_next_event(&mut dave_ws, 400).await.is_none(),
        "dave must never receive call events"
    );
}

#[tokio::test]
async fn group_creator_is_admin_and_invitees_are_members() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let group = create_group(&client, &base, &alice.token, "roles", &["bob"]).await;
    accept_group_invites(&client, &base, &[&bob.token]).await;
    assert_eq!(group.role, ChatMemberRole::Admin);

    let alice_chats: Vec<ChatDto> = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("alice chats")
        .json()
        .await
        .expect("alice chats json");
    let alice_group = alice_chats
        .iter()
        .find(|c| c.id == group.id)
        .expect("alice group");
    assert_eq!(alice_group.role, ChatMemberRole::Admin);

    let bob_chats: Vec<ChatDto> = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob chats")
        .json()
        .await
        .expect("bob chats json");
    let bob_group = bob_chats
        .iter()
        .find(|c| c.id == group.id)
        .expect("bob group");
    assert_eq!(bob_group.role, ChatMemberRole::Member);

    let members: Vec<ChatMemberKey> = client
        .get(format!("{base}/api/chats/{}/members", group.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("members")
        .json()
        .await
        .expect("members json");
    let alice_key = members
        .iter()
        .find(|m| m.user_id == alice.user.id)
        .expect("alice member");
    let bob_key = members
        .iter()
        .find(|m| m.user_id == bob.user.id)
        .expect("bob member");
    assert_eq!(alice_key.role, ChatMemberRole::Admin);
    assert_eq!(bob_key.role, ChatMemberRole::Member);
}

#[tokio::test]
async fn group_admin_can_end_call_for_joined_and_ringing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let dave = login(&client, &base, "dave").await;
    let group = create_group(
        &client,
        &base,
        &alice.token,
        "end",
        &["bob", "charlie", "dave"],
    )
    .await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token, &dave.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    let mut dave_ws = connect_ws(&base, &dave.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;
    expect_ready(&mut dave_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
            && c.state_of(&charlie.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    assert_eq!(
        started.participant(&alice.user.id).unwrap().role,
        ChatMemberRole::Admin
    );
    assert_eq!(
        started.participant(&bob.user.id).unwrap().role,
        ChatMemberRole::Member
    );
    expect_call_incoming(&mut bob_ws).await;
    expect_call_incoming(&mut charlie_ws).await;

    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // A regular member cannot end the room; the call keeps running.
    send_client(
        &mut bob_ws,
        &ClientEvent::EndCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    expect_error(&mut bob_ws, "not_admin").await;
    assert!(
        try_next_event(&mut alice_ws, 400).await.is_none(),
        "a rejected EndCall must not disturb the room"
    );

    // The admin ends it for everyone, including the still-ringing charlie.
    send_client(
        &mut alice_ws,
        &ClientEvent::EndCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    assert_eq!(wait_call_ended(&mut alice_ws).await, "ended_by_admin");
    assert_eq!(wait_call_ended(&mut bob_ws).await, "ended_by_admin");
    assert_eq!(wait_call_ended(&mut charlie_ws).await, "ended_by_admin");
    assert!(
        try_next_event(&mut dave_ws, 400).await.is_none(),
        "dave was not in the room and must stay silent"
    );
}

#[tokio::test]
async fn group_member_leave_keeps_call_alive_with_two_remaining() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let group = create_group(&client, &base, &alice.token, "leave", &["bob", "charlie"]).await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;
    expect_call_incoming(&mut charlie_ws).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;
    send_client(
        &mut charlie_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&charlie.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // Bob (member) leaves; alice + charlie remain, so the room stays open.
    send_client(
        &mut bob_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    wait_call_updated(&mut charlie_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    assert!(
        try_next_event(&mut alice_ws, 400).await.is_none(),
        "two remaining participants keep the group call alive"
    );

    // Charlie leaving leaves only alice, which finally ends the room.
    send_client(
        &mut charlie_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    assert_eq!(wait_call_ended(&mut alice_ws).await, "left");
}

#[tokio::test]
async fn admin_disconnect_keeps_group_call_alive_for_the_rest() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let group = create_group(&client, &base, &alice.token, "drop", &["bob", "charlie"]).await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;
    expect_call_incoming(&mut charlie_ws).await;
    for socket in [&mut bob_ws, &mut charlie_ws] {
        send_client(
            socket,
            &ClientEvent::AcceptCall {
                call_id: started.call_id.clone(),
            },
        )
        .await;
    }
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
            && c.state_of(&charlie.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // Admin socket dies: that is a LeaveCall, not an EndCall.
    drop(alice_ws);
    wait_call_updated(&mut bob_ws, |c| {
        c.state_of(&alice.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    wait_call_updated(&mut charlie_ws, |c| {
        c.state_of(&alice.user.id) == Some(CallParticipantState::Left)
    })
    .await;
    // Admin disconnect also broadcasts `PresenceUpdated` to chat peers now, so
    // only a call-ending event would be a regression here.
    let quiet_until = tokio::time::Instant::now() + Duration::from_millis(600);
    while tokio::time::Instant::now() < quiet_until {
        if let Some(ServerEvent::CallEnded { .. }) = try_next_event(&mut bob_ws, 100).await {
            panic!("admin disconnect must not end the group call");
        }
    }

    // The remaining two keep talking until one of them drops too.
    drop(bob_ws);
    assert_eq!(wait_call_ended(&mut charlie_ws).await, "left");
}

#[tokio::test]
async fn call_media_state_reaches_only_active_participants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let group = create_group(&client, &base, &alice.token, "screen", &["bob", "charlie"]).await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;
    expect_call_incoming(&mut charlie_ws).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // Bob starts sharing. Only the two joined participants hear about it;
    // charlie is still ringing and must not learn anything yet.
    send_client(
        &mut bob_ws,
        &ClientEvent::SetCallMediaState {
            call_id: started.call_id.clone(),
            muted: false,
            camera_on: true,
            screen_sharing: true,
        },
    )
    .await;
    let (muted, camera_on) = wait_media_state(&mut alice_ws, &bob.user.id, true).await;
    assert!(!muted);
    assert!(camera_on);
    wait_media_state(&mut bob_ws, &bob.user.id, true).await;
    assert!(
        !got_media_state(&mut charlie_ws, &bob.user.id, 400).await,
        "a ringing participant is not an active room member"
    );

    // The stored flags are part of the room snapshot a joining client gets.
    send_client(
        &mut charlie_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    let snapshot = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&charlie.user.id) == Some(CallParticipantState::Joined)
    })
    .await;
    assert!(
        snapshot
            .participant(&bob.user.id)
            .map(|p| p.screen_sharing)
            .unwrap_or(false),
        "screen-sharing flag must survive in the room snapshot"
    );

    // Screen off is delivered to every joined participant, including charlie.
    send_client(
        &mut bob_ws,
        &ClientEvent::SetCallMediaState {
            call_id: started.call_id.clone(),
            muted: false,
            camera_on: true,
            screen_sharing: false,
        },
    )
    .await;
    wait_media_state(&mut alice_ws, &bob.user.id, false).await;
    wait_media_state(&mut charlie_ws, &bob.user.id, false).await;
}

#[tokio::test]
async fn initiator_disconnect_ends_call_for_invitee() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Joined)
    })
    .await;

    // The initiator's socket dies: the room must close for the remaining peer.
    drop(alice_ws);
    assert_eq!(wait_call_ended(&mut bob_ws).await, "initiator_left");
}

#[tokio::test]
async fn all_invitees_declining_ends_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let charlie = login(&client, &base, "charlie").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob", "charlie"]).await;
    accept_group_invites(&client, &base, &[&bob.token, &charlie.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    let mut charlie_ws = connect_ws(&base, &charlie.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;
    expect_ready(&mut charlie_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Video,
            invitee_ids: vec![bob.user.id.clone(), charlie.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
            && c.state_of(&charlie.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;
    expect_call_incoming(&mut charlie_ws).await;

    send_client(
        &mut bob_ws,
        &ClientEvent::DeclineCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    send_client(
        &mut charlie_ws,
        &ClientEvent::DeclineCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;

    assert_eq!(wait_call_ended(&mut alice_ws).await, "declined");
    assert_eq!(wait_call_ended(&mut bob_ws).await, "declined");
    assert_eq!(wait_call_ended(&mut charlie_ws).await, "declined");
}

#[tokio::test]
async fn unanswered_call_times_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 1; // sweeper ends an unanswered ring after ~1s
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let chat = create_chat(&client, &base, &alice.token, "bob").await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut bob_ws = connect_ws(&base, &bob.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut bob_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone()],
        },
    )
    .await;
    wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;
    expect_call_incoming(&mut bob_ws).await;

    // Nobody picks up.
    assert_eq!(wait_call_ended(&mut bob_ws).await, "timeout");
    assert_eq!(wait_call_ended(&mut alice_ws).await, "timeout");
}

/// The stable error code used when a non-participant tries to act on a call.
#[tokio::test]
async fn non_participant_actions_report_not_invited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = default_test_config(dir.path());
    config.port = 0;
    config.call_ring_timeout_secs = 0;
    let (addr, _server) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = login(&client, &base, "alice").await;
    let bob = login(&client, &base, "bob").await;
    let dave = login(&client, &base, "dave").await;
    let group = create_group(&client, &base, &alice.token, "team", &["bob", "dave"]).await;
    accept_group_invites(&client, &base, &[&bob.token, &dave.token]).await;

    let mut alice_ws = connect_ws(&base, &alice.token).await;
    let mut dave_ws = connect_ws(&base, &dave.token).await;
    expect_ready(&mut alice_ws).await;
    expect_ready(&mut dave_ws).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: group.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![bob.user.id.clone()],
        },
    )
    .await;
    let started = wait_call_updated(&mut alice_ws, |c| {
        c.state_of(&bob.user.id) == Some(CallParticipantState::Ringing)
    })
    .await;

    send_client(
        &mut dave_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    let event = next_event(&mut dave_ws).await;
    assert!(
        is_error_code(&event, "not_invited"),
        "expected not_invited, got {event:?}"
    );

    // A bogus call id is reported as not found, never silently accepted.
    send_client(
        &mut dave_ws,
        &ClientEvent::AcceptCall {
            call_id: "does-not-exist".into(),
        },
    )
    .await;
    let event = next_event(&mut dave_ws).await;
    assert!(
        is_error_code(&event, "call_not_found"),
        "expected call_not_found, got {event:?}"
    );
}
