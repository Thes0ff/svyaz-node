//! Public download page (`/download`) and the `/apps` short link.

use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::{LoginResponse, RegisterRequest};
use reqwest::multipart::{Form, Part};
use reqwest::redirect::Policy;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

const ANDROID_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36";
const IPHONE_UA: &str =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15";
const WINDOWS_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .expect("client")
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

async fn publish(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    platform: &str,
    filename: &str,
    payload: Vec<u8>,
) {
    let part = Part::bytes(payload)
        .file_name(filename.to_string())
        .mime_str("application/octet-stream")
        .expect("mime");
    let form = Form::new()
        .text("platform", platform.to_string())
        .text("version", "0.1.4")
        .text("notes", "Тестовый релиз")
        .text("filename", filename.to_string())
        .part("file", part);
    let resp = client
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .expect("publish");
    assert!(resp.status().is_success(), "publish: {}", resp.status());
}

#[tokio::test]
async fn apps_redirects_to_download() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _h) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let resp = client()
        .get(format!("http://{addr}/apps"))
        .send()
        .await
        .expect("apps");
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(resp.headers()["location"], "/download");
}

#[tokio::test]
async fn download_page_without_releases_shows_stubs_and_iphone_steps() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _h) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let resp = client()
        .get(format!("http://{addr}/download"))
        .header("Accept-Language", "ru")
        .header("user-agent", WINDOWS_UA)
        .send()
        .await
        .expect("download");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["cache-control"], "no-cache");
    assert!(resp.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/html"));
    let html = resp.text().await.expect("html");
    assert_eq!(
        html.matches("Сборка пока не опубликована на этом узле")
            .count(),
        2
    );
    assert!(html.contains("Открыть «Связь» в Safari"));
    assert!(html.contains("На экран «Домой»"));
    assert!(html.contains("Поделиться"));
    assert!(html.contains("og:image"));
    assert!(html.contains("/icons/icon-512.png?v=1.3.1"));
    assert!(html.contains("Открыть веб-версию в браузере"));
    assert!(html.contains("Наш Boosty"));
    assert!(html.contains("https://boosty.to/svyaznode"));
    assert!(html.contains("rel=\"noopener noreferrer\""));
    assert!(!html.contains("/api/releases/download/"));
}

#[tokio::test]
async fn download_page_lists_published_releases_with_sha_and_order() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _h) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let c = client();
    let admin = register_admin(&c, &base).await;

    let exe: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let apk: Vec<u8> = (0..200_000u32).map(|i| (i % 241) as u8).collect();
    let exe_sha = hex::encode(Sha256::digest(&exe));
    let apk_sha = hex::encode(Sha256::digest(&apk));
    publish(
        &c,
        &base,
        &admin.token,
        "windows",
        "Svyaz-Setup-0.1.4.exe",
        exe,
    )
    .await;
    publish(
        &c,
        &base,
        &admin.token,
        "android",
        "Svyaz-0.1.4-arm64.apk",
        apk,
    )
    .await;

    let html = c
        .get(format!("{base}/download"))
        .header("Accept-Language", "ru")
        .header("user-agent", ANDROID_UA)
        .send()
        .await
        .expect("page")
        .text()
        .await
        .expect("html");
    assert!(html.contains("/api/releases/download/Svyaz-Setup-0.1.4.exe"));
    assert!(html.contains("/api/releases/download/Svyaz-0.1.4-arm64.apk"));
    assert!(html.contains("Скачать для Android (APK)"));
    assert!(html.contains("Скачать для Windows (EXE)"));
    assert!(html.contains("Версия 0.1.4"));
    assert!(html.contains("Тестовый релиз"));
    assert!(html.contains(&exe_sha));
    assert!(html.contains(&apk_sha));
    assert!(!html.contains("Сборка пока не опубликована на этом узле"));
    // Android visitor: the Android card is first and marked as primary.
    assert!(html.contains("class=\"card primary\" id=\"android\" style=\"order:0\""));
    assert!(html.contains("id=\"windows\" style=\"order:1\""));

    let iphone = c
        .get(format!("{base}/download"))
        .header("Accept-Language", "ru")
        .header("user-agent", IPHONE_UA)
        .send()
        .await
        .expect("page")
        .text()
        .await
        .expect("html");
    assert!(iphone.contains("class=\"card primary\" id=\"ios\" style=\"order:0\""));

    // The linked installers are public and carry an attachment disposition.
    let file = c
        .get(format!(
            "{base}/api/releases/download/Svyaz-0.1.4-arm64.apk"
        ))
        .send()
        .await
        .expect("apk");
    assert_eq!(file.status(), StatusCode::OK);
    assert_eq!(
        file.headers()["content-disposition"],
        "attachment; filename=\"Svyaz-0.1.4-arm64.apk\""
    );
}

#[tokio::test]
async fn windows_updater_manifest_is_served_with_no_store() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _h) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");
    let c = client();

    // Before the first Windows release the updater gets an empty 204, never a
    // stale or half-written JSON body.
    let empty = c
        .get(format!("{base}/api/releases/windows/latest.json"))
        .send()
        .await
        .expect("empty manifest");
    assert_eq!(empty.status(), StatusCode::NO_CONTENT);
    assert_eq!(empty.headers()["cache-control"], "no-store");

    let admin = register_admin(&c, &base).await;
    let filename = "Svyaz-Setup-0.1.4.exe";
    let exe: Vec<u8> = (0..120_000u32).map(|i| (i % 251) as u8).collect();
    let latest = serde_json::json!({
        "version": "0.1.4",
        "notes": "Тестовый релиз",
        "pub_date": "2026-12-09T00:00:00Z",
        "platforms": {
            "windows-x86_64": {
                "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHRlc3Q=",
                "url": format!("https://chat.example/api/releases/download/{filename}")
            }
        }
    })
    .to_string();
    let part = Part::bytes(exe)
        .file_name(filename.to_string())
        .mime_str("application/octet-stream")
        .expect("mime");
    let form = Form::new()
        .text("platform", "windows")
        .text("version", "0.1.4")
        .text("notes", "Тестовый релиз")
        .text("filename", filename)
        .text("latest_json", latest)
        .part("file", part);
    let resp = c
        .post(format!("{base}/api/admin/releases"))
        .bearer_auth(&admin.token)
        .multipart(form)
        .send()
        .await
        .expect("publish");
    assert!(resp.status().is_success(), "publish: {}", resp.status());

    let manifest = c
        .get(format!("{base}/api/releases/windows/latest.json"))
        .send()
        .await
        .expect("manifest");
    assert_eq!(manifest.status(), StatusCode::OK);
    assert_eq!(manifest.headers()["content-type"], "application/json");
    assert_eq!(manifest.headers()["cache-control"], "no-store");
    let body: serde_json::Value = manifest.json().await.expect("json");
    assert_eq!(body["version"], "0.1.4");
    assert_eq!(
        body["platforms"]["windows-x86_64"]["signature"],
        "dW50cnVzdGVkIGNvbW1lbnQ6IHRlc3Q="
    );
}

#[tokio::test]
async fn download_page_csp_is_self_contained() {
    let dir = tempfile::tempdir().expect("dir");
    let (addr, _h) = spawn_test_server(default_test_config(dir.path()))
        .await
        .expect("spawn");
    let resp = client()
        .get(format!("http://{addr}/download"))
        .header("Accept-Language", "ru")
        .send()
        .await
        .expect("page");
    let csp = resp.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("style-src 'unsafe-inline'"));
    assert!(!csp.contains("http"));
}
