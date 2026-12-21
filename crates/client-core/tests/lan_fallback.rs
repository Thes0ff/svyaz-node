use futures_util::{SinkExt, StreamExt};
use messeger_client_core::engine::ble::BleTransport;
use messeger_client_core::{lan::verify_trusted_node, Engine, EngineConfig};
use messeger_server::{api::default_test_config, spawn_test_server};
use messeger_shared::pairing::{Challenge, Claim, Offer, Reply, Request, Status};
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
use tokio_tungstenite::{connect_async, tungstenite::Message};

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ble_mesh_round_trip() {
    use messeger_shared::ble::{fragment_capsule, BleCapsule};
    let dir = tempfile::tempdir().unwrap();
    let (primary, _) = spawn_test_server(default_test_config(dir.path().join("primary")))
        .await
        .unwrap();
    let make = |name: &str| {
        Engine::new(EngineConfig {
            profile: name.into(),
            profile_dir: dir.path().join(name),
            server_url: format!("http://{primary}"),
        })
        .unwrap()
    };
    let (a, b, c) = (make("alice"), make("bob"), make("carol"));
    for (e, name) in [(&a, "alice"), (&b, "bob"), (&c, "carol")] {
        e.register(name, "password-123", None, None).await.unwrap();
        assert!(e.ble_exchange(vec![]).is_none());
        e.ble_start().unwrap();
    }
    let chat = a.create_chat("carol").await.unwrap().id;
    c.sync_all().await.unwrap();
    for e in [&a, &c] {
        e.chat_e2e_info(&chat).await.unwrap();
    }
    for e in [&a, &b, &c] {
        e.stop_ws();
    }
    let text = "секрет в самолёте";
    assert!(a.send_text(&chat, "no reply", Some("other")).await.is_err());
    assert!(a.send_text(&chat, &"x".repeat(3801), None).await.is_err());
    assert!(b.send_text(&chat, text, None).await.is_err());
    let sent = a.send_text(&chat, text, None).await.unwrap();
    assert_eq!(sent.status, "ble_pending");
    let packet = a.ble_exchange(vec![]).unwrap().pop().unwrap();
    assert!(!packet.windows(text.len()).any(|s| s == text.as_bytes()));
    struct MockBleNetwork;
    impl MockBleNetwork {
        fn transfer(packet: &[u8], to: &Engine, chunk: usize) -> Vec<Vec<u8>> {
            let mut frames = fragment_capsule(packet, chunk).unwrap();
            frames.reverse();
            let last = frames.pop().unwrap();
            frames.push(frames[0].clone());
            to.ble_exchange(frames).unwrap();
            to.ble_exchange(vec![last]).unwrap()
        }
    }
    let mut frames = fragment_capsule(&packet, 8).unwrap();
    frames.pop();
    assert!(b.ble_exchange(frames).unwrap().is_empty());
    let relay = MockBleNetwork::transfer(&packet, &b, 8);
    assert_eq!(relay.len(), 1);
    assert_eq!(BleCapsule::decode(&relay[0]).unwrap().hop_limit, 1);
    assert!(b.message(&sent.id).unwrap().is_none());
    assert!(c.message(&sent.id).unwrap().is_none());
    for _ in 0..2 {
        MockBleNetwork::transfer(&relay[0], &c, 80);
    }
    let received = c.message(&sent.id).unwrap().unwrap();
    assert_eq!(received.body.as_deref(), Some(text));
    assert_eq!(received.status, "ble_pending");
    assert_eq!(c.db().last_seq(&chat).unwrap(), 0);
    assert!(c
        .db()
        .lan_queue(&c.identity_root_public_key())
        .unwrap()
        .is_empty());
    let queued = a.db().lan_queue(&a.identity_root_public_key()).unwrap();
    assert_eq!(queued.len(), 1);
    assert!(!queued[0].1.contains(text));
    assert!(messeger_shared::SendTextRequest::lan_text(&queued[0].1).is_some());
    for e in [&a, &c] {
        e.ble_stop();
        e.start_ws();
    }
    until("BLE primary sync", || {
        a.db()
            .lan_queue(&a.identity_root_public_key())
            .unwrap()
            .is_empty()
    })
    .await;
    c.sync_all().await.unwrap();
    for e in [&a, &c] {
        assert_eq!(
            e.open_chat(&chat)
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

async fn challenge(
    url: &str,
    nonce: &str,
    info: &messeger_shared::NodeInfoResponse,
) -> (Socket, String) {
    let (mut ws, _) = connect_async(url).await.unwrap();
    ws.send(Message::Text(nonce.into())).await.unwrap();
    let hello = ws.next().await.unwrap().unwrap();
    let (challenge, sig): (String, String) =
        serde_json::from_str(hello.to_text().unwrap()).unwrap();
    assert!(messeger_crypto::valid_node_frame(
        &info.public_key,
        &format!("svyaz-lan-hello-v2|{}|{nonce}|{challenge}", info.node_id),
        &sig
    ));
    (ws, challenge)
}

async fn rejected(ws: &mut Socket) {
    let frame = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .unwrap();
    assert!(matches!(
        frame,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
}

async fn observer_login(
    e: &Engine,
    addr: SocketAddr,
    info: &messeger_shared::NodeInfoResponse,
) -> (Socket, String) {
    let url = format!("ws://{addr}/api/lan/ws");
    let nonce = uuid::Uuid::new_v4().to_string();
    let user = e.current_user().unwrap().id;
    let proof = |scope: &str| {
        Message::Text(
            serde_json::to_string(&(
                &user,
                e.identity_root()
                    .sign_bytes(format!("svyaz-lan-login-v2|{scope}").as_bytes()),
            ))
            .unwrap(),
        )
    };
    let (mut ws, first) = challenge(&url, &nonce, info).await;
    let scope = format!("{}|{nonce}|{first}|{user}", info.node_id);
    let login = proof(&scope);
    ws.send(login.clone()).await.unwrap();
    let ready = ws.next().await.unwrap().unwrap();
    let (payload, sig): (String, String) = serde_json::from_str(ready.to_text().unwrap()).unwrap();
    assert_eq!(payload, "ready");
    assert!(messeger_crypto::valid_node_frame(
        &info.public_key,
        &format!("svyaz-lan-frame-v2|{scope}|0|ready"),
        &sig
    ));
    let (mut replay, second) = challenge(&url, &nonce, info).await;
    assert_ne!(first, second);
    replay.send(login).await.unwrap();
    rejected(&mut replay).await;
    let (mut wrong, third) = challenge(&url, &nonce, info).await;
    wrong
        .send(proof(&format!("other-node|{nonce}|{third}|{user}")))
        .await
        .unwrap();
    rejected(&mut wrong).await;
    (ws, scope)
}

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
    let forged = Arc::new(std::sync::atomic::AtomicBool::new(false));
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let seen = seen.clone();
            let forged = forged.clone();
            tokio::spawn(async move {
                let mut raw = headers(&mut client).await;
                let ws = raw.starts_with("GET /api/lan/ws HTTP/");
                let mut body = Vec::new();
                let pair = raw.starts_with("POST /api/lan/pair/");
                if pair {
                    let size: usize = raw
                        .to_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(size < 2048);
                    body.resize(size, 0);
                    client.read_exact(&mut body).await.unwrap();
                    let text = std::str::from_utf8(&body).unwrap();
                    for forbidden in ["password-123", "Bearer", "private", "token", "secret"] {
                        assert!(!text.contains(forbidden));
                    }
                    // Closed DTOs reject any additional (e.g. credential) fields.
                    if raw.starts_with("POST /api/lan/pair/hello ") {
                        serde_json::from_slice::<Challenge>(&body).unwrap();
                    } else if raw.starts_with("POST /api/lan/pair/claim ") {
                        assert!(serde_json::from_slice::<Request>(&body)
                            .unwrap()
                            .claim
                            .valid());
                    } else {
                        let claim: Claim = serde_json::from_slice(&body).unwrap();
                        assert!(claim.valid());
                        if !forged.swap(true, Ordering::SeqCst) {
                            let info = verify_trusted_node(&format!("http://{home}"), None)
                                .await
                                .unwrap();
                            let fake = serde_json::to_string(&Reply {
                                status: Status::Approved,
                                sas: claim.sas(&info.node_id, &info.public_key),
                                signature: info.signature,
                            })
                            .unwrap();
                            client.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{fake}",fake.len()).as_bytes()).await.unwrap();
                            return;
                        }
                    }
                }
                if !ws {
                    assert!(
                        pair || raw.starts_with("GET /api/node/info HTTP/")
                            || raw.starts_with("GET /api/server-info HTTP/")
                    );
                    raw.truncate(raw.len() - 2);
                    raw.push_str("Connection: close\r\n\r\n");
                }
                let mut upstream = TcpStream::connect(home).await.unwrap();
                upstream.write_all(raw.as_bytes()).await.unwrap();
                upstream.write_all(&body).await.unwrap();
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
    assert!(a.lan_pair_start("{}").await.is_err());
    assert!(a.lan_pair_poll("unknown").await.is_err());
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
    std::env::set_var("SVYAZ_LAN_USERS", pair(&b));
    let data = dir.path().join("home");
    let (home, server) = spawn_test_server(default_test_config(&data)).await.unwrap();
    let address = home;
    let (home, observed) = observe(home).await;
    let info = verify_trusted_node(&home, None).await.unwrap();
    let operator = |action: &str, value: &str| {
        let mut db = rusqlite::Connection::open(data.join("server.db")).unwrap();
        let node = messeger_server::node::NodeIdentity::load_or_create(&data).unwrap();
        messeger_server::api::pairing::operate(&mut db, &node, action, value).unwrap()
    };
    let abandoned = a
        .lan_pair_start(&operator("create", &home).to_string())
        .await
        .unwrap();
    a.lan_pair_cancel(&abandoned.id);
    assert!(a.lan_pair_poll(&abandoned.id).await.is_err());
    operator("reject", operator("list", "")[0]["id"].as_str().unwrap());
    let qr = operator("create", &home);
    let code = qr.to_string();
    assert!(Offer::parse(&code, messeger_shared::now_ms()).is_some());
    for forbidden in ["password-123", "Bearer", "private", "token", "secret"] {
        assert!(!code.contains(forbidden));
    }
    let mut bad = qr.clone();
    bad["node_public_key"] = a.identity_root_public_key().into();
    assert!(a.lan_pair_start(&bad.to_string()).await.is_err());
    let pending = a.lan_pair_start(&code).await.unwrap();
    assert_eq!(pending.status, Status::Pending);
    assert!(a.lan_pair_start(&code).await.is_err());
    let list = operator("list", "");
    assert_eq!(list[0]["sas"], pending.sas);
    assert_eq!(list[0]["user_id"], pending.user_id);
    let id = list[0]["id"].as_str().unwrap();
    assert!(a
        .lan_pair_poll(&pending.id)
        .await
        .err()
        .unwrap()
        .to_string()
        .contains("Подпись"));
    assert!(a.db().lan_nodes().unwrap().is_empty());
    operator("approve", id);
    assert_eq!(
        a.lan_pair_poll(&pending.id).await.unwrap().status,
        Status::Approved
    );
    assert!(a.db().lan_nodes().unwrap()[0].enabled);
    b.add_lan(&home, &info.public_key).await.unwrap();
    for e in [&a, &b] {
        e.chat_e2e_info(&chat.id).await.unwrap();
    }
    let both = |mode: &str| a.connection_route() == mode && b.connection_route() == mode;
    until("initial primary", || both("primary")).await;
    online.send(false).unwrap();
    until("LAN", || both("lan_fallback")).await;
    assert_eq!(observed.load(Ordering::SeqCst), 2);
    let (mut observer, scope) = observer_login(&a, address, &info).await;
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
    let frame = tokio::time::timeout(Duration::from_secs(3), observer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = frame.to_text().unwrap();
    assert!(!text.contains("local only") && !text.contains("Bearer "));
    let (payload, _): (String, String) = serde_json::from_str(text).unwrap();
    let (_, raw): (String, String) = serde_json::from_str(&payload).unwrap();
    let req: messeger_shared::SendTextRequest = serde_json::from_str(&raw).unwrap();
    assert!(req.body.is_empty() && req.envelope.is_some());
    let mut unsafe_request = req.clone();
    unsafe_request.body = "must never leave the device".into();
    assert!(messeger_shared::SendTextRequest::lan_text(
        &serde_json::to_string(&unsafe_request).unwrap()
    )
    .is_none());
    unsafe_request.body.clear();
    unsafe_request.envelope = None;
    assert!(messeger_shared::SendTextRequest::lan_text(
        &serde_json::to_string(&unsafe_request).unwrap()
    )
    .is_none());
    let mut extra = serde_json::to_value(&req).unwrap();
    extra["unexpected"] = "not allowed".into();
    assert!(messeger_shared::SendTextRequest::lan_text(&extra.to_string()).is_none());
    let signature = a
        .identity_root()
        .sign_bytes(format!("svyaz-lan-send-v2|{scope}|1|{raw}").as_bytes());
    let duplicate = Message::Text(serde_json::to_string(&(raw, signature)).unwrap());
    observer.send(duplicate.clone()).await.unwrap();
    assert!(observer.next().await.unwrap().unwrap().is_text());
    observer.send(duplicate).await.unwrap();
    rejected(&mut observer).await;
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
    server.abort();
    let _ = server.await;
    let (addr, _) = spawn_test_server(default_test_config(&data)).await.unwrap();
    let (mut live, _) = observer_login(&a, addr, &info).await;
    operator("revoke", id);
    rejected(&mut live).await;
    let nonce = uuid::Uuid::new_v4().to_string();
    let (mut blocked, challenge) =
        challenge(&format!("ws://{addr}/api/lan/ws"), &nonce, &info).await;
    let scope =
        messeger_shared::LanSession::new(&info.node_id, &nonce, &challenge, &pending.user_id);
    let signature = a.identity_root().sign_bytes(scope.login().as_bytes());
    blocked
        .send(Message::Text(
            serde_json::to_string(&(pending.user_id, signature)).unwrap(),
        ))
        .await
        .unwrap();
    rejected(&mut blocked).await;
    observer_login(&b, addr, &info).await;
    std::env::remove_var("SVYAZ_LAN_USERS");
}
