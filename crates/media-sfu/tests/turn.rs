//! End-to-end checks for the embedded STUN/TURN relay.
//!
//! Everything here speaks raw UDP/STUN against a real worker thread: binding,
//! the 401 challenge, long-term credentials, allocations, permissions, Send/Data
//! indications and ChannelData framing. The relay is bound to `127.0.0.1:0`, so
//! `allow_private_peers` is enabled for the happy paths and disabled where the
//! guard itself is under test.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use messeger_media_sfu::stun::{
    build, decode_xor_address, encode_with_integrity, long_term_key, rest_credential,
    verify_integrity, xor_address_attr, StunMessage, ALLOCATE_ERROR, ALLOCATE_REQUEST,
    ALLOCATE_SUCCESS, ATTR_CHANNEL_NUMBER, ATTR_DATA, ATTR_NONCE, ATTR_REALM,
    ATTR_REQUESTED_TRANSPORT, ATTR_USERNAME, ATTR_XOR_MAPPED_ADDRESS, ATTR_XOR_PEER_ADDRESS,
    ATTR_XOR_RELAYED_ADDRESS, BINDING_REQUEST, BINDING_SUCCESS, CHANNEL_BIND_ERROR,
    CHANNEL_BIND_REQUEST, CHANNEL_BIND_SUCCESS, CREATE_PERMISSION_ERROR, CREATE_PERMISSION_REQUEST,
    CREATE_PERMISSION_SUCCESS, DATA_INDICATION, SEND_INDICATION,
};
use messeger_media_sfu::turn::{rest_credentials, TurnConfig, TurnServer};

const REALM: &str = "svyaz";
const SECRET: &str = "test-turn-secret";

struct Creds {
    username: String,
    key: Vec<u8>,
    nonce: String,
}

fn start(allow_private_peers: bool) -> (SocketAddr, TurnServer) {
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
    let mut config = TurnConfig::new(bind, REALM, SECRET);
    config.allow_private_peers = allow_private_peers;
    let server = TurnServer::prepare(config).expect("turn listener binds");
    let addr = server.local_addr();
    server.spawn();
    (addr, server)
}

fn client_socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("client socket binds");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    socket
}

fn send(socket: &UdpSocket, target: SocketAddr, raw: &[u8]) {
    socket.send_to(raw, target).expect("datagram sent");
}

fn recv(socket: &UdpSocket) -> Vec<u8> {
    let mut buf = [0u8; 2048];
    let (len, _) = socket.recv_from(&mut buf).expect("datagram received");
    buf[..len].to_vec()
}

fn request(socket: &UdpSocket, server: SocketAddr, raw: &[u8]) -> (Vec<u8>, StunMessage) {
    send(socket, server, raw);
    let response = recv(socket);
    let parsed = StunMessage::parse(&response).expect("stun response parses");
    (response, parsed)
}

fn challenge(socket: &UdpSocket, server: SocketAddr, txid: [u8; 12]) -> (String, String) {
    let raw = build(
        ALLOCATE_REQUEST,
        txid,
        vec![(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
    )
    .encode();
    let (_, message) = request(socket, server, &raw);
    assert_eq!(
        message.typ, ALLOCATE_ERROR,
        "the first Allocate must be challenged"
    );
    assert_eq!(message.error_code().expect("error code").0, 401);
    (
        message.realm().expect("realm in the challenge"),
        message.nonce().expect("nonce in the challenge"),
    )
}

fn creds_for(user_id: &str, ttl_secs: u64, nonce: String) -> Creds {
    let (username, password) = rest_credentials(SECRET, user_id, ttl_secs);
    let key = long_term_key(&username, REALM, &password);
    Creds {
        username,
        key: key.to_vec(),
        nonce,
    }
}

fn authed(typ: u16, txid: [u8; 12], creds: &Creds, extra: Vec<(u16, Vec<u8>)>) -> Vec<u8> {
    let mut attrs = vec![
        (ATTR_USERNAME, creds.username.as_bytes().to_vec()),
        (ATTR_REALM, REALM.as_bytes().to_vec()),
        (ATTR_NONCE, creds.nonce.as_bytes().to_vec()),
    ];
    attrs.extend(extra);
    encode_with_integrity(typ, txid, attrs, Some(&creds.key))
}

fn allocate(socket: &UdpSocket, server: SocketAddr, creds: &Creds) -> (SocketAddr, StunMessage) {
    let raw = authed(
        ALLOCATE_REQUEST,
        [0x22; 12],
        creds,
        vec![(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
    );
    let (response, message) = request(socket, server, &raw);
    assert_eq!(message.typ, ALLOCATE_SUCCESS, "allocation succeeds");
    assert!(
        verify_integrity(&response, &creds.key),
        "the success response is signed with the long-term key"
    );
    assert_eq!(message.lifetime(), Some(600));
    let relayed = decode_xor_address(
        message
            .attr(ATTR_XOR_RELAYED_ADDRESS)
            .expect("relayed address"),
        &message.transaction_id,
    )
    .expect("relayed address decodes");
    assert_eq!(relayed.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    (relayed, message)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[test]
fn binding_returns_the_reflexive_address() {
    let (server, _turn) = start(true);
    let socket = client_socket();
    let txid = [0x11; 12];

    let raw = build(BINDING_REQUEST, txid, Vec::new()).encode();
    let (_, message) = request(&socket, server, &raw);

    assert_eq!(message.typ, BINDING_SUCCESS);
    assert_eq!(message.transaction_id, txid);
    let mapped = decode_xor_address(
        message
            .attr(ATTR_XOR_MAPPED_ADDRESS)
            .expect("mapped address"),
        &message.transaction_id,
    )
    .expect("mapped address decodes");
    assert_eq!(mapped, socket.local_addr().expect("client address"));
}

#[test]
fn allocate_relays_datagrams_in_both_directions() {
    let (server, _turn) = start(true);
    let client = client_socket();
    let peer = client_socket();
    let peer_addr = peer.local_addr().expect("peer address");

    let (realm, nonce) = challenge(&client, server, [0x21; 12]);
    assert_eq!(realm, REALM);
    let creds = creds_for("alice", 600, nonce);
    let (relayed, _) = allocate(&client, server, &creds);

    // CreatePermission for the peer IP.
    let txid = [0x23; 12];
    let raw = authed(
        CREATE_PERMISSION_REQUEST,
        txid,
        &creds,
        vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer_addr, &txid)],
    );
    let (response, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CREATE_PERMISSION_SUCCESS);
    assert!(verify_integrity(&response, &creds.key));

    // Client -> peer through a Send indication.
    let txid = [0x24; 12];
    let attrs = vec![
        xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer_addr, &txid),
        (ATTR_DATA, b"ping".to_vec()),
    ];
    send(
        &client,
        server,
        &build(SEND_INDICATION, txid, attrs).encode(),
    );
    assert_eq!(recv(&peer), b"ping");

    // Peer -> client comes back as a Data indication with the peer address.
    send(&peer, relayed, b"pong");
    let raw = recv(&client);
    let message = StunMessage::parse(&raw).expect("data indication parses");
    assert_eq!(message.typ, DATA_INDICATION);
    assert_eq!(message.xor_peer_address(), Some(peer_addr));
    assert_eq!(message.data(), Some(&b"pong"[..]));
}

#[test]
fn channel_bind_switches_to_channel_data_frames() {
    let (server, _turn) = start(true);
    let client = client_socket();
    let peer = client_socket();
    let peer_addr = peer.local_addr().expect("peer address");

    let (_, nonce) = challenge(&client, server, [0x31; 12]);
    let creds = creds_for("bob", 600, nonce);
    let (relayed, _) = allocate(&client, server, &creds);

    let channel: u16 = 0x4001;
    let txid = [0x32; 12];
    let mut channel_value = channel.to_be_bytes().to_vec();
    channel_value.extend_from_slice(&[0, 0]);
    let raw = authed(
        CHANNEL_BIND_REQUEST,
        txid,
        &creds,
        vec![
            (ATTR_CHANNEL_NUMBER, channel_value),
            xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer_addr, &txid),
        ],
    );
    let (response, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CHANNEL_BIND_SUCCESS);
    assert!(verify_integrity(&response, &creds.key));

    // A bound channel carries client -> peer traffic as ChannelData.
    let payload = b"channel-ping";
    let mut frame = channel.to_be_bytes().to_vec();
    frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    frame.extend_from_slice(payload);
    send(&client, server, &frame);
    assert_eq!(recv(&peer), payload);

    // And peer -> client traffic as well.
    send(&peer, relayed, b"channel-pong");
    let raw = recv(&client);
    assert!(raw.len() >= 4, "channel data frame is long enough");
    assert_eq!(u16::from_be_bytes([raw[0], raw[1]]), channel);
    let length = u16::from_be_bytes([raw[2], raw[3]]) as usize;
    assert_eq!(&raw[4..4 + length], b"channel-pong");
}

#[test]
fn wave3c_turn_renewal() {
    use messeger_media_sfu::stun::{REFRESH_REQUEST, REFRESH_SUCCESS};
    let (server, _worker) = start(true);
    let socket = client_socket();
    let (_, nonce) = challenge(&socket, server, [1; 12]);
    let mut creds = creds_for("call:long", 1, nonce);
    allocate(&socket, server, &creds);
    let expiry = creds
        .username
        .split(':')
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    while now_unix() <= expiry {
        std::thread::sleep(Duration::from_millis(20));
    }
    creds.nonce =
        messeger_media_sfu::turn::make_nonce(SECRET.as_bytes(), server.ip(), now_unix() - 900);
    let stale = authed(REFRESH_REQUEST, [3; 12], &creds, vec![]);
    let (bytes, challenge) = request(&socket, server, &stale);
    assert_eq!(challenge.error_code().unwrap().0, 438);
    assert!(verify_integrity(&bytes, &creds.key));
    creds.nonce = challenge.nonce().unwrap();
    let raw = authed(REFRESH_REQUEST, [2; 12], &creds, vec![]);
    assert_eq!(request(&socket, server, &raw).1.typ, REFRESH_SUCCESS);
    assert_eq!(
        request(&client_socket(), server, &raw)
            .1
            .error_code()
            .unwrap()
            .0,
        401
    );
}

#[test]
fn wrong_password_and_expired_credentials_are_rejected() {
    let (server, _turn) = start(true);
    let client = client_socket();
    let (_, nonce) = challenge(&client, server, [0x41; 12]);

    // Correct username format, wrong HMAC secret: MESSAGE-INTEGRITY fails.
    let (username, _) = rest_credentials(SECRET, "mallory", 600);
    let bad_key = long_term_key(
        &username,
        REALM,
        &rest_credential(b"not-the-secret", &username),
    );
    let bad = Creds {
        username,
        key: bad_key.to_vec(),
        nonce: nonce.clone(),
    };
    let raw = authed(
        ALLOCATE_REQUEST,
        [0x42; 12],
        &bad,
        vec![(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, ALLOCATE_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 401);

    // Correct signature, but the TURN REST username has already expired.
    let username = format!("{}:alice", now_unix().saturating_sub(60));
    let password = rest_credential(SECRET.as_bytes(), &username);
    let key = long_term_key(&username, REALM, &password);
    let expired = Creds {
        username,
        key: key.to_vec(),
        nonce,
    };
    let raw = authed(
        ALLOCATE_REQUEST,
        [0x43; 12],
        &expired,
        vec![(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0])],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, ALLOCATE_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 401);
}

#[test]
fn private_peers_are_refused_when_the_guard_is_on() {
    let (server, _turn) = start(false);
    let client = client_socket();
    let (_, nonce) = challenge(&client, server, [0x51; 12]);
    let creds = creds_for("carol", 600, nonce);
    let (_relayed, _) = allocate(&client, server, &creds);

    let peer_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 9).into();

    let txid = [0x52; 12];
    let raw = authed(
        CREATE_PERMISSION_REQUEST,
        txid,
        &creds,
        vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer_addr, &txid)],
    );
    let (response, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CREATE_PERMISSION_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 403);
    assert!(verify_integrity(&response, &creds.key));

    let txid = [0x53; 12];
    let mut channel_value = 0x4002u16.to_be_bytes().to_vec();
    channel_value.extend_from_slice(&[0, 0]);
    let raw = authed(
        CHANNEL_BIND_REQUEST,
        txid,
        &creds,
        vec![
            (ATTR_CHANNEL_NUMBER, channel_value),
            xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer_addr, &txid),
        ],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CHANNEL_BIND_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 403);
}

#[test]
fn stateless_nonce_needs_no_server_state() {
    let secret = SECRET.as_bytes();
    let ip: IpAddr = "203.0.113.44".parse().expect("source ip");
    let other: IpAddr = "203.0.113.45".parse().expect("source ip");
    let now = now_unix();
    let nonce = messeger_media_sfu::turn::make_nonce(secret, ip, now);

    // `verify_nonce` only needs the shared secret, the source IP and the clock:
    // no per-client entry is stored between the challenge and the request.
    assert!(messeger_media_sfu::turn::verify_nonce(
        secret, ip, &nonce, now
    ));
    assert!(messeger_media_sfu::turn::verify_nonce(
        secret,
        ip,
        &nonce,
        now + 60
    ));
    assert!(!messeger_media_sfu::turn::verify_nonce(
        secret, other, &nonce, now
    ));
    assert!(!messeger_media_sfu::turn::verify_nonce(
        b"other-secret",
        ip,
        &nonce,
        now
    ));
    assert!(!messeger_media_sfu::turn::verify_nonce(
        secret,
        ip,
        "not-a-nonce",
        now
    ));
}

#[test]
fn v4_mapped_loopback_peer_is_refused() {
    let (server, _turn) = start(false);
    let client = client_socket();
    let (_, nonce) = challenge(&client, server, [0x61; 12]);
    let creds = creds_for("dave", 600, nonce);
    let (_relayed, _) = allocate(&client, server, &creds);

    // IPv4-mapped IPv6 must be classified as the IPv4 loopback it encodes,
    // otherwise `allow_private_peers = false` could be bypassed.
    let peer: SocketAddr = "[::ffff:127.0.0.1]:9".parse().expect("v4-mapped peer");
    let txid = [0x62; 12];
    let raw = authed(
        CREATE_PERMISSION_REQUEST,
        txid,
        &creds,
        vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer, &txid)],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CREATE_PERMISSION_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 403);
}

#[test]
fn permission_table_enforces_its_limit() {
    let (server, _turn) = start(false);
    let client = client_socket();
    let (_, nonce) = challenge(&client, server, [0x71; 12]);
    let creds = creds_for("erin", 600, nonce);
    let (_relayed, _) = allocate(&client, server, &creds);

    // 64 distinct public IPs fill the table exactly.
    for index in 1..=64u16 {
        let peer: SocketAddr = format!("8.8.0.{index}:3578").parse().expect("public peer");
        let txid = [0x72, index as u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, index as u8];
        let raw = authed(
            CREATE_PERMISSION_REQUEST,
            txid,
            &creds,
            vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer, &txid)],
        );
        let (_, message) = request(&client, server, &raw);
        assert_eq!(
            message.typ, CREATE_PERMISSION_SUCCESS,
            "permission {index} must be accepted"
        );
    }

    // The 65th permission is rejected before it is inserted, so the table
    // cannot grow without bound.
    let peer: SocketAddr = "8.8.1.1:3578".parse().expect("public peer");
    let txid = [0x73; 12];
    let raw = authed(
        CREATE_PERMISSION_REQUEST,
        txid,
        &creds,
        vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer, &txid)],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CREATE_PERMISSION_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 508);
}

#[test]
fn create_permission_rejects_a_different_username() {
    let (server, _turn) = start(false);
    let client = client_socket();
    let (_, nonce) = challenge(&client, server, [0x81; 12]);
    let owner = creds_for("frank", 600, nonce.clone());
    let (_relayed, _) = allocate(&client, server, &owner);

    // A second, perfectly valid credential belongs to another allocation
    // username; the permission must not be granted to it.
    let intruder = creds_for("grace", 600, nonce);
    assert_ne!(owner.username, intruder.username);
    let peer: SocketAddr = "8.8.4.4:3578".parse().expect("public peer");
    let txid = [0x82; 12];
    let raw = authed(
        CREATE_PERMISSION_REQUEST,
        txid,
        &intruder,
        vec![xor_address_attr(ATTR_XOR_PEER_ADDRESS, peer, &txid)],
    );
    let (_, message) = request(&client, server, &raw);
    assert_eq!(message.typ, CREATE_PERMISSION_ERROR);
    assert_eq!(message.error_code().expect("error code").0, 441);
}
