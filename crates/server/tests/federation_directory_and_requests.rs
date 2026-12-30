//! Stage 2C — the gossip nickname directory and the quiet «Запросы» folder.
//!
//! * every node gossips only the *signed* records of discoverable accounts of
//!   public nodes, re-verifies the Ed25519 signature and the recomputed
//!   `node_id`, drops forged and blocked records, and never trusts a cache that
//!   has expired;
//! * a nickname of another node is findable through the local verified cache
//!   and comes back with the node badge (name + fingerprint);
//! * the first contact with a stranger needs a proof of work, opens exactly one
//!   text introduction and blocks a second message, any media and any call until
//!   the recipient explicitly accepts;
//! * `contacts_only` refuses the stranger on both nodes — the sender's node
//!   answers `recipient_private` and the recipient's node re-checks the policy
//!   on the raw S2S event;
//! * declining drops the request on both nodes and can block the sender.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "common/e2e.rs"]
mod e2e;
use futures_util::{SinkExt, StreamExt};
use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{self, FederationMode};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{
    now_ms, BlockedUserDto, CallKind, ChatDto, ChatMemberKey, ClientEvent, CreateChatRequest,
    DeclineRequest, DirectorySearchResult, E2eEnvelope, LoginResponse, PowParamsResponse, PowStamp,
    PrivacySettings, RegisterRequest, SendTextRequest, ServerEvent, SetupClaimRequest,
    UpdateNodeSettingsRequest, UpdatePrivacyRequest,
};
use reqwest::StatusCode;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";
const EVENTS_PATH: &str = "/api/federation/v1/events";

struct TestNode {
    base: String,
    state: Arc<AppState>,
}

impl TestNode {
    fn node_id(&self) -> String {
        self.state.node.node_id()
    }

    fn fingerprint(&self) -> String {
        self.state.node.fingerprint()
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

fn config(dir: &Path, mode: FederationMode, port: u16) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.port = port;
    config.public_url = format!("http://127.0.0.1:{port}");
    config.federation_mode = mode;
    config.federation_allow_private_net = true;
    config.federation_outbox_retry_base_ms = 100;
    config.federation_outbox_max_attempts = 200;
    // 8 leading zero bits keep the brute force instant while still exercising
    // the exact hash, freshness and replay rules of the production 19 bits.
    config.pow_difficulty_bits = 8;
    config
}

async fn spawn(dir: &Path, mode: FederationMode, port: u16) -> TestNode {
    let config = config(dir, mode, port);
    let mut last = String::new();
    for _ in 0..30 {
        match spawn_test_server_with_state(config.clone()).await {
            Ok((addr, _handle, state)) => {
                return TestNode {
                    base: format!("http://{addr}"),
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

async fn claim_admin(client: &reqwest::Client, node: &TestNode) -> String {
    let token = node
        .state
        .setup_token
        .clone()
        .expect("a fresh node has a setup token");
    let response = client
        .post(format!("{}/api/setup/claim", node.base))
        .json(&SetupClaimRequest {
            setup_token: token,
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: Some("federation-directory".to_string()),
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("claim request");
    assert!(response.status().is_success(), "claim must succeed");
    let login: LoginResponse = response.json().await.expect("claim json");
    login.token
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

async fn error_code(response: reqwest::Response) -> String {
    let value: serde_json::Value = response.json().await.expect("error json");
    value
        .get("code")
        .and_then(|code| code.as_str())
        .unwrap_or_default()
        .to_string()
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

/// Solve one first-contact stamp. The server hands out the exact canonical
/// strings, so the test never has to guess `sender|recipient`.
fn solve_stamp(sender: &str, recipient: &str, difficulty: u32) -> PowStamp {
    let timestamp = now_ms();
    for attempt in 0u64.. {
        let nonce = format!("{attempt:x}");
        let payload = PowStamp::payload(sender, recipient, timestamp, &nonce);
        if leading_zero_bits(blake3::hash(payload.as_bytes()).as_bytes()) >= difficulty {
            return PowStamp {
                nonce,
                difficulty,
                timestamp,
            };
        }
    }
    unreachable!()
}

async fn pow_for(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    handle: &str,
) -> PowParamsResponse {
    client
        .get(format!("{}/api/federation/pow/params", node.base))
        .bearer_auth(token)
        .query(&[("handle", handle)])
        .send()
        .await
        .expect("pow params request")
        .json()
        .await
        .expect("pow params json")
}

/// Open a federated chat through the real client flow: ask for the canonical
/// strings, solve the stamp and retry.
async fn create_live_chat(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    handle: &str,
) -> ChatDto {
    let params = pow_for(client, node, token, handle).await;
    let pow = solve_stamp(&params.sender, &params.recipient, params.difficulty_bits);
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

async fn set_privacy(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    discoverable: Option<bool>,
    dm_privacy: Option<&str>,
) -> PrivacySettings {
    let response = client
        .patch(format!("{}/api/profile/privacy", node.base))
        .bearer_auth(token)
        .json(&UpdatePrivacyRequest {
            discoverable,
            dm_privacy: dm_privacy.map(str::to_string),
        })
        .send()
        .await
        .expect("privacy request");
    assert!(
        response.status().is_success(),
        "privacy: {}",
        response.status()
    );
    response.json().await.expect("privacy json")
}

async fn set_directory_public(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    directory_public: bool,
) {
    let response = client
        .patch(format!("{}/api/admin/node/settings", node.base))
        .bearer_auth(token)
        .json(&UpdateNodeSettingsRequest {
            directory_public: Some(directory_public),
            ..Default::default()
        })
        .send()
        .await
        .expect("node settings request");
    assert!(
        response.status().is_success(),
        "node settings: {}",
        response.status()
    );
}

async fn sync_directory(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
) -> serde_json::Value {
    let response = client
        .post(format!("{}/api/admin/federation/directory/sync", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("directory sync request");
    assert!(
        response.status().is_success(),
        "directory sync: {}",
        response.status()
    );
    response.json().await.expect("sync report json")
}

async fn directory_search(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    query: &str,
) -> Vec<DirectorySearchResult> {
    client
        .get(format!(
            "{}/api/federation/directory/search?q={query}",
            node.base
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("directory search request")
        .json()
        .await
        .expect("directory search json")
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

fn recipients(keys: &[ChatMemberKey], device_id: &str) -> Vec<RecipientKey> {
    let device = keys
        .iter()
        .flat_map(|member| member.devices.iter())
        .find(|device| device.device_id == device_id)
        .unwrap_or_else(|| panic!("device {device_id} not published"));
    vec![RecipientKey {
        user_id: "any".to_string(),
        device_id: device.device_id.clone(),
        public_key: messeger_crypto::parse_public_key(
            device.public_key.as_deref().expect("device key"),
        )
        .expect("parse device key"),
    }]
}

fn encrypt(chat_id: &str, text: &str, devices: &[RecipientKey]) -> E2eEnvelope {
    encrypt_message(&MessagePayload::text(text), chat_id, devices).expect("encrypt")
}

async fn send_envelope(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
    envelope: E2eEnvelope,
) -> reqwest::Response {
    client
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
        .expect("send message request")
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

#[path = "common/ws.rs"]
mod ws;

async fn connect_ws(base: &str, token: &str) -> Ws {
    ws::connect(base, token, true).await
}

async fn send_client(socket: &mut Ws, event: &ClientEvent) {
    let payload = serde_json::to_string(event).expect("client event json");
    socket.send(Message::Text(payload)).await.expect("ws send");
}

/// Read frames until the requested error code arrives (other live events are
/// skipped), failing the test on timeout.
async fn wait_error_code(socket: &mut Ws, code: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let frame = tokio::time::timeout_at(deadline, socket.next())
            .await
            .expect("timed out waiting for an error frame")
            .expect("ws stream closed")
            .expect("ws frame error");
        let Message::Text(text) = frame else {
            continue;
        };
        let event = ServerEvent::from_json(text.as_str());
        if let ServerEvent::Error { code: actual, .. } = event {
            assert_eq!(actual, code, "unexpected error frame");
            return;
        }
    }
}

/// One signed `dm.message` from node A to node B, exactly as the real sender
/// would pack it. Used to prove the recipient's node enforces its own policy
/// even when a misbehaving peer skips the client flow.
fn raw_dm_body(
    node_a: &TestNode,
    alice: &str,
    recipient: &str,
    chat_id: &str,
    pow: &PowStamp,
) -> serde_json::Value {
    serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "event_type": federation::EVENT_DM_MESSAGE,
        "created_at": now_ms(),
        "payload": {
            "sender_node_id": node_a.node_id(),
            "sender_username": alice,
            "recipient_username": recipient,
            "chat_id": chat_id,
            "message_id": uuid::Uuid::new_v4().to_string(),
            "kind": "text",
            "created_at": now_ms(),
            "e2e": e2e::encrypt_text_for_fixture(chat_id, "intro"),
            "pow": pow,
        },
    })
}

async fn send_raw_dm(
    client: &reqwest::Client,
    from: &TestNode,
    to: &TestNode,
    body: &serde_json::Value,
) -> reqwest::Response {
    let bytes = serde_json::to_vec(body).expect("event json");
    let headers = federation::sign_s2s_at(
        &from.state.node,
        "POST",
        EVENTS_PATH,
        &bytes,
        &from.base,
        now_ms() / 1000,
    );
    headers
        .apply(client.post(format!("{}{EVENTS_PATH}", to.base)))
        .body(bytes)
        .send()
        .await
        .expect("raw dm request")
}

// ---------------------------------------------------------------------------
// Directory gossip
// ---------------------------------------------------------------------------

#[tokio::test]
async fn directory_gossips_only_signed_public_discoverable_records() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    let owner_a = claim_admin(&client, &a).await;
    let owner_b = claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    register(&client, &a, "carol").await;
    let bob = register(&client, &b, "bob").await;

    // Node A is public and alice opts in; carol never opts in, so nothing about
    // her may ever leave the home node.
    set_directory_public(&client, &a, &owner_a, true).await;
    set_privacy(&client, &a, &alice.login.token, Some(true), None).await;

    let report = sync_directory(&client, &b, &owner_b).await;
    assert_eq!(report["peers"].as_u64(), Some(1));
    assert!(
        report["entries"].as_u64().unwrap_or(0) >= 1,
        "alice's signed record must be gossiped: {report}"
    );

    // The nickname is findable from the other node, with its node badge.
    let hits = directory_search(&client, &b, &bob.login.token, "ali").await;
    let hit = hits
        .iter()
        .find(|row| row.username == "alice")
        .expect("alice is searchable from node B");
    assert_eq!(hit.node_id, a.node_id());
    assert_eq!(hit.node_fingerprint, a.fingerprint());
    assert_eq!(hit.canonical_address, format!("alice@{}", a.node_id()));
    let address = format!("ALIce@{}", a.node_id().to_uppercase());
    assert_eq!(
        directory_search(&client, &b, &bob.login.token, &address)
            .await
            .len(),
        1
    );

    let by_url = format!("ALIce@{}", a.base.to_uppercase());
    assert_eq!(
        directory_search(&client, &b, &bob.login.token, &by_url)
            .await
            .len(),
        1
    );

    // A non-discoverable account is never gossiped.
    let carol_hits = directory_search(&client, &b, &bob.login.token, "car").await;
    assert!(
        carol_hits.iter().all(|row| row.username != "carol"),
        "carol did not opt in"
    );

    // The record is self-certifying: the home node's signature is checked
    // against the key embedded in the record itself.
    let peer_a = b
        .state
        .db
        .federation_peer_by_node_id(&a.node_id())
        .expect("query peer")
        .expect("peer A is known");
    let directory = federation::fetch_directory(&b.state, &peer_a)
        .await
        .expect("fetch A directory");
    assert_eq!(directory.node_id, a.node_id());
    let entry = directory
        .entries
        .iter()
        .find(|entry| entry.username == "alice")
        .expect("A publishes alice");
    assert!(
        federation::verify_directory_entry(entry, now_ms()).is_ok(),
        "the honest record verifies"
    );
    let mut forged = entry.clone();
    forged.username = "mallory".to_string();
    assert!(
        federation::verify_directory_entry(&forged, now_ms()).is_err(),
        "a record with a mutated field must not verify"
    );

    // The last local opt-out must revoke even when the response also contains
    // an unrelated gossiped record from the requesting node.
    set_directory_public(&client, &b, &owner_b, true).await;
    set_privacy(&client, &b, &bob.login.token, Some(true), None).await;
    sync_directory(&client, &a, &owner_a).await;
    set_privacy(&client, &a, &alice.login.token, Some(false), None).await;
    sync_directory(&client, &b, &owner_b).await;
    assert!(directory_search(&client, &b, &bob.login.token, "ali")
        .await
        .is_empty());
    set_privacy(&client, &a, &alice.login.token, Some(true), None).await;
    sync_directory(&client, &b, &owner_b).await;
    assert_eq!(
        directory_search(&client, &b, &bob.login.token, "ali")
            .await
            .len(),
        1
    );

    // Turning the switch off stops publishing immediately.
    set_directory_public(&client, &b, &owner_b, false).await;
    sync_directory(&client, &a, &owner_a).await;
    set_directory_public(&client, &a, &owner_a, false).await;
    let directory = federation::fetch_directory(&b.state, &peer_a)
        .await
        .expect("fetch A directory after opt-out");
    assert!(
        directory.entries.is_empty(),
        "a private node publishes nothing"
    );
    sync_directory(&client, &b, &owner_b).await;
    assert!(directory_search(&client, &b, &bob.login.token, "ali")
        .await
        .is_empty());
    set_directory_public(&client, &a, &owner_a, true).await;
    sync_directory(&client, &b, &owner_b).await;

    // A blocked node disappears from the own-node cache as well.
    b.state
        .db
        .set_federation_peer_trust(&a.node_id(), federation::TRUST_BLOCKED, now_ms())
        .expect("block node A");
    let hits = directory_search(&client, &b, &bob.login.token, "ali").await;
    assert!(
        hits.iter().all(|row| row.username != "alice"),
        "a blocked node is hidden from search"
    );
}

// ---------------------------------------------------------------------------
// Requests: PoW, one message, accept
// ---------------------------------------------------------------------------

#[tokio::test]
async fn first_contact_needs_pow_and_stays_one_message_until_accepted() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    let bob_handle = format!("BoB@{}", b.node_id());

    // A bare chat creation is refused: the client must solve a stamp first.
    let response = client
        .post(format!("{}/api/chats", a.base))
        .bearer_auth(&alice.login.token)
        .json(&CreateChatRequest {
            peer_username: bob_handle.clone(),
            pow: None,
        })
        .send()
        .await
        .expect("bare create");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "pow_required");

    let chat = create_live_chat(&client, &a, &alice.login.token, &bob_handle).await;
    assert_eq!(chat.request_state, "outgoing_request");
    let keys = member_keys(&client, &a, &alice.login.token, &chat.id).await;

    // Exactly one text introduction is allowed.
    let intro = encrypt(&chat.id, "здравствуйте", &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, intro).await;
    assert_eq!(response.status(), StatusCode::OK);

    let arrived = wait_until(15, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "incoming_request")
    })
    .await;
    assert!(arrived, "the introduction must open a quiet request on B");

    // A second introduction is refused on the initiator's own node.
    let second = encrypt(&chat.id, "ещё одно", &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, second).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "request_pending");

    // The recipient cannot answer before accepting.
    let b_keys = member_keys(&client, &b, &bob.login.token, &chat.id).await;
    let reply = encrypt(
        &chat.id,
        "подождите",
        &recipients(&b_keys, &alice.device_id),
    );
    let response = send_envelope(&client, &b, &bob.login.token, &chat.id, reply).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "request_pending");

    // No media of any kind inside a request.
    let response = client
        .post(format!("{}/api/media/uploads/init", a.base))
        .bearer_auth(&alice.login.token)
        .json(&serde_json::json!({
            "message_id": uuid::Uuid::new_v4().to_string(),
            "chat_id": chat.id,
            "kind": "file",
            "mime": "application/octet-stream",
            "size_bytes": 10,
            "chunk_count": 1,
        }))
        .send()
        .await
        .expect("media init");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "request_pending");

    // And no calls, even over the live socket.
    let mut bob_ws = connect_ws(&b.base, &bob.login.token).await;
    send_client(
        &mut bob_ws,
        &ClientEvent::StartCall {
            chat_id: chat.id.clone(),
            kind: CallKind::Audio,
            invitee_ids: vec![chat.peer_id.clone().expect("bob's peer id")],
        },
    )
    .await;
    wait_error_code(&mut bob_ws, "request_pending").await;
    drop(bob_ws);

    // The explicit accept unlocks the chat for the recipient...
    let accepted = accept_request(&client, &b, &bob.login.token, &chat.id).await;
    assert_eq!(accepted.request_state, "none");

    // ...and the initiator learns about it over S2S.
    let unlocked = wait_until(15, || async {
        chats(&client, &a, &alice.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "the decision must reach the initiator");

    // A normal exchange is possible now; the intro was preserved.
    let reply = encrypt(
        &chat.id,
        "теперь можно",
        &recipients(&b_keys, &alice.device_id),
    );
    let response = send_envelope(&client, &b, &bob.login.token, &chat.id, reply).await;
    assert_eq!(response.status(), StatusCode::OK);
    let third = encrypt(&chat.id, "спасибо", &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, third).await;
    assert_eq!(response.status(), StatusCode::OK);

    let alice_handle = format!("alice@{}", a.node_id());
    let recipient_handle = format!("bob@{}", b.node_id());
    let stamp = solve_stamp(&alice_handle, &recipient_handle, 8);
    assert!(
        federation::verify_pow(&b.state, &alice_handle, &recipient_handle, &stamp).is_ok(),
        "a fresh stamp is accepted"
    );
    assert!(
        federation::verify_pow(&b.state, &alice_handle, &recipient_handle, &stamp).is_err(),
        "the same nonce may not be used twice"
    );
}

// ---------------------------------------------------------------------------
// Privacy policy
// ---------------------------------------------------------------------------

#[tokio::test]
async fn contacts_only_refuses_strangers_on_both_nodes() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    let bob_handle = format!("bob@{}", b.node_id());

    let saved = set_privacy(&client, &b, &bob.login.token, None, Some("contacts_only")).await;
    assert_eq!(saved.dm_privacy, "contacts_only");

    // The sender's node checks the peer's policy before creating the request.
    let params = pow_for(&client, &a, &alice.login.token, &bob_handle).await;
    let pow = solve_stamp(&params.sender, &params.recipient, params.difficulty_bits);
    let response = client
        .post(format!("{}/api/chats", a.base))
        .bearer_auth(&alice.login.token)
        .json(&CreateChatRequest {
            peer_username: bob_handle.clone(),
            pow: Some(pow),
        })
        .send()
        .await
        .expect("private create");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "recipient_private");

    // The recipient's node re-checks the policy on the raw S2S event, so a
    // misbehaving peer cannot bypass the client flow.
    let alice_handle = format!("alice@{}", a.node_id());
    let recipient_handle = format!("bob@{}", b.node_id());
    let chat_id = federation::federated_chat_id(&alice_handle, &recipient_handle);
    let stamp = solve_stamp(&alice_handle, &recipient_handle, 8);
    let body = raw_dm_body(&a, "alice", "bob", &chat_id, &stamp);
    let response = send_raw_dm(&client, &a, &b, &body).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "recipient_private");
    assert!(
        b.state.db.chat_kind(&chat_id).expect("chat kind").is_none(),
        "a refused stranger leaves no chat behind"
    );

    // Opening the policy again lets the same (unconsumed) stamp through, and the
    // message lands in the quiet request folder.
    set_privacy(&client, &b, &bob.login.token, None, Some("everyone")).await;
    let response = send_raw_dm(&client, &a, &b, &body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let created = chats(&client, &b, &bob.login.token).await;
    let request = created
        .iter()
        .find(|row| row.id == chat_id)
        .expect("the request chat exists");
    assert_eq!(request.request_state, "incoming_request");
    assert_eq!(request.peer_node_id.as_deref(), Some(a.node_id().as_str()));
}

// ---------------------------------------------------------------------------
// Declining
// ---------------------------------------------------------------------------

#[tokio::test]
async fn decline_drops_the_request_on_both_nodes_and_blocks_the_sender() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let client = reqwest::Client::new();
    allow_peer(&a.state, &b);
    allow_peer(&b.state, &a);
    claim_admin(&client, &a).await;
    claim_admin(&client, &b).await;
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    let bob_handle = format!("bob@{}", b.node_id());

    let chat = create_live_chat(&client, &a, &alice.login.token, &bob_handle).await;
    let keys = member_keys(&client, &a, &alice.login.token, &chat.id).await;
    let intro = encrypt(&chat.id, "привет", &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, &a, &alice.login.token, &chat.id, intro).await;
    assert_eq!(response.status(), StatusCode::OK);
    let arrived = wait_until(15, || async {
        !chats(&client, &b, &bob.login.token).await.is_empty()
    })
    .await;
    assert!(arrived, "the request reaches B before it can be declined");

    let response = client
        .post(format!("{}/api/chats/{}/decline", b.base, chat.id))
        .bearer_auth(&bob.login.token)
        .json(&DeclineRequest { block_user: true })
        .send()
        .await
        .expect("decline request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "decline: {}",
        response.text().await.unwrap_or_default()
    );

    // Gone locally on the decider...
    assert!(
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .all(|row| row.id != chat.id),
        "the declined request is deleted on B"
    );

    // ...blocked, so the sender cannot come back...
    let blocked: Vec<BlockedUserDto> = client
        .get(format!("{}/api/users/blocked", b.base))
        .bearer_auth(&bob.login.token)
        .send()
        .await
        .expect("blocked request")
        .json()
        .await
        .expect("blocked json");
    assert!(
        blocked
            .iter()
            .any(|row| row.username == format!("alice@{}", a.node_id())),
        "the declined sender is blocked: {blocked:?}"
    );

    // ...and the decision removes the chat on the initiator's node too.
    let removed = wait_until(15, || async {
        chats(&client, &a, &alice.login.token)
            .await
            .iter()
            .all(|row| row.id != chat.id)
    })
    .await;
    assert!(removed, "the initiator sees the request withdrawn");
}
