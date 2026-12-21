//! BLE capsule wire format and bounded frame reassembly.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

const CAPSULE_VERSION: u8 = 1;
const MAX_PAYLOAD: usize = 4096 - 34;
const FRAME_HEADER: usize = 12;
const MAX_CHUNK: usize = 500;
const MAX_IN_FLIGHT: usize = 16;
const REASSEMBLY_TTL_SECS: u64 = 90;

/// A compact, versioned opaque payload for proximity transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleCapsule {
    pub packet_id: [u8; 16],
    pub hop_limit: u8,
    pub expires_at_unix: u64,
    pub routing_hint: [u8; 8],
    pub payload: Vec<u8>,
}

impl BleCapsule {
    /// Encode the capsule; packet IDs must be RFC 4122 UUIDv4 values.
    pub fn encode(&self) -> Option<Vec<u8>> {
        if !valid_packet_id(&self.packet_id)
            || self.hop_limit > 2
            || self.payload.is_empty()
            || self.payload.len() > MAX_PAYLOAD
        {
            return None;
        }
        let mut out = Vec::with_capacity(34 + self.payload.len());
        out.push(CAPSULE_VERSION);
        out.extend_from_slice(&self.packet_id);
        out.push(self.hop_limit);
        out.extend_from_slice(&self.expires_at_unix.to_be_bytes());
        out.extend_from_slice(&self.routing_hint);
        out.extend_from_slice(&self.payload);
        Some(out)
    }

    /// Decode exactly one capsule, including its 34-byte fixed header.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() <= 34 || bytes.len() > 34 + MAX_PAYLOAD || bytes[0] != CAPSULE_VERSION {
            return None;
        }
        let packet_id: [u8; 16] = bytes[1..17].try_into().ok()?;
        let hop_limit = bytes[17];
        if !valid_packet_id(&packet_id) || hop_limit > 2 {
            return None;
        }
        Some(Self {
            packet_id,
            hop_limit,
            expires_at_unix: u64::from_be_bytes(bytes[18..26].try_into().ok()?),
            routing_hint: bytes[26..34].try_into().ok()?,
            payload: bytes[34..].to_vec(),
        })
    }
}

fn valid_packet_id(id: &[u8; 16]) -> bool {
    id[6] >> 4 == 4 && id[8] >> 6 == 2
}

/// Split a capsule into `[digest-prefix:8][index:2][count:2][chunk]` frames.
pub fn fragment_capsule(capsule: &[u8], max_chunk_payload: usize) -> Option<Vec<Vec<u8>>> {
    if capsule.is_empty() || capsule.len() > 34 + MAX_PAYLOAD || max_chunk_payload == 0 {
        return None;
    }
    let chunk_size = max_chunk_payload.min(MAX_CHUNK);
    let count = capsule.len().div_ceil(chunk_size);
    if count > u16::MAX as usize {
        return None;
    }
    let digest = Sha256::digest(capsule);
    Some(
        capsule
            .chunks(chunk_size)
            .enumerate()
            .map(|(index, chunk)| {
                let mut frame = Vec::with_capacity(FRAME_HEADER + chunk.len());
                frame.extend_from_slice(&digest[..8]);
                frame.extend_from_slice(&(index as u16).to_be_bytes());
                frame.extend_from_slice(&(count as u16).to_be_bytes());
                frame.extend_from_slice(chunk);
                frame
            })
            .collect(),
    )
}

/// Reassembly failures. Invalid frames never allocate based on untrusted counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReassemblyError {
    InvalidFrame,
    TooManyAssemblies,
    TooLarge,
    ConflictingDuplicate,
    HashMismatch,
}

#[derive(Debug)]
struct Assembly {
    created_at: u64,
    count: u16,
    chunks: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

/// Keeps at most 16 partially assembled capsules and drops them after 90 s.
#[derive(Debug, Default)]
pub struct ReassemblyBuffer {
    assemblies: HashMap<[u8; 8], Assembly>,
}

impl ReassemblyBuffer {
    pub fn push(
        &mut self,
        frame: &[u8],
        now_secs: u64,
    ) -> Result<Option<Vec<u8>>, ReassemblyError> {
        self.assemblies
            .retain(|_, a| now_secs.saturating_sub(a.created_at) < REASSEMBLY_TTL_SECS);
        if frame.len() <= FRAME_HEADER || frame.len() > FRAME_HEADER + MAX_CHUNK {
            return Err(ReassemblyError::InvalidFrame);
        }
        let key: [u8; 8] = frame[..8]
            .try_into()
            .map_err(|_| ReassemblyError::InvalidFrame)?;
        let index = u16::from_be_bytes([frame[8], frame[9]]);
        let count = u16::from_be_bytes([frame[10], frame[11]]);
        if count == 0 || index >= count || count as usize > 34 + MAX_PAYLOAD {
            return Err(ReassemblyError::InvalidFrame);
        }
        if !self.assemblies.contains_key(&key) {
            if self.assemblies.len() >= MAX_IN_FLIGHT {
                return Err(ReassemblyError::TooManyAssemblies);
            }
            self.assemblies.insert(
                key,
                Assembly {
                    created_at: now_secs,
                    count,
                    chunks: vec![None; count as usize],
                    bytes: 0,
                },
            );
        }
        let assembly = self.assemblies.get_mut(&key).expect("inserted above");
        if assembly.count != count {
            self.assemblies.remove(&key);
            return Err(ReassemblyError::InvalidFrame);
        }
        let chunk = &frame[FRAME_HEADER..];
        let slot = &mut assembly.chunks[index as usize];
        if let Some(previous) = slot {
            if previous.as_slice() != chunk {
                self.assemblies.remove(&key);
                return Err(ReassemblyError::ConflictingDuplicate);
            }
            return Ok(None);
        }
        if assembly.bytes + chunk.len() > 34 + MAX_PAYLOAD {
            self.assemblies.remove(&key);
            return Err(ReassemblyError::TooLarge);
        }
        *slot = Some(chunk.to_vec());
        assembly.bytes += chunk.len();
        if assembly.chunks.iter().any(Option::is_none) {
            return Ok(None);
        }
        let mut output = Vec::with_capacity(assembly.bytes);
        for part in &assembly.chunks {
            output.extend_from_slice(part.as_deref().unwrap_or_default());
        }
        self.assemblies.remove(&key);
        let digest = Sha256::digest(&output);
        if digest[..8] != key {
            return Err(ReassemblyError::HashMismatch);
        }
        Ok(Some(output))
    }
}

/// Fresh session randomness, independent of packet IDs and identity keys.
pub fn adv_tag(random_seed: &[u8; 16], epoch: u64) -> [u8; 8] {
    let digest = Sha256::new()
        .chain_update(b"svyaz-adv-v1")
        .chain_update(random_seed)
        .chain_update(epoch.to_be_bytes())
        .finalize();
    digest[..8].try_into().expect("fixed digest prefix")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capsule(payload: Vec<u8>) -> BleCapsule {
        let mut packet_id = [0x42; 16];
        packet_id[8] = 0x82;
        BleCapsule {
            packet_id,
            hop_limit: 2,
            expires_at_unix: 0x0102_0304_0506_0708,
            routing_hint: [0x24; 8],
            payload,
        }
    }

    #[test]
    fn capsule_roundtrip_and_wire_order() {
        let value = capsule(vec![1, 2, 3]);
        let wire = value.encode().unwrap();
        assert_eq!(wire[0], 1);
        assert_eq!(&wire[1..7], &[0x42; 6]);
        assert_eq!(wire[7], 0x42);
        assert_eq!(wire[8], 0x42);
        assert_eq!(wire[9], 0x82);
        assert_eq!(wire[17], 2);
        assert_eq!(&wire[18..26], &0x0102_0304_0506_0708u64.to_be_bytes());
        assert_eq!(&wire[26..34], &[0x24; 8]);
        assert_eq!(&wire[34..], &[1, 2, 3]);
        assert_eq!(BleCapsule::decode(&wire), Some(value));
    }

    #[test]
    fn capsule_rejects_bad_version_hop_and_oversize() {
        let mut wire = capsule(vec![1]).encode().unwrap();
        wire[0] = 2;
        assert_eq!(BleCapsule::decode(&wire), None);
        wire[0] = 1;
        wire[17] = 3;
        assert_eq!(BleCapsule::decode(&wire), None);
        assert_eq!(BleCapsule::decode(&[1; 34]), None);
        assert!(capsule(vec![0; 4097]).encode().is_none());
        assert_eq!(BleCapsule::decode(&[0; 33]), None);
    }

    #[test]
    fn fragment_reassemble_and_detect_corruption() {
        let wire = capsule(vec![9; 1001]).encode().unwrap();
        let frames = fragment_capsule(&wire, 500).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].len(), 512);
        let mut reassembly = ReassemblyBuffer::default();
        let mut complete = None;
        for frame in frames.iter().rev() {
            complete = reassembly.push(frame, 10).unwrap().or(complete);
        }
        assert_eq!(complete, Some(wire.clone()));
        let mut broken = frames[0].clone();
        *broken.last_mut().unwrap() ^= 1;
        let mut reassembly = ReassemblyBuffer::default();
        reassembly.push(&broken, 10).unwrap();
        for frame in &frames[1..] {
            if let Err(ReassemblyError::HashMismatch) = reassembly.push(frame, 10) {
                return;
            }
        }
        panic!("expected digest mismatch");
    }

    #[test]
    fn fragment_validation_and_reassembly_limits() {
        assert!(fragment_capsule(&[], 10).is_none());
        assert!(fragment_capsule(&[0; 4131], 10).is_none());
        assert!(fragment_capsule(&[0; 20], 0).is_none());
        let wire = capsule(vec![1; 20]).encode().unwrap();
        let frames = fragment_capsule(&wire, 15).unwrap();
        assert_eq!(frames.len(), 4);
        let mut buffer = ReassemblyBuffer::default();
        for frame in &frames[..3] {
            buffer.push(frame, 0).unwrap();
        }
        assert_eq!(buffer.push(&frames[3], 89).unwrap(), Some(wire));
        let mut buffer = ReassemblyBuffer::default();
        for i in 0..16u8 {
            let mut frame = frames[0].clone();
            frame[0] = i;
            let result = buffer.push(&frame, 0);
            assert!(result.is_ok());
        }
        let mut seventeenth = frames[0].clone();
        seventeenth[0] = 99;
        assert_eq!(
            buffer.push(&seventeenth, 0),
            Err(ReassemblyError::TooManyAssemblies)
        );
        assert_eq!(buffer.push(&seventeenth, 90), Ok(None));
        seventeenth[12] ^= 1;
        assert_eq!(
            buffer.push(&seventeenth, 90),
            Err(ReassemblyError::ConflictingDuplicate)
        );
        seventeenth[8] = 255;
        assert_eq!(
            buffer.push(&seventeenth, 90),
            Err(ReassemblyError::InvalidFrame)
        );
    }

    #[test]
    fn adv_tag_is_stable_and_distinguishes_ids() {
        assert_eq!(adv_tag(&[1; 16], 0), adv_tag(&[1; 16], 0));
        assert_ne!(adv_tag(&[1; 16], 0), adv_tag(&[1; 16], 1));
    }
}
