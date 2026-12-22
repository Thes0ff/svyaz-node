//! Ratchet primitives and authenticated persistence for vodozemac state.

use crate::{
    identity_id_for_public, verify_identity_signature, CryptoError, CryptoResult, SecretBytes,
};
use base64::engine::general_purpose::STANDARD_NO_PAD as B64_NO_PAD;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use messeger_shared::ratchet::{DeviceCertificate, E2eeCapabilities, KeyBundle};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use vodozemac::olm::Account;
use vodozemac::{Curve25519PublicKey, Ed25519PublicKey, Ed25519Signature};
use zeroize::{Zeroize, Zeroizing};

/// Verify root → device → one-time-key trust chain. Empty key lists are valid
/// when the caller only needs to validate the device certificate.
pub fn verify_bundle(root_b64: &str, bundle: &KeyBundle, now: u64) -> CryptoResult<()> {
    if !bundle.cert.address.valid() {
        return Err(CryptoError::BadKey("invalid device address".into()));
    }
    if bundle.cert.expires_at <= now {
        return Err(CryptoError::BadKey("device certificate expired".into()));
    }
    if identity_id_for_public(root_b64)
        .ok_or_else(|| CryptoError::BadKey("invalid identity root key".into()))?
        != bundle.cert.address.identity_id
    {
        return Err(CryptoError::BadKey(
            "root key does not match device identity".into(),
        ));
    }
    verify_identity_signature(
        root_b64,
        &bundle.cert.signing_payload(),
        &bundle.cert.signature,
    )?;
    let device_key = Ed25519PublicKey::from_base64(&bundle.cert.ed25519)
        .map_err(|_| CryptoError::BadKey("invalid Olm Ed25519 key encoding".into()))?;
    let mut ids = std::collections::HashSet::new();
    for key in &bundle.keys {
        if key.key_id.is_empty()
            || key.expires_at <= now
            || key.expires_at > bundle.cert.expires_at
            || !ids.insert(key.key_id.as_str())
        {
            return Err(CryptoError::BadKey(
                "expired or duplicate one-time key".into(),
            ));
        }
        let payload = key.signing_payload(&bundle.cert);
        let sig = Ed25519Signature::from_base64(&key.signature)
            .map_err(|_| CryptoError::BadKey("invalid one-time-key signature encoding".into()))?;
        device_key
            .verify(&payload, &sig)
            .map_err(|_| CryptoError::BadKey("invalid one-time-key signature".into()))?;
        Curve25519PublicKey::from_base64(&key.public)
            .map_err(|_| CryptoError::BadKey("invalid Olm OTK encoding".into()))?;
    }
    // Validate the device Curve25519 key as strict unpadded base64, not merely
    // as a string that happens to be covered by the root signature.
    Curve25519PublicKey::from_base64(&bundle.cert.curve25519)
        .map_err(|_| CryptoError::BadKey("invalid Olm Curve25519 encoding".into()))?;
    Ok(())
}

/// Check a node capability document's node binding, freshness and signature.
pub fn verify_capabilities(
    public_b64: &str,
    node_id: &str,
    caps: &E2eeCapabilities,
    now: u64,
) -> bool {
    caps.fresh_for(node_id, now)
        && verify_identity_signature(public_b64, &caps.signing_payload(), &caps.signature).is_ok()
}

/// Snapshot the exact unpublished OTK batch before sending it. Keep this value
/// until the server ACKs the entire same batch; concurrent additions invalidate
/// the snapshot instead of marking unacknowledged keys as public.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneTimeKeyBatch {
    public_keys: Vec<String>,
}

impl OneTimeKeyBatch {
    pub fn public_keys(&self) -> &[String] {
        &self.public_keys
    }
}

pub fn begin_one_time_key_batch(account: &Account) -> Option<OneTimeKeyBatch> {
    let mut public_keys: Vec<_> = account
        .one_time_keys()
        .values()
        .map(|key| key.to_base64())
        .collect();
    public_keys.sort_unstable();
    (!public_keys.is_empty()).then_some(OneTimeKeyBatch { public_keys })
}

pub fn acknowledge_one_time_key_batch(
    account: &mut Account,
    batch: &OneTimeKeyBatch,
    acknowledged_public_keys: &[String],
) -> bool {
    let mut current: Vec<_> = account
        .one_time_keys()
        .values()
        .map(|key| key.to_base64())
        .collect();
    let mut acknowledged = acknowledged_public_keys.to_vec();
    current.sort_unstable();
    acknowledged.sort_unstable();
    if current != batch.public_keys || acknowledged != batch.public_keys {
        return false;
    }
    account.mark_keys_as_published();
    true
}

/// Generate no more than available storage permits and never evict existing
/// unpublished keys; vodozemac itself caps its OTK store.
pub fn replenish_one_time_keys(account: &mut Account, target: usize, stored_limit: usize) -> usize {
    let unpublished = account.one_time_keys().len();
    let room = stored_limit
        .min(account.max_number_of_one_time_keys())
        .saturating_sub(account.stored_one_time_key_count());
    let count = target.saturating_sub(unpublished).min(room);
    if count > 0 {
        account.generate_one_time_keys(count);
    }
    count
}

/// A session must rotate on either limit, whichever is reached first.
/// Timestamps are Unix milliseconds.
pub fn should_rotate_group_session(events: u64, created_at: u64, now: u64) -> bool {
    events >= 100 || now.saturating_sub(created_at) >= 7 * 24 * 60 * 60 * 1000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayResult {
    Fresh,
    ExactReplay,
    ConflictingReplay,
    StaleReplay,
}

/// Bounded `(session_id,index)` replay/double-encryption detector. Keep one
/// per verified sender/session scope and persist an index floor separately.
pub struct ReplayGuard {
    seen: HashMap<(String, u32), [u8; 32]>,
    order: VecDeque<(String, u32)>,
    floors: HashMap<String, u32>,
    capacity: usize,
}

impl ReplayGuard {
    pub fn new(capacity: usize) -> Self {
        Self {
            seen: HashMap::new(),
            order: VecDeque::new(),
            floors: HashMap::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn observe(&mut self, session_id: &str, index: u32, ciphertext: &[u8]) -> ReplayResult {
        let key = (session_id.to_owned(), index);
        let digest: [u8; 32] = Sha256::digest(ciphertext).into();
        if self
            .floors
            .get(session_id)
            .is_some_and(|floor| index <= *floor)
        {
            return ReplayResult::StaleReplay;
        }
        if let Some(previous) = self.seen.get(&key) {
            return if previous == &digest {
                ReplayResult::ExactReplay
            } else {
                ReplayResult::ConflictingReplay
            };
        }
        self.seen.insert(key.clone(), digest);
        self.order.push_back(key);
        while self.order.len() > self.capacity {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
                self.floors
                    .entry(old.0)
                    .and_modify(|floor| *floor = (*floor).max(old.1))
                    .or_insert(old.1);
            }
        }
        ReplayResult::Fresh
    }
}

/// Mandatory structured AAD for every persisted ratchet pickle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickleContext {
    pub profile: String,
    pub device: String,
    pub generation: u64,
    pub kind: String,
    pub id: String,
    pub revision: u64,
}

impl PickleContext {
    fn encode(&self) -> CryptoResult<Vec<u8>> {
        if self.profile.is_empty()
            || self.device.is_empty()
            || self.kind.is_empty()
            || self.id.is_empty()
            || [
                self.profile.len(),
                self.device.len(),
                self.kind.len(),
                self.id.len(),
            ]
            .into_iter()
            .any(|n| n > 4096)
        {
            return Err(CryptoError::Format("invalid pickle AAD context".into()));
        }
        let mut out = b"svyaz-ratchet-pickle-v1".to_vec();
        for field in [&self.profile, &self.device, &self.kind, &self.id] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field.as_bytes());
        }
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.revision.to_be_bytes());
        Ok(out)
    }
}

/// Versioned, AEAD-encrypted serialization of vodozemac pickles.
pub fn seal_pickle<T: Serialize>(
    key: &[u8; 32],
    context: &PickleContext,
    value: &T,
) -> CryptoResult<Vec<u8>> {
    let aad = context.encode()?;
    let plain = Zeroizing::new(
        serde_json::to_vec(value)
            .map_err(|_| CryptoError::Format("pickle serialization failed".into()))?,
    );
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut nonce);
    let cipher = XChaCha20Poly1305::new(key.into());
    let encrypted = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::Decrypt("pickle encryption failed".into()))?;
    let mut out = Vec::with_capacity(8 + nonce.len() + encrypted.len());
    out.extend_from_slice(b"SVYZPKL1");
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&encrypted);
    Ok(out)
}

/// Decrypt and deserialize an authenticated pickle; wrong context/key never
/// returns partial or unauthenticated state.
pub fn open_pickle<T: DeserializeOwned>(
    key: &[u8; 32],
    context: &PickleContext,
    sealed: &[u8],
) -> CryptoResult<T> {
    if sealed.len() < 8 + 24 + 16 || &sealed[..8] != b"SVYZPKL1" {
        return Err(CryptoError::Format("truncated pickle".into()));
    }
    let aad = context.encode()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let plain = cipher
        .decrypt(
            XNonce::from_slice(&sealed[8..32]),
            Payload {
                msg: &sealed[32..],
                aad: &aad,
            },
        )
        .map_err(|_| CryptoError::Decrypt("pickle authentication failed".into()))?;
    let plain = Zeroizing::new(plain);
    serde_json::from_slice(&plain).map_err(|_| CryptoError::Format("invalid pickle payload".into()))
}

/// Hash a certificate using the protocol's SHA-256 digest.
pub fn certificate_hash(cert: &DeviceCertificate) -> [u8; 32] {
    Sha256::digest(cert.signing_payload()).into()
}

/// A domain-separated signature binding an opaque ciphertext to its routing
/// and ratchet context. Strings are length-prefixed (u32 BE), integers u64 BE.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SignedContext {
    pub event_id: String,
    pub chat_id: String,
    pub sender_device: String,
    pub generation: u64,
    pub epoch: u64,
    pub suite: String,
    pub domain: String,
    pub ciphertext_sha256: String,
    pub signature: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ContextualPlaintext {
    pub context: SignedContext,
    pub plaintext_b64: String,
}

/// Build the plaintext bytes to encrypt with Olm/Megolm. The context and its
/// device signature are embedded alongside the body, inside that ciphertext.
pub fn sign_contextual_plaintext(
    device: &Account,
    mut context: SignedContext,
    plaintext: &[u8],
) -> CryptoResult<Vec<u8>> {
    context.ciphertext_sha256 = hex::encode(Sha256::digest(plaintext));
    context.sign(device);
    serde_json::to_vec(&ContextualPlaintext {
        context,
        plaintext_b64: B64_NO_PAD.encode(plaintext),
    })
    .map_err(|_| CryptoError::Format("contextual plaintext serialization failed".into()))
}

/// Validate signature/context after ratchet decryption and return the body.
pub fn verify_contextual_plaintext(
    device_ed25519_b64: &str,
    encoded: &[u8],
) -> CryptoResult<(SignedContext, Zeroizing<Vec<u8>>)> {
    let mut payload: ContextualPlaintext = serde_json::from_slice(encoded)
        .map_err(|_| CryptoError::Format("invalid contextual plaintext".into()))?;
    let decoded = match B64_NO_PAD.decode(payload.plaintext_b64.as_bytes()) {
        Ok(decoded) => decoded,
        Err(_) => {
            payload.plaintext_b64.zeroize();
            return Err(CryptoError::Format(
                "invalid contextual body encoding".into(),
            ));
        }
    };
    payload.plaintext_b64.zeroize();
    let plaintext = Zeroizing::new(decoded);
    if !payload.context.verify(device_ed25519_b64, &plaintext) {
        return Err(CryptoError::Integrity(
            "context signature or body hash mismatch".into(),
        ));
    }
    Ok((payload.context, plaintext))
}

/// Thin, typed Olm wrappers keep downstream code on the pinned vodozemac API.
pub fn olm_encrypt(
    session: &mut vodozemac::olm::Session,
    plaintext: &[u8],
) -> CryptoResult<vodozemac::olm::OlmMessage> {
    session
        .encrypt(plaintext)
        .map_err(|_| CryptoError::Decrypt("Olm encryption failed".into()))
}

pub fn olm_decrypt(
    session: &mut vodozemac::olm::Session,
    message: &vodozemac::olm::OlmMessage,
) -> CryptoResult<Zeroizing<Vec<u8>>> {
    session
        .decrypt(message)
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Decrypt("Olm message rejected".into()))
}

pub fn megolm_encrypt(
    session: &mut vodozemac::megolm::GroupSession,
    plaintext: &[u8],
) -> vodozemac::megolm::MegolmMessage {
    session.encrypt(plaintext)
}

pub fn megolm_decrypt(
    session: &mut vodozemac::megolm::InboundGroupSession,
    message: &vodozemac::megolm::MegolmMessage,
) -> CryptoResult<Zeroizing<Vec<u8>>> {
    session
        .decrypt(message)
        .map(|result| Zeroizing::new(result.plaintext))
        .map_err(|_| CryptoError::Decrypt("Megolm message rejected".into()))
}

impl SignedContext {
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = b"svyaz-ratchet-context-v1".to_vec();
        for field in [
            &self.event_id,
            &self.chat_id,
            &self.sender_device,
            &self.suite,
            &self.domain,
            &self.ciphertext_sha256,
        ] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field.as_bytes());
        }
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.epoch.to_be_bytes());
        out
    }

    pub fn sign(&mut self, device: &Account) {
        self.signature = device.sign(self.signing_payload()).to_base64();
    }

    pub fn verify(&self, device_ed25519_b64: &str, ciphertext: &[u8]) -> bool {
        let actual: [u8; 32] = Sha256::digest(ciphertext).into();
        let expected = hex::encode(actual);
        let Ok(device_key) = Ed25519PublicKey::from_base64(device_ed25519_b64) else {
            return false;
        };
        let Ok(signature) = Ed25519Signature::from_base64(&self.signature) else {
            return false;
        };
        self.ciphertext_sha256 == expected
            && device_key
                .verify(&self.signing_payload(), &signature)
                .is_ok()
    }
}

/// Exercise entropy, Olm, Megolm and encrypted pickle round-trips before WASM
/// exposes the ratchet API.
pub fn self_test() -> bool {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    let key = SecretBytes::new(secret);
    let account = Account::new();
    let context = PickleContext {
        profile: "self-test".into(),
        device: "self-test".into(),
        generation: 1,
        kind: "account".into(),
        id: "primary".into(),
        revision: 1,
    };
    let sealed = match seal_pickle(key.as_bytes(), &context, &account.pickle()) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let restored: vodozemac::olm::AccountPickle =
        match open_pickle(key.as_bytes(), &context, &sealed) {
            Ok(v) => v,
            Err(_) => return false,
        };
    let restored = Account::from_pickle(restored);
    if account.curve25519_key() != restored.curve25519_key() {
        return false;
    }
    let mut peer = Account::new();
    peer.generate_one_time_keys(1);
    let Some(otk) = peer.one_time_keys().values().next().copied() else {
        return false;
    };
    let Ok(mut olm) = account.create_outbound_session(
        vodozemac::olm::SessionConfig::version_1(),
        peer.curve25519_key(),
        otk,
    ) else {
        return false;
    };
    if olm.encrypt(b"svyaz self test").is_err() {
        return false;
    }
    let mut megolm =
        vodozemac::megolm::GroupSession::new(vodozemac::megolm::SessionConfig::version_1());
    let megolm_id = megolm.session_id();
    let ciphertext = megolm.encrypt(b"svyaz self test");
    let group_context = PickleContext {
        kind: "megolm-outbound".into(),
        ..context.clone()
    };
    let Ok(sealed_group) = seal_pickle(key.as_bytes(), &group_context, &megolm.pickle()) else {
        return false;
    };
    let Ok(group_pickle) = open_pickle::<vodozemac::megolm::GroupSessionPickle>(
        key.as_bytes(),
        &group_context,
        &sealed_group,
    ) else {
        return false;
    };
    let restored_group = vodozemac::megolm::GroupSession::from_pickle(group_pickle);
    let olm_context = PickleContext {
        kind: "olm-session".into(),
        ..context.clone()
    };
    let Ok(sealed_olm) = seal_pickle(key.as_bytes(), &olm_context, &olm.pickle()) else {
        return false;
    };
    let Ok(olm_pickle) =
        open_pickle::<vodozemac::olm::SessionPickle>(key.as_bytes(), &olm_context, &sealed_olm)
    else {
        return false;
    };
    let restored_olm = vodozemac::olm::Session::from_pickle(olm_pickle);
    let wrong_context = PickleContext {
        profile: "wrong".into(),
        ..context
    };
    let authenticated =
        open_pickle::<vodozemac::olm::AccountPickle>(key.as_bytes(), &wrong_context, &sealed)
            .is_err();
    let _ = ciphertext;
    restored_group.session_id() == megolm_id
        && restored_olm.session_id() == olm.session_id()
        && authenticated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IdentityRootKey;

    #[test]
    fn authenticated_pickle_round_trip_and_context_binding() {
        let key = [7u8; 32];
        let value = vec![1u8, 2, 3, 4];
        let context = PickleContext {
            profile: "profile".into(),
            device: "device".into(),
            generation: 1,
            kind: "account".into(),
            id: "primary".into(),
            revision: 1,
        };
        let sealed = seal_pickle(&key, &context, &value).unwrap();
        assert_eq!(
            open_pickle::<Vec<u8>>(&key, &context, &sealed).unwrap(),
            value
        );
        let other_context = PickleContext {
            profile: "other-profile".into(),
            ..context.clone()
        };
        assert!(open_pickle::<Vec<u8>>(&key, &other_context, &sealed).is_err());
        let mut tampered = sealed;
        *tampered.last_mut().unwrap() ^= 1;
        assert!(open_pickle::<Vec<u8>>(&key, &context, &tampered).is_err());
        assert!(open_pickle::<Vec<u8>>(&[8u8; 32], &context, &tampered).is_err());
    }

    #[test]
    fn account_pickle_self_test_passes() {
        assert!(self_test());
    }

    #[test]
    fn malformed_pickle_is_rejected() {
        let context = PickleContext {
            profile: "p".into(),
            device: "d".into(),
            generation: 1,
            kind: "k".into(),
            id: "i".into(),
            revision: 1,
        };
        assert!(open_pickle::<Vec<u8>>(&[0; 32], &context, &[0; 39]).is_err());
    }

    #[test]
    fn signed_context_binds_all_metadata_and_ciphertext() {
        let device = Account::new();
        let ciphertext = b"opaque ciphertext";
        let mut context = SignedContext {
            event_id: "event-1".into(),
            chat_id: "chat-1".into(),
            sender_device: "device-1".into(),
            generation: 4,
            epoch: 8,
            suite: "olm1".into(),
            domain: "chat".into(),
            ciphertext_sha256: hex::encode(Sha256::digest(ciphertext)),
            signature: String::new(),
        };
        context.sign(&device);
        let pubkey = device.ed25519_key().to_base64();
        assert!(context.verify(&pubkey, ciphertext));
        context.epoch += 1;
        assert!(!context.verify(&pubkey, ciphertext));
        context.epoch -= 1;
        assert!(!context.verify(&pubkey, b"different"));
    }

    #[test]
    fn contextual_signature_is_inside_encrypted_plaintext_payload() {
        let device = Account::new();
        let context = SignedContext {
            event_id: "event".into(),
            chat_id: "chat".into(),
            sender_device: "device".into(),
            generation: 1,
            epoch: 2,
            suite: "olm1".into(),
            domain: "chat".into(),
            ciphertext_sha256: String::new(),
            signature: String::new(),
        };
        let encoded = sign_contextual_plaintext(&device, context, b"secret body").unwrap();
        let (verified, body) =
            verify_contextual_plaintext(&device.ed25519_key().to_base64(), &encoded).unwrap();
        assert_eq!(body.as_slice(), b"secret body");
        let mut tampered: ContextualPlaintext = serde_json::from_slice(&encoded).unwrap();
        tampered.context.epoch += 1;
        let encoded = serde_json::to_vec(&tampered).unwrap();
        assert!(verify_contextual_plaintext(&device.ed25519_key().to_base64(), &encoded).is_err());
        assert_eq!(verified.epoch, 2);
    }

    #[test]
    fn replay_guard_distinguishes_duplicate_from_conflicting_index() {
        let mut guard = ReplayGuard::new(4);
        assert_eq!(guard.observe("s", 1, b"one"), ReplayResult::Fresh);
        assert_eq!(guard.observe("s", 1, b"one"), ReplayResult::ExactReplay);
        assert_eq!(
            guard.observe("s", 1, b"two"),
            ReplayResult::ConflictingReplay
        );
        let mut bounded = ReplayGuard::new(1);
        assert_eq!(bounded.observe("s", 1, b"one"), ReplayResult::Fresh);
        assert_eq!(bounded.observe("s", 2, b"two"), ReplayResult::Fresh);
        assert_eq!(bounded.observe("s", 1, b"one"), ReplayResult::StaleReplay);
        assert!(should_rotate_group_session(100, 1, 2));
        assert!(should_rotate_group_session(
            1,
            1,
            1 + 7 * 24 * 60 * 60 * 1000
        ));
        assert!(!should_rotate_group_session(1, 100, 101));
    }

    #[test]
    fn bundle_verifies_root_device_and_unpadded_one_time_key_signatures() {
        use messeger_shared::ratchet::{DeviceAddress, DeviceCertificate, KeyBundle, SignedPreKey};

        let root = IdentityRootKey::generate();
        let device = Account::new();
        let mut cert = DeviceCertificate {
            address: DeviceAddress {
                node_id: "node".into(),
                identity_id: root.identity_id(),
                device_id: "device".into(),
                generation: 1,
            },
            curve25519: device.curve25519_key().to_base64(),
            ed25519: device.ed25519_key().to_base64(),
            capabilities: vec!["ratchet3".into()],
            expires_at: 20,
            signature: String::new(),
        };
        cert.signature = root.sign_bytes(&cert.signing_payload());
        let mut account = Account::new();
        account.generate_one_time_keys(1);
        let one_time_keys = account.one_time_keys();
        let key = one_time_keys.values().next().unwrap();
        let mut prekey = SignedPreKey {
            key_id: "1".into(),
            public: key.to_base64(),
            expires_at: 19,
            signature: String::new(),
        };
        prekey.signature = device.sign(prekey.signing_payload(&cert)).to_base64();
        let bundle = KeyBundle {
            cert: cert.clone(),
            keys: vec![prekey.clone()],
        };
        assert!(verify_bundle(&root.public_b64(), &bundle, 10).is_ok());
        assert!(verify_bundle(
            &root.public_b64(),
            &KeyBundle {
                cert: cert.clone(),
                keys: vec![]
            },
            10
        )
        .is_ok());
        assert!(verify_bundle(&root.public_b64(), &bundle, 20).is_err());

        prekey.public.push('=');
        assert!(verify_bundle(
            &root.public_b64(),
            &KeyBundle {
                cert,
                keys: vec![prekey]
            },
            10
        )
        .is_err());
    }

    #[test]
    fn one_time_key_ack_requires_the_exact_outstanding_batch() {
        let mut account = Account::new();
        account.generate_one_time_keys(2);
        let batch = begin_one_time_key_batch(&account).unwrap();
        assert_eq!(batch.public_keys().len(), 2);
        assert!(!acknowledge_one_time_key_batch(
            &mut account,
            &batch,
            &batch.public_keys()[..1]
        ));
        assert_eq!(account.one_time_keys().len(), 2);
        let other: Vec<String> = batch
            .public_keys()
            .iter()
            .cloned()
            .chain(std::iter::once("extra".into()))
            .collect();
        assert!(!acknowledge_one_time_key_batch(
            &mut account,
            &batch,
            &other
        ));
        assert!(acknowledge_one_time_key_batch(
            &mut account,
            &batch,
            batch.public_keys()
        ));
        assert!(account.one_time_keys().is_empty());
    }

    #[test]
    fn capability_verification_checks_signature_binding_and_freshness() {
        let root = IdentityRootKey::generate();
        let mut caps = E2eeCapabilities {
            node_id: "node.example".into(),
            versions: vec![3],
            flags: vec!["ratchet3".into(), "events3".into(), "prekeys1".into()],
            issued_at: 10,
            expires_at: 20,
            signature: String::new(),
        };
        caps.signature = root.sign_bytes(&caps.signing_payload());
        assert!(verify_capabilities(
            &root.public_b64(),
            "node.example",
            &caps,
            15
        ));
        assert!(!verify_capabilities(
            &root.public_b64(),
            "other.example",
            &caps,
            15
        ));
        assert!(!verify_capabilities(
            &root.public_b64(),
            "node.example",
            &caps,
            20
        ));
        caps.flags.push("altered".into());
        assert!(!verify_capabilities(
            &root.public_b64(),
            "node.example",
            &caps,
            15
        ));
    }
}
