//! Dedicated test executable: configure the test public key before starting the node.
use messeger_server::{api::default_test_config, spawn_test_server};
use messeger_shared::LoginResponse;
use serde_json::{json, Value};
use std::process::Command;

fn cli(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[tokio::test]
async fn perk_profile_roundtrip() {
    let keys = tempfile::tempdir().unwrap();
    let path = keys.path().join("perk.key");
    let path = path.to_str().unwrap();
    let public = cli(&["perk-keygen", "--out", path]);
    std::env::set_var("SVYAZ_PERK_PUBKEY_B64", public);
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle) = spawn_test_server(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{addr}/api");
    let client = reqwest::Client::new();
    let login: LoginResponse = client
        .post(format!("{base}/auth/register"))
        .json(&json!({"username":"alice","password":"password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let patch = |token: &str| {
        client
            .patch(format!("{base}/users/me/perk"))
            .bearer_auth(&login.token)
            .json(&json!({"token":token}))
    };
    let token = cli(&[
        "perk-issue",
        "--key",
        path,
        "--tier",
        "spark",
        "--subject",
        &login.user.id,
        "--days",
        "1",
    ]);
    let active: Value = patch(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active["perk_tier"], "spark");
    assert!(active["perk_expires_at"].is_i64());
    assert!(!active.to_string().contains(&token));
    assert_eq!(patch("invalid").send().await.unwrap().status(), 400);
    let me: Value = client
        .get(format!("{base}/me"))
        .bearer_auth(&login.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me, active);
    let cleared: Value = patch("").send().await.unwrap().json().await.unwrap();
    assert_eq!(cleared, serde_json::to_value(login.user).unwrap());
    handle.abort();
}
