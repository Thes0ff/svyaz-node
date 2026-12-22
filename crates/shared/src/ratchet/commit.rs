//! Canonical v3 transition bytes. Certificate renewal with unchanged keys and
//! generation does not itself constitute a membership change.
use super::{field, DeviceCertificate, B64};
use base64::Engine as _;
use sha2::{Digest, Sha256};

pub fn roster_hash(entries: &[(DeviceCertificate, String)]) -> String {
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_unstable_by_key(|(cert, _)| {
        let a = &cert.address;
        (&a.node_id, &a.identity_id, &a.device_id, a.generation)
    });
    let mut bytes = b"svyaz-ratchet-roster-v1\n".to_vec();
    bytes.extend((sorted.len() as u32).to_be_bytes());
    for (cert, role) in sorted {
        let a = &cert.address;
        for value in [
            &a.node_id,
            &a.identity_id,
            &a.device_id,
            role,
            &cert.ed25519,
            &cert.curve25519,
        ] {
            field(&mut bytes, value);
        }
        bytes.extend(a.generation.to_be_bytes());
    }
    B64.encode(Sha256::digest(bytes))
}

pub fn signing_payload(
    chat: &str,
    roster: &str,
    previous: &str,
    epoch: u64,
    cutover: u64,
) -> Vec<u8> {
    let mut bytes = b"svyaz-ratchet-commit-v1\n".to_vec();
    for value in [chat, roster, previous, "ratchet3"] {
        field(&mut bytes, value);
    }
    bytes.extend(epoch.to_be_bytes());
    bytes.extend(cutover.to_be_bytes());
    bytes
}
