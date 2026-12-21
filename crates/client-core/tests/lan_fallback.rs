use messeger_client_core::{lan::verify_trusted_node, Engine, EngineConfig};
use messeger_server::{api::default_test_config, spawn_test_server};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn headers(client: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 8192);
        bytes.push(client.read_u8().await.unwrap());
    }
    let raw = String::from_utf8(bytes).unwrap();
    assert!(!raw.to_ascii_lowercase().contains("authorization:"));
    assert!(!raw.to_ascii_lowercase().contains("bearer"));
    raw
}

/// Capture the actual HTTP and masked WS bytes emitted by both engines. Force
/// one GET per TCP connection so each header block passes through the check.
async fn observe(home: SocketAddr) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut raw = headers(&mut client).await;
                let ws = raw.starts_with("GET /api/lan/ws HTTP/");
                if !ws {
                    assert!(
                        raw.starts_with("GET /api/node/info HTTP/")
                            || raw.starts_with("GET /api/server-info HTTP/")
                    );
                    raw.truncate(raw.len() - 2);
                    raw.push_str("Connection: close\r\n\r\n");
                }
                let mut upstream = TcpStream::connect(home).await.unwrap();
                upstream.write_all(raw.as_bytes()).await.unwrap();
                if ws {
                    let response = headers(&mut upstream).await;
                    client.write_all(response.as_bytes()).await.unwrap();
                    let mut frame = [0u8; 42];
                    client.read_exact(&mut frame).await.unwrap();
                    assert_eq!(&frame[..2], &[0x81, 0x80 | 36]);
                    let nonce: Vec<_> = frame[6..]
                        .iter()
                        .enumerate()
                        .map(|(i, b)| b ^ frame[2 + i % 4])
                        .collect();
                    assert_eq!(
                        uuid::Uuid::parse_str(std::str::from_utf8(&nonce).unwrap())
                            .unwrap()
                            .get_version_num(),
                        4
                    );
                    seen.fetch_add(1, Ordering::SeqCst);
                    upstream.write_all(&frame).await.unwrap();
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    (url, count)
}

#[tokio::test]
async fn invalid_signature_or_id_stops_after_anonymous_get() {
    let dir = tempfile::tempdir().unwrap();
    let (home, _) = spawn_test_server(default_test_config(dir.path()))
        .await
        .unwrap();
    let base = format!("http://{home}");
    let info = verify_trusted_node(&base, None).await.unwrap();
    let pin = messeger_client_core::lan::TrustedNode {
        node_id: info.node_id.clone(),
        public_key: info.public_key.clone(),
        name: "Home".into(),
        base_url: base,
        enabled: true,
        root: String::new(),
    };
    for field in ["signature", "node_id", "public_key"] {
        let mut bad = serde_json::to_value(&info).unwrap();
        bad[field] = "fake".into();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let serve = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            assert!(headers(&mut client)
                .await
                .starts_with("GET /api/node/info HTTP/"));
            let body = bad.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            client.write_all(response.as_bytes()).await.unwrap();
            drop(client);
            assert!(
                tokio::time::timeout(Duration::from_millis(250), listener.accept())
                    .await
                    .is_err()
            );
        });
        assert!(verify_trusted_node(&url, Some(&pin)).await.is_err());
        serve.await.unwrap();
    }
}

async fn proxy(addr: SocketAddr) -> (String, tokio::sync::watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                changed=rx.changed()=>{if changed.is_err(){break} tasks.abort_all();},
                Ok((mut client,_))=listener.accept()=>{
                    if *rx.borrow(){tasks.spawn(async move {
                        let mut server=TcpStream::connect(addr).await.unwrap();
                        let _=tokio::io::copy_bidirectional(&mut client,&mut server).await;
                    });}
                }
            }
        }
    });
    (url, tx)
}

async fn until(label: &str, condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(55), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(100)).await
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout: {label}"));
}

#[tokio::test]
async fn lan_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let (primary, _) = spawn_test_server(default_test_config(dir.path().join("primary")))
        .await
        .unwrap();
    let (url, online) = proxy(primary).await;
    let make = |name: &str| {
        Engine::new(EngineConfig {
            profile: name.into(),
            profile_dir: dir.path().join(name),
            server_url: url.clone(),
        })
        .unwrap()
    };
    let a = make("alice");
    let b = make("bob");
    a.register("alice", "password-123", None, None)
        .await
        .unwrap();
    b.register("bob", "password-123", None, None).await.unwrap();
    let chat = a.create_chat("bob").await.unwrap();
    b.sync_all().await.unwrap();
    let pair = |e: &Engine| {
        format!(
            "{}:{}",
            e.current_user().unwrap().id,
            e.identity_root_public_key()
        )
    };
    std::env::set_var("SVYAZ_LAN_USERS", format!("{},{}", pair(&a), pair(&b)));
    let (home, _) = spawn_test_server(default_test_config(dir.path().join("home")))
        .await
        .unwrap();
    let (home, observed) = observe(home).await;
    let info = verify_trusted_node(&home, None).await.unwrap();
    for e in [&a, &b] {
        e.add_lan(&home, &info.public_key).await.unwrap();
        e.chat_e2e_info(&chat.id).await.unwrap();
    }
    let both = |mode: &str| a.connection_route() == mode && b.connection_route() == mode;
    until("initial primary", || both("primary")).await;
    online.send(false).unwrap();
    until("LAN", || both("lan_fallback")).await;
    assert_eq!(observed.load(Ordering::SeqCst), 2);
    let sent = a.send_text(&chat.id, "local only", None).await.unwrap();
    until("incoming", || b.message(&sent.id).unwrap().is_some()).await;
    assert_eq!(
        b.message(&sent.id).unwrap().unwrap().body.as_deref(),
        Some("local only")
    );
    assert_eq!(
        a.db()
            .lan_queue(&a.identity_root_public_key())
            .unwrap()
            .len(),
        1
    );
    online.send(true).unwrap();
    until("return", || {
        both("primary")
            && a.db()
                .lan_queue(&a.identity_root_public_key())
                .unwrap()
                .is_empty()
    })
    .await;
    b.sync_all().await.unwrap();
    for e in [&a, &b] {
        assert_eq!(
            e.open_chat(&chat.id)
                .unwrap()
                .iter()
                .filter(|m| m.id == sent.id)
                .count(),
            1
        );
        assert_eq!(e.message(&sent.id).unwrap().unwrap().status, "sent");
        e.stop_ws();
    }
}
