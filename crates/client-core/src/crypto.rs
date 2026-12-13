//! E2E primitives are shared with the browser build (`messeger-crypto`). This
//! module only adds the SQLite persistence of the active profile identity.

pub use messeger_crypto::*;

use crate::db::ClientDb;
use zeroize::Zeroize;

const SETTING_SECRET: &str = "identity_secret";
const SETTING_PUBLIC: &str = "identity_public";

/// Load the identity from local SQLite, generating and persisting it on the
/// first run of a profile.
pub fn load_or_create_identity(db: &ClientDb) -> Result<IdentityKeys, crate::db::ClientDbError> {
    if let (Some(mut secret), Some(public)) = (
        db.get_setting(SETTING_SECRET)?,
        db.get_setting(SETTING_PUBLIC)?,
    ) {
        if !secret.trim().is_empty() && !public.trim().is_empty() {
            let parsed = IdentityKeys::from_secret_b64(&secret);
            secret.zeroize();
            if let Ok(identity) = parsed {
                if identity.public_b64().trim() == public.trim() {
                    return Ok(identity);
                }
            }
        } else {
            secret.zeroize();
        }
    }
    let identity = IdentityKeys::generate();
    persist_identity(db, &identity)?;
    Ok(identity)
}

/// Persist this identity as the profile's active key.
pub fn persist_identity(
    db: &ClientDb,
    identity: &IdentityKeys,
) -> Result<(), crate::db::ClientDbError> {
    let mut secret = identity.secret_b64();
    let stored = db.set_setting(SETTING_SECRET, &secret);
    secret.zeroize();
    stored?;
    db.set_setting(SETTING_PUBLIC, &identity.public_b64())?;
    Ok(())
}
