//! Pairwise BLE-only key schedule. No account credentials or JSON on the wire.
use super::*;
use messeger_shared::ble::BleCapsule;

pub struct BlePair {
    secret: SecretBytes<32>,
    context: [u8; 32],
}

impl BlePair {
    pub fn new(local: &IdentityKeys, remote: &str, chat: &str, outgoing: bool) -> Option<Self> {
        let peer = parse_public_key(remote).ok()?;
        let shared = local.static_secret().diffie_hellman(&peer);
        if !shared.was_contributory() {
            return None;
        }
        let (from, to) = if outgoing {
            (local.public, peer)
        } else {
            (peer, local.public)
        };
        let context = Sha256::new()
            .chain_update(b"svyaz-ble-text-v1")
            .chain_update(from.as_bytes())
            .chain_update(to.as_bytes())
            .chain_update(chat.as_bytes())
            .finalize()
            .into();
        Some(Self {
            secret: SecretBytes::new(*shared.as_bytes()),
            context,
        })
    }

    fn keys(&self, packet: &BleCapsule) -> Option<SecretBytes<40>> {
        let mut keys = SecretBytes::zeroed();
        Hkdf::<Sha256>::new(Some(&self.context), self.secret.as_bytes())
            .expand(&packet.packet_id, keys.as_mut_bytes())
            .ok()?;
        Some(keys)
    }

    fn signed(&self, p: &BleCapsule, data: &[u8]) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(
            [
                b"svyaz-ble-sign-v1".as_slice(),
                &self.context,
                &p.packet_id,
                &p.expires_at_unix.to_be_bytes(),
                data,
            ]
            .concat(),
        )
    }

    pub fn seal(
        &self,
        p: &mut BleCapsule,
        root: &IdentityRootKey,
        id: [u8; 16],
        body: &str,
    ) -> Option<()> {
        if body.trim().is_empty() || body.len() > 3800 {
            return None;
        }
        let keys = self.keys(p)?;
        p.routing_hint.copy_from_slice(&keys.as_bytes()[32..]);
        let mut data = Zeroizing::new([id.as_slice(), body.as_bytes()].concat());
        let sig = root.signing_key().sign(&self.signed(p, &data));
        data.extend_from_slice(&sig.to_bytes());
        let cipher = XChaCha20Poly1305::new_from_slice(&keys.as_bytes()[..32]).ok()?;
        let mut nonce = [0; 24];
        OsRng.fill_bytes(&mut nonce);
        p.payload = nonce.to_vec();
        p.payload.extend(
            cipher
                .encrypt(XNonce::from_slice(&nonce), data.as_slice())
                .ok()?,
        );
        Some(())
    }

    pub fn open(&self, p: &BleCapsule, signer: &str) -> Option<([u8; 16], String)> {
        let keys = self.keys(p)?;
        if p.routing_hint != keys.as_bytes()[32..] || !(121..=3920).contains(&p.payload.len()) {
            return None;
        }
        let cipher = XChaCha20Poly1305::new_from_slice(&keys.as_bytes()[..32]).ok()?;
        let (nonce, encrypted) = p.payload.split_at(24);
        let plain = Zeroizing::new(cipher.decrypt(XNonce::from_slice(nonce), encrypted).ok()?);
        let (data, sig) = plain.split_at(plain.len().checked_sub(64)?);
        decode_identity_pubkey(signer)
            .ok()?
            .verify_strict(&self.signed(p, data), &Signature::from_slice(sig).ok()?)
            .ok()?;
        let body = std::str::from_utf8(data.get(16..)?).ok()?;
        if body.trim().is_empty() {
            return None;
        }
        Some((data[..16].try_into().ok()?, body.to_owned()))
    }
}

#[test]
fn ble_authenticated_text() {
    let a = IdentityKeys::generate();
    let c = IdentityKeys::generate();
    let root = IdentityRootKey::generate();
    let tx = BlePair::new(&a, &c.public_b64(), "chat", true).unwrap();
    let rx = BlePair::new(&c, &a.public_b64(), "chat", false).unwrap();
    let mut p = BleCapsule {
        packet_id: [1; 16],
        hop_limit: 2,
        expires_at_unix: 9,
        routing_hint: [0; 8],
        payload: vec![],
    };
    tx.seal(&mut p, &root, [2; 16], "text").unwrap();
    assert!(rx
        .open(&p, &IdentityRootKey::generate().public_b64())
        .is_none());
    p.hop_limit = 0;
    assert_eq!(rx.open(&p, &root.public_b64()).unwrap().1, "text");
    p.expires_at_unix += 1;
    assert!(rx.open(&p, &root.public_b64()).is_none());
    p.expires_at_unix -= 1;
    p.payload[30] ^= 1;
    assert!(rx.open(&p, &root.public_b64()).is_none());
}
