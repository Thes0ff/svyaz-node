//! Stage 8.6 access control: invite-only registration with a bootstrap
//! exception for the very first account, shareable invite links, the public
//! landing page and the administrator's user list.
//!
//! These drive the real axum router, exactly like a browser opening the link
//! and a fresh client posting the registration form.

use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{
    AdminUserDto, ChatMemberDevice, CreateInviteRequest, InviteCodeInfo, InviteValidation,
    LoginResponse, RegisterRequest, ServerInfoResponse, DEEP_LINK_SCHEME,
};
use reqwest::StatusCode;

const PASSWORD: &str = "password-123";
const PUBLIC_URL: &str = "https://chat.example";

fn register_body(username: &str) -> RegisterRequest {
    RegisterRequest {
        accepted_legal_version: None,
        identity_pubkey: None,
        identity_bind_timestamp: None,
        identity_bind_signature: None,
        username: username.to_string(),
        password: PASSWORD.to_string(),
        display_name: None,
        public_key: Some(format!("{username}-key")),
        invite_code: None,
        device_name: Some("test-device".to_string()),
        device_id: Some(format!("{username}-device")),
    }
}

async fn register(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    invite: Option<&str>,
) -> reqwest::Response {
    let mut body = register_body(username);
    body.invite_code = invite.map(str::to_string);
    client
        .post(format!("{base}/api/auth/register"))
        .json(&body)
        .send()
        .await
        .expect("register request")
}

async fn register_ok(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    invite: Option<&str>,
) -> LoginResponse {
    let resp = register(client, base, username, invite).await;
    assert!(
        resp.status().is_success(),
        "register {username}: {}",
        resp.status()
    );
    resp.json().await.expect("register json")
}

#[tokio::test]
async fn invite_only_bootstrap_links_and_admin_access() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.require_invite = true;
    config.public_url = PUBLIC_URL.to_string();
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Empty database: the login screen shows the registration fields instead of
    // asking for an invite.
    let info: ServerInfoResponse = client
        .get(format!("{base}/api/server-info"))
        .send()
        .await
        .expect("server info")
        .json()
        .await
        .expect("server info json");
    assert!(info.bootstrap_open, "empty server bootstraps openly");
    assert!(!info.invite_required, "no invite needed for the first user");

    // The first account is the administrator and needs no link.
    let admin = register_ok(&client, &base, "admin", None).await;
    assert!(admin.user.is_server_admin);

    // From now on registration is closed without a valid invite.
    let info: ServerInfoResponse = client
        .get(format!("{base}/api/server-info"))
        .send()
        .await
        .expect("server info")
        .json()
        .await
        .expect("server info json");
    assert!(!info.bootstrap_open);
    assert!(info.invite_required);

    let blocked = register(&client, &base, "bob", None).await;
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);

    // Administrator creates a labelled multi-use, 24h link.
    let created: InviteCodeInfo = client
        .post(format!("{base}/api/admin/invites"))
        .bearer_auth(&admin.token)
        .json(&CreateInviteRequest {
            max_uses: Some(5),
            ttl_hours: Some(24),
            label: Some("Для Димы".to_string()),
        })
        .send()
        .await
        .expect("create invite")
        .json()
        .await
        .expect("invite json");
    assert_eq!(created.label, "Для Димы");
    assert_eq!(created.max_uses, 5);
    assert_eq!(created.uses, 0);
    assert!(!created.revoked);
    assert!(created.expires_at.is_some());
    assert_eq!(
        created.invite_url,
        format!("{PUBLIC_URL}/invite/{}", created.code)
    );
    assert_eq!(
        created.deep_link,
        format!("{DEEP_LINK_SCHEME}://invite/{}", created.code)
    );

    // The public validation endpoint reports a live link and rejects garbage.
    let valid: InviteValidation = client
        .get(format!("{base}/api/invites/validate/{}", created.code))
        .send()
        .await
        .expect("validate")
        .json()
        .await
        .expect("validate json");
    assert!(valid.valid, "fresh invite is valid");
    let invalid: InviteValidation = client
        .get(format!("{base}/api/invites/validate/NOPE0000"))
        .send()
        .await
        .expect("validate bad")
        .json()
        .await
        .expect("validate bad json");
    assert!(!invalid.valid);
    assert!(invalid.reason.is_some());

    // The browser landing page offers the app deep link and the copy button.
    let page = client
        .get(format!("{base}/invite/{}", created.code))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("invite page");
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(
        page.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let html = page.text().await.expect("page text");
    assert!(html.contains("Открыть в приложении"), "deep link button");
    assert!(
        html.contains(&format!("{DEEP_LINK_SCHEME}://invite/{}", created.code)),
        "deep link href"
    );
    assert!(
        html.contains("Скопировать ссылку-приглашение"),
        "copy button"
    );
    assert!(
        html.contains(&format!("{PUBLIC_URL}/invite/{}", created.code)),
        "shareable link"
    );

    // Pasting the whole browser URL into the registration form works too: the
    // server extracts the code from `https://…/invite/CODE`.
    let bob = register_ok(
        &client,
        &base,
        "bob",
        Some(&format!("{PUBLIC_URL}/invite/{}", created.code)),
    )
    .await;
    assert!(!bob.user.is_server_admin);
    assert_eq!(bob.device_id, "bob-device");

    // The administrator sees both accounts and who invited whom.
    let users: Vec<AdminUserDto> = client
        .get(format!("{base}/api/admin/users"))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("admin users")
        .json()
        .await
        .expect("admin users json");
    assert_eq!(users.len(), 2);
    let admin_row = users.iter().find(|u| u.username == "admin").expect("admin");
    assert!(admin_row.is_server_admin);
    let bob_row = users.iter().find(|u| u.username == "bob").expect("bob");
    assert_eq!(
        bob_row.invited_by_code.as_deref(),
        Some(created.code.as_str())
    );

    // The device list backs the “active devices” settings section.
    let devices: Vec<ChatMemberDevice> = client
        .get(format!("{base}/api/auth/devices"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("devices")
        .json()
        .await
        .expect("devices json");
    assert!(devices.iter().any(|d| d.device_id == "bob-device"));

    // Regular accounts cannot reach the admin endpoints.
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
    let forbidden_users = client
        .get(format!("{base}/api/admin/users"))
        .bearer_auth(&bob.token)
        .send()
        .await
        .expect("non-admin users");
    assert_eq!(forbidden_users.status(), StatusCode::FORBIDDEN);

    // Revoking kills the link: validation fails, registration is refused and the
    // landing page switches to the “invalid” card.
    let revoked = client
        .delete(format!("{base}/api/admin/invites/{}", created.code))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("revoke");
    assert!(revoked.status().is_success());
    let after: InviteValidation = client
        .get(format!("{base}/api/invites/validate/{}", created.code))
        .send()
        .await
        .expect("validate revoked")
        .json()
        .await
        .expect("validate revoked json");
    assert!(!after.valid);
    let rejected = register(&client, &base, "charlie", Some(&created.code)).await;
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    let page = client
        .get(format!("{base}/invite/{}", created.code))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("revoked page")
        .text()
        .await
        .expect("revoked page text");
    assert!(page.contains("Приглашение недействительно"));

    // Revoking an unknown code is a 404, not a silent success.
    let missing = client
        .delete(format!("{base}/api/admin/invites/NOPE0000"))
        .bearer_auth(&admin.token)
        .send()
        .await
        .expect("revoke missing");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unlimited_invite_has_no_expiry() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.require_invite = true;
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let admin = register_ok(&client, &base, "admin", None).await;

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
    assert!(invite.expires_at.is_none(), "null ttl means no expiry");
    assert_eq!(invite.max_uses, 1, "default is a single use");
}
