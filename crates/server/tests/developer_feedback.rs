//! Encrypted developer-feedback receiver and reader API integration tests.

use messeger_crypto::developer_feedback::{
    generate_developer_feedback_keypair, seal_developer_feedback,
};
use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server_with_state, AppState};
use messeger_shared::{
    DeveloperFeedbackKind, DeveloperFeedbackPayload, DeveloperFeedbackRecord,
    DeveloperFeedbackStatus, LoginResponse, RegisterRequest,
};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const PASSWORD: &str = "feedback-test-password-123";
const KEY_ID: &str = "developer-key-1";

fn scratch(tag: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("svyaz-developer-feedback-{tag}-{nonce}"));
    std::fs::create_dir_all(&dir).expect("create test data directory");
    dir
}

fn payload(text: &str) -> DeveloperFeedbackPayload {
    DeveloperFeedbackPayload {
        kind: DeveloperFeedbackKind::Bug,
        text: text.to_string(),
        contact: Some("private-contact@example.test".into()),
        logs: Some("private-log-marker".into()),
        platform: "test-platform".into(),
        app_version: "1.2.4".into(),
    }
}

fn sealed(public: &[u8; 32], text: &str) -> messeger_shared::DeveloperFeedbackEnvelope {
    seal_developer_feedback(public, KEY_ID, &payload(text)).expect("seal feedback payload")
}

async fn start(
    tag: &str,
    enabled: bool,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    std::sync::Arc<AppState>,
    [u8; 32],
) {
    let dir = scratch(tag);
    let (_, public) = generate_developer_feedback_keypair();
    let mut config = default_test_config(dir);
    config.developer_feedback_receiver_enabled = enabled;
    config.developer_feedback_allowed_key_ids = vec![KEY_ID.to_string()];
    config.developer_feedback_reader_user_ids = Vec::new();
    config.developer_feedback_url = Some("https://developers.example.test/feedback".into());
    let (addr, handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("start test server");
    (format!("http://{addr}"), handle, state, public)
}

async fn register(client: &Client, base: &str, username: &str) -> LoginResponse {
    let response = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            invite_code: None,
            device_name: Some(format!("{username}-device")),
            device_id: None,
        })
        .send()
        .await
        .expect("register user");
    assert!(response.status().is_success(), "registration status");
    response.json().await.expect("registration response")
}

async fn submit(
    client: &Client,
    base: &str,
    bearer: Option<&str>,
    envelope: &messeger_shared::DeveloperFeedbackEnvelope,
) -> reqwest::Response {
    let mut request = client
        .post(format!("{base}/api/developer-feedback"))
        .json(envelope);
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    request.send().await.expect("submit developer feedback")
}

#[tokio::test]
async fn receiver_feature_flag_and_encrypted_submission_auth_modes() {
    let client = Client::new();
    let (base, handle, _, public) = start("disabled", false).await;
    assert_eq!(
        submit(&client, &base, None, &sealed(&public, "disabled"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    handle.abort();

    let (base, handle, _, public) = start("enabled", true).await;
    let token = register(&client, &base, "reporter").await.token;
    let guest_token = "x.eyJyb2xlIjoiZ3Vlc3QifQ.x";
    for (auth, text) in [
        (None, "anonymous"),
        (Some(token.as_str()), "signed-in"),
        (Some(guest_token), "guest"),
    ] {
        let response = submit(&client, &base, auth, &sealed(&public, text)).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.expect("created response");
        assert!(body["id"].as_str().is_some_and(|id| !id.is_empty()));
    }
    handle.abort();
}

#[tokio::test]
async fn empty_key_allowlist_fails_closed() {
    let mut config = default_test_config(scratch("no-keys"));
    config.developer_feedback_receiver_enabled = true;
    let (addr, handle, _) = spawn_test_server_with_state(config).await.unwrap();
    let (_, public) = generate_developer_feedback_keypair();
    let response = submit(
        &Client::new(),
        &format!("http://{addr}"),
        None,
        &sealed(&public, "ignored"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    handle.abort();
}

#[tokio::test]
async fn invalid_envelopes_and_oversized_body_are_rejected() {
    let client = Client::new();
    let (base, handle, _, public) = start("validation", true).await;
    let good = sealed(&public, "valid");

    let mut invalid = good.clone();
    invalid.v = 7;
    assert_eq!(
        submit(&client, &base, None, &invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut invalid = good.clone();
    invalid.kid = "unknown-key".into();
    assert_eq!(
        submit(&client, &base, None, &invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut invalid = good.clone();
    invalid.ciphertext = "not base64!".into();
    assert_eq!(
        submit(&client, &base, None, &invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut invalid = good.clone();
    invalid.epk = "AQID".into();
    assert_eq!(
        submit(&client, &base, None, &invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    let response = client
        .post(format!("{base}/api/developer-feedback"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(format!("{{\"text\":\"{}\"}}", "x".repeat(327_681)))
        .send()
        .await
        .expect("oversized request");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    handle.abort();

    let (base, handle, _, public) = start("malformed", true).await;
    for (field, value) in [
        ("nonce", "AQID"),
        ("ciphertext", "AQID"),
        ("text", "unexpected plaintext"),
    ] {
        let mut body = json!(sealed(&public, "valid"));
        body[field] = json!(value);
        let response = client
            .post(format!("{base}/api/developer-feedback"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    handle.abort();
}

#[tokio::test]
async fn submissions_store_only_encrypted_envelope_and_keep_legacy_feedback_routes() {
    let client = Client::new();
    let (base, handle, state, public) = start("storage", true).await;
    let user = register(&client, &base, "submitter").await;
    let response = submit(
        &client,
        &base,
        Some(&user.token),
        &sealed(&public, "plaintext-marker-never-stored"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);

    let conn = rusqlite::Connection::open(state.config.data_dir.join("server.db"))
        .expect("open test database");
    let stored: String = conn
        .query_row(
            "SELECT envelope_json FROM developer_feedback LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("stored encrypted envelope");
    assert!(!stored.contains("plaintext-marker-never-stored"));
    assert!(!stored.contains("private-contact@example.test"));
    assert!(!stored.contains("private-log-marker"));
    let columns = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(developer_feedback)")
            .expect("table info");
        stmt.query_map([], |row| row.get::<_, String>(1))
            .expect("columns")
            .collect::<Result<Vec<_>, _>>()
            .expect("column names")
    };
    assert_eq!(
        columns,
        [
            "id",
            "key_id",
            "envelope_json",
            "status",
            "created_at",
            "resolved_at"
        ]
    );

    // The existing feedback API remains independent and available.
    let old_report = json!({"kind":"bug", "text":"legacy report"});
    let response = client
        .post(format!("{base}/api/feedback"))
        .json(&old_report)
        .send()
        .await
        .expect("legacy feedback POST");
    assert!(response.status().is_success());
    handle.abort();
}

#[tokio::test]
async fn admin_reader_endpoints_require_exact_allowlisted_user_and_support_crud() {
    let client = Client::new();
    let dir = scratch("reader-access");
    let db = messeger_server::db::Db::open(dir.join("server.db")).expect("seed database");
    let (reader, _) = db
        .upsert_user("feedback-reader", None)
        .expect("reader user");
    let (outsider, _) = db
        .upsert_user("feedback-outsider", None)
        .expect("outsider user");
    let (admin, _) = db.upsert_user("owner", None).expect("admin user");
    let conn = rusqlite::Connection::open(dir.join("server.db")).expect("open seeded database");
    conn.execute(
        "UPDATE users SET is_server_admin = 1 WHERE id = ?1",
        rusqlite::params![admin.id],
    )
    .expect("mark admin");
    let (reader_token, _) = db
        .create_session(&reader.id, "reader-device", "reader")
        .expect("reader session");
    let (admin_token, _) = db
        .create_session(&admin.id, "admin-device", "admin")
        .expect("admin session");
    let (outsider_token, _) = db
        .create_session(&outsider.id, "outsider-device", "outsider")
        .expect("outsider session");

    let (_, public) = generate_developer_feedback_keypair();
    let mut config = default_test_config(dir);
    config.developer_feedback_receiver_enabled = true;
    config.developer_feedback_allowed_key_ids = vec![KEY_ID.to_string()];
    config.developer_feedback_reader_user_ids = vec![reader.id.clone()];
    config.developer_feedback_url = Some("https://developers.example.test/feedback".into());
    let (addr, handle, _) = spawn_test_server_with_state(config)
        .await
        .expect("start test server");
    let base = format!("http://{addr}");

    for (token, allowed) in [
        (&reader_token, true),
        (&admin_token, false),
        (&outsider_token, false),
    ] {
        let profile = client
            .get(format!("{base}/api/me"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            profile.get("can_read_developer_feedback"),
            allowed.then_some(&Value::Bool(true))
        );
    }
    for method in ["GET", "PATCH", "DELETE"] {
        let request = match method {
            "GET" => client.get(format!("{base}/api/admin/developer-feedback")),
            "PATCH" => client
                .patch(format!("{base}/api/admin/developer-feedback/missing"))
                .json(&json!({"status":"resolved"})),
            _ => client.delete(format!("{base}/api/admin/developer-feedback/missing")),
        };
        assert_eq!(
            request.send().await.expect("unauthorized request").status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for token in [&admin_token, &outsider_token] {
        for method in ["GET", "PATCH", "DELETE"] {
            let request = match method {
                "GET" => client.get(format!("{base}/api/admin/developer-feedback")),
                "PATCH" => client
                    .patch(format!("{base}/api/admin/developer-feedback/missing"))
                    .json(&json!({"status":"resolved"})),
                _ => client.delete(format!("{base}/api/admin/developer-feedback/missing")),
            };
            let response = request
                .bearer_auth(token)
                .send()
                .await
                .expect("user outside allowlist");
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    let submitted = submit(&client, &base, None, &sealed(&public, "crud marker")).await;
    assert_eq!(submitted.status(), StatusCode::CREATED);
    let id = submitted.json::<Value>().await.expect("created body")["id"]
        .as_str()
        .expect("feedback id")
        .to_string();
    let list_response = client
        .get(format!("{base}/api/admin/developer-feedback"))
        .bearer_auth(&reader_token)
        .send()
        .await
        .expect("allowlisted reader list");
    assert_eq!(list_response.status(), StatusCode::OK);
    let records: Vec<DeveloperFeedbackRecord> = list_response.json().await.expect("record list");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, id);
    assert_eq!(records[0].status, DeveloperFeedbackStatus::New);

    let response = client
        .patch(format!("{base}/api/admin/developer-feedback/{id}"))
        .bearer_auth(&reader_token)
        .json(&json!({"status":"resolved"}))
        .send()
        .await
        .expect("resolve feedback");
    assert_eq!(response.status(), StatusCode::OK);
    let response = client
        .patch(format!("{base}/api/admin/developer-feedback/missing"))
        .bearer_auth(&reader_token)
        .json(&json!({"status":"resolved"}))
        .send()
        .await
        .expect("patch missing feedback");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = client
        .get(format!("{base}/api/admin/developer-feedback"))
        .bearer_auth(&reader_token)
        .send()
        .await
        .expect("read resolved feedback");
    let records: Vec<DeveloperFeedbackRecord> = response.json().await.expect("resolved records");
    assert_eq!(records[0].status, DeveloperFeedbackStatus::Resolved);
    assert!(records[0].resolved_at.is_some());

    let response = client
        .patch(format!("{base}/api/admin/developer-feedback/{id}"))
        .bearer_auth(&reader_token)
        .json(&json!({"status":"new"}))
        .send()
        .await
        .expect("reopen feedback");
    assert_eq!(response.status(), StatusCode::OK);
    let reopened = db.list_developer_feedback(1, 0).unwrap();
    assert_eq!(reopened[0].status, DeveloperFeedbackStatus::New);
    assert_eq!(reopened[0].resolved_at, None);
    let response = client
        .delete(format!("{base}/api/admin/developer-feedback/{id}"))
        .bearer_auth(&reader_token)
        .send()
        .await
        .expect("delete feedback");
    assert_eq!(response.status(), StatusCode::OK);
    let response = client
        .delete(format!("{base}/api/admin/developer-feedback/{id}"))
        .bearer_auth(&reader_token)
        .send()
        .await
        .expect("delete missing feedback");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    handle.abort();
}

#[tokio::test]
async fn public_cors_is_wildcard_without_credentials_and_admin_rejects_arbitrary_origin() {
    let client = Client::new();
    let (base, handle, _, _) = start("cors", true).await;
    let response = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{base}/api/developer-feedback"),
        )
        .header(reqwest::header::ORIGIN, "https://unrelated.example.test")
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(
            reqwest::header::ACCESS_CONTROL_REQUEST_HEADERS,
            "content-type",
        )
        .send()
        .await
        .expect("public preflight");
    assert!(response.status().is_success());
    let allow_origin: Vec<_> = response
        .headers()
        .get_all(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .iter()
        .collect();
    assert_eq!(allow_origin.len(), 1);
    assert_eq!(allow_origin[0], "*");
    assert!(!response
        .headers()
        .contains_key(reqwest::header::ACCESS_CONTROL_ALLOW_CREDENTIALS));

    for path in [
        "/api/admin/feedback",
        "/api/admin/developer-feedback",
        "/api/admin/developer-feedback/any",
    ] {
        let response = client
            .request(reqwest::Method::OPTIONS, format!("{base}{path}"))
            .header(reqwest::header::ORIGIN, "https://unrelated.example.test")
            .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
            .send()
            .await
            .expect("admin preflight");
        assert!(!response
            .headers()
            .contains_key(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }

    let response = client
        .get(format!("{base}/"))
        .header(reqwest::header::ORIGIN, "https://ui.example.test:8443/path")
        .send()
        .await
        .expect("root response");
    let csp = response
        .headers()
        .get("content-security-policy")
        .expect("root CSP header")
        .to_str()
        .expect("CSP header text");
    assert!(!csp
        .split_whitespace()
        .any(|part| part == "*" || part == "https:"));
    assert!(csp
        .split(';')
        .any(|directive| directive.trim().starts_with("connect-src ")
            && directive
                .split_whitespace()
                .any(|token| token == "https://developers.example.test")));
    assert!(!csp.contains("https://ui.example.test:8443"));
    handle.abort();
}

#[tokio::test]
async fn expired_rows_are_purged_and_hard_inbox_cap_rejects_more_rows() {
    let client = Client::new();
    let (base, handle, state, public) = start("quota", true).await;
    let conn =
        rusqlite::Connection::open(state.config.data_dir.join("server.db")).expect("open database");
    let expired = "{\"v\":1,\"kid\":\"old\",\"epk\":\"e\",\"nonce\":\"n\",\"ciphertext\":\"c\"}";
    conn.execute(
        "INSERT INTO developer_feedback(id,key_id,envelope_json,created_at)
         VALUES ('expired','old',?1,?2)",
        rusqlite::params![expired, 1_i64],
    )
    .expect("insert expired row");
    assert!(state.db.list_developer_feedback(100, 0).unwrap().is_empty());
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM developer_feedback", [], |row| {
            row.get(0)
        })
        .expect("count after purge");
    assert_eq!(count, 0);

    conn.execute_batch("BEGIN; WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 2000) INSERT INTO developer_feedback(id,key_id,envelope_json,created_at) SELECT 'cap-'||i,'old','{}',9999999999999 FROM n; COMMIT;")
        .expect("fill hard-cap fixture");
    assert_eq!(
        submit(&client, &base, None, &sealed(&public, "over capacity"))
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    conn.execute(
        "UPDATE developer_feedback SET created_at=1 WHERE id='cap-1'",
        [],
    )
    .unwrap();
    assert_eq!(
        submit(&client, &base, None, &sealed(&public, "after expiry"))
            .await
            .status(),
        StatusCode::CREATED
    );
    handle.abort();
}

#[tokio::test]
async fn legacy_admin_feedback_inbox_remains_available() {
    let client = Client::new();
    let (base, handle, _, _) = start("legacy", true).await;
    let admin = register(&client, &base, "owner").await;
    let response = client
        .get(format!("{base}/api/admin/feedback"))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("legacy feedback inbox");
    assert_eq!(response.status(), StatusCode::OK);
    let inbox = format!("{base}/api/admin/developer-feedback");
    for request in [
        client.get(&inbox),
        client
            .patch(format!("{inbox}/missing"))
            .json(&json!({"status":"new"})),
        client.delete(format!("{inbox}/missing")),
    ] {
        let response = request.bearer_auth(&admin.token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    handle.abort();
}

#[tokio::test]
async fn invalid_attempts_count_toward_the_five_per_ten_minutes_limit() {
    let client = Client::new();
    let (base, handle, _, public) = start("attempt-limit", true).await;
    let mut invalid = sealed(&public, "invalid attempt");
    invalid.v = 99;
    for attempt in 0..5 {
        assert_eq!(
            submit(&client, &base, None, &invalid).await.status(),
            StatusCode::BAD_REQUEST,
            "invalid attempt {attempt}"
        );
    }
    assert_eq!(
        submit(&client, &base, None, &sealed(&public, "sixth attempt"))
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    handle.abort();
}
