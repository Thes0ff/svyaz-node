//! Client-side transport selection: `auto` → obfuscated QUIC, and the fast
//! fallback to HTTPS 443 when UDP is blocked.
//!
//! The relay serves the *same* HTTP router over two front doors. These tests
//! drive a real engine against a real relay to prove the cascade picks the
//! adaptive QUIC path when it is usable and never stalls the connection when it is
//! not.

use std::sync::Arc;
use std::time::{Duration, Instant};

use messeger_client_core::http::Client as HttpClient;
use messeger_client_core::{
    ActiveTransport, ClientDb, ConnectionState, DpiConfig, Engine, EngineConfig, Transport,
    TransportMode,
};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;

fn engine(dir: &std::path::Path, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: "default".to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

async fn wait_online(engine: &Engine) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if engine.connection_state() == ConnectionState::Connected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "websocket never came online"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn auto_uses_the_obfuscated_quic_transport_when_udp_works() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(server_dir.path());
    config.dpi_udp_listen = Some("127.0.0.1:0".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let url = format!("http://{addr}");

    let client_dir = tempfile::tempdir().expect("client dir");
    let alice = engine(client_dir.path(), url);

    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("register");
    wait_online(&alice).await;

    let settings = alice.get_transport_settings().await;
    assert_eq!(settings.mode, TransportMode::Auto, "default mode is auto");
    assert!(
        settings.server_dpi_available,
        "the relay advertises the adaptive QUIC listener"
    );
    assert!(settings.udp_port.is_some(), "the UDP port is discovered");
    assert_eq!(
        settings.active_transport,
        ActiveTransport::DpiQuic,
        "the live socket must ride the obfuscated QUIC transport"
    );

    // REST through the same QUIC connection: a sync round-trip must succeed
    // and keep the adaptive QUIC path active.
    alice.sync_all().await.expect("sync over quic");
    assert_eq!(
        alice.get_transport_settings().await.active_transport,
        ActiveTransport::DpiQuic
    );
}

#[tokio::test]
async fn auto_falls_back_to_https_when_udp_is_blocked() {
    // The relay exposes only HTTPS here; the cached discovery is hand-seeded
    // with a dead UDP endpoint, exactly like a network that silently drops UDP.
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn");
    let base = format!("http://{addr}");

    // Grab a port and release it so nothing listens on it.
    let dead_port = {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind probe");
        socket.local_addr().expect("probe addr").port()
    };

    let client_dir = tempfile::tempdir().expect("client dir");
    let db = Arc::new(ClientDb::open(client_dir.path().join("client.db")).expect("client db"));
    db.set_setting(
        messeger_client_core::transport::SETTING_DPI_CONFIG,
        &serde_json::to_string(&DpiConfig {
            host: "127.0.0.1".to_string(),
            udp_port: dead_port,
            key_hex: "ab".repeat(32),
            cert_blake3: "cd".repeat(32),
        })
        .expect("config json"),
    )
    .expect("seed config");
    db.set_setting(
        messeger_client_core::transport::SETTING_MODE,
        TransportMode::Auto.as_str(),
    )
    .expect("seed mode");

    let https = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("https client");
    let (events, _) = tokio::sync::broadcast::channel(16);
    let transport = Transport::new(db, events, https.clone());
    let http = HttpClient::with_transport(https, transport.clone());

    // First request pays one handshake attempt, then silently uses HTTPS.
    let started = Instant::now();
    let response = http
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("health over fallback");
    assert_eq!(response.status(), 200);
    assert_eq!(
        transport.active(),
        ActiveTransport::Https,
        "after a failed UDP attempt the request goes over HTTPS"
    );
    assert!(
        transport.backing_off(),
        "auto stays on HTTPS for the backoff window"
    );
    let _ = started;

    // The next request skips the dead handshake entirely.
    let fast = Instant::now();
    let response = http
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("second health");
    assert_eq!(response.status(), 200);
    assert!(
        fast.elapsed() < Duration::from_millis(1500),
        "a backing-off auto transport must not retry the dead handshake per request"
    );
}

#[tokio::test]
async fn https_and_dpi_modes_pin_one_front_door() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let mut config = default_test_config(server_dir.path());
    config.dpi_udp_listen = Some("127.0.0.1:0".to_string());
    let (addr, _handle) = spawn_test_server(config).await.expect("spawn");
    let url = format!("http://{addr}");

    let client_dir = tempfile::tempdir().expect("client dir");
    let alice = engine(client_dir.path(), url);
    alice
        .register("alice", "password-123", None, None)
        .await
        .expect("register");
    wait_online(&alice).await;

    // Pin HTTPS: a request must go over TCP and the connection must not use UDP.
    let settings = alice
        .set_transport_mode(TransportMode::Https)
        .await
        .expect("set https");
    assert_eq!(settings.mode, TransportMode::Https);
    alice.sync_all().await.expect("sync over https");
    let settings = alice.get_transport_settings().await;
    assert_eq!(settings.active_transport, ActiveTransport::Https);
    assert_eq!(settings.mode, TransportMode::Https);

    // Pin adaptive QUIC: the cached discovery lets it dial QUIC immediately.
    alice
        .set_transport_mode(TransportMode::DpiQuic)
        .await
        .expect("set dpi");
    alice.sync_all().await.expect("sync over quic");
    assert_eq!(
        alice.get_transport_settings().await.active_transport,
        ActiveTransport::DpiQuic
    );
}
