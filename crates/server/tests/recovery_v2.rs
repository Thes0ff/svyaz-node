use messeger_crypto::{
    generate_recovery_key, recovery_auth_verifier, wrap_identity_for_recovery,
    wrap_identity_for_recovery_v2,
};
use messeger_server::{api::default_test_config, spawn_test_server_with_state};
use serde_json::{json, Value};

async fn check_escrow(strict: bool, escrow: Option<Value>, available: bool) {
    use messeger_server::security::{normalize_recovery_code, sha256_hex};
    use messeger_shared::{RecoveryMode, RecoveryResult};
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = default_test_config(dir.path());
    cfg.test_open_bootstrap = true; // Exercise the legacy route too.
    let (addr, handle, state) = spawn_test_server_with_state(cfg).await.unwrap();
    let user = state.db.get_or_create_user("synthetic").unwrap();
    let verifier = recovery_auth_verifier(&generate_recovery_key()).unwrap();
    let hash = state.argon.hash(verifier.clone()).await.unwrap();
    state
        .db
        .set_recovery_key(&user.id, &hash, "legacy-package", 1)
        .unwrap();
    if let Some(data) = &escrow {
        let sealed = state.secrets.seal(data.to_string().as_bytes());
        assert!(state.db.set_identity_backup(&user.id, &sealed).unwrap());
    }
    if strict {
        state
            .db
            .set_backup_mode(&user.id, RecoveryMode::Strict)
            .unwrap();
    }
    let code = "TEST-ABCD-EFGH-IJKL";
    state
        .db
        .create_recovery_code(
            &user.id,
            &sha256_hex(&normalize_recovery_code(code)),
            &user.id,
            60000,
        )
        .unwrap();
    let http = reqwest::Client::new();
    let mut body = json!({"username":"synthetic","new_password":"synthetic-pass-2","code":code,
        "recovery_key_verifier":verifier});
    for path in ["admin", "key", "exchange"] {
        if path == "exchange" {
            body["revision"] = json!(state.db.security_row(&user.id).unwrap().recovery_revision);
            let key = generate_recovery_key();
            body["recovery"] = json!({"version":2,"confirmed":true,
                "auth_verifier":recovery_auth_verifier(&key).unwrap(),
                "wrapped_backup":wrap_identity_for_recovery_v2(&key,"initial",&[13;32],None,&[]).unwrap()});
        }
        let result: RecoveryResult = http
            .post(format!("http://{addr}/api/auth/recover/{path}"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let get = |route: &str| {
            http.get(format!("http://{addr}/api/account/{route}"))
                .bearer_auth(&result.session.token)
                .send()
        };
        let backup: Value = get("identity-backup")
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let corrupt = !strict && escrow.is_some() && !available;
        assert_eq!(
            get("recovery-state").await.unwrap().status(),
            if corrupt { 409 } else { 200 }
        );
        assert_eq!(result.strict, strict);
        assert_eq!(result.server_backup_available, available, "{path}");
        assert_eq!(
            result.identity_backup.is_some(),
            available && path == "admin"
        );
        assert!(if available {
            Some(&backup) == escrow.as_ref()
        } else {
            backup.is_null()
        });
    }
    handle.abort();
}

#[tokio::test]
async fn escrow_available_only_with_a_valid_server_copy() {
    use base64::Engine;
    let escrow = json!({"device_id":"old","identity_secret":base64::engine::general_purpose::STANDARD.encode([7;32])});
    check_escrow(false, Some(escrow.clone()), true).await;
    check_escrow(true, Some(escrow), false).await;
    check_escrow(false, None, false).await;
}

#[tokio::test]
async fn audit_escrow_rejects_untrimmed_or_oversized_device_ids() {
    use base64::Engine;
    let secret = base64::engine::general_purpose::STANDARD.encode([7; 32]);
    for id in [" old".to_owned(), "я".repeat(65)] {
        check_escrow(
            false,
            Some(json!({"device_id":id,"identity_secret":secret})),
            false,
        )
        .await;
    }
}

#[tokio::test]
async fn escrow_corruption_is_hidden_but_blocks_migration() {
    check_escrow(
        false,
        Some(json!({"device_id":"old","identity_secret":"AQ=="})),
        false,
    )
    .await;
}

#[tokio::test]
async fn v1_prepare_exchange_once_and_reconcile_missing_ack() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = default_test_config(dir.path());
    cfg.test_open_bootstrap = false;
    let (addr, handle, state) = spawn_test_server_with_state(cfg).await.unwrap();
    let user = state.db.get_or_create_user("synthetic").unwrap();
    let old = generate_recovery_key();
    let verifier = recovery_auth_verifier(&old).unwrap();
    let wrapped = wrap_identity_for_recovery(&old, "initial", &[13; 32]).unwrap();
    let hash = state.argon.hash(verifier.clone()).await.unwrap();
    state
        .db
        .set_recovery_key(&user.id, &hash, &wrapped, 1)
        .unwrap();
    let (token, _) = state
        .db
        .create_session(&user.id, "initial", "test")
        .unwrap();
    let http = reqwest::Client::new();
    let post = |path: &str, body: &Value| {
        http.post(format!("http://{addr}/api/{path}"))
            .json(body)
            .send()
    };
    let proof = json!({"username":"synthetic","recovery_key_verifier":verifier,"new_password":"synthetic-pass-2"});
    let prepare = "auth/recover/prepare";
    let exchange = "auth/recover/exchange";
    assert_eq!(
        post(
            "auth/register",
            &json!({"username":"legacy","password":"legacy-pass"})
        )
        .await
        .unwrap()
        .status(),
        426
    );
    assert_eq!(
        post("auth/recover/key", &proof).await.unwrap().status(),
        426
    );
    assert_eq!(
        post(
            "account/recovery-mode",
            &json!({"current_password":"legacy-pass","strict":true})
        )
        .await
        .unwrap()
        .status(),
        426
    );
    let initial: Value = post(prepare, &proof).await.unwrap().json().await.unwrap();
    assert_eq!(initial["version"], 1);
    assert!(initial["wrapped_backup"] == wrapped);
    let new = generate_recovery_key();
    let next = recovery_auth_verifier(&new).unwrap();
    let replacement = wrap_identity_for_recovery_v2(&new, "initial", &[13; 32], None, &[]).unwrap();
    let mut request = proof.clone();
    request["revision"] = initial["revision"].clone();
    request["recovery"] =
        json!({"confirmed":false,"version":2,"auth_verifier":next,"wrapped_backup":replacement});
    assert_eq!(post(exchange, &request).await.unwrap().status(), 400);
    assert!(state.db.session_identity(&token).unwrap().is_some());
    assert!(
        post(prepare, &proof)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
            == initial
    );
    request["recovery"]["confirmed"] = json!(true);
    let mut oversized = request.clone();
    oversized["device_id"] = json!("я".repeat(65));
    let invalid = post(exchange, &oversized).await.unwrap();
    assert_eq!(invalid.status(), 400);
    assert_eq!(
        invalid.json::<Value>().await.unwrap()["code"],
        "bad_request"
    );
    assert!(state.db.session_identity(&token).unwrap().is_some());
    let other = state.db.get_or_create_user("other").unwrap();
    state
        .db
        .create_session(&other.id, "occupied", "service")
        .unwrap();
    let mut conflicting = request.clone();
    conflicting["device_id"] = json!("occupied");
    assert_eq!(post(exchange, &conflicting).await.unwrap().status(), 409);
    assert!(state.db.session_identity(&token).unwrap().is_some());
    assert_eq!(
        post(prepare, &proof)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        initial
    );
    let (a, b) = tokio::join!(post(exchange, &request), post(exchange, &request));
    let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    codes.sort();
    assert!(matches!(codes, [200, 401 | 409]), "{codes:?}");
    assert!(state.db.session_identity(&token).unwrap().is_none());
    assert_eq!(post(prepare, &proof).await.unwrap().status(), 401);
    let mut new_proof = proof;
    new_proof["recovery_key_verifier"] = json!(next);
    assert_eq!(
        post("auth/recover/key", &new_proof).await.unwrap().status(),
        426
    );
    let committed: Value = post(prepare, &new_proof)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed["version"], 2);
    assert!(committed["wrapped_backup"] == replacement);
    let sealed = state.secrets.seal(&[21; 20]);
    state.db.set_totp_secret(&user.id, &sealed).unwrap();
    let code = messeger_server::security::normalize_backup_code("TEST-ABCD-EFGH");
    let code_hash = messeger_server::security::sha256_hex(&code);
    assert!(state
        .db
        .enable_totp(&user.id, &sealed, 0, &[code_hash])
        .unwrap());
    request["revision"] = json!(state.db.security_row(&user.id).unwrap().recovery_revision);
    request["recovery_key_verifier"] = json!(next);
    let final_key = generate_recovery_key();
    request["recovery"]["auth_verifier"] = json!(recovery_auth_verifier(&final_key).unwrap());
    request["recovery"]["wrapped_backup"] =
        json!(wrap_identity_for_recovery_v2(&final_key, "initial", &[13; 32], None, &[]).unwrap());
    assert_eq!(post(exchange, &request).await.unwrap().status(), 401);
    assert_eq!(post(prepare, &new_proof).await.unwrap().status(), 200);
    request["second_factor"] = json!(code);
    assert_eq!(post(exchange, &request).await.unwrap().status(), 200);
    assert_eq!(
        state.db.security_row(&user.id).unwrap().backup_codes_left,
        0
    );
    handle.abort();
}
