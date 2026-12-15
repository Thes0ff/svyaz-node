//! Stage 8.7: opaque push-token storage, endpoint validation and cleanup when
//! an installation's session is revoked. The relay never learns anything about
//! the notification content, only the token and its platform.

use messeger_server::api::default_test_config;
use messeger_server::db::Db;
use messeger_server::spawn_test_server;
use messeger_shared::{LoginRequest, LoginResponse, PushTokenRequest, RegisterRequest};
use reqwest::StatusCode;

const PASSWORD: &str = "password-123";

async fn register(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    device_id: &str,
) -> LoginResponse {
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
            public_key: Some(format!("{device_id}-key")),
            invite_code: None,
            device_name: Some(device_id.to_string()),
            device_id: Some(device_id.to_string()),
        })
        .send()
        .await
        .expect("register request");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("register json")
}

async fn login(
    client: &reqwest::Client,
    base: &str,
    username: &str,
    device_id: &str,
) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/login"))
        .json(&LoginRequest {
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: username.to_string(),
            password: PASSWORD.to_string(),
            public_key: Some(format!("{device_id}-key")),
            device_name: Some(device_id.to_string()),
            device_id: Some(device_id.to_string()),
            no_device: false,
        })
        .send()
        .await
        .expect("login request");
    assert!(resp.status().is_success(), "login: {}", resp.status());
    resp.json().await.expect("login json")
}

fn token_body(platform: &str, token: &str) -> PushTokenRequest {
    PushTokenRequest {
        platform: platform.to_string(),
        token: token.to_string(),
        sandbox: true,
    }
}

#[tokio::test]
async fn push_tokens_are_stored_rejected_and_removed_with_the_session() {
    let dir = tempfile::tempdir().expect("server dir");
    let config = default_test_config(dir.path());
    let db_path = dir.path().join("server.db");
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let phone = register(&client, &base, "alice", "alice-phone").await;
    let laptop = login(&client, &base, "alice", "alice-laptop").await;

    // Unknown platforms are rejected with 400, empty tokens too.
    let bad = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&phone.token)
        .json(&token_body("windows", "token"))
        .send()
        .await
        .expect("bad platform request");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let empty = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&phone.token)
        .json(&token_body("ios", "   "))
        .send()
        .await
        .expect("empty token request");
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    // A valid iOS token lands in `device_push_tokens` for the session's device.
    let ok = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&phone.token)
        .json(&token_body("ios", "apns-token-1"))
        .send()
        .await
        .expect("push token request");
    assert!(ok.status().is_success(), "push token: {}", ok.status());

    {
        let db = Db::open(&db_path).expect("open db");
        let tokens = db.push_tokens_for_user(&phone.user.id).expect("tokens");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].device_id, "alice-phone");
        assert_eq!(tokens[0].platform, "ios");
        assert_eq!(tokens[0].token, "apns-token-1");
        assert!(tokens[0].sandbox);
    }

    // Re-registering replaces the token instead of adding a second row.
    let replaced = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&phone.token)
        .json(&token_body("ios", "apns-token-2"))
        .send()
        .await
        .expect("replace request");
    assert!(replaced.status().is_success());
    {
        let db = Db::open(&db_path).expect("open db");
        let tokens = db.push_tokens_for_user(&phone.user.id).expect("tokens");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].token, "apns-token-2");
    }

    // Revoke the phone's session from the laptop. `close_session` must delete the
    // token with it, otherwise a revoked phone keeps receiving blind pushes.
    let sessions: serde_json::Value = client
        .get(format!("{base}/api/auth/sessions"))
        .bearer_auth(&laptop.token)
        .send()
        .await
        .expect("list sessions")
        .json()
        .await
        .expect("sessions json");
    let phone_session = sessions
        .as_array()
        .expect("sessions array")
        .iter()
        .find(|session| session["is_current"] == false)
        .expect("other session");
    let session_id = phone_session["id"]
        .as_str()
        .expect("session id")
        .to_string();

    let revoked = client
        .delete(format!("{base}/api/auth/sessions/{session_id}"))
        .bearer_auth(&laptop.token)
        .send()
        .await
        .expect("revoke request");
    assert!(revoked.status().is_success());

    {
        let db = Db::open(&db_path).expect("open db");
        let tokens = db.push_tokens_for_user(&phone.user.id).expect("tokens");
        assert!(tokens.is_empty(), "revoked device must lose its token");
    }

    // The laptop can still register and explicitly delete its own token.
    let laptop_push = client
        .post(format!("{base}/api/devices/push-token"))
        .bearer_auth(&laptop.token)
        .json(&token_body("android", "fcm-token"))
        .send()
        .await
        .expect("laptop push token");
    assert!(laptop_push.status().is_success());
    let deleted = client
        .delete(format!("{base}/api/devices/push-token"))
        .bearer_auth(&laptop.token)
        .send()
        .await
        .expect("delete push token");
    assert!(deleted.status().is_success());
    {
        let db = Db::open(&db_path).expect("open db");
        let tokens = db.push_tokens_for_user(&laptop.user.id).expect("tokens");
        assert!(tokens.is_empty());
    }
}

#[tokio::test]
async fn push_token_requires_authentication() {
    let dir = tempfile::tempdir().expect("server dir");
    let config = default_test_config(dir.path());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{base}/api/devices/push-token"))
        .json(&token_body("ios", "token"))
        .send()
        .await
        .expect("anonymous request");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
