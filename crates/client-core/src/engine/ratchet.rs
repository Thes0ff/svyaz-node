use crate::db::ClientDb as Db;
use messeger_shared::ratchet::DeviceAddress;
use anyhow::Result;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sealed_state_survives_reopen_and_rollback() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("local.sqlite");
        let db = Db::open(&path)?;
        let addr = DeviceAddress { node_id:"n".into(), identity_id:"u".into(), device_id:"d".into(), generation:1 };
        let vault = Vault::unlock(&db,"profile",addr.clone(),b"local passphrase")?;
        vault.write(&db, |s| s.put("test","id",&123u64))?;
        assert!(vault.write(&db, |s| -> Result<()> {
            s.put("test","id",&456u64)?;
            anyhow::bail!("interrupted")
        }).is_err());
        drop(db);
        let db = Db::open(&path)?;
        assert!(Vault::unlock(&db,"profile",addr.clone(),b"wrong").is_err());
        let reopened = Vault::unlock(&db,"profile",addr,b"local passphrase")?;
        assert!(vault.write(&db, |_| Ok(())).is_err());
        assert_eq!(reopened.write(&db, |s| s.get::<u64>("test","id"))?,Some(123));
        Ok(())
    }
}
