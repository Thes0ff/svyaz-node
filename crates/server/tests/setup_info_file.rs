//! Stage 1C — machine-readable first-run state for the desktop sidecar.
//!
//! The laptop client starts the node with `--setup-info-file <PATH>` and reads
//! the JSON instead of scraping an ASCII QR code. These tests pin the whole
//! lifecycle: a fresh node publishes `url`/`node_id`/`setup_token`, and claiming
//! the administrator rewrites the file without the token.

use base64::Engine as _;
use messeger_server::api::default_test_config;
use messeger_server::setup::SetupInfo;
use messeger_server::spawn_test_server_with_state;
use messeger_shared::{LoginResponse, RegisterRequest, SetupClaimRequest};
use std::path::Path;
use std::time::Duration;

const PASSWORD: &str = "password-123";

fn setup_claim_v2_body(request: SetupClaimRequest) -> serde_json::Value {
    let mut body = serde_json::to_value(request).expect("serialize setup request");
    body["recovery"] = serde_json::json!({
        "version": 2,
        "auth_verifier": base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        "wrapped_backup": base64::engine::general_purpose::STANDARD.encode([9u8; 64]),
        "confirmed": true,
    });
    body
}

fn recovery_v2_body(mut body: serde_json::Value) -> serde_json::Value {
    body["recovery"] = serde_json::json!({
        "version": 2,
        "auth_verifier": base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        "wrapped_backup": base64::engine::general_purpose::STANDARD.encode([9u8; 64]),
        "confirmed": true,
    });
    body
}

#[tokio::test]
async fn register_v2_creates_strict_recovery_in_the_account_transaction() {
    let dir = tempfile::tempdir().expect("server dir");
    let config = default_test_config(dir.path());
    let (addr, _handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");
    let request = RegisterRequest {
        username: "new-user".to_string(),
        password: PASSWORD.to_string(),
        display_name: None,
        public_key: None,
        invite_code: None,
        device_name: Some("first device".to_string()),
        device_id: None,
        identity_pubkey: None,
        identity_bind_timestamp: None,
        identity_bind_signature: None,
        accepted_legal_version: None,
    };
    let response: LoginResponse = reqwest::Client::new()
        .post(format!("http://{addr}/api/auth/register-v2"))
        .json(&recovery_v2_body(
            serde_json::to_value(request).expect("serialize registration"),
        ))
        .send()
        .await
        .expect("register request")
        .json()
        .await
        .expect("register response");
    let security = state
        .db
        .security_row(&response.user.id)
        .expect("recovery row");
    assert_eq!(security.backup_mode, messeger_shared::RecoveryMode::Strict);
    assert_eq!(security.recovery_version, 2);
    assert_eq!(security.recovery_revision, 1);
    assert!(security.recovery_auth_hash.is_some());
    assert!(security.recovery_wrapped.is_some());
}

async fn wait_for_info(path: &Path, predicate: impl Fn(&SetupInfo) -> bool) -> SetupInfo {
    for _ in 0..100 {
        if let Some(info) = std::fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<SetupInfo>(&raw).ok())
        {
            if predicate(&info) {
                return info;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "setup info file never matched the expected state: {}",
        path.display()
    );
}

#[tokio::test]
async fn public_url_is_advertised_in_setup_info_and_local_network() {
    let dir = tempfile::tempdir().expect("server dir");
    let info_path = dir.path().join("profiles").join("local-server-setup.json");
    let mut config = default_test_config(dir.path());
    config.public_url = "http://203.0.113.7:8088/".to_string();
    config.setup_info_file = Some(info_path.clone());
    let (addr, _handle, _state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");

    let info = wait_for_info(&info_path, |info| info.setup_required).await;
    assert_eq!(info.url, "http://203.0.113.7:8088");

    let body: serde_json::Value = reqwest::get(format!("http://{addr}/api/node/local-network"))
        .await
        .expect("local network")
        .json()
        .await
        .expect("local network json");
    assert_eq!(body["reachability"], "public_configured");
    assert_eq!(body["public_url"], "http://203.0.113.7:8088");
    assert_eq!(body["external_url"], "http://203.0.113.7:8088");
    assert!(
        body["vpn_urls"].is_array(),
        "vpn_urls is additive in the JSON"
    );
}

#[tokio::test]
async fn setup_info_file_is_written_and_cleared_after_claim() {
    let dir = tempfile::tempdir().expect("server dir");
    let info_path = dir.path().join("profiles").join("local-server-setup.json");
    let mut config = default_test_config(dir.path());
    // The advertised URL is the LAN one in production; a test cannot depend on
    // the runner's Wi-Fi, so pin it.
    config.public_url = "http://192.168.1.50:8088".to_string();
    config.setup_info_file = Some(info_path.clone());

    let (addr, _handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");

    let ready = wait_for_info(&info_path, |info| info.setup_required).await;
    assert_eq!(ready.url, "http://192.168.1.50:8088");
    assert_eq!(ready.node_id, state.node.node_id());
    assert_eq!(ready.node_name, messeger_server::DEFAULT_NODE_NAME);
    assert_eq!(ready.version, messeger_shared::SERVER_VERSION);
    let token = ready.setup_token.expect("fresh node publishes a token");
    assert!(!token.is_empty());

    // A valid JSON file is written with owner-only permissions on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&info_path)
            .expect("info metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the bootstrap token is owner-readable only");
    }

    let client = reqwest::Client::new();
    let claims: LoginResponse = client
        .post(format!("http://{addr}/api/setup/claim-v2"))
        .json(&setup_claim_v2_body(SetupClaimRequest {
            setup_token: token.clone(),
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        }))
        .send()
        .await
        .expect("claim request")
        .json()
        .await
        .expect("claim response");
    assert_eq!(claims.user.username, "owner");
    let security = state
        .db
        .security_row(&claims.user.id)
        .expect("recovery row");
    assert_eq!(security.backup_mode, messeger_shared::RecoveryMode::Strict);
    assert_eq!(security.recovery_version, 2);
    assert_eq!(security.recovery_revision, 1);
    assert!(security.recovery_auth_hash.is_some());
    assert!(security.recovery_wrapped.is_some());

    // The node is configured now: the file must no longer leak the token, and
    // the desktop wizard can see that setup is finished.
    let done = wait_for_info(&info_path, |info| !info.setup_required).await;
    assert!(done.setup_token.is_none());
    assert!(!done.setup_required);
    assert_eq!(done.node_id, ready.node_id);

    // The burned link is rejected, so a stale file cannot create a second admin.
    let status = client
        .post(format!("http://{addr}/api/setup/claim-v2"))
        .json(&setup_claim_v2_body(SetupClaimRequest {
            setup_token: token,
            username: "second".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        }))
        .send()
        .await
        .expect("second claim")
        .status();
    assert_eq!(status.as_u16(), 410);
}

#[tokio::test]
async fn network_status_is_admin_only_and_honest() {
    let dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(dir.path());
    config.public_url = "http://127.0.0.1:8088".to_string();
    let (addr, _handle, state) = spawn_test_server_with_state(config)
        .await
        .expect("spawn test server");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Anonymous callers learn nothing about the LAN/UPnP topology.
    let anonymous = client
        .get(format!("{base}/api/admin/node/network"))
        .send()
        .await
        .expect("anonymous network request");
    assert_eq!(anonymous.status().as_u16(), 401);

    // The desktop sidecar reads the same honest answer from loopback without a
    // session, because its panel must show it before the first admin exists.
    let local = client
        .get(format!("{base}/api/node/local-network"))
        .send()
        .await
        .expect("local network request");
    assert_eq!(local.status().as_u16(), 200);
    let local: serde_json::Value = local.json().await.expect("local network json");
    assert_eq!(local["reachability"], "lan_only");
    assert!(local["external_url"].is_null());

    let token = state.setup_token.clone().expect("bootstrap token");
    let login: LoginResponse = client
        .post(format!("{base}/api/setup/claim"))
        .json(&SetupClaimRequest {
            setup_token: token,
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        })
        .send()
        .await
        .expect("claim request")
        .json()
        .await
        .expect("claim response");

    let response = client
        .get(format!("{base}/api/admin/node/network"))
        .header("Authorization", format!("Bearer {}", login.token))
        .send()
        .await
        .expect("admin network request");
    assert_eq!(response.status().as_u16(), 200);
    let status: serde_json::Value = response.json().await.expect("network json");
    let reachability = status["reachability"].as_str().expect("reachability");
    assert!(
        matches!(
            reachability,
            "lan_only" | "public_upnp" | "cgnat_or_no_upnp"
        ),
        "unexpected reachability: {reachability}"
    );
    // UPnP is off by default, so the node must not claim a public address.
    assert!(status["external_url"].is_null());
    assert_eq!(status["upnp_enabled"], false);
}

#[tokio::test]
async fn setup_info_file_omits_the_token_on_an_established_node() {
    let dir = tempfile::tempdir().expect("server dir");
    let info_path = dir.path().join("setup.json");
    let mut config = default_test_config(dir.path());
    config.public_url = "http://127.0.0.1:8088".to_string();
    config.setup_info_file = Some(info_path.clone());

    let (addr, handle, _state) = spawn_test_server_with_state(config.clone())
        .await
        .expect("first server");
    let token = wait_for_info(&info_path, |info| info.setup_required)
        .await
        .setup_token
        .expect("token");
    reqwest::Client::new()
        .post(format!("http://{addr}/api/setup/claim-v2"))
        .json(&setup_claim_v2_body(SetupClaimRequest {
            setup_token: token,
            username: "owner".to_string(),
            password: PASSWORD.to_string(),
            display_name: None,
            public_key: None,
            device_name: None,
            device_id: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
        }))
        .send()
        .await
        .expect("claim");
    wait_for_info(&info_path, |info| !info.setup_required).await;
    handle.abort();
    std::fs::remove_file(&info_path).expect("drop the old info file");

    // Restarting on the same data dir keeps the node configured and republishes
    // a token-less file (a client that outlives the server must not show a dead
    // setup link after the restart).
    let (_addr, _handle, _state) = spawn_test_server_with_state(config)
        .await
        .expect("second server");
    let after = wait_for_info(&info_path, |info| !info.setup_required).await;
    assert!(after.setup_token.is_none());
    assert!(!after.setup_required);
}
