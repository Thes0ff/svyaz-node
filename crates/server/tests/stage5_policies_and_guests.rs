use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use messeger_server::{api::default_test_config, spawn_test_server_with_state};
use messeger_shared::{ClientEvent, LoginResponse, ServerEvent};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[path = "common/ws.rs"]
mod ws;

#[path = "stage5/federation.rs"]
mod federation;
#[path = "stage5/limits.rs"]
mod limits;

async fn admin(client: &Client, base: &str) -> LoginResponse {
    client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"stagefive","password":"password-123","device_id":"stage5-host"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn branding_and_pack_are_admin_only_and_audited() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = admin(&client, &base).await.token;
    let path = |name: &str| format!("{base}/api/admin/{name}");
    assert!(!client
        .get(path("pack/export"))
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    for data in [
        json!({"support_url":"http://example.org"}),
        json!({"accent_color":"red"}),
        json!({"logo_url":"javascript:bad"}),
    ] {
        assert_eq!(
            client
                .patch(path("branding"))
                .bearer_auth(&token)
                .json(&data)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert!(client
        .post(path("branding/logo"))
        .bearer_auth(&token)
        .header("Content-Type", "image/png")
        .body("<svg/>")
        .send()
        .await
        .unwrap()
        .status()
        .is_client_error());
    client.patch(path("branding")).bearer_auth(&token).json(&json!({"display_name":"Дом","support_url":"https://example.org/help","accent_color":"#1289ab"})).send().await.unwrap().error_for_status().unwrap();
    let pack: Value = client
        .get(path("pack/export"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pack["branding"]["display_name"], "Дом");
    for secret in [
        &token[..],
        "password-123",
        "stagefive",
        "private_key",
        "setup_token",
    ] {
        assert!(!pack.to_string().contains(secret));
    }
    client
        .post(path("pack/import"))
        .bearer_auth(&token)
        .json(&pack)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let info: Value = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["branding"], pack["branding"]);
    assert_eq!(info["policies"]["guest_calls_enabled"], true);
    assert!(info["policies"].get("max_users").is_none());
    let log: Vec<Value> = client
        .get(path("audit-log?limit=2"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(log.len(), 2);
    assert_ne!(log[0]["id"], log[1]["id"]);
    task.abort();
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn join_sfu(socket: &mut Socket, room: &str) {
    let event = ClientEvent::GroupCallJoin {
        chat_id: room.into(),
    };
    socket
        .send(Message::Text(serde_json::to_string(&event).unwrap()))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while let Some(frame) = socket.next().await {
            if let Message::Text(text) = frame.unwrap() {
                match serde_json::from_str::<ServerEvent>(&text) {
                    Ok(ServerEvent::GroupCallSdp { kind, chat_id, .. }) if kind == "offer" => {
                        assert_eq!(chat_id, room);
                        return;
                    }
                    Ok(ServerEvent::Error { code, .. }) => panic!("SFU: {code}"),
                    _ => {}
                }
            }
        }
        panic!("socket closed before offer")
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn guest_is_scoped_to_one_live_room() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = default_test_config(dir.path());
    config.sfu_bind_addr = Some("127.0.0.1:0".into());
    config.sfu_public_ip = Some("127.0.0.1".into());
    config.turn_enabled = true;
    config.turn_bind_addr = "127.0.0.1:0".into();
    config.turn_public_ip = Some("127.0.0.1".into());
    config.public_url = "https://relay.example/bridge/svyaz1abc".into();
    let (addr, task, _) = spawn_test_server_with_state(config).await.unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = admin(&client, &base).await.token;
    let chat: Value = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&token)
        .json(&json!({"title":"Room","invitee_ids":[],"members":[]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let room = chat["id"].as_str().unwrap();
    let mut host = ws::connect(&base, &token, true).await;
    join_sfu(&mut host, room).await;
    let links = format!("{base}/api/calls/{room}/guest-links");
    let link: Value = client
        .post(&links)
        .bearer_auth(&token)
        .json(&json!({"ttl_minutes":30,"max_uses":2}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw = link["token"].as_str().unwrap();
    assert_eq!(
        link["url"],
        format!("https://relay.example/bridge/svyaz1abc/join/{raw}")
    );
    let public = format!("{base}/api/guest/calls/{raw}");
    let status: Value = client
        .get(&public)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["active"], true);
    let join = || {
        client
            .post(format!("{public}/join"))
            .json(&json!({"display_name":"Гость"}))
    };
    let session: Value = join()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let jwt = session["token"].as_str().unwrap();
    let claims = jwt.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(claims)
            .unwrap(),
    )
    .unwrap();
    assert!(claims["call_instance"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    let ice: Value = client
        .get(format!("{base}/api/guest/rooms/{room}/ice"))
        .bearer_auth(jwt)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!ice["ice_servers"].as_array().unwrap().is_empty());
    for path in [
        "chats",
        "contacts",
        "messages",
        "blobs",
        "identity/status",
        "admin/policies",
        "guest/rooms/other/ice",
    ] {
        let response = client
            .get(format!("{base}/api/{path}"))
            .bearer_auth(jwt)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        assert!(response.text().await.unwrap().contains("guest_forbidden"));
    }
    let (mut guest, _) = connect_async(format!("ws://{addr}/ws/guest/{room}"))
        .await
        .unwrap();
    guest
        .send(Message::Text(json!({"token":jwt}).to_string()))
        .await
        .unwrap();
    join_sfu(&mut guest, room).await;
    let list: Value = client
        .get(&links)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list[0]["use_count"], 1);
    assert!(!list.to_string().contains(raw));
    client
        .delete(format!("{links}/{}", link["id"].as_str().unwrap()))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(join().send().await.unwrap().status().is_client_error());
    task.abort();
}
