//! E2E primitives are shared with the browser build (`messeger-crypto`). This
//! module only adds the SQLite persistence of the active profile identity.

pub use messeger_crypto::*;

use crate::db::{ClientDb, ClientDbError, ClientDbResult};
use zeroize::Zeroizing;

const SETTING_SECRET: &str = "identity_secret";
const SETTING_PUBLIC: &str = "identity_public";
const SETTING_ROOT_SECRET: &str = "identity_root_secret";
const SETTING_ROOT_PUBLIC: &str = "identity_root_public";

fn load_pair<T>(
    db: &ClientDb,
    secret: &str,
    public: &str,
    parse: impl FnOnce(&str) -> Result<T, CryptoError>,
    derive: impl FnOnce(&T) -> String,
) -> ClientDbResult<Option<T>> {
    let cached = db.get_setting(public)?;
    let Some(raw) = db.get_setting(secret)?.map(Zeroizing::new) else {
        return if cached.is_none() {
            Ok(None)
        } else {
            Err(ClientDbError::Invalid(
                crate::i18n::text("Отсутствует приватный ключ", "Private key is missing").into(),
            ))
        };
    };
    let pair = parse(&raw).map_err(|_| {
        ClientDbError::Invalid(
            crate::i18n::text("Повреждён приватный ключ", "Private key is corrupted").into(),
        )
    })?;
    let derived = derive(&pair);
    if cached.as_ref() != Some(&derived) {
        db.set_setting(public, &derived)?;
    }
    Ok(Some(pair))
}

pub fn load_or_create_identity(db: &ClientDb) -> ClientDbResult<IdentityKeys> {
    if let Some(pair) = load_identity(db)? {
        return Ok(pair);
    }
    let identity = IdentityKeys::generate();
    persist_identity(db, &identity)?;
    Ok(identity)
}

pub(crate) fn load_identity(db: &ClientDb) -> ClientDbResult<Option<IdentityKeys>> {
    load_pair(
        db,
        SETTING_SECRET,
        SETTING_PUBLIC,
        IdentityKeys::from_secret_b64,
        IdentityKeys::public_b64,
    )
}

pub fn persist_identity(db: &ClientDb, identity: &IdentityKeys) -> ClientDbResult<()> {
    persist_device(db, identity, None)
}

pub(crate) fn persist_device(
    db: &ClientDb,
    identity: &IdentityKeys,
    device_id: Option<&str>,
) -> ClientDbResult<()> {
    let secret = Zeroizing::new(identity.secret_b64());
    db.set_key_pair(
        (SETTING_SECRET, &secret),
        (SETTING_PUBLIC, &identity.public_b64()),
        device_id,
    )
}

pub fn load_or_create_identity_root(db: &ClientDb) -> ClientDbResult<IdentityRootKey> {
    if let Some(root) = load_pair(
        db,
        SETTING_ROOT_SECRET,
        SETTING_ROOT_PUBLIC,
        IdentityRootKey::from_secret_b64,
        IdentityRootKey::public_b64,
    )? {
        return Ok(root);
    }
    let root = IdentityRootKey::generate();
    persist_identity_root(db, &root)?;
    Ok(root)
}

pub fn persist_identity_root(db: &ClientDb, root: &IdentityRootKey) -> ClientDbResult<()> {
    let secret = Zeroizing::new(root.secret_b64());
    db.set_key_pair(
        (SETTING_ROOT_SECRET, &secret),
        (SETTING_ROOT_PUBLIC, &root.public_b64()),
        None,
    )
}
