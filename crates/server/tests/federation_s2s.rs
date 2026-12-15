//! Stage 2A — server-to-server federation over signed HTTP requests.
//!
//! These tests pin the wire contract, not just the JSON shape:
//!
//! * `svyaz-s2s-v1` covers method, path+query, timestamp, nonce and the BLAKE3
//!   of the body, so swapping any of them breaks the signature;
//! * a timestamp outside ±5 minutes and a replayed nonce are refused;
//! * `off` disables the endpoints, `allowlist` requires an explicit approval,
//!   `open` pins an unknown but signature-proven node as `tofu`;
//! * the outbox keeps retrying while the peer is down and delivers exactly
//!   once after it returns, while the inbox stays idempotent.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use messeger_server::api::default_test_config;
use messeger_server::db::FederationPeer;
use messeger_server::federation::{self, FederationMode, S2sHeaders};
use messeger_server::{spawn_test_server_with_state, AppState, ServerConfig};
use messeger_shared::{now_ms, LoginResponse, NodeInfoResponse, SetupClaimRequest};

const PASSWORD: &str = "password-123";
const PING_PATH: &str = "/api/federation/v1/ping";
const EVENTS_PATH: &str = "/api/federation/v1/events";

/// A running test node plus everything needed to talk to it and restart it.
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

fn config(dir: &Path, mode: FederationMode) -> ServerConfig {
    let mut config = default_test_config(dir);
    config.federation_mode = mode;
    // Every test node listens on loopback; the production guard must be
    // explicitly lifted, exactly as `SVYAZ_FEDERATION_ALLOW_PRIVATE_NET=1` does.
    config.federation_allow_private_net = true;
    config.federation_outbox_retry_base_ms = 100;
    config.federation_outbox_max_attempts = 50;
    config
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind free port")
        .local_addr()
        .expect("free port addr")
        .port()
}

async fn spawn(config: ServerConfig) -> TestNode {
    let (addr, handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");
    TestNode {
        base: format!("http://{addr}"),
        handle,
        state,
    }
}

/// Restart on a fixed port: the socket may need a moment to be released, so
/// retry the bind instead of failing the whole test on a transient `AddrInUse`.
async fn spawn_retry(config: ServerConfig) -> TestNode {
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
    panic!("could not restart the node: {last}");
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
            device_name: Some("federation-test".to_string()),
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("claim request");
    assert!(response.status().is_success(), "claim must succeed");
    let login: LoginResponse = response.json().await.expect("login json");
    login.token
}

/// Store the other node as an explicitly approved peer without going through
/// discovery (discovery itself is exercised by the allowlist/open tests).
fn allow_peer(target: &AppState, peer: &TestNode, base_url: &str) {
    let now = now_ms();
    target
        .db
        .upsert_federation_peer(&FederationPeer {
            node_id: peer.node_id(),
            public_key: peer.state.node.public_key_b64(),
            fingerprint: peer.fingerprint(),
            base_url: base_url.to_string(),
            node_name: "peer".to_string(),
            trust_state: federation::TRUST_ALLOWED.to_string(),
            created_at: now,
            updated_at: now,
            last_seen_at: Some(now),
            last_error: None,
        })
        .expect("store peer");
}

fn ping_headers(node: &TestNode, at: i64, sender_url: &str) -> S2sHeaders {
    federation::sign_s2s_at(&node.state.node, "POST", PING_PATH, b"{}", sender_url, at)
}

async fn send_ping(
    client: &reqwest::Client,
    target: &TestNode,
    headers: S2sHeaders,
) -> reqwest::Response {
    headers
        .apply(client.post(format!("{}{PING_PATH}", target.base)))
        .body("{}")
        .send()
        .await
        .expect("ping request")
}

async fn send_raw(
    client: &reqwest::Client,
    target: &TestNode,
    path: &str,
    headers: S2sHeaders,
    body: Vec<u8>,
) -> reqwest::Response {
    headers
        .apply(client.post(format!("{}{path}", target.base)))
        .body(body)
        .send()
        .await
        .expect("s2s request")
}

async fn error_code(response: reqwest::Response) -> String {
    let value: serde_json::Value = response.json().await.expect("error json");
    value
        .get("code")
        .and_then(|code| code.as_str())
        .unwrap_or_default()
        .to_string()
}

async fn node_info(client: &reqwest::Client, node: &TestNode) -> NodeInfoResponse {
    client
        .get(format!("{}/api/node/info", node.base))
        .send()
        .await
        .expect("node info")
        .json()
        .await
        .expect("node info json")
}

#[tokio::test]
async fn signed_requests_are_verified() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(config(dir_a.path(), FederationMode::Allowlist)).await;
    let b = spawn(config(dir_b.path(), FederationMode::Allowlist)).await;
    allow_peer(&b.state, &a, &a.base);
    let client = reqwest::Client::new();

    // 1. A correctly signed request is accepted and the reply identifies the
    //    receiver with the same Ed25519 identity as `/api/node/info`.
    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 200);
    let reply: serde_json::Value = response.json().await.expect("ping reply");
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["node_id"], b.node_id());
    assert_eq!(reply["fingerprint"], b.fingerprint());

    // 2. Swapping the body invalidates the signature (BLAKE3 is covered).
    let headers = federation::sign_s2s_at(
        &a.state.node,
        "POST",
        PING_PATH,
        br#"{"a":1}"#,
        &a.base,
        now_ms() / 1000,
    );
    let response = send_raw(&client, &b, PING_PATH, headers, br#"{"a":2}"#.to_vec()).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_bad_signature");

    // 3. Swapping the path invalidates it too: a signature for `events` cannot
    //    be replayed against `ping`.
    let headers = federation::sign_s2s_at(
        &a.state.node,
        "POST",
        EVENTS_PATH,
        b"{}",
        &a.base,
        now_ms() / 1000,
    );
    let response = send_raw(&client, &b, PING_PATH, headers, b"{}".to_vec()).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_bad_signature");

    // 4. A timestamp outside the ±5 minute window is stale even with a valid
    //    signature.
    let headers = ping_headers(&a, now_ms() / 1000 - 600, &a.base);
    let response = send_ping(&client, &b, headers).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_stale_request");

    // 5. The very same nonce cannot be used twice.
    let headers = ping_headers(&a, now_ms() / 1000, &a.base);
    let first = send_ping(&client, &b, headers.clone()).await;
    assert_eq!(first.status(), 200);
    let replay = send_ping(&client, &b, headers).await;
    assert_eq!(replay.status(), 403);
    assert_eq!(error_code(replay).await, "federation_replay");
}

#[tokio::test]
async fn federation_off_rejects_every_s2s_request() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(config(dir_a.path(), FederationMode::Allowlist)).await;
    let b = spawn(config(dir_b.path(), FederationMode::Off)).await;
    let client = reqwest::Client::new();

    // The public node info says so, and it stays inside the signature.
    let info = node_info(&client, &b).await;
    assert_eq!(info.federation_mode, messeger_shared::FEDERATION_MODE_OFF);

    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_disabled");

    // Admin endpoints that would disclose or change policy are refused as well.
    let response = client
        .get(format!("{}/api/admin/federation/status", b.base))
        .send()
        .await
        .expect("status request");
    assert_eq!(response.status(), 401);
}

#[tokio::test]
async fn allowlist_requires_admin_approval() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let a = spawn(config(dir_a.path(), FederationMode::Allowlist)).await;
    let b = spawn(config(dir_b.path(), FederationMode::Allowlist)).await;
    let client = reqwest::Client::new();

    let info = node_info(&client, &b).await;
    assert_eq!(
        info.federation_mode,
        messeger_shared::FEDERATION_MODE_ALLOWLIST
    );

    // Unknown sender: refused before the signature is even considered.
    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_not_allowed");

    // The administrator approves the peer by URL; discovery verifies the
    // signed identity and stores the key.
    let token = claim_admin(&client, &b).await;
    let response = client
        .post(format!("{}/api/admin/federation/peers", b.base))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "url": a.base }))
        .send()
        .await
        .expect("add peer");
    assert_eq!(response.status(), 200);
    let peer: serde_json::Value = response.json().await.expect("peer json");
    assert_eq!(peer["node_id"], a.node_id());
    assert_eq!(peer["fingerprint"], a.fingerprint());
    assert_eq!(peer["trust_state"], "allowed");
    assert_eq!(peer["base_url"], a.base);

    // Now the same signed ping works.
    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 200);
    // Allowlist trust is per node: for the *reverse* direction (the admin ping
    // below runs from B to A) A must approve B as well.
    allow_peer(&a.state, &b, &b.base);

    // Admin list, live ping and a queued test event all see the peer.
    let response = client
        .get(format!("{}/api/admin/federation/peers", b.base))
        .bearer_auth(&token)
        .send()
        .await
        .expect("list peers");
    assert_eq!(response.status(), 200);
    let peers: serde_json::Value = response.json().await.expect("peers json");
    assert_eq!(peers.as_array().expect("array").len(), 1);

    let response = client
        .post(format!(
            "{}/api/admin/federation/peers/{}/ping",
            b.base,
            a.node_id()
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("admin ping");
    assert_eq!(response.status(), 200);
    let ping: serde_json::Value = response.json().await.expect("ping json");
    assert_eq!(ping["ok"], true);
    assert_eq!(ping["node_id"], a.node_id());

    // A block always wins over the allowlist entry.
    let response = client
        .post(format!(
            "{}/api/admin/federation/peers/{}/block",
            b.base,
            a.node_id()
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("block peer");
    assert_eq!(response.status(), 200);
    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_peer_blocked");

    // Removing the peer forgets the key completely, so the next request is
    // “not allowed” again rather than “blocked”.
    let response = client
        .delete(format!(
            "{}/api/admin/federation/peers/{}",
            b.base,
            a.node_id()
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("delete peer");
    assert_eq!(response.status(), 200);
    let response = send_ping(&client, &b, ping_headers(&a, now_ms() / 1000, &a.base)).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_not_allowed");
}

#[tokio::test]
async fn open_mode_pins_unknown_peers_and_refuses_key_swap() {
    let dir_b = tempfile::tempdir().expect("dir b");
    let b = spawn(config(dir_b.path(), FederationMode::Open)).await;
    // A bind on a fixed port so it can be restarted under the same URL with a
    // new key — the exact “domain points at another node” attack.
    let port = free_port();
    let dir_a1 = tempfile::tempdir().expect("dir a1");
    let mut config_a1 = config(dir_a1.path(), FederationMode::Allowlist);
    config_a1.port = port;
    let a1 = spawn(config_a1).await;
    let base_a = a1.base.clone();
    let client = reqwest::Client::new();

    let info = node_info(&client, &b).await;
    assert_eq!(info.federation_mode, messeger_shared::FEDERATION_MODE_OPEN);

    // Unknown sender: `open` discovers it by the advertised URL, proves the
    // signature and pins the key as `tofu`.
    let response = send_ping(&client, &b, ping_headers(&a1, now_ms() / 1000, &a1.base)).await;
    assert_eq!(response.status(), 200);
    let peer = b
        .state
        .db
        .federation_peer_by_node_id(&a1.node_id())
        .expect("query peer")
        .expect("peer was pinned");
    assert_eq!(peer.trust_state, "tofu");
    assert_eq!(peer.public_key, a1.state.node.public_key_b64());
    assert_eq!(peer.base_url, a1.base);

    // The administrator can also approve it explicitly; the same key stays.
    let token = claim_admin(&client, &b).await;
    let response = client
        .post(format!("{}/api/admin/federation/peers", b.base))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "url": base_a, "expected_node_id": a1.node_id() }))
        .send()
        .await
        .expect("approve peer");
    assert_eq!(response.status(), 200);
    let peer: serde_json::Value = response.json().await.expect("peer json");
    assert_eq!(peer["trust_state"], "allowed");

    // Same address, different key: refused with an explicit key-change error and
    // the stored identity is not overwritten.
    a1.abort();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let dir_a2 = tempfile::tempdir().expect("dir a2");
    let mut config_a2 = config(dir_a2.path(), FederationMode::Allowlist);
    config_a2.port = port;
    let a2 = spawn_retry(config_a2).await;
    assert_ne!(a2.node_id(), a1.node_id());
    assert_ne!(a2.fingerprint(), a1.fingerprint());

    let response = send_ping(&client, &b, ping_headers(&a2, now_ms() / 1000, &a2.base)).await;
    assert_eq!(response.status(), 403);
    assert_eq!(error_code(response).await, "federation_bad_signature");

    let still = b
        .state
        .db
        .federation_peer_by_node_id(&a1.node_id())
        .expect("query peer")
        .expect("old identity still stored");
    assert_eq!(still.public_key, a1.state.node.public_key_b64());
    assert_eq!(still.trust_state, "allowed");
}

#[tokio::test]
async fn outbox_delivers_after_peer_restart_and_is_idempotent() {
    let dir_a = tempfile::tempdir().expect("dir a");
    let dir_b = tempfile::tempdir().expect("dir b");
    let port_b = free_port();
    let a = spawn(config(dir_a.path(), FederationMode::Allowlist)).await;
    let mut config_b = config(dir_b.path(), FederationMode::Allowlist);
    config_b.port = port_b;
    let b = spawn(config_b.clone()).await;

    allow_peer(&a.state, &b, &b.base);
    allow_peer(&b.state, &a, &a.base);
    let b_id = b.node_id();

    // The peer goes away *before* the event is queued.
    b.abort();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let event_id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    a.state
        .db
        .enqueue_federation_event(
            &event_id,
            &b_id,
            "federation.echo",
            r#"{"message":"queued while offline"}"#,
            now,
            now,
        )
        .expect("enqueue event");

    // The worker keeps trying: the peer row records the last delivery error.
    let mut failed = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if a.state
            .db
            .federation_peer_by_node_id(&b_id)
            .expect("query peer")
            .and_then(|peer| peer.last_error)
            .is_some()
        {
            failed = true;
            break;
        }
    }
    assert!(failed, "a downed peer must produce a retry error");
    assert_eq!(
        a.state.db.federation_outbox_stats().expect("stats").pending,
        1
    );

    // The node comes back on the same URL; the queued event is delivered
    // automatically, without any operator action.
    let b = spawn_retry(config_b).await;
    assert_eq!(b.node_id(), b_id);
    let mut delivered = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stats = a.state.db.federation_outbox_stats().expect("stats");
        if stats.delivered == 1 && b.state.db.federation_inbox_count().expect("inbox") == 1 {
            delivered = true;
            break;
        }
    }
    assert!(delivered, "the outbox must deliver after the peer returns");

    // Redelivery of the same envelope is a no-op acknowledged with `duplicate`.
    let client = reqwest::Client::new();
    let envelope = serde_json::json!({
        "event_id": event_id,
        "event_type": "federation.echo",
        "created_at": now,
        "payload": { "message": "queued while offline" },
    });
    let body = serde_json::to_vec(&envelope).expect("envelope json");
    let headers = federation::sign_s2s_at(
        &a.state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &a.base,
        now_ms() / 1000,
    );
    let response = send_raw(&client, &b, EVENTS_PATH, headers, body).await;
    assert_eq!(response.status(), 200);
    let reply: serde_json::Value = response.json().await.expect("event reply");
    assert_eq!(reply["status"], "duplicate");
    assert_eq!(b.state.db.federation_inbox_count().expect("inbox"), 1);
}

#[tokio::test]
async fn server_config_parses_federation_modes() {
    // A typo must stop the node at startup instead of silently choosing a
    // trust policy.
    assert!(FederationMode::parse("allowlist").is_ok());
    assert!(FederationMode::parse("open").is_ok());
    assert!(FederationMode::parse("sometimes").is_err());
}
