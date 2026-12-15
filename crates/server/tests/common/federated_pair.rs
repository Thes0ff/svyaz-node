use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use messeger_crypto::{encrypt_message, IdentityKeys, MessagePayload, RecipientKey};
use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{self, FederationMode, S2sHeaders};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{
    now_ms, ChatDto, ChatMemberKey, CreateChatRequest, E2eEnvelope, FederatedUserInfo,
    LoginResponse, MediaKind, MediaUploadInitRequest, MediaUploadInitResponse, MessageDto,
    PowParamsResponse, PowStamp, RegisterRequest, ResolveUserRequest, SendTextRequest,
    SetupClaimRequest,
};
use reqwest::StatusCode;
use sha2::Digest;

const PASSWORD: &str = "password-123";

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
/// point at the real listener, otherwise `open`-mode discovery would look for
/// the node on the default development port.
fn config(dir: &Path, mode: FederationMode, port: u16) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.port = port;
    config.public_url = format!("http://127.0.0.1:{port}");
    config.federation_mode = mode;
    config.federation_allow_private_net = true;
    config.federation_outbox_retry_base_ms = 100;
    config.federation_outbox_max_attempts = 200;
    // A real stamp at 19 bits would dominate the test runtime; 8 bits still
    // exercises the exact hash, freshness and replay rules.
    config.pow_difficulty_bits = 8;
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

async fn claim_admin(client: &reqwest::Client, node: &TestNode) -> String {
    let token = node
        .state
        .setup_token
        .clone()
        .expect("a fresh node has a setup token");
    let response = client
        .post(format!("{}/api/setup/claim", node.base))
        .json(&SetupClaimRequest { setup_token: token,
        username: "owner".to_string(),
        password: PASSWORD.to_string(),
        display_name: None,
        public_key: None,
        device_name: Some("federation-dm".to_string()),
        device_id: None, identity_pubkey: None, identity_bind_timestamp: None, identity_bind_signature: None })
        .send()
        .await
        .expect("claim request");
    assert!(response.status().is_success(), "claim must succeed");
    let login: LoginResponse = response.json().await.expect("claim json");
    login.token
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

async fn resolve_response(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    handle: &str,
) -> reqwest::Response {
    client
        .post(format!("{}/api/federation/users/resolve", node.base))
        .bearer_auth(token)
        .json(&ResolveUserRequest {
            handle: handle.to_string(),
        })
        .send()
        .await
        .expect("resolve request")
}

async fn resolve_ok(
    client: &reqwest::Client,
    node: &TestNode,
    token: &str,
    handle: &str,
) -> FederatedUserInfo {
    let response = resolve_response(client, node, token, handle).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "resolve {handle} failed: {}",
        response.text().await.unwrap_or_default()
    );
    response.json().await.expect("resolve json")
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

/// Address one device of one member; mirrors what the client does after
/// `chat_member_keys`.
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

/// Poll a condition for up to `secs`, returning `false` on timeout.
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

/// Open a federated DM, accept the contact and verify encrypted blob delivery.
async fn exchange_media(
    client: reqwest::Client,
    a: &TestNode,
    b: &TestNode,
    alice: &Person,
    bob: &Person,
) -> ChatDto {
    let chat = create_remote_chat(
        &client,
        a,
        &alice.login.token,
        &format!("bob@{}", b.node_id()),
    )
    .await;
    let keys = member_keys(&client, a, &alice.login.token, &chat.id).await;

    // Media is locked while the first contact is only a request: the opening
    // move must be a text introduction, which Bob accepts.
    let intro = encrypt(&chat.id, "здравствуйте", &recipients(&keys, &bob.device_id));
    let response = send_envelope(&client, a, &alice.login.token, &chat.id, intro).await;
    assert_eq!(response.status(), StatusCode::OK);
    let arrived = wait_until(15, || async {
        !messages(&client, b, &bob.login.token, &chat.id)
            .await
            .is_empty()
    })
    .await;
    assert!(arrived, "the introduction must reach the peer");
    accept_request(&client, b, &bob.login.token, &chat.id).await;
    let unlocked = wait_until(15, || async {
        chats(&client, a, &alice.login.token)
            .await
            .iter()
            .any(|row| row.id == chat.id && row.request_state == "none")
    })
    .await;
    assert!(unlocked, "accept unlocks media on the initiator");
    let envelope = encrypt(&chat.id, "", &recipients(&keys, &bob.device_id));

    // Opaque “ciphertext” bytes: the relay never parses the container.
    let (payload, _, _) = messeger_crypto::encrypt_media(&vec![42; 256 * 1024]);
    let expected_blake3 = blake3::hash(&payload).to_hex().to_string();
    let sha256 = hex::encode(sha2::Sha256::digest(&payload));
    let message_id = uuid::Uuid::new_v4().to_string();
    let init: MediaUploadInitResponse = client
        .post(format!("{}/api/media/uploads/init", a.base))
        .bearer_auth(&alice.login.token)
        .json(&MediaUploadInitRequest {
            message_id: message_id.clone(),
            chat_id: chat.id.clone(),
            kind: MediaKind::File,
            mime: "application/octet-stream".to_string(),
            width: None,
            height: None,
            duration_ms: None,
            size_bytes: payload.len() as i64,
            chunk_count: 1,
            sha256: Some(sha256),
            blake3: Some(expected_blake3.clone()),
            // The init endpoint takes the serialized container, exactly as the
            // client sends it after encrypting the message payload.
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
            a.base, init.upload_id
        ))
        .bearer_auth(&alice.login.token)
        .header("X-Chunk-Blake3", chunk_hash)
        .body(payload.clone())
        .send()
        .await
        .expect("chunk request");
    assert!(
        response.status().is_success(),
        "chunk: {}",
        response.status()
    );
    let response = client
        .post(format!(
            "{}/api/media/uploads/{}/complete",
            a.base, init.upload_id
        ))
        .bearer_auth(&alice.login.token)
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
    let media_id_a = uploaded
        .media
        .as_ref()
        .expect("media info on the sender")
        .media_id
        .clone();

    // The peer receives the media reference (bytes stay on A for now).
    let original = client
        .get(format!("{}/api/media/{media_id_a}", a.base))
        .bearer_auth(&alice.login.token)
        .send()
        .await
        .unwrap();
    assert_eq!(original.bytes().await.unwrap().as_ref(), payload);
    let range = client
        .get(format!("{}/api/media/{media_id_a}", a.base))
        .bearer_auth(&alice.login.token)
        .header("Range", "bytes=65530-65544")
        .send()
        .await
        .unwrap();
    assert_eq!(range.status(), 206);
    assert_eq!(
        range.bytes().await.unwrap().as_ref(),
        &payload[65530..65545]
    );
    let delivered = wait_until(15, || async {
        messages(&client, b, &bob.login.token, &chat.id)
            .await
            .iter()
            .any(|row| row.id == uploaded.id)
    })
    .await;
    assert!(delivered, "media message must reach B");
    let on_b = messages(&client, b, &bob.login.token, &chat.id).await;
    let media_id_b = on_b
        .iter()
        .find(|row| row.id == uploaded.id)
        .expect("the media message on B")
        .media
        .as_ref()
        .expect("media info on the receiver")
        .media_id
        .clone();
    assert_ne!(
        media_id_b, media_id_a,
        "the receiver mints its own media id"
    );

    // Bob's node proxies the bytes: it fetches, verifies BLAKE3 and caches.
    let download = client
        .get(format!("{}/api/media/{media_id_b}", b.base))
        .bearer_auth(&bob.login.token)
        .send()
        .await
        .expect("download request");
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.headers()["x-media-blake3"],
        expected_blake3.as_str()
    );
    assert_eq!(
        download.bytes().await.expect("download body").as_ref(),
        payload.as_slice()
    );

    // The second read is served from the local cache (same bytes).
    let again = client
        .get(format!("{}/api/media/{media_id_b}", b.base))
        .bearer_auth(&bob.login.token)
        .send()
        .await
        .expect("cached download");
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(
        again.bytes().await.expect("cached body").as_ref(),
        payload.as_slice()
    );

    // The peer's ack only updates delivery bookkeeping. Stage 2D retention keeps
    // the sender's copy in the permanent store, so a re-download still works.
    let a_address = a.dir.join("server.db");
    let acked = wait_until(15, || {
        let pending: i64 = rusqlite::Connection::open(&a_address)
            .ok()
            .and_then(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM media_recipients\n                     WHERE media_id = ?1 AND state = 'pending'",
                    [&media_id_a],
                    |r| r.get(0),
                )
                .ok()
            })
            .unwrap_or(1);
        async move { pending == 0 }
    })
    .await;
    assert!(acked, "the peer node acknowledges the blob");
    let (sender_blob, status, _) = a
        .state
        .db
        .media_location(&media_id_a)
        .expect("media row")
        .expect("media row present");
    assert_eq!(status, "relay", "delivery no longer retires the blob");
    assert!(
        Path::new(&sender_blob).exists(),
        "retention keeps the ciphertext on disk"
    );

    // A trusted node that is not a party of the chat cannot fetch the blob
    // over S2S: the blob is bound to the chat's federated peer.
    let dir_c = tempfile::tempdir().expect("dir c");
    let c = spawn(dir_c.path(), FederationMode::Open, free_port()).await;
    allow_peer(&b.state, &c);
    let path = format!("{}/{}", federation::BLOBS_PATH, media_id_b);
    let headers: S2sHeaders =
        federation::sign_s2s_at(&c.state.node, "GET", &path, b"", &c.base, now_ms() / 1000);
    let response = headers
        .apply(client.get(format!("{}{path}", b.base)))
        .send()
        .await
        .expect("foreign blob request");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    chat
}
