//! Offline cosmetics. Sign the literal ASCII prefix and encoded payload, including the dot.
use anyhow::{ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use messeger_shared::now_ms;
use serde::{Deserialize, Serialize};
use std::{env, fs, io::Write};
use zeroize::Zeroizing;

const PERK_SIGNING_PUBKEY_B64: &str = "Gv9SGXA63bxTTq76+t/RbhZxADdySOn/WQFI3+e/GLk=";
const PREFIX: &str = "svyaz-perk-1.";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    v: u8,
    id: String,
    tier: String,
    subject: Option<String>,
    issued_at: i64,
    expires_at: Option<i64>,
}

impl Payload {
    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.tier.as_str(), "spark" | "beacon" | "architect"),
            "need --tier spark|beacon|architect"
        );
        ensure!(
            self.v == 1 && self.issued_at > 0,
            "invalid perk version or timestamp"
        );
        for id in std::iter::once(&self.id).chain(&self.subject) {
            ensure!(
                !id.is_empty()
                    && id.len() <= 128
                    && !id.chars().any(|c| c.is_whitespace() || c.is_control()),
                "invalid perk id or subject"
            );
        }
        if let Some(end) = self.expires_at {
            ensure!(
                end > self.issued_at && end <= 9_007_199_254_740_991,
                "invalid perk expiry"
            );
        }
        Ok(())
    }
}

fn verify(token: &str, public: &str, account: &str, now: i64) -> Result<Payload> {
    ensure!(
        !public.trim().is_empty(),
        "PERK_SIGNING_PUBKEY_B64 is unset"
    );
    ensure!(token.len() <= 4096, "perk token too long");
    let (signed, sig) = token.rsplit_once('.').context("missing signature")?;
    let body = signed.strip_prefix(PREFIX).context("invalid perk prefix")?;
    let key = VerifyingKey::try_from(STANDARD.decode(public.trim())?.as_slice())?;
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(sig)?)?;
    key.verify_strict(signed.as_bytes(), &signature)?;
    let p: Payload = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body)?)?;
    p.validate()?;
    if let Some(subject) = &p.subject {
        ensure!(subject == account, "wrong perk account");
    }
    if let Some(end) = p.expires_at {
        ensure!(end > now, "expired perk");
    }
    Ok(p)
}

pub(crate) fn activate(token: &str, account: &str) -> Result<(String, Option<i64>), &'static str> {
    let public = match env::var("SVYAZ_PERK_PUBKEY_B64") {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => PERK_SIGNING_PUBKEY_B64.to_owned(),
        Err(_) => return Err("Некорректный SVYAZ_PERK_PUBKEY_B64"),
    };
    if public.trim().is_empty() {
        return Err("Не задан ключ проверки PERK_SIGNING_PUBKEY_B64");
    }
    let p = verify(token, &public, account, now_ms())
        .map_err(|_| "Токен недействителен, истёк или выдан другому аккаунту")?;
    Ok((p.tier, p.expires_at))
}

fn generate(path: &str) -> Result<String> {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).context("cannot create new perk key")?;
    let secret = Zeroizing::new(STANDARD.encode(key.as_bytes()));
    file.write_all(secret.as_bytes())?;
    file.sync_all()?;
    Ok(STANDARD.encode(key.verifying_key().as_bytes()))
}

fn issue(path: &str, payload: Payload) -> Result<String> {
    payload.validate()?;
    let secret = Zeroizing::new(fs::read_to_string(path)?);
    let mut bytes = Zeroizing::new([0u8; 32]);
    let len = STANDARD
        .decode_slice(secret.trim(), &mut *bytes)
        .context("invalid perk key")?;
    ensure!(len == 32, "invalid perk key length");
    let signed = format!(
        "{PREFIX}{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload)?)
    );
    let sig = SigningKey::from_bytes(&bytes).sign(signed.as_bytes());
    Ok(format!(
        "{signed}.{}",
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    ))
}

pub fn cli(mut args: impl Iterator<Item = String>) -> Result<Option<String>> {
    let cmd = args.next();
    match cmd.as_deref() {
        Some("perk-keygen") => {
            ensure!(args.next().as_deref() == Some("--out"), "need --out PATH");
            let path = args.next().context("missing output path")?;
            ensure!(args.next().is_none(), "unexpected perk-keygen arguments");
            return generate(&path).map(Some);
        }
        Some("perk-issue") => (),
        _ => return Ok(None),
    }
    let mut options = std::collections::BTreeMap::new();
    while let Some(flag) = args.next() {
        let value = args.next().context("missing perk option value")?;
        ensure!(
            !value.starts_with("--") && options.insert(flag, value).is_none(),
            "missing or duplicate perk option"
        );
    }
    let path = options.remove("--key").context("need --key PATH")?;
    let tier = options.remove("--tier").context("need --tier")?;
    let issued_at = now_ms();
    let expires_at = match options.remove("--days") {
        Some(raw) => {
            let days = raw.parse::<i64>().context("invalid --days")?;
            ensure!(days > 0, "--days must be positive");
            Some(
                days.checked_mul(86_400_000)
                    .and_then(|ms| issued_at.checked_add(ms))
                    .context("--days overflow")?,
            )
        }
        None => None,
    };
    let id = options
        .remove("--id")
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let subject = options.remove("--subject");
    ensure!(options.is_empty(), "unknown perk-issue option");
    issue(
        &path,
        Payload {
            v: 1,
            id,
            tier,
            subject,
            issued_at,
            expires_at,
        },
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_perk_disappears_on_read() {
        let db = crate::db::Db::open(":memory:").unwrap();
        let user = db.register_user("alice", None, "hash", None, None).unwrap();
        let active = db
            .set_perk(&user.id, Some(("spark".into(), Some(now_ms() + 60_000))))
            .unwrap();
        let end = active.perk_expires_at.unwrap();
        assert_eq!(active.perk_tier.as_deref(), Some("spark"));
        assert_eq!(active.without_expired_perk(end), user);
        db.set_perk(&user.id, Some(("spark".into(), Some(now_ms() - 1))))
            .unwrap();
        assert_eq!(db.user_by_id(&user.id).unwrap().unwrap(), user);
    }

    #[test]
    fn perk_cli_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("perk.key");
        let path = path.to_str().unwrap();
        let run = |args: &[&str]| cli(args.iter().map(|s| s.to_string()));
        let public = run(&["perk-keygen", "--out", path]).unwrap().unwrap();
        assert!(run(&["perk-keygen", "--out", path]).is_err());
        let token = run(&[
            "perk-issue",
            "--key",
            path,
            "--tier",
            "architect",
            "--days",
            "1",
            "--subject",
            "alice",
            "--id",
            "a1",
        ])
        .unwrap()
        .unwrap();
        let p = verify(&token, &public, "alice", now_ms()).unwrap();
        assert_eq!(p.id, "a1");
        assert_eq!(p.tier, "architect");
        assert_eq!(p.expires_at, Some(p.issued_at + 86_400_000));
        assert!(verify(&token, &public, "bob", now_ms()).is_err());
        assert!(verify(&token, &public, "alice", p.expires_at.unwrap()).is_err());
        assert!(verify(&token, "", "alice", now_ms()).is_err());
        for days in ["0", "-1", "9223372036854775807"] {
            assert!(run(&[
                "perk-issue",
                "--key",
                path,
                "--tier",
                "spark",
                "--days",
                days
            ])
            .is_err());
        }
    }

    #[test]
    fn perk_strict_wire_format_and_signed_claims() {
        let key = SigningKey::generate(&mut rand::rngs::OsRng);
        let public = STANDARD.encode(key.verifying_key().as_bytes());
        let signed = |tier: &str| {
            let json = serde_json::json!({"v":1,"id":"gift","tier":tier,"issued_at":1});
            let input = format!("svyaz-perk-1.{}", URL_SAFE_NO_PAD.encode(json.to_string()));
            format!(
                "{input}.{}",
                URL_SAFE_NO_PAD.encode(key.sign(input.as_bytes()).to_bytes())
            )
        };
        let valid = signed("beacon");
        let check = |s: &str| verify(s, &public, "bob", 2);
        assert_eq!(check(&valid).unwrap().tier, "beacon");
        let (body, sig) = valid.rsplit_once('.').unwrap();
        let spark = signed("spark");
        let (other, other_sig) = spark.rsplit_once('.').unwrap();
        for bad in [
            signed("gold"),
            format!("{other}.{sig}"),
            format!("{body}.{other_sig}"),
            format!(" {valid}"),
            format!("{valid}="),
            format!("{valid}."),
            valid.replace("perk-1", "perk-2"),
        ] {
            assert!(check(&bad).is_err());
        }
    }
}
