use messeger_server::{api::default_test_config, spawn_test_server};
use reqwest::StatusCode;

#[tokio::test]
async fn root_landing_page_is_public_safe_and_does_not_shadow_api_or_pwa() {
    let dir = tempfile::tempdir().expect("temporary data directory");
    let mut config = default_test_config(dir.path());
    config.node_name = "Тестовый узел <ПК> & Wi-Fi".to_string();
    config.turn_secret = Some("private-turn-secret-marker".to_string());
    config.turn_password = Some("private-turn-password-marker".to_string());
    config.dpi_transport_key = Some("private-transport-key-marker".to_string());

    let (addr, server) = spawn_test_server(config).await.expect("start test server");
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let english = client
        .get(&base)
        .header("Accept-Language", "en-US")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(english.contains("Svyaz node is running"));
    assert!(english.contains("Тестовый узел &lt;ПК&gt;"));

    let response = client
        .get(&base)
        .header("Accept-Language", "ru")
        .bearer_auth("private-token-marker")
        .send()
        .await
        .expect("GET /");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html; charset=utf-8")));
    let html = response.text().await.expect("landing HTML");
    assert!(html.contains("Узел Связь работает"));
    assert!(html.contains(env!("CARGO_PKG_VERSION")));
    assert!(html.contains("Тестовый узел &lt;ПК&gt; &amp; Wi-Fi"));
    assert!(html.contains("https://github.com/Thes0ff/svyaz-node/releases/latest"));
    assert!(html.contains("prefers-color-scheme"));
    assert!(html.contains("Android"));
    assert!(html.contains("HTTPS"));
    for secret in [
        "private-turn-secret-marker",
        "private-turn-password-marker",
        "private-transport-key-marker",
        "private-token-marker",
        "setup_token",
        "node_identity.key",
    ] {
        assert!(!html.contains(secret), "landing page leaked {secret}");
    }

    let info = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .expect("GET node info");
    assert_eq!(info.status(), StatusCode::OK);
    let info: serde_json::Value = info.json().await.expect("node info JSON");
    assert!(info["node_id"].is_string());

    let unknown = client
        .get(format!("{base}/api/does-not-exist"))
        .send()
        .await
        .expect("GET unknown API path");
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(unknown.text().await.expect("404 body"), "Not found");

    server.abort();

    let pwa_dir = tempfile::tempdir().expect("temporary PWA directory");
    std::fs::write(
        pwa_dir.path().join("index.html"),
        "<!doctype html><title>PWA</title>",
    )
    .expect("write PWA entrypoint");
    let pwa_data = tempfile::tempdir().expect("temporary PWA data directory");
    let mut pwa_config = default_test_config(pwa_data.path());
    pwa_config.web_dir = Some(pwa_dir.path().to_path_buf());
    let (pwa_addr, pwa_server) = spawn_test_server(pwa_config)
        .await
        .expect("start PWA server");
    let pwa_root = client
        .get(format!("http://{pwa_addr}"))
        .send()
        .await
        .expect("GET PWA root");
    assert_eq!(pwa_root.status(), StatusCode::OK);
    assert!(pwa_root
        .text()
        .await
        .expect("PWA HTML")
        .contains("<title>PWA</title>"));
    pwa_server.abort();
}
