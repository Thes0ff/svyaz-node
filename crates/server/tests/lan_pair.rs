use messeger_server::{api::pairing::operate, db::Db, node::NodeIdentity};
use messeger_shared::{now_ms, pairing::*};

#[test]
fn bounded_local_offers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.db");
    Db::open(&path).unwrap();
    let db = &mut rusqlite::Connection::open(path).unwrap();
    let node = NodeIdentity::load_or_create(dir.path()).unwrap();
    assert!(operate(db, &node, "create", "http://example.org").is_err());
    for _ in 0..8 {
        let value = operate(db, &node, "create", "http://127.0.0.1:8088").unwrap();
        assert!(Offer::parse(&value.to_string(), now_ms()).is_some());
    }
    assert!(operate(db, &node, "create", "http://127.0.0.1:8088").is_err());
    assert_eq!(
        operate(db, &node, "list", "").unwrap(),
        serde_json::json!([])
    );
}

#[tokio::test]
async fn cli_only_decisions_expiry_signatures_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _) =
        messeger_server::spawn_test_server(messeger_server::api::default_test_config(dir.path()))
            .await
            .unwrap();
    let node = NodeIdentity::load_or_create(dir.path()).unwrap();
    let client_dir = tempfile::tempdir().unwrap();
    let client = NodeIdentity::load_or_create(client_dir.path()).unwrap();
    let db = &mut rusqlite::Connection::open(dir.path().join("server.db")).unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |path: &str| http.post(format!("{base}/api/lan/pair/{path}"));
    for action in ["create", "list", "approve", "reject", "revoke"] {
        assert!(!post(action)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success());
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_svyaz-server"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["--lan-pair-json", "create", &base])
        .output()
        .unwrap();
    assert!(output.status.success());
    let qr = Offer::parse(std::str::from_utf8(&output.stdout).unwrap(), now_ms()).unwrap();
    let mut hello = Challenge {
        offer_id: qr.offer_id,
        client_nonce: uuid::Uuid::new_v4().to_string(),
    };
    db.execute("UPDATE lan_pairs SET expires=0", []).unwrap();
    assert_eq!(
        post("hello").json(&hello).send().await.unwrap().status(),
        403
    );
    let value = operate(db, &node, "create", &base).unwrap();
    hello.offer_id = value["offer_id"].as_str().unwrap().into();
    assert_eq!(
        post("hello").json(&hello).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        post("hello").json(&hello).send().await.unwrap().status(),
        403
    );
    let mut r = Request {
        claim: Claim {
            offer_id: hello.offer_id,
            client_nonce: hello.client_nonce,
            user_id: "alice".into(),
            client_public_key: client.public_key_b64(),
        },
        signature: client.sign("other"),
    };
    assert_eq!(post("claim").json(&r).send().await.unwrap().status(), 403);
    for id in ["", "a|b", &"a".repeat(129), "alice"] {
        r.claim.user_id = id.to_owned();
        r.signature = client.sign(&r.claim.payload(&node.node_id(), &node.public_key_b64()));
        let response = post("claim").json(&r).send().await.unwrap();
        assert_eq!(response.status(), if id == "alice" { 200 } else { 403 });
    }
    assert_eq!(post("claim").json(&r).send().await.unwrap().status(), 403);
    let list = operate(db, &node, "list", "").unwrap();
    let id = list[0]["id"].as_str().unwrap();
    operate(db, &node, "reject", id).unwrap();
    assert!(operate(db, &node, "approve", id).is_err());
    let reply: Reply = post("status")
        .json(&r.claim)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply.status, Status::Rejected);
    assert!(messeger_server::node::verify_signature(
        &node.public_key_b64(),
        &r.claim
            .result(&node.node_id(), &node.public_key_b64(), reply.status),
        &reply.signature
    ));
    assert!(!post("status")
        .json(&r.claim)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
}
