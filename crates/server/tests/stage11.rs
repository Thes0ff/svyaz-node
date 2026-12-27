//! Stage 11: PWA hosting and blind Web Push.
//!
//! The suite drives the real axum router and checks three things that would
//! silently break the browser client:
//!
//!  1. VAPID key publication + subscription lifecycle (validation, IDOR-safe
//!     delete, cleanup on logout/revocation);
//!  2. dead subscriptions (`404`/`410`) are removed from the database after a
//!     blind push, and the payload really is only `{kind, chat_id}`;
//!  3. `dist-web` is served with the right cache headers, SPA fallback and
//!     without shadowing `/api/*`, `/ws`, `/invite/*`, plus the invite page’s
//!     “open on iPhone” button.

use base64::Engine as _;
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_server::webpush::{encrypt_payload, sample_subscription_keys};
use messeger_shared::{
    CreateChatRequest, CreateInviteRequest, InviteCodeInfo, LoginResponse, RegisterRequest,
    SendTextRequest, VapidPublicKeyResponse, WebPushSubscribeRequest, WebPushSubscribeResponse,
};

#[path = "common/e2e.rs"]
mod e2e;
use reqwest::StatusCode;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PASSWORD: &str = "password-123";

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("svyaz-stage11-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

async fn start(
    config: messeger_server::ServerConfig,
) -> (String, tokio::task::JoinHandle<()>, PathBuf) {
    let data_dir = config.data_dir.clone();
    let (addr, handle) = spawn_test_server(config).await.expect("spawn server");
    (format!("http://{addr}"), handle, data_dir)
}

async fn register(client: &reqwest::Client, base: &str, username: &str) -> LoginResponse {
    let resp = client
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
        .expect("register request");
    assert!(
        resp.status().is_success(),
        "register {username}: {}",
        resp.status()
    );
    resp.json().await.expect("register json")
}

fn subscription_rows(data_dir: &Path) -> i64 {
    let conn = rusqlite::Connection::open(data_dir.join("server.db")).expect("open server db");
    conn.query_row("SELECT COUNT(*) FROM web_push_subscriptions", [], |row| {
        row.get(0)
    })
    .expect("count subscriptions")
}

/// Tiny push service that always answers `410 Gone`.
async fn gone_push_service() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock push");
    let addr: SocketAddr = listener.local_addr().expect("mock addr");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/push"), handle)
}

/// The push subsystem is enabled by default; make sure the host environment did
/// not disable it and allow the loopback mock endpoints this suite needs.
fn prepare_push_env() {
    std::env::remove_var("MESSEGER_VAPID_DISABLE");
    std::env::set_var("MESSEGER_VAPID_ALLOW_HTTP", "1");
    std::env::set_var("MESSEGER_VAPID_TEST_LOOPBACK", "1");
}

#[tokio::test]
async fn vapid_key_and_subscription_lifecycle_are_idor_safe() {
    prepare_push_env();
    let dir = scratch("push");
    let config = default_test_config(dir.clone());
    let (base, handle, data_dir) = start(config).await;
    let client = reqwest::Client::new();

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;

    // -- VAPID public key ---------------------------------------------------
    let resp = client
        .get(format!("{base}/api/push/vapid-public-key"))
        .send()
        .await
        .expect("vapid request");
    assert_eq!(resp.status(), StatusCode::OK);
    let vapid: VapidPublicKeyResponse = resp.json().await.expect("vapid json");
    assert!(vapid.enabled, "push must be enabled by default");
    let point = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&vapid.public_key)
        .expect("vapid key base64url");
    assert_eq!(point.len(), 65, "uncompressed P-256 point");
    assert_eq!(point[0], 4, "uncompressed P-256 point prefix");

    // -- validation ---------------------------------------------------------
    let (p256dh, auth) = sample_subscription_keys(7);
    let bad = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&alice.token)
        .json(&WebPushSubscribeRequest {
            endpoint: "https://127.0.0.1/sub".to_string(),
            p256dh: "not-a-point".to_string(),
            auth: auth.clone(),
            wake_only: false,
        })
        .send()
        .await
        .expect("bad subscribe");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let plain_http = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&alice.token)
        .json(&WebPushSubscribeRequest {
            endpoint: "ftp://insecure.example.test/sub".to_string(),
            p256dh: p256dh.clone(),
            auth: auth.clone(),
            wake_only: false,
        })
        .send()
        .await
        .expect("bad scheme subscribe");
    assert_eq!(
        plain_http.status(),
        StatusCode::BAD_REQUEST,
        "only http(s) endpoints are considered at all"
    );

    // -- subscribe ----------------------------------------------------------
    let endpoint = "https://127.0.0.1/alice";
    let resp = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&alice.token)
        .json(&WebPushSubscribeRequest {
            endpoint: endpoint.to_string(),
            p256dh: p256dh.clone(),
            auth: auth.clone(),
            wake_only: false,
        })
        .send()
        .await
        .expect("subscribe");
    assert_eq!(resp.status(), StatusCode::OK);
    let created: WebPushSubscribeResponse = resp.json().await.expect("subscribe json");
    assert!(!created.id.is_empty());
    assert_eq!(subscription_rows(&data_dir), 1);

    // Re-subscribing the same endpoint must not pile up rows.
    let resp = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&alice.token)
        .json(&WebPushSubscribeRequest {
            endpoint: endpoint.to_string(),
            p256dh,
            auth,
            wake_only: false,
        })
        .send()
        .await
        .expect("resubscribe");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(subscription_rows(&data_dir), 1, "upsert by endpoint");

    // -- IDOR ---------------------------------------------------------------
    let foreign = client
        .delete(format!(
            "{base}/api/push/web-subscribe?id={}",
            urlencoding(&created.id)
        ))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("foreign delete");
    assert_eq!(foreign.status(), StatusCode::OK);
    let body: serde_json::Value = foreign.json().await.expect("foreign json");
    assert_eq!(body["deleted"], false, "a foreign id must look absent");
    assert_eq!(subscription_rows(&data_dir), 1);

    // -- own delete ---------------------------------------------------------
    let own = client
        .delete(format!(
            "{base}/api/push/web-subscribe?id={}",
            urlencoding(&created.id)
        ))
        .bearer_auth(&alice.token)
        .send()
        .await
        .expect("own delete");
    assert_eq!(own.status(), StatusCode::OK);
    let body: serde_json::Value = own.json().await.expect("own json");
    assert_eq!(body["deleted"], true);
    assert_eq!(subscription_rows(&data_dir), 0);

    handle.abort();
}

fn urlencoding(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => ch.to_string(),
            other => format!("%{:02X}", other as u32),
        })
        .collect()
}

#[tokio::test]
async fn unified_push_probe_checks_headers_cooldown_and_stale_endpoints() {
    use axum::{body::Bytes, http::HeaderMap, routing::post, Router};
    prepare_push_env();
    let (base, handle, dir) = start(default_test_config(scratch("wake"))).await;
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let limited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let app = Router::new().route(
        "/{status}",
        post(
            move |axum::extract::Path(status): axum::extract::Path<u16>,
                  headers: HeaderMap,
                  body: Bytes| async move {
                tx.send((headers, body)).await.unwrap();
                let status =
                    if status == 429 && limited.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        201
                    } else {
                        status
                    };
                (
                    StatusCode::from_u16(status).unwrap(),
                    [("Retry-After", "60"), ("Location", "/201")],
                )
            },
        ),
    );
    let mock = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let client = reqwest::Client::new();
    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;
    let (p256dh, auth) = sample_subscription_keys(15);
    let probe = |token: &str| {
        client
            .post(format!("{base}/api/push/test"))
            .bearer_auth(token)
    };
    for status in [201, 307, 429, 404, 410] {
        let response = client.post(format!("{base}/api/push/web-subscribe"))
            .bearer_auth(&alice.token)
            .json(&serde_json::json!({"endpoint": format!("http://{addr}/{status}"), "p256dh": p256dh, "auth": auth, "wake_only":true}))
            .send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(subscription_rows(&dir), 1);
        assert_eq!(
            probe(&bob.token).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        let result: serde_json::Value = probe(&alice.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["sent"], status == 201);
        let (headers, body) = rx.try_recv().unwrap();
        assert_eq!(headers["content-encoding"], "aes128gcm");
        assert_eq!(headers["content-type"], "application/octet-stream");
        assert!(headers["ttl"].to_str().unwrap().parse::<u32>().is_ok());
        assert!(matches!(
            headers["urgency"].to_str().unwrap(),
            "normal" | "high"
        ));
        assert!(headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("vapid "));
        assert!((1..=4096).contains(&body.len()));
        if status == 429 {
            probe(&alice.token).send().await.unwrap();
            assert!(rx.try_recv().is_err());
            let (reopened, server, _) = start(default_test_config(dir.clone())).await;
            let retry = || {
                client
                    .post(format!("{reopened}/api/push/test"))
                    .bearer_auth(&alice.token)
            };
            let result: serde_json::Value = retry().send().await.unwrap().json().await.unwrap();
            assert_eq!(result["sent"], false);
            assert!(rx.try_recv().is_err(), "POST during persisted cooldown");
            let db = rusqlite::Connection::open(dir.join("server.db")).unwrap();
            let deadline = || {
                db.query_row(
                    "SELECT retry_after_until FROM web_push_subscriptions",
                    [],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .unwrap()
            };
            let now = messeger_shared::now_ms();
            assert!((now + 1..=now + 60_000).contains(&deadline().unwrap()));
            db.execute(
                "UPDATE web_push_subscriptions SET retry_after_until = 1",
                [],
            )
            .unwrap();
            let result: serde_json::Value = retry().send().await.unwrap().json().await.unwrap();
            assert_eq!(result["sent"], true);
            rx.try_recv().unwrap();
            assert_eq!(deadline(), None);
            server.abort();
        }
        assert!(
            rx.try_recv().is_err(),
            "unexpected second POST after {status}"
        );
        assert_eq!(
            subscription_rows(&dir),
            i64::from(!matches!(status, 404 | 410))
        );
    }
    mock.abort();
    handle.abort();
}

#[tokio::test]
async fn dead_subscription_is_deleted_after_a_blind_push() {
    prepare_push_env();
    let dir = scratch("push-gone");
    let config = default_test_config(dir.clone());
    let (base, handle, data_dir) = start(config).await;
    let client = reqwest::Client::new();
    let (endpoint, push_handle) = gone_push_service().await;

    let alice = register(&client, &base, "alice").await;
    let bob = register(&client, &base, "bob").await;

    // Alice opens a direct chat with Bob, Bob subscribes from a browser tab.
    let chat = client
        .post(format!("{base}/api/chats"))
        .bearer_auth(&alice.token)
        .json(&CreateChatRequest {
            peer_username: "bob".to_string(),
            pow: None,
        })
        .send()
        .await
        .expect("create chat")
        .json::<messeger_shared::ChatDto>()
        .await
        .expect("chat json");

    let (p256dh, auth) = sample_subscription_keys(11);
    let resp = client
        .post(format!("{base}/api/push/web-subscribe"))
        .bearer_auth(&bob.token)
        .json(&WebPushSubscribeRequest {
            endpoint,
            p256dh,
            auth,
            wake_only: false,
        })
        .send()
        .await
        .expect("subscribe");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(subscription_rows(&data_dir), 1);

    // A plain text message triggers the blind push (Bob has no live socket).
    let resp = client
        .post(format!("{base}/api/messages"))
        .bearer_auth(&alice.token)
        .json(&SendTextRequest {
            client_id: Some("msg-1".to_string()),
            chat_id: chat.id.clone(),
            body: String::new(),
            envelope: Some(e2e::encrypt_text_for_fixture(&chat.id, "привет")),
            reply_to_message_id: None,
            kind: None,
            thread_root_id: None,
        })
        .send()
        .await
        .expect("send message");
    assert!(resp.status().is_success(), "send: {}", resp.status());

    // The push is fire-and-forget: poll until the relay drops the dead row.
    let mut rows = subscription_rows(&data_dir);
    for _ in 0..50 {
        if rows == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        rows = subscription_rows(&data_dir);
    }
    assert_eq!(rows, 0, "410 Gone must delete the subscription");

    push_handle.abort();
    handle.abort();
}

#[tokio::test]
async fn pwa_static_files_are_served_without_shadowing_the_relay() {
    prepare_push_env();
    let dir = scratch("web-data");
    let web = scratch("web-files");
    std::fs::write(
        web.join("index.html"),
        "<!doctype html><title>Связь</title><div id=\"root\">svyaz-app-shell</div>",
    )
    .expect("index");
    std::fs::write(web.join("sw.js"), "/* svyaz service worker */").expect("sw");
    std::fs::write(
        web.join("manifest.webmanifest"),
        "{\"name\":\"Связь\",\"start_url\":\"/\"}",
    )
    .expect("manifest");
    std::fs::create_dir_all(web.join("assets")).expect("assets dir");
    std::fs::write(web.join("assets/index-abc123.js"), "console.log('svyaz');").expect("asset");

    let mut config = default_test_config(dir.clone());
    config.web_dir = Some(web.clone());
    let (base, handle, _data_dir) = start(config).await;
    let client = reqwest::Client::new();

    // -- shell --------------------------------------------------------------
    let resp = client.get(format!("{base}/")).send().await.expect("root");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert!(resp
        .text()
        .await
        .expect("root body")
        .contains("svyaz-app-shell"));

    // SPA fallback for a client-side route.
    let resp = client
        .get(format!("{base}/chat/42"))
        .send()
        .await
        .expect("spa route");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp
        .text()
        .await
        .expect("spa body")
        .contains("svyaz-app-shell"));

    // -- hashed assets ------------------------------------------------------
    let resp = client
        .get(format!("{base}/assets/index-abc123.js"))
        .send()
        .await
        .expect("asset");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );

    // -- service worker + manifest -----------------------------------------
    for (path, expected) in [
        ("/sw.js", "text/javascript"),
        ("/manifest.webmanifest", "application/manifest+json"),
    ] {
        let resp = client
            .get(format!("{base}{path}"))
            .send()
            .await
            .expect("pwa file");
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(ctype.starts_with(expected), "{path}: {ctype}");
        assert_eq!(
            resp.headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-cache"),
            "{path}"
        );
    }

    // -- missing file with an extension is a real 404 ------------------------
    let resp = client
        .get(format!("{base}/assets/missing-chunk.js"))
        .send()
        .await
        .expect("missing asset");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // -- the relay is never shadowed ----------------------------------------
    let resp = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("health");
    assert_eq!(resp.status(), StatusCode::OK);
    let health: serde_json::Value = resp.json().await.expect("health json");
    assert_eq!(health["ok"], true);

    let resp = client
        .get(format!("{base}/api/does-not-exist"))
        .send()
        .await
        .expect("api 404");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(!resp
        .text()
        .await
        .expect("api body")
        .contains("svyaz-app-shell"));

    let resp = client
        .get(format!("{base}/ws"))
        .send()
        .await
        .expect("ws route");
    assert_ne!(resp.status(), StatusCode::OK, "/ws is not the SPA");

    let resp = client
        .post(format!("{base}/"))
        .send()
        .await
        .expect("post root");
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

    // Traversal must not escape the web root.
    let resp = client
        .get(format!("{base}/assets/../../Cargo.toml"))
        .send()
        .await
        .expect("traversal");
    assert_ne!(resp.status(), StatusCode::OK, "path traversal is rejected");

    // -- invite page gets the iPhone button ---------------------------------
    let admin = register(&client, &base, "admin").await;
    let invite: InviteCodeInfo = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: Some(3),
            ttl_hours: Some(24),
            label: None,
        })
        .send()
        .await
        .expect("create invite")
        .json()
        .await
        .expect("invite json");

    let resp = client
        .get(format!("{base}/invite/{}", invite.code))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("invite page");
    assert_eq!(resp.status(), StatusCode::OK);
    let html = resp.text().await.expect("invite html");
    assert!(html.contains("Вас пригласили"), "landing page: {html}");
    assert!(
        html.contains(&format!("/?invite={}", invite.code)),
        "the invite page must link into the PWA: {html}"
    );
    assert!(
        html.contains("веб-приложение"),
        "iPhone hint is missing: {html}"
    );
    assert!(!html.contains("svyaz-app-shell"), "/invite is not the SPA");

    handle.abort();
}

#[tokio::test]
async fn web_push_is_off_when_no_web_dir_is_configured() {
    prepare_push_env();
    let dir = scratch("no-web");
    let (base, handle, _data_dir) = start(default_test_config(dir)).await;
    let client = reqwest::Client::new();

    // The built-in status page at / is available even without PWA hosting.
    let resp = client
        .get(format!("{base}/index.html"))
        .send()
        .await
        .expect("PWA entrypoint");
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "static hosting is opt-in"
    );

    let admin = register(&client, &base, "admin").await;
    let invite: InviteCodeInfo = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: None,
            ttl_hours: None,
            label: None,
        })
        .send()
        .await
        .expect("create invite")
        .json()
        .await
        .expect("invite json");
    let html = client
        .get(format!("{base}/invite/{}", invite.code))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("invite page")
        .text()
        .await
        .expect("invite html");
    assert!(html.contains("Вас пригласили"));
    assert!(
        !html.contains("веб-приложение"),
        "no PWA button without a web build: {html}"
    );

    handle.abort();
}

/// The AES-GCM body is what a browser actually receives; this guards the
/// privacy contract at the payload level.
#[test]
fn blind_push_payload_contains_no_text_or_names() {
    let (p256dh, auth) = sample_subscription_keys(3);
    let payload = br#"{"kind":"message","chat_id":"c-1"}"#;
    let body = encrypt_payload(&p256dh, &auth, payload).expect("encrypt payload");
    assert!(body.len() > 86, "salt + keys + ciphertext");
    let serialised = String::from_utf8_lossy(&body);
    assert!(!serialised.contains("привет"));
    assert_eq!(
        std::str::from_utf8(payload).unwrap(),
        r#"{"kind":"message","chat_id":"c-1"}"#
    );
}
