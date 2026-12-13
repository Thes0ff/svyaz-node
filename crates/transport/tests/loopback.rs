//! End-to-end loopback test: two obfuscated UDP sockets, a pinned-certificate
//! QUIC handshake, a bidirectional byte stream and an unreliable datagram.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use messeger_transport::{
    client_config, client_endpoint, generate_identity, server_endpoint, ObfuscatedUdpSocket,
};

const SERVER_KEY: [u8; 32] = [0x2Au8; 32];

async fn server_endpoint_for(
    key: [u8; 32],
) -> (
    quinn::Endpoint,
    messeger_transport::ServerIdentity,
    SocketAddr,
) {
    let socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), key)
        .await
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let identity = generate_identity().unwrap();
    let endpoint = server_endpoint(socket, &identity).unwrap();
    (endpoint, identity, addr)
}

#[tokio::test]
async fn quic_handshake_stream_and_datagram_survive_obfuscation() {
    let (server, identity, addr) = server_endpoint_for(SERVER_KEY).await;

    let accept = tokio::spawn(async move {
        let incoming = server.accept().await.expect("incoming");
        let conn = incoming.await.expect("handshake");
        let (mut send, mut recv) = conn.accept_bi().await.expect("bi stream");
        let request = recv.read_to_end(64 * 1024).await.expect("read request");
        send.write_all(b"pong").await.expect("write response");
        send.finish().expect("finish");
        let datagram = tokio::time::timeout(Duration::from_secs(2), conn.read_datagram())
            .await
            .expect("datagram timeout")
            .expect("datagram");
        (conn, request, datagram)
    });

    let client_socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), SERVER_KEY)
        .await
        .unwrap();
    let client_ep = client_endpoint(client_socket).unwrap();
    let cfg = client_config(identity.cert_blake3).unwrap();
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        messeger_transport::quic::connect(&client_ep, &cfg, addr),
    )
    .await
    .expect("connect timeout")
    .expect("connect");

    let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
    send.write_all(b"ping").await.expect("write");
    send.finish().expect("finish");
    let response = recv.read_to_end(64).await.expect("read");
    assert_eq!(response, b"pong");

    conn.send_datagram(Bytes::from_static(b"relay-signal"))
        .expect("send datagram");

    let (_server_conn, request, datagram) = accept.await.unwrap();
    assert_eq!(request, b"ping");
    assert_eq!(&datagram[..], b"relay-signal");
}

#[tokio::test]
async fn a_wrong_transport_key_gets_no_handshake() {
    let (server, identity, addr) = server_endpoint_for(SERVER_KEY).await;
    tokio::spawn(async move {
        // The server never sees a decryptable packet, so `accept` stays pending.
        let _ = tokio::time::timeout(Duration::from_secs(3), server.accept()).await;
    });

    let client_socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), [0x99u8; 32])
        .await
        .unwrap();
    let client_ep = client_endpoint(client_socket).unwrap();
    let cfg = client_config(identity.cert_blake3).unwrap();
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        messeger_transport::quic::connect(&client_ep, &cfg, addr),
    )
    .await;
    assert!(
        outcome.is_err(),
        "a peer with the wrong PSK must never complete a handshake"
    );
}

#[tokio::test]
async fn a_wrong_certificate_pin_is_rejected() {
    let (server, _identity, addr) = server_endpoint_for(SERVER_KEY).await;
    tokio::spawn(async move {
        if let Some(incoming) = server.accept().await {
            let _ = incoming.await;
        }
    });

    let client_socket = ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), SERVER_KEY)
        .await
        .unwrap();
    let client_ep = client_endpoint(client_socket).unwrap();
    let cfg = client_config([0u8; 32]).unwrap();
    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        messeger_transport::quic::connect(&client_ep, &cfg, addr),
    )
    .await;
    let failed = match outcome {
        Ok(Err(_)) | Err(_) => true,
        // A completed handshake would mean the pin was ignored.
        Ok(Ok(_)) => false,
    };
    assert!(failed, "an unpinned certificate must not be accepted");
}

#[tokio::test]
async fn oversized_quic_payloads_are_dropped_not_sent() {
    let socket = Arc::new(
        ObfuscatedUdpSocket::bind("127.0.0.1:0".parse().unwrap(), SERVER_KEY)
            .await
            .unwrap(),
    );
    let payload = vec![0u8; messeger_transport::MAX_WIRE_PAYLOAD + 1];
    assert!(messeger_transport::encode_packet(&SERVER_KEY, &payload).is_none());
    assert!(socket.local_addr().is_ok());
}
