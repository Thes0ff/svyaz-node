//! Stage 6: node legal documents (Terms of Use / Privacy Policy), the
//! acceptance gate on registration and the operator-triggered update check.
//!
//! Everything runs against real listeners: the legal documents are fetched
//! from `/api/node/legal`, the update manifest is served by a tiny local mock
//! HTTP listener, so no test needs the internet.

use messeger_server::api::default_test_config;
use messeger_server::{spawn_test_server_with_state, ServerConfig};
use messeger_shared::LoginResponse;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

async fn register_admin(client: &Client, base: &str) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({
            "username": "stage6admin",
            "password": "password-123",
            "device_name": "stage6-host",
            "device_id": "stage6-host",
        }))
        .send()
        .await
        .expect("register admin");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("login response")
}

fn legal_patch() -> Value {
    json!({
        "terms_markdown": "# Условия\n\nОператор узла отвечает за этот сервер.\nАвтор ПО не является оператором.",
        "privacy_markdown": "# Приватность\n\nСервер хранит только маршрутизацию и шифртекст.",
        "contact": "abuse@example.org",
        "require_acceptance": true,
    })
}

#[tokio::test]
async fn legal_documents_are_public_versioned_and_audited() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = register_admin(&client, &base).await.token;

    // The default RU templates are public and do not require acceptance.
    let initial: Value = client
        .get(format!("{base}/api/node/legal"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["require_acceptance"], false);
    assert!(initial["terms_markdown"]
        .as_str()
        .unwrap()
        .contains("Связь"));
    assert!(initial["privacy_markdown"]
        .as_str()
        .unwrap()
        .contains("Связь"));
    let first_version = initial["version"].as_u64().unwrap();
    assert!(first_version >= 1);

    // Anonymous writes are refused.
    assert!(!client
        .patch(format!("{base}/api/admin/legal"))
        .json(&legal_patch())
        .send()
        .await
        .unwrap()
        .status()
        .is_success());

    let saved: Value = client
        .patch(format!("{base}/api/admin/legal"))
        .bearer_auth(&token)
        .json(&legal_patch())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["contact"], "abuse@example.org");
    assert_eq!(saved["require_acceptance"], true);
    assert!(saved["version"].as_u64().unwrap() > first_version);

    // The signed node profile carries the legal summary, and a changed body
    // moves the version and the profile signature.
    let info: Value = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["legal"]["version"], saved["version"]);
    assert_eq!(info["legal"]["require_acceptance"], true);
    assert_eq!(info["legal"]["has_terms"], true);
    let profile_signature = info["profile_signature"].as_str().unwrap().to_string();
    assert!(!profile_signature.is_empty());

    client
        .patch(format!("{base}/api/admin/legal"))
        .bearer_auth(&token)
        .json(&json!({"terms_markdown": "# Условия\n\nНовая редакция."}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after: Value = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(after["legal"]["version"], info["legal"]["version"]);
    assert_ne!(after["profile_signature"], info["profile_signature"]);

    // Admin documents are returned in full (the body never appears publicly).
    let admin_docs: Value = client
        .get(format!("{base}/api/admin/legal"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(admin_docs["terms_markdown"]
        .as_str()
        .unwrap()
        .contains("Новая редакция"));

    let log: Vec<Value> = client
        .get(format!("{base}/api/admin/audit-log?limit=10"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(log.iter().any(|entry| entry["action"] == "legal.update"));
    task.abort();
}

#[tokio::test]
async fn registration_requires_the_current_legal_version() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let admin = register_admin(&client, &base).await;
    let path = format!("{base}/api/admin/legal");
    let mut docs = legal_patch();
    docs["processing_markdown"] = json!("Отдельное согласие");
    let saved: Value = client
        .patch(&path)
        .bearer_auth(&admin.token)
        .json(&docs)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let version = saved["version"].as_u64().unwrap();

    let register = |body: Value| {
        let url = format!("{base}/api/auth/register");
        let client = client.clone();
        async move { client.post(url).json(&body).send().await.unwrap() }
    };

    // Missing and stale versions are refused before anything is created.
    for accepted in [Value::Null, json!(version.saturating_sub(1))] {
        let resp = register(json!({
            "username": "newcomer",
            "password": "password-123",
            "device_name": "phone",
            "device_id": "phone",
            "accepted_legal_version": accepted,
        }))
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "legal_acceptance_required");
    }

    let checks = json!({"terms":true,"privacy":true,"processing":true});
    for missing in ["terms", "privacy", "processing"] {
        let mut partial = checks.clone();
        partial[missing] = json!(false);
        let response = register(json!({"username":"newcomer","password":"password-123",
            "accepted_legal_version":version,"checks":partial}))
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let created: Value = register(json!({
        "username": "newcomer",
        "password": "password-123",
        "device_name": "phone",
        "device_id": "phone",
        "accepted_legal_version": version,
        "checks": checks,
    }))
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(created["user"]["legal_accepted_version"], version);
    let user_token = created["token"].as_str().unwrap().to_string();
    assert!(created["user"]["legal_accepted_at"].as_i64().unwrap() > 0);
    let db = rusqlite::Connection::open(state.config.data_dir.join("server.db")).unwrap();
    let count: i64 = db.query_row(
        "SELECT COUNT(DISTINCT document) FROM legal_consents WHERE user_id=?1 AND version=?2 AND accepted_at=?3",
        rusqlite::params![created["user"]["id"].as_str().unwrap(), saved["version"].as_i64().unwrap(), created["user"]["legal_accepted_at"].as_i64().unwrap()],
        |r| r.get(0)).unwrap();
    assert_eq!(count, 3);

    // A stale accept is refused; the current one is recorded.
    let stale = client
        .post(format!("{base}/api/account/accept-legal"))
        .bearer_auth(&user_token)
        .json(&json!({"version": version.saturating_sub(1)}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let body: Value = stale.json().await.unwrap();
    assert_eq!(body["code"], "legal_version_mismatch");

    let accepted: Value = client
        .post(format!("{base}/api/account/accept-legal"))
        .bearer_auth(&user_token)
        .json(&json!({"version": version, "checks": checks}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(accepted["legal_accepted_version"], version);
    task.abort();
}

#[tokio::test]
async fn legal_round_trips_through_the_admin_pack() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let admin = register_admin(&client, &base).await.token;
    let pack_url = format!("{base}/api/admin/pack/export");
    let legal_url = format!("{base}/api/admin/legal");

    client
        .patch(&legal_url)
        .bearer_auth(&admin)
        .json(&legal_patch())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mut pack: Value = client
        .get(&pack_url)
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pack["legal"]["contact"], "abuse@example.org");
    let exported_legal = pack["legal"].clone();

    // A stage-5 export has no `legal` key: importing it must not wipe the
    // operator's current documents with templates.
    pack.as_object_mut().unwrap().remove("legal");
    client
        .patch(&legal_url)
        .bearer_auth(&admin)
        .json(&json!({"contact": "security@example.org"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{base}/api/admin/pack/import"))
        .bearer_auth(&admin)
        .json(&pack)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let kept: Value = client
        .get(&legal_url)
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(kept["contact"], "security@example.org");

    // A full export/import restores the exact legal state.
    pack["legal"] = exported_legal;
    client
        .post(format!("{base}/api/admin/pack/import"))
        .bearer_auth(&admin)
        .json(&pack)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let restored: Value = client
        .get(&legal_url)
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(restored["contact"], "abuse@example.org");
    task.abort();
}

/// Serve one JSON body on a local TCP listener and shut down after the request.
async fn mock_manifest(body: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0u8; 2048];
            let _ = socket.read(&mut buffer).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        }
    });
    format!("http://{addr}/latest.json")
}

async fn node_with_feed(
    dir: &std::path::Path,
    feed: Option<String>,
) -> (String, tokio::task::JoinHandle<()>) {
    let mut config: ServerConfig = default_test_config(dir);
    config.update_feed_url = feed;
    // The mock listener is on loopback, which the production filter rejects.
    config.update_allow_private_net = true;
    let (addr, task, _) = spawn_test_server_with_state(config).await.unwrap();
    (format!("http://{addr}"), task)
}

#[tokio::test]
async fn update_check_reports_versions_and_rejects_unsafe_feeds() {
    let latest = format!(
        "{}.{}.0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR").parse::<u32>().unwrap() + 1
    );
    let manifest = json!({
        "version": latest,
        "notes": "Правовые документы и независимые обновления",
        "server": {
            "version": latest,
            "url": format!("https://github.com/Thes0ff/svyaz-node/releases/download/v{latest}/svyaz-server-linux-x86_64"),
            "sha256": "a".repeat(64),
        }
    })
    .to_string();
    let feed = mock_manifest(manifest).await;
    let dir = tempfile::tempdir().unwrap();
    let (base, task) = node_with_feed(dir.path(), Some(feed)).await;
    let client = Client::new();
    let token = register_admin(&client, &base).await.token;

    let check: Value = client
        .get(format!("{base}/api/admin/update-check"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check["current_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(check["latest_version"], latest);
    assert_eq!(check["update_available"], true);
    assert!(check["release_url"]
        .as_str()
        .unwrap()
        .starts_with("https://"));
    assert_eq!(check["sha256"], "a".repeat(64));
    task.abort();

    // Same version → no update.
    let same = json!({"version": env!("CARGO_PKG_VERSION")}).to_string();
    let feed = mock_manifest(same).await;
    let dir = tempfile::tempdir().unwrap();
    let (base, task) = node_with_feed(dir.path(), Some(feed)).await;
    let client = Client::new();
    let token = register_admin(&client, &base).await.token;
    let check: Value = client
        .get(format!("{base}/api/admin/update-check"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check["update_available"], false);
    task.abort();

    // Plain HTTP and loopback/private addresses are refused until an operator
    // explicitly enables the development escape hatch.
    for feed in [
        Some("http://example.org/latest.json".to_string()),
        Some("https://127.0.0.1/latest.json".to_string()),
        Some("https://10.1.2.3/latest.json".to_string()),
        Some("https://user:pass@example.org/latest.json".to_string()),
        None,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut config: ServerConfig = default_test_config(dir.path());
        config.update_feed_url = feed.clone();
        config.update_allow_private_net = false;
        let (addr, task, _) = spawn_test_server_with_state(config).await.unwrap();
        let base = format!("http://{addr}");
        let client = Client::new();
        let token = register_admin(&client, &base).await.token;
        let resp = client
            .get(format!("{base}/api/admin/update-check"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "feed {feed:?} must be rejected"
        );
        task.abort();
    }

    // The check is admin-only and is never performed on its own.
    let dir = tempfile::tempdir().unwrap();
    let (base, task) = node_with_feed(dir.path(), None).await;
    let client = Client::new();
    let user = register_admin(&client, &base).await;
    assert_eq!(
        client
            .get(format!("{base}/api/admin/update-check"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let member: Value = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({
            "username": "plain",
            "password": "password-123",
            "device_name": "phone",
            "device_id": "plain-phone",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        client
            .get(format!("{base}/api/admin/update-check"))
            .bearer_auth(member["token"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let _ = user.token;
    task.abort();
}
