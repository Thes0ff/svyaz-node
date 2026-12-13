//! Minimal STUN codec used by the embedded TURN relay.
//!
//! Only the pieces TURN actually needs are implemented: the message header,
//! attributes, XOR addresses, MESSAGE-INTEGRITY (HMAC-SHA1) and the handful of
//! TURN attributes used by Allocate / Refresh / CreatePermission / ChannelBind.
//! FINGERPRINT is parsed but not required on requests and is not added to
//! responses.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use hmac::{Hmac, Mac};
use sha1::Sha1;
use thiserror::Error;

pub const MAGIC_COOKIE: u32 = 0x2112_a442;
pub const HEADER_LEN: usize = 20;

pub const BINDING_REQUEST: u16 = 0x0001;
pub const BINDING_SUCCESS: u16 = 0x0101;
pub const BINDING_ERROR: u16 = 0x0111;

pub const ALLOCATE_REQUEST: u16 = 0x0003;
pub const ALLOCATE_SUCCESS: u16 = 0x0103;
pub const ALLOCATE_ERROR: u16 = 0x0113;

pub const REFRESH_REQUEST: u16 = 0x0004;
pub const REFRESH_SUCCESS: u16 = 0x0104;
pub const REFRESH_ERROR: u16 = 0x0114;

pub const SEND_INDICATION: u16 = 0x0016;
pub const DATA_INDICATION: u16 = 0x0017;

pub const CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const CREATE_PERMISSION_SUCCESS: u16 = 0x0108;
pub const CREATE_PERMISSION_ERROR: u16 = 0x0118;

pub const CHANNEL_BIND_REQUEST: u16 = 0x0009;
pub const CHANNEL_BIND_SUCCESS: u16 = 0x0109;
pub const CHANNEL_BIND_ERROR: u16 = 0x0119;

pub const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_UNKNOWN_ATTRIBUTES: u16 = 0x000a;
pub const ATTR_CHANNEL_NUMBER: u16 = 0x000c;
pub const ATTR_LIFETIME: u16 = 0x000d;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_SOFTWARE: u16 = 0x8022;
pub const ATTR_FINGERPRINT: u16 = 0x8028;

#[derive(Debug, Error)]
pub enum StunError {
    #[error("stun packet is too short")]
    TooShort,
    #[error("wrong stun magic cookie")]
    BadCookie,
    #[error("malformed stun attribute")]
    BadAttribute,
    #[error("stun message integrity check failed")]
    BadIntegrity,
    #[error("stun message exceeds maximum u16 length")]
    TooLarge,
}

#[derive(Debug, Clone)]
pub struct StunMessage {
    pub typ: u16,
    pub transaction_id: [u8; 12],
    pub attrs: Vec<(u16, Vec<u8>)>,
}

impl StunMessage {
    pub fn parse(buf: &[u8]) -> Result<Self, StunError> {
        if buf.len() < HEADER_LEN {
            return Err(StunError::TooShort);
        }
        let typ = u16::from_be_bytes([buf[0], buf[1]]);
        let len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if buf.len() < HEADER_LEN + len {
            return Err(StunError::TooShort);
        }
        if u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != MAGIC_COOKIE {
            return Err(StunError::BadCookie);
        }
        let mut transaction_id = [0u8; 12];
        transaction_id.copy_from_slice(&buf[8..20]);

        let mut attrs = Vec::new();
        let end = HEADER_LEN + len;
        let mut pos = HEADER_LEN;
        while pos + 4 <= end {
            let at = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
            let al = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
            let start = pos + 4;
            let stop = start.checked_add(al).ok_or(StunError::BadAttribute)?;
            if stop > end {
                return Err(StunError::BadAttribute);
            }
            attrs.push((at, buf[start..stop].to_vec()));
            let padded = al
                .checked_add(3)
                .map(|n| n & !3)
                .ok_or(StunError::BadAttribute)?;
            pos = start.checked_add(padded).ok_or(StunError::BadAttribute)?;
        }

        Ok(Self {
            typ,
            transaction_id,
            attrs,
        })
    }

    pub fn try_encode(&self) -> Result<Vec<u8>, StunError> {
        let mut attrs_len: usize = 0;
        for (_, value) in &self.attrs {
            let _ = u16::try_from(value.len()).map_err(|_| StunError::TooLarge)?;
            let padded = value
                .len()
                .checked_add(3)
                .map(|n| n & !3)
                .ok_or(StunError::TooLarge)?;
            let attr_total = padded.checked_add(4).ok_or(StunError::TooLarge)?;
            attrs_len = attrs_len
                .checked_add(attr_total)
                .ok_or(StunError::TooLarge)?;
        }
        let header_len = u16::try_from(attrs_len).map_err(|_| StunError::TooLarge)?;
        let mut out = Vec::with_capacity(HEADER_LEN + attrs_len);
        out.extend_from_slice(&self.typ.to_be_bytes());
        out.extend_from_slice(&header_len.to_be_bytes());
        out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(&self.transaction_id);
        for (typ, value) in &self.attrs {
            let val_len = u16::try_from(value.len()).map_err(|_| StunError::TooLarge)?;
            out.extend_from_slice(&typ.to_be_bytes());
            out.extend_from_slice(&val_len.to_be_bytes());
            out.extend_from_slice(value);
            let pad = (4 - (value.len() % 4)) % 4;
            out.extend(std::iter::repeat_n(0u8, pad));
        }
        Ok(out)
    }

    pub fn encode(&self) -> Vec<u8> {
        self.try_encode().expect("stun message fits in u16")
    }

    pub fn attr(&self, typ: u16) -> Option<&[u8]> {
        self.attrs
            .iter()
            .find(|(t, _)| *t == typ)
            .map(|(_, v)| v.as_slice())
    }

    pub fn username(&self) -> Option<String> {
        self.attr(ATTR_USERNAME)
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::to_owned)
    }

    pub fn realm(&self) -> Option<String> {
        self.attr(ATTR_REALM)
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::to_owned)
    }

    pub fn nonce(&self) -> Option<String> {
        self.attr(ATTR_NONCE)
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::to_owned)
    }

    pub fn lifetime(&self) -> Option<u32> {
        self.attr(ATTR_LIFETIME)
            .filter(|v| v.len() >= 4)
            .map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }

    pub fn requested_transport(&self) -> Option<u8> {
        self.attr(ATTR_REQUESTED_TRANSPORT)
            .and_then(|v| v.first().copied())
    }

    pub fn xor_peer_address(&self) -> Option<SocketAddr> {
        self.attr(ATTR_XOR_PEER_ADDRESS)
            .and_then(|v| decode_xor_address(v, &self.transaction_id).ok())
    }

    pub fn data(&self) -> Option<&[u8]> {
        self.attr(ATTR_DATA)
    }

    pub fn channel_number(&self) -> Option<u16> {
        self.attr(ATTR_CHANNEL_NUMBER)
            .filter(|v| v.len() >= 2)
            .map(|v| u16::from_be_bytes([v[0], v[1]]))
    }

    pub fn error_code(&self) -> Option<(u16, String)> {
        let v = self.attr(ATTR_ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        let class = (v[2] & 0x07) as u16;
        let number = v[3] as u16;
        let reason = String::from_utf8_lossy(&v[4..]).into_owned();
        Some((class * 100 + number, reason))
    }
}

pub fn build(typ: u16, transaction_id: [u8; 12], attrs: Vec<(u16, Vec<u8>)>) -> StunMessage {
    StunMessage {
        typ,
        transaction_id,
        attrs,
    }
}

pub fn xor_address_attr(attr_type: u16, addr: SocketAddr, txid: &[u8; 12]) -> (u16, Vec<u8>) {
    let mut value = Vec::with_capacity(20);
    value.push(0);
    match addr {
        SocketAddr::V4(v4) => {
            value.push(0x01);
            value.extend_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
            let ip = u32::from(*v4.ip()) ^ MAGIC_COOKIE;
            value.extend_from_slice(&ip.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            value.push(0x02);
            value.extend_from_slice(&(v6.port() ^ 0x2112).to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            for (i, byte) in v6.ip().octets().iter().enumerate() {
                value.push(byte ^ mask[i]);
            }
        }
    }
    (attr_type, value)
}

pub fn decode_xor_address(value: &[u8], txid: &[u8; 12]) -> Result<SocketAddr, StunError> {
    if value.len() < 4 {
        return Err(StunError::BadAttribute);
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
    match family {
        0x01 => {
            if value.len() < 8 {
                return Err(StunError::BadAttribute);
            }
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]]) ^ MAGIC_COOKIE;
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        0x02 => {
            if value.len() < 20 {
                return Err(StunError::BadAttribute);
            }
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            mask[4..].copy_from_slice(txid);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = value[4 + i] ^ mask[i];
            }
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => Err(StunError::BadAttribute),
    }
}

pub fn error_attr(code: u16, reason: &str) -> (u16, Vec<u8>) {
    let class = (code / 100) as u8 & 0x07;
    let number = (code % 100) as u8;
    let mut value = vec![0u8, 0, class, number];
    value.extend_from_slice(reason.as_bytes());
    (ATTR_ERROR_CODE, value)
}

pub fn software_attr() -> (u16, Vec<u8>) {
    (ATTR_SOFTWARE, b"Svyaz TURN".to_vec())
}

/// Verify a request's MESSAGE-INTEGRITY with the long-term credential key.
pub fn verify_integrity(raw: &[u8], key: &[u8]) -> bool {
    let Some(mi_pos) = find_attr(raw, ATTR_MESSAGE_INTEGRITY) else {
        return false;
    };
    if mi_pos < HEADER_LEN
        || mi_pos.checked_add(24).is_none_or(|end| end > raw.len())
        || raw[mi_pos + 2..mi_pos + 4] != [0, 20]
    {
        return false;
    }
    let Ok(length) = u16::try_from(mi_pos + 24 - HEADER_LEN) else {
        return false;
    };
    // RFC 8489 §14.5: HMAC input is the message up to and including the
    // attribute *preceding* MESSAGE-INTEGRITY, while the header length is
    // adjusted to point at the end of the MESSAGE-INTEGRITY attribute.
    let mut input = raw[..mi_pos].to_vec();
    input[2..4].copy_from_slice(&length.to_be_bytes());
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(&input);
    mac.verify_slice(&raw[mi_pos + 4..mi_pos + 24]).is_ok()
}

/// Build a response and append MESSAGE-INTEGRITY when a key is known, failing
/// with [`StunError::TooLarge`] instead of silently truncating lengths.
pub fn try_encode_with_integrity(
    typ: u16,
    transaction_id: [u8; 12],
    attrs: Vec<(u16, Vec<u8>)>,
    key: Option<&[u8]>,
) -> Result<Vec<u8>, StunError> {
    let Some(key) = key else {
        return build(typ, transaction_id, attrs).try_encode();
    };

    let mut attrs_len: usize = 0;
    for (_, value) in &attrs {
        let _ = u16::try_from(value.len()).map_err(|_| StunError::TooLarge)?;
        let padded = value
            .len()
            .checked_add(3)
            .map(|n| n & !3)
            .ok_or(StunError::TooLarge)?;
        let attr_total = padded.checked_add(4).ok_or(StunError::TooLarge)?;
        attrs_len = attrs_len
            .checked_add(attr_total)
            .ok_or(StunError::TooLarge)?;
    }
    let total_with_mi = attrs_len.checked_add(24).ok_or(StunError::TooLarge)?;
    let length_with_mi = u16::try_from(total_with_mi).map_err(|_| StunError::TooLarge)?;
    let mut out = Vec::with_capacity(HEADER_LEN + total_with_mi);
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&length_with_mi.to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(&transaction_id);
    for (at, value) in &attrs {
        let val_len = u16::try_from(value.len()).map_err(|_| StunError::TooLarge)?;
        out.extend_from_slice(&at.to_be_bytes());
        out.extend_from_slice(&val_len.to_be_bytes());
        out.extend_from_slice(value);
        let pad = (4 - (value.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }

    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(&out);
    let digest = mac.finalize().into_bytes();
    out.extend_from_slice(&ATTR_MESSAGE_INTEGRITY.to_be_bytes());
    out.extend_from_slice(&20u16.to_be_bytes());
    out.extend_from_slice(&digest);
    Ok(out)
}

/// Build a response and append MESSAGE-INTEGRITY when a key is known.
pub fn encode_with_integrity(
    typ: u16,
    transaction_id: [u8; 12],
    attrs: Vec<(u16, Vec<u8>)>,
    key: Option<&[u8]>,
) -> Vec<u8> {
    try_encode_with_integrity(typ, transaction_id, attrs, key).expect("stun message fits in u16")
}

fn find_attr(raw: &[u8], wanted: u16) -> Option<usize> {
    if raw.len() < HEADER_LEN {
        return None;
    }
    let len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
    let end = (HEADER_LEN + len).min(raw.len());
    let mut pos = HEADER_LEN;
    while pos + 4 <= end {
        let at = u16::from_be_bytes([raw[pos], raw[pos + 1]]);
        let al = u16::from_be_bytes([raw[pos + 2], raw[pos + 3]]) as usize;
        if at == wanted {
            return Some(pos);
        }
        let next = pos + 4 + ((al + 3) & !3);
        if next <= pos {
            return None;
        }
        pos = next;
    }
    None
}

/// MD5 long-term credential key: `MD5(username:realm:password)`.
pub fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut hasher = Md5::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// HMAC-SHA1 of a TURN REST username, base64 encoded (the coturn credential
/// format used by `build_ice_config`).
pub fn rest_credential(secret: &[u8], username: &str) -> String {
    use base64::Engine as _;
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("hmac accepts any key length");
    mac.update(username.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_attributes_and_integrity() {
        let txid = [7u8; 12];
        let key = long_term_key("123:alice", "svyaz", "secret");
        let attrs = vec![
            (ATTR_USERNAME, b"123:alice".to_vec()),
            xor_address_attr(
                ATTR_XOR_PEER_ADDRESS,
                "127.0.0.1:5000".parse().unwrap(),
                &txid,
            ),
        ];
        let raw = encode_with_integrity(ALLOCATE_REQUEST, txid, attrs, Some(&key));
        let parsed = StunMessage::parse(&raw).unwrap();
        assert_eq!(parsed.typ, ALLOCATE_REQUEST);
        assert_eq!(parsed.username().as_deref(), Some("123:alice"));
        assert_eq!(parsed.xor_peer_address().unwrap().port(), 5000);
        assert!(verify_integrity(&raw, &key));
        assert!(!verify_integrity(&raw, b"wrong"));
    }

    #[test]
    fn xor_ipv6_address_round_trip() {
        let txid = [3u8; 12];
        let addr: SocketAddr = "[2001:db8::1]:3578".parse().unwrap();
        let (_, value) = xor_address_attr(ATTR_XOR_RELAYED_ADDRESS, addr, &txid);
        assert_eq!(decode_xor_address(&value, &txid).unwrap(), addr);
    }

    #[test]
    fn oversized_attribute_returns_too_large_instead_of_truncating() {
        let txid = [9u8; 12];
        let huge = vec![0xab; (u16::MAX as usize) + 1];
        let msg = build(DATA_INDICATION, txid, vec![(ATTR_DATA, huge)]);
        assert!(matches!(msg.try_encode(), Err(StunError::TooLarge)));

        // Individual attribute fits in u16, but total message length overflows u16.
        let near_max = vec![0xcd; (u16::MAX as usize) - 4];
        let msg2 = build(
            DATA_INDICATION,
            txid,
            vec![
                (ATTR_DATA, near_max.clone()),
                (ATTR_SOFTWARE, b"x".to_vec()),
            ],
        );
        assert!(matches!(msg2.try_encode(), Err(StunError::TooLarge)));

        let key = long_term_key("123:alice", "svyaz", "secret");
        assert!(matches!(
            try_encode_with_integrity(
                ALLOCATE_SUCCESS,
                txid,
                vec![(ATTR_DATA, near_max)],
                Some(&key)
            ),
            Err(StunError::TooLarge)
        ));
    }
}
