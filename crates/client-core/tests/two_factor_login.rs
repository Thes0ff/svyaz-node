//! Native client 2FA login on a clean profile retries the same challenge
//! without the fresh identity proof after `identity_already_bound`.

use messeger_client_core::{Engine, EngineConfig, LoginOutcome};
use messeger_server::api::default_test_config;
use messeger_server::security;
use messeger_server::spawn_test_server;
use std::path::Path;

const PASSWORD: &str = "password-123";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

#[tokio::test]
async fn native_login_two_factor_retries_conflict_and_rejects_spent_backup_code() {
    let server_dir = tempfile::tempdir().unwrap();
    let (addr, handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .unwrap();
    let url = format!("http://{addr}");
    let alice_dir = tempfile::tempdir().unwrap();
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let user = alice.register("alice", PASSWORD, None, None).await.unwrap();

    let setup = alice.totp_setup(PASSWORD).await.unwrap();
    let secret = security::base32_decode(&setup.secret_base32).unwrap();
    let code = security::totp_code(&secret, messeger_shared::now_ms());
    let enabled = alice.totp_enable(&code).await.unwrap();
    let backup = enabled.backup_codes[0].clone();

    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh = engine(fresh_dir.path(), "fresh", url.clone());
    let LoginOutcome::TwoFactor { challenge_token } = fresh.login("alice", PASSWORD).await.unwrap()
    else {
        panic!("expected 2FA challenge");
    };
    let logged_in = fresh
        .login_two_factor(&challenge_token, &backup)
        .await
        .expect("client retries without identity proof");
    assert_eq!(logged_in.id, user.id);
    assert_eq!(fresh.security_status().await.unwrap().backup_codes_left, 7);

    let second_dir = tempfile::tempdir().unwrap();
    let second = engine(second_dir.path(), "second", url);
    let LoginOutcome::TwoFactor { challenge_token } =
        second.login("alice", PASSWORD).await.unwrap()
    else {
        panic!("expected 2FA challenge");
    };
    assert!(second
        .login_two_factor(&challenge_token, &backup)
        .await
        .is_err());
    handle.abort();
}
