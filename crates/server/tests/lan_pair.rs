use messeger_server::{api::pairing::operate, db::Db, node::NodeIdentity};
use messeger_shared::{now_ms, pairing::Offer};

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
