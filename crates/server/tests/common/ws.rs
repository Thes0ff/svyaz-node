use futures_util::{SinkExt, StreamExt};
use messeger_shared::ServerEvent;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

/// Leave Ready in the stream only for tests that inspect the handshake themselves.
pub async fn connect(
    base: &str,
    token: &str,
    wait_ready: bool,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    let url = format!("{}/ws", base.replacen("http", "ws", 1));
    let (mut socket, _) = connect_async(url).await.expect("ws connect");
    socket
        .send(Message::Text(format!("Bearer {token}")))
        .await
        .expect("ws auth");
    if wait_ready {
        let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .expect("Ready timeout")
            .expect("socket closed")
            .expect("ws frame");
        assert!(
            matches!(frame, Message::Text(text) if matches!(ServerEvent::from_json(&text), ServerEvent::Ready { .. }))
        );
    }
    socket
}
