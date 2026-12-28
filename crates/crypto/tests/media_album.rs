use messeger_crypto::MessagePayload;

#[test]
fn optional_album_id_preserves_legacy_json() {
    for json in [
        r#"{"body":"hello"}"#,
        r#"{"body":"","media_mime":"image/jpeg"}"#,
    ] {
        let payload: MessagePayload = serde_json::from_str(json).unwrap();
        assert_eq!(payload.album_id, None);
        assert_eq!(serde_json::to_string(&payload).unwrap(), json);
    }
    let mut payload = MessagePayload::text("caption");
    payload.album_id = Some("unique".into());
    let decoded: MessagePayload =
        serde_json::from_slice(&serde_json::to_vec(&payload).unwrap()).unwrap();
    assert_eq!(decoded.album_id, payload.album_id);
}

#[test]
fn invalid_album_metadata_does_not_hide_content() {
    for value in serde_json::json!([null, "", "  ", "x".repeat(65), 1, {}, []])
        .as_array()
        .unwrap()
    {
        let decoded: MessagePayload =
            serde_json::from_value(serde_json::json!({"body":"ok", "album_id":value})).unwrap();
        assert_eq!(decoded.body, "ok");
        assert_eq!(decoded.album_id, None);
    }
}
