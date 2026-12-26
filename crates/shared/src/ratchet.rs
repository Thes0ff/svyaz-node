//! Additive wire protocol. All timestamps are Unix milliseconds. Olm values
//! use standard unpadded base64, independently of legacy padded key fields.
use base64::{engine::general_purpose::STANDARD_NO_PAD as B64, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const E2E_VERSION_RATCHET: u32 = 3;
/// Allow-list for the encrypted portable snapshot only. Never serialize a
/// database row, mutable ratchet, unpublished key or outbox into this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableTrust {
    pub version: u32,
    pub device_generation: u64,
    pub devices: Vec<(String, DeviceCertificate)>,
    pub revoked: Vec<DeviceAddress>,
    pub boundaries: Vec<(String, u64, String, u64)>,
}
pub mod commit;
pub const MAX_PACKET: usize = 1 << 20;

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceAddress {
    pub node_id: String,
    pub identity_id: String,
    pub device_id: String,
    pub generation: u64,
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic() && b != b'/')
}

impl DeviceAddress {
    pub fn valid(&self) -> bool {
        identifier(&self.node_id)
            && identifier(&self.identity_id)
            && identifier(&self.device_id)
            && (1..=i64::MAX as u64).contains(&self.generation)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCertificate {
    pub address: DeviceAddress,
    pub curve25519: String,
    pub ed25519: String,
    pub capabilities: Vec<String>,
    pub expires_at: u64,
    pub signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedPreKey {
    pub key_id: String,
    pub public: String,
    pub expires_at: u64,
    pub signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyBundle {
    pub cert: DeviceCertificate,
    pub keys: Vec<SignedPreKey>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRequest {
    pub target: DeviceAddress,
    pub request_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct E2eeCapabilities {
    pub node_id: String,
    pub versions: Vec<u32>,
    pub flags: Vec<String>,
    pub issued_at: u64,
    pub expires_at: u64,
    pub signature: String,
}

// Strings and list counts are prefixed with u32 BE, numbers are u64 BE.
fn field(out: &mut Vec<u8>, value: &str) {
    out.extend((value.len() as u32).to_be_bytes());
    out.extend(value.as_bytes());
}
fn strings(out: &mut Vec<u8>, list: &[String]) {
    out.extend((list.len() as u32).to_be_bytes());
    for item in list {
        field(out, item);
    }
}

impl DeviceCertificate {
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for item in [
            "svyaz-device-v1",
            &self.address.node_id,
            &self.address.identity_id,
            &self.address.device_id,
            &self.curve25519,
            &self.ed25519,
        ] {
            field(&mut out, item);
        }
        out.extend(self.address.generation.to_be_bytes());
        strings(&mut out, &self.capabilities);
        out.extend(self.expires_at.to_be_bytes());
        out
    }
}

impl SignedPreKey {
    pub fn signing_payload(&self, cert: &DeviceCertificate) -> Vec<u8> {
        let mut out = Vec::new();
        field(&mut out, "svyaz-prekey-v1");
        out.extend(Sha256::digest(cert.signing_payload()));
        for item in [&self.key_id[..], "olm1", &self.public] {
            field(&mut out, item);
        }
        out.extend(self.expires_at.to_be_bytes());
        out
    }
}

impl E2eeCapabilities {
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = Vec::new();
        field(&mut out, "svyaz-e2ee-capabilities-v1");
        field(&mut out, &self.node_id);
        out.extend((self.versions.len() as u32).to_be_bytes());
        for v in &self.versions {
            out.extend(u64::from(*v).to_be_bytes());
        }
        strings(&mut out, &self.flags);
        out.extend(self.issued_at.to_be_bytes());
        out.extend(self.expires_at.to_be_bytes());
        out
    }
    pub fn fresh_for(&self, node: &str, now: u64) -> bool {
        self.node_id == node
            && identifier(node)
            && self.issued_at <= now
            && now < self.expires_at
            && self.expires_at - self.issued_at <= 300_000
            && self.versions.len() <= 16
            && self.flags.len() <= 32
            && self.flags.iter().collect::<HashSet<_>>().len() == self.flags.len()
            && self.versions.iter().collect::<HashSet<_>>().len() == self.versions.len()
            && self.flags.iter().all(|s| identifier(s))
    }
    /// Only call on a fresh response verified with the pinned node key.
    pub fn supports_ratchet(&self, federated: bool) -> bool {
        let has = |name: &str| self.flags.iter().any(|f| f == name);
        self.versions.contains(&3)
            && has("ratchet3")
            && has("events3")
            && has("prekeys1")
            && (!federated || has("fed3"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OlmPart {
    pub to: DeviceAddress,
    pub session_id: String,
    pub message_type: u8,
    pub ciphertext: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Payload {
    Olm(Vec<OlmPart>),
    Megolm {
        session_id: String,
        ciphertext: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RatchetEnvelope {
    pub e2e_version: u32,
    pub suite: String,
    pub event_id: String,
    pub chat_id: String,
    pub sender_device: String,
    pub generation: u64,
    pub epoch: u64,
    pub roster_hash: String,
    pub payload: Payload,
}

fn hash32(s: &str) -> bool {
    s.len() == 43 && B64.decode(s).is_ok()
}

impl RatchetEnvelope {
    pub fn valid(&self) -> bool {
        if self.e2e_version != 3
            || !identifier(&self.chat_id)
            || !identifier(&self.sender_device)
            || self.generation == 0
            || self.epoch == 0
            || !hash32(&self.roster_hash)
            || !uuid::Uuid::parse_str(&self.event_id)
                .is_ok_and(|id| !id.is_nil() && id.to_string() == self.event_id)
        {
            return false;
        }
        let mut remaining = MAX_PACKET;
        let mut packet = |id: &str, ct: &str| {
            if ct.is_empty() || ct.len() > remaining {
                return false;
            }
            remaining -= ct.len();
            hash32(id) && B64.decode(ct).is_ok()
        };
        match (&*self.suite, &self.payload) {
            ("olm1", Payload::Olm(parts)) => {
                let mut seen = HashSet::new();
                (1..=256).contains(&parts.len())
                    && parts.iter().all(|p| {
                        p.to.valid()
                            && seen.insert(&p.to)
                            && p.message_type <= 1
                            && packet(&p.session_id, &p.ciphertext)
                    })
            }
            (
                "megolm1",
                Payload::Megolm {
                    session_id,
                    ciphertext,
                },
            ) => packet(session_id, ciphertext),
            _ => false,
        }
    }
}

/// A future format must survive catch-up verbatim, without a read ACK.
#[derive(Debug)]
pub enum WireEnvelope<'a> {
    Legacy(crate::E2eEnvelope),
    Ratchet(RatchetEnvelope),
    Unknown(&'a str),
}

impl<'a> WireEnvelope<'a> {
    pub fn parse(raw: &'a str) -> Result<Self, &'static str> {
        #[derive(Deserialize)]
        struct Version {
            e2e_version: u32,
        }
        if raw.len() > MAX_PACKET {
            return Err("packet too large");
        }
        let v: Version = serde_json::from_str(raw).map_err(|_| "missing version")?;
        match v.e2e_version {
            1 | 2 => serde_json::from_str(raw)
                .map(Self::Legacy)
                .map_err(|_| "invalid legacy packet"),
            3 => {
                let packet: RatchetEnvelope =
                    serde_json::from_str(raw).map_err(|_| "malformed ratchet packet")?;
                if !packet.valid() {
                    return Err("invalid ratchet packet");
                }
                Ok(Self::Ratchet(packet))
            }
            _ => Ok(Self::Unknown(raw)),
        }
    }
}

/// Plaintext only inside an authenticated ratchet packet. Never log `data`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventV1 {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    pub data: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}
