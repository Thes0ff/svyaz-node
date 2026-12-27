//! Stage 10: account security hardening.
//!
//! Everything here drives the real axum router. The suite covers the production
//! hang regression (a `Db` self-deadlock plus a login burst), the progressive
//! brute-force cooldown and proxy-header trust, the full TOTP/backup-code cycle,
//! both password-recovery modes, security headers and the fileless TestFlight
//! release registration.

use axum::body::Body;
use axum::extract::ConnectInfo;
use base64::Engine as _;
use messeger_server::api::default_test_config;
use messeger_server::security;
use messeger_server::spawn_test_server;
use messeger_shared::{
    AdminRecoveryCodeResponse, ApiErrorBody, ChatDto, CreateChatRequest, CreateInviteRequest,
    IdentityBackupDto, IdentityBackupRequest, LoginRequest, LoginResponse, MessageDto,
    RebindDeviceRequest, RecoverWithAdminCodeRequest, RecoverWithKeyRequest, RecoveryKeyInfo,
    RecoveryMode, RecoveryModeRequest, RecoveryResult, RegisterRequest, ReleaseInfo,
    SecurityStatus, SendTextRequest, SetRecoveryKeyRequest, TotpEnableResponse, TotpSetupResponse,
    UserDto,
};

#[path = "common/e2e.rs"]
mod e2e;
use reqwest::multipart::Form;
use reqwest::StatusCode;
use std::net::SocketAddr;
use std::time::Duration;
use tower::ServiceExt;

const PASSWORD: &str = "password-123";
const NEW_PASSWORD: &str = "password-456";

async fn start(config: messeger_server::ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let (addr, handle) = spawn_test_server(config).await.expect("spawn server");
    (format!("http://{addr}"), handle)
}

fn register_body(username: &str, password: &str, device_id: Option<&str>) -> RegisterRequest {
    RegisterRequest {
        accepted_legal_version: None,
        identity_pubkey: None,
        identity_bind_timestamp: None,
        identity_bind_signature: None,
        username: username.to_string(),
        password: password.to_string(),
        display_name: None,
        public_key: None,
        invite_code: None,
        device_name: Some(format!("{username}-device")),
        device_id: device_id.map(str::to_string),
    }
}

async fn register(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&register_body(username, PASSWORD, None))
        .send()
        .await
        .expect("register request");
    assert!(
        resp.status().is_success(),
        "register {username}: {}",
        resp.status()
    );
    resp.json().await.expect("register json")
}

async fn login_raw(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
    extra: Option<(&str, &str)>,
) -> reqwest::Response {
    let mut req = client
        .post(format!("{base}/api/auth/login"))
        .header("Accept-Language", "ru")
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: password.to_string(),
            public_key: None,
            device_name: Some("test-device".to_string()),
            device_id: None,
            no_device: false,
        });
    if let Some((name, value)) = extra {
        req = req.header(name, value);
    }
    req.send().await.expect("login request")
}

/// One health probe that must answer within a couple of seconds. This is the
/// exact signal the production outage was missing.
async fn assert_healthy(client: &reqwest::Client, base: &str) {
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        client.get(format!("{base}/api/health")).send(),
    )
    .await
    .expect("health timed out: the relay is frozen")
    .expect("health request");
    assert!(resp.status().is_success(), "health: {}", resp.status());
}

async fn enable_totp(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    password: &str,
) -> (String, Vec<String>) {
    let resp = client
        .post(format!("{base}/api/security/2fa/setup"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "current_password": password }))
        .send()
        .await
        .expect("2fa setup");
    assert!(resp.status().is_success(), "2fa setup: {}", resp.status());
    let setup: TotpSetupResponse = resp.json().await.expect("setup json");
    assert!(setup.otpauth_url.starts_with("otpauth://totp/"));
    assert!(setup
        .otpauth_url
        .contains("issuer=%D0%A1%D0%B2%D1%8F%D0%B7%D1%8C"));
    assert!(setup
        .otpauth_url
        .contains("algorithm=SHA1&digits=6&period=30"));

    let raw = security::base32_decode(&setup.secret_base32).expect("base32 secret");
    let code = security::totp_code(&raw, messeger_shared::now_ms());
    // This is what an authenticator app does: Base32 → bytes → HMAC-SHA1.
    assert!(security::verify_totp(&raw, &code, messeger_shared::now_ms()).is_some());
    let resp = client
        .post(format!("{base}/api/security/2fa/enable"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("2fa enable");
    let status = resp.status();
    let text = resp.text().await.expect("enable body");
    assert!(status.is_success(), "2fa enable: {status} {text}");
    let enabled: TotpEnableResponse = serde_json::from_str(&text).expect("enable json");
    assert_eq!(enabled.backup_codes.len(), 8);
    for code in &enabled.backup_codes {
        assert_eq!(code.len(), 9, "backup code shape XXXX-XXXX: {code}");
        assert_eq!(code.chars().filter(|c| *c == '-').count(), 1);
    }
    (code, enabled.backup_codes)
}

async fn start_challenge(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    password: &str,
) -> String {
    let resp = login_raw(client, base, username, password, None).await;
    assert!(resp.status().is_success(), "login: {}", resp.status());
    let body: serde_json::Value = resp.json().await.expect("login json");
    assert_eq!(body["requires_2fa"], serde_json::json!(true));
    body["challenge_token"]
        .as_str()
        .expect("challenge token")
        .to_string()
}

async fn submit_code(
    client: &reqwest::Client,
    base: &str,
    challenge: &str,
    code: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/auth/login/2fa"))
        .header("Accept-Language", "ru")
        .json(&serde_json::json!({ "challenge_token": challenge, "code": code }))
        .send()
        .await
        .expect("2fa submit")
}

#[tokio::test]
async fn profile_update_and_login_burst_never_freeze_the_relay() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    // Sweep every second so the GC path is alive during the burst too.
    config.gc_interval_secs = 1;
    let (base, _handle) = start(config).await;
    let client = reqwest::Client::new();
    let alice = register(&client, &base, "alice").await;

    // The production hang: `update_user_profile` re-locked the global SQLite
    // mutex while holding it. With a single Tokio worker the whole process then
    // stopped answering, including /api/health.
    let resp = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .patch(format!("{base}/api/users/me/profile"))
            .bearer_auth(&alice.token)
            .json(&serde_json::json!({
                "display_name": "Алиса",
                "bio": "проверка дедлока",
                "read_receipts_enabled": true,
            }))
            .send(),
    )
    .await
    .expect("profile update deadlocked")
    .expect("profile update");
    assert!(resp.status().is_success(), "profile: {}", resp.status());
    let updated: UserDto = resp.json().await.expect("user json");
    assert_eq!(updated.display_name, "Алиса");
    assert_eq!(updated.bio.as_deref(), Some("проверка дедлока"));

    // Argon2 must stay on the blocking pool behind the semaphore: a burst of
    // concurrent verifications may be slow, but health must answer throughout.
    let mut burst = Vec::new();
    for _ in 0..12 {
        let client = client.clone();
        let base = base.clone();
        burst.push(tokio::spawn(async move {
            login_raw(&client, &base, "alice", "wrong-password", None)
                .await
                .status()
        }));
    }
    assert_healthy(&client, &base).await;
    for task in burst {
        let status = task.await.expect("login task");
        assert!(
            status == StatusCode::UNAUTHORIZED || status == StatusCode::TOO_MANY_REQUESTS,
            "unexpected burst status {status}"
        );
    }
    assert_healthy(&client, &base).await;

    // The relay stays usable after the burst.
    let me = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("me");
    assert!(me.status().is_success());
}

#[tokio::test]
async fn password_cooldown_is_progressive_and_answers_429_with_retry_after() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();
    register(&client, &base, "alice").await;

    for attempt in 1..=4 {
        let resp = login_raw(&client, &base, "alice", "wrong-password", None).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "typo {attempt} must be a normal failure"
        );
    }
    // The fifth failure trips the 60 s rung.
    let limited = login_raw(&client, &base, "alice", "wrong-password", None).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = limited
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After")
        .to_str()
        .expect("ascii")
        .parse()
        .expect("seconds");
    assert!((1..=60).contains(&retry), "retry after {retry}");
    let body: ApiErrorBody = limited.json().await.expect("limit json");
    assert_eq!(body.code, "rate_limited");
    assert!(
        body.message
            .starts_with("Слишком много попыток. Повторите через"),
        "{}",
        body.message
    );

    // Even the correct password is blocked while cooling down.
    let correct = login_raw(&client, &base, "alice", PASSWORD, None).await;
    assert_eq!(correct.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn proxy_header_only_creates_its_own_bucket_from_a_trusted_peer() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    // Tests connect over loopback (the nginx case), so X-Real-IP is honoured.
    let proxied = Some(("x-real-ip", "198.51.100.7"));
    for i in 0..4 {
        let resp = login_raw(&client, &base, &format!("ghost{i}"), "wrong", proxied).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    let limited = login_raw(&client, &base, "ghost4", "wrong", proxied).await;
    assert_eq!(
        limited.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "five failures from one proxied address must lock that address"
    );

    // A direct request is a different bucket and is not collateral damage.
    let direct = login_raw(&client, &base, "ghost5", "wrong", None).await;
    assert_eq!(direct.status(), StatusCode::UNAUTHORIZED);

    // A forged header value is parsed strictly; junk falls back to the peer.
    let junk = login_raw(
        &client,
        &base,
        "ghost6",
        "wrong",
        Some(("x-real-ip", "not-an-ip")),
    )
    .await;
    assert_eq!(junk.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn totp_lifecycle_backup_codes_anti_replay_and_admin_reset() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    assert!(alice.user.is_server_admin);
    let bob = register(&client, &base, "bob").await;

    let status: SecurityStatus = client
        .get(format!("{base}/api/security/status"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("status json");
    assert!(!status.totp_enabled);
    assert_eq!(status.backup_mode, RecoveryMode::Server);

    // Sensitive management calls need the current password.
    let wrong = client
        .post(format!("{base}/api/security/2fa/setup"))
        .bearer_auth(&bob.token)
        .json(&serde_json::json!({ "current_password": "wrong-password" }))
        .send()
        .await
        .expect("setup wrong password");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    let (enrollment_code, backup_codes) = enable_totp(&client, &base, &bob.token, PASSWORD).await;

    let status: SecurityStatus = client
        .get(format!("{base}/api/security/status"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("status json");
    assert!(status.totp_enabled);
    assert_eq!(status.backup_codes_left, 8);

    // Login now answers with a challenge instead of a session.
    let challenge = start_challenge(&client, &base, "bob", PASSWORD).await;
    // Anti-replay: the code used to finish enrollment is already spent.
    let replay = submit_code(&client, &base, &challenge, &enrollment_code).await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let body: ApiErrorBody = replay.json().await.expect("replay json");
    assert!(
        body.message.contains("уже был использован"),
        "{}",
        body.message
    );

    // A one-time backup code logs in exactly once.
    let challenge = start_challenge(&client, &base, "bob", PASSWORD).await;
    let via_backup = submit_code(&client, &base, &challenge, &backup_codes[0]).await;
    assert!(
        via_backup.status().is_success(),
        "backup login: {}",
        via_backup.status()
    );
    let session: LoginResponse = via_backup.json().await.expect("session json");
    assert_eq!(session.user.username, "bob");

    let challenge = start_challenge(&client, &base, "bob", PASSWORD).await;
    let reused = submit_code(&client, &base, &challenge, &backup_codes[0]).await;
    assert_eq!(reused.status(), StatusCode::UNAUTHORIZED);

    // Five bad codes in total (the earlier replay attempt already counted as
    // one) trip the stricter 15-minute rung and drop the challenge. Three more
    // 401s then the fourth answer is 429.
    let challenge = start_challenge(&client, &base, "bob", PASSWORD).await;
    for attempt in 1..=3 {
        let resp = submit_code(&client, &base, &challenge, "000000").await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "bad code {attempt}"
        );
    }
    let limited = submit_code(&client, &base, &challenge, "000000").await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = limited
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .expect("Retry-After")
        .to_str()
        .expect("ascii")
        .parse()
        .expect("seconds");
    assert!(retry >= 60, "2FA cooldown should be strict, got {retry}");
    // While cooling down every attempt is rejected.
    let gone = submit_code(&client, &base, &challenge, "000000").await;
    assert_eq!(gone.status(), StatusCode::TOO_MANY_REQUESTS);

    // Disabling 2FA needs the password and restores plain login.
    let wrong = client
        .post(format!("{base}/api/security/2fa/disable"))
        .bearer_auth(&bob.token)
        .json(&serde_json::json!({ "current_password": "wrong-password" }))
        .send()
        .await
        .expect("disable wrong password");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let disabled = client
        .post(format!("{base}/api/security/2fa/disable"))
        .bearer_auth(&bob.token)
        .json(&serde_json::json!({ "current_password": PASSWORD }))
        .send()
        .await
        .expect("disable");
    assert!(
        disabled.status().is_success(),
        "disable: {}",
        disabled.status()
    );
    let plain = login_raw(&client, &base, "bob", PASSWORD, None).await;
    assert!(
        plain.status().is_success(),
        "plain login: {}",
        plain.status()
    );

    // The administrator can reset a lost second factor.
    enable_totp(&client, &base, &bob.token, PASSWORD).await;
    let reset = client
        .delete(format!("{base}/api/admin/users/{}/2fa", bob.user.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("admin reset");
    assert!(reset.status().is_success(), "reset: {}", reset.status());
    let after_reset = login_raw(&client, &base, "bob", PASSWORD, None).await;
    assert!(after_reset.status().is_success());

    // Non-admins cannot reset anybody.
    let forbidden = client
        .delete(format!("{base}/api/admin/users/{}/2fa", alice.user.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("non-admin reset");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn five_wrong_second_factor_codes_delete_the_challenge() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let erin = register(&client, &base, "erin").await;
    enable_totp(&client, &base, &erin.token, PASSWORD).await;
    let challenge = start_challenge(&client, &base, "erin", PASSWORD).await;
    for attempt in 1..=4 {
        let resp = submit_code(&client, &base, &challenge, "000000").await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "attempt {attempt}");
    }
    assert_eq!(
        submit_code(&client, &base, &challenge, "000000")
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // A stolen challenge cannot be ground down later: five wrong answers drop it.
    let conn = rusqlite::Connection::open(dir.path().join("server.db")).expect("open db");
    let left: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM auth_challenges WHERE user_id = ?1",
            [&erin.user.id],
            |r| r.get(0),
        )
        .expect("challenge count");
    assert_eq!(left, 0, "the burned challenge must be deleted");
}

#[tokio::test]
async fn admin_recovery_code_restores_history_capable_identity_in_normal_mode() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let admin = register(&client, &base, "admin").await;
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&register_body("bob", PASSWORD, Some("bob-original-device")))
        .send()
        .await
        .expect("bob register");
    assert!(resp.status().is_success());
    let bob: LoginResponse = resp.json().await.expect("bob json");

    // The first device escrows its identity (normal mode is the default).
    let identity_secret = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let stored = client
        .put(format!("{base}/api/account/identity-backup"))
        .bearer_auth(&bob.token)
        .json(&IdentityBackupRequest {
            device_id: "bob-original-device".to_string(),
            identity_secret: identity_secret.clone(),
        })
        .send()
        .await
        .expect("identity backup");
    assert!(stored.status().is_success(), "escrow: {}", stored.status());

    // A later device must never overwrite the oldest identity.
    let again = client
        .put(format!("{base}/api/account/identity-backup"))
        .bearer_auth(&bob.token)
        .json(&IdentityBackupRequest {
            device_id: "newer-device".to_string(),
            identity_secret: identity_secret.clone(),
        })
        .send()
        .await
        .expect("second escrow");
    assert!(again.status().is_success());
    let again_body: serde_json::Value = again.json().await.expect("escrow json");
    assert_eq!(again_body["existing"], serde_json::json!(true));

    // The administrator issues a one-time reset code.
    let issued = client
        .post(format!(
            "{base}/api/admin/users/{}/recovery-code",
            bob.user.id
        ))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("issue recovery code");
    assert!(issued.status().is_success(), "issue: {}", issued.status());
    let recovery: AdminRecoveryCodeResponse = issued.json().await.expect("code json");
    assert_eq!(recovery.code.len(), 19, "XXXX-XXXX-XXXX-XXXX");

    // A clean installation recovers and gets the escrowed identity back.
    let recovered = client
        .post(format!("{base}/api/auth/recover/admin"))
        .json(&RecoverWithAdminCodeRequest {
            username: "bob".to_string(),
            code: recovery.code.clone(),
            new_password: NEW_PASSWORD.to_string(),
            device_id: Some("clean-device".to_string()),
            device_name: Some("Чистое устройство".to_string()),
            public_key: None,
        })
        .send()
        .await
        .expect("recover");
    assert!(
        recovered.status().is_success(),
        "recover: {}",
        recovered.status()
    );
    let result: RecoveryResult = recovered.json().await.expect("recovery json");
    assert!(!result.strict);
    assert!(result.server_backup_available);
    let backup = result.identity_backup.expect("escrow returned");
    assert_eq!(backup.device_id, "bob-original-device");
    assert_eq!(backup.identity_secret, identity_secret);

    // Every old session is gone, the fresh one works.
    let dead = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("old session");
    assert_eq!(dead.status(), StatusCode::UNAUTHORIZED);
    let alive = client
        .get(format!("{base}/api/me"))
        .bearer_auth(&result.session.token)
        .send()
        .await
        .expect("new session");
    assert!(alive.status().is_success());

    // The one-time code was consumed.
    let replay = client
        .post(format!("{base}/api/auth/recover/admin"))
        .json(&RecoverWithAdminCodeRequest {
            username: "bob".to_string(),
            code: recovery.code,
            new_password: "another-password-9".to_string(),
            device_id: None,
            device_name: None,
            public_key: None,
        })
        .send()
        .await
        .expect("replay recovery");
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // The session can adopt the restored device identity.
    let public_key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    let rebound = client
        .post(format!("{base}/api/auth/rebind-device"))
        .bearer_auth(&result.session.token)
        .json(&RebindDeviceRequest {
            device_id: backup.device_id,
            device_name: "Старое устройство".to_string(),
            public_key,
        })
        .send()
        .await
        .expect("rebind");
    assert!(
        rebound.status().is_success(),
        "rebind: {}",
        rebound.status()
    );

    let devices: Vec<messeger_shared::ChatMemberDevice> = client
        .get(format!("{base}/api/auth/devices"))
        .bearer_auth(&result.session.token)
        .send()
        .await
        .expect("devices")
        .json()
        .await
        .expect("devices json");
    assert!(
        devices.iter().any(|d| d.device_id == "bob-original-device"),
        "restored device is active: {devices:?}"
    );
}

#[tokio::test]
async fn strict_mode_requires_the_personal_key_and_hides_the_server_copy() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let admin = register(&client, &base, "admin").await;
    let carol = register(&client, &base, "carol").await;

    let verifier = "recovery-verifier-0123456789abcdef0123456789abcdef";
    let wrapped = "opaque-wrapped-identity-ciphertext";
    let resp = client
        .put(format!("{base}/api/account/recovery-key"))
        .bearer_auth(&carol.token)
        .json(&SetRecoveryKeyRequest {
            current_password: PASSWORD.to_string(),
            auth_verifier: verifier.to_string(),
            wrapped_backup: wrapped.to_string(),
        })
        .send()
        .await
        .expect("set recovery key");
    assert!(resp.status().is_success(), "key: {}", resp.status());
    let _: RecoveryKeyInfo = resp.json().await.expect("key json");

    let status: SecurityStatus = client
        .get(format!("{base}/api/security/status"))
        .bearer_auth(&carol.token)
        .send()
        .await
        .expect("status")
        .json()
        .await
        .expect("status json");
    assert!(status.has_recovery_key);

    // Strict mode is allowed only after the key exists.
    let strict: SecurityStatus = client
        .post(format!("{base}/api/account/recovery-mode"))
        .bearer_auth(&carol.token)
        .json(&RecoveryModeRequest {
            current_password: PASSWORD.to_string(),
            strict: true,
        })
        .send()
        .await
        .expect("strict mode")
        .json()
        .await
        .expect("strict json");
    assert_eq!(strict.backup_mode, RecoveryMode::Strict);

    // The server copy is gone and cannot be re-uploaded.
    let escrow = client
        .get(format!("{base}/api/account/identity-backup"))
        .bearer_auth(&carol.token)
        .send()
        .await
        .expect("escrow get");
    assert!(escrow.status().is_success());
    let escrow: Option<IdentityBackupDto> = escrow.json().await.expect("escrow json");
    assert!(escrow.is_none());
    let upload = client
        .put(format!("{base}/api/account/identity-backup"))
        .bearer_auth(&carol.token)
        .json(&IdentityBackupRequest {
            device_id: "carol-device".to_string(),
            identity_secret: base64::engine::general_purpose::STANDARD.encode([3u8; 32]),
        })
        .send()
        .await
        .expect("escrow put");
    assert_eq!(upload.status(), StatusCode::FORBIDDEN);

    // Deleting the last recovery material would make the account unrecoverable.
    let delete = client
        .delete(format!("{base}/api/account/recovery-key"))
        .bearer_auth(&carol.token)
        .json(&serde_json::json!({ "current_password": PASSWORD }))
        .send()
        .await
        .expect("delete key");
    assert_eq!(delete.status(), StatusCode::BAD_REQUEST);

    // An admin code can reset the password but not resurrect the history.
    let issued = client
        .post(format!(
            "{base}/api/admin/users/{}/recovery-code",
            carol.user.id
        ))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("issue code");
    let recovery: AdminRecoveryCodeResponse = issued.json().await.expect("code json");
    let recovered = client
        .post(format!("{base}/api/auth/recover/admin"))
        .json(&RecoverWithAdminCodeRequest {
            username: "carol".to_string(),
            code: recovery.code,
            new_password: NEW_PASSWORD.to_string(),
            device_id: None,
            device_name: Some("Чистое устройство".to_string()),
            public_key: None,
        })
        .send()
        .await
        .expect("admin recovery");
    assert!(recovered.status().is_success());
    let result: RecoveryResult = recovered.json().await.expect("recovery json");
    assert!(result.strict);
    assert!(!result.server_backup_available);
    assert!(result.identity_backup.is_none());

    // The personal key opens history; a retry cannot choose another password.
    let by_key = client
        .post(format!("{base}/api/auth/recover/key"))
        .json(&RecoverWithKeyRequest {
            username: "carol".to_string(),
            recovery_key_verifier: verifier.to_string(),
            new_password: "key-recovered-pass-1".to_string(),
            device_id: None,
            device_name: None,
            public_key: None,
        })
        .send()
        .await
        .expect("key recovery");
    assert!(
        by_key.status().is_success(),
        "key recovery: {}",
        by_key.status()
    );
    let key_result: RecoveryResult = by_key.json().await.expect("key json");
    assert_eq!(key_result.wrapped_backup.as_deref(), Some(wrapped));
    assert!(key_result.strict);

    let reused = client
        .post(format!("{base}/api/auth/recover/key"))
        .json(&RecoverWithKeyRequest {
            username: "carol".to_string(),
            recovery_key_verifier: verifier.to_string(),
            new_password: "key-recovered-pass-2".to_string(),
            device_id: None,
            device_name: None,
            public_key: None,
        })
        .send()
        .await
        .expect("key reuse");
    assert_eq!(reused.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn wave2a_recovery_retry_until_rebind() {
    let dir = tempfile::tempdir().unwrap();
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();
    let user = register(&client, &base, "carol").await;
    let verifier = "recovery-verifier-0123456789abcdef0123456789abcdef";
    let wrapped = "opaque-wrapped-identity-ciphertext";
    for request in [
        client
            .put(format!("{base}/api/account/recovery-key"))
            .json(&SetRecoveryKeyRequest {
                current_password: PASSWORD.into(),
                auth_verifier: verifier.into(),
                wrapped_backup: wrapped.into(),
            }),
        client
            .post(format!("{base}/api/account/recovery-mode"))
            .json(&RecoveryModeRequest {
                current_password: PASSWORD.into(),
                strict: true,
            }),
    ] {
        let response = request.bearer_auth(&user.token).send().await.unwrap();
        assert!(response.status().is_success());
    }
    let recover = || {
        client
            .post(format!("{base}/api/auth/recover/key"))
            .json(&RecoverWithKeyRequest {
                username: "carol".into(),
                recovery_key_verifier: verifier.into(),
                new_password: "key-recovered-pass-1".into(),
                device_id: None,
                device_name: None,
                public_key: None,
            })
            .send()
    };
    assert!(recover().await.unwrap().status().is_success()); // discard response
    let retry = recover().await.unwrap();
    assert!(retry.status().is_success());
    let result: RecoveryResult = retry.json().await.unwrap();
    assert_eq!(result.wrapped_backup.as_deref(), Some(wrapped));
    let ack = client
        .post(format!("{base}/api/auth/rebind-device"))
        .bearer_auth(&result.session.token)
        .json(&RebindDeviceRequest {
            device_id: "restored-device".into(),
            device_name: "restored".into(),
            public_key: base64::engine::general_purpose::STANDARD.encode([9u8; 32]),
        })
        .send()
        .await
        .unwrap();
    assert!(ack.status().is_success());
    assert_eq!(recover().await.unwrap().status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ios_testflight_release_is_registered_without_a_binary() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();
    let admin = register(&client, &base, "admin").await;

    let form = Form::new()
        .text("platform", "ios")
        .text("version", "0.6.2")
        .text("notes", "TestFlight build")
        .text("filename", "")
        .text(
            "testflight_url",
            "https://testflight.apple.com/join/ABCDEF12",
        );
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(&admin.token)
        .multipart(form)
        .send()
        .await
        .expect("publish ios release");
    assert!(resp.status().is_success(), "ios release: {}", resp.status());
    let release: ReleaseInfo = resp.json().await.expect("release json");
    assert_eq!(release.platform, "ios");
    assert_eq!(release.size, 0);
    assert_eq!(
        release.testflight_url.as_deref(),
        Some("https://testflight.apple.com/join/ABCDEF12")
    );

    let latest: Option<ReleaseInfo> = client
        .get(format!("{base}/api/releases/latest?platform=ios"))
        .send()
        .await
        .expect("latest ios")
        .json()
        .await
        .expect("latest json");
    let latest = latest.expect("ios release present");
    assert_eq!(latest.version, "0.6.2");
    assert!(latest.testflight_url.is_some());

    // A non-http(s) link is refused.
    let bad = Form::new()
        .text("platform", "ios")
        .text("version", "0.5.4")
        .text("filename", "")
        .text("testflight_url", "javascript:alert(1)");
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(&admin.token)
        .multipart(bad)
        .send()
        .await
        .expect("bad testflight url");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // The public landing page offers the TestFlight button.
    let invite: messeger_shared::InviteCodeInfo = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: None,
            ttl_hours: None,
            label: None,
        })
        .send()
        .await
        .expect("invite")
        .json()
        .await
        .expect("invite json");
    let page = client
        .get(format!("{base}/invite/{}", invite.code))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("invite page");
    assert!(page.status().is_success());
    let csp = page
        .headers()
        .get(reqwest::header::CONTENT_SECURITY_POLICY)
        .expect("csp")
        .to_str()
        .expect("ascii")
        .to_string();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    let body = page.text().await.expect("page body");
    assert!(
        body.contains("Открыть в TestFlight"),
        "page lacks TestFlight"
    );
    assert!(body.contains("https://testflight.apple.com/join/ABCDEF12"));
}

#[tokio::test]
async fn strangers_cannot_read_or_mutate_foreign_chats() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let eve = register(&client, &base, "eve").await;

    let chat: ChatDto = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .json(&CreateChatRequest {
            peer_username: "bob".to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create chat")
        .json()
        .await
        .expect("chat json");
    let message: MessageDto = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            client_id: None,
            chat_id: chat.id.clone(),
            body: String::new(),
            envelope: Some(e2e::encrypt_text_for_fixture(
                &chat.id,
                "приватное сообщение",
            )),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send")
        .json()
        .await
        .expect("message json");

    // A real member still sees the chat; that is the control case.
    let bob_view = client
        .get(format!("{base}/api/messages?chat_id={}", chat.id))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("bob messages");
    assert!(bob_view.status().is_success());

    // Every foreign resource is indistinguishable from a missing one.
    let read = client
        .get(format!("{base}/api/messages?chat_id={}", chat.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("eve read");
    assert_eq!(read.status(), StatusCode::NOT_FOUND);

    let members = client
        .get(format!("{base}/api/chats/{}/members", chat.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("eve members");
    assert_eq!(members.status(), StatusCode::NOT_FOUND);

    let rename = client
        .patch(format!("{base}/api/chats/{}", chat.id))
        .bearer_auth(&eve.token)
        .json(&serde_json::json!({ "title": "взломано" }))
        .send()
        .await
        .expect("eve rename");
    assert_eq!(rename.status(), StatusCode::NOT_FOUND);

    let pin = client
        .post(format!("{base}/api/chats/{}/pin", chat.id))
        .bearer_auth(&eve.token)
        .json(&serde_json::json!({ "message_id": message.id }))
        .send()
        .await
        .expect("eve pin");
    assert_eq!(pin.status(), StatusCode::NOT_FOUND);

    let reaction = client
        .post(format!("{base}/api/messages/{}/reactions", message.id))
        .bearer_auth(&eve.token)
        .json(&serde_json::json!({ "emoji": "👍" }))
        .send()
        .await
        .expect("eve reaction");
    assert_eq!(reaction.status(), StatusCode::NOT_FOUND);

    let deleted = client
        .delete(format!("{base}/api/messages/{}", message.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("eve delete");
    assert_eq!(deleted.status(), StatusCode::NOT_FOUND);

    let leave = client
        .post(format!("{base}/api/chats/{}/leave", chat.id))
        .bearer_auth(&eve.token)
        .send()
        .await
        .expect("eve leave");
    // A direct chat cannot be left at all, so this answers 400 before any
    // membership leak; the message below proves nothing changed.
    assert_eq!(leave.status(), StatusCode::BAD_REQUEST);

    // The message is still untouched.
    let alice_view: Vec<MessageDto> = client
        .get(format!("{base}/api/messages?chat_id={}", chat.id))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("alice messages")
        .json()
        .await
        .expect("messages json");
    assert_eq!(alice_view.len(), 1);
    assert!(!alice_view[0].deleted);
}

#[tokio::test]
async fn headers_xss_and_json_body_limits() {
    let dir = tempfile::tempdir().expect("server dir");
    let (base, _handle) = start(default_test_config(dir.path())).await;
    let client = reqwest::Client::new();

    let health = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("health");
    assert_eq!(
        health
            .headers()
            .get(reqwest::header::X_CONTENT_TYPE_OPTIONS)
            .expect("nosniff"),
        "nosniff"
    );
    assert_eq!(
        health
            .headers()
            .get(reqwest::header::X_FRAME_OPTIONS)
            .expect("deny"),
        "DENY"
    );
    assert_eq!(
        health
            .headers()
            .get(reqwest::header::REFERRER_POLICY)
            .expect("referrer"),
        "no-referrer"
    );

    // The invite code is echoed only after HTML escaping.
    let evil = "<script>alert(1)</script>";
    let encoded: String = evil
        .bytes()
        .map(|b| format!("%{b:02X}"))
        .collect::<Vec<_>>()
        .join("");
    let page = client
        .get(format!("{base}/invite/{encoded}"))
        .send()
        .await
        .expect("evil invite page");
    assert!(page.status().is_success());
    let body = page.text().await.expect("evil body");
    assert!(
        !body.contains("alert(1)"),
        "the invite code was interpolated unescaped"
    );

    // Ordinary JSON endpoints are capped; only media/release uploads are big.
    // Drive the router directly so a rejected oversize body is a deterministic
    // 413 instead of a client-side connection reset mid-upload.
    let limit_dir = tempfile::tempdir().expect("limit dir");
    let state =
        messeger_server::build_state(&default_test_config(limit_dir.path())).expect("limit state");
    let app = messeger_server::build_router(state);
    let huge = "x".repeat(1024 * 1024);
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(
            "{{\"username\":\"{huge}\",\"password\":\"x\"}}"
        )))
        .expect("request");
    request.extensions_mut().insert(ConnectInfo::<SocketAddr>(
        "127.0.0.1:5000".parse().expect("peer"),
    ));
    let resp = app.oneshot(request).await.expect("oversize request");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}
