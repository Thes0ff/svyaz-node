//! Stage 8.4: the client engine checks and downloads self-hosted updates,
//! verifying the SHA-256 before handing the installer to the OS.

use messeger_client_core::{Engine, EngineConfig};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{LoginResponse, RegisterRequest, ReleaseInfo};
use reqwest::multipart::{Form, Part};

fn engine(dir: &std::path::Path, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: "updater".to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn register_admin(client: &reqwest::Client, base: &str) -> LoginResponse {
    let resp = client
        .post(format!("{base}/api/auth/register"))
        .json(&RegisterRequest {
            accepted_legal_version: None,
            identity_pubkey: None,
            identity_bind_timestamp: None,
            identity_bind_signature: None,
            username: "admin".to_string(),
            password: "password-123".to_string(),
            display_name: None,
            public_key: None,
            invite_code: None,
            device_name: Some("test".to_string()),
            device_id: None,
        })
        .send()
        .await
        .expect("register");
    assert!(resp.status().is_success(), "register: {}", resp.status());
    resp.json().await.expect("login json")
}

#[tokio::test]
async fn engine_downloads_update_and_rejects_a_bad_checksum() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let admin = register_admin(&client, &base).await;

    let payload = b"fake apk payload for the updater test".to_vec();
    let part = Part::bytes(payload.clone())
        .file_name("messeger.apk")
        .mime_str("application/octet-stream")
        .expect("part mime");
    let form = Form::new()
        .text("platform", "android")
        .text("version", "1.2.3")
        .text("notes", String::new())
        .text("filename", "messeger.apk")
        .part("file", part);
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(&admin.token)
        .multipart(form)
        .send()
        .await
        .expect("upload");
    assert!(resp.status().is_success(), "upload: {}", resp.status());
    let _release: ReleaseInfo = resp.json().await.expect("release");

    let client_dir = tempfile::tempdir().expect("client dir");
    let engine = engine(client_dir.path(), base.clone());

    let latest = engine
        .check_update("android")
        .await
        .expect("check update")
        .expect("release present");
    assert_eq!(latest.version, "1.2.3");
    assert!(engine
        .check_update("windows")
        .await
        .expect("check windows")
        .is_none());

    let path = engine.download_update(&latest).await.expect("download");
    assert!(path.exists(), "installer written to disk");
    assert_eq!(
        std::fs::read(&path).expect("read installer"),
        payload,
        "downloaded bytes must match the published binary"
    );

    // A tampered manifest hash must be refused before anything is installed.
    let mut broken = latest.clone();
    broken.sha256 = "0".repeat(64);
    let url = format!("{base}/api/releases/download/{}", latest.filename);
    let err = engine
        .download_update_from(&url, "mismatch.apk", &broken.sha256)
        .await
        .unwrap_err();
    assert!(err
        .to_string()
        .contains("контрольная сумма обновления не совпадает"));
    assert!(!client_dir.path().join("updates/mismatch.apk").exists());
    let err = engine
        .download_update(&broken)
        .await
        .expect_err("checksum mismatch");
    assert!(
        err.to_string().contains("контрольная сумма"),
        "unexpected error: {err}"
    );

    for invalid_checksum in ["", "not-a-sha256", "gg"] {
        let err = engine
            .download_update_from(&url, "invalid-checksum.apk", invalid_checksum)
            .await
            .expect_err("empty or malformed checksum must be rejected");
        assert!(
            err.to_string().contains("контрольная сумма"),
            "unexpected error for {invalid_checksum:?}: {err}"
        );

        let mut invalid_release = latest.clone();
        invalid_release.sha256 = invalid_checksum.to_string();
        let err = engine
            .download_update(&invalid_release)
            .await
            .expect_err("empty or malformed release checksum must be rejected");
        assert!(
            err.to_string().contains("контрольная сумма"),
            "unexpected release checksum error for {invalid_checksum:?}: {err}"
        );
    }
}
