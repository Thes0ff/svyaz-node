//! Cross-language vector for `GET /api/node/info`.
//!
//! The TypeScript client (`apps/client/tests/nodeSetup.test.mjs`) verifies the
//! very same bytes with its own Ed25519 and BLAKE3 implementations. Pinning the
//! vector here means a change to the canonical payload — field order, capability
//! sorting, the `0|1` switch, the domain separator — breaks this test before it
//! can silently break every already-installed client.

use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use messeger_server::node::{fingerprint_for_public_key, node_id_for_public_key, verify_signature};
use messeger_shared::{NodeCapabilities, NodeInfoResponse};

const PUBLIC_KEY: &str = "GX9rI+FshTLGq8g4+s1ep4m+DHaykgM0A5v6iz02jWE=";
const NODE_ID: &str = "svyaz1fs2zqgi4b6m23f5ut4jcz4yjme";
const FINGERPRINT: &str = "2CB5-9819";
const SIGNATURE: &str =
    "Rm/AyfOhvtVodxTpnee24uT6cxZsCgWHHBLcgrFmKv64rOwm0l6jVYoHhrPl59vUH/POHWNV/T10gqAHC4+bBg==";
const PAYLOAD: &str = "svyaz-node-info-v1\nsvyaz1fs2zqgi4b6m23f5ut4jcz4yjme\nGX9rI+FshTLGq8g4+s1ep4m+DHaykgM0A5v6iz02jWE=\nУзел Вектор\n0.6.2\ninvite_only\noff\nannouncements,quic,sfu\n1\n1700000000000";

/// The one fixed node-info answer both implementations must agree on.
fn vector() -> NodeInfoResponse {
    let signing = SigningKey::from_bytes(&[42u8; 32]);
    let public = signing.verifying_key().to_bytes();
    let mut info = NodeInfoResponse {
        node_id: node_id_for_public_key(&public),
        public_key: base64::engine::general_purpose::STANDARD.encode(public),
        fingerprint: fingerprint_for_public_key(&public),
        node_name: "Узел Вектор".to_string(),
        version: "0.6.2".to_string(),
        registration_mode: "invite_only".to_string(),
        federation_mode: "off".to_string(),
        capabilities: NodeCapabilities {
            sfu: true,
            turn: false,
            quic: true,
            announcements: true,
        },
        setup_required: true,
        timestamp: 1_700_000_000_000,
        signature: String::new(),
    };
    info.signature = base64::engine::general_purpose::STANDARD
        .encode(signing.sign(info.signing_payload().as_bytes()).to_bytes());
    info
}

#[test]
fn node_info_vector_is_stable() {
    let info = vector();
    assert_eq!(info.public_key, PUBLIC_KEY);
    assert_eq!(info.node_id, NODE_ID);
    assert_eq!(info.fingerprint, FINGERPRINT);
    assert_eq!(info.signature, SIGNATURE);
    assert_eq!(info.signing_payload(), PAYLOAD);
}

#[test]
fn node_info_vector_verifies_and_rejects_tampering() {
    let info = vector();
    assert!(verify_signature(
        &info.public_key,
        &info.signing_payload(),
        &info.signature
    ));

    let mut renamed = info.clone();
    renamed.node_name = "Чужой узел".to_string();
    assert!(!verify_signature(
        &renamed.public_key,
        &renamed.signing_payload(),
        &renamed.signature
    ));

    let mut replayed = info.clone();
    replayed.timestamp += 1;
    assert!(!verify_signature(
        &replayed.public_key,
        &replayed.signing_payload(),
        &replayed.signature
    ));

    // The key that signed the answer is the one the client pins. Another node
    // cannot vouch for this payload even with a perfectly valid signature.
    let foreign = SigningKey::from_bytes(&[7u8; 32]);
    assert!(!verify_signature(
        &base64::engine::general_purpose::STANDARD.encode(foreign.verifying_key().to_bytes()),
        &info.signing_payload(),
        &info.signature
    ));
}
