//! A 2FA login verifies the second factor before revealing an identity
//! conflict, but spends the challenge, TOTP step and backup code only together
//! with the new session.

use hmac::{Hmac, Mac};
use messeger_crypto::{IdentityKeys, IdentityRootKey};
use messeger_server::api::default_test_config;
use messeger_server::{security, spawn_test_server_with_state};
use messeger_shared::{
    now_ms, ApiErrorBody, LoginChallenge, LoginRequest, LoginResponse, LoginTwoFactorRequest,
    RegisterRequest, TotpEnableResponse, TotpSetupResponse,
};
use reqwest::StatusCode;
use sha1::Sha1;

const PASSWORD: &str = "password-123";

fn totp_at(secret: &[u8], step: i64) -> String {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(secret).expect("HMAC");
    mac.update(&(step as u64).to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    format!("{:06}", binary % 1_000_000)
}

async fn start_challenge(
    client: &reqwest::Client,
    base: &str,
    root: &IdentityRootKey,
    node_id: &str,
    device_id: &str,
) -> String {
    let timestamp = now_ms();
    let signature = root.sign_identity_bind("alice", node_id, timestamp);
    let resp = client
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            username: "alice".into(),
            password: PASSWORD.into(),
            public_key: Some(IdentityKeys::generate().public_b64()),
            device_name: Some("fresh".into()),
            device_id: Some(device_id.into()),
            no_device: false,
            identity_pubkey: Some(root.public_b64()),
            identity_bind_timestamp: Some(timestamp),
            identity_bind_signature: Some(signature),
        })
        .send()
        .await
        .expect("login");
    assert_eq!(resp.status(), StatusCode::OK);
    let challenge: LoginChallenge = resp.json().await.expect("challenge json");
    assert!(challenge.requires_2fa);
    challenge.challenge_token
}

async fn submit(
    client: &reqwest::Client,
    base: &str,
    challenge: &str,
    code: &str,
    identity: Option<(&IdentityRootKey, &str)>,
) -> reqwest::Response {
    let device = IdentityKeys::generate();
    let (pubkey, timestamp, signature) = match identity {
        Some((root, node_id)) => {
            let timestamp = now_ms();
            (
                Some(root.public_b64()),
                Some(timestamp),
                Some(root.sign_identity_bind("alice", node_id, timestamp)),
            )
        }
        None => (None, None, None),
    };
    client
        .post(format!("{base}/api/auth/login/2fa"))
        .json(&LoginTwoFactorRequest {
            challenge_token: challenge.into(),
            code: code.into(),
            public_key: Some(device.public_b64()),
            device_name: Some("fresh".into()),
            device_id: Some("fresh-device".into()),
            no_device: false,
            identity_pubkey: pubkey,
            identity_bind_timestamp: timestamp,
            identity_bind_signature: signature,
        })
        .send()
        .await
        .expect("2fa submit")
}

#[tokio::test]
async fn audit_ban_revokes_challenge_and_blocks_in_flight_two_factor_login() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let db = &state.db;
    let id = db.get_or_create_user("alice").unwrap().id;
    let admin = db.get_or_create_user("admin").unwrap().id;
    db.set_password_hash(&id, &state.argon.hash(PASSWORD.into()).await.unwrap())
        .unwrap();
    let sealed = state.secrets.seal(&[21; 20]);
    db.set_totp_secret(&id, &sealed).unwrap();
    let code = "TEST-ABCD-EFGH";
    let code_hash = security::sha256_hex(&security::normalize_backup_code(code));
    assert!(db
        .enable_totp(&id, &sealed, 0, std::slice::from_ref(&code_hash))
        .unwrap());
    let token = start_challenge(
        &client,
        &base,
        &IdentityRootKey::generate(),
        &state.node.node_id(),
        "fresh",
    )
    .await;
    let hash = security::sha256_hex(&token);
    assert!(db.challenge(&hash, now_ms()).unwrap().is_some());
    assert!(db.admin_ban_user(&id, &admin, now_ms()).unwrap());
    let revoked = db.challenge(&hash, now_ms()).unwrap().is_none();
    for challenge in [token.as_str(), "in-flight"] {
        if challenge == "in-flight" {
            // Password verification started before the ban and issued a challenge late.
            db.create_challenge(
                &security::sha256_hex(challenge),
                &id,
                "fresh",
                "fresh",
                None,
                60000,
            )
            .unwrap();
        }
        let response = submit(&client, &base, challenge, code, None).await;
        assert_eq!(response.status(), 403);
        let error = response.json::<ApiErrorBody>().await.unwrap();
        assert_eq!(error.code, "forbidden");
        assert_eq!(error.message, "account_banned");
        assert!(db.list_sessions(&id, "").unwrap().is_empty());
        assert!(db.has_unused_backup_code(&id, &code_hash).unwrap());
    }
    assert!(revoked);
    let retry = client
        .post(format!("{base}/api/auth/login"))
        .json(&serde_json::json!({"username":"alice","password":PASSWORD}))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), 403);
    assert_eq!(
        submit(&client, &base, "unknown", code, None).await.status(),
        401
    );
    db.admin_unban_user(&id).unwrap();
    assert_eq!(
        submit(&client, &base, &token, code, None).await.status(),
        401
    );
    handle.abort();
}

#[tokio::test]
async fn identity_conflict_keeps_challenge_totp_and_backup_unspent() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let node_id = state.node.node_id();
    let root = IdentityRootKey::generate();
    let wrong = IdentityRootKey::generate();

    let timestamp = now_ms();
    let registered: LoginResponse = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            username: "alice".into(),
            password: PASSWORD.into(),
            display_name: None,
            public_key: Some(IdentityKeys::generate().public_b64()),
            invite_code: None,
            device_name: Some("orig".into()),
            device_id: Some("orig-device".into()),
            identity_pubkey: Some(root.public_b64()),
            identity_bind_timestamp: Some(timestamp),
            identity_bind_signature: Some(root.sign_identity_bind("alice", &node_id, timestamp)),
            accepted_legal_version: None,
        })
        .send()
        .await
        .expect("register")
        .json()
        .await
        .expect("register json");
    let user_id = registered.user.id;

    let setup: TotpSetupResponse = client
        .post(format!("{base}/api/security/2fa/setup"))
        .bearer_auth(&registered.token)
        .json(&serde_json::json!({ "current_password": PASSWORD }))
        .send()
        .await
        .expect("totp setup")
        .json()
        .await
        .expect("totp setup json");
    let secret = security::base32_decode(&setup.secret_base32).expect("base32");
    let code = security::totp_code(&secret, now_ms());
    let enabled: TotpEnableResponse = client
        .post(format!("{base}/api/security/2fa/enable"))
        .bearer_auth(&registered.token)
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("totp enable")
        .json()
        .await
        .expect("totp enable json");
    let backup_codes = enabled.backup_codes;
    assert_eq!(backup_codes.len(), 8);
    let step_before = state.db.security_row(&user_id).unwrap().totp_last_step;
    // The enrollment code was for `step_before`; +1 is inside the ±1 window
    // and still newer than the last consumed step.
    let totp = totp_at(&secret, step_before + 1);

    // TOTP: conflict must not spend the challenge or advance totp_last_step.
    let challenge = start_challenge(&client, &base, &wrong, &node_id, "totp-device").await;
    let hash = security::sha256_hex(&challenge);
    let resp = submit(&client, &base, &challenge, &totp, Some((&wrong, &node_id))).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body: ApiErrorBody = resp.json().await.expect("conflict json");
    assert_eq!(body.code, "identity_already_bound");
    let row = state
        .db
        .challenge(&hash, now_ms())
        .unwrap()
        .expect("challenge kept");
    assert_eq!(row.attempts, 0);
    assert_eq!(
        state.db.security_row(&user_id).unwrap().totp_last_step,
        step_before
    );
    assert_eq!(
        state.db.security_row(&user_id).unwrap().backup_codes_left,
        8
    );

    // Retrying the same challenge and TOTP without the binding succeeds once.
    let resp = submit(&client, &base, &challenge, &totp, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let session: LoginResponse = resp.json().await.expect("totp login json");
    assert_eq!(session.user.username, "alice");
    assert_eq!(
        state.db.security_row(&user_id).unwrap().totp_last_step,
        step_before + 1
    );
    let replay = submit(&client, &base, &challenge, &totp, None).await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let fresh_challenge = start_challenge(&client, &base, &wrong, &node_id, "totp-device-2").await;
    let reused_code = submit(&client, &base, &fresh_challenge, &totp, None).await;
    assert_eq!(reused_code.status(), StatusCode::UNAUTHORIZED);

    // Backup code: conflict must not mark it used.
    let backup = &backup_codes[0];
    let challenge = start_challenge(&client, &base, &wrong, &node_id, "backup-device").await;
    let hash = security::sha256_hex(&challenge);
    let resp = submit(&client, &base, &challenge, backup, Some((&wrong, &node_id))).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert!(state.db.challenge(&hash, now_ms()).unwrap().is_some());
    assert_eq!(
        state.db.security_row(&user_id).unwrap().backup_codes_left,
        8
    );
    let resp = submit(&client, &base, &challenge, backup, None).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        state.db.security_row(&user_id).unwrap().backup_codes_left,
        7
    );
    let replay = submit(&client, &base, &challenge, backup, None).await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let fresh_challenge =
        start_challenge(&client, &base, &wrong, &node_id, "backup-device-2").await;
    let reused = submit(&client, &base, &fresh_challenge, backup, None).await;
    assert_eq!(reused.status(), StatusCode::UNAUTHORIZED);

    // Two concurrent requests with the same challenge and backup code: one
    // session, one 401, one code spent.
    let race_code = backup_codes[1].clone();
    let challenge = start_challenge(&client, &base, &wrong, &node_id, "race-device").await;
    let (first, second) = tokio::join!(
        submit(&client, &base, &challenge, &race_code, None),
        submit(&client, &base, &challenge, &race_code, None)
    );
    let mut statuses = [first.status().as_u16(), second.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 401], "one login wins the race");
    assert_eq!(
        state.db.security_row(&user_id).unwrap().backup_codes_left,
        6
    );
    let fresh_challenge = start_challenge(&client, &base, &wrong, &node_id, "race-device-2").await;
    let reused = submit(&client, &base, &fresh_challenge, &race_code, None).await;
    assert_eq!(reused.status(), StatusCode::UNAUTHORIZED);
    let other = state.db.get_or_create_user("other").unwrap();
    state
        .db
        .create_session(&other.id, "occupied", "service")
        .unwrap();
    let challenge = start_challenge(&client, &base, &root, &node_id, "occupied").await;
    let conflict = client.post(format!("{base}/api/auth/login/2fa"))
        .json(&serde_json::json!({"challenge_token":challenge, "code":backup_codes[2], "device_id":"occupied"}))
        .send().await.unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        state.db.security_row(&user_id).unwrap().backup_codes_left,
        6
    );
    assert_eq!(
        submit(&client, &base, &challenge, &backup_codes[2], None)
            .await
            .status(),
        StatusCode::OK
    );
    handle.abort();
}
