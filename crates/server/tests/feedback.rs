//! «Жалобы и предложения»: `POST /api/feedback` (signed in and anonymous),
//! validation/size limits, per-IP and per-user rate limits, and the admin inbox
//! (`GET /api/admin/feedback`, `PATCH /api/admin/feedback/:id`).

use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_server::FEEDBACK_RATE_MAX;
use messeger_shared::{
    FeedbackCreated, FeedbackKind, FeedbackReportDto, FeedbackRequest, FeedbackStatusRequest,
    LoginResponse, RegisterRequest, FEEDBACK_MAX_LOGS, FEEDBACK_MAX_TEXT,
};
use reqwest::StatusCode;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const PASSWORD: &str = "password-123";

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("svyaz-feedback-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

async fn start(tag: &str) -> (String, tokio::task::JoinHandle<()>) {
    let (addr, handle) = spawn_test_server(default_test_config(scratch(tag)))
        .await
        .expect("spawn server");
    (format!("http://{addr}"), handle)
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
    assert!(resp.status().is_success(), "register {username}");
    resp.json().await.expect("register json")
}

fn report(kind: FeedbackKind, text: &str) -> FeedbackRequest {
    FeedbackRequest {
        kind,
        text: text.to_string(),
        contact: None,
        logs: None,
        platform: Some("Тест".into()),
        app_version: Some("0.1.2".into()),
    }
}

async fn send(
    client: &reqwest::Client,
    base: &str,
    token: Option<&str>,
    body: &FeedbackRequest,
) -> reqwest::Response {
    let mut req = client
        .post(format!("{base}/api/feedback"))
        .header("Accept-Language", "en")
        .json(body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    req.send().await.expect("feedback request")
}

async fn inbox(client: &reqwest::Client, base: &str, token: &str) -> reqwest::Response {
    client
        .get(format!("{base}/api/admin/feedback"))
        .bearer_auth(token)
        .send()
        .await
        .expect("inbox request")
}

#[tokio::test]
async fn signed_in_and_anonymous_reports_reach_the_admin_inbox() {
    let (base, handle) = start("flow").await;
    let client = reqwest::Client::new();
    let admin = register(&client, &base, "owner").await;
    let user = register(&client, &base, "bob").await;

    // Signed in, with logs and contact.
    let mut bug = report(FeedbackKind::Bug, "  Не отправляется видео  ");
    bug.contact = Some("bob@example.com".into());
    bug.logs = Some("[ws] online\n[http] 500 /api/chats".into());
    let resp = send(&client, &base, Some(&user.token), &bug).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let created: FeedbackCreated = resp.json().await.expect("created json");
    assert!(!created.id.is_empty());

    // Anonymous (login screen) — and a stale token is treated as anonymous.
    let resp = send(
        &client,
        &base,
        None,
        &report(FeedbackKind::Suggestion, "Тёмная тема"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(
        &client,
        &base,
        Some("not-a-real-token"),
        &report(FeedbackKind::Complaint, "Спам в группе"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Only the server admin can read the inbox.
    assert_eq!(
        inbox(&client, &base, &user.token).await.status(),
        StatusCode::FORBIDDEN
    );
    let unauth = client
        .get(format!("{base}/api/admin/feedback"))
        .send()
        .await
        .expect("unauth inbox");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let list: Vec<FeedbackReportDto> = inbox(&client, &base, &admin.token)
        .await
        .json()
        .await
        .expect("inbox json");
    assert_eq!(list.len(), 3);
    let mine = list
        .iter()
        .find(|r| r.id == created.id)
        .expect("signed-in report");
    assert_eq!(mine.kind, FeedbackKind::Bug);
    assert_eq!(mine.text, "Не отправляется видео", "text is trimmed");
    assert_eq!(mine.username.as_deref(), Some("bob"));
    assert_eq!(mine.contact.as_deref(), Some("bob@example.com"));
    assert!(mine.logs.as_deref().unwrap_or("").contains("[ws] online"));
    assert_eq!(mine.status, "new");
    let anon: Vec<_> = list.iter().filter(|r| r.user_id.is_none()).collect();
    assert_eq!(anon.len(), 2, "anonymous reports carry no user");

    // Resolve, then re-open.
    let patch = |status: &str| {
        client
            .patch(format!("{base}/api/admin/feedback/{}", created.id))
            .bearer_auth(&admin.token)
            .json(&FeedbackStatusRequest {
                status: status.to_string(),
            })
            .send()
    };
    assert_eq!(
        patch("resolved").await.expect("patch").status(),
        StatusCode::OK
    );
    let list: Vec<FeedbackReportDto> = inbox(&client, &base, &admin.token)
        .await
        .json()
        .await
        .expect("inbox json");
    let resolved = list.iter().find(|r| r.id == created.id).expect("report");
    assert_eq!(resolved.status, "resolved");
    assert!(resolved.resolved_at.is_some());
    assert_eq!(
        list.last().map(|r| r.id.as_str()),
        Some(created.id.as_str()),
        "resolved reports sort after new ones"
    );
    assert_eq!(patch("new").await.expect("patch").status(), StatusCode::OK);
    assert_eq!(
        patch("deleted").await.expect("patch").status(),
        StatusCode::BAD_REQUEST
    );

    // A regular user cannot change the status; an unknown id is 404.
    let resp = client
        .patch(format!("{base}/api/admin/feedback/{}", created.id))
        .bearer_auth(&user.token)
        .json(&FeedbackStatusRequest {
            status: "resolved".into(),
        })
        .send()
        .await
        .expect("patch as user");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = client
        .patch(format!("{base}/api/admin/feedback/missing"))
        .bearer_auth(&admin.token)
        .json(&FeedbackStatusRequest {
            status: "resolved".into(),
        })
        .send()
        .await
        .expect("patch missing");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    handle.abort();
}

#[tokio::test]
async fn feedback_validates_size_and_kind() {
    let (base, handle) = start("limits").await;
    let client = reqwest::Client::new();
    let admin = register(&client, &base, "owner").await;

    let resp = send(&client, &base, None, &report(FeedbackKind::Bug, "   ")).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let long = "я".repeat(FEEDBACK_MAX_TEXT + 1);
    let resp = send(&client, &base, None, &report(FeedbackKind::Bug, &long)).await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let resp = client
        .post(format!("{base}/api/feedback"))
        .json(&serde_json::json!({ "kind": "spam", "text": "x" }))
        .send()
        .await
        .expect("bad kind");
    assert!(resp.status().is_client_error(), "unknown kind is rejected");

    // Oversized logs are cut to the newest part instead of failing the report.
    let mut big = report(FeedbackKind::Bug, "Большой лог");
    big.logs = Some(format!("{}END", "x".repeat(FEEDBACK_MAX_LOGS)));
    let resp = send(&client, &base, Some(&admin.token), &big).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let list: Vec<FeedbackReportDto> = inbox(&client, &base, &admin.token)
        .await
        .json()
        .await
        .expect("inbox json");
    let logs = list[0].logs.as_deref().expect("logs kept");
    assert!(logs.len() <= FEEDBACK_MAX_LOGS);
    assert!(logs.ends_with("END"), "the newest part survives");

    handle.abort();
}

#[tokio::test]
async fn feedback_is_rate_limited_per_ip() {
    let (base, handle) = start("rate").await;
    let client = reqwest::Client::new();
    let _admin = register(&client, &base, "owner").await;

    for i in 0..FEEDBACK_RATE_MAX {
        let resp = send(
            &client,
            &base,
            None,
            &report(FeedbackKind::Suggestion, &format!("идея {i}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "report {i}");
    }
    let resp = send(
        &client,
        &base,
        None,
        &report(FeedbackKind::Suggestion, "ещё одна"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp.headers().contains_key("retry-after"));
    let body: serde_json::Value = resp.json().await.expect("error json");
    assert!(body["message"]
        .as_str()
        .unwrap_or("")
        .contains("Too many attempts"));

    handle.abort();
}
