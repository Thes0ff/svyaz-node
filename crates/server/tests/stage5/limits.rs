#[path = "../common/e2e.rs"]
mod e2e;
use messeger_server::{api::default_test_config, relay::AcceptMedia, spawn_test_server_with_state};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};

async fn admin(client: &Client, base: &str) -> String {
    let response: Value = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"limitadmin","password":"password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    response["token"].as_str().unwrap().to_owned()
}

async fn set_policies(client: &Client, base: &str, token: &str, policies: Value) {
    client
        .patch(format!("{base}/api/admin/policies"))
        .bearer_auth(token)
        .json(&policies)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test]
async fn storage_limits_round_trip_and_reject_invalid_fields() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = admin(&client, &base).await;
    let settings = "node/settings";
    let policies = "policies";
    for limit in [1, 32768, 20000] {
        set_policies(
            &client,
            &base,
            &token,
            json!({"max_upload_mb":limit,"media_retention_days":3650}),
        )
        .await;
        let saved: Value = client
            .get(format!("{base}/api/admin/policies"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(saved["max_upload_mb"], limit);
    }
    let upload = "Макс. загрузка: целое число от 1 до 32768 МиБ";
    for (route, patch, message) in [
        (policies, json!({"max_upload_mb":0}), upload),
        (policies, json!({"max_upload_mb":-1}), upload),
        (policies, json!({"max_upload_mb":1.5}), upload),
        (policies, json!({"max_upload_mb":32769}), upload),
        (policies, json!({"max_upload_mb":u64::MAX}), upload),
        (
            policies,
            json!({"media_retention_days":3651}),
            "Срок хранения медиа: от 1 до 3650 целых дней или пустое поле",
        ),
        (
            settings,
            json!({"media_max_disk_gb":-1}),
            "Максимум хранилища: целое число от 1 до 1000000 ГБ",
        ),
        (
            settings,
            json!({"media_max_disk_gb":1000001}),
            "Максимум хранилища: целое число от 1 до 1000000 ГБ",
        ),
        (
            settings,
            json!({"media_ttl_days":0}),
            "Срок хранения: от 1 до 3650 целых дней",
        ),
    ] {
        let response = client
            .patch(format!("{base}/api/admin/{route}"))
            .header("Accept-Language", "ru")
            .bearer_auth(&token)
            .json(&patch)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.json::<Value>().await.unwrap()["message"], message);
    }
    task.abort();
}

#[tokio::test]
async fn admin_can_toggle_developer_feedback_and_public_node_info_exposes_it() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = admin(&client, &base).await;

    let initial: Value = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["policies"]["developer_feedback_enabled"], true);

    set_policies(
        &client,
        &base,
        &token,
        json!({"developer_feedback_enabled":false}),
    )
    .await;

    let saved: Value = client
        .get(format!("{base}/api/admin/policies"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["developer_feedback_enabled"], false);

    let public: Value = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(public["policies"]["developer_feedback_enabled"], false);
    task.abort();
}

#[tokio::test]
async fn closed_registration_and_atomic_user_cap_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let _admin = admin(&client, &base).await;

    set_policies(
        &client,
        &base,
        &_admin,
        json!({"registration_mode":"closed"}),
    )
    .await;
    let closed = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"closeduser","password":"password-123"}))
        .send()
        .await
        .unwrap();
    assert_eq!(closed.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        closed.json::<Value>().await.unwrap()["code"],
        "registration_closed"
    );

    set_policies(
        &client,
        &base,
        &_admin,
        json!({"registration_mode":"open","max_users":1}),
    )
    .await;
    let capped = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"cappeduser","password":"password-123"}))
        .send()
        .await
        .unwrap();
    assert_eq!(capped.status(), StatusCode::FORBIDDEN);
    assert_eq!(state.db.count_users().unwrap(), 1);
    task.abort();
}

#[tokio::test]
async fn chunked_upload_init_obeys_runtime_upload_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let token = admin(&client, &base).await;
    let chat: Value = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(&token)
        .json(&json!({"title":"upload limit","invitee_ids":[],"members":[]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    set_policies(&client, &base, &token, json!({"max_upload_mb":1})).await;
    let response = client.post(format!("{base}/api/media/uploads/init"))
        .bearer_auth(&token)
        .json(&json!({"message_id":"oversize","chat_id":chat["id"],"kind":"file","mime":"application/octet-stream","size_bytes":1_048_577,"chunk_count":2}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    task.abort();
}

#[tokio::test]
async fn admin_ban_revokes_sessions_and_unban_restores_login() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, _) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let admin_token = admin(&client, &base).await;
    client
        .patch(format!("{base}/api/admin/policies"))
        .bearer_auth(&admin_token)
        .json(&json!({"registration_mode":"open"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let target: Value = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"ban-target","password":"password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = target["user"]["id"].as_str().unwrap();
    let target_token = target["token"].as_str().unwrap();
    client
        .post(format!("{base}/api/admin/users/{target_id}/ban"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let listed: Value = client
        .get(format!("{base}/api/admin/users"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let banned_row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["user_id"].as_str() == Some(target_id))
        .expect("banned user in admin list");
    assert_eq!(banned_row["banned"], true);
    assert_eq!(
        client
            .get(format!("{base}/api/chats"))
            .bearer_auth(target_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let login = client
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username":"ban-target","password":"password-123"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::FORBIDDEN);
    client
        .delete(format!("{base}/api/admin/users/{target_id}/ban"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let listed: Value = client
        .get(format!("{base}/api/admin/users"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let unbanned_row = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["user_id"].as_str() == Some(target_id))
        .expect("unbanned user in admin list");
    assert_eq!(unbanned_row["banned"], false);
    let login: Value = client
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username":"ban-target","password":"password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(login["token"].as_str().is_some());
    task.abort();
}

#[tokio::test]
async fn configured_retention_removes_aged_blob_and_keeps_fresh_blob() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, task, state) = spawn_test_server_with_state(default_test_config(dir.path()))
        .await
        .unwrap();
    let client = Client::new();
    let base = format!("http://{addr}");
    let login: Value = client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":"retentionadmin","password":"password-123"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = login["token"].as_str().unwrap();
    let user_id = login["user"]["id"].as_str().unwrap();
    let chat: Value = client
        .post(format!("{base}/api/chats/group"))
        .bearer_auth(token)
        .json(&json!({"title":"retention","invitee_ids":[],"members":[]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let chat_id = chat["id"].as_str().unwrap();
    let now = messeger_shared::now_ms();
    let aged = state
        .relay
        .accept(AcceptMedia {
            message_id: "aged-retention".into(),
            chat_id: chat_id.into(),
            sender_id: user_id.into(),
            sender_device_id: "retention-device".into(),
            kind: messeger_shared::MediaKind::File,
            mime: "application/octet-stream".into(),
            width: None,
            height: None,
            duration_ms: None,
            bytes: b"aged ciphertext".to_vec(),
            blake3: None,
            e2e_envelope: Some(e2e::media_envelope(chat_id)),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        })
        .unwrap()
        .media
        .media_id;
    let fresh = state
        .relay
        .accept(AcceptMedia {
            message_id: "fresh-retention".into(),
            chat_id: chat_id.into(),
            sender_id: user_id.into(),
            sender_device_id: "retention-device".into(),
            kind: messeger_shared::MediaKind::File,
            mime: "application/octet-stream".into(),
            width: None,
            height: None,
            duration_ms: None,
            bytes: b"fresh ciphertext".to_vec(),
            blake3: None,
            e2e_envelope: Some(e2e::media_envelope(chat_id)),
            reply_to_message_id: None,
            thread_root_id: None,
            preview_media_id: None,
        })
        .unwrap()
        .media
        .media_id;
    let conn = rusqlite::Connection::open(state.db.path()).unwrap();
    conn.execute(
        "UPDATE media_blobs SET created_at=?1 WHERE media_id=?2",
        rusqlite::params![now - 3 * 24 * 60 * 60 * 1000i64, aged],
    )
    .unwrap();
    drop(conn);
    set_policies(&client, &base, token, json!({"media_retention_days":1})).await;
    client
        .post(format!("{base}/api/admin/storage/prune"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(!state.relay.blob_path(&aged).exists());
    assert!(state.relay.blob_path(&fresh).exists());
    task.abort();
}
