//! End-to-end check of the native STUN/TURN client against the real embedded
//! relay: allocation with TURN REST credentials, a permission, a datagram in
//! both directions and a final `refresh(0)` release.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use messeger_media_sfu::turn::{rest_credentials, TurnConfig, TurnServer};
use messeger_native_call::turn::{IceServerConfig, StunTurnClient};

const REALM: &str = "svyaz";
const SECRET: &str = "test-turn-secret";

fn start_turn() -> (SocketAddr, TurnServer) {
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
    let mut config = TurnConfig::new(bind, REALM, SECRET);
    config.allow_private_peers = true;
    let server = TurnServer::prepare(config).expect("turn listener binds");
    let addr = server.local_addr();
    server.spawn();
    (addr, server)
}

#[test]
fn allocates_relays_datagrams_and_refreshes() {
    let (turn_addr, _turn) = start_turn();

    // Reflexive lookup on a plain `stun:` URL.
    let stun = IceServerConfig::stun(format!("stun:{turn_addr}"));
    let mut prober = StunTurnClient::connect(&stun).expect("stun client connects");
    let mapped = prober.binding().expect("binding succeeds");
    assert!(mapped.ip().is_loopback(), "reflexive address is loopback");
    assert_ne!(mapped.port(), 0, "reflexive address has a port");

    // Allocation with the TURN REST credential pair the server handed out.
    let (username, credential) = rest_credentials(SECRET, "alice", 600);
    let turn = IceServerConfig::turn(
        format!("turn:{turn_addr}?transport=udp"),
        username,
        credential,
    );
    let mut client = StunTurnClient::connect(&turn).expect("turn client connects");
    assert_eq!(client.server_addr(), turn_addr);

    let allocation = client.allocate().expect("allocation succeeds");
    assert_eq!(
        allocation.relayed.ip(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        "the relay answers on loopback"
    );
    assert_ne!(allocation.lifetime, 0, "the server grants a lifetime");

    let peer = UdpSocket::bind("127.0.0.1:0").expect("peer socket binds");
    peer.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("peer read timeout");
    let peer_addr = peer.local_addr().expect("peer address");

    client
        .create_permission(peer_addr)
        .expect("permission is installed");

    // Client -> peer through a Send indication.
    client.send_data(peer_addr, b"ping").expect("datagram sent");
    let mut buf = [0u8; 64];
    let (len, from) = peer.recv_from(&mut buf).expect("peer receives");
    assert_eq!(&buf[..len], b"ping");
    assert_eq!(from, allocation.relayed, "peer sees the relayed address");

    // Peer -> client comes back as a Data indication.
    peer.send_to(b"pong", allocation.relayed)
        .expect("peer replies");
    let (peer_seen, data) = client.recv_data().expect("data indication received");
    assert_eq!(peer_seen, peer_addr);
    assert_eq!(data, b"pong");

    // `refresh(0)` releases the allocation.
    assert_eq!(client.refresh(0).expect("refresh succeeds"), 0);
}

#[test]
fn debug_output_redacts_turn_credentials() {
    let config = IceServerConfig::turn(
        "turn:127.0.0.1:3578",
        "1700000000:42",
        "super-secret-credential",
    );
    let debug = format!("{config:?}");
    assert!(
        !debug.contains("super-secret-credential"),
        "TURN credential leaked into Debug: {debug}"
    );
    assert!(debug.contains("<redacted>"), "credential should be masked");
}
