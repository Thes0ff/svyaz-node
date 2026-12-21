use messeger_shared::pairing::*;

#[test]
fn strict_fields_and_sas() {
    for bad in ["", " a", "a|b", &"x".repeat(129)] {
        assert!(!valid_user(bad));
    }
    for bad in [
        "http://example.org:80",
        "http://192.168.1.1:0",
        "http://u@127.0.0.1:80",
        "http://127.0.0.1:80/x",
        "http://8.8.8.8:80",
    ] {
        assert!(!local_url(bad));
    }
    let raw = r#"{"v":1,"base_url":"http://192.168.1.1:8443","node_id":"svyaz1abcdefghijklmnopqrstuvwxyz","node_public_key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","offer_id":"7d935fea-7b11-4c3a-a98c-9262bbb98355","expires_at":180000,"signature":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="}"#;
    let qr = Offer::parse(raw, 1).unwrap();
    assert_eq!(serde_json::to_string(&qr).unwrap(), raw);
    assert!(Offer::parse(raw, 180000).is_none());
    for bad in [
        raw.replace("4c3a", "1c3a"),
        raw.replace("\"v\":1", "\"v\":2"),
        raw.replace('{', "{\"extra\":true,"),
    ] {
        assert!(Offer::parse(&bad, 1).is_none());
    }
    let mut claim = Claim {
        offer_id: qr.offer_id.clone(),
        client_nonce: uuid::Uuid::new_v4().to_string(),
        user_id: "alice".into(),
        client_public_key: qr.node_public_key.clone(),
    };
    let sas = claim.sas(&qr.node_id, &qr.node_public_key);
    let copy: Claim = serde_json::from_str(&serde_json::to_string(&claim).unwrap()).unwrap();
    assert_eq!(sas, copy.sas(&qr.node_id, &qr.node_public_key));
    claim.user_id.push('2');
    assert_ne!(sas, claim.sas(&qr.node_id, &qr.node_public_key));
}
