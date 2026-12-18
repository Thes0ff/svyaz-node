//! Offline server release signing. The community and Tauri keys are unrelated.
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::{env, fs, io::Write};
use zeroize::Zeroizing;

const SERVER_RELEASE_PUBKEY_B64: &str = "TSOiigh/NsJuUPAyQDGDFmUscCxJUFvG9cLwwFT2Df4=";

fn generate(out: &str) -> Result<()> {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(out).context("cannot create new release key")?;
    let encoded = Zeroizing::new(STANDARD.encode(key.as_bytes()));
    file.write_all(encoded.as_bytes())?;
    file.sync_all()?;
    println!("{}", STANDARD.encode(key.verifying_key().as_bytes()));
    Ok(())
}

fn sign(secret: String, file: &str, out: &str) -> Result<()> {
    let secret = Zeroizing::new(secret);
    let mut bytes = Zeroizing::new([0u8; 32]);
    let len = STANDARD
        .decode_slice(secret.trim(), &mut *bytes)
        .map_err(|_| anyhow::anyhow!("invalid release signing key"))?;
    ensure!(len == 32, "invalid release signing key length");
    let signature = SigningKey::from_bytes(&bytes).sign(&fs::read(file)?);
    fs::write(out, STANDARD.encode(signature.to_bytes()))?;
    Ok(())
}

fn verify(file: &str, sig: &str) -> Result<()> {
    let public = match env::var("SVYAZ_RELEASE_PUBKEY_B64") {
        Ok(value) => value,
        Err(env::VarError::NotPresent) => SERVER_RELEASE_PUBKEY_B64.to_owned(),
        Err(_) => bail!("invalid SVYAZ_RELEASE_PUBKEY_B64"),
    };
    ensure!(
        !public.trim().is_empty(),
        "SERVER_RELEASE_PUBKEY_B64 is unset; refusing unsigned server update"
    );
    let bytes = STANDARD.decode(public.trim())?;
    let key = VerifyingKey::from_bytes(bytes.as_slice().try_into()?)?;
    let signature = Signature::from_slice(&STANDARD.decode(fs::read_to_string(sig)?.trim())?)?;
    key.verify_strict(&fs::read(file)?, &signature)
        .context("invalid server release signature")
}

pub fn cli(mut args: impl Iterator<Item = String>) -> Result<bool> {
    let Some(cmd) = args.next() else {
        return Ok(false);
    };
    if !matches!(
        cmd.as_str(),
        "release-keygen" | "release-sign" | "release-verify"
    ) {
        return Ok(false);
    }
    let mut options = std::collections::BTreeMap::new();
    while let Some(flag) = args.next() {
        let value = args.next().context("missing release option value")?;
        ensure!(options.insert(flag, value).is_none(), "duplicate option");
    }
    let get = |flag: &str| options.get(flag).map(String::as_str);
    match cmd.as_str() {
        "release-keygen" if options.len() == 1 => generate(get("--out").context("need --out")?)?,
        "release-sign" if options.len() == 3 => {
            let file = get("--file").context("need --file")?;
            let out = get("--out").context("need --out")?;
            let secret = match (get("--key-env"), get("--key")) {
                (Some(name), None) => {
                    env::var(name).map_err(|_| anyhow::anyhow!("missing signing key"))?
                }
                (None, Some(path)) => fs::read_to_string(path)?,
                _ => bail!("need --key-env NAME or --key PATH"),
            };
            sign(secret, file, out)?;
        }
        "release-verify" if options.len() == 2 => verify(
            get("--file").context("need --file")?,
            get("--sig").context("need --sig")?,
        )?,
        _ => bail!("invalid release options; see svyaz-server --help"),
    }
    Ok(true)
}
