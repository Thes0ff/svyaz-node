use messeger_server::{api::default_test_config, security, spawn_test_server_with_state};
use messeger_shared::{now_ms, RecoveryResult};
use serde_json::json;

#[tokio::test]
async fn device_ownership_covers_registration_login_and_service_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let db = &state.db;
    let alice = db.get_or_create_user("alice").unwrap();
    let bob = db.get_or_create_user("bob").unwrap();
    db.set_password_hash(
        &bob.id,
        &state.argon.hash("password-123".into()).await.unwrap(),
    )
    .unwrap();
    let (_, session) = db.create_session(&alice.id, "occupied", "service").unwrap();
    db.create_invite("ABCDEF", Some(&alice.id), 1, None, "")
        .unwrap();
    let client = reqwest::Client::new();
    for (path, name, no_device) in [
        ("login", "bob", true),
        ("login", "bob", false),
        ("register", "carol", false),
    ] {
        let response = client
            .post(format!("http://{addr}/api/auth/{path}"))
            .json(
                &json!({"username":name, "password":"password-123","invite_code":"ABCDEF",
                "device_id":"occupied", "no_device":no_device, "public_key":"YQ=="}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 409);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["code"],
            "conflict"
        );
        assert!(db.list_sessions(&bob.id, "").unwrap().is_empty());
        assert!(db
            .find_user_by_username("bob")
            .unwrap()
            .unwrap()
            .public_key
            .is_none());
        assert!(db.find_user_by_username("carol").unwrap().is_none());
        assert!(db.invite_problem("ABCDEF", now_ms()).unwrap().is_none());
    }
    db.upsert_device(&alice.id, "occupied", &session, "device", None)
        .unwrap();
    db.revoke_session(&alice.id, &session).unwrap();
    assert!(db
        .upsert_device(&bob.id, "occupied", "id", "device", None)
        .is_err());
    assert!(db
        .publish_device_key(&bob.id, "occupied", "id", "device", "key")
        .is_err());
    assert!(db.create_session(&bob.id, "occupied", "device").is_err());
    handle.abort();
}

#[tokio::test]
async fn setup_conflict_keeps_bootstrap_token_and_creates_no_account() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let user = state.db.get_or_create_user("alice").unwrap();
    state
        .db
        .create_session(&user.id, "occupied", "service")
        .unwrap();
    let token = state.setup_token.as_ref().unwrap();
    let client = reqwest::Client::new();
    let claim = |id: &str| {
        client.post(format!("http://{addr}/api/setup/claim"))
        .json(&json!({"setup_token":token,"username":"owner","password":"password-123","device_id":id})).send()
    };
    assert_eq!(claim("occupied").await.unwrap().status(), 409);
    assert!(state.db.find_user_by_username("owner").unwrap().is_none());
    assert_eq!(claim("free").await.unwrap().status(), 200);
    handle.abort();
}

#[test]
fn rebind_rolls_back_even_after_updating_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let db = messeger_server::db::Db::open(&path).unwrap();
    let alice = db.get_or_create_user("alice").unwrap().id;
    let bob = db.get_or_create_user("bob").unwrap().id;
    let (_, sid) = db.create_session(&alice, "temporary", "phone").unwrap();
    db.upsert_device(&alice, "temporary", &sid, "phone", None)
        .unwrap();
    db.set_recovery_key(&alice, "hash", "wrapped", now_ms())
        .unwrap();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        "UPDATE user_security SET recovery_session_id=?1 WHERE user_id=?2",
        [&sid, &alice],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fail_ack BEFORE UPDATE OF recovery_session_id ON user_security
        BEGIN SELECT RAISE(ABORT,'ack failed'); END;",
    )
    .unwrap();
    let rebind = |id| db.rebind_session_device(&alice, &sid, id, "phone", "key");
    assert!(rebind("restored").is_err());
    conn.execute_batch("DROP TRIGGER fail_ack").unwrap();
    let unchanged = || {
        assert_eq!(
            db.session_device(&sid).unwrap().as_deref(),
            Some("temporary")
        );
        assert!(db.device_row("temporary").unwrap().is_some());
        assert!(db.device_row("restored").unwrap().is_none());
        assert_eq!(
            db.security_row(&alice)
                .unwrap()
                .recovery_session_id
                .as_ref(),
            Some(&sid)
        );
    };
    unchanged();
    db.create_session(&bob, "occupied", "service").unwrap();
    assert!(rebind("occupied").is_err());
    unchanged();
    assert!(rebind("restored").unwrap());
    assert_eq!(
        db.session_device(&sid).unwrap().as_deref(),
        Some("restored")
    );
    assert!(db.device_row("temporary").unwrap().is_none());
    assert!(db.device_row("restored").unwrap().is_some());
    assert!(db
        .security_row(&alice)
        .unwrap()
        .recovery_session_id
        .is_none());
}

#[tokio::test]
async fn admin_reset_respects_ban_and_one_time_code_even_with_two_factor() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let db = &state.db;
    let alice = db.get_or_create_user("alice").unwrap().id;
    let bob = db.get_or_create_user("bob").unwrap().id;
    db.set_password_hash(&alice, "original").unwrap();
    db.set_totp_secret(&alice, "sealed").unwrap();
    let conn = rusqlite::Connection::open(db.path()).unwrap();
    conn.execute(
        "UPDATE user_security SET totp_enabled=1, backup_mode='strict' WHERE user_id=?1",
        [&alice],
    )
    .unwrap();
    let code = "ABCD1234ABCD1234";
    db.create_recovery_code(&alice, &security::sha256_hex(code), &bob, 60000)
        .unwrap();
    db.admin_ban_user(&alice, &bob, now_ms()).unwrap();
    let http = reqwest::Client::new();
    let reset = |id: &str| {
        http.post(format!("http://{addr}/api/auth/recover/admin"))
            .json(
                &json!({"username":"alice","new_password":"password-reset","code":code,
            "device_id":id, "public_key":"new-key"}),
            )
            .send()
    };
    let unchanged = || {
        assert!(
            db.find_account_by_username("alice")
                .unwrap()
                .unwrap()
                .1
                .as_deref()
                == Some("original")
        );
        assert!(conn
            .query_row(
                "SELECT used_at IS NULL AND revoked=0 FROM account_recovery_codes WHERE user_id=?1",
                [&alice],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    };
    let banned = reset("free").await.unwrap();
    assert_eq!(banned.status(), 403);
    let error = banned.json::<serde_json::Value>().await.unwrap();
    assert_eq!(error["code"], "forbidden");
    assert_eq!(error["message"], "account_banned");
    unchanged();
    assert!(db.list_sessions(&alice, "").unwrap().is_empty());
    db.admin_unban_user(&alice).unwrap();
    let (old, _) = db.create_session(&alice, "old", "old").unwrap();
    let (second, _) = db.create_session(&alice, "second", "second").unwrap();
    db.create_challenge("challenge", &alice, "", "", None, 60000)
        .unwrap();
    db.create_session(&bob, "occupied", "service").unwrap();
    assert_eq!(reset("occupied").await.unwrap().status(), 409);
    unchanged();
    conn.execute_batch("CREATE TRIGGER fail_session BEFORE INSERT ON sessions BEGIN SELECT RAISE(ABORT,'failed'); END;").unwrap();
    assert_eq!(reset("free").await.unwrap().status(), 500);
    conn.execute_batch("DROP TRIGGER fail_session").unwrap();
    unchanged();
    assert!(db.session_identity(&old).unwrap().is_some());
    assert!(db.challenge("challenge", now_ms()).unwrap().is_some());
    let (a, b) = tokio::join!(reset("free"), reset("free"));
    let mut responses = [a.unwrap(), b.unwrap()];
    responses.sort_by_key(|r| r.status());
    let [success, failure] = responses;
    assert_eq!(success.status(), 200);
    assert_eq!(failure.status(), 401);
    let result: RecoveryResult = success.json().await.unwrap();
    assert!(result.strict && result.identity_backup.is_none());
    assert!(db.security_row(&alice).unwrap().totp_enabled);
    assert!(result.session.user.public_key.is_none());
    assert!(db
        .find_user_by_username("alice")
        .unwrap()
        .unwrap()
        .public_key
        .is_none());
    assert!(db.device_row("free").unwrap().is_none());
    assert!(db.session_identity(&old).unwrap().is_none());
    assert!(db.session_identity(&second).unwrap().is_none());
    assert!(db
        .session_identity(&result.session.token)
        .unwrap()
        .is_some());
    assert!(db.challenge("challenge", now_ms()).unwrap().is_none());
    assert_eq!(db.list_sessions(&alice, "").unwrap().len(), 1);
    let hash = db
        .find_account_by_username("alice")
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    assert!(state
        .argon
        .verify("password-reset".into(), hash)
        .await
        .unwrap());
    handle.abort();
}

#[tokio::test]
async fn admin_reset_hides_ban_until_code_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let db = &state.db;
    let user = db.get_or_create_user("alice").unwrap();
    db.admin_ban_user(&user.id, &user.id, now_ms()).unwrap();
    let response = reqwest::Client::new()
        .post(format!("http://{addr}/api/auth/recover/admin"))
        .json(&json!({"username":"alice","code":"invalid","new_password":"password-reset"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);
    handle.abort();
}

#[tokio::test]
async fn admin_reset_counts_code_rejected_after_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let db = &state.db;
    let user = db.get_or_create_user("alice").unwrap();
    let code = "ABCD1234ABCD1234";
    db.create_recovery_code(&user.id, &security::sha256_hex(code), &user.id, 60000)
        .unwrap();
    // Simulate a lost race at the conditional UPDATE, after the cheap precheck.
    rusqlite::Connection::open(db.path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER missed_code BEFORE UPDATE OF used_at ON account_recovery_codes
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    let http = reqwest::Client::new();
    for attempt in 1..=5 {
        let response = http
            .post(format!("http://{addr}/api/auth/recover/admin"))
            .json(&json!({"username":"alice","code":code,"new_password":"password-reset"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), if attempt == 5 { 429 } else { 401 });
    }
    assert!(state.attempts.blocked("recover:alice", now_ms()).is_some());
    handle.abort();
}

#[tokio::test]
async fn audit_legacy_reset_returns_committed_security() {
    use base64::Engine;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = default_test_config(dir.path());
    cfg.test_open_bootstrap = true;
    let (addr, handle, state) = spawn_test_server_with_state(cfg).await.unwrap();
    let db = &state.db;
    let id = db.get_or_create_user("alice").unwrap().id;
    let hash = state.argon.hash("verifier".into()).await.unwrap();
    db.set_recovery_key(&id, &hash, "first", now_ms()).unwrap();
    let escrow = json!({"device_id":"old","identity_secret":base64::engine::general_purpose::STANDARD.encode([7;32])});
    assert!(db
        .set_identity_backup(&id, &state.secrets.seal(escrow.to_string().as_bytes()))
        .unwrap());
    // Change the row after Argon2 but before the recovery transaction commits.
    rusqlite::Connection::open(db.path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER switch_mode AFTER UPDATE OF recovery_session_id ON user_security
         BEGIN UPDATE user_security SET backup_mode='strict', identity_backup=NULL,
         recovery_wrapped='latest' WHERE user_id=NEW.user_id; END;",
        )
        .unwrap();
    let result: RecoveryResult = reqwest::Client::new()
        .post(format!("http://{addr}/api/auth/recover/key"))
        .json(&json!({"username":"alice","new_password":"password-reset","recovery_key_verifier":"verifier"}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert!(result.strict);
    assert!(!result.server_backup_available);
    assert!(result.wrapped_backup.as_deref() == Some("latest"));
    handle.abort();
}

#[tokio::test]
async fn audit_legacy_reset_rejects_ban_only_after_valid_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = default_test_config(dir.path());
    cfg.test_open_bootstrap = true;
    let (addr, handle, state) = spawn_test_server_with_state(cfg).await.unwrap();
    let db = &state.db;
    let id = db.get_or_create_user("alice").unwrap().id;
    db.set_password_hash(&id, "original").unwrap();
    let hash = state.argon.hash("verifier".into()).await.unwrap();
    db.set_recovery_key(&id, &hash, "first", now_ms()).unwrap();
    assert!(db.admin_ban_user(&id, &id, now_ms()).unwrap());
    let http = reqwest::Client::new();
    let recover = |verifier: &str| {
        http.post(format!("http://{addr}/api/auth/recover/key"))
        .json(&json!({"username":"alice","new_password":"password-reset","recovery_key_verifier":verifier}))
        .send()
    };
    assert_eq!(recover("wrong").await.unwrap().status(), 401);
    let banned = recover("verifier").await.unwrap();
    assert_eq!(banned.status(), 403);
    let error = banned
        .json::<messeger_shared::ApiErrorBody>()
        .await
        .unwrap();
    assert_eq!(error.code, "forbidden");
    assert_eq!(error.message, "account_banned");
    assert!(db.list_sessions(&id, "").unwrap().is_empty());
    assert!(db.security_row(&id).unwrap().recovery_session_id.is_none());
    assert!(
        db.find_account_by_username("alice")
            .unwrap()
            .unwrap()
            .1
            .as_deref()
            == Some("original")
    );
    handle.abort();
}

#[tokio::test]
async fn legacy_reset_conflict_keeps_password_session_and_personal_key() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let db = &state.db;
    let alice = db.get_or_create_user("alice").unwrap().id;
    let bob = db.get_or_create_user("bob").unwrap().id;
    db.set_password_hash(&alice, "original").unwrap();
    let (old, _) = db.create_session(&alice, "old", "old").unwrap();
    db.create_session(&bob, "occupied", "other").unwrap();
    let hash = state.argon.hash("verifier".into()).await.unwrap();
    db.set_recovery_key(&alice, &hash, "wrapped", now_ms())
        .unwrap();
    let client = reqwest::Client::new();
    let recover = |device: &str| {
        client
            .post(format!("http://{addr}/api/auth/recover/key"))
            .json(&json!({
                "username": "alice", "new_password": "password-reset",
                "recovery_key_verifier": "verifier", "device_id": device
            }))
            .send()
    };
    assert_eq!(recover("occupied").await.unwrap().status(), 409);
    let security = db.security_row(&alice).unwrap();
    assert!(security.recovery_auth_hash.as_ref() == Some(&hash));
    assert!(security.recovery_wrapped.as_deref() == Some("wrapped"));
    assert!(security.recovery_session_id.is_none());
    assert!(
        db.find_account_by_username("alice")
            .unwrap()
            .unwrap()
            .1
            .as_deref()
            == Some("original")
    );
    assert!(db.session_identity(&old).unwrap().is_some());
    assert_eq!(db.list_sessions(&alice, "").unwrap().len(), 1);
    assert_eq!(recover("free").await.unwrap().status(), 200);
    handle.abort();
}
