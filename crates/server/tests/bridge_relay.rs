//! Three actual listeners; only admin bootstrap uses the private home address.
include!("common/federated_pair.rs");
use futures_util::StreamExt;
use serde_json::{json, Value};

#[tokio::test]
async fn bridge_relay() {
    let bdir = tempfile::tempdir().unwrap();
    let hdir = tempfile::tempdir().unwrap();
    let cdir = tempfile::tempdir().unwrap();
    let port = free_port();
    let b = spawn(bdir.path(), FederationMode::Off, port).await;
    let mut home = spawn(hdir.path(), FederationMode::Open, free_port()).await;
    let peer = spawn(cdir.path(), FederationMode::Open, free_port()).await;
    let client = reqwest::Client::new();
    let admin = claim_admin(&client, &b).await;
    let owner = claim_admin(&client, &home).await;
    claim_admin(&client, &peer).await;
    let cfg = format!("{}/api/admin/bridge/settings", b.base);
    let nodes = format!("{}/api/admin/bridge/nodes", b.base);
    let connect = format!("{}/api/bridge/v1/connect", b.base);
    let denied = client.get(&connect).send().await.unwrap();
    assert_eq!(denied.status(), 403);
    assert_eq!(error_code(denied).await, "bridge_disabled");
    client
        .patch(&cfg)
        .bearer_auth(&admin)
        .json(&json!({"bridge_enabled":true}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .patch(format!("{}/api/admin/bridge/settings", home.base))
        .bearer_auth(&owner)
        .json(&json!({"bridge_client_enabled":true,"bridge_upstream_url":format!("{}/",b.base)}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(
        wait_until(5, || async {
            home.state.network.snapshot().bridge_status == "rejected"
        })
        .await
    );
    let row = json!({"node_id":home.node_id(),"label":"ПК"});
    client
        .post(&nodes)
        .bearer_auth(&admin)
        .json(&row)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    home.base = format!("{}/bridge/{}", b.base, home.node_id());
    let info = format!("{}/api/node/info", home.base);
    let online = || async {
        client
            .get(&info)
            .send()
            .await
            .is_ok_and(|r| r.status() == 200)
    };
    assert!(
        wait_until(10, online).await,
        "{:?}",
        home.state.network.snapshot()
    );
    let signed: messeger_shared::NodeInfoResponse = client
        .get(&info)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    federation::verify_node_info(&signed).unwrap();
    assert_eq!(signed.node_id, home.node_id());
    // Stage 6: the public legal documents are proxied through the same bridge
    // prefix as every other `/api/*` route.
    let legal: Value = client
        .get(format!("{}/api/node/legal", home.base))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(legal["terms_markdown"].as_str().unwrap().contains("Связь"));
    assert!(legal["version"].as_u64().unwrap() >= 1);
    assert_eq!(home.state.network.snapshot().reachability, "public_bridge");
    assert_eq!(home.state.advertised_url(), home.base);
    assert_ne!(
        client
            .get(format!("{}/api/node/local-network", home.base))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    b.abort();
    assert!(
        wait_until(6, || async {
            home.state.network.snapshot().bridge_status != "connected"
        })
        .await
    );
    let restarted = spawn(bdir.path(), FederationMode::Off, port).await;
    assert!(wait_until(12, online).await);
    let login: LoginResponse = client
        .post(format!("{}/api/auth/login", home.base))
        .json(&json!({"username":"owner","password":PASSWORD,"device_name":"phone"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(format!(
        "{}/ws?token={}",
        home.base.replace("http:", "ws:"),
        login.token
    ))
    .await
    .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let h_id = home.node_id();
    let base = home.base.clone();
    let controller = home.state.clone();
    check_live_exchange(&client, home, peer).await;
    let list: Vec<serde_json::Value> = client
        .get(&nodes)
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list[0]["node_id"], h_id);
    assert!(list[0]["requests"].as_u64().unwrap() > 5);
    client
        .delete(&nodes)
        .bearer_auth(&admin)
        .json(&row)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        client
            .get(format!("{base}/api/node/info"))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert!(
        wait_until(6, || async {
            controller.network.snapshot().bridge_status != "connected"
        })
        .await
    );
    restarted.abort();
}

#[tokio::test]
async fn disconnected_home_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, handle, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let url = format!(
        "http://{addr}/bridge/{}/api/node/info",
        state.node.node_id()
    );
    let response = reqwest::get(url).await.unwrap();
    assert_eq!(response.status(), 503);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("bridge_target_offline"));
    handle.abort();
}

async fn check_live_exchange(client: &reqwest::Client, a: TestNode, b: TestNode) {
    let alice = register(client, &a, "alice").await;
    let bob = register(client, &b, "bob").await;

    let remote = resolve_ok(client, &b, &bob.login.token, &format!("alice@{}/", a.base)).await;
    assert_eq!(remote.node_id, a.node_id());
    let mut ws = tokio_tungstenite::connect_async(format!(
        "{}/ws?token={}",
        a.base.replace("http:", "ws:"),
        alice.login.token
    ))
    .await
    .unwrap()
    .0;
    let chat = exchange_media(client.clone(), &a, &b, &alice, &bob).await;
    {
        use futures_util::{SinkExt, StreamExt};
        let keys = member_keys(client, &b, &bob.login.token, &chat.id).await;
        let reply = encrypt(&chat.id, "Ответ", &recipients(&keys, &alice.device_id));
        let sent: MessageDto = send_envelope(client, &b, &bob.login.token, &chat.id, reply)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(&messeger_shared::ClientEvent::Ping).unwrap(),
        ))
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut pong = false;
            let mut received = false;
            while !pong || !received {
                let msg = ws.next().await.unwrap().unwrap();
                if let Ok(event) =
                    serde_json::from_str::<messeger_shared::ServerEvent>(&msg.to_string())
                {
                    match event {
                        messeger_shared::ServerEvent::Pong => pong = true,
                        messeger_shared::ServerEvent::NewMessage { message, .. }
                            if message.id == sent.id =>
                        {
                            let clear = alice
                                .identity
                                .decrypt(
                                    message.e2e.as_ref().unwrap(),
                                    &chat.id,
                                    &alice.login.user.id,
                                    &alice.device_id,
                                )
                                .unwrap();
                            assert_eq!(
                                serde_json::from_slice::<MessagePayload>(&clear)
                                    .unwrap()
                                    .body,
                                "Ответ"
                            );
                            assert_eq!(
                                message.e2e.unwrap().ciphertext,
                                sent.e2e.as_ref().unwrap().ciphertext
                            );
                            received = true;
                        }
                        _ => (),
                    }
                }
            }
        })
        .await
        .expect("live WS message and pong");
    }
}

#[tokio::test]
async fn signed_handshake_is_fresh_bound_to_bridge_and_single_use() {
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{client::IntoClientRequest, Error},
    };
    let dir = tempfile::tempdir().unwrap();
    let home_dir = tempfile::tempdir().unwrap();
    let home = messeger_server::node::NodeIdentity::load_or_create(home_dir.path()).unwrap();
    let bridge = spawn(dir.path(), FederationMode::Off, free_port()).await;
    let client = reqwest::Client::new();
    let admin = claim_admin(&client, &bridge).await;
    let settings = format!("{}/api/admin/bridge/settings", bridge.base);
    client
        .patch(settings)
        .bearer_auth(admin)
        .json(&json!({"bridge_enabled":true,"bridge_mode":"open"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let endpoint = format!(
        "{}/api/bridge/v1/connect",
        bridge.base.replace("http:", "ws:")
    );
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let request = |ts: i64, target: String| {
        let mut req = endpoint.as_str().into_client_request().unwrap();
        let id = home.node_id();
        let signature = home.sign(&format!(
            "svyaz-bridge-connect-v1|{id}|{target}|{ts}|{nonce}"
        ));
        for (name, value) in [
            ("x-svyaz-node-id", id),
            ("x-svyaz-public-key", home.public_key_b64()),
            ("x-svyaz-timestamp", ts.to_string()),
            ("x-svyaz-nonce", nonce.clone()),
            ("x-svyaz-signature", signature),
        ] {
            req.headers_mut().insert(name, value.parse().unwrap());
        }
        req
    };
    let now = now_ms() / 1000;
    for (time, target) in [(now - 600, bridge.node_id()), (now, home.node_id())] {
        assert!(
            matches!(connect_async(request(time,target)).await,Err(Error::Http(r)) if r.status()==403)
        );
    }
    let (_socket, _) = connect_async(request(now, bridge.node_id())).await.unwrap();
    assert!(
        matches!(connect_async(request(now,bridge.node_id())).await,Err(Error::Http(r)) if r.status()==403)
    );
}
