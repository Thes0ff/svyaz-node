//! Stage 4A — portable Ed25519 identity, signed migration certificates and
//! cryptographic node migration.
//!
//! Five scenarios pin the wire contract of a node move:
//!
//! 1. graceful move A → C with Bob on B: both nodes announce the signed cert,
//!    B verifies it, rebinds the existing E2EE chat to `alice@C` without a new
//!    «Запросы» request or proof-of-work, and messages keep decrypting on the
//!    original chat id;
//! 2. disaster recovery with node A shut down: Alice restores on C with the
//!    same root key, the signed cert is sent straight to B and the chat is
//!    restored without A ever answering;
//! 3. a compromised old node without Alice's private root key cannot forge a
//!    migration: every forged announcement gets 403 and the contact stays put;
//!    a contact whose identity was never pinned is not auto-switched;
//! 4. replay and rollback of a migration certificate (same or smaller
//!    `migration_seq`) are rejected on both the node API and the peer;
//! 5. a member of a federated group moves B → C: the Owner-Node A rebinds the
//!    member, bumps the key epoch, broadcasts the new state and delivers the
//!    fresh device keys so group messages still decrypt on the new node.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use messeger_crypto::{
    encrypt_message, IdentityKeys, IdentityRootKey, MessagePayload, RecipientKey,
};
use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{self, FederationMode};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{
    now_ms, ChatDto, ChatMemberKey, CreateChatRequest, CreateGroupChatRequest, E2eEnvelope,
    IdentityStatus, LoginResponse, MessageDto, MigrateInRequest, MigrateInResponse,
    MigrateOutRequest, MigrateOutResponse, MigrationCert, MigrationPeerHint, PowParamsResponse,
    PowStamp, RegisterRequest, ResolveUserRequest, SendTextRequest, ServerEvent, SetupClaimRequest,
};
use reqwest::StatusCode;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";
const EVENTS_PATH: &str = "/api/federation/v1/events";

struct TestNode {
    base: String,
    #[allow(dead_code)]
    dir: PathBuf,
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
    identity: IdentityKeys,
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
    config.pow_difficulty_bits = 8;
    config
}

async fn spawn_with_config(dir: &Path, config: ServerConfig) -> TestNode {
    let mut last = String::new();
    for _ in 0..30 {
        match spawn_test_server_with_state(config.clone()).await {
            Ok((addr, handle, state)) => {
                return TestNode {
                    base: format!("http://{addr}"),
                    dir: dir.to_path_buf(),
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

async fn spawn(dir: &Path, mode: FederationMode, port: u16) -> TestNode {
    spawn_with_config(dir, config(dir, mode, port)).await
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

/// Register a real E2E person bound to a permanent Ed25519 identity root key:
/// the register request carries the proof-of-possession signature, so the node
/// pins the portable identity from the first second of the account's life.
async fn register_with_root(
    client: &reqwest::Client,
    node: &TestNode,
    username: &str,
    root: IdentityRootKey,
    device_id: &str,
) -> Person {
    let identity = IdentityKeys::generate();
    let timestamp = now_ms();
    let signature = root.sign_identity_bind(username, &node.node_id(), timestamp);
    let response = client
        .post(format!("{}/api/auth/register", node.base))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: Some(root.public_b64()),
            identity_bind_timestamp: Some(timestamp),
            identity_bind_signature: Some(signature),
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: Some(format!("{username} display")),
            public_key: Some(identity.public_b64()),
            invite_code: None,
            device_name: Some(device_id.to_string()),
            device_id: Some(device_id.to_string()),
        })
        .send()
        .await
        .expect("register request");
    assert!(
        response.status().is_success(),
        "register {username}: {}",
        response.text().await.unwrap_or_default()
    );
    let login: LoginResponse = response.json().await.expect("register json");
    Person {
        login,
        identity,
        device_id: device_id.to_string(),
    }
}

/// Claim the first administrator with the portable identity proof already bound
/// (the client imports an encrypted snapshot before calling `setup_claim`).
async fn claim_with_root(
    client: &reqwest::Client,
    node: &TestNode,
    username: &str,
    root: &IdentityRootKey,
    device_id: &str,
) -> Person {
    let token = node
        .state
        .setup_token
        .clone()
        .expect("fresh node has a setup token");
    let identity = IdentityKeys::generate();
    let timestamp = now_ms();
    let signature = root.sign_identity_bind(username, &node.node_id(), timestamp);
    let response = client
        .post(format!("{}/api/setup/claim", node.base))
        .json(&SetupClaimRequest {
            setup_token: token,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: Some("Alice".to_string()),
            public_key: Some(identity.public_b64()),
            device_name: Some(device_id.to_string()),
            device_id: Some(device_id.to_string()),
            identity_pubkey: Some(root.public_b64()),
            identity_bind_timestamp: Some(timestamp),
            identity_bind_signature: Some(signature),
        })
        .send()
        .await
        .expect("setup claim request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "setup claim: {}",
        response.text().await.unwrap_or_default()
    );
    let login: LoginResponse = response.json().await.expect("setup claim json");
    Person {
        login,
        identity,
        device_id: device_id.to_string(),
    }
}

fn migration_cert(
    root: &IdentityRootKey,
    old_username: &str,
    old_node: &TestNode,
    new_username: &str,
    new_node: &TestNode,
    seq: u64,
) -> MigrationCert {
    let mut cert = MigrationCert {
        version: 1,
        identity_pubkey: root.public_b64(),
        old_username: old_username.to_string(),
        old_node_id: old_node.node_id(),
        new_username: new_username.to_string(),
        new_node_id: new_node.node_id(),
        new_node_url: new_node.base.clone(),
        migration_seq: seq,
        issued_at: now_ms(),
        signature: String::new(),
    };
    root.sign_migration_cert(&mut cert).expect("sign cert");
    cert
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

fn recipients_for(keys: &[ChatMemberKey], device_id: &str) -> Vec<RecipientKey> {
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

fn all_recipients(keys: &[ChatMemberKey]) -> Vec<RecipientKey> {
    let mut out = Vec::new();
    for member in keys {
        for device in &member.devices {
            let Some(public_key) = device.public_key.as_deref() else {
                continue;
            };
            out.push(RecipientKey {
                user_id: member.user_id.clone(),
                device_id: device.device_id.clone(),
                public_key: messeger_crypto::parse_public_key(public_key).expect("device key"),
            });
        }
    }
    assert!(!out.is_empty(), "no device keys published");
    out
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

async fn messages(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    chat_id: &str,
) -> Vec<MessageDto> {
    let response = client
        .get(format!("{}/api/messages?chat_id={chat_id}", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("messages request");
    if !response.status().is_success() {
        return Vec::new();
    }
    response.json().await.expect("messages json")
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

fn decrypt_text(
    identity: &IdentityKeys,
    envelope: &E2eEnvelope,
    chat_id: &str,
    me: &str,
    device: &str,
) -> String {
    let plain = identity
        .decrypt(envelope, chat_id, me, device)
        .expect("decrypt envelope");
    serde_json::from_slice::<MessagePayload>(&plain)
        .expect("payload json")
        .body
}

async fn error_code(response: reqwest::Response) -> String {
    let value: serde_json::Value = response.json().await.expect("error json");
    value
        .get("code")
        .and_then(|code| code.as_str())
        .unwrap_or_default()
        .to_string()
}

async fn identity_status(client: &reqwest::Client, node: &TestNode, token: &str) -> IdentityStatus {
    let response = client
        .get(format!("{}/api/account/identity/status", node.base))
        .bearer_auth(token)
        .send()
        .await
        .expect("identity status request");
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("identity status json")
}

/// Start a federated direct chat with a first introduction and accept it on
/// the peer side. Returns the chat id (the canonical `fed-…` id before any
/// migration).
async fn establish_dm(
    client: &reqwest::Client,
    from_node: &TestNode,
    from: &Person,
    to_node: &TestNode,
    to: &Person,
    to_handle: &str,
) -> String {
    let chat = create_remote_chat(client, from_node, &from.login.token, to_handle).await;
    let keys = member_keys(client, from_node, &from.login.token, &chat.id).await;
    let envelope = encrypt(
        &chat.id,
        "первое сообщение",
        &recipients_for(&keys, &to.device_id),
    );
    let response = send_envelope(client, from_node, &from.login.token, &chat.id, envelope).await;
    assert_eq!(response.status(), StatusCode::OK);
    let delivered = wait_until(15, || async {
        !messages(client, to_node, &to.login.token, &chat.id)
            .await
            .is_empty()
    })
    .await;
    assert!(delivered, "the first DM must reach {}", to_node.node_id());
    let accepted = accept_request(client, to_node, &to.login.token, &chat.id).await;
    assert_eq!(accepted.request_state, "none");
    let unlocked = wait_until(15, || async {
        chats(client, from_node, &from.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "accept must unlock the initiator");
    chat.id
}

/// Send one E2E text over an existing chat, wait until it reaches the peer
/// node and decrypt it with the recipient device on the original chat id.
async fn send_and_decrypt(
    client: &reqwest::Client,
    from_node: &TestNode,
    from: &Person,
    to_node: &TestNode,
    to: &Person,
    chat_id: &str,
    text: &str,
) -> MessageDto {
    let keys = member_keys(client, from_node, &from.login.token, chat_id).await;
    let envelope = encrypt(chat_id, text, &recipients_for(&keys, &to.device_id));
    let response = send_envelope(client, from_node, &from.login.token, chat_id, envelope).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "send `{text}`: {}",
        response.text().await.unwrap_or_default()
    );
    let sent: MessageDto = response.json().await.expect("sent json");
    assert!(sent.body.is_none());
    let delivered = wait_until(20, || async {
        messages(client, to_node, &to.login.token, chat_id)
            .await
            .iter()
            .any(|row| row.id == sent.id)
    })
    .await;
    assert!(
        delivered,
        "message `{text}` must reach {}",
        to_node.node_id()
    );
    let list = messages(client, to_node, &to.login.token, chat_id).await;
    let got = list
        .iter()
        .find(|row| row.id == sent.id)
        .expect("delivered message");
    assert!(got.body.is_none());
    let decoded = decrypt_text(
        &to.identity,
        got.e2e.as_ref().expect("envelope stored"),
        chat_id,
        &to.login.user.id,
        &to.device_id,
    );
    assert_eq!(decoded, text);
    sent
}

/// POST one S2S event directly from `sender` to `target`, signed with the
/// sender node key exactly like the real outbox worker does.
async fn post_s2s_event(
    client: &reqwest::Client,
    sender: &TestNode,
    target: &TestNode,
    event_type: &str,
    payload: serde_json::Value,
) -> reqwest::Response {
    let envelope = serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "event_type": event_type,
        "created_at": now_ms(),
        "payload": payload,
    });
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers =
        federation::sign_s2s_request(&sender.state.node, "POST", EVENTS_PATH, &body, &sender.base);
    headers
        .apply(client.post(format!("{}{EVENTS_PATH}", target.base)))
        .body(body)
        .send()
        .await
        .expect("s2s event request")
}

async fn migrate_in(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    cert: &MigrationCert,
    peers: Vec<MigrationPeerHint>,
) -> reqwest::Response {
    client
        .post(format!("{}/api/account/migrate-in", node.base))
        .bearer_auth(token)
        .json(&MigrateInRequest {
            cert: cert.clone(),
            peers,
        })
        .send()
        .await
        .expect("migrate-in request")
}

// ---------------------------------------------------------------------------
// 1. Graceful migration A → C with Bob on B
// ---------------------------------------------------------------------------

#[tokio::test]
async fn graceful_migration_rebinds_e2ee_chat_without_new_request() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_a = register_with_root(&client, &a, "alice", root.clone(), "alice-a-device").await;
    let bob = register_with_root(
        &client,
        &b,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;

    // Established E2EE conversation with real history.
    let chat_id = establish_dm(
        &client,
        &a,
        &alice_a,
        &b,
        &bob,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    let intro = messages(&client, &b, &bob.login.token, &chat_id).await;
    assert_eq!(intro.len(), 1);

    // B pinned Alice's portable identity on first contact.
    let pinned = b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "alice")
        .expect("query shadow")
        .expect("shadow alice@A exists");
    assert_eq!(
        pinned.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );

    // Alice has a fresh account on C with the very same portable identity.
    let alice_c = register_with_root(&client, &c, "alice", root.clone(), "alice-c-device").await;
    let cert = migration_cert(&root, "alice", &a, "alice", &c, 1);

    // 1. Old node records the move and announces it to Bob's node B.
    let response = client
        .post(format!("{}/api/account/migrate-out", a.base))
        .bearer_auth(&alice_a.login.token)
        .json(&MigrateOutRequest { cert: cert.clone() })
        .send()
        .await
        .expect("migrate-out request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-out: {}",
        response.text().await.unwrap_or_default()
    );
    let out: MigrateOutResponse = response.json().await.expect("migrate-out json");
    assert_eq!(out.migrated_to, format!("alice@{}", c.node_id()));
    assert_eq!(out.migration_seq, 1);
    let b_status = out
        .notified_nodes
        .iter()
        .find(|node| node.node_id == b.node_id())
        .expect("node B is a contact and must be notified");
    assert_eq!(b_status.status, "confirmed");

    // 2. New node stores the cert and notifies the hinted peers as well.
    let response = migrate_in(
        &client,
        &c,
        &alice_c.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: b.node_id(),
            base_url: b.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    assert_eq!(migrated.migration_seq, 1);
    assert!(migrated
        .notified_nodes
        .iter()
        .any(|node| node.node_id == b.node_id() && node.status == "confirmed"));

    // 3. B verified the cert and rebound its shadow in place: old handle is
    //    gone, the new one is pinned to the same identity and carries C's keys.
    let rebound = wait_until(20, || async {
        b.state
            .db
            .remote_user_by_handle(&c.node_id(), "alice")
            .ok()
            .flatten()
            .is_some()
    })
    .await;
    assert!(rebound, "B must rebind the shadow to alice@C");
    assert!(b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "alice")
        .expect("query old handle")
        .is_none());
    let shadow = b
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "alice")
        .expect("query new handle")
        .expect("shadow exists");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    assert_eq!(shadow.migration_seq, 1);

    // The existing chat keeps its id and history, now points at node C and is
    // not in «Запросы» — no fresh request, no proof-of-work.
    let b_chat = wait_until(20, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(c.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(b_chat, "B must keep the chat and unlock it for alice@C");
    let history = messages(&client, &b, &bob.login.token, &chat_id).await;
    assert_eq!(
        history.len(),
        1,
        "the original history must be preserved on B"
    );
    assert_eq!(
        decrypt_text(
            &bob.identity,
            history[0].e2e.as_ref().expect("envelope"),
            &chat_id,
            &bob.login.user.id,
            &bob.device_id
        ),
        "первое сообщение"
    );

    // 4. B carries the established chat over to C (`identity.chat_rebind`) so
    //    C adopts the original chat id and accepts messages without PoW.
    let c_chat = wait_until(25, || async {
        chats(&client, &c, &alice_c.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(b.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(
        c_chat,
        "C must adopt the established chat id without a new request"
    );

    // 5. E2EE continues in both directions on the original chat id.
    send_and_decrypt(
        &client,
        &b,
        &bob,
        &c,
        &alice_c,
        &chat_id,
        "ответ после переезда",
    )
    .await;
    send_and_decrypt(
        &client,
        &c,
        &alice_c,
        &b,
        &bob,
        &chat_id,
        "сообщение с нового узла",
    )
    .await;

    // Both nodes recorded the migration status.
    let status_a = identity_status(&client, &a, &alice_a.login.token).await;
    assert_eq!(
        status_a.migrated_to.as_deref(),
        Some(cert.canonical_new_handle().as_str())
    );
    assert_eq!(status_a.migration_seq, 1);
    assert!(status_a.migration_cert.is_some());
    let status_c = identity_status(&client, &c, &alice_c.login.token).await;
    assert_eq!(
        status_c.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    assert_eq!(status_c.migration_seq, 1);
    assert!(status_c.migration_cert.is_some());
}

// ---------------------------------------------------------------------------
// 2. Disaster recovery: old node is gone
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disaster_recovery_restores_chat_without_old_node() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_a = register_with_root(&client, &a, "alice", root.clone(), "alice-a-device").await;
    let bob = register_with_root(
        &client,
        &b,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;
    let chat_id = establish_dm(
        &client,
        &a,
        &alice_a,
        &b,
        &bob,
        &format!("bob@{}", b.node_id()),
    )
    .await;

    // Alice restores the same portable identity on C (from the encrypted
    // snapshot / recovery phrase in the client) *before* the old node dies.
    let alice_c = register_with_root(&client, &c, "alice", root.clone(), "alice-c-device").await;

    // Node A disappears completely.
    a.abort();
    tokio::time::sleep(Duration::from_millis(250)).await;

    let cert = migration_cert(&root, "alice", &a, "alice", &c, 1);
    let response = migrate_in(
        &client,
        &c,
        &alice_c.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: b.node_id(),
            base_url: b.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "disaster migrate-in: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    assert_eq!(migrated.migration_seq, 1);
    assert!(
        migrated
            .notified_nodes
            .iter()
            .any(|node| node.node_id == b.node_id() && node.status == "confirmed"),
        "the new node talks to B directly, without the dead old node"
    );

    // B accepts the certificate against the previously pinned identity.
    let b_chat = wait_until(20, || async {
        chats(&client, &b, &bob.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(c.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(b_chat, "B must rebind the chat to alice@C without node A");
    let shadow = b
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "alice")
        .expect("query shadow")
        .expect("shadow alice@C exists");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    assert!(b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "alice")
        .expect("query old handle")
        .is_none());

    // The chat is carried over to C and the old history is still readable.
    let c_chat = wait_until(25, || async {
        chats(&client, &c, &alice_c.login.token)
            .await
            .iter()
            .any(|row| row.id == chat_id && row.request_state == "none")
    })
    .await;
    assert!(c_chat, "C must adopt the old chat via chat_rebind");
    let history = messages(&client, &b, &bob.login.token, &chat_id).await;
    assert_eq!(history.len(), 1);
    assert_eq!(
        decrypt_text(
            &bob.identity,
            history[0].e2e.as_ref().expect("envelope"),
            &chat_id,
            &bob.login.user.id,
            &bob.device_id
        ),
        "первое сообщение"
    );

    // E2EE works in both directions while node A stays dead.
    send_and_decrypt(
        &client,
        &b,
        &bob,
        &c,
        &alice_c,
        &chat_id,
        "восстановление без старого узла",
    )
    .await;
    send_and_decrypt(
        &client,
        &c,
        &alice_c,
        &b,
        &bob,
        &chat_id,
        "ответ с нового узла",
    )
    .await;
}

// ---------------------------------------------------------------------------
// 3. Anti-spoof: compromised old node cannot forge a migration
// ---------------------------------------------------------------------------

#[tokio::test]
async fn compromised_old_node_cannot_forge_migration() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_a = register_with_root(&client, &a, "alice", root.clone(), "alice-a-device").await;
    let bob = register_with_root(
        &client,
        &b,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;
    let chat_id = establish_dm(
        &client,
        &a,
        &alice_a,
        &b,
        &bob,
        &format!("bob@{}", b.node_id()),
    )
    .await;

    // 1. Node A has Alice's public key and full node key, but not her private
    //    root seed: a certificate signed with another key is refused.
    let attacker = IdentityRootKey::generate();
    let mut forged = migration_cert(&root, "alice", &a, "alice", &c, 2);
    forged.signature = attacker.sign_bytes(forged.signing_payload().as_bytes());
    let response = post_s2s_event(
        &client,
        &a,
        &b,
        federation::EVENT_IDENTITY_MIGRATED,
        serde_json::to_value(federation::IdentityMigratedPayload {
            sender_node_id: a.node_id(),
            cert: forged,
        })
        .expect("payload json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_bad_signature");

    // 2. A validly signed certificate of a *different* identity key still
    //    cannot replace the pinned identity of alice@A.
    let fake_root = IdentityRootKey::generate();
    let fake = migration_cert(&fake_root, "alice", &a, "alice", &c, 2);
    let response = post_s2s_event(
        &client,
        &a,
        &b,
        federation::EVENT_IDENTITY_MIGRATED,
        serde_json::to_value(federation::IdentityMigratedPayload {
            sender_node_id: a.node_id(),
            cert: fake,
        })
        .expect("payload json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "identity_mismatch");

    // The contact stays bound to the old node and its pinned identity.
    let shadow = b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "alice")
        .expect("query shadow")
        .expect("shadow alice@A still exists");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    let b_chat = chats(&client, &b, &bob.login.token)
        .await
        .into_iter()
        .find(|row| row.id == chat_id)
        .expect("chat still exists");
    assert_eq!(b_chat.peer_node_id.as_deref(), Some(a.node_id().as_str()));
    assert!(b
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "alice")
        .expect("query new handle")
        .is_none());

    // 3. A shadow contact whose identity was never pinned is never switched
    //    automatically: the migration requires explicit confirmation.
    b.state
        .db
        .ensure_remote_user_with_identity(
            &c.node_id(),
            "dave",
            "Dave",
            None,
            "C",
            &c.base,
            now_ms(),
            None,
            0,
        )
        .expect("create unpinned shadow");
    let dave_root = IdentityRootKey::generate();
    let mut dave_cert = migration_cert(&dave_root, "dave", &c, "dave", &a, 1);
    // The certificate claims old_node_id = C, so it is sent from node C.
    dave_cert.new_node_url = a.base.clone();
    dave_root
        .sign_migration_cert(&mut dave_cert)
        .expect("re-sign with new url");
    let response = post_s2s_event(
        &client,
        &c,
        &b,
        federation::EVENT_IDENTITY_MIGRATED,
        serde_json::to_value(federation::IdentityMigratedPayload {
            sender_node_id: c.node_id(),
            cert: dave_cert,
        })
        .expect("payload json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, "identity_not_pinned");
    let dave = b
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "dave")
        .expect("query dave")
        .expect("dave stays on the old node");
    assert!(dave.identity_pubkey.is_none());
    assert!(b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "dave")
        .expect("query rebound dave")
        .is_none());
}

// ---------------------------------------------------------------------------
// 4. Replay and rollback of migration certificates
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migration_replay_and_rollback_are_rejected() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_a = register_with_root(&client, &a, "alice", root.clone(), "alice-a-device").await;
    let alice_c = register_with_root(&client, &c, "alice", root.clone(), "alice-c-device").await;
    let bob = register_with_root(
        &client,
        &b,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;

    // Bob resolves Alice on A once: B pins her identity but there is no chat.
    let response = client
        .post(format!("{}/api/federation/users/resolve", b.base))
        .bearer_auth(&bob.login.token)
        .json(&ResolveUserRequest {
            handle: format!("alice@{}", a.node_id()),
        })
        .send()
        .await
        .expect("resolve request");
    assert_eq!(response.status(), StatusCode::OK);

    // First migration uses seq 2 so a lower validly signed seq 1 can be tried
    // as a rollback afterwards.
    let cert_v2 = migration_cert(&root, "alice", &a, "alice", &c, 2);
    let response = client
        .post(format!("{}/api/account/migrate-out", a.base))
        .bearer_auth(&alice_a.login.token)
        .json(&MigrateOutRequest {
            cert: cert_v2.clone(),
        })
        .send()
        .await
        .expect("migrate-out request");
    assert_eq!(response.status(), StatusCode::OK);

    let response = migrate_in(
        &client,
        &c,
        &alice_c.login.token,
        &cert_v2,
        vec![MigrationPeerHint {
            node_id: b.node_id(),
            base_url: b.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in: {}",
        response.text().await.unwrap_or_default()
    );

    let accepted = wait_until(20, || async {
        b.state
            .db
            .remote_user_by_handle(&c.node_id(), "alice")
            .ok()
            .flatten()
            .is_some_and(|row| row.migration_seq == 2)
    })
    .await;
    assert!(accepted, "B must accept migration seq 2");

    // The old node refuses to migrate the same certificate twice.
    let response = client
        .post(format!("{}/api/account/migrate-out", a.base))
        .bearer_auth(&alice_a.login.token)
        .json(&MigrateOutRequest {
            cert: cert_v2.clone(),
        })
        .send()
        .await
        .expect("repeat migrate-out");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, "migration_replayed");

    // The new node refuses the same certificate twice as well.
    let response = migrate_in(&client, &c, &alice_c.login.token, &cert_v2, Vec::new()).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, "migration_replayed");

    // A peer receives a fresh event id with the same seq: replay is refused.
    let response = post_s2s_event(
        &client,
        &c,
        &b,
        federation::EVENT_IDENTITY_MIGRATED,
        serde_json::to_value(federation::IdentityMigratedPayload {
            sender_node_id: c.node_id(),
            cert: cert_v2.clone(),
        })
        .expect("payload json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, "migration_replayed");

    // A validly signed older certificate (seq 1) is a rollback and is refused.
    let cert_v1 = migration_cert(&root, "alice", &a, "alice", &c, 1);
    let response = post_s2s_event(
        &client,
        &c,
        &b,
        federation::EVENT_IDENTITY_MIGRATED,
        serde_json::to_value(federation::IdentityMigratedPayload {
            sender_node_id: c.node_id(),
            cert: cert_v1,
        })
        .expect("payload json"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(error_code(response).await, "migration_replayed");

    // The shadow stayed at the newest accepted sequence on C.
    let shadow = b
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "alice")
        .expect("query shadow")
        .expect("shadow alice@C");
    assert_eq!(shadow.migration_seq, 2);
    assert!(b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "alice")
        .expect("query old handle")
        .is_none());
}

// ---------------------------------------------------------------------------
// 5. Federated group: a member moves B → C
// ---------------------------------------------------------------------------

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
            description: Some("federated group".to_string()),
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

#[tokio::test]
async fn group_member_migration_updates_owner_state_and_new_devices() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&a, &c);
    trust_both(&b, &c);
    let client = reqwest::Client::new();

    let bob_root = IdentityRootKey::generate();
    let alice = register_with_root(
        &client,
        &a,
        "alice",
        IdentityRootKey::generate(),
        "alice-device",
    )
    .await;
    let bob_b = register_with_root(&client, &b, "bob", bob_root.clone(), "bob-b-device").await;
    let carol = register_with_root(
        &client,
        &c,
        "carol",
        IdentityRootKey::generate(),
        "carol-device",
    )
    .await;

    // Owner A creates a federated group with Bob (on B) and Carol (on C).
    let chat = create_federated_group(
        &client,
        &a,
        &alice.login.token,
        "Конференция",
        &[
            format!("bob@{}", b.node_id()),
            format!("carol@{}", c.node_id()),
        ],
    )
    .await;
    let chat_id = chat.id.clone();
    for (node, person) in [(&b, &bob_b), (&c, &carol)] {
        let joined = wait_until(20, || async {
            chats(&client, node, &person.login.token)
                .await
                .iter()
                .any(|row| row.id == chat_id)
        })
        .await;
        assert!(joined, "group state must reach {}", node.node_id());
    }
    let epoch_before = a.state.db.chat_key_epoch(&chat_id).expect("key epoch");
    let before_keys = member_keys(&client, &a, &alice.login.token, &chat_id).await;
    assert!(before_keys
        .iter()
        .flat_map(|member| member.devices.iter())
        .any(|device| device.device_id == bob_b.device_id));

    // Bob restores the same portable identity on node C.
    let bob_c = register_with_root(&client, &c, "bob", bob_root.clone(), "bob-c-device").await;
    let cert = migration_cert(&bob_root, "bob", &b, "bob", &c, 1);

    // Old node B announces the move; the only contact-side target is the
    // group's Owner-Node A (and A's `migrate-in` path notifies the same).
    let response = client
        .post(format!("{}/api/account/migrate-out", b.base))
        .bearer_auth(&bob_b.login.token)
        .json(&MigrateOutRequest { cert: cert.clone() })
        .send()
        .await
        .expect("migrate-out request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-out: {}",
        response.text().await.unwrap_or_default()
    );
    let out: MigrateOutResponse = response.json().await.expect("migrate-out json");
    assert!(out
        .notified_nodes
        .iter()
        .any(|node| node.node_id == a.node_id() && node.status == "confirmed"));

    // Owner A verifies the cert, rebinds the member shadow, bumps the key epoch
    // and broadcasts `group.member_updated` + `group.key_distribution`.
    let owner_updated = wait_until(20, || async {
        a.state
            .db
            .remote_user_by_handle(&c.node_id(), "bob")
            .ok()
            .flatten()
            .is_some()
    })
    .await;
    assert!(owner_updated, "Owner-Node A must rebind bob to node C");
    assert_eq!(
        a.state.db.chat_key_epoch(&chat_id).unwrap(),
        epoch_before + 1
    );
    assert!(a
        .state
        .db
        .remote_user_by_handle(&b.node_id(), "bob")
        .expect("query old handle")
        .is_none());
    let shadow = a
        .state
        .db
        .remote_user_by_handle(&c.node_id(), "bob")
        .expect("query new handle")
        .expect("shadow bob@C");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(bob_root.public_b64().as_str())
    );
    assert_eq!(shadow.migration_seq, 1);

    // The owner's member list now carries Bob's new device key and dropped the
    // old device from B.
    let after_keys = member_keys(&client, &a, &alice.login.token, &chat_id).await;
    assert_eq!(after_keys.len(), 3);
    assert!(after_keys
        .iter()
        .flat_map(|member| member.devices.iter())
        .any(|device| device.device_id == bob_c.device_id));
    assert!(!after_keys
        .iter()
        .flat_map(|member| member.devices.iter())
        .any(|device| device.device_id == bob_b.device_id));

    // Node C projects the updated group for local Bob with the new epoch.
    let c_projected = wait_until(25, || async {
        chats(&client, &c, &bob_c.login.token)
            .await
            .iter()
            .any(|row| row.id == chat_id)
            && c.state.db.chat_key_epoch(&chat_id).ok() == Some(epoch_before + 1)
    })
    .await;
    assert!(
        c_projected,
        "C must project the group after the member migration"
    );
    let c_converged = wait_until(20, || async {
        let keys = member_keys(&client, &c, &bob_c.login.token, &chat_id).await;
        keys.len() == 3
            && keys
                .iter()
                .flat_map(|member| member.devices.iter())
                .any(|device| device.device_id == bob_c.device_id)
    })
    .await;
    assert!(c_converged, "C must know every member and Bob's new device");

    // Owner A sends a group message wrapped for the rotated device set; Bob on
    // C receives and decrypts it with his new device key.
    let text = "группа после переезда участника";
    let keys = member_keys(&client, &a, &alice.login.token, &chat_id).await;
    let envelope = encrypt(&chat_id, text, &all_recipients(&keys));
    let response = send_envelope(&client, &a, &alice.login.token, &chat_id, envelope).await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent: MessageDto = response.json().await.expect("sent json");
    let delivered = wait_until(25, || async {
        messages(&client, &c, &bob_c.login.token, &chat_id)
            .await
            .iter()
            .any(|row| row.id == sent.id)
    })
    .await;
    assert!(delivered, "group fanout must reach Bob on C");
    let list = messages(&client, &c, &bob_c.login.token, &chat_id).await;
    let got = list
        .iter()
        .find(|row| row.id == sent.id)
        .expect("delivered group message");
    assert_eq!(
        decrypt_text(
            &bob_c.identity,
            got.e2e.as_ref().expect("envelope"),
            &chat_id,
            &bob_c.login.user.id,
            &bob_c.device_id
        ),
        text
    );
}

// ---------------------------------------------------------------------------
// 6. Migration probe proxy and snapshot-import-before-claim flow
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migration_probe_node_proxies_raw_info_and_blocks_private_addresses() {
    let dir_target = tempfile::tempdir().expect("dir target");
    let dir_off = tempfile::tempdir().expect("dir probe off");
    let dir_on = tempfile::tempdir().expect("dir probe on");
    let target = spawn(dir_target.path(), FederationMode::Open, free_port()).await;

    let mut off_cfg = config(dir_off.path(), FederationMode::Open, free_port());
    off_cfg.federation_allow_private_net = false;
    let off = spawn_with_config(dir_off.path(), off_cfg).await;
    let on_cfg = config(dir_on.path(), FederationMode::Open, free_port());
    let on = spawn_with_config(dir_on.path(), on_cfg).await;
    let client = reqwest::Client::new();

    let probe_root = IdentityRootKey::generate();
    let off_user = register_with_root(&client, &off, "probe", probe_root, "probe-off").await;
    let on_root = IdentityRootKey::generate();
    let on_user = register_with_root(&client, &on, "probe", on_root, "probe-on").await;
    let url = format!("{}/api/account/migration/probe-node", off.base);

    // Authentication is required: this endpoint can make the server fetch URLs.
    let unauth = client
        .post(&url)
        .json(&serde_json::json!({"url": target.base}))
        .send()
        .await
        .expect("unauth probe");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // With the SSRF private-network opt-in off, loopback targets are rejected.
    let private = client
        .post(&url)
        .bearer_auth(&off_user.login.token)
        .json(&serde_json::json!({"url": target.base}))
        .send()
        .await
        .expect("private probe");
    assert_eq!(private.status(), StatusCode::BAD_REQUEST);
    assert_eq!(error_code(private).await, "federation_private_address");

    let bad_scheme = client
        .post(&url)
        .bearer_auth(&off_user.login.token)
        .json(&serde_json::json!({"url": "ftp://example.com"}))
        .send()
        .await
        .expect("bad scheme probe");
    assert_eq!(bad_scheme.status(), StatusCode::BAD_REQUEST);
    assert_eq!(error_code(bad_scheme).await, "federation_invalid_url");

    // The development/test opt-in allows localhost and returns the raw JSON,
    // including the extra signed-profile fields that `NodeInfoResponse` drops.
    let ok = client
        .post(format!("{}/api/account/migration/probe-node", on.base))
        .bearer_auth(&on_user.login.token)
        .json(&serde_json::json!({"url": target.base}))
        .send()
        .await
        .expect("ok probe");
    assert_eq!(ok.status(), StatusCode::OK);
    let raw: serde_json::Value = ok.json().await.expect("probe json");
    assert_eq!(raw["node_id"].as_str(), Some(target.node_id().as_str()));
    assert_eq!(
        raw["public_key"].as_str(),
        Some(target.state.node.public_key_b64().as_str())
    );
    assert!(raw["signature"].is_string());
    assert!(
        raw.get("branding").is_some(),
        "raw profile fields must stay intact"
    );
    let info: messeger_shared::NodeInfoResponse =
        serde_json::from_value(raw).expect("node info shape");
    federation::verify_node_info(&info).expect("client can verify the proxied answer");
}

#[tokio::test]
async fn snapshot_import_before_setup_claim_then_migrate_in_restores_dm() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_a = register_with_root(&client, &a, "alice", root.clone(), "alice-a-device").await;
    let bob = register_with_root(
        &client,
        &b,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;
    let chat_id = establish_dm(
        &client,
        &a,
        &alice_a,
        &b,
        &bob,
        &format!("bob@{}", b.node_id()),
    )
    .await;

    // PWA flow: the snapshot is imported locally before the first account is
    // claimed on the new node, so setup_claim carries the imported root proof.
    let alice_c = claim_with_root(&client, &c, "alice", &root, "alice-c-device").await;
    assert!(alice_c.login.user.is_server_admin);
    let c_status = identity_status(&client, &c, &alice_c.login.token).await;
    assert_eq!(
        c_status.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );

    let cert = migration_cert(&root, "alice", &a, "alice", &c, 1);
    let response = client
        .post(format!("{}/api/account/migrate-out", a.base))
        .bearer_auth(&alice_a.login.token)
        .json(&MigrateOutRequest { cert: cert.clone() })
        .send()
        .await
        .expect("migrate-out");
    assert_eq!(response.status(), StatusCode::OK);
    let response = migrate_in(
        &client,
        &c,
        &alice_c.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: b.node_id(),
            base_url: b.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in after pre-claim snapshot import: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    assert_eq!(migrated.migration_seq, 1);

    // B rebounds the DM and carries it over to C: the contact/chat appears on
    // the new node without identity_mismatch or a new request.
    let c_chat = wait_until(25, || async {
        chats(&client, &c, &alice_c.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(b.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(
        c_chat,
        "C must restore the migrated DM/contact after migrate-in"
    );
    send_and_decrypt(
        &client,
        &b,
        &bob,
        &c,
        &alice_c,
        &chat_id,
        "после импорта снимка",
    )
    .await;
}

// ---------------------------------------------------------------------------
// 7. Two-node migration of a local user with a local contact on the old node
// ---------------------------------------------------------------------------

async fn connect_ws(base: &str, token: &str) -> Ws {
    let url = format!(
        "{}/ws?token={}",
        base.replacen("http://", "ws://", 1),
        token
    );
    let (socket, _) = connect_async(url).await.expect("ws connect");
    socket
}

async fn wait_contact_migrated(socket: &mut Ws, secs: u64) -> Option<(String, String, String)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                if let Ok(ServerEvent::ContactMigrated {
                    chat_id,
                    old_handle,
                    new_handle,
                    ..
                }) = serde_json::from_str::<ServerEvent>(text.as_str())
                {
                    return Some((chat_id, old_handle, new_handle));
                }
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) | Err(_) => return None,
            Ok(Some(Ok(_))) => continue,
        }
    }
}

#[tokio::test]
async fn local_contact_migration_rebinds_dm_and_preserves_history() {
    let dir_old = tempfile::tempdir().expect("dir old");
    let dir_new = tempfile::tempdir().expect("dir new");
    let old_node = spawn(dir_old.path(), FederationMode::Allowlist, free_port()).await;
    let new_node = spawn(dir_new.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&old_node, &new_node);
    let client = reqwest::Client::new();

    // Alice and Bob are both local accounts on the old node with an established
    // E2EE direct chat and history.
    let root = IdentityRootKey::generate();
    let alice_old = register_with_root(
        &client,
        &old_node,
        "alice",
        root.clone(),
        "alice-old-device",
    )
    .await;
    let bob = register_with_root(
        &client,
        &old_node,
        "bob",
        IdentityRootKey::generate(),
        "bob-device",
    )
    .await;
    let response = client
        .post(format!("{}/api/chats", old_node.base))
        .bearer_auth(&alice_old.login.token)
        .json(&CreateChatRequest {
            peer_username: "bob".to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create local chat");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "create local chat: {}",
        response.text().await.unwrap_or_default()
    );
    let chat: ChatDto = response.json().await.expect("local chat json");
    let chat_id = chat.id.clone();
    assert_eq!(chat.request_state, "none");
    send_and_decrypt(
        &client,
        &old_node,
        &alice_old,
        &old_node,
        &bob,
        &chat_id,
        "локальная история до переезда",
    )
    .await;

    let mut bob_ws = connect_ws(&old_node.base, &bob.login.token).await;

    // Alice restores the very same portable identity on the new node.
    let alice_new = register_with_root(
        &client,
        &new_node,
        "alice",
        root.clone(),
        "alice-new-device",
    )
    .await;
    let cert = migration_cert(&root, "alice", &old_node, "alice", &new_node, 1);

    // Old node signs and announces the move. Its local contact Bob must be
    // rebound immediately even though Bob lives on that very node.
    let response = client
        .post(format!("{}/api/account/migrate-out", old_node.base))
        .bearer_auth(&alice_old.login.token)
        .json(&MigrateOutRequest { cert: cert.clone() })
        .send()
        .await
        .expect("migrate-out request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-out: {}",
        response.text().await.unwrap_or_default()
    );
    let _out: MigrateOutResponse = response.json().await.expect("migrate-out json");

    // New node records the cert and notifies the old node as a peer hint.
    let response = migrate_in(
        &client,
        &new_node,
        &alice_new.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: old_node.node_id(),
            base_url: old_node.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    assert_eq!(migrated.migration_seq, 1);
    let old_status = migrated
        .notified_nodes
        .iter()
        .find(|node| node.node_id == old_node.node_id())
        .expect("old node is notified");
    assert_eq!(
        old_status.status, "confirmed",
        "old node must accept identity.migrated without 409 identity_not_pinned: {:?}",
        old_status
    );

    // Bob keeps his chat id/history and receives ContactMigrated.
    let notified = wait_contact_migrated(&mut bob_ws, 15).await;
    let (event_chat, old_handle, new_handle) = notified.expect("Bob must receive ContactMigrated");
    assert_eq!(event_chat, chat_id);
    assert_eq!(old_handle, format!("alice@{}", old_node.node_id()));
    assert_eq!(new_handle, format!("alice@{}", new_node.node_id()));
    let b_chat = wait_until(15, || async {
        chats(&client, &old_node, &bob.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(new_node.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(
        b_chat,
        "Bob's existing direct chat must rebind to alice@new without a request"
    );
    let shadow = old_node
        .state
        .db
        .remote_user_by_handle(&new_node.node_id(), "alice")
        .expect("query shadow")
        .expect("old node must create the migrated shadow user");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    let history = messages(&client, &old_node, &bob.login.token, &chat_id).await;
    assert_eq!(history.len(), 1, "old history must stay intact for Bob");
    assert_eq!(
        decrypt_text(
            &bob.identity,
            history[0].e2e.as_ref().expect("envelope"),
            &chat_id,
            &bob.login.user.id,
            &bob.device_id
        ),
        "локальная история до переезда"
    );

    // New node automatically restores the direct chat with bob@old without
    // PoW or «Запросы», keeping the original local chat id for E2EE.
    let new_chat = wait_until(25, || async {
        chats(&client, &new_node, &alice_new.login.token)
            .await
            .iter()
            .any(|row| {
                row.id == chat_id
                    && row.peer_node_id.as_deref() == Some(old_node.node_id().as_str())
                    && row.request_state == "none"
            })
    })
    .await;
    assert!(
        new_chat,
        "new node must restore the direct chat with bob@old without a request"
    );
    let canonical = federation::federated_chat_id(
        &format!("bob@{}", old_node.node_id()),
        &format!("alice@{}", new_node.node_id()),
    );
    assert_eq!(
        new_node
            .state
            .db
            .local_chat_for_alias(&canonical)
            .expect("query new alias"),
        Some(chat_id.clone()),
        "new canonical fed chat id must resolve to the original local chat"
    );

    // Two-way E2EE continues on the same chat id across the two nodes.
    send_and_decrypt(
        &client,
        &new_node,
        &alice_new,
        &old_node,
        &bob,
        &chat_id,
        "сообщение с нового узла после переезда",
    )
    .await;
    send_and_decrypt(
        &client,
        &old_node,
        &bob,
        &new_node,
        &alice_new,
        &chat_id,
        "ответ Боба со старого узла",
    )
    .await;
}

#[tokio::test]
async fn rejected_identity_migrated_is_not_marked_confirmed() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&b, &c);
    trust_both(&a, &c);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let dave = register_with_root(&client, &c, "dave", root.clone(), "dave-c-device").await;
    // B knows dave@A only as an unpinned contact: it must answer 409
    // identity_not_pinned to the migration announcement.
    b.state
        .db
        .ensure_remote_user_with_identity(
            &a.node_id(),
            "dave",
            "Dave",
            None,
            &a.state.config.node_name,
            &a.base,
            now_ms(),
            None,
            0,
        )
        .expect("create unpinned shadow");

    let cert = migration_cert(&root, "dave", &a, "dave", &c, 1);
    let response = migrate_in(
        &client,
        &c,
        &dave.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: b.node_id(),
            base_url: b.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    let status = migrated
        .notified_nodes
        .iter()
        .find(|node| node.node_id == b.node_id())
        .expect("peer B is notified");
    assert_ne!(
        status.status, "confirmed",
        "409 identity_not_pinned must never be reported as confirmed"
    );
    assert_eq!(status.status, "rejected");
    assert!(
        status
            .message
            .as_deref()
            .is_some_and(|message| message.contains("409")),
        "rejection reason must be present: {:?}",
        status.message
    );

    // The outbox record must not be marked delivered either.
    let stats = c.state.db.federation_outbox_stats().expect("outbox stats");
    assert_eq!(stats.delivered, 0, "rejected event must not be delivered");
    assert!(stats.dead >= 1, "rejected event must be dead/failed");
    let still_unpinned = b
        .state
        .db
        .remote_user_by_handle(&a.node_id(), "dave")
        .expect("query shadow")
        .expect("shadow stays on old node");
    assert!(still_unpinned.identity_pubkey.is_none());
}

#[tokio::test]
async fn local_group_owner_migration_updates_group_without_identity_not_pinned() {
    let dir_old = tempfile::tempdir().expect("dir old");
    let dir_new = tempfile::tempdir().expect("dir new");
    let old_node = spawn(dir_old.path(), FederationMode::Allowlist, free_port()).await;
    let new_node = spawn(dir_new.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&old_node, &new_node);
    let client = reqwest::Client::new();

    let root = IdentityRootKey::generate();
    let alice_old = register_with_root(
        &client,
        &old_node,
        "alice",
        root.clone(),
        "alice-old-device",
    )
    .await;
    let carol = register_with_root(
        &client,
        &new_node,
        "carol",
        IdentityRootKey::generate(),
        "carol-device",
    )
    .await;
    let chat = create_federated_group(
        &client,
        &old_node,
        &alice_old.login.token,
        "Группа старого узла",
        &[format!("carol@{}", new_node.node_id())],
    )
    .await;
    let chat_id = chat.id.clone();
    let joined = wait_until(20, || async {
        chats(&client, &new_node, &carol.login.token)
            .await
            .iter()
            .any(|row| row.id == chat_id)
    })
    .await;
    assert!(joined, "carol must see the group before the migration");
    let epoch_before = old_node
        .state
        .db
        .chat_key_epoch(&chat_id)
        .expect("key epoch");

    let alice_new = register_with_root(
        &client,
        &new_node,
        "alice",
        root.clone(),
        "alice-new-device",
    )
    .await;
    let cert = migration_cert(&root, "alice", &old_node, "alice", &new_node, 1);

    let response = client
        .post(format!("{}/api/account/migrate-out", old_node.base))
        .bearer_auth(&alice_old.login.token)
        .json(&MigrateOutRequest { cert: cert.clone() })
        .send()
        .await
        .expect("migrate-out request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-out: {}",
        response.text().await.unwrap_or_default()
    );

    // The old node moved its local owner onto the shadow alice@new, bumped the
    // key epoch once and pushed the new member/device list to the new node.
    assert_eq!(
        old_node.state.db.chat_key_epoch(&chat_id).unwrap(),
        epoch_before + 1
    );
    let shadow = old_node
        .state
        .db
        .remote_user_by_handle(&new_node.node_id(), "alice")
        .expect("query shadow")
        .expect("shadow alice@new exists");
    assert_eq!(
        shadow.identity_pubkey.as_deref(),
        Some(root.public_b64().as_str())
    );
    let projected = wait_until(20, || async {
        chats(&client, &new_node, &alice_new.login.token)
            .await
            .iter()
            .any(|row| row.id == chat_id)
    })
    .await;
    assert!(
        projected,
        "the group must be projected on the new node for alice@new"
    );

    // migrate-in notifies the old owner node again: it must answer 200 (no
    // 409 identity_not_pinned) and must not bump the epoch a second time.
    let response = migrate_in(
        &client,
        &new_node,
        &alice_new.login.token,
        &cert,
        vec![MigrationPeerHint {
            node_id: old_node.node_id(),
            base_url: old_node.base.clone(),
        }],
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "migrate-in: {}",
        response.text().await.unwrap_or_default()
    );
    let migrated: MigrateInResponse = response.json().await.expect("migrate-in json");
    let old_status = migrated
        .notified_nodes
        .iter()
        .find(|node| node.node_id == old_node.node_id())
        .expect("old owner node is notified");
    assert_eq!(
        old_status.status, "confirmed",
        "old owner must accept identity.migrated: {:?}",
        old_status
    );
    assert_eq!(
        old_node.state.db.chat_key_epoch(&chat_id).unwrap(),
        epoch_before + 1,
        "repeated notification must not rotate the group key epoch again"
    );
}
