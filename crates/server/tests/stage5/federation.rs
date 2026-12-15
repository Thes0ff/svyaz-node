use messeger_server::{
    api::default_test_config,
    db::FederationPeer,
    federation::{self, S2sHeaders, TRUST_ALLOWED},
    spawn_test_server_with_state,
};
use messeger_shared::LoginResponse;
use reqwest::{Client, StatusCode};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

async fn register(client: &Client, base: &str, name: &str) -> LoginResponse {
    client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({"username":name,"password":"password-123","device_id":format!("{name}-device")}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap()
}

fn set_policy(db_path: &std::path::Path, mode: &str, rules: &[(&str, &str)]) {
    let conn = Connection::open(db_path).unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let policy = json!({
        "registration_mode":"open", "federation_policy":mode,
        "guest_calls_enabled":false, "max_upload_mb":100,
        "max_users":null, "media_retention_days":null
    });
    conn.execute(
        "INSERT OR REPLACE INTO node_settings(key,value,updated_at) VALUES('policies',?1,?2)",
        params![policy.to_string(), messeger_shared::now_ms()],
    )
    .unwrap();
    conn.execute("DELETE FROM federation_rules", []).unwrap();
    for (target, rule_type) in rules {
        conn.execute("INSERT INTO federation_rules(target,rule_type,note,created_at) VALUES (?1,?2,'stage5 test',?3)",
            params![target, rule_type, messeger_shared::now_ms()]).unwrap();
    }
}

fn add_peer(state: &messeger_server::AppState, node: &messeger_server::AppState, base_url: &str) {
    let now = messeger_shared::now_ms();
    state
        .db
        .upsert_federation_peer(&FederationPeer {
            node_id: node.node.node_id(),
            public_key: node.node.public_key_b64(),
            fingerprint: node.node.fingerprint(),
            base_url: base_url.to_owned(),
            node_name: node.config.node_name.clone(),
            trust_state: TRUST_ALLOWED.to_owned(),
            created_at: now,
            updated_at: now,
            last_seen_at: Some(now),
            last_error: None,
        })
        .unwrap();
}

async fn signed_ping(
    client: &Client,
    from: &messeger_server::AppState,
    to: &str,
) -> reqwest::Response {
    let path = federation::PING_PATH;
    let body = b"{}";
    let headers: S2sHeaders =
        federation::sign_s2s_request(&from.node, "POST", path, body, &from.advertised_url());
    headers
        .apply(client.post(format!("{to}{path}")))
        .body(body.to_vec())
        .send()
        .await
        .unwrap()
}

async fn error_code(response: reqwest::Response) -> String {
    let value: Value = response.json().await.unwrap();
    value["code"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn two_nodes_enforce_saved_federation_policy_both_directions() {
    // Both processes start with federation disabled by environment. An explicit
    // saved policy must still enable S2S and its outbox worker.
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let mut config_a = default_test_config(dir_a.path());
    let mut config_b = default_test_config(dir_b.path());
    config_a.federation_mode = federation::FederationMode::Off;
    config_b.federation_mode = federation::FederationMode::Off;
    config_a.federation_allow_private_net = true;
    config_b.federation_allow_private_net = true;
    let (addr_a, task_a, state_a) = spawn_test_server_with_state(config_a).await.unwrap();
    let (addr_b, task_b, state_b) = spawn_test_server_with_state(config_b).await.unwrap();
    let base_a = format!("http://{addr_a}");
    let base_b = format!("http://{addr_b}");
    add_peer(&state_a, &state_b, &base_b);
    add_peer(&state_b, &state_a, &base_a);
    let client = Client::new();

    let account_a = register(&client, &base_a, "stage5outbound").await;
    register(&client, &base_b, "stage5inbound").await;

    let legacy_off = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(legacy_off.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(legacy_off).await, "federation_disabled");

    // Explicit open (blocklist) policy allows the authenticated signed request,
    // despite both processes having started with federation_mode=off.
    set_policy(&dir_b.path().join("server.db"), "blocklist", &[]);
    let accepted = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(accepted.status(), StatusCode::OK);

    // A block rule can target either the peer id or its host (not the whole URL).
    set_policy(
        &dir_b.path().join("server.db"),
        "blocklist",
        &[("127.0.0.1", "block")],
    );
    let blocked_by_host = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(blocked_by_host.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(blocked_by_host).await, "federation_blocked");
    let a_id = state_a.node.node_id();
    set_policy(
        &dir_b.path().join("server.db"),
        "blocklist",
        &[(a_id.as_str(), "block")],
    );
    let blocked_by_id = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(blocked_by_id.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(blocked_by_id).await, "federation_blocked");

    // Allowlist requires a matching explicit rule even though this peer is
    // present in the legacy peer table; domain matching compares URL host.
    set_policy(
        &dir_b.path().join("server.db"),
        "allowlist",
        &[("127.0.0.1", "allow")],
    );
    let allowed = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    set_policy(&dir_b.path().join("server.db"), "allowlist", &[]);
    let denied_by_allowlist = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(denied_by_allowlist.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(denied_by_allowlist).await, "federation_blocked");

    set_policy(&dir_b.path().join("server.db"), "disabled", &[]);
    let disabled = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(disabled.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(disabled).await, "federation_blocked");

    // Outbound policy is enforced before attempting transport and reports its
    // stable policy codes through the real authenticated resolve endpoint.
    let resolve = || {
        client
            .post(format!("{base_a}/api/federation/users/resolve"))
            .bearer_auth(&account_a.token)
            .json(&json!({"handle":format!("someone@{base_b}")}))
    };
    set_policy(&dir_a.path().join("server.db"), "disabled", &[]);
    let outbound_disabled = resolve().send().await.unwrap();
    assert_eq!(outbound_disabled.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(outbound_disabled).await, "federation_blocked");
    set_policy(&dir_a.path().join("server.db"), "allowlist", &[]);
    let outbound_not_allowlisted = resolve().send().await.unwrap();
    assert_eq!(outbound_not_allowlisted.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        error_code(outbound_not_allowlisted).await,
        "federation_blocked"
    );
    set_policy(
        &dir_a.path().join("server.db"),
        "blocklist",
        &[("127.0.0.1", "block")],
    );
    let outbound = resolve().send().await.unwrap();
    assert_eq!(outbound.status(), StatusCode::FORBIDDEN);
    assert_eq!(error_code(outbound).await, "federation_blocked");

    // Re-enable outbound via a saved allowlist rule and prove a real exchange.
    set_policy(
        &dir_a.path().join("server.db"),
        "allowlist",
        &[("127.0.0.1", "allow")],
    );
    set_policy(&dir_b.path().join("server.db"), "open", &[]);
    let permitted = signed_ping(&client, &state_a, &base_b).await;
    assert_eq!(permitted.status(), StatusCode::OK);

    // The policy-enabled worker delivers a real outbox event to the other node.
    let peer = state_a
        .db
        .federation_peer_by_node_id(&state_b.node.node_id())
        .unwrap()
        .unwrap();
    let queued = federation::queue_test_event(&state_a, &peer).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if state_b
                .db
                .federation_event_seen(&state_a.node.node_id(), &queued.event_id)
                .unwrap()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();

    task_a.abort();
    task_b.abort();
}
