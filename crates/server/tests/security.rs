//! Stage 6B account hardening: password auth, rate limiting, invites,
//! per-session revocation and server-issued TURN credentials.
//!
//! Every test drives the real axum router and, where relevant, a real WebSocket,
//! so these assert the same paths the clients use in production.

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    ClientEvent, CreateInviteRequest, IceConfigResponse, InviteCodeInfo, LoginRequest,
    LoginResponse, RegisterRequest, ServerEvent, SessionInfo,
};
use reqwest::StatusCode;
use sha1::Sha1;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "password-123";
const NEW_PASSWORD: &str = "new-password-456";

fn register_body(username: &str, password: &str, public_key: Option<&str>) -> RegisterRequest {
    RegisterRequest {
        accepted_legal_version: None,
        identity_pubkey: None,
        identity_bind_timestamp: None,
        identity_bind_signature: None,
        username: username.to_string(),
        password: password.to_string(),
        display_name: None,
        public_key: public_key.map(str::to_string),
        invite_code: None,
        device_name: Some("test-device".to_string()),
        device_id: None,
    }
}

async fn register_response(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
    public_key: Option<&str>,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/auth/register"))
        .json(&register_body(username, password, public_key))
        .send()
        .await
        .expect("register request")
}

async fn register_ok(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
) -> LoginResponse {
    let resp = register_response(client, base, username, password, None).await;
    assert!(
        resp.status().is_success(),
        "register {username}: {}",
        resp.status()
    );
    resp.json().await.expect("register json")
}

async fn login_response(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
    public_key: Option<&str>,
    device_name: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: password.to_string(),
            public_key: public_key.map(str::to_string),
            device_name: Some(device_name.to_string()),
            device_id: None,
            no_device: false,
        })
        .send()
        .await
        .expect("login request")
}

async fn login_ok(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
    device_name: &str,
) -> LoginResponse {
    let resp = login_response(client, base, username, password, None, device_name).await;
    assert!(
        resp.status().is_success(),
        "login {username}: {}",
        resp.status()
    );
    resp.json().await.expect("login json")
}

async fn list_sessions(client: &reqwest::Client, base: &str, token: &str) -> Vec<SessionInfo> {
    let resp = client
        .get(format!("{base}/api/auth/sessions"))
        .bearer_auth(token)
        .send()
        .await
        .expect("sessions request");
    assert!(resp.status().is_success(), "sessions: {}", resp.status());
    resp.json().await.expect("sessions json")
}

#[path = "common/ws.rs"]
mod ws;

async fn connect_ws(base: &str, token: &str) -> Ws {
    ws::connect(base, token, false).await
}

#[tokio::test]
async fn ws_requires_valid_first_frame_before_ready() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let login = register_ok(&reqwest::Client::new(), &base, "alice", PASSWORD).await;
    let mut valid = connect_ws(&base, &login.token).await;
    expect_ready(&mut valid).await;
    let old = connect_async(format!("ws://{addr}/ws?token=legacy")).await;
    assert!(
        matches!(old, Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status() == 401)
    );
    let mut invalid = connect_ws(&base, "invalid").await;
    let (mut idle, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    for socket in [&mut invalid, &mut idle] {
        let frame = tokio::time::timeout(Duration::from_secs(8), socket.next())
            .await
            .unwrap();
        assert!(matches!(frame, Some(Ok(Message::Close(_)))));
    }
}

async fn expect_ready(socket: &mut Ws) {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("timed out waiting for Ready")
            .expect("ws stream closed")
            .expect("ws frame error");
        if let Message::Text(text) = frame {
            if let ServerEvent::Ready { .. } = serde_json::from_str(text.as_str()).unwrap() {
                return;
            }
        }
    }
}

/// Wait for `SessionRevoked`, tolerating unrelated presence/typing events.
async fn expect_session_revoked(socket: &mut Ws) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for SessionRevoked");
        let frame = tokio::time::timeout(left, socket.next())
            .await
            .expect("timed out waiting for SessionRevoked")
            .expect("ws closed before SessionRevoked")
            .expect("ws frame error");
        if let Message::Text(text) = frame {
            if let ServerEvent::SessionRevoked { reason } =
                serde_json::from_str(text.as_str()).expect("server event json")
            {
                return reason;
            }
        }
    }
}

#[tokio::test]
async fn register_stores_argon2id_and_rejects_wrong_password() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp = register_response(&client, &base, "alice", PASSWORD, Some("alice-key-1")).await;
    assert!(resp.status().is_success(), "register: {}", resp.status());
    let created: LoginResponse = resp.json().await.expect("register json");
    assert!(
        created.user.is_server_admin,
        "first user is the server admin"
    );
    assert_eq!(created.user.username, "alice");

    // The database must contain a real PHC hash, never the plaintext password.
    let conn = rusqlite::Connection::open(dir.path().join("server.db")).expect("open db");
    let (hash, public_key): (String, Option<String>) = conn
        .query_row(
            "SELECT password_hash, public_key FROM users WHERE username = 'alice'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("stored row");
    assert!(hash.starts_with("$argon2id$"), "hash={hash}");
    assert!(!hash.contains(PASSWORD));
    assert_eq!(public_key.as_deref(), Some("alice-key-1"));

    // Wrong password: generic 401 and the stored key must not be overwritten.
    let bad = login_response(
        &client,
        &base,
        "alice",
        "definitely-wrong",
        Some("attacker-key"),
        "attacker",
    )
    .await;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    let body: messeger_shared::ApiErrorBody = bad.json().await.expect("error json");
    assert_eq!(
        body.message,
        if messeger_server::setup::language_is_russian() {
            "Неверный логин или пароль"
        } else {
            "Invalid username or password"
        }
    );
    let after: Option<String> = conn
        .query_row(
            "SELECT public_key FROM users WHERE username = 'alice'",
            [],
            |r| r.get(0),
        )
        .expect("key row");
    assert_eq!(after.as_deref(), Some("alice-key-1"));

    // Unknown user gets exactly the same answer.
    let unknown = login_response(&client, &base, "nobody", PASSWORD, None, "x").await;
    assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);

    // Correct password logs in.
    let ok = login_ok(&client, &base, "alice", PASSWORD, "second-device").await;
    assert_eq!(ok.user.id, created.user.id);

    // Duplicate nickname is a conflict.
    let duplicate = register_response(&client, &base, "alice", PASSWORD, None).await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn legacy_passwordless_account_returns_403() {
    let dir = tempfile::tempdir().expect("server dir");
    {
        let db = messeger_server::db::Db::open(dir.path().join("server.db")).expect("db");
        db.get_or_create_user("legacy").expect("legacy user");
    }
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp = login_response(&client, &base, "legacy", PASSWORD, None, "old").await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: messeger_shared::ApiErrorBody = resp.json().await.expect("error json");
    assert_eq!(body.code, "legacy_password_unset");
}

#[tokio::test]
async fn auth_rate_limit_returns_429_with_retry_after() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    register_ok(&client, &base, "bob", PASSWORD).await;
    // Stage 10 ladder: four typos are ordinary failures, the fifth trips the
    // 60-second cooldown.
    for attempt in 1..=4 {
        let resp = login_response(&client, &base, "bob", "wrong-password", None, "dev").await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} should be a normal failure"
        );
    }
    let limited = login_response(&client, &base, "bob", "wrong-password", None, "dev").await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry = limited
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After header")
        .to_str()
        .expect("ascii")
        .to_string();
    assert!(retry.parse::<u64>().unwrap() >= 1);
}

#[tokio::test]
async fn invite_mode_rejects_bad_codes_and_consumes_valid_ones() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.require_invite = true;
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // The very first account may be created without an invite and becomes admin.
    let admin = register_ok(&client, &base, "admin", PASSWORD).await;
    assert!(admin.user.is_server_admin);

    // Missing code is rejected for everyone after the first user.
    let missing = register_response(&client, &base, "bob", PASSWORD, None).await;
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);

    // Admin creates a single-use invite.
    let resp = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: Some(1),
            ttl_hours: Some(24),
            label: None,
        })
        .send()
        .await
        .expect("create invite");
    assert!(
        resp.status().is_success(),
        "create invite: {}",
        resp.status()
    );
    let invite: InviteCodeInfo = resp.json().await.expect("invite json");
    assert_eq!(invite.uses, 0);
    assert_eq!(invite.max_uses, 1);

    // Unknown code is rejected.
    let mut bad_body = register_body("bob", PASSWORD, None);
    bad_body.invite_code = Some("NOPE1234".to_string());
    let bad = client
        .post(format!("{base}/api/auth/register"))
        .json(&bad_body)
        .send()
        .await
        .expect("bad register");
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);

    // Expired code is rejected. Insert one directly (the API cannot make past TTLs).
    let now = messeger_shared::now_ms();
    {
        let conn = rusqlite::Connection::open(dir.path().join("server.db")).expect("open db");
        conn.execute(
            "INSERT INTO invite_codes (code, created_by, max_uses, uses, expires_at, created_at)
             VALUES ('EXPIRED1', 'admin', 1, 0, ?1, ?2)",
            rusqlite::params![now - 60_000, now - 120_000],
        )
        .expect("insert expired invite");
    }
    let mut expired_body = register_body("bob", PASSWORD, None);
    expired_body.invite_code = Some("EXPIRED1".to_string());
    let expired = client
        .post(format!("{base}/api/auth/register"))
        .json(&expired_body)
        .send()
        .await
        .expect("expired register");
    assert_eq!(expired.status(), StatusCode::FORBIDDEN);

    // Valid code registers the user and increments `uses`.
    let mut good_body = register_body("bob", PASSWORD, Some("bob-key"));
    good_body.invite_code = Some(invite.code.clone());
    let good = client
        .post(format!("{base}/api/auth/register"))
        .json(&good_body)
        .send()
        .await
        .expect("good register");
    assert!(
        good.status().is_success(),
        "good register: {}",
        good.status()
    );
    let bob: LoginResponse = good.json().await.expect("bob json");
    assert_eq!(bob.user.username, "bob");
    assert!(!bob.user.is_server_admin);

    let invites_resp = client
        .get(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("list invites");
    assert!(invites_resp.status().is_success());
    let invites: Vec<InviteCodeInfo> = invites_resp.json().await.expect("invites json");
    let used = invites
        .iter()
        .find(|i| i.code == invite.code)
        .expect("invite present");
    assert_eq!(used.uses, 1);

    // The same (now exhausted) code cannot be reused.
    let mut reuse_body = register_body("charlie", PASSWORD, None);
    reuse_body.invite_code = Some(invite.code.clone());
    let reuse = client
        .post(format!("{base}/api/auth/register"))
        .json(&reuse_body)
        .send()
        .await
        .expect("reuse register");
    assert_eq!(reuse.status(), StatusCode::FORBIDDEN);

    // Non-admins cannot manage invites.
    let forbidden = client
        .get(format!("{base}/api/admin/invites"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("non-admin list");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let forbidden_create = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&bob.token)
        .json(&CreateInviteRequest {
            max_uses: None,
            ttl_hours: None,
            label: None,
        })
        .send()
        .await
        .expect("non-admin create");
    assert_eq!(forbidden_create.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn revoking_a_session_closes_its_websocket_and_invalidates_the_token() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let first = register_ok(&client, &base, "alice", PASSWORD).await;
    let second = login_ok(&client, &base, "alice", PASSWORD, "laptop").await;

    let sessions = list_sessions(&client, &base, &first.token).await;
    assert_eq!(sessions.len(), 2);
    let current = sessions
        .iter()
        .find(|s| s.is_current)
        .expect("current session");
    let other = sessions
        .iter()
        .find(|s| !s.is_current)
        .expect("second session");
    assert!(current.id != other.id);

    let mut socket = connect_ws(&base, &second.token).await;
    expect_ready(&mut socket).await;

    let revoke = client
        .delete(format!("{base}/api/auth/sessions/{}", other.id))
        .bearer_auth(&first.token)
        .send()
        .await
        .expect("revoke request");
    assert!(revoke.status().is_success());

    let reason = expect_session_revoked(&mut socket).await;
    assert_eq!(reason, "session_revoked");

    // The revoked token is dead for HTTP too.
    let me = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&second.token)
        .send()
        .await
        .expect("me request");
    assert_eq!(me.status(), StatusCode::UNAUTHORIZED);

    let remaining = list_sessions(&client, &base, &first.token).await;
    assert_eq!(remaining.len(), 1);

    // The current session still works.
    let me = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&first.token)
        .send()
        .await
        .expect("me request");
    assert!(me.status().is_success());
}

#[tokio::test]
async fn changing_password_ends_other_sessions_immediately() {
    let dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let first = register_ok(&client, &base, "alice", PASSWORD).await;
    let second = login_ok(&client, &base, "alice", PASSWORD, "phone").await;
    let mut socket = connect_ws(&base, &second.token).await;
    expect_ready(&mut socket).await;

    let resp = client
        .post(format!("{base}/api/auth/change-password"))
        .bearer_auth(&first.token)
        .json(&messeger_shared::ChangePasswordRequest {
            current_password: PASSWORD.to_string(),
            new_password: NEW_PASSWORD.to_string(),
            revoke_other_sessions: true,
        })
        .send()
        .await
        .expect("change password");
    assert!(
        resp.status().is_success(),
        "change password: {}",
        resp.status()
    );

    let reason = expect_session_revoked(&mut socket).await;
    assert_eq!(reason, "password_changed");

    let dead = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&second.token)
        .send()
        .await
        .expect("me request");
    assert_eq!(dead.status(), StatusCode::UNAUTHORIZED);

    // Old password no longer works, the new one does.
    let old = login_response(&client, &base, "alice", PASSWORD, None, "x").await;
    assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
    let new = login_response(&client, &base, "alice", NEW_PASSWORD, None, "x").await;
    assert!(
        new.status().is_success(),
        "new password login: {}",
        new.status()
    );
}

#[tokio::test]
async fn ice_config_returns_verifiable_turn_credentials() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.stun_urls = vec!["stun:stun.example.org:3578".to_string()];
    config.turn_urls = vec!["turn:turn.example.org:3578?transport=udp".to_string()];
    config.turn_secret = Some("test-turn-secret".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let alice = register_ok(&client, &base, "alice", PASSWORD).await;

    let resp = client
        .get(format!("{base}/api/calls/ice-config"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("ice config");
    assert!(resp.status().is_success(), "ice config: {}", resp.status());
    let body: IceConfigResponse = resp.json().await.expect("ice json");
    assert!(body.turn_enabled);
    assert_eq!(body.ttl_seconds, 3600);
    assert_eq!(body.ice_servers.len(), 2);
    assert_eq!(
        body.ice_servers[0].urls,
        vec!["stun:stun.example.org:3578".to_string()]
    );

    let turn = &body.ice_servers[1];
    assert_eq!(
        turn.urls,
        vec!["turn:turn.example.org:3578?transport=udp".to_string()]
    );
    let username = turn.username.as_deref().expect("turn username");
    let credential = turn.credential.as_deref().expect("turn credential");
    let (expiry, user_id) = username.split_once(':').expect("expiry:user_id shape");
    let expiry: i64 = expiry.parse().expect("unix expiry");
    assert_eq!(user_id, alice.user.id);
    let now_secs = messeger_shared::now_ms() / 1000;
    assert!(
        expiry > now_secs && expiry <= now_secs + 3600,
        "expiry {expiry} should be within the next hour"
    );

    // Independent HMAC-SHA1 calculation, exactly like coturn's use-auth-secret.
    type HmacSha1 = Hmac<Sha1>;
    let mut mac = HmacSha1::new_from_slice(b"test-turn-secret").expect("hmac key");
    mac.update(username.as_bytes());
    let expected = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    assert_eq!(credential, expected);

    // The endpoint is authenticated.
    let anon = client
        .get(format!("{base}/api/calls/ice-config"))
        .send()
        .await
        .expect("anon request");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn server_info_reports_invite_and_turn_flags() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.require_invite = true;
    config.turn_urls = vec!["turn:turn.example.org:3578".to_string()];
    config.turn_username = Some("static-user".to_string());
    config.turn_password = Some("static-pass".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("{base}/api/server-info"))
        .send()
        .await
        .expect("server info");
    assert!(resp.status().is_success());
    let info: messeger_shared::ServerInfoResponse = resp.json().await.expect("info json");
    // Empty database: the first account may still register without a code.
    assert!(!info.invite_required);
    assert!(info.turn_configured);

    register_ok(&client, &base, "admin", PASSWORD).await;
    let resp = client
        .get(format!("{base}/api/server-info"))
        .send()
        .await
        .expect("server info");
    let info: messeger_shared::ServerInfoResponse = resp.json().await.expect("info json");
    assert!(info.invite_required);
}

#[tokio::test]
async fn static_turn_credentials_are_shared_and_ws_ready_marks_user() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.turn_urls = vec!["turns:turn.example.org:5349".to_string()];
    config.turn_username = Some("static-user".to_string());
    config.turn_password = Some("static-pass".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let user = register_ok(&client, &base, "alice", PASSWORD).await;
    let resp = client
        .get(format!("{base}/api/calls/ice-config"))
        .bearer_auth(&user.token)
        .send()
        .await
        .expect("ice config");
    let body: IceConfigResponse = resp.json().await.expect("ice json");
    let turn = &body.ice_servers[0];
    assert_eq!(turn.username.as_deref(), Some("static-user"));
    assert_eq!(turn.credential.as_deref(), Some("static-pass"));

    // And the WS carries the admin flag inside Ready.
    let mut socket = connect_ws(&base, &user.token).await;
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("ready timeout")
            .expect("closed")
            .expect("frame");
        if let Message::Text(text) = frame {
            if let ServerEvent::Ready { user, .. } = serde_json::from_str(text.as_str()).unwrap() {
                assert!(user.is_server_admin);
                break;
            }
        }
    }
    // Keep the ping path covered so the socket is exercised end-to-end.
    socket
        .send(Message::Text(
            serde_json::to_string(&ClientEvent::Ping).unwrap(),
        ))
        .await
        .expect("ping send");
}
