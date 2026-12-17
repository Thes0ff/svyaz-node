//! Stage 3B — federated 1-on-1 calls and Owner-Node group SFU calls.
//!
//! Call signalling is deliberately *not* stored in `federation_outbox`: a ring
//! or an ICE candidate is worthless a few seconds later. The dedicated
//! `/api/federation/v1/calls` lane shares the Ed25519 request signature of the
//! federation transport but fails fast when the peer is offline. These tests
//! pin the contract:
//!
//! * a call started in a federated direct chat rings the callee's node, both
//!   nodes receive each other's ephemeral TURN credentials, SDP/ICE travel both
//!   ways and a hangup cleans the room on both sides;
//! * an unaccepted «Запрос» cannot be called, and a signed request that claims
//!   another node's identity is refused even though its signature is valid;
//! * a federated group call is hosted by the owner node: members forward their
//!   join/SDP/ICE over S2S to the owner's SFU, the owner fans the participant
//!   snapshot to every member node, and a member kicked from the group is
//!   evicted from the SFU room and told to close the overlay;
//! * only the group owner may drive `group_call.state`, and a removed member
//!   cannot re-enter the owner's SFU;
//! * an unreachable node fails immediately as `remote_node_unreachable` and
//!   leaves nothing queued for a later retry.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{
    self, CallOfferPayload, FederationMode, GroupCallJoinPayload, GroupCallSnapshotPayload,
};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{
    now_ms, CallDto, CallKind, CallParticipantState, CallSignal, ChatDto, ChatMemberKey,
    ClientEvent, CreateChatRequest, CreateGroupChatRequest, GroupCallInfo, GroupCallParticipant,
    IceServerConfig, LoginResponse, PowParamsResponse, PowStamp, RegisterRequest, SendTextRequest,
    ServerEvent,
};
use reqwest::StatusCode;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";

struct TestNode {
    base: String,
    handle: tokio::task::JoinHandle<()>,
    state: Arc<AppState>,
}

impl TestNode {
    fn node_id(&self) -> String {
        self.state.node.node_id()
    }

    fn fingerprint(&self) -> String {
        self.state.node.fingerprint()
    }

    fn abort(&self) {
        self.handle.abort();
    }
}

struct Person {
    login: LoginResponse,
    device_id: String,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind free port")
        .local_addr()
        .expect("free port addr")
        .port()
}

/// Fixed port *and* matching `public_url`: a signed `X-Svyaz-Sender-Url` must
/// point at the real listener, otherwise discovery looks at the default
/// development port instead of this node.
fn config(dir: &Path, port: u16) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.port = port;
    config.public_url = format!("http://127.0.0.1:{port}");
    config.federation_mode = FederationMode::Allowlist;
    config.federation_allow_private_net = true;
    config.federation_outbox_retry_base_ms = 100;
    config.federation_outbox_max_attempts = 200;
    // A real stamp at 19 bits would dominate the test runtime; 8 bits still
    // exercises the exact hash, freshness and replay rules.
    config.pow_difficulty_bits = 8;
    config
}

/// Embedded TURN relay on an ephemeral UDP port: enough for both nodes to mint
/// their own short-lived credentials in a direct call.
fn enable_relay(config: &mut ServerConfig) {
    config.turn_enabled = true;
    config.turn_bind_addr = "127.0.0.1:0".to_string();
    config.turn_public_ip = Some("127.0.0.1".to_string());
}

/// Embedded SFU plus relay; only the owner node of a federated group needs it.
fn enable_sfu(config: &mut ServerConfig) {
    enable_relay(config);
    config.sfu_bind_addr = Some("127.0.0.1:0".to_string());
    config.sfu_public_ip = Some("127.0.0.1".to_string());
}

async fn spawn(_dir: &Path, config: ServerConfig) -> TestNode {
    let mut last = String::new();
    for _ in 0..30 {
        match spawn_test_server_with_state(config.clone()).await {
            Ok((addr, handle, state)) => {
                return TestNode {
                    base: format!("http://{addr}"),
                    handle,
                    state,
                }
            }
            Err(error) => {
                last = error.to_string();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    panic!("could not bind the test node: {last}");
}

fn allow_peer(target: &AppState, peer: &TestNode) {
    let now = now_ms();
    target
        .db
        .upsert_federation_peer(&FederationPeer {
            node_id: peer.node_id(),
            public_key: peer.state.node.public_key_b64(),
            fingerprint: peer.fingerprint(),
            base_url: peer.base.clone(),
            node_name: peer.state.config.node_name.clone(),
            trust_state: federation::TRUST_ALLOWED.to_string(),
            created_at: now,
            updated_at: now,
            last_seen_at: Some(now),
            last_error: None,
        })
        .expect("store peer");
}

fn trust_both(a: &TestNode, b: &TestNode) {
    allow_peer(&a.state, b);
    allow_peer(&b.state, a);
}

async fn register(client: &reqwest::Client, node: &TestNode, username: &str) -> Person {
    let identity = IdentityKeys::generate();
    let device_id = format!("{username}-device");
    let response = client
        .post(format!("{}/api/auth/register", node.base))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: Some(format!("{username} display")),
            public_key: Some(identity.public_b64()),
            invite_code: None,
            device_name: Some(device_id.clone()),
            device_id: Some(device_id.clone()),
        })
        .send()
        .await
        .expect("register request");
    assert!(
        response.status().is_success(),
        "register {username}: {}",
        response.status()
    );
    let login: LoginResponse = response.json().await.expect("register json");
    Person { login, device_id }
}

fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
        } else {
            bits += byte.leading_zeros();
            break;
        }
    }
    bits
}

/// Solve the node's first-contact stamp exactly as a client would. The node
/// returns the canonical `sender|recipient` pair, so the test never guesses it.
async fn pow_for(client: &reqwest::Client, node: &TestNode, token: &str, handle: &str) -> PowStamp {
    let params: PowParamsResponse = client
        .get(format!("{}/api/federation/pow/params", node.base))
        .bearer_auth(token)
        .query(&[("handle", handle)])
        .send()
        .await
        .expect("pow params request")
        .json()
        .await
        .expect("pow params json");
    let timestamp = now_ms();
    for attempt in 0u64.. {
        let nonce = format!("{attempt:x}");
        let payload = PowStamp::payload(&params.sender, &params.recipient, timestamp, &nonce);
        if leading_zero_bits(blake3::hash(payload.as_bytes()).as_bytes()) >= params.difficulty_bits
        {
            return PowStamp {
                nonce,
                difficulty: params.difficulty_bits,
                timestamp,
            };
        }
    }
    unreachable!()
}

async fn create_remote_chat(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    handle: &str,
) -> ChatDto {
    let pow = pow_for(client, node, token, handle).await;
    let response = client
        .post(format!("{}/api/chats", node.base))
        .bearer_auth(token)
        .json(&CreateChatRequest {
            peer_username: handle.to_string(),
            pow: Some(pow),
        })
        .send()
        .await
        .expect("create chat request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "create chat {handle}: {}",
        response.text().await.unwrap_or_default()
    );
    response.json().await.expect("chat json")
}

async fn accept_request(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
) -> ChatDto {
    let response = client
        .post(format!("{}/api/chats/{chat_id}/accept", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("accept request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "accept: {}",
        response.text().await.unwrap_or_default()
    );
    response.json().await.expect("accept json")
}

async fn chats(client: &reqwest::Client, node: &TestNode, token: &str) -> Vec<ChatDto> {
    client
        .get(format!("{}/api/chats", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("chats request")
        .json()
        .await
        .expect("chats json")
}

async fn member_keys(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
) -> Vec<ChatMemberKey> {
    client
        .get(format!("{}/api/chats/{chat_id}/members", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("keys request")
        .json()
        .await
        .expect("keys json")
}

/// Deliver the first `dm.message` of a new federated chat. Creating a chat
/// alone never leaves the node: the introduction is what makes the callee's
/// node create its side of the conversation in the quiet «Запросы» folder.
async fn send_introduction(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
    callee_device_id: &str,
) {
    let keys = member_keys(client, node, token, chat_id).await;
    let device = keys
        .iter()
        .flat_map(|member| member.devices.iter())
        .find(|device| device.device_id == callee_device_id)
        .unwrap_or_else(|| panic!("device {callee_device_id} not published"));
    let recipients = vec![RecipientKey {
        user_id: "any".to_string(),
        device_id: device.device_id.clone(),
        public_key: messeger_crypto::parse_public_key(
            device.public_key.as_deref().expect("device key"),
        )
        .expect("parse device key"),
    }];
    let envelope = encrypt_message(
        &MessagePayload::text("здравствуйте, это первый контакт"),
        chat_id,
        &recipients,
    )
    .expect("encrypt introduction");
    let response = client
        .post(format!("{}/api/messages", node.base))
        .bearer_auth(token)
        .json(&SendTextRequest {
            client_id: None,
            chat_id: chat_id.to_string(),
            body: String::new(),
            envelope: Some(envelope),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send introduction");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "introduction: {}",
        response.text().await.unwrap_or_default()
    );
}

async fn call_info(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
) -> GroupCallInfo {
    let response = client
        .get(format!("{}/api/chats/{chat_id}/call", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("call info request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "call info: {}",
        response.text().await.unwrap_or_default()
    );
    response.json().await.expect("call info json")
}

async fn error_code(response: reqwest::Response) -> String {
    let value: serde_json::Value = response.json().await.expect("error json");
    value
        .get("code")
        .and_then(|code| code.as_str())
        .unwrap_or_default()
        .to_string()
}

async fn create_federated_group(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    title: &str,
    handles: &[String],
) -> ChatDto {
    let response = client
        .post(format!("{}/api/chats/group", node.base))
        .bearer_auth(token)
        .json(&CreateGroupChatRequest {
            title: title.to_string(),
            description: Some("federated group call".to_string()),
            invitee_ids: Vec::new(),
            members: handles.to_vec(),
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("create group request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "create group: {}",
        response.text().await.unwrap_or_default()
    );
    response.json().await.expect("group chat json")
}

/// Sign and deliver one `call.*`/`group_call.*` event directly, as a node would.
async fn signed_call_event<T: serde::Serialize>(
    client: &reqwest::Client,
    signer: &TestNode,
    target: &TestNode,
    event_type: &str,
    payload: &T,
) -> reqwest::Response {
    let envelope = federation::FederationEventEnvelope {
        event_id: uuid::Uuid::new_v4().to_string(),
        event_type: event_type.to_string(),
        created_at: now_ms(),
        payload: serde_json::to_value(payload).expect("payload json"),
    };
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers = federation::sign_s2s_at(
        &signer.state.node,
        "POST",
        federation::CALLS_PATH,
        &body,
        &signer.base,
        now_ms() / 1000,
    );
    headers
        .apply(client.post(format!("{}{}", target.base, federation::CALLS_PATH)))
        .body(body)
        .send()
        .await
        .expect("signed calls request")
}

async fn wait_until<F, Fut>(secs: u64, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check().await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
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

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let text = serde_json::to_string(event).expect("encode client event");
    socket
        .send(Message::Text(text))
        .await
        .expect("send client event");
}

/// Next server event whose frame satisfies `done`, within `secs` overall.
async fn next_matching<F>(socket: &mut Ws, secs: u64, mut done: F) -> ServerEvent
where
    F: FnMut(&ServerEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for the expected ws event"
        );
        let frame = tokio::time::timeout(remaining, socket.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for the expected ws event"))
            .expect("ws stream closed")
            .expect("ws frame error");
        match frame {
            Message::Text(text) => {
                let event: ServerEvent = serde_json::from_str(text.as_str()).expect("event json");
                if done(&event) {
                    return event;
                }
            }
            Message::Close(_) => panic!("server closed the ws connection"),
            _ => {}
        }
    }
}

/// Keep every event until `done` accepts the collected set.
async fn collect_until<F>(socket: &mut Ws, secs: u64, mut done: F) -> Vec<ServerEvent>
where
    F: FnMut(&[ServerEvent]) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut events = Vec::new();
    while !done(&events) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for the expected ws events, got: {:?}",
            events
        );
        let frame = tokio::time::timeout(remaining, socket.next())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "timed out waiting for the expected ws events, got: {:?}",
                    events
                )
            })
            .expect("ws stream closed")
            .expect("ws frame error");
        match frame {
            Message::Text(text) => {
                let event: ServerEvent = serde_json::from_str(text.as_str()).expect("event json");
                events.push(event);
            }
            Message::Close(_) => panic!("server closed the ws connection"),
            _ => {}
        }
    }
    events
}

/// Credentials of the TURN entries in a call: a direct call must carry one set
/// per node, each bound to the same `call_id`.
fn turn_credentials(call: &CallDto) -> Vec<String> {
    call.ice_servers
        .iter()
        .filter_map(|entry| entry.credential.clone())
        .collect()
}

fn turn_usernames(call: &CallDto) -> Vec<String> {
    call.ice_servers
        .iter()
        .filter_map(|entry| entry.username.clone())
        .collect()
}

fn sfu_participants(node: &TestNode, chat_id: &str) -> Vec<GroupCallParticipant> {
    node.state
        .media
        .as_ref()
        .and_then(|media| media.sfu())
        .map(|sfu| sfu.participants(chat_id))
        .unwrap_or_default()
}

fn group_config(
    events: &[ServerEvent],
) -> Option<(Vec<IceServerConfig>, Option<String>, Option<String>)> {
    events.iter().find_map(|event| match event {
        ServerEvent::GroupCallConfig {
            ice_servers,
            owner_node_id,
            owner_node_name,
            ..
        } => Some((
            ice_servers.clone(),
            owner_node_id.clone(),
            owner_node_name.clone(),
        )),
        _ => None,
    })
}

fn participants_with_device(events: &[ServerEvent], device_id: &str) -> Vec<GroupCallParticipant> {
    events
        .iter()
        .filter_map(|event| match event {
            ServerEvent::GroupCallParticipants { participants, .. } => Some(participants),
            _ => None,
        })
        .find(|participants| participants.iter().any(|p| p.device_id == device_id))
        .cloned()
        .unwrap_or_default()
}

/// A federated group on three nodes: A owns the group (and its SFU), B and C
/// are members on independent nodes.
struct Group {
    a: TestNode,
    b: TestNode,
    c: TestNode,
    chat_id: String,
    alice: Person,
    bob: Person,
    carol: Person,
    _dirs: [tempfile::TempDir; 3],
}

impl Group {
    async fn start(client: &reqwest::Client) -> Group {
        let dir_a = tempfile::tempdir().expect("dir a");
        let dir_b = tempfile::tempdir().expect("dir b");
        let dir_c = tempfile::tempdir().expect("dir c");
        let mut config_a = config(dir_a.path(), free_port());
        enable_sfu(&mut config_a);
        let a = spawn(dir_a.path(), config_a).await;
        let b = spawn(dir_b.path(), config(dir_b.path(), free_port())).await;
        let c = spawn(dir_c.path(), config(dir_c.path(), free_port())).await;
        trust_both(&a, &b);
        trust_both(&a, &c);
        trust_both(&b, &c);
        let alice = register(client, &a, "alice").await;
        let bob = register(client, &b, "bob").await;
        let carol = register(client, &c, "carol").await;

        let chat = create_federated_group(
            client,
            &a,
            &alice.login.token,
            "Конференция",
            &[
                format!("bob@{}", b.node_id()),
                format!("carol@{}", c.node_id()),
            ],
        )
        .await;
        assert!(chat.id.starts_with("fedgrp-"));
        for (node, person) in [(&b, &bob), (&c, &carol)] {
            let joined = wait_until(20, || async {
                chats(client, node, &person.login.token)
                    .await
                    .iter()
                    .any(|row| {
                        row.id == chat.id
                            && row.owner_node_id.as_deref() == Some(a.node_id().as_str())
                    })
            })
            .await;
            assert!(joined, "the group invite must reach {}", node.node_id());
        }

        Group {
            chat_id: chat.id,
            a,
            b,
            c,
            alice,
            bob,
            carol,
            _dirs: [dir_a, dir_b, dir_c],
        }
    }
}

#[tokio::test]
async fn direct_call_rings_answers_and_hangs_up_on_both_nodes() {
    let client = reqwest::Client::new();
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let mut config_a = config(dir_a.path(), free_port());
    enable_relay(&mut config_a);
    let mut config_b = config(dir_b.path(), free_port());
    enable_relay(&mut config_b);
    let a = spawn(dir_a.path(), config_a).await;
    let b = spawn(dir_b.path(), config_b).await;
    trust_both(&a, &b);
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;

    let chat = create_remote_chat(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    assert_eq!(chat.request_state, "outgoing_request");
    let invitee = chat
        .peer_id
        .clone()
        .expect("the federated direct chat has a shadow peer");

    // The callee's node learns about the request, Bob accepts it and only then
    // the initiator is allowed to call.
    send_introduction(&client, &a, &alice.login.token, &chat.id, &bob.device_id).await;
    let reached = wait_until(20, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "incoming_request")
    })
    .await;
    assert!(reached, "the request must reach the callee node");
    let accepted = accept_request(&client, &b, &bob.login.token, &chat.id).await;
    assert_eq!(accepted.request_state, "none");
    let unlocked = wait_until(20, || async {
        chats(&client, &a, &alice.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "the accept decision must unlock the caller");

    let mut alice_ws = connect_ws(&a.base, &alice.login.token).await;
    let mut bob_ws = connect_ws(&b.base, &bob.login.token).await;
    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![invitee.clone()],
        },
    )
    .await;

    // 1. The caller rings locally with its own ephemeral TURN credentials and
    //    the peer-node badge.
    let started = match next_matching(&mut alice_ws, 20, |event| match event {
        ServerEvent::CallUpdated { call } => {
            call.chat_id == chat.id
                && call.peer_node_id.is_some()
                && turn_credentials(call).len() == 1
        }
        _ => false,
    })
    .await
    {
        ServerEvent::CallUpdated { call } => call,
        other => panic!("expected CallUpdated, got {other:?}"),
    };
    assert_eq!(
        started.state_of(&alice.login.user.id),
        Some(CallParticipantState::Joined)
    );
    assert_eq!(
        started.state_of(&invitee),
        Some(CallParticipantState::Ringing)
    );
    assert_eq!(started.peer_node_id.as_deref(), Some(b.node_id().as_str()));
    assert_eq!(
        started.peer_node_name.as_deref(),
        Some(b.state.config.node_name.as_str())
    );
    let bound_to_call = format!("call:{}", started.call_id);
    for username in turn_usernames(&started) {
        assert!(
            username.ends_with(&bound_to_call),
            "TURN credential {username} must be bound to {bound_to_call}"
        );
    }
    assert_eq!(started.ice_servers.len(), 2, "one stun + one turn entry");

    // 2. The callee node starts ringing with the caller's credentials.
    let bob_chat = chats(&client, &b, &bob.login.token)
        .await
        .into_iter()
        .find(|row| row.id == chat.id)
        .expect("the callee has the same chat");
    let caller_shadow = bob_chat
        .peer_id
        .clone()
        .expect("callee sees the caller as a shadow peer");
    let incoming = match next_matching(&mut bob_ws, 20, |event| match event {
        ServerEvent::CallIncoming { call } => call.call_id == started.call_id,
        _ => false,
    })
    .await
    {
        ServerEvent::CallIncoming { call } => call,
        other => panic!("expected CallIncoming, got {other:?}"),
    };
    assert_eq!(
        incoming.state_of(&bob.login.user.id),
        Some(CallParticipantState::Ringing)
    );
    assert_eq!(
        incoming.state_of(&caller_shadow),
        Some(CallParticipantState::Joined)
    );
    assert_eq!(incoming.peer_node_id.as_deref(), Some(a.node_id().as_str()));
    assert_eq!(turn_credentials(&incoming), turn_credentials(&started));

    // 3. Accept: the answering node adds its own relay credentials, and the
    //    caller merges them, so both peers can relay through either node.
    send_client(
        &mut bob_ws,
        &ClientEvent::AcceptCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    let bob_joined = match next_matching(&mut bob_ws, 20, |event| match event {
        ServerEvent::CallUpdated { call } => {
            call.call_id == started.call_id
                && call.state_of(&bob.login.user.id) == Some(CallParticipantState::Joined)
                && turn_credentials(call).len() == 2
        }
        _ => false,
    })
    .await
    {
        ServerEvent::CallUpdated { call } => call,
        other => panic!("expected CallUpdated, got {other:?}"),
    };
    let alice_joined = match next_matching(&mut alice_ws, 20, |event| match event {
        ServerEvent::CallUpdated { call } => {
            call.call_id == started.call_id
                && call.state_of(&invitee) == Some(CallParticipantState::Joined)
                && turn_credentials(call).len() == 2
        }
        _ => false,
    })
    .await
    {
        ServerEvent::CallUpdated { call } => call,
        other => panic!("expected CallUpdated, got {other:?}"),
    };
    let mut caller_credentials = turn_credentials(&alice_joined);
    let mut callee_credentials = turn_credentials(&bob_joined);
    caller_credentials.sort();
    callee_credentials.sort();
    assert_eq!(
        caller_credentials, callee_credentials,
        "both nodes must end up with the same pair of ephemeral relays"
    );
    for username in turn_usernames(&alice_joined) {
        assert!(username.ends_with(&bound_to_call));
    }

    // 4. SDP/ICE travel in both directions through the S2S call lane.
    send_client(
        &mut alice_ws,
        &ClientEvent::CallSignal {
            call_id: started.call_id.clone(),
            to_user_id: invitee.clone(),
            signal: CallSignal::Offer {
                sdp: "v=0\r\no=alice 1 1 IN IP4 127.0.0.1\r\n".to_string(),
            },
        },
    )
    .await;
    let offer = next_matching(&mut bob_ws, 20, |event| match event {
        ServerEvent::CallSignal {
            call_id, signal, ..
        } => call_id == &started.call_id && matches!(signal, CallSignal::Offer { .. }),
        _ => false,
    })
    .await;
    match offer {
        ServerEvent::CallSignal {
            from_user_id,
            signal,
            ..
        } => {
            assert_eq!(from_user_id, caller_shadow);
            match signal {
                CallSignal::Offer { sdp } => assert!(sdp.starts_with("v=0")),
                other => panic!("expected an SDP offer, got {other:?}"),
            }
        }
        other => panic!("expected CallSignal, got {other:?}"),
    }

    send_client(
        &mut bob_ws,
        &ClientEvent::CallSignal {
            call_id: started.call_id.clone(),
            to_user_id: caller_shadow.clone(),
            signal: CallSignal::Answer {
                sdp: "v=0\r\no=bob 1 1 IN IP4 127.0.0.1\r\n".to_string(),
            },
        },
    )
    .await;
    let answer = next_matching(&mut alice_ws, 20, |event| match event {
        ServerEvent::CallSignal {
            call_id, signal, ..
        } => call_id == &started.call_id && matches!(signal, CallSignal::Answer { .. }),
        _ => false,
    })
    .await;
    match answer {
        ServerEvent::CallSignal {
            from_user_id,
            signal,
            ..
        } => {
            assert_eq!(from_user_id, invitee);
            match signal {
                CallSignal::Answer { sdp } => assert!(sdp.starts_with("v=0")),
                other => panic!("expected an SDP answer, got {other:?}"),
            }
        }
        other => panic!("expected CallSignal, got {other:?}"),
    }

    // 5. A hangup closes the room on both nodes.
    send_client(
        &mut bob_ws,
        &ClientEvent::LeaveCall {
            call_id: started.call_id.clone(),
        },
    )
    .await;
    next_matching(&mut bob_ws, 20, |event| {
        matches!(event, ServerEvent::CallEnded { call_id, .. } if call_id == &started.call_id)
    })
    .await;
    let ended = next_matching(&mut alice_ws, 20, |event| {
        matches!(event, ServerEvent::CallEnded { call_id, .. } if call_id == &started.call_id)
    })
    .await;
    match ended {
        ServerEvent::CallEnded { reason, .. } => {
            assert!(
                !reason.is_empty(),
                "the end reason is reported to the client"
            )
        }
        other => panic!("expected CallEnded, got {other:?}"),
    }
    assert!(a.state.calls.snapshot(&started.call_id).is_none());
    assert!(b.state.calls.snapshot(&started.call_id).is_none());
}

#[tokio::test]
async fn pending_requests_cannot_be_called_and_a_foreign_signer_is_refused() {
    let client = reqwest::Client::new();
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), config(dir_a.path(), free_port())).await;
    let b = spawn(dir_b.path(), config(dir_b.path(), free_port())).await;
    let c = spawn(dir_c.path(), config(dir_c.path(), free_port())).await;
    trust_both(&a, &b);
    // C is a perfectly trusted peer of B; only the *content* of its event is
    // forged, so the signature check passes and the spoofing guard must fire.
    allow_peer(&b.state, &c);
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    register(&client, &c, "carol").await;

    let chat = create_remote_chat(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    let invitee = chat
        .peer_id
        .clone()
        .expect("the federated direct chat has a shadow peer");
    send_introduction(&client, &a, &alice.login.token, &chat.id, &bob.device_id).await;
    let delivered = wait_until(20, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id)
    })
    .await;
    assert!(delivered, "the request must reach the callee node");

    // 1. The caller's own node refuses to call a chat that is still a request.
    let mut alice_ws = connect_ws(&a.base, &alice.login.token).await;
    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![invitee],
        },
    )
    .await;
    let refused = next_matching(
        &mut alice_ws,
        10,
        |event| matches!(event, ServerEvent::Error { code, .. } if code == "request_pending"),
    )
    .await;
    assert!(matches!(refused, ServerEvent::Error { .. }));

    // 2. A correctly signed offer for the same unaccepted chat is answered with
    //    403 by the callee's node as well (both ends enforce the policy).
    let offer = CallOfferPayload {
        sender_node_id: a.node_id(),
        call_id: uuid::Uuid::new_v4().to_string(),
        chat_id: chat.id.clone(),
        caller_username: "alice".to_string(),
        caller_node_id: a.node_id(),
        caller_display_name: "alice display".to_string(),
        callee_username: "bob".to_string(),
        kind: CallKind::Audio,
        ice_servers: Vec::new(),
    };
    let response = signed_call_event(&client, &a, &b, federation::EVENT_CALL_OFFER, &offer).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "request_pending");
    assert!(
        b.state.calls.snapshot(&offer.call_id).is_none(),
        "a refused request must not create a room on the callee"
    );

    // 3. A valid Ed25519 signature is not enough: the payload claims to come
    //    from node A while node C actually signed it.
    let forged = CallOfferPayload {
        sender_node_id: a.node_id(),
        caller_node_id: a.node_id(),
        caller_username: "alice".to_string(),
        ..offer
    };
    let response = signed_call_event(&client, &c, &b, federation::EVENT_CALL_OFFER, &forged).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_spoofed_sender");
    assert!(b.state.calls.snapshot(&forged.call_id).is_none());
}

#[tokio::test]
async fn group_call_is_hosted_by_the_owner_and_a_kick_evicts_the_member() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();

    let mut bob_ws = connect_ws(&group.b.base, &group.bob.login.token).await;
    let mut carol_ws = connect_ws(&group.c.base, &group.carol.login.token).await;

    // The member node asks the owner for ephemeral credentials before the
    // client builds its peer connection.
    let info = call_info(&client, &group.b, &group.bob.login.token, &chat_id).await;
    assert_eq!(
        info.owner_node_id.as_deref(),
        Some(group.a.node_id().as_str())
    );
    assert_eq!(
        info.owner_node_name.as_deref(),
        Some(group.a.state.config.node_name.as_str())
    );
    assert!(
        !info.ice_servers.is_empty(),
        "a member node must fetch the owner's ephemeral relay"
    );

    // 1. B joins: its node forwards `group_call.join` to the owner's SFU and
    //    delivers the owner's answer (config, participants, SFU offer).
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: chat_id.clone(),
        },
    )
    .await;
    let bob_events = collect_until(&mut bob_ws, 20, |events| {
        let config = group_config(events).is_some();
        let joined = !participants_with_device(events, &group.bob.device_id).is_empty();
        let offer = events.iter().any(
            |event| matches!(event, ServerEvent::GroupCallSdp { kind, .. } if kind == "offer"),
        );
        config && joined && offer
    })
    .await;
    let (ice, owner_id, owner_name) =
        group_config(&bob_events).expect("the owner's call config reaches the member");
    assert!(
        !ice.is_empty(),
        "the owner's ephemeral TURN entries must reach the member device"
    );
    assert_eq!(owner_id.as_deref(), Some(group.a.node_id().as_str()));
    assert_eq!(
        owner_name.as_deref(),
        Some(group.a.state.config.node_name.as_str())
    );
    assert!(
        ice.iter().any(|entry| entry
            .username
            .as_deref()
            .is_some_and(|name| name.ends_with(&format!("call:group-{chat_id}")))),
        "group credentials are bound to the room, not to the user"
    );

    // 2. The owner's node hosts the room under a synthetic `fed:` session and
    //    its SFU offers media to the remote device.
    let hosted = wait_until(10, || async {
        sfu_participants(&group.a, &chat_id)
            .iter()
            .any(|p| p.device_id == group.bob.device_id)
    })
    .await;
    assert!(hosted, "B must appear in the owner's SFU room");

    // The owner's own client discovers the active call through `/call`.
    let owner_view = call_info(&client, &group.a, &group.alice.login.token, &chat_id).await;
    assert!(owner_view.active);
    assert!(owner_view
        .participants
        .iter()
        .any(|p| p.device_id == group.bob.device_id));

    // C has not joined yet, but its node still got `group_call.state` and shows
    // the banner because the owner fans the snapshot to every member node.
    let banner = next_matching(&mut carol_ws, 20, |event| match event {
        ServerEvent::GroupCallParticipants { participants, .. } => participants
            .iter()
            .any(|p| p.device_id == group.bob.device_id),
        _ => false,
    })
    .await;
    assert!(matches!(banner, ServerEvent::GroupCallParticipants { .. }));

    // 3. C joins too: the room now has two remote peers and C gets an SFU offer.
    send_client(
        &mut carol_ws,
        &ClientEvent::GroupCallJoin {
            chat_id: chat_id.clone(),
        },
    )
    .await;
    let carol_events = collect_until(&mut carol_ws, 20, |events| {
        let joined = !participants_with_device(events, &group.carol.device_id).is_empty();
        let offer = events.iter().any(
            |event| matches!(event, ServerEvent::GroupCallSdp { kind, .. } if kind == "offer"),
        );
        joined && offer
    })
    .await;
    assert!(
        !participants_with_device(&carol_events, &group.carol.device_id).is_empty(),
        "C must receive the room snapshot"
    );
    let both = wait_until(10, || async {
        sfu_participants(&group.a, &chat_id).len() == 2
    })
    .await;
    assert!(both, "the owner's SFU must host both member devices");

    // Answer the SFU offer and report media state; the flag travels over S2S
    // and lands in the owner's participant snapshot.
    send_client(
        &mut carol_ws,
        &ClientEvent::GroupCallSdp {
            chat_id: chat_id.clone(),
            sdp: "v=0\r\no=carol 1 1 IN IP4 127.0.0.1\r\n".to_string(),
            kind: "answer".to_string(),
        },
    )
    .await;
    send_client(
        &mut carol_ws,
        &ClientEvent::GroupCallState {
            chat_id: chat_id.clone(),
            muted: Some(true),
            camera_on: Some(true),
            screen_sharing: Some(false),
            audio_level: Some(0.5),
        },
    )
    .await;
    send_client(
        &mut carol_ws,
        &ClientEvent::GroupCallIce {
            chat_id: chat_id.clone(),
            candidate: "candidate:1 1 udp 2122260223 127.0.0.1 50000 typ host".to_string(),
        },
    )
    .await;
    let muted = wait_until(10, || async {
        sfu_participants(&group.a, &chat_id)
            .iter()
            .any(|p| p.device_id == group.carol.device_id && p.muted && p.camera_on)
    })
    .await;
    assert!(
        muted,
        "media state reported by a member device must reach the owner's SFU"
    );

    // 4. The owner's admin kicks C: the SFU drops the device, C's node receives
    //    `group_call.evict` and closes the overlay with a clear reason.
    let keys = member_keys(&client, &group.a, &group.alice.login.token, &chat_id).await;
    let carol_id = keys
        .iter()
        .find(|key| key.username.starts_with("carol@"))
        .expect("carol is a shadow member on the owner")
        .user_id
        .clone();
    let response = client
        .delete(format!(
            "{}/api/chats/{chat_id}/members/{carol_id}",
            group.a.base
        ))
        .bearer_auth(&group.alice.login.token)
        .send()
        .await
        .expect("kick request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "kick: {}",
        response.text().await.unwrap_or_default()
    );
    let evicted = collect_until(&mut carol_ws, 20, |events| {
        let ended = events.iter().any(
            |event| matches!(event, ServerEvent::GroupCallEnded { chat_id: id } if id == &chat_id),
        );
        let reason = events.iter().any(|event| {
            matches!(event, ServerEvent::Error { code, .. } if code == "group_call_evicted")
        });
        ended && reason
    })
    .await;
    assert!(evicted.iter().any(|event| matches!(
        event,
        ServerEvent::Error { code, .. } if code == "group_call_evicted"
    )));
    let removed = wait_until(10, || async {
        !sfu_participants(&group.a, &chat_id)
            .iter()
            .any(|p| p.device_id == group.carol.device_id)
    })
    .await;
    assert!(removed, "the kicked device must leave the SFU room");

    // 5. The last participant leaves and the room closes.
    send_client(
        &mut bob_ws,
        &ClientEvent::GroupCallLeave {
            chat_id: chat_id.clone(),
        },
    )
    .await;
    let closed = wait_until(10, || async {
        sfu_participants(&group.a, &chat_id).is_empty()
    })
    .await;
    assert!(closed, "the last leave must end the owner's SFU room");
    let idle = call_info(&client, &group.a, &group.alice.login.token, &chat_id).await;
    assert!(!idle.active);
    assert!(idle.participants.is_empty());
}

fn carol_join(group: &Group) -> GroupCallJoinPayload {
    GroupCallJoinPayload {
        chat_id: group.chat_id.clone(),
        owner_node_id: group.a.node_id(),
        sender_node_id: group.c.node_id(),
        username: "carol".into(),
        device_id: group.carol.device_id.clone(),
        display_name: "Carol".into(),
        sdp: None,
    }
}

#[tokio::test]
async fn wave3c_leave_evicts() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let chat = &g.chat_id;
    let response = signed_call_event(
        &client,
        &g.c,
        &g.a,
        federation::EVENT_GROUP_CALL_JOIN,
        &carol_join(&g),
    )
    .await;
    assert!(response.status().is_success());
    assert!(wait_until(5, || async { !sfu_participants(&g.a, chat).is_empty() }).await);
    let id = sfu_participants(&g.a, chat)[0].user_id.clone();
    client
        .post(format!("{}/api/chats/{chat}/leave", g.c.base))
        .bearer_auth(&g.carol.login.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(wait_until(20, || async { !g.a.state.db.is_member(chat, &id).unwrap() }).await);
    assert!(
        wait_until(3, || async {
            g.a.state
                .federated_calls
                .remotes_for_user(chat, &id)
                .is_empty()
                && sfu_participants(&g.a, chat).is_empty()
        })
        .await
    );
}

#[tokio::test]
async fn wave3c_channel_denied() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    g.a.state
        .db
        .set_channel_settings(&g.chat_id, Some(true), None)
        .unwrap();
    for kind in [
        federation::EVENT_GROUP_CALL_CONFIG,
        federation::EVENT_GROUP_CALL_JOIN,
    ] {
        let response = signed_call_event(&client, &g.c, &g.a, kind, &carol_join(&g)).await;
        assert_eq!(error_code(response).await, "group_call_unavailable");
    }
    assert!(sfu_participants(&g.a, &g.chat_id).is_empty());
}

#[tokio::test]
async fn only_the_owner_can_drive_group_call_state_and_removed_members_cannot_join() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();

    // 1. A trusted node cannot fabricate an owner snapshot even with a valid
    //    Ed25519 signature: the sender identity is checked against the payload.
    let forged = GroupCallSnapshotPayload {
        chat_id: chat_id.clone(),
        owner_node_id: group.a.node_id(),
        sender_node_id: group.a.node_id(),
        participants: Vec::new(),
        reason: String::new(),
    };
    let response = signed_call_event(
        &client,
        &group.c,
        &group.a,
        federation::EVENT_GROUP_CALL_STATE,
        &forged,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_spoofed_owner");

    // The owner's mirror was not touched by the forged event.
    assert!(group
        .a
        .state
        .federated_calls
        .participants(&chat_id)
        .is_empty());

    // 2. Remove Carol from the group, then try to enter the owner's SFU as her.
    let keys = member_keys(&client, &group.a, &group.alice.login.token, &chat_id).await;
    let carol_id = keys
        .iter()
        .find(|key| key.username.starts_with("carol@"))
        .expect("carol is a shadow member on the owner")
        .user_id
        .clone();
    let response = client
        .delete(format!(
            "{}/api/chats/{chat_id}/members/{carol_id}",
            group.a.base
        ))
        .bearer_auth(&group.alice.login.token)
        .send()
        .await
        .expect("kick request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "kick: {}",
        response.text().await.unwrap_or_default()
    );

    let join = GroupCallJoinPayload {
        chat_id: chat_id.clone(),
        owner_node_id: group.a.node_id(),
        sender_node_id: group.c.node_id(),
        username: "carol".to_string(),
        device_id: group.carol.device_id.clone(),
        display_name: "carol display".to_string(),
        sdp: None,
    };
    let response = signed_call_event(
        &client,
        &group.c,
        &group.a,
        federation::EVENT_GROUP_CALL_JOIN,
        &join,
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "group_member_required");
    assert!(
        group
            .a
            .state
            .federated_calls
            .remotes_for_user(&chat_id, &carol_id)
            .is_empty(),
        "a removed member must not register a remote SFU device"
    );
    assert!(
        sfu_participants(&group.a, &chat_id).is_empty(),
        "the owner's SFU room stays empty"
    );
}

#[tokio::test]
async fn an_offline_node_fails_fast_and_never_queues_call_signalling() {
    let client = reqwest::Client::new();
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), config(dir_a.path(), free_port())).await;
    let b = spawn(dir_b.path(), config(dir_b.path(), free_port())).await;
    trust_both(&a, &b);
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;

    let chat = create_remote_chat(
        &client,
        &a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    send_introduction(&client, &a, &alice.login.token, &chat.id, &bob.device_id).await;
    let delivered = wait_until(20, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "incoming_request")
    })
    .await;
    assert!(delivered, "the request must reach the callee node");
    accept_request(&client, &b, &bob.login.token, &chat.id).await;
    let unlocked = wait_until(20, || async {
        chats(&client, &a, &alice.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "the accept decision must unlock the caller");
    let invitee = chat
        .peer_id
        .clone()
        .expect("the federated direct chat has a shadow peer");

    let mut alice_ws = connect_ws(&a.base, &alice.login.token).await;

    // The callee node goes away: the offer must fail immediately instead of
    // ringing locally until the timeout or waiting in the outbox.
    b.abort();
    tokio::time::sleep(Duration::from_millis(150)).await;

    send_client(
        &mut alice_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![invitee],
        },
    )
    .await;
    let events = collect_until(&mut alice_ws, 20, |events| {
        let failed = events.iter().any(|event| {
            matches!(event, ServerEvent::Error { code, .. } if code == "remote_node_unreachable")
        });
        let ended = events
            .iter()
            .any(|event| matches!(event, ServerEvent::CallEnded { .. }));
        failed && ended
    })
    .await;

    let call_id = events
        .iter()
        .find_map(|event| match event {
            ServerEvent::CallUpdated { call } => Some(call.call_id.clone()),
            _ => None,
        })
        .expect("the caller sees its own room before the peer failure");
    assert!(
        events.iter().any(
            |event| matches!(event, ServerEvent::CallEnded { call_id: id, .. } if id == &call_id)
        ),
        "an unreachable peer ends the local ring immediately"
    );
    assert!(
        a.state.calls.snapshot(&call_id).is_none(),
        "no half-open room may survive the failed offer"
    );

    // Nothing was queued for a later retry: the outbox contains no signalling.
    let pending = a
        .state
        .db
        .federation_outbox_due(now_ms() + 60_000, 1_000)
        .expect("outbox");
    let queued: Vec<String> = pending
        .iter()
        .map(|row| row.event_type.clone())
        .filter(|event_type| {
            event_type.starts_with("call.") || event_type.starts_with("group_call.")
        })
        .collect();
    assert!(
        queued.is_empty(),
        "call signalling must never enter federation_outbox, found {queued:?}"
    );
}
