//! Signed device directory, TOFU pins, and OTK publication/claim helpers.
//!
//! The directory is deliberately fail-closed: a certificate is not trusted
//! until its identity root has been pinned (or matches an existing pin), and a
//! capability document is useful only after signature and freshness checks.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Context, Result};
use messeger_shared::ratchet::{
    ClaimRequest, DeviceAddress, DeviceCertificate, E2eeCapabilities, KeyBundle, SignedPreKey,
};
use serde::{Deserialize, Serialize};
use vodozemac::olm::{Account, AccountPickle};

use crate::db::ClientDb;
use crate::http::Client as HttpClient;

use super::Vault;

const ACCOUNT_KIND: &str = "account";
const ACCOUNT_ID: &str = "self";
const PINS_KIND: &str = "directory";
const PINS_ID: &str = "tofu";
const PENDING_KIND: &str = "directory";
const PENDING_ID: &str = "publication";
const LOCAL_CERT_ID: &str = "local-certificate";
const POOL_PATH: &str = "/api/e2ee/pool";
const CERT_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const OTK_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// A durable TOFU decision for an identity root and the most recent accepted
/// generation of each device. A changed root is always an error; migration
/// certificates must be verified by the identity-migration flow before a pin
/// can be replaced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryPins {
    pub roots: BTreeMap<String, String>,
    pub devices: BTreeMap<String, DevicePin>,
    #[serde(default)]
    pub revoked: Vec<DeviceAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevicePin {
    pub root_public_key: String,
    pub generation: u64,
    pub certificate: DeviceCertificate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingPublication {
    cert: DeviceCertificate,
    otk_expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    FirstUse {
        root_public_key: String,
        fingerprint: String,
    },
    Existing,
}

/// Load the `account/self` pickle from the already-unlocked Vault.
pub fn load_account(vault: &Vault, db: &ClientDb) -> Result<Account> {
    vault.write(db, |state| {
        let pickle = state
            .get::<AccountPickle>(ACCOUNT_KIND, ACCOUNT_ID)?
            .ok_or_else(|| {
                anyhow!(
                    "{}",
                    crate::i18n::text(
                        "аккаунт Ratchet не инициализирован",
                        "Ratchet account is not initialized"
                    )
                )
            })?;
        Ok(Account::from_pickle(pickle))
    })
}

/// Create and persist the local Olm account once. Subsequent calls leave the
/// existing pickle byte-for-byte untouched.
pub fn initialize_account(vault: &Vault, db: &ClientDb) -> Result<bool> {
    vault.write(db, |state| {
        if state
            .get::<AccountPickle>(ACCOUNT_KIND, ACCOUNT_ID)?
            .is_some()
        {
            return Ok(false);
        }
        let account = Account::new();
        state.put(ACCOUNT_KIND, ACCOUNT_ID, &account.pickle())?;
        Ok(true)
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PoolStatus {
    available: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishAck {
    stored: bool,
    key_count: usize,
    public_keys: Vec<String>,
}

/// Fetch the server's currently available OTK count. The count is only a
/// replenishment hint; the server remains authoritative at PUT/claim time.
pub async fn available_one_time_keys(
    http: &HttpClient,
    base_url: &str,
    token: &str,
) -> Result<usize> {
    let response = http
        .get(endpoint(base_url, POOL_PATH))
        .bearer_auth(token)
        .send()
        .await?;
    let response: PoolStatus = require_success(response).await?;
    Ok(response.available)
}

/// Verify an identity-root-signed node capability document.
pub fn verify_capabilities(
    public_key: &str,
    node_id: &str,
    capabilities: &E2eeCapabilities,
    now_ms: u64,
) -> Result<()> {
    if !messeger_crypto::ratchet::verify_capabilities(public_key, node_id, capabilities, now_ms) {
        bail!(
            "{}",
            crate::i18n::text(
                "возможности E2EE неверны, устарели или не совпадают",
                "Invalid, stale, or mismatched E2EE capabilities"
            )
        );
    }
    Ok(())
}

/// Pin and verify a device certificate. For the first key seen for an
/// identity, the caller must explicitly accept/compare the returned fingerprint
/// before calling [`accept_first_use`].
pub fn inspect_certificate(
    pins: &DirectoryPins,
    root_public_key: &str,
    bundle: &KeyBundle,
    now_ms: u64,
) -> Result<TrustDecision> {
    messeger_crypto::ratchet::verify_bundle(root_public_key, bundle, now_ms).context(
        crate::i18n::text(
            "не удалось проверить сертификат устройства или подпись одноразового ключа",
            "Device certificate or one-time key signature verification failed",
        ),
    )?;
    let identity = &bundle.cert.address.identity_id;
    if let Some(pinned) = pins.roots.get(identity) {
        if pinned != root_public_key {
            bail!(
                "{}",
                crate::i18n::text(
                    "корневой ключ личности изменился без подтверждённого переноса",
                    "Identity root changed without a verified migration"
                )
            );
        }
    }
    let fingerprint = messeger_crypto::fingerprint(root_public_key);
    let key = device_key(&bundle.cert.address);
    if pins
        .revoked
        .iter()
        .any(|address| address == &bundle.cert.address)
    {
        bail!(
            "{}",
            crate::i18n::text(
                "поколение устройства отозвано",
                "Device generation has been revoked"
            )
        );
    }
    if let Some(existing) = pins.devices.get(&key) {
        if existing.root_public_key != root_public_key {
            bail!(
                "{}",
                crate::i18n::text(
                    "корневой ключ устройства изменился без подтверждённого переноса",
                    "Device identity root changed without verified migration"
                )
            );
        }
        if bundle.cert.address.generation < existing.generation {
            bail!(
                "{}",
                crate::i18n::text(
                    "обнаружен откат поколения устройства",
                    "Device generation rollback detected"
                )
            );
        }
        if bundle.cert.address.generation == existing.generation
            && bundle.cert != existing.certificate
        {
            bail!(
                "{}",
                crate::i18n::text(
                    "сертификат устройства изменился в закреплённом поколении",
                    "Device certificate changed within a pinned generation"
                )
            );
        }
        Ok(TrustDecision::Existing)
    } else {
        Ok(TrustDecision::FirstUse {
            root_public_key: root_public_key.to_owned(),
            fingerprint,
        })
    }
}

/// Complete an explicit first-use decision and persist the validated root and
/// certificate. `expected_fingerprint` should come from the user's comparison
/// or authenticated QR flow, not from the untrusted response itself.
pub fn accept_first_use(
    vault: &Vault,
    db: &ClientDb,
    root_public_key: &str,
    bundle: &KeyBundle,
    expected_fingerprint: &str,
    now_ms: u64,
) -> Result<()> {
    let fingerprint = messeger_crypto::fingerprint(root_public_key);
    if !constant_time_eq(fingerprint.as_bytes(), expected_fingerprint.as_bytes()) {
        bail!(
            "{}",
            crate::i18n::text(
                "отпечаток TOFU не совпадает с подтверждённым",
                "TOFU fingerprint does not match the confirmed fingerprint"
            )
        );
    }
    messeger_crypto::ratchet::verify_bundle(root_public_key, bundle, now_ms)?;
    vault.write(db, |state| {
        let mut pins = state
            .get::<DirectoryPins>(PINS_KIND, PINS_ID)?
            .unwrap_or_default();
        let identity = bundle.cert.address.identity_id.clone();
        if let Some(existing) = pins.roots.get(&identity) {
            if existing != root_public_key {
                anyhow::bail!(
                    "{}",
                    crate::i18n::text(
                        "корневой ключ личности изменился без подтверждённого переноса",
                        "Identity root changed without a verified migration"
                    )
                );
            }
        }
        let key = device_key(&bundle.cert.address);
        if pins.revoked.contains(&bundle.cert.address) {
            anyhow::bail!(
                "{}",
                crate::i18n::text(
                    "поколение устройства отозвано",
                    "Device generation has been revoked"
                )
            );
        }
        if let Some(old) = pins.devices.get(&key) {
            if old.root_public_key != root_public_key
                || bundle.cert.address.generation < old.generation
                || (bundle.cert.address.generation == old.generation
                    && bundle.cert != old.certificate)
            {
                anyhow::bail!(
                    "{}",
                    crate::i18n::text(
                        "конфликт закрепления устройства или откат поколения",
                        "Device pin conflict or generation rollback"
                    )
                );
            }
        }
        pins.roots.insert(identity, root_public_key.to_owned());
        pins.devices.insert(
            key,
            DevicePin {
                root_public_key: root_public_key.to_owned(),
                generation: bundle.cert.address.generation,
                certificate: bundle.cert.clone(),
            },
        );
        state.put(PINS_KIND, PINS_ID, &pins)
    })
}

/// Persist a locally confirmed revocation and refuse future bundles for that
/// exact generation. A later generation is a new device identity and must be
/// TOFUed.
pub fn revoke_device(vault: &Vault, db: &ClientDb, address: DeviceAddress) -> Result<()> {
    if !address.valid() {
        bail!(
            "{}",
            crate::i18n::text("некорректный адрес устройства", "Invalid device address")
        );
    }
    vault.write(db, |state| {
        let mut pins = state
            .get::<DirectoryPins>(PINS_KIND, PINS_ID)?
            .unwrap_or_default();
        if !pins.revoked.contains(&address) {
            pins.revoked.push(address.clone());
        }
        pins.devices.remove(&device_key(&address));
        state.put(PINS_KIND, PINS_ID, &pins)
    })
}

pub fn load_pins(vault: &Vault, db: &ClientDb) -> Result<DirectoryPins> {
    vault.write(db, |state| {
        Ok(state.get(PINS_KIND, PINS_ID)?.unwrap_or_default())
    })
}

/// GET and verify `/api/e2ee/capabilities` against the pinned node signing key.
pub async fn fetch_capabilities(
    http: &HttpClient,
    base_url: &str,
    node_id: &str,
    node_public_key: &str,
) -> Result<E2eeCapabilities> {
    let response = http
        .get(endpoint(base_url, "/api/e2ee/capabilities"))
        .send()
        .await?;
    let capabilities: E2eeCapabilities = require_success(response).await?;
    verify_capabilities(node_public_key, node_id, &capabilities, super::now())?;
    Ok(capabilities)
}

/// Fetch only the public certificate (server catalog responses never expose
/// OTKs), then verify the root → device chain and TOFU pin.
pub async fn fetch_certificate(
    http: &HttpClient,
    base_url: &str,
    token: &str,
    root_public_key: &str,
    address: &DeviceAddress,
    pins: &DirectoryPins,
    now_ms: u64,
) -> Result<(KeyBundle, TrustDecision)> {
    let path = format!(
        "/api/e2ee/bundle/{}/{}/{}",
        encode_component(&address.identity_id),
        encode_component(&address.device_id),
        address.generation
    );
    let response = http
        .get(endpoint(base_url, &path))
        .bearer_auth(token)
        .send()
        .await?;
    let bundle: KeyBundle = require_success(response).await?;
    if bundle.cert.address != *address {
        bail!(
            "{}",
            crate::i18n::text(
                "сервер вернул сертификат для другого адреса устройства",
                "Server returned a certificate for a different device address"
            )
        );
    }
    let trust = inspect_certificate(pins, root_public_key, &bundle, now_ms)?;
    Ok((bundle, trust))
}

/// Claim one OTK. A claim request ID is stable across retries; callers should
/// persist it until success so the server returns the same claimed key.
pub async fn claim_one_time_key(
    http: &HttpClient,
    base_url: &str,
    token: &str,
    root_public_key: &str,
    pinned_certificate: DeviceCertificate,
    request_id: &str,
    chat_id: &str,
) -> Result<SignedPreKey> {
    if request_id.is_empty() || request_id.len() > 128 {
        bail!(
            "{}",
            crate::i18n::text(
                "некорректный ID запроса одноразового ключа",
                "Invalid one-time-key claim request ID"
            )
        );
    }
    let response = http
        .post(endpoint(base_url, "/api/e2ee/claim"))
        .query(&[("chat_id", chat_id)])
        .bearer_auth(token)
        .json(&ClaimRequest {
            target: pinned_certificate.address.clone(),
            request_id: request_id.to_owned(),
        })
        .send()
        .await?;
    let claimed: SignedPreKey = require_success(response).await?;
    let bundle = KeyBundle {
        cert: pinned_certificate,
        keys: vec![claimed.clone()],
    };
    messeger_crypto::ratchet::verify_bundle(root_public_key, &bundle, super::now()).context(
        crate::i18n::text(
            "не удалось проверить подпись полученного одноразового ключа",
            "Claimed one-time-key signature verification failed",
        ),
    )?;
    Ok(claimed)
}

/// Persist the Account pickle and exact unpublished batch atomically before
/// issuing PUT. After a successful server response, acknowledge only the exact
/// full list returned by the server, then persist the updated account.
pub async fn publish_account(
    vault: &Vault,
    db: &ClientDb,
    http: &HttpClient,
    base_url: &str,
    token: &str,
    root: &messeger_crypto::IdentityRootKey,
    now_ms: u64,
) -> Result<bool> {
    let address = vault.address().clone();
    let server_available_otks = available_one_time_keys(http, base_url, token).await?;
    let staged = vault.write(db, |state| {
        anyhow::ensure!(
            &address == state.address && address.identity_id == root.identity_id(),
            "{}",
            crate::i18n::text("неверное устройство", "Wrong device")
        );
        // First account creation and first pickle write are in one Vault
        // transaction. Existing pickles are never replaced through an API.
        let mut account = match state.get::<AccountPickle>(ACCOUNT_KIND, ACCOUNT_ID)? {
            Some(pickle) => Account::from_pickle(pickle),
            None => Account::new(),
        };
        let local = state.get::<DeviceCertificate>(PENDING_KIND, LOCAL_CERT_ID)?;
        // A fresh generation must never count its predecessor's public keys.
        let server_available_otks = if local.is_some() {
            server_available_otks
        } else {
            0
        };
        let cert = match local {
            Some(cert) => {
                if cert.address != address {
                    anyhow::bail!(
                        "{}",
                        crate::i18n::text("поколение локального сертификата изменилось; требуется новый аккаунт Ratchet", "Local certificate generation changed; a new Ratchet account is required")
                    );
                }
                if cert.expires_at <= now_ms {
                    anyhow::bail!("{}", crate::i18n::text("срок локального сертификата истёк; требуется новое поколение устройства", "Local certificate expired; a new device generation is required"));
                }
                cert
            }
            None => {
                let cert = messeger_crypto::ratchet::certify(
                    &account,
                    root,
                    address.clone(),
                    now_ms.saturating_add(CERT_TTL_MS),
                )?;
                state.put(PENDING_KIND, LOCAL_CERT_ID, &cert)?;
                cert
            }
        };
        let pending = state.get::<PendingPublication>(PENDING_KIND, PENDING_ID)?;
        if pending.is_none()
            && server_available_otks >= 50.min(account.max_number_of_one_time_keys()).div_ceil(2)
        {
            return Ok(None);
        }
        let pending = match pending {
            Some(pending) if pending.cert == cert => pending,
            Some(_) => anyhow::bail!("{}", crate::i18n::text("ожидающая партия одноразовых ключей относится к другому сертификату устройства", "Pending one-time-key batch belongs to another device certificate")),
            _ => {
                let pending = PendingPublication {
                    cert: cert.clone(),
                    otk_expires_at: now_ms.saturating_add(OTK_TTL_MS).min(cert.expires_at),
                };
                state.put(PENDING_KIND, PENDING_ID, &pending)?;
                pending
            }
        };
        if pending.otk_expires_at <= now_ms {
            anyhow::bail!("{}", crate::i18n::text("срок ожидающей партии одноразовых ключей истёк; требуется новое поколение устройства", "Pending one-time-key batch expired; a new device generation is required"));
        }
        let bundle = messeger_crypto::ratchet::publication(
            &mut account,
            &pending.cert,
            server_available_otks,
            pending.otk_expires_at,
        )?;
        let batch = messeger_crypto::ratchet::begin_one_time_key_batch(&account);
        state.put(ACCOUNT_KIND, ACCOUNT_ID, &account.pickle())?;
        if batch.is_none() {
            state.remove(PENDING_KIND, PENDING_ID)?;
        }
        Ok(batch.map(|batch| (bundle, batch)))
    })?;
    let Some((bundle, batch)) = staged else {
        return Ok(false);
    };
    let response = http
        .put(endpoint(base_url, "/api/e2ee/bundle"))
        .bearer_auth(token)
        .json(&bundle)
        .send()
        .await?;
    let ack: PublishAck = require_success(response).await?;
    if !ack.stored {
        bail!(
            "{}",
            crate::i18n::text(
                "сервер не подтвердил публикацию одноразовых ключей",
                "Server did not acknowledge one-time-key publication"
            )
        );
    }
    if ack.key_count != ack.public_keys.len() {
        bail!("{}", crate::i18n::text("число подтверждённых сервером одноразовых ключей не совпадает со списком public_keys", "Server one-time-key acknowledgement count does not match its public_keys list"));
    }
    let updated = vault.write(db, |state| {
        let pickle = state
            .get::<AccountPickle>(ACCOUNT_KIND, ACCOUNT_ID)?
            .ok_or_else(|| {
                anyhow!(
                    "{}",
                    crate::i18n::text(
                        "аккаунт Ratchet исчез во время публикации",
                        "Ratchet account disappeared during publication"
                    )
                )
            })?;
        let mut account = Account::from_pickle(pickle);
        let ok = messeger_crypto::ratchet::acknowledge_one_time_key_batch(
            &mut account,
            &batch,
            &ack.public_keys,
        );
        if ok {
            state.put(ACCOUNT_KIND, ACCOUNT_ID, &account.pickle())?;
            state.remove(PENDING_KIND, PENDING_ID)?;
        }
        Ok(ok)
    })?;
    if !updated {
        bail!(
            "{}",
            crate::i18n::text(
                "пул одноразовых ключей изменился до подтверждения; ключи не опубликованы",
                "One-time-key pool changed before acknowledgement; keys remain unpublished"
            )
        );
    }
    Ok(true)
}

/// Common HTTP response helper, useful to consumers needing status/error-body
/// detail without silently accepting non-2xx JSON.
pub async fn require_success<T: serde::de::DeserializeOwned>(
    response: crate::http::Response,
) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        bail!("{}: {status}", crate::i18n::text("E2EE, HTTP", "E2EE HTTP"));
    }
    response.json().await.context(crate::i18n::text(
        "некорректный JSON ответа каталога",
        "Invalid directory response JSON",
    ))
}

fn endpoint(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(super) fn device_key(address: &DeviceAddress) -> String {
    format!(
        "{}/{}/{}",
        address.node_id, address.identity_id, address.device_id
    )
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_components_are_encoded_as_single_segments() {
        assert_eq!(encode_component("alice@example"), "alice%40example");
        assert_eq!(encode_component("a/b"), "a%2Fb");
    }

    #[test]
    fn fingerprint_comparison_checks_length_and_content() {
        assert!(constant_time_eq(b"same", b"same"));
        assert!(!constant_time_eq(b"same", b"diff"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }

    #[test]
    fn pool_and_put_ack_match_server_wire_shapes() -> Result<()> {
        let pool: PoolStatus = serde_json::from_str(r#"{"available":7}"#)?;
        assert_eq!(pool.available, 7);

        let ack: PublishAck =
            serde_json::from_str(r#"{"stored":true,"key_count":1,"public_keys":["key"]}"#)?;
        assert!(ack.stored);
        assert_eq!(ack.key_count, 1);
        assert_eq!(ack.public_keys, vec!["key".to_owned()]);
        assert!(serde_json::from_str::<PublishAck>(r#"{"stored":true,"key_count":1}"#).is_err());
        Ok(())
    }
}
