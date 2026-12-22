use messeger_shared::{ratchet::*, SendTextRequest};
use serde_json::json;

#[test]
fn legacy_escrow_does_not_accept_ratchet_state() {
    let mut body = json!({"device_id":"d","identity_secret":"legacy"});
    assert!(serde_json::from_value::<messeger_shared::IdentityBackupRequest>(body.clone()).is_ok());
    body["olm_pickle"] = json!("must never be archived");
    assert!(serde_json::from_value::<messeger_shared::IdentityBackupRequest>(body).is_err());
}

#[test]
fn legacy_bytes_and_future_versions_are_isolated() {
    for version in [1, 2] {
        let raw = format!(
            r#"{{"e2e_version":{version},"ephemeral_public":"p","ciphertext":"c","nonce":"n","wrapped_keys":[]}}"#
        );
        let WireEnvelope::Legacy(old) = WireEnvelope::parse(&raw).unwrap() else {
            panic!()
        };
        assert_eq!(serde_json::to_string(&old).unwrap(), raw);
    }
    let future = r#"{ "e2e_version":4, "body":"opaque" }"#;
    assert!(
        matches!(WireEnvelope::parse(future), Ok(WireEnvelope::Unknown(bytes)) if bytes == future)
    );
}

#[test]
fn signatures_use_big_endian_lengths_and_fixed_order() {
    let mut caps = E2eeCapabilities {
        node_id: "n".into(),
        versions: vec![2],
        flags: vec!["fed3".into()],
        issued_at: 1,
        expires_at: 2,
        signature: String::new(),
    };
    assert_eq!(caps.signing_payload(), b"\0\0\0\x1asvyaz-e2ee-capabilities-v1\0\0\0\x01n\0\0\0\x01\0\0\0\0\0\0\0\x02\0\0\0\x01\0\0\0\x04fed3\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\x02");
    assert!(caps.fresh_for("n", 1));
    assert!(!caps.fresh_for("peer", 1));
    assert!(!caps.fresh_for("n", 2));
    assert!(!caps.supports_ratchet(true));
    caps.versions.push(3);
    caps.flags = ["prekeys1", "events3", "ratchet3"]
        .map(String::from)
        .to_vec();
    assert!(caps.supports_ratchet(false));
    assert!(!caps.supports_ratchet(true));
    caps.flags.push("fed3".into());
    assert!(caps.supports_ratchet(true));
    caps.flags.push("fed3".into());
    assert!(!caps.fresh_for("n", 1));
}

#[test]
fn strict_olm_and_megolm() {
    let hash = "A".repeat(43);
    let part = json!({"to":{"node_id":"n","identity_id":"i","device_id":"d","generation":1},"session_id":hash,"message_type":0,"ciphertext":"AQI"});
    let mut wire = json!({"e2e_version":3,"suite":"olm1","event_id":"550e8400-e29b-41d4-a716-446655440000","chat_id":"c","sender_device":"s","generation":1,"epoch":1,"roster_hash":hash,"payload":[part]});
    let valid = |v: &serde_json::Value| {
        matches!(
            WireEnvelope::parse(&v.to_string()),
            Ok(WireEnvelope::Ratchet(_))
        )
    };
    assert!(valid(&wire));
    assert!(SendTextRequest::lan_text(&wire.to_string()).is_none());
    for (name, value) in [
        ("body", json!(null)),
        ("suite", json!("other")),
        ("epoch", json!(0)),
        ("payload", json!([part, part])),
        ("payload", json!(vec![part.clone(); 257])),
    ] {
        let mut bad = wire.clone();
        bad[name] = value;
        assert!(!valid(&bad));
    }
    wire["suite"] = json!("megolm1");
    assert!(!valid(&wire));
    wire["payload"] = json!({"session_id":hash,"ciphertext":"AQI"});
    assert!(valid(&wire));
    for bad in ["!".into(), "A".repeat(1_100_000)] {
        wire["payload"]["ciphertext"] = json!(bad);
        assert!(!valid(&wire));
    }
}
