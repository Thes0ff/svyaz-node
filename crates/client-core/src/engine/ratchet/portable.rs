use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use messeger_shared::ratchet::PortableTrust;

pub(super) fn claim_generation(
    tx: &Connection,
    address: &DeviceAddress,
    scope: &str,
) -> Result<()> {
    let changed=tx.execute("INSERT INTO crypto_generation(device,minimum,scope) VALUES(?,?,?) ON CONFLICT(device) DO UPDATE SET minimum=excluded.minimum,scope=excluded.scope WHERE excluded.minimum>minimum OR (excluded.minimum=minimum AND (scope IS NULL OR scope=excluded.scope))",params![address.device_id,address.generation as i64,scope])?;
    ensure!(
        changed == 1,
        crate::i18n::text(
            "Поколение E2EE устарело: создайте и подтвердите новое устройство",
            "E2EE generation is outdated: create and verify a new device"
        )
    );
    tx.execute(
        "UPDATE crypto_vault SET fence='' WHERE scope<>? AND fence<>''",
        [scope],
    )?;
    Ok(())
}

impl Db {
    pub(crate) fn ratchet_snapshot(&self, device: &str) -> Result<Option<PortableTrust>> {
        let active = self
            .ratchet
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade();
        let pins = match active {
            Some(v) => directory::load_pins(&v, self)?,
            None => directory::DirectoryPins::default(),
        };
        let conn = self.conn();
        let generation: i64 = conn.query_row(
            "SELECT COALESCE(MAX(minimum),0) FROM crypto_generation WHERE device=?",
            [device],
            |r| r.get(0),
        )?;
        let mut stmt =
            conn.prepare("SELECT chat,epoch,hash,cutover FROM crypto_floor ORDER BY chat")?;
        let boundaries = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get(2)?,
                    r.get::<_, i64>(3)? as u64,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if generation == 0 && boundaries.is_empty() {
            return Ok(None);
        }
        Ok(Some(PortableTrust {
            version: 1,
            device_generation: generation as u64,
            devices: pins
                .devices
                .into_values()
                .map(|p| (p.root_public_key, p.certificate))
                .collect(),
            revoked: pins.revoked,
            boundaries,
        }))
    }
    pub(crate) fn retire_ratchet(&self, device: &str, trust: Option<&PortableTrust>) -> Result<()> {
        self.exclusive(|tx|{
            tx.execute("UPDATE crypto_vault SET fence=''",[])?;
            tx.execute("UPDATE crypto_generation SET minimum=minimum+1,scope=NULL WHERE device=? AND scope IS NOT NULL",[device])?;
            if let Some(t)=trust {
                ensure!(t.version==1 && t.device_generation<i64::MAX as u64,"invalid trust snapshot");
                tx.execute("INSERT INTO crypto_generation(device,minimum) VALUES(?,?) ON CONFLICT(device) DO UPDATE SET minimum=MAX(minimum,excluded.minimum),scope=NULL",params![device,t.device_generation as i64+1])?;
                for (chat,epoch,hash,cursor) in &t.boundaries {
                    ensure!(!chat.is_empty() && *epoch>0 && *epoch<=i64::MAX as u64 && *cursor<=i64::MAX as u64 && URL_SAFE_NO_PAD.decode(hash)?.len()==32,"invalid boundary");
                    let updated=tx.execute("INSERT INTO crypto_floor VALUES(?,?,?,?) ON CONFLICT(chat) DO UPDATE SET epoch=excluded.epoch,hash=excluded.hash,cutover=excluded.cutover WHERE (epoch<excluded.epoch AND cutover<=excluded.cutover) OR (epoch=excluded.epoch AND hash=excluded.hash AND cutover=excluded.cutover)",params![chat,*epoch as i64,hash,*cursor as i64])?;
                    ensure!(updated==1,"{}",crate::i18n::text("Конфликт границы E2EE при восстановлении", "E2EE boundary conflict during recovery"));
                }
            }
            Ok(())
        })
    }
}

impl Vault {
    /// Call after the user has unlocked the new generation and verified the
    /// imported identity. Only public, root-signed device bindings are portable.
    pub fn import_trust(&self, db: &Db, trust: &PortableTrust) -> Result<()> {
        ensure!(trust.version == 1, "unknown trust version");
        self.write(db, |s| {
            let mut pins = s.pins()?;
            for a in &trust.revoked {
                ensure!(a.valid(), "invalid revocation");
                if !pins.revoked.contains(a) {
                    pins.revoked.push(a.clone());
                }
            }
            for (root, c) in &trust.devices {
                if c.expires_at <= now()
                    || pins.revoked.contains(&c.address)
                    || c.address.device_id == self.address.device_id
                {
                    continue;
                }
                directory::inspect_certificate(
                    &pins,
                    root,
                    &KeyBundle {
                        cert: c.clone(),
                        keys: vec![],
                    },
                    now(),
                )?;
                pins.roots
                    .insert(c.address.identity_id.clone(), root.clone());
                pins.devices.insert(
                    directory::device_key(&c.address),
                    directory::DevicePin {
                        root_public_key: root.clone(),
                        generation: c.address.generation,
                        certificate: c.clone(),
                    },
                );
            }
            s.put("directory", "tofu", &pins)
        })
    }
}
