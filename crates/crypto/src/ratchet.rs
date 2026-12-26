//! Ratchet primitives and authenticated persistence for vodozemac state.

use crate::{
    identity_id_for_public, verify_identity_signature, CryptoError, CryptoResult, SecretBytes,
};
use crate::{IdentityRootKey, SecretVec};
use base64::engine::general_purpose::STANDARD_NO_PAD as B64_NO_PAD;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use messeger_shared::ratchet::{DeviceAddress, SignedPreKey};
use messeger_shared::ratchet::{DeviceCertificate, E2eeCapabilities, KeyBundle};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
pub use vodozemac::olm::{Account, OlmMessage, Session};
use vodozemac::{megolm, olm};
use vodozemac::{Curve25519PublicKey, Ed25519PublicKey, Ed25519Signature};
use zeroize::{Zeroize, Zeroizing};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    v: u32,
    pub chat_id: String,
    pub epoch: u64,
    pub cutover: u64,
    pub previous_commit_hash: Option<String>,
    roster_hash: String,
    approvals: Vec<Approval>,
}
#[derive(serde::Deserialize)]
struct Approval {
    #[serde(flatten)]
    address: DeviceAddress,
    signature: String,
}

/// Verify wire bytes against an independently trusted roster. Callers must
/// pin the previous hash and the certificate roots before installing a link.
pub fn verify_transition(
    chat: &str,
    blob: &str,
    roster: &[(DeviceCertificate, String)],
) -> Option<(Transition, String)> {
    use messeger_shared::ratchet::commit;
    let t: Transition = serde_json::from_str(blob).ok()?;
    if t.v != 1
        || t.chat_id != chat
        || t.epoch == 0
        || t.epoch > i64::MAX as u64
        || t.cutover > i64::MAX as u64
        || !(2..=256).contains(&roster.len())
        || t.approvals.len() != roster.len()
        || t.roster_hash != commit::roster_hash(roster)
    {
        return None;
    }
    let payload = commit::signing_payload(
        chat,
        &t.roster_hash,
        t.previous_commit_hash.as_deref().unwrap_or(""),
        t.epoch,
        t.cutover,
    );
    let mut seen = std::collections::HashSet::new();
    for a in &t.approvals {
        if !seen.insert(&a.address.device_id) {
            return None;
        }
        let (cert, _) = roster.iter().find(|(c, _)| c.address == a.address)?;
        Ed25519PublicKey::from_base64(&cert.ed25519)
            .ok()?
            .verify(&payload, &Ed25519Signature::from_base64(&a.signature).ok()?)
            .ok()?;
    }
    Some((
        t,
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(blake3::hash(blob.as_bytes()).as_bytes()),
    ))
}

/// Verify root → device → one-time-key trust chain. Empty key lists are valid
/// when the caller only needs to validate the device certificate.
pub fn verify_bundle(root_b64: &str, bundle: &KeyBundle, now: u64) -> CryptoResult<()> {
    if !bundle.cert.address.valid()
        || bundle.keys.len() > 50
        || bundle.cert.capabilities.len() > 32
        || bundle.cert.ed25519.len() != 43
        || bundle.cert.curve25519.len() != 43
    {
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
    let mut keys = std::collections::HashSet::new();
    for key in &bundle.keys {
        if key.key_id.is_empty()
            || key.key_id.len() > 128
            || key.public.len() != 43
            || key.signature.len() != 86
            || !keys.insert(&key.public)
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
        curve(&key.public)?;
    }
    // Validate the device Curve25519 key as strict unpadded base64, not merely
    // as a string that happens to be covered by the root signature.
    curve(&bundle.cert.curve25519)?;
    Ok(())
}

fn curve(raw: &str) -> CryptoResult<Curve25519PublicKey> {
    Curve25519PublicKey::from_base64(raw)
        .ok()
        .filter(|k| k.to_base64() == raw)
        .ok_or_else(|| CryptoError::BadKey("invalid Curve25519 key".into()))
}

pub fn certify(
    account: &Account,
    root: &IdentityRootKey,
    address: DeviceAddress,
    expires_at: u64,
) -> CryptoResult<DeviceCertificate> {
    if !address.valid() || address.identity_id != root.identity_id() {
        return Err(CryptoError::BadKey("device identity mismatch".into()));
    }
    let mut cert = DeviceCertificate {
        address,
        curve25519: account.curve25519_key().to_base64(),
        ed25519: account.ed25519_key().to_base64(),
        capabilities: vec!["ratchet3".into(), "prekeys1".into()],
        expires_at,
        signature: String::new(),
    };
    cert.signature = root.sign_bytes(&cert.signing_payload());
    Ok(cert)
}

/// Stage exactly one batch. Persist it alongside the Account before PUT.
/// A retry must reuse the persisted expiry and the same certificate.
pub fn publication(
    account: &mut Account,
    cert: &DeviceCertificate,
    available: usize,
    expires_at: u64,
) -> CryptoResult<KeyBundle> {
    if cert.curve25519 != account.curve25519_key().to_base64()
        || cert.ed25519 != account.ed25519_key().to_base64()
        || expires_at > cert.expires_at
    {
        return Err(CryptoError::BadKey("invalid publication context".into()));
    }
    let n = 50.min(account.max_number_of_one_time_keys());
    if available < n.div_ceil(2) && account.one_time_keys().is_empty() {
        replenish_one_time_keys(account, n - available, 2 * n);
    }
    let mut keys = Vec::new();
    for (id, public) in account.one_time_keys() {
        let mut key = SignedPreKey {
            key_id: id.to_base64(),
            public: public.to_base64(),
            expires_at,
            signature: String::new(),
        };
        key.signature = account.sign(key.signing_payload(cert)).to_base64();
        keys.push(key);
    }
    keys.sort_unstable_by(|a, b| a.key_id.cmp(&b.key_id));
    Ok(KeyBundle {
        cert: cert.clone(),
        keys,
    })
}

/// The caller supplies the pinned peer root and a single claimed OTK.
pub fn outbound(
    account: &Account,
    root: &str,
    peer: &KeyBundle,
    now: u64,
) -> CryptoResult<Session> {
    verify_bundle(root, peer, now)?;
    let [key] = peer.keys.as_slice() else {
        return Err(CryptoError::BadKey("expected one claimed key".into()));
    };
    account
        .create_outbound_session(
            olm::SessionConfig::version_1(),
            curve(&peer.cert.curve25519)?,
            curve(&key.public)?,
        )
        .map_err(|_| CryptoError::BadKey("Olm session rejected".into()))
}

/// Use a working Account copy: commit OTK consumption only together with the
/// verified first plaintext, session and replay record.
pub fn inbound(
    account: &mut Account,
    root: &str,
    peer: &KeyBundle,
    message: &OlmMessage,
    now: u64,
) -> CryptoResult<(Session, SecretVec)> {
    verify_bundle(root, peer, now)?;
    let OlmMessage::PreKey(pre) = message else {
        return Err(CryptoError::Format("expected Olm PreKey".into()));
    };
    let result = account
        .create_inbound_session(
            olm::SessionConfig::version_1(),
            curve(&peer.cert.curve25519)?,
            pre,
        )
        .map_err(|_| CryptoError::Decrypt("invalid Olm PreKey".into()))?;
    Ok((result.session, SecretVec::new(result.plaintext)))
}

/// One sender per chat. A changed roster must advance epoch before encryption.
pub struct SendingGroup {
    session: megolm::GroupSession,
    epoch: u64,
    created_at: u64,
    distributed: bool,
}

impl SendingGroup {
    pub fn new(epoch: u64, now: u64) -> Self {
        Self {
            session: megolm::GroupSession::new(megolm::SessionConfig::version_1()),
            epoch,
            created_at: now,
            distributed: false,
        }
    }
    fn due(&self, epoch: u64, now: u64) -> bool {
        epoch != self.epoch
            || should_rotate_group_session(
                self.session.message_index().into(),
                self.created_at,
                now,
            )
    }
    /// True means distribute the new key over authenticated Olm before sending.
    pub fn rotate_if_needed(&mut self, epoch: u64, now: u64) -> CryptoResult<bool> {
        if epoch < self.epoch || now < self.created_at {
            return Err(CryptoError::Integrity("group rollback".into()));
        }
        let rotate = self.due(epoch, now);
        if rotate {
            *self = Self::new(epoch, now);
        }
        Ok(rotate)
    }
    pub fn export(&self) -> SecretVec {
        SecretVec::new(self.session.session_key().to_bytes())
    }
    pub fn session_id(&self) -> String {
        self.session.session_id()
    }
    /// Call only after all roster devices have durable key packets. An ACK
    /// from a previous rotation cannot authorize a new sending chain.
    pub fn confirm_distribution(&mut self, epoch: u64, session_id: &str) -> bool {
        if self.epoch != epoch || self.session_id() != session_id {
            return false;
        }
        self.distributed = true;
        true
    }
    pub fn encrypt(
        &mut self,
        epoch: u64,
        now: u64,
        body: &[u8],
    ) -> CryptoResult<megolm::MegolmMessage> {
        if !self.distributed {
            return Err(CryptoError::Integrity(
                "group key distribution pending".into(),
            ));
        }
        if epoch == 0 || now < self.created_at || self.due(epoch, now) {
            return Err(CryptoError::Integrity("group rotation required".into()));
        }
        Ok(self.session.encrypt(body))
    }
    pub fn seal(&self, key: &[u8; 32], context: &PickleContext) -> CryptoResult<Vec<u8>> {
        seal_pickle(
            key,
            context,
            &(
                self.session.pickle(),
                self.epoch,
                self.created_at,
                self.distributed,
            ),
        )
    }
    pub fn open(key: &[u8; 32], context: &PickleContext, bytes: &[u8]) -> CryptoResult<Self> {
        let (pickle, epoch, created_at, distributed) = open_pickle(key, context, bytes)?;
        Ok(Self {
            session: megolm::GroupSession::from_pickle(pickle),
            distributed,
            epoch,
            created_at,
        })
    }
}

pub fn import_group(key: &SecretVec) -> CryptoResult<megolm::InboundGroupSession> {
    let signed = megolm::SessionKey::from_bytes(key.as_slice())
        .map_err(|_| CryptoError::BadKey("invalid group key".into()))?;
    Ok(megolm::InboundGroupSession::new(
        &signed,
        megolm::SessionConfig::version_1(),
    ))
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
    // Keep at most one outstanding pool in addition to the advertised one.
    // This stays far below the private-key eviction limit of vodozemac 0.11.2.
    let room = stored_limit
        .min(2 * account.max_number_of_one_time_keys())
        .saturating_sub(account.stored_one_time_key_count());
    let count = target.min(50).saturating_sub(unpublished).min(room);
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

/// A device signature over immutable routing metadata and the plaintext hash.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedContext {
    pub e2e_version: u32,
    pub roster_hash: String,
    pub to: Option<DeviceAddress>,
    pub event_id: String,
    pub chat_id: String,
    pub sender_device: String,
    pub generation: u64,
    pub epoch: u64,
    pub suite: String,
    pub domain: String,
    pub body_sha256: String,
    pub signature: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextualPlaintext {
    pub context: SignedContext,
    pub plaintext_b64: String,
}

/// Build the plaintext bytes to encrypt with Olm/Megolm. The context and its
/// device signature are embedded alongside the body, inside that ciphertext.
pub fn sign_contextual_plaintext(
    device: &Account,
    mut context: SignedContext,
    plaintext: &[u8],
) -> CryptoResult<SecretVec> {
    if !context.valid() {
        return Err(CryptoError::Format("invalid event context".into()));
    }
    context.body_sha256 = hex::encode(Sha256::digest(plaintext));
    context.sign(device);
    let mut payload = ContextualPlaintext {
        context,
        plaintext_b64: B64_NO_PAD.encode(plaintext),
    };
    let encoded = serde_json::to_vec(&payload);
    payload.plaintext_b64.zeroize();
    encoded
        .map(SecretVec::new)
        .map_err(|_| CryptoError::Format("contextual plaintext serialization failed".into()))
}

/// Validate signature/context after ratchet decryption and return the body.
pub fn verify_contextual_plaintext(
    device_ed25519_b64: &str,
    expected: &SignedContext,
    encoded: &[u8],
) -> CryptoResult<SecretVec> {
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
    let plaintext = SecretVec::new(decoded);
    let mut bound = expected.clone();
    bound.signature.clone_from(&payload.context.signature);
    bound.body_sha256.clone_from(&payload.context.body_sha256);
    if !bound.valid()
        || bound != payload.context
        || !payload
            .context
            .verify(device_ed25519_b64, plaintext.as_slice())
    {
        return Err(CryptoError::Integrity(
            "context signature or body hash mismatch".into(),
        ));
    }
    Ok(plaintext)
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
) -> CryptoResult<SecretVec> {
    session
        .decrypt(message)
        .map(SecretVec::new)
        .map_err(|_| CryptoError::Decrypt("Olm message rejected".into()))
}

pub fn megolm_decrypt(
    session: &mut vodozemac::megolm::InboundGroupSession,
    message: &vodozemac::megolm::MegolmMessage,
) -> CryptoResult<SecretVec> {
    session
        .decrypt(message)
        .map(|result| SecretVec::new(result.plaintext))
        .map_err(|_| CryptoError::Decrypt("Megolm message rejected".into()))
}

impl SignedContext {
    fn valid(&self) -> bool {
        self.e2e_version == 3
            && self.generation > 0
            && self.epoch > 0
            && !self.roster_hash.is_empty()
            && matches!(self.domain.as_str(), "chat" | "room-key" | "call-key")
            && match (&*self.suite, &self.to) {
                ("olm1", Some(to)) => to.valid(),
                ("megolm1", None) => self.domain == "chat",
                _ => false,
            }
    }
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [
            "svyaz-ratchet-context-v1",
            &self.event_id,
            &self.chat_id,
            &self.sender_device,
            &self.suite,
            &self.domain,
            &self.roster_hash,
            &self.body_sha256,
        ] {
            out.extend_from_slice(&(field.len() as u32).to_be_bytes());
            out.extend_from_slice(field.as_bytes());
        }
        out.extend(u64::from(self.e2e_version).to_be_bytes());
        out.extend_from_slice(&self.generation.to_be_bytes());
        out.extend_from_slice(&self.epoch.to_be_bytes());
        if let Some(to) = &self.to {
            for value in [&to.node_id, &to.identity_id, &to.device_id] {
                out.extend((value.len() as u32).to_be_bytes());
                out.extend(value.as_bytes());
            }
            out.extend(to.generation.to_be_bytes());
        }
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
        self.body_sha256 == expected
            && device_key
                .verify(&self.signing_payload(), &signature)
                .is_ok()
    }
}

/// Exercise entropy, Olm, Megolm and encrypted pickle round-trips before WASM
/// exposes the ratchet API.
pub fn self_test() -> bool {
    let mut key = SecretBytes::zeroed();
    OsRng.fill_bytes(key.as_mut_bytes());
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
    let Ok(OlmMessage::PreKey(first)) = olm.encrypt(b"svyaz self test") else {
        return false;
    };
    let Ok(mut inbound) = peer.create_inbound_session(
        olm::SessionConfig::version_1(),
        account.curve25519_key(),
        &first,
    ) else {
        return false;
    };
    let Ok(reply) = inbound.session.encrypt(b"reply") else {
        return false;
    };
    if inbound.plaintext != b"svyaz self test"
        || !olm.decrypt(&reply).is_ok_and(|msg| msg == b"reply")
        || olm.decrypt(&reply).is_ok()
    {
        return false;
    }
    let mut megolm =
        vodozemac::megolm::GroupSession::new(vodozemac::megolm::SessionConfig::version_1());
    let megolm_id = megolm.session_id();
    let Ok(mut receiver) = import_group(&SecretVec::new(megolm.session_key().to_bytes())) else {
        return false;
    };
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
    receiver
        .decrypt(&ciphertext)
        .is_ok_and(|msg| msg.message_index == 0 && msg.plaintext == b"svyaz self test")
        && restored_group.session_id() == megolm_id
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
            e2e_version: 3,
            roster_hash: "hash".into(),
            to: None,
            event_id: "event-1".into(),
            chat_id: "chat-1".into(),
            sender_device: "device-1".into(),
            generation: 4,
            epoch: 8,
            suite: "olm1".into(),
            domain: "chat".into(),
            body_sha256: hex::encode(Sha256::digest(ciphertext)),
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
            e2e_version: 3,
            roster_hash: "hash".into(),
            to: Some(DeviceAddress {
                node_id: "node".into(),
                identity_id: "identity".into(),
                device_id: "device".into(),
                generation: 1,
            }),
            event_id: "event".into(),
            chat_id: "chat".into(),
            sender_device: "device".into(),
            generation: 1,
            epoch: 2,
            suite: "olm1".into(),
            domain: "chat".into(),
            body_sha256: String::new(),
            signature: String::new(),
        };
        let encoded = sign_contextual_plaintext(&device, context.clone(), b"secret body").unwrap();
        let public = device.ed25519_key().to_base64();
        let body = verify_contextual_plaintext(&public, &context, encoded.as_slice()).unwrap();
        assert_eq!(body.as_slice(), b"secret body");
        let mut wrong = context.clone();
        wrong.to.as_mut().unwrap().generation += 1;
        assert!(verify_contextual_plaintext(&public, &wrong, encoded.as_slice()).is_err());
        let mut tampered: ContextualPlaintext = serde_json::from_slice(encoded.as_slice()).unwrap();
        tampered.context.epoch += 1;
        let encoded = serde_json::to_vec(&tampered).unwrap();
        assert!(verify_contextual_plaintext(&public, &context, &encoded).is_err());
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
