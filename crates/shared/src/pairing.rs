//! LAN pairing v1. The random offer id doubles as a single-use capability.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const TTL_MS: i64 = 180_000;

pub fn valid_user(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.trim() == s
        && !s.contains('|')
        && !s.chars().any(char::is_control)
}
pub fn local_url(s: &str) -> bool {
    let Some(raw) = s.strip_prefix("http://") else {
        return false;
    };
    raw.parse::<std::net::SocketAddrV4>().is_ok_and(|a| {
        a.port() != 0 && (a.ip().is_private() || a.ip().is_loopback()) && a.to_string() == raw
    })
}
pub fn random_id(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| {
        id.get_version() == Some(uuid::Version::Random)
            && id.get_variant() == uuid::Variant::RFC4122
            && id.to_string() == s
    })
}
fn encoded(s: &str, n: usize) -> bool {
    STANDARD.decode(s).is_ok_and(|b| b.len() == n)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub v: u8,
    pub base_url: String,
    pub node_id: String,
    pub node_public_key: String,
    pub offer_id: String,
    pub expires_at: i64,
    pub signature: String,
}
impl Offer {
    pub fn parse(raw: &str, now: i64) -> Option<Self> {
        if raw.len() > 1024 {
            return None;
        }
        let q: Self = serde_json::from_str(raw).ok()?;
        (q.v == 1
            && local_url(&q.base_url)
            && q.node_id.len() == 32
            && q.node_id
                .strip_prefix("svyaz1")?
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
            && encoded(&q.node_public_key, 32)
            && encoded(&q.signature, 64)
            && random_id(&q.offer_id)
            && (1..=TTL_MS).contains(&q.expires_at.checked_sub(now)?))
        .then_some(q)
    }
    pub fn payload(&self) -> String {
        format!(
            "svyaz-pair-offer-v1|{}|{}|{}|{}|{}",
            self.base_url, self.node_id, self.node_public_key, self.offer_id, self.expires_at
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub offer_id: String,
    pub client_nonce: String,
}
impl Challenge {
    pub fn payload(&self, node: &str) -> String {
        format!(
            "svyaz-pair-hello-v1|{node}|{}|{}",
            self.offer_id, self.client_nonce
        )
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub offer_id: String,
    pub client_nonce: String,
    pub user_id: String,
    pub client_public_key: String,
}
impl Claim {
    pub fn valid(&self) -> bool {
        random_id(&self.offer_id)
            && random_id(&self.client_nonce)
            && valid_user(&self.user_id)
            && encoded(&self.client_public_key, 32)
    }
    fn scope(&self, node: &str, key: &str) -> String {
        format!(
            "{node}|{key}|{}|{}|{}|{}",
            self.user_id, self.client_public_key, self.offer_id, self.client_nonce
        )
    }
    pub fn payload(&self, node: &str, key: &str) -> String {
        format!("svyaz-pair-claim-v1|{}", self.scope(node, key))
    }
    pub fn sas(&self, node: &str, key: &str) -> String {
        let hash = Sha256::digest(format!("svyaz-pair-sas-v1|{}", self.scope(node, key)));
        format!(
            "{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}",
            hash[0], hash[1], hash[2], hash[3], hash[4], hash[5]
        )
    }
    pub fn result(&self, node: &str, key: &str, status: Status) -> String {
        format!(
            "svyaz-pair-result-v1|{}|{}",
            self.scope(node, key),
            status.label()
        )
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub claim: Claim,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pending,
    Approved,
    Rejected,
    Expired,
}
impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub status: Status,
    pub sas: String,
    pub signature: String,
}
