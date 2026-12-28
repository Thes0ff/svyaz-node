use super::*;
use messeger_crypto::developer_feedback::open_developer_feedback;
use messeger_shared::{DeveloperFeedbackEnvelope, DeveloperFeedbackKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[test]
fn validate_recipient_and_policy() {
    let url = "https://receiver.example";
    let key = STANDARD.encode([1; 32]);
    for valid in [
        url,
        "http://localhost:80",
        "http://127.0.0.1:8080/",
        "http://[::1]",
    ] {
        assert!(recipient(valid, "key-1.0_test", &key, None).is_some());
    }
    for invalid in [
        "",
        "http://receiver.example",
        "https://a@host",
        "https://host/path",
        "file:///x",
    ] {
        assert!(recipient(invalid, "kid", &key, None).is_none());
    }
    for kid in ["", "bad id", &"x".repeat(65)] {
        assert!(recipient(url, kid, &key, None).is_none());
    }
    for bad in [
        String::new(),
        STANDARD.encode([0; 32]),
        STANDARD.encode([1; 31]),
        "?".into(),
    ] {
        assert!(recipient(url, "kid", &bad, None).is_none());
    }
    assert!(recipient(url, "kid", &key, Some("false")).is_none());
    assert!(policy_enabled(&serde_json::json!({"policies": {}})).unwrap());
    assert!(!policy_enabled(
        &serde_json::json!({"policies": {"developer_feedback_enabled":false}})
    )
    .unwrap());
}

#[tokio::test]
async fn sealed_post_has_no_credentials_redirect_or_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let secret = [7u8; 32];
    let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret));
    let config = recipient(&origin, "test", &STANDARD.encode(public.as_bytes()), None).unwrap();
    let payload = DeveloperFeedbackPayload {
        kind: DeveloperFeedbackKind::Bug,
        text: "private test report".into(),
        contact: None,
        logs: Some("diagnostic sample".into()),
        platform: "test".into(),
        app_version: "test".into(),
    };
    for (status, expected) in [
        (201, Ok(())),
        (307, Err(NETWORK)),
        (429, Err("feedback_rate_limited")),
        (413, Err("feedback_too_large")),
        (503, Err("feedback_unavailable")),
        (404, Err("feedback_unavailable")),
    ] {
        let receive = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }
            let headers = headers.to_ascii_lowercase();
            assert!(headers.starts_with("post /api/developer-feedback http/1.1\r\n"));
            assert!(!headers.contains("authorization:") && !headers.contains("cookie:"));
            let len = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap();
            let mut body = vec![0; len.parse().unwrap()];
            reader.read_exact(&mut body).await.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains(&payload.text));
            let envelope: DeveloperFeedbackEnvelope = serde_json::from_slice(&body).unwrap();
            assert!(open_developer_feedback(&secret, &envelope).unwrap() == payload);
            let reply = format!("HTTP/1.1 {status} Test\r\nLocation: {origin}/api/feedback\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(send_sealed(&config, &payload), receive)
        })
        .await
        .unwrap();
        assert_eq!(result, expected);
    }
}
