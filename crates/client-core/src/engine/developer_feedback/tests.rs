use super::{
    open_records, parse_key, DeveloperFeedbackPayload, DeveloperFeedbackRecord,
    DeveloperFeedbackStatus, Inbox, STANDARD,
};
use base64::Engine as _;
use messeger_crypto::developer_feedback::seal_developer_feedback;
use messeger_shared::DeveloperFeedbackKind;

#[test]
fn key_formats_limits_and_clear() {
    let b64 = STANDARD.encode([7; 32]);
    let output = format!("\npublic_key_b64=ignored\r\n private_key_b64={b64}  \n");
    for valid in [&b64, &output] {
        assert_eq!(*parse_key(valid.as_bytes()).unwrap(), [7; 32]);
    }
    for invalid in [
        "???".into(),
        STANDARD.encode([0; 32]),
        STANDARD.encode([1; 31]),
        STANDARD.encode([1; 33]),
        format!("{b64}\n{b64}"),
        format!("{output}extra"),
        format!("public_key_b64={b64}"),
        format!("{b64}{}", " ".repeat(4096)),
    ] {
        assert!(parse_key(invalid.as_bytes()).is_err());
    }
    let state = Inbox::default();
    let epoch = state.epoch();
    state
        .install(epoch, parse_key(b64.as_bytes()).unwrap())
        .unwrap();
    assert!(state.loaded());
    let dir = std::env::temp_dir();
    let path = dir.join(format!("oversized-{}", uuid::Uuid::new_v4()));
    std::fs::write(&path, [b' '; 4097]).unwrap();
    assert!(state.load_file(state.epoch(), &dir).is_err());
    assert!(state.load_file(state.epoch(), &path).is_err());
    std::fs::remove_file(path).unwrap();
    assert!(state.loaded());
    state.clear();
    assert!(!state.loaded());
    assert!(state
        .install(epoch, parse_key(b64.as_bytes()).unwrap())
        .is_err());
    assert!(!state.loaded());
}

#[test]
fn bad_envelope_and_mismatched_id_are_isolated() {
    let secret = [7; 32];
    let public = crate::IdentityKeys::from_secret_bytes(secret).public_key();
    let payload = DeveloperFeedbackPayload {
        kind: DeveloperFeedbackKind::Bug,
        text: "sample".into(),
        contact: None,
        logs: None,
        platform: "desktop".into(),
        app_version: "test".into(),
    };
    let good = DeveloperFeedbackRecord {
        id: "1".into(),
        key_id: "test".into(),
        status: DeveloperFeedbackStatus::New,
        created_at: 1,
        resolved_at: None,
        envelope: seal_developer_feedback(public.as_bytes(), "test", &payload).unwrap(),
    };
    let mut broken = good.clone();
    broken.envelope.ciphertext.clear();
    let mut mismatch = good.clone();
    mismatch.key_id = "other".into();
    let rows = open_records(&secret, vec![broken, mismatch, good]);
    let json = serde_json::to_value(rows).unwrap();
    for i in [0usize, 1] {
        assert_eq!(json[i]["decrypt_error"], true);
        assert!(json[i].get("text").is_none());
        assert!(json[i].get("envelope").is_none());
    }
    assert_eq!(json[2]["text"], "sample");
    assert_eq!(json[2]["decrypt_error"], false);
}
