//! Rust ↔ browser (WASM) crypto interop.
//!
//! The PWA compiles the very same `messeger-crypto` crate to
//! `wasm32-unknown-unknown`, but a drift is still possible (feature flags, a
//! forgotten `getrandom` shim, a changed JSON shape). This test drives the real
//! wasm-bindgen build through Node and checks both directions:
//!
//!  1. the browser decrypts envelopes, media, backups, recovery packages and
//!     sealed history produced by the native crate;
//!  2. the native crate decrypts everything the browser produced.
//!
//! It is skipped (with a loud note) when the WASM artefacts or Node are absent,
//! so `cargo test --workspace` still works on a machine that only builds native
//! code. The Stage 11 gate builds WASM first, so the test really runs there.

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use messeger_crypto::{
    decrypt_media, encrypt_media, encrypt_message, export_backup, generate_recovery_key,
    import_backup, open_sealed_for_device, seal_for_device, unwrap_identity_with_recovery,
    wrap_identity_for_recovery, IdentityKeys, MessagePayload, RecipientKey,
};
use messeger_shared::E2eEnvelope;
use serde_json::json;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn skip(reason: &str) {
    eprintln!("[wasm_interop] SKIPPED: {reason}");
}

#[test]
fn browser_and_native_crypto_stay_byte_compatible() {
    let root = repo_root();
    let wasm_dir = root.join("apps/client/src/web/wasm");
    let glue = wasm_dir.join("messeger_crypto.js");
    let binary = wasm_dir.join("messeger_crypto_bg.wasm");
    if !glue.is_file() || !binary.is_file() {
        skip("нет сборки wasm (apps/client/src/web/wasm) — соберите crates/crypto-wasm");
        return;
    }
    if Command::new("node").arg("--version").output().is_err() {
        skip("node не найден в PATH");
        return;
    }

    let identity = IdentityKeys::generate();
    let peer = IdentityKeys::generate();
    let chat_id = "chat-native".to_string();
    let me_id = "user-native".to_string();
    let device_id = "device-native".to_string();
    let payload = MessagePayload::text("Привет из Rust");
    let envelope = encrypt_message(
        &payload,
        &chat_id,
        &[RecipientKey {
            user_id: me_id.clone(),
            device_id: device_id.clone(),
            public_key: identity.public_key(),
        }],
    )
    .expect("encrypt native envelope");

    let media_plain = b"native media bytes".to_vec();
    let (media_ciphertext, media_key, media_nonce) = encrypt_media(&media_plain);
    let password = "пароль-натива";
    let backup =
        export_backup(password, &device_id, &identity.secret_bytes()).expect("export backup");
    let recovery_key = generate_recovery_key();
    let wrapped = wrap_identity_for_recovery(&recovery_key, &device_id, &identity.secret_bytes())
        .expect("wrap identity");
    let sealed_plaintext = "запечатанная история";
    let sealed = seal_for_device(&peer.public_b64(), sealed_plaintext).expect("seal history");

    let fixtures = json!({
        "chat_id": chat_id,
        "me_id": me_id,
        "device_id": device_id,
        "identity": {
            "secret_b64": identity.secret_b64(),
            "public_b64": identity.public_b64(),
        },
        "peer": {
            "secret_b64": peer.secret_b64(),
            "public_b64": peer.public_b64(),
        },
        "payload_body": "Привет из Rust",
        "envelope": serde_json::to_string(&envelope).expect("envelope json"),
        "media_ciphertext_b64": B64.encode(&media_ciphertext),
        "media_key_b64": B64.encode(media_key.as_bytes()),
        "media_nonce_b64": B64.encode(media_nonce),
        "media_plaintext_b64": B64.encode(&media_plain),
        "backup": backup,
        "backup_password": password,
        "recovery_key": recovery_key,
        "wrapped_backup": wrapped,
        "sealed_history": sealed,
        "sealed_plaintext": sealed_plaintext,
    });

    let dir = std::env::temp_dir().join(format!("svyaz-wasm-interop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let fixtures_path = dir.join("fixtures.json");
    let out_path = dir.join("wasm-out.json");
    std::fs::write(
        &fixtures_path,
        serde_json::to_vec_pretty(&fixtures).expect("fixtures json"),
    )
    .expect("write fixtures");

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wasm_interop.mjs");
    let output = Command::new("node")
        .arg(&script)
        .arg(&fixtures_path)
        .arg(&out_path)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "browser wasm interop failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let out: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&out_path).expect("read wasm output"))
            .expect("parse wasm output");

    // -- browser → native -----------------------------------------------------
    let fresh =
        IdentityKeys::from_secret_b64(out["identity"]["secret_b64"].as_str().expect("secret_b64"))
            .expect("parse browser identity");
    let browser_envelope: E2eEnvelope =
        serde_json::from_str(out["envelope"].as_str().expect("envelope"))
            .expect("browser envelope");
    let decrypted = fresh
        .decrypt(
            &browser_envelope,
            out["chat_id"].as_str().expect("chat_id"),
            out["me_id"].as_str().expect("me_id"),
            out["device_id"].as_str().expect("device_id"),
        )
        .expect("native decrypt of browser envelope");
    let body: serde_json::Value = serde_json::from_slice(&decrypted).expect("browser payload json");
    assert_eq!(
        body["body"].as_str(),
        Some("Привет из браузера"),
        "browser envelope must decrypt natively"
    );

    let imported = import_backup(
        out["backup"].as_str().expect("backup"),
        out["backup_password"].as_str().expect("backup password"),
    )
    .expect("native import of browser backup");
    assert_eq!(imported.device_id, "device-web");
    assert_eq!(imported.secret_bytes, fresh.secret_bytes());

    let recovered = unwrap_identity_with_recovery(
        out["recovery_key"].as_str().expect("recovery key"),
        out["wrapped_backup"].as_str().expect("wrapped backup"),
    )
    .expect("native unwrap of browser recovery package");
    assert_eq!(recovered.secret_bytes, fresh.secret_bytes());
    assert_eq!(recovered.device_id, "device-web");

    let sync_plaintext = messeger_crypto::import_sync_bundle(
        out["sync_bundle"].as_str().expect("sync bundle"),
        out["sync_passphrase"].as_str().expect("sync passphrase"),
    )
    .expect("native import of browser sync bundle");
    assert_eq!(sync_plaintext, "история из браузера");

    assert_eq!(
        open_sealed_for_device(&peer, out["sealed_history"].as_str().expect("sealed"))
            .expect("native open of browser sealed history"),
        "запечатано из браузера"
    );

    let browser_media = B64
        .decode(
            out["media_ciphertext_b64"]
                .as_str()
                .expect("media ciphertext"),
        )
        .expect("b64 ciphertext");
    let plain = decrypt_media(
        &browser_media,
        out["media_key_b64"].as_str().expect("media key"),
        out["media_nonce_b64"].as_str().expect("media nonce"),
    )
    .expect("native decrypt of browser media");
    assert_eq!(
        B64.encode(&plain),
        out["media_plaintext_b64"].as_str().unwrap_or("")
    );

    let problems = out["problems"].as_array().cloned().unwrap_or_default();
    assert!(
        problems.is_empty(),
        "browser could not read native artefacts: {problems:#?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
