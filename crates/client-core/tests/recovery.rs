//! Stage 10: password recovery and privacy modes, driven through a real client.
//!
//! * Legacy server mode: the server keeps an encrypted copy of the first device's
//!   identity, so an administrator-issued reset code restores the whole history
//!   even on a brand-new installation.
//! * “Maximum privacy” (strict) mode: that copy is deleted. An administrator
//!   reset then only restores the account, while the personal recovery key (or an
//!   already signed-in device) is required to read old messages.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::RecoveryMode;
use std::path::Path;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

const PASSWORD: &str = "password-123";
const NEW_PASSWORD: &str = "password-reset-1";

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn setup() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    String,
    Engine,
    Engine,
    String,
) {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let alice_dir = tempfile::tempdir().expect("alice dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");
    let alice = engine(alice_dir.path(), "alice", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());
    alice
        .register("alice", PASSWORD, None, None)
        .await
        .expect("alice register");
    bob.register("bob", PASSWORD, None, None)
        .await
        .expect("bob register");

    let chat = alice.create_chat("bob").await.expect("chat");
    bob.sync_all().await.expect("bob sync");
    let secret = "сообщение до сброса пароля".to_string();
    let old = bob.send_text(&chat.id, &secret, None).await.expect("send");
    alice.sync_all().await.expect("alice sync");
    assert_eq!(
        alice
            .message(&old.id)
            .unwrap()
            .and_then(|m| m.body)
            .as_deref(),
        Some(secret.as_str())
    );

    // Keep the profile tempdirs alive for the duration of the test.
    (server_dir, alice_dir, bob_dir, url, alice, bob, old.id)
}

#[tokio::test]
async fn admin_reset_in_legacy_server_mode_restores_history_on_a_clean_device() {
    let (_server, _alice_dir, _bob_dir, url, alice, _bob, message_id) = setup().await;
    let original_device = alice.device_id();
    let original_key = alice.identity_public_key();
    let alice_id = alice.current_user().expect("alice user").id;

    // The first device escrowed its identity during registration.
    let status = alice.security_status().await.expect("status");
    assert_eq!(status.backup_mode, RecoveryMode::Server);

    let code = alice
        .admin_issue_recovery_code(&alice_id)
        .await
        .expect("issue recovery code");
    assert_eq!(code.code.len(), 19);

    // A completely fresh installation ("clean device") recovers.
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_recovered", url);
    let outcome = fresh
        .recover_with_admin_code("alice", &code.code, NEW_PASSWORD)
        .await
        .expect("recover");
    assert!(
        outcome.restored_identity,
        "the escrow must restore identity"
    );
    assert!(!outcome.strict);
    assert_eq!(fresh.device_id(), original_device);
    assert_eq!(fresh.identity_public_key(), original_key);

    fresh.sync_all().await.expect("fresh sync");
    let restored = fresh
        .message(&message_id)
        .expect("message lookup")
        .expect("old message present");
    assert_eq!(
        restored.body.as_deref(),
        Some("сообщение до сброса пароля"),
        "normal-mode admin reset keeps the whole history readable"
    );
}

#[tokio::test]
async fn strict_mode_admin_reset_needs_the_personal_recovery_key() {
    let (_server, _alice_dir, _bob_dir, url, alice, _bob, message_id) = setup().await;
    let alice_id = alice.current_user().expect("alice user").id;

    let recovery_key = Engine::generate_recovery_key();
    assert_eq!(recovery_key.split('-').count(), 8);
    let status = alice
        .set_recovery_mode(true, PASSWORD, Some(&recovery_key), true)
        .await
        .expect("strict mode");
    assert_eq!(status.backup_mode, RecoveryMode::Strict);

    // An administrator reset still restores the account…
    let code = alice
        .admin_issue_recovery_code(&alice_id)
        .await
        .expect("issue code");
    let fresh_dir = tempfile::tempdir().expect("fresh dir");
    let fresh = engine(fresh_dir.path(), "alice_strict_admin", url.clone());
    let outcome = fresh
        .recover_with_admin_code("alice", &code.code, NEW_PASSWORD)
        .await
        .expect("admin recovery");
    assert!(outcome.strict);
    assert!(
        !outcome.restored_identity,
        "strict mode has no server-side identity copy"
    );
    fresh.sync_all().await.expect("fresh sync");
    let undecryptable = fresh
        .message(&message_id)
        .expect("lookup")
        .expect("message row arrives without the key");
    assert!(
        undecryptable.body.is_none(),
        "without the identity the old body stays encrypted"
    );

    // …but only the personal recovery key opens the old history.
    let keyed_dir = tempfile::tempdir().expect("keyed dir");
    let keyed = engine(keyed_dir.path(), "alice_strict_key", url);
    let recovered = keyed
        .recover_with_key(
            &Engine::generate_recovery_key(),
            "alice",
            &recovery_key,
            "password-third-1",
            "",
        )
        .await
        .expect("key recovery");
    assert!(recovered.restored_identity);
    assert!(recovered.strict);
    assert!(
        recovered.new_recovery_key.is_none(),
        "replacement already saved before exchange"
    );

    keyed.sync_all().await.expect("keyed sync");
    let decrypted = keyed
        .message(&message_id)
        .expect("lookup")
        .expect("message present");
    assert_eq!(
        decrypted.body.as_deref(),
        Some("сообщение до сброса пароля"),
        "the personal recovery key restores the old history"
    );
}

#[tokio::test]
async fn strict_setup_and_registration_preserve_device_and_bound_root() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = default_test_config(dir.path());
    cfg.test_open_bootstrap = false;
    let (addr, handle, state) = messeger_server::spawn_test_server_with_state(cfg)
        .await
        .unwrap();
    let url = format!("http://{addr}");
    for name in ["owner", "member"] {
        let profile = tempfile::tempdir().unwrap();
        let first = engine(profile.path(), name, url.clone());
        let key = Engine::generate_recovery_key();
        let user = if name == "owner" {
            let token = state.setup_token.as_deref().unwrap();
            assert!(first
                .setup_claim(token, name, PASSWORD, None)
                .await
                .is_err());
            assert!(first
                .setup_claim_with_recovery(token, name, PASSWORD, None, "")
                .await
                .is_err());
            assert_eq!(state.db.count_users().unwrap(), 0);
            first
                .setup_claim_with_recovery(token, name, PASSWORD, None, &key)
                .await
                .unwrap()
        } else {
            assert!(first.register(name, PASSWORD, None, None).await.is_err());
            first
                .register_with_recovery(name, PASSWORD, None, None, None, Default::default(), &key)
                .await
                .unwrap()
        };
        let row = state.db.security_row(&user.id).unwrap();
        assert_eq!(row.backup_mode, RecoveryMode::Strict);
        assert!(row.identity_backup.is_none());
        let device = first.identity_public_key();
        let root = first.identity_root_public_key();
        drop(first);
        drop(profile);
        let clean = tempfile::tempdir().unwrap();
        let next = engine(clean.path(), "new", url.clone());
        next.recover_with_key(
            &Engine::generate_recovery_key(),
            name,
            &key,
            NEW_PASSWORD,
            "",
        )
        .await
        .unwrap();
        assert_eq!(next.identity_public_key(), device);
        assert_eq!(next.identity_root_public_key(), root);
    }
    handle.abort();
}

#[tokio::test]
async fn migrate_on_second_device_then_recover_twice_without_original_devices() {
    let (_server, alice_dir, _bob_dir, url, alice, _bob, message_id) = setup().await;
    let original = alice.device_id();
    drop(alice);
    drop(alice_dir);
    let dir = tempfile::tempdir().unwrap();
    let second = engine(dir.path(), "second", url.clone());
    second.login("alice", PASSWORD).await.unwrap();
    assert_ne!(second.device_id(), original);
    let key = Engine::generate_recovery_key();
    assert!(second
        .set_recovery_mode(true, PASSWORD, Some(&key), false)
        .await
        .is_err());
    assert_eq!(
        second.security_status().await.unwrap().backup_mode,
        RecoveryMode::Server
    );
    second
        .set_recovery_mode(true, PASSWORD, Some(&key), true)
        .await
        .unwrap();
    assert!(!second.adopt_escrow_for_history().await.unwrap());
    drop(second);
    drop(dir);
    let mut previous = key;
    for (profile, password) in [("third", NEW_PASSWORD), ("fourth", "another-password")] {
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh = engine(fresh_dir.path(), profile, url.clone());
        let replacement = Engine::generate_recovery_key();
        let result = fresh
            .recover_with_key(&replacement, "alice", &previous, password, "")
            .await
            .unwrap();
        assert!(result.strict && result.restored_identity);
        fresh.sync_all().await.unwrap();
        assert_eq!(
            fresh.message(&message_id).unwrap().unwrap().body.as_deref(),
            Some("сообщение до сброса пароля")
        );
        // The recovered historical key belongs only to this node and user.
        fresh.logout().unwrap();
        assert!(fresh
            .db()
            .get_setting("recovery_history")
            .unwrap()
            .is_none());
        fresh.login("alice", password).await.unwrap();
        let raw = fresh.db().get_setting("recovery_history").unwrap().unwrap();
        let history: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(history.as_array().unwrap().len(), 1);
        assert!(history[0]["device_id"] == original);
        previous = replacement;
    }
}

#[derive(Default)]
struct Requests {
    prepare: AtomicUsize,
    exchange: AtomicUsize,
}

// Reject definite client errors before forwarding. Lose or replace the
// acknowledgement only after the real server has committed the exchange.
async fn losing_proxy(
    url: &str,
    fail_path: Option<&'static str>,
    status: Option<u16>,
) -> (String, Arc<Requests>) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    let target: std::net::SocketAddr = url.trim_start_matches("http://").parse().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let counts = Arc::new(Requests::default());
    let requests = counts.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let requests = requests.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let mut first = String::new();
                stream.read_line(&mut first).await?;
                if first.is_empty() {
                    return Ok::<_, std::io::Error>(());
                }
                let exchange = first.contains("/api/auth/recover/exchange");
                if first.contains("/api/auth/recover/prepare") {
                    requests.prepare.fetch_add(1, Ordering::SeqCst);
                }
                if exchange {
                    requests.exchange.fetch_add(1, Ordering::SeqCst);
                    if let Some(code @ (400 | 409)) = status {
                        return stream.get_mut().write_all(format!("HTTP/1.1 {code} Rejected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                    }
                }
                let mut upstream = TcpStream::connect(target).await?;
                upstream.write_all(first.as_bytes()).await?;
                upstream.write_all(b"Connection: close\r\n").await?;
                let (mut reader, mut writer) = upstream.split();
                let (mut incoming, mut outgoing) = tokio::io::split(stream);
                let upload = tokio::io::copy(&mut incoming, &mut writer);
                let download = async {
                    if exchange && status == Some(408) {
                        let mut response = [0; 13];
                        reader.read_exact(&mut response).await?;
                        assert_eq!(&response, b"HTTP/1.1 200 ");
                        outgoing.write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
                    } else if exchange {
                        reader.read_u8().await?;
                    } else if fail_path.is_some_and(|path| first.contains(path)) {
                        outgoing.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
                    } else {
                        tokio::io::copy(&mut reader, &mut outgoing).await?;
                    }
                    Ok(())
                };
                tokio::select! { result = download => result, result = upload => result.map(|_| ()) }
            });
        }
    });
    (format!("http://{addr}"), counts)
}

async fn missing_ack(two_factor: bool, fail_path: Option<&'static str>, status: Option<u16>) {
    use messeger_client_core::LoginOutcome;
    use messeger_server::security;
    let (_server, _alice_dir, _bob_dir, url, _alice, _bob, message_id) = setup().await;
    let second_dir = tempfile::tempdir().unwrap();
    let second = engine(second_dir.path(), "second", url.clone());
    second.login("alice", PASSWORD).await.unwrap();
    let key = Engine::generate_recovery_key();
    second
        .set_recovery_mode(true, PASSWORD, Some(&key), true)
        .await
        .unwrap();
    let mut codes = vec![String::new()];
    if two_factor {
        let setup = second.totp_setup(PASSWORD).await.unwrap();
        let secret = security::base32_decode(&setup.secret_base32).unwrap();
        codes = second
            .totp_enable(&security::totp_code(&secret, messeger_shared::now_ms()))
            .await
            .unwrap()
            .backup_codes;
    }
    let (proxy, requests) = losing_proxy(&url, fail_path, status).await;
    let dir = tempfile::tempdir().unwrap();
    let mut fresh = engine(dir.path(), "fresh", proxy.clone());
    let result = fresh
        .recover_with_key(
            &Engine::generate_recovery_key(),
            "alice",
            &key,
            NEW_PASSWORD,
            &codes[0],
        )
        .await;
    assert_eq!(requests.exchange.load(Ordering::SeqCst), 1);
    if matches!(status, Some(400 | 409)) {
        assert!(result.is_err());
        assert_eq!(requests.prepare.load(Ordering::SeqCst), 1);
        return;
    }
    assert_eq!(requests.prepare.load(Ordering::SeqCst), 2);
    let profile = rusqlite::Connection::open(dir.path().join("client.db")).unwrap();
    let pending_count = || {
        profile
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key LIKE 'pending_recovery_v1:%'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    if fail_path == Some("/api/auth/login") {
        assert_eq!(pending_count(), 1);
        assert_eq!(
            result.unwrap_err().to_string(),
            "Ключ заменён. Используйте новый пароль и сохранённый новый ключ."
        );
        return;
    }
    if two_factor {
        assert!(result.err().unwrap().to_string().contains("2FA"));
        drop(fresh);
        fresh = engine(dir.path(), "fresh", proxy);
        let LoginOutcome::TwoFactor { challenge_token } =
            fresh.login("alice", NEW_PASSWORD).await.unwrap()
        else {
            panic!("missing challenge")
        };
        let mut events = fresh.subscribe();
        let login = fresh.login_two_factor(&challenge_token, &codes[1]);
        tokio::pin!(login);
        // Observe the handoff at Auth, before the best-effort network work.
        let authenticated = async {
            while !matches!(
                events.recv().await.unwrap(),
                messeger_client_core::EngineEvent::Auth { .. }
            ) {}
        };
        tokio::select! {
            biased;
            _ = authenticated => {
                assert_eq!(pending_count(), 0);
                login.await.unwrap();
            },
            result = &mut login => { result.unwrap(); },
        }
        assert_eq!(fresh.security_status().await.unwrap().backup_codes_left, 6);
    } else {
        assert!(result.unwrap().strict);
    }
    assert_eq!(pending_count(), 0);
    assert_eq!(fresh.device_id(), second.device_id());
    assert_eq!(fresh.identity_public_key(), second.identity_public_key());
    assert_eq!(
        fresh.message(&message_id).unwrap().unwrap().body.as_deref(),
        Some("сообщение до сброса пароля")
    );
}

#[tokio::test]
async fn lost_exchange_ack_resumes_login() {
    missing_ack(false, None, None).await;
}
#[tokio::test]
async fn exchange_408_after_commit_restores_history() {
    missing_ack(false, None, Some(408)).await;
}
#[tokio::test]
async fn exchange_rejection_does_not_probe() {
    for code in [400, 409] {
        missing_ack(false, None, Some(code)).await;
    }
}
#[tokio::test]
async fn lost_exchange_ack_with_failing_status() {
    missing_ack(false, Some("/api/security/status"), None).await;
}
#[tokio::test]
async fn lost_exchange_ack_with_two_factor_after_restart() {
    missing_ack(true, None, None).await;
}

#[tokio::test]
async fn lost_exchange_ack_and_failed_login_keep_pending_and_explain_commit() {
    missing_ack(false, Some("/api/auth/login"), None).await;
}
