//! Stage 3A — federated end-to-end group chats with the Owner-Node model.
//!
//! One node owns a group: membership, roles, metadata and the canonical message
//! `seq` live there. Every other node keeps a read-only projection and routes
//! its users' actions to the owner. These tests pin the wire contract:
//!
//! * a group created on node A with `name@node` invitees appears on B and C with
//!   the same id and an owner badge, and the ids are never invented twice;
//! * a message from A, B or C travels through the owner and every node stores
//!   the *same* `seq` and an opaque envelope only — no plaintext reaches disk;
//! * a valid signature is not enough: a third node can neither fan out as the
//!   owner nor submit a message as another node's user;
//! * the owner can kick a member, bumping the key epoch on every remaining node
//!   and deleting the projection on the kicked node;
//! * media uploaded on a member node is fetched over S2S by the owner and by the
//!   other member, verified by BLAKE3 and cached in the local `BlobStore`;
//! * a message sent while a member node is down waits in the owner's outbox and
//!   is delivered after the node restarts.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{self, FederationMode};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{
    now_ms, ChatDto, ChatMemberKey, CreateGroupChatRequest, E2eEnvelope, LoginResponse, MediaKind,
    MediaUploadInitRequest, MediaUploadInitResponse, MessageDto, RegisterRequest, SendTextRequest,
    UpdatePrivacyRequest,
};
use reqwest::StatusCode;
use sha2::Digest;

const PASSWORD: &str = "password-123";
const EVENTS_PATH: &str = "/api/federation/v1/events";

/// A running test node plus the data dir it uses (needed to prove that only
/// ciphertext ever reaches disk) and a handle to stop it.
struct TestNode {
    base: String,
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

/// Fixed port *and* matching `public_url`: the signed `X-Svyaz-Sender-Url` must
/// point at the real listener, otherwise discovery looks for the node on the
/// default development port.
fn config(dir: &Path, mode: FederationMode, port: u16) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.port = port;
    config.public_url = format!("http://127.0.0.1:{port}");
    config.federation_mode = mode;
    config.federation_allow_private_net = true;
    config.federation_outbox_retry_base_ms = 100;
    config.federation_outbox_max_attempts = 200;
    config
}

async fn spawn(dir: &Path, mode: FederationMode, port: u16) -> TestNode {
    let config = config(dir, mode, port);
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

/// Register a real E2E person: the identity key that will decrypt the envelope
/// is generated here and never leaves the test.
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
    Person {
        login,
        identity,
        device_id,
    }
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

/// Address every published device of every member: a federated message must be
/// readable on each of the three nodes.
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

/// Messages of one chat on one node. A chat that does not exist *yet* (the
/// event is still travelling) answers with an error object, so polling treats
/// any non-2xx as an empty list instead of failing the whole test.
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

fn db_contains(dir: &Path, needle: &[u8]) -> bool {
    for name in ["server.db", "server.db-wal"] {
        let path = dir.join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.windows(needle.len()).any(|window| window == needle) {
            return true;
        }
    }
    false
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

async fn signed_group_event(
    client: &reqwest::Client,
    from: &TestNode,
    to: &TestNode,
    kind: &str,
    payload: &serde_json::Value,
) -> StatusCode {
    let body = serde_json::to_vec(&serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(), "created_at": now_ms(),
        "event_type": kind, "payload": payload,
    }))
    .unwrap();
    federation::sign_s2s_at(
        &from.state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &from.base,
        now_ms() / 1000,
    )
    .apply(client.post(format!("{}{EVENTS_PATH}", to.base)))
    .body(body)
    .send()
    .await
    .unwrap()
    .status()
}

#[tokio::test]
async fn wave3a_shared_projection() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let other = register(&client, &g.b, "david").await;
    let db = &g.b.state.db;
    client
        .post(format!("{}/api/chats/{}/members", g.a.base, g.chat_id))
        .bearer_auth(&g.alice.login.token)
        .json(&serde_json::json!({"username": format!("david@{}", g.b.node_id())}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(
        wait_until(10, || async {
            db.is_member(&g.chat_id, &other.login.user.id).unwrap()
        })
        .await
    );
    client
        .post(format!("{}/api/chats/{}/leave", g.b.base, g.chat_id))
        .bearer_auth(&g.bob.login.token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(db.is_member(&g.chat_id, &other.login.user.id).unwrap());
    assert!(!db.is_member(&g.chat_id, &g.bob.login.user.id).unwrap());
}

#[tokio::test]
async fn wave3a_first_remote() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let chat = create_federated_group(&client, &g.a, &g.alice.login.token, "Local", &[]).await;
    client
        .post(format!("{}/api/chats/{}/members", g.a.base, chat.id))
        .bearer_auth(&g.alice.login.token)
        .json(&serde_json::json!({"username": format!("BoB@{}", g.b.node_id())}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        g.a.state.db.chat_owner_node(&chat.id).unwrap(),
        Some(g.a.node_id())
    );
}

#[tokio::test]
async fn wave3a_request_add() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let other = register(&client, &g.b, "david").await;
    let db = &g.a.state.db;
    let bob = db
        .find_user_by_username(&format!("bob@{}", g.b.node_id()))
        .unwrap()
        .unwrap();
    db.set_chat_member_role(&g.chat_id, &bob.id, messeger_shared::ChatMemberRole::Admin)
        .unwrap();
    let request = serde_json::json!({
        "state": {"chat_id": g.chat_id, "owner_node_id": g.a.node_id(), "title": "Group",
                  "created_at": now_ms(), "actor_username": "bob", "members": []},
        "action": "request_add", "member": {"node_id": g.b.node_id(), "username": "david"}
    });
    let kind = federation::EVENT_GROUP_MEMBER_UPDATED;
    assert_eq!(
        signed_group_event(&client, &g.b, &g.a, kind, &request).await,
        StatusCode::OK
    );
    assert!(
        wait_until(10, || async {
            g.b.state
                .db
                .is_member(&g.chat_id, &other.login.user.id)
                .unwrap()
        })
        .await
    );
}

#[tokio::test]
async fn wave3a_stale_snapshot() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let kind = federation::EVENT_GROUP_STATE_SYNC;
    let mut snapshot = serde_json::json!({
        "chat_id": g.chat_id, "owner_node_id": g.a.node_id(), "title": "Group",
        "created_at": now_ms(), "key_epoch": 2, "revision": 4, "members": []
    });
    let db = &g.b.state.db;
    assert_eq!(
        signed_group_event(&client, &g.a, &g.b, kind, &snapshot).await,
        StatusCode::OK
    );
    assert!(db.chat_kind(&g.chat_id).unwrap().is_none());
    snapshot["members"] = serde_json::json!([{"node_id": g.b.node_id(), "username": "bob"}]);
    for rev in [3, 4, 5] {
        snapshot["revision"] = rev.into();
        assert_eq!(
            signed_group_event(&client, &g.a, &g.b, kind, &snapshot).await,
            StatusCode::OK
        );
        assert_eq!(db.chat_kind(&g.chat_id).unwrap().is_some(), rev == 5);
    }
}

#[tokio::test]
async fn wave3a_owner_relay() {
    let client = reqwest::Client::new();
    let g = Group::start(&client).await;
    let keys = g.a.state.db.chat_member_keys(&g.chat_id).unwrap();
    let envelope = encrypt(&g.chat_id, "test", &all_recipients(&keys));
    let msg: MessageDto = send_envelope(&client, &g.a, &g.alice.login.token, &g.chat_id, envelope)
        .await
        .json()
        .await
        .unwrap();
    let db = &g.c.state.db;
    assert!(
        wait_until(10, || async {
            db.message_by_id(&msg.id).unwrap().is_some()
        })
        .await
    );
    let action = serde_json::json!({
        "chat_id": g.chat_id, "owner_node_id": g.a.node_id(), "sender_node_id": g.b.node_id(),
        "sender_username": "bob", "action": "reaction", "message_id": msg.id, "emoji": "👍"
    });
    let kind = federation::EVENT_GROUP_REACTION;
    assert_eq!(
        signed_group_event(&client, &g.b, &g.c, kind, &action).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        signed_group_event(&client, &g.b, &g.a, kind, &action).await,
        StatusCode::OK
    );
    assert!(
        wait_until(10, || async {
            !db.reactions_for(&msg.id).unwrap().is_empty()
        })
        .await
    );
}

/// A single federated group on three nodes, without the noise of setting one up
/// in every test.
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
        let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
        let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
        let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
        trust_both(&a, &b);
        trust_both(&a, &c);
        trust_both(&b, &c);
        let alice = register(client, &a, "alice").await;
        let bob = register(client, &b, "bob").await;
        let carol = register(client, &c, "carol").await;

        // `name@domain` is the canonical network-wide address; the owner node
        // resolves both peers before it creates anything.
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
        assert_eq!(chat.owner_node_id.as_deref(), Some(a.node_id().as_str()));

        // Every member node picks up the canonical state through its outbox.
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

    fn nodes(&self) -> [(&TestNode, &Person); 3] {
        [
            (&self.a, &self.alice),
            (&self.b, &self.bob),
            (&self.c, &self.carol),
        ]
    }
}

#[tokio::test]
async fn group_state_and_messages_converge_on_all_three_nodes() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();

    // Creator is admin, the two remote members are plain members. The owner
    // node keeps shadow rows for them, so keys are available everywhere.
    let a_keys = member_keys(&client, &group.a, &group.alice.login.token, &chat_id).await;
    assert_eq!(a_keys.len(), 3);
    assert!(
        a_keys
            .iter()
            .any(|key| key.username == "alice" && key.role.is_admin()),
        "the creator is the admin"
    );
    for node_person in group.nodes() {
        let keys = member_keys(&client, node_person.0, &node_person.1.login.token, &chat_id).await;
        assert_eq!(
            keys.len(),
            3,
            "{} must know every member before sending",
            node_person.0.node_id()
        );
    }

    // 1. The owner sends: seq 1.
    let text_a = "первое сообщение владельца";
    let envelope = encrypt(&chat_id, text_a, &all_recipients(&a_keys));
    let response = send_envelope(
        &client,
        &group.a,
        &group.alice.login.token,
        &chat_id,
        envelope,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent_a: MessageDto = response.json().await.expect("sent json");
    assert!(sent_a.body.is_none(), "the relay never stores plaintext");
    assert_eq!(sent_a.seq, 1);

    // 2. A member sends: the owner assigns the same canonical seq.
    let b_keys = member_keys(&client, &group.b, &group.bob.login.token, &chat_id).await;
    let text_b = "ответ участника";
    let envelope = encrypt(&chat_id, text_b, &all_recipients(&b_keys));
    let response = send_envelope(
        &client,
        &group.b,
        &group.bob.login.token,
        &chat_id,
        envelope,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let sent_b: MessageDto = response.json().await.expect("sent json");

    // 3. The third member sends as well.
    let c_keys = member_keys(&client, &group.c, &group.carol.login.token, &chat_id).await;
    let text_c = "третье сообщение";
    let envelope = encrypt(&chat_id, text_c, &all_recipients(&c_keys));
    let response = send_envelope(
        &client,
        &group.c,
        &group.carol.login.token,
        &chat_id,
        envelope,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Every node converges on three rows with the same ids and the same seq.
    for (node, person) in group.nodes() {
        let delivered = wait_until(25, || async {
            messages(&client, node, &person.login.token, &chat_id)
                .await
                .len()
                == 3
        })
        .await;
        assert!(delivered, "all messages must reach {}", node.node_id());
        let list = messages(&client, node, &person.login.token, &chat_id).await;
        assert_eq!(
            list.iter().map(|row| row.seq).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "canonical seq order on {}",
            node.node_id()
        );
        assert!(list.iter().all(|row| row.body.is_none()));

        // Each side decrypts the same three texts with its own device identity.
        let texts: Vec<String> = list
            .iter()
            .map(|row| {
                decrypt_text(
                    &person.identity,
                    row.e2e.as_ref().expect("envelope"),
                    &chat_id,
                    &person.login.user.id,
                    &person.device_id,
                )
            })
            .collect();
        assert_eq!(texts, vec![text_a, text_b, text_c]);
    }

    // The owner's fanout keeps the member's message id; the sender locally
    // moved its optimistic row onto the canonical seq.
    let list_b = messages(&client, &group.b, &group.bob.login.token, &chat_id).await;
    assert!(
        list_b.iter().any(|row| row.id == sent_b.id && row.seq == 2),
        "the origin row must be resequenced by the owner"
    );

    // Ciphertext only: no plaintext ever reaches either database.
    for text in [text_a, text_b, text_c] {
        for node in [&group.a, &group.b, &group.c] {
            assert!(
                !db_contains(&node.dir, text.as_bytes()),
                "node {} stored plaintext `{text}`",
                node.node_id()
            );
        }
    }
}

#[tokio::test]
async fn a_foreign_node_cannot_fan_out_or_submit_as_someone_else() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();
    let a_id = group.a.node_id();
    let b_id = group.b.node_id();

    // C signs with a perfectly valid key, but claims to be the owner A. The
    // signature alone must not be trusted: the owner identity is checked.
    let keys = member_keys(&client, &group.a, &group.alice.login.token, &chat_id).await;
    let e2e = encrypt(&chat_id, "я не владелец", &all_recipients(&keys));
    let message_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "chat_id": chat_id,
        "owner_node_id": a_id,
        "seq": 99,
        "message_id": message_id,
        "sender_node_id": a_id,
        "sender_username": "alice",
        "kind": "text",
        "created_at": now_ms(),
        "e2e": e2e,
    });
    let envelope = serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "event_type": federation::EVENT_GROUP_FANOUT,
        "created_at": now_ms(),
        "payload": payload,
    });
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers = federation::sign_s2s_at(
        &group.c.state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &group.c.base,
        now_ms() / 1000,
    );
    let response = headers
        .apply(client.post(format!("{}{EVENTS_PATH}", group.b.base)))
        .body(body)
        .send()
        .await
        .expect("spoofed fanout request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_spoofed_owner");
    assert!(
        group
            .b
            .state
            .db
            .message_by_id(&message_id)
            .expect("lookup")
            .is_none(),
        "a spoofed fanout must not insert anything"
    );

    // Even the authenticated owner cannot supply plaintext for a user message.
    for (body, e2e) in [(true, true), (true, false), (false, false)] {
        let mut invalid = payload.clone();
        invalid["body"] = serde_json::json!(body.then_some("plaintext"));
        if !e2e {
            invalid["e2e"] = serde_json::Value::Null;
        }
        assert_eq!(
            signed_group_event(
                &client,
                &group.a,
                &group.b,
                federation::EVENT_GROUP_FANOUT,
                &invalid
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert!(group
            .b
            .state
            .db
            .message_by_id(&message_id)
            .unwrap()
            .is_none());
    }

    // C submits a message that claims to come from B's user. The authenticated
    // sender node is compared with `sender_node_id`, so it is refused before
    // the owner assigns a seq.
    let e2e = encrypt(&chat_id, "я не боб", &all_recipients(&keys));
    let submitted = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "chat_id": chat_id,
        "owner_node_id": a_id,
        "sender_node_id": b_id,
        "sender_username": "bob",
        "message_id": submitted,
        "kind": "text",
        "created_at": now_ms(),
        "e2e": e2e,
        "devices": [],
    });
    let envelope = serde_json::json!({
        "event_id": uuid::Uuid::new_v4().to_string(),
        "event_type": federation::EVENT_GROUP_SUBMIT,
        "created_at": now_ms(),
        "payload": payload,
    });
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers = federation::sign_s2s_at(
        &group.c.state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &group.c.base,
        now_ms() / 1000,
    );
    let response = headers
        .apply(client.post(format!("{}{EVENTS_PATH}", group.a.base)))
        .body(body)
        .send()
        .await
        .expect("spoofed submit request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "federation_spoofed_sender");
    assert!(
        group
            .a
            .state
            .db
            .message_by_id(&submitted)
            .expect("lookup")
            .is_none(),
        "a spoofed submit must not insert anything"
    );
}

#[tokio::test]
async fn media_uploaded_on_a_member_node_is_fetched_and_verified() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();

    let keys = member_keys(&client, &group.b, &group.bob.login.token, &chat_id).await;
    let envelope = encrypt(&chat_id, "", &all_recipients(&keys));

    let payload: Vec<u8> = (0..6000u32).map(|i| (i % 241) as u8).collect();
    let expected_blake3 = blake3::hash(&payload).to_hex().to_string();
    let sha256 = hex::encode(sha2::Sha256::digest(&payload));
    let message_id = uuid::Uuid::new_v4().to_string();
    let init: MediaUploadInitResponse = client
        .post(format!("{}/api/media/uploads/init", group.b.base))
        .bearer_auth(&group.bob.login.token)
        .json(&MediaUploadInitRequest {
            message_id: message_id.clone(),
            chat_id: chat_id.clone(),
            kind: MediaKind::File,
            mime: "application/octet-stream".to_string(),
            width: None,
            height: None,
            duration_ms: None,
            size_bytes: payload.len() as i64,
            chunk_count: 1,
            sha256: Some(sha256),
            blake3: Some(expected_blake3.clone()),
            e2e: Some(serde_json::to_string(&envelope).expect("envelope json")),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        })
        .send()
        .await
        .expect("init request")
        .json()
        .await
        .expect("init json");
    let chunk_hash = blake3::hash(&payload).to_hex().to_string();
    let response = client
        .put(format!(
            "{}/api/media/uploads/{}/chunks/0",
            group.b.base, init.upload_id
        ))
        .bearer_auth(&group.bob.login.token)
        .header("X-Chunk-Blake3", chunk_hash)
        .body(payload.clone())
        .send()
        .await
        .expect("chunk request");
    assert!(response.status().is_success(), "chunk upload");
    let response = client
        .post(format!(
            "{}/api/media/uploads/{}/complete",
            group.b.base, init.upload_id
        ))
        .bearer_auth(&group.bob.login.token)
        .send()
        .await
        .expect("complete request");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "complete: {}",
        response.text().await.unwrap_or_default()
    );
    let uploaded: MessageDto = response.json().await.expect("uploaded message");
    let media_on_b = uploaded
        .media
        .as_ref()
        .expect("media on the sender")
        .media_id
        .clone();

    // The owner and the other member receive a media reference with their own
    // local ids; the bytes still live on B.
    let mut ids = Vec::new();
    for (node, person) in [(&group.a, &group.alice), (&group.c, &group.carol)] {
        let delivered = wait_until(20, || async {
            messages(&client, node, &person.login.token, &chat_id)
                .await
                .iter()
                .any(|row| row.id == message_id)
        })
        .await;
        assert!(delivered, "media reference must reach {}", node.node_id());
        let list = messages(&client, node, &person.login.token, &chat_id).await;
        let row = list
            .iter()
            .find(|row| row.id == message_id)
            .expect("media message");
        let id = row
            .media
            .as_ref()
            .expect("media info on the receiver")
            .media_id
            .clone();
        assert_ne!(id, media_on_b, "each node mints its own media id");
        ids.push((node, person, id));
    }

    // The first download on each node proxies the blob over S2S, checks the
    // BLAKE3 root and caches it in the local store. The second read is local.
    for (node, person, media_id) in &ids {
        let download = client
            .get(format!("{}/api/media/{media_id}", node.base))
            .bearer_auth(&person.login.token)
            .send()
            .await
            .expect("download request");
        assert_eq!(
            download.status(),
            StatusCode::OK,
            "download on {}: {}",
            node.node_id(),
            download.text().await.unwrap_or_default()
        );
        assert_eq!(
            download.headers()["x-media-blake3"],
            expected_blake3.as_str()
        );
        assert_eq!(
            download.bytes().await.expect("download body").as_ref(),
            payload.as_slice()
        );
        let again = client
            .get(format!("{}/api/media/{media_id}", node.base))
            .bearer_auth(&person.login.token)
            .send()
            .await
            .expect("cached download");
        assert_eq!(again.status(), StatusCode::OK);
        assert_eq!(
            again.bytes().await.expect("cached body").as_ref(),
            payload.as_slice()
        );

        // `BlobStore`, not the temporary relay: the verified copy is permanent.
        let (path, _, row_chat) = node
            .state
            .db
            .media_location(media_id)
            .expect("media row")
            .expect("media row present");
        assert_eq!(row_chat, chat_id);
        assert!(Path::new(&path).exists(), "cached blob is on disk");
    }
}

#[tokio::test]
async fn queued_group_fanout_delivers_after_member_restart() {
    let client = reqwest::Client::new();
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let port_c = free_port();
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, port_c).await;
    trust_both(&a, &b);
    trust_both(&a, &c);
    trust_both(&b, &c);
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    let carol = register(&client, &c, "carol").await;
    let c_id = c.node_id();
    let chat = create_federated_group(
        &client,
        &a,
        &alice.login.token,
        "Очередь",
        &[
            format!("bob@{}", b.node_id()),
            format!("carol@{}", c.node_id()),
        ],
    )
    .await;
    let chat_id = chat.id.clone();
    for (node, person) in [(&b, &bob), (&c, &carol)] {
        let joined = wait_until(20, || async {
            chats(&client, node, &person.login.token)
                .await
                .iter()
                .any(|row| row.id == chat_id)
        })
        .await;
        assert!(joined, "group state must reach {}", node.node_id());
    }
    let keys = member_keys(&client, &a, &alice.login.token, &chat_id).await;

    // The member node goes down before the message exists.
    c.abort();
    tokio::time::sleep(Duration::from_millis(250)).await;

    let text = "сообщение, пока узел лежал";
    let envelope = encrypt(&chat_id, text, &all_recipients(&keys));
    let response = send_envelope(&client, &a, &alice.login.token, &chat_id, envelope).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the owner must store and queue without the peer"
    );

    let queued = wait_until(10, || async {
        a.state
            .db
            .federation_outbox_stats()
            .map(|stats| stats.pending >= 1)
            .unwrap_or(false)
    })
    .await;
    assert!(queued, "the fanout must wait in the outbox");
    let id = messages(&client, &a, &alice.login.token, &chat_id).await[0]
        .id
        .clone();
    let delivery = || async {
        client
            .post(format!("{}/api/federation/delivery", a.base))
            .bearer_auth(&alice.login.token)
            .json(&serde_json::json!({"chat_id": chat_id, "message_ids": [id]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    assert!(matches!(
        delivery().await["states"][&id].as_str(),
        Some("pending" | "retry")
    ));

    // Restart on the same port and data dir: the identity and the DB persist.
    let c = spawn(dir_c.path(), FederationMode::Allowlist, port_c).await;
    assert_eq!(c.node_id(), c_id);

    let delivered = wait_until(25, || async {
        messages(&client, &c, &carol.login.token, &chat_id)
            .await
            .iter()
            .any(|row| row.seq == 1 && row.kind == messeger_shared::MessageKind::Text)
    })
    .await;
    assert!(delivered, "the outbox must deliver after the restart");
    assert!(
        wait_until(5, || async {
            delivery().await["states"][&id] == "delivered"
        })
        .await
    );
    let list = messages(&client, &c, &carol.login.token, &chat_id).await;
    let received = list.iter().find(|row| row.seq == 1).expect("delivered row");
    assert!(received.body.is_none());
    assert_eq!(
        decrypt_text(
            &carol.identity,
            received.e2e.as_ref().expect("envelope"),
            &chat_id,
            &carol.login.user.id,
            &carol.device_id
        ),
        text
    );
}

#[tokio::test]
async fn group_invite_respects_privacy_and_syncs_owner_state() {
    let client = reqwest::Client::new();
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let dir_c = tempfile::tempdir().expect("dir c");
    let a = spawn(dir_a.path(), FederationMode::Allowlist, free_port()).await;
    let b = spawn(dir_b.path(), FederationMode::Allowlist, free_port()).await;
    let c = spawn(dir_c.path(), FederationMode::Allowlist, free_port()).await;
    trust_both(&a, &b);
    trust_both(&a, &c);
    trust_both(&b, &c);
    let alice = register(&client, &a, "alice").await;
    let bob = register(&client, &b, "bob").await;
    let carol = register(&client, &c, "carol").await;

    // A group invite is a first contact: the recipient's policy is honoured on
    // the owner node before anything is created there.
    let response = client
        .patch(format!("{}/api/profile/privacy", b.base))
        .bearer_auth(&bob.login.token)
        .json(&UpdatePrivacyRequest {
            discoverable: None,
            dm_privacy: Some("contacts_only".to_string()),
        })
        .send()
        .await
        .expect("privacy request");
    assert_eq!(response.status(), StatusCode::OK);
    let before = chats(&client, &a, &alice.login.token).await.len();
    let response = client
        .post(format!("{}/api/chats/group", a.base))
        .bearer_auth(&alice.login.token)
        .json(&CreateGroupChatRequest {
            title: "Спам".to_string(),
            description: None,
            invitee_ids: Vec::new(),
            members: vec![format!("bob@{}", b.node_id())],
            member_usernames: Vec::new(),
            is_channel: false,
            comments_enabled: false,
        })
        .send()
        .await
        .expect("private invite request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(response).await, "recipient_private");
    assert_eq!(
        chats(&client, &a, &alice.login.token).await.len(),
        before,
        "a refused invite must not leave a half-created group"
    );

    // Opt back in, then the same invite creates the canonical group on A and
    // every member node sees the owner badge and the same member list.
    let response = client
        .patch(format!("{}/api/profile/privacy", b.base))
        .bearer_auth(&bob.login.token)
        .json(&UpdatePrivacyRequest {
            discoverable: None,
            dm_privacy: Some("everyone".to_string()),
        })
        .send()
        .await
        .expect("privacy reset");
    assert_eq!(response.status(), StatusCode::OK);
    let chat = create_federated_group(
        &client,
        &a,
        &alice.login.token,
        "Планы",
        &[
            format!("bob@{}", b.node_id()),
            format!("carol@{}", c.node_id()),
        ],
    )
    .await;
    assert_eq!(chat.owner_node_id.as_deref(), Some(a.node_id().as_str()));
    assert_eq!(
        chat.owner_node_name.as_deref(),
        Some(a.state.config.node_name.as_str())
    );
    assert_eq!(chat.title, "Планы");

    for (node, person) in [(&b, &bob), (&c, &carol)] {
        let synced = wait_until(20, || async {
            chats(&client, node, &person.login.token)
                .await
                .iter()
                .find(|row| row.id == chat.id)
                .map(|row| {
                    row.owner_node_id.as_deref() == Some(a.node_id().as_str())
                        && row.owner_node_name.as_deref() == Some(a.state.config.node_name.as_str())
                })
                .unwrap_or(false)
        })
        .await;
        assert!(synced, "the owner state must reach {}", node.node_id());
        assert_eq!(
            member_keys(&client, node, &person.login.token, &chat.id)
                .await
                .len(),
            3
        );
        assert!(
            node.state.db.chat_owner_node(&chat.id).unwrap().as_deref()
                == Some(a.node_id().as_str())
        );
    }
}

#[tokio::test]
async fn owner_kick_rotates_the_key_epoch_and_drops_the_foreign_projection() {
    let client = reqwest::Client::new();
    let group = Group::start(&client).await;
    let chat_id = group.chat_id.clone();

    let a_keys = member_keys(&client, &group.a, &group.alice.login.token, &chat_id).await;
    let carol_id = a_keys
        .iter()
        .find(|key| key.username.starts_with("carol@"))
        .expect("carol is a shadow member on the owner")
        .user_id
        .clone();

    // The owner's admin removes the third member. No cross-node accept round
    // trip is needed: the owner is authoritative.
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

    // The membership generation is bumped on the owner and travels to the
    // remaining member node with the canonical state.
    assert_eq!(group.a.state.db.chat_key_epoch(&chat_id).unwrap(), 2);
    let converged = wait_until(20, || async {
        member_keys(&client, &group.b, &group.bob.login.token, &chat_id)
            .await
            .len()
            == 2
    })
    .await;
    assert!(converged, "B must drop the kicked member");
    assert_eq!(group.b.state.db.chat_key_epoch(&chat_id).unwrap(), 2);

    // The kicked node deletes its whole projection: no ghost group remains.
    let dropped = wait_until(20, || async {
        !chats(&client, &group.c, &group.carol.login.token)
            .await
            .iter()
            .any(|row| row.id == chat_id)
    })
    .await;
    assert!(dropped, "C must lose the group after the kick");
    assert!(
        group.c.state.db.chat_kind(&chat_id).unwrap().is_none(),
        "the local projection is deleted, not just hidden"
    );
}
