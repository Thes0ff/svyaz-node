//! Permanent node identity: a long-lived `Ed25519` key pair and a terminal QR
//! renderer for the first-run setup link.
//!
//! * The secret seed lives in `<data_dir>/node_identity.key` (0600 on Unix,
//!   hex text so an operator can back it up or move it between machines). It is
//!   created once on the first start and loaded unchanged afterwards, so
//!   `node_id` survives restarts, upgrades and data-directory copies.
//! * [`node_id_for_public_key`] derives the public, stable identifier from the
//!   key — the anchor for node federation in stage 3. The derivation is a
//!   commitment: a client that receives `public_key` can recompute `node_id`
//!   and prove the two belong together, and the signed `/api/node/info` answer
//!   makes the binding non-repudiable.
//! * Nothing here ever logs key material. The `SigningKey` zeroizes its seed on
//!   drop.

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use messeger_shared::NodeInfoResponse;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::security;

/// File name of the persisted identity inside the data directory.
pub const NODE_KEY_FILE: &str = "node_identity.key";

/// Domain separator of the `node_id` derivation. Changing it changes every
/// node id, so it is versioned.
const NODE_ID_DOMAIN: &str = "svyaz-node-id-v1";

/// Readable prefix of every node id (`svyaz1` + 26 base32 characters).
const NODE_ID_PREFIX: &str = "svyaz1";

/// The node's signing identity.
pub struct NodeIdentity {
    signing: SigningKey,
    path: PathBuf,
}

impl std::fmt::Debug for NodeIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the seed; the public id is enough to identify a node.
        f.debug_struct("NodeIdentity")
            .field("node_id", &self.node_id())
            .field("path", &self.path)
            .finish()
    }
}

impl NodeIdentity {
    /// Load the persisted key or create a fresh one. The parent directory must
    /// already exist (the data dir is created before this call).
    pub fn load_or_create(data_dir: &Path) -> std::io::Result<Self> {
        let path = data_dir.join(NODE_KEY_FILE);
        if let Some(key) = read_key(&path)? {
            return Ok(Self { signing: key, path });
        }
        let signing = security::generate_signing_key();
        match write_seed(&path, signing.as_bytes()) {
            Ok(()) => Ok(Self { signing, path }),
            // A parallel process (or a `--print-setup` racing the service) won
            // the create: its key is the node's key.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let key = read_key(&path)?.ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "{} exists but does not contain a 32-byte Ed25519 seed",
                            path.display()
                        ),
                    )
                })?;
                Ok(Self { signing: key, path })
            }
            Err(error) => Err(error),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    /// Standard base64 of the raw 32-byte public key (wire format).
    pub fn public_key_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.public_key())
    }

    /// Stable public identifier, see [`node_id_for_public_key`].
    pub fn node_id(&self) -> String {
        node_id_for_public_key(&self.public_key())
    }

    /// Short fingerprint for the UI (`A1B2-C3D4`).
    pub fn fingerprint(&self) -> String {
        fingerprint_for_public_key(&self.public_key())
    }

    /// Base64 Ed25519 signature over exactly `payload`.
    pub fn sign(&self, payload: &str) -> String {
        let signature = self.signing.sign(payload.as_bytes());
        base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
    }

    /// Sign a canonical binary protocol payload without text conversion.
    pub fn sign_bytes(&self, payload: &[u8]) -> String {
        let signature = self.signing.sign(payload);
        base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
    }

    /// Ed25519 signature over `payload`, base64url without padding. This is the
    /// wire format of the `X-Svyaz-Signature` header of the S2S protocol.
    pub fn sign_url_safe(&self, payload: &str) -> String {
        let signature = self.signing.sign(payload.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature.to_bytes())
    }

    /// Fill `signature` so a client can verify the whole `/api/node/info` body.
    pub fn sign_info(&self, info: &mut NodeInfoResponse) {
        info.signature = self.sign(&info.signing_payload());
    }
}

fn read_key(path: &Path) -> std::io::Result<Option<SigningKey>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let bytes = hex::decode(raw)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} must contain a 64-character hex Ed25519 seed",
                    path.display()
                ),
            )
        })?;
    Ok(Some(SigningKey::from_bytes(&bytes)))
}

fn write_seed(path: &Path, seed: &[u8; 32]) -> std::io::Result<()> {
    let mut encoded = hex::encode(seed).into_bytes();
    encoded.push(b'\n');
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        // `create_new` keeps a concurrent start from silently repointing the
        // node at another identity; 0600 keeps the seed out of other accounts.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(&encoded)?;
    file.sync_all()
}

/// `svyaz1` + lowercase base32 of `blake3("svyaz-node-id-v1" ‖ public_key)[..16]`.
///
/// 32 characters in total, URL safe, deterministic and independent of the
/// host name, so a node keeps its id after moving to another VPS.
pub fn node_id_for_public_key(public_key: &[u8; 32]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(NODE_ID_DOMAIN.as_bytes());
    hasher.update(public_key);
    let digest = hasher.finalize();
    let encoded = security::base32_encode(&digest.as_bytes()[..16]).to_ascii_lowercase();
    format!("{NODE_ID_PREFIX}{encoded}")
}

/// `A1B2-C3D4`: the first four bytes of the same commitment, uppercase.
pub fn fingerprint_for_public_key(public_key: &[u8; 32]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(NODE_ID_DOMAIN.as_bytes());
    hasher.update(public_key);
    let digest = hasher.finalize();
    let hex = hex::encode_upper(&digest.as_bytes()[..4]);
    format!("{}-{}", &hex[..4], &hex[4..])
}

/// Verify a `/api/node/info` signature. Returns `false` for any malformed input
/// instead of panicking, so a client (and the tests) can call it on raw bytes.
pub fn verify_signature(public_key_b64: &str, payload: &str, signature_b64: &str) -> bool {
    let Ok(key_bytes) = base64::engine::general_purpose::STANDARD.decode(public_key_b64.trim())
    else {
        return false;
    };
    let Ok(key_bytes) = <[u8; 32]>::try_from(key_bytes.as_slice()) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key_bytes) else {
        return false;
    };
    let Ok(signature) = base64::engine::general_purpose::STANDARD.decode(signature_b64.trim())
    else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(&signature) else {
        return false;
    };
    key.verify_strict(payload.as_bytes(), &signature).is_ok()
}

/// Verify an S2S request signature (base64url, no padding).
pub fn verify_url_safe_signature(
    public_key_b64: &str,
    payload: &str,
    signature_b64url: &str,
) -> bool {
    let Ok(key_bytes) = base64::engine::general_purpose::STANDARD.decode(public_key_b64.trim())
    else {
        return false;
    };
    let Ok(key_bytes) = <[u8; 32]>::try_from(key_bytes.as_slice()) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key_bytes) else {
        return false;
    };
    let Ok(signature) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(signature_b64url)
    else {
        return false;
    };
    let Ok(signature) = Signature::from_slice(&signature) else {
        return false;
    };
    key.verify_strict(payload.as_bytes(), &signature).is_ok()
}

/// How many QR modules of white border surround the symbol. Two modules scan
/// reliably from a terminal without wasting half a screen.
pub const QR_TERMINAL_BORDER: usize = 2;

/// Render a QR code as Unicode half blocks (`█ ▀ ▄`), one terminal line per two
/// module rows. `None` when the payload does not fit in a QR symbol.
///
/// The output is plain text (no ANSI): the caller decides about colours.
pub fn render_qr_terminal(data: &str) -> Option<String> {
    let code = qrcode::QrCode::new(data.as_bytes()).ok()?;
    let width = code.width();
    let modules = code.to_colors();
    let border = QR_TERMINAL_BORDER;
    let size = width + border * 2;
    let dark = |x: usize, y: usize| -> bool {
        if x < border || y < border {
            return false;
        }
        let (mx, my) = (x - border, y - border);
        if mx >= width || my >= width {
            return false;
        }
        modules[my * width + mx] == qrcode::Color::Dark
    };
    // Rows are consumed two at a time; an odd module count gets one blank row.
    let rows = size + (size % 2);
    let mut out = String::with_capacity(rows / 2 * (size + 1));
    for row in (0..rows).step_by(2) {
        // One column of margin on both sides keeps the quiet zone intact even
        // when the terminal background is not the same colour as the blocks.
        out.push(' ');
        for x in 0..size {
            let top = dark(x, row);
            let bottom = dark(x, row + 1);
            out.push(match (top, bottom) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push_str(" \n");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use messeger_shared::{NodeCapabilities, FEDERATION_MODE_OFF, REGISTRATION_MODE_INVITE_ONLY};

    fn info(node: &NodeIdentity) -> NodeInfoResponse {
        NodeInfoResponse {
            node_id: node.node_id(),
            public_key: node.public_key_b64(),
            fingerprint: node.fingerprint(),
            node_name: "Узел Связь".to_string(),
            version: "0.0.0-test".to_string(),
            registration_mode: REGISTRATION_MODE_INVITE_ONLY.to_string(),
            federation_mode: FEDERATION_MODE_OFF.to_string(),
            capabilities: NodeCapabilities {
                sfu: true,
                turn: false,
                quic: true,
                announcements: true,
            },
            setup_required: true,
            timestamp: 1_700_000_000_000,
            signature: String::new(),
        }
    }

    #[test]
    fn identity_is_persisted_and_node_id_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let first = NodeIdentity::load_or_create(dir.path()).unwrap();
        let id = first.node_id();
        assert_eq!(id.len(), 32, "svyaz1 + 26 base32 chars");
        assert!(id.starts_with("svyaz1"));
        assert!(id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        assert_eq!(first.fingerprint().len(), 9, "A1B2-C3D4");

        // A restart on the same data dir reuses the key byte for byte.
        let second = NodeIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(second.node_id(), id);
        assert_eq!(second.public_key(), first.public_key());
        assert!(dir.path().join(NODE_KEY_FILE).exists());

        // A different data dir is a different node.
        let other_dir = tempfile::tempdir().unwrap();
        let other = NodeIdentity::load_or_create(other_dir.path()).unwrap();
        assert_ne!(other.node_id(), id);
    }

    #[test]
    fn node_id_is_a_commitment_to_the_public_key() {
        let key = [7u8; 32];
        assert_eq!(node_id_for_public_key(&key), node_id_for_public_key(&key));
        assert_ne!(
            node_id_for_public_key(&key),
            node_id_for_public_key(&[8u8; 32])
        );
    }

    #[test]
    fn signature_covers_the_whole_node_info() {
        let dir = tempfile::tempdir().unwrap();
        let node = NodeIdentity::load_or_create(dir.path()).unwrap();
        let mut payload = info(&node);
        node.sign_info(&mut payload);
        assert!(verify_signature(
            &payload.public_key,
            &payload.signing_payload(),
            &payload.signature
        ));

        // Any change to a signed field invalidates the signature.
        let mut tampered = payload.clone();
        tampered.node_name = "Подменённый узел".to_string();
        assert!(!verify_signature(
            &tampered.public_key,
            &tampered.signing_payload(),
            &tampered.signature
        ));
        // A foreign key cannot vouch for this answer either.
        let foreign = NodeIdentity::load_or_create(tempfile::tempdir().unwrap().path()).unwrap();
        assert!(!verify_signature(
            &foreign.public_key_b64(),
            &payload.signing_payload(),
            &payload.signature
        ));
        // Garbage never panics.
        assert!(!verify_signature("not-base64", "payload", "***"));
    }

    #[test]
    fn qr_renders_the_setup_link() {
        let link = concat!(
            "svyaz-node://setup?url=http%3A%2F%2F192.0.2.10%3A8443",
            "&node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token=0123456789abcdef"
        );
        let rendered = render_qr_terminal(link).expect("qr renders");
        let lines: Vec<&str> = rendered.lines().collect();
        assert!(lines.len() > 10, "a real symbol, not a stub");
        let width = lines[0].chars().count();
        assert!(width > 10);
        assert!(
            lines.iter().all(|line| line.chars().count() == width),
            "every row has the same width"
        );
        assert!(
            rendered.contains('█') || rendered.contains('▀') || rendered.contains('▄'),
            "half blocks are used"
        );
        // Oversized payloads are reported, never a panic.
        assert!(render_qr_terminal(&"x".repeat(9_000)).is_none());
    }
}
