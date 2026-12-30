//! Stage 1A — zero-config node: permanent Ed25519 identity, signed
//! `GET /api/node/info`, the one-time `POST /api/setup/claim` bootstrap and the
//! `invite_only` registration default.
//!
//! The node must be verifiable *without* a domain and a CA: the client connects
//! to `http://<ip>:<port>` and trusts the Ed25519 signature, so these tests pin
//! the exact signature contract, not just the JSON shape.

use base64::Engine as _;
use messeger_server::api::default_test_config;
use messeger_server::node::{render_qr_terminal, verify_signature, NodeIdentity, NODE_KEY_FILE};
use messeger_server::{setup, spawn_test_server_with_state, ServerConfig};
use messeger_shared::{
    CreateInviteRequest, InviteCodeInfo, LoginResponse, NodeInfoResponse, RegisterRequest,
    SetupClaimRequest, FEDERATION_MODE_OFF, REGISTRATION_MODE_INVITE_ONLY,
};
use std::path::Path;

const PASSWORD: &str = "password-123";

fn config(dir: &Path) -> ServerConfig {
    let mut config = default_test_config(dir);
    // Mirror the production default: a new node is invite-only.
    config.require_invite = true;
    // The built-in announcements channel is what the node administrator owns.
    config.official_channel = true;
    config.node_name = "Тестовый узел".to_string();
    config
}

async fn fetch_node_info(client: &reqwest::Client, base: &str) -> NodeInfoResponse {
    client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .expect("node info request")
        .json()
        .await
        .expect("node info json")
}

/// `GET /api/node/info` must be signed and self-consistent: the signature
/// covers the public key, the node name, the capabilities and the timestamp.
#[tokio::test]
async fn node_info_is_signed_and_verifiable() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_server(config(dir.path())).await;
    let client = reqwest::Client::new();

    let info = fetch_node_info(&client, &addr).await;
    assert_eq!(info.node_name, "Тестовый узел");
    assert_eq!(info.version, messeger_shared::SERVER_VERSION);
    assert_eq!(info.registration_mode, REGISTRATION_MODE_INVITE_ONLY);
    assert_eq!(info.federation_mode, FEDERATION_MODE_OFF);
    // A fresh node has no administrator yet.
    assert!(info.setup_required);
    assert!(!info.signature.is_empty());
    assert!(info.timestamp > 0);
    assert!(info.node_id.starts_with("svyaz1"));
    assert_eq!(info.fingerprint.len(), 9);
    // Announcements are on in this config; media listeners are off.
    assert!(info.capabilities.announcements);
    assert!(!info.capabilities.sfu);
    assert!(!info.capabilities.turn);
    assert!(!info.capabilities.quic);

    // The whole answer is signed by the announced key…
    assert!(
        verify_signature(&info.public_key, &info.signing_payload(), &info.signature),
        "node info signature must verify"
    );
    // …and the node id is a commitment to that key.
    let key_bytes: [u8; 32] = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(&info.public_key)
            .expect("public key base64")
            .try_into()
            .expect("32-byte Ed25519 key")
    };
    assert_eq!(
        info.node_id,
        messeger_server::node::node_id_for_public_key(&key_bytes)
    );
    assert_eq!(
        info.fingerprint,
        messeger_server::node::fingerprint_for_public_key(&key_bytes)
    );

    // Tampering with a signed field breaks the signature, so a MITM cannot
    // change the node name or capabilities without being detected.
    let mut tampered = info.clone();
    tampered.node_name = "Чужой узел".to_string();
    assert!(!verify_signature(
        &tampered.public_key,
        &tampered.signing_payload(),
        &tampered.signature
    ));
    // The timestamp is signed as well (replay protection later).
    let mut replayed = info.clone();
    replayed.timestamp += 1;
    assert!(!verify_signature(
        &replayed.public_key,
        &replayed.signing_payload(),
        &replayed.signature
    ));
}

/// Cyrillic node names must be stored and returned as UTF-8 bytes, and the
/// response must declare the JSON charset so Windows PowerShell and other
/// strict clients do not decode UTF-8 as CP1252/Latin-1.
#[tokio::test]
async fn node_info_returns_cyrillic_name_as_utf8_with_charset() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut cfg = config(dir.path());
    cfg.node_name = "Домашний узел".to_string();
    let (addr, _handle) = spawn_server(cfg).await;
    let client = reqwest::Client::new();
    let response = client
        .get(format!("{addr}/api/node/info"))
        .send()
        .await
        .expect("node info request");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    assert_eq!(content_type, "application/json; charset=utf-8");
    let bytes = response.bytes().await.expect("node info body");
    assert!(
        std::str::from_utf8(&bytes).is_ok(),
        "body must be valid UTF-8"
    );
    assert!(
        bytes
            .windows("Домашний узел".len())
            .any(|window| window == "Домашний узел".as_bytes()),
        "raw body must contain the Cyrillic name in UTF-8"
    );
    let info: NodeInfoResponse = serde_json::from_slice(&bytes).expect("node info json");
    assert_eq!(info.node_name, "Домашний узел");
}

/// The identity lives in `<data_dir>/node_identity.key` and survives a restart
/// of the server on the same data directory.
#[tokio::test]
async fn node_identity_survives_restarts() {
    let dir = tempfile::tempdir().expect("server dir");
    let (first_addr, _first) = spawn_server(config(dir.path())).await;
    let client = reqwest::Client::new();
    let first = fetch_node_info(&client, &first_addr).await;

    let key_file = dir.path().join(NODE_KEY_FILE);
    assert!(key_file.exists(), "the identity key is persisted on disk");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_file)
            .expect("key metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the seed is readable by the owner only");
    }

    // A second server process on the same data dir reuses the key byte for byte.
    let (second_addr, _second) = spawn_server(config(dir.path())).await;
    let second = fetch_node_info(&client, &second_addr).await;
    assert_eq!(second.node_id, first.node_id);
    assert_eq!(second.public_key, first.public_key);
    assert_eq!(second.fingerprint, first.fingerprint);

    // A different data dir is a different node.
    let other_dir = tempfile::tempdir().expect("other server dir");
    let (other_addr, _other) = spawn_server(config(other_dir.path())).await;
    let other = fetch_node_info(&client, &other_addr).await;
    assert_ne!(other.node_id, first.node_id);

    // `--print-setup` uses the same loader, so a standalone process derives the
    // identical identity from the directory.
    let offline = NodeIdentity::load_or_create(dir.path()).expect("load identity");
    assert_eq!(offline.node_id(), first.node_id);
}

#[tokio::test]
async fn ordinary_registration_cannot_claim_a_fresh_node() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ServerConfig {
        data_dir: dir.path().to_owned(),
        bind: "127.0.0.1".into(),
        port: 0,
        require_invite: false,
        ..Default::default()
    };
    let (base, _handle, state) = spawn_server_with_state(cfg).await;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{base}/api/auth/register"))
        .json(&serde_json::json!({"username":"visitor","password":PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UPGRADE_REQUIRED);
    let response = client
        .post(format!("{base}/api/auth/register-v2"))
        .json(&serde_json::json!({
            "username": "visitor-v2",
            "password": PASSWORD,
            "recovery": {
                "version": 2,
                "auth_verifier": base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
                "wrapped_backup": base64::engine::general_purpose::STANDARD.encode([9u8; 64]),
                "confirmed": true,
            },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(state.db.find_user_by_username("visitor").unwrap().is_none());
    assert!(state
        .db
        .find_user_by_username("visitor-v2")
        .unwrap()
        .is_none());
    assert_eq!(state.db.count_users().unwrap(), 0);
    assert!(!state.db.has_server_admin().unwrap());
    assert_eq!(setup::SETUP_TOKEN_TTL_MS, 3_600_000);
}

/// Full bootstrap cycle: setup_required → claim creates the administrator →
/// setup_required is false and the same token can never be used again.
#[tokio::test]
async fn setup_claim_creates_the_admin_exactly_once() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle, state) = spawn_server_with_state(config(dir.path())).await;
    let client = reqwest::Client::new();

    let token = state
        .setup_token
        .clone()
        .expect("a fresh node issues a bootstrap token");

    let before = fetch_node_info(&client, &base).await;
    assert!(before.setup_required);

    // The link the server printed (and encoded in the QR code).
    let base_url = setup::resolve_base_url(&config(dir.path()));
    let link = setup::setup_link(&base_url, &before.node_id, &token);
    assert!(link.starts_with("svyaz-node://setup?"));
    assert!(link.contains(&format!("node_id={}", before.node_id)));
    assert!(link.contains(&token));

    let claimed: LoginResponse = client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: token.clone(),
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: Some("Владелец узла".to_string()),
            public_key: None,
            device_name: Some("setup".to_string()),
            device_id: Some("owner-device".to_string()),
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("claim request")
        .json()
        .await
        .expect("claim json");
    assert!(
        claimed.user.is_server_admin,
        "the first account is the admin"
    );
    assert_eq!(claimed.user.username, "owner");
    assert_eq!(claimed.device_id, "owner-device");

    let after = fetch_node_info(&client, &base).await;
    assert!(!after.setup_required, "the node is configured now");

    // Replaying the same token is refused — and so is revealing a second admin.
    let replay = client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: token,
            username: "intruder".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("replay request");
    assert_eq!(replay.status(), reqwest::StatusCode::GONE);

    // A garbage token cannot even reach the Argon2 path.
    let garbage = client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: "not-a-real-token".to_string(),
            username: "intruder".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("garbage claim request");
    assert_eq!(garbage.status(), reqwest::StatusCode::FORBIDDEN);

    // Even a *fresh* valid token cannot reopen a configured node: re-opening it
    // answers 409 and creates nothing.
    let unused = "fresh-token-after-setup";
    state
        .db
        .replace_setup_token(
            &messeger_server::security::sha256_hex(unused),
            messeger_shared::now_ms(),
            messeger_shared::now_ms() + 60_000,
        )
        .expect("store a token behind the API's back");
    let closed = client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: unused.to_string(),
            username: "second".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("closed claim request");
    assert_eq!(closed.status(), reqwest::StatusCode::CONFLICT);

    // The administrator owns the built-in announcements channel.
    let chats: Vec<messeger_shared::ChatDto> = client
        .get(format!("{base}/api/chats"))
        .bearer_auth(&claimed.token)
        .send()
        .await
        .expect("chats")
        .json()
        .await
        .expect("chats json");
    let announcements = chats
        .iter()
        .find(|chat| chat.is_official)
        .expect("announcements channel");
    assert_eq!(announcements.title, "Объявления узла");
    assert_eq!(
        announcements.role,
        messeger_shared::ChatMemberRole::Admin,
        "the local administrator owns the channel"
    );
}

/// `invite_only` is the production default: after setup, a stranger cannot
/// register, while a valid invite opens the door.
#[tokio::test]
async fn invite_only_rejects_strangers_and_accepts_invites() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle, state) = spawn_server_with_state(config(dir.path())).await;
    let client = reqwest::Client::new();

    let info = fetch_node_info(&client, &base).await;
    assert_eq!(info.registration_mode, "invite_only");

    let admin = claim(&client, &base, state.setup_token.clone().expect("token")).await;
    assert!(admin.user.is_server_admin);

    // No invite → 403 before any account is created.
    let blocked = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: "stranger".to_string(),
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
    assert_eq!(blocked.status(), reqwest::StatusCode::FORBIDDEN);

    // A valid invite created by the node administrator works.
    let invite: InviteCodeInfo = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: Some(1),
            ttl_hours: Some(24),
            label: Some("Гость".to_string()),
        })
        .send()
        .await
        .expect("create invite")
        .json()
        .await
        .expect("invite json");
    let joined: LoginResponse = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: "guest".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            invite_code: Some(invite.code.clone()),
            device_name: Some("test".to_string()),
            device_id: None,
        })
        .send()
        .await
        .expect("register with invite")
        .json()
        .await
        .expect("register json");
    assert!(!joined.user.is_server_admin);
    assert_eq!(joined.user.username, "guest");
}

/// The QR code of the real setup link renders to plain terminal blocks without
/// panicking (the server prints exactly this when it starts).
#[test]
fn setup_link_renders_as_terminal_qr() {
    let link = setup::setup_link(
        "http://192.0.2.10:8443",
        "svyaz1abcdefghijklmnopqrstuvwxyz",
        "0123456789abcdefghijklmnopqrstuvwxyzABCDEF",
    );
    let rendered = render_qr_terminal(&link).expect("valid setup link fits a QR code");
    assert!(rendered.lines().count() > 10);
    assert!(rendered.contains('█') || rendered.contains('▀'));
    // Every row is the same width, so the symbol stays square in a terminal.
    let widths: std::collections::HashSet<usize> =
        rendered.lines().map(|line| line.chars().count()).collect();
    assert_eq!(widths.len(), 1, "uniform row width");
}

/// The QR banner must not silently advertise a Docker/private address: without
/// `SVYAZ_PUBLIC_URL` the link is only reachable inside the local network, so a
/// hint is printed; an explicit public URL removes it and drives the link.
#[test]
fn setup_banner_warns_about_a_private_address() {
    // The field is exactly what `SVYAZ_PUBLIC_URL` fills in `from_env`; the
    // default is loopback, i.e. "not set" for our purposes.
    let private = ServerConfig {
        public_url: "http://127.0.0.1:8443".to_string(),
        bind: "10.0.0.5".to_string(),
        port: 8443,
        ..ServerConfig::default()
    };
    let base = setup::resolve_base_url(&private);
    assert_eq!(base, "http://10.0.0.5:8443");
    assert!(
        setup::banner_hint(&private, &base).is_some(),
        "a private address must produce the setup hint"
    );

    let public = ServerConfig {
        public_url: "https://chat.example.com".to_string(),
        ..private
    };
    let base = setup::resolve_base_url(&public);
    assert_eq!(base, "https://chat.example.com");
    assert!(
        setup::banner_hint(&public, &base).is_none(),
        "an explicit public URL removes the hint"
    );
    let link = setup::setup_link(&base, "svyaz1abcdefghijklmnopqrstuvwxyz", "token");
    assert!(
        link.contains("url=https%3A%2F%2Fchat.example.com"),
        "the setup link is built from SVYAZ_PUBLIC_URL: {link}"
    );
}

/// With `SVYAZ_WEB_DIR` set the node also serves the built PWA: `/` and a
/// route-looking path both answer `200` with `index.html`, while API paths are
/// never shadowed — the signed node info stays JSON and an unknown API route is
/// a real 404, not the SPA shell.
#[tokio::test]
async fn web_dir_serves_the_pwa_without_shadowing_api_routes() {
    let dir = tempfile::tempdir().expect("server dir");
    let web = tempfile::tempdir().expect("web dir");
    std::fs::write(
        web.path().join("index.html"),
        "<!doctype html><html><body>Связь</body></html>",
    )
    .expect("index.html");
    let mut config = config(dir.path());
    config.web_dir = Some(web.path().to_path_buf());
    let (base, _handle) = spawn_server(config).await;
    let client = reqwest::Client::new();

    let root = client.get(format!("{base}/")).send().await.expect("root");
    assert_eq!(root.status(), reqwest::StatusCode::OK);
    assert_eq!(root.headers()[reqwest::header::CONTENT_TYPE], "text/html");
    assert!(root.text().await.expect("root body").contains("Связь"));

    // A client-side route is the SPA router's job, so the shell is returned.
    let spa = client
        .get(format!("{base}/chats/42"))
        .send()
        .await
        .expect("spa route");
    assert_eq!(spa.status(), reqwest::StatusCode::OK);
    assert!(spa.text().await.expect("spa body").contains("Связь"));

    // The API stays the API: node info is still signed JSON.
    let info = fetch_node_info(&client, &base).await;
    assert!(info.setup_required);
    assert!(verify_signature(
        &info.public_key,
        &info.signing_payload(),
        &info.signature
    ));

    // An unknown `/api` path is a real 404 — never the PWA shell, which would
    // turn a typo into a 200 and confuse every client error path.
    let missing = client
        .get(format!("{base}/api/does-not-exist"))
        .send()
        .await
        .expect("missing api route");
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    let body = missing.text().await.expect("missing body");
    assert!(
        !body.contains("Связь"),
        "unknown API route must not return the SPA shell: {body}"
    );
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

async fn spawn_server(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let (base, handle, _state) = spawn_server_with_state(config).await;
    (base, handle)
}

async fn spawn_server_with_state(
    config: ServerConfig,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    std::sync::Arc<messeger_server::AppState>,
) {
    let (addr, handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");
    (format!("http://{addr}"), handle, state)
}

async fn claim(client: &reqwest::Client, base: &str, token: String) -> LoginResponse {
    client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: token,
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: Some("setup".to_string()),
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("claim request")
        .json()
        .await
        .expect("claim json")
}
