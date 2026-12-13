//! Drives the real wasm-bindgen build through Node to prove the browser
//! sanitizer removes EXIF/GPS exactly like the native one.
//!
//! Skipped with a loud note when the WASM artefacts or Node are absent, so
//! `cargo test --workspace` still works on a native-only machine.

use std::path::{Path, PathBuf};
use std::process::Command;

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn tiff_with_make(orientation: u16, make: &str) -> Vec<u8> {
    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0);
    let count: u16 = 2;
    let ifd_offset: u32 = 8;
    let data_offset = ifd_offset + 2 + u32::from(count) * 12 + 4;
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&ifd_offset.to_le_bytes());
    tiff.extend_from_slice(&count.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&(make_bytes.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&data_offset.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(&make_bytes);
    tiff
}

fn photo_with_exif() -> Vec<u8> {
    let source = RgbImage::from_pixel(80, 48, Rgb([90, 120, 160]));
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&source)
        .expect("encode jpeg");
    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&tiff_with_make(6, "Canon GPS"));
    let len = u16::try_from(payload.len() + 2).expect("app1 length");
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.push(0xFF);
    out.push(0xE1);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn browser_sanitizer_matches_native() {
    let root = repo_root();
    let wasm_dir = root.join("apps/client/src/web/wasm");
    if !wasm_dir.join("messeger_crypto.js").is_file()
        || !wasm_dir.join("messeger_crypto_bg.wasm").is_file()
    {
        eprintln!("[wasm_sanitize] SKIPPED: нет сборки wasm — соберите crates/crypto-wasm");
        return;
    }
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("[wasm_sanitize] SKIPPED: node не найден в PATH");
        return;
    }

    let input = photo_with_exif();
    assert!(contains(&input, b"Exif\0\0"));
    assert!(contains(&input, b"Canon GPS"));

    let dir = std::env::temp_dir().join(format!(
        "svyaz-wasm-sanitize-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let input_path = dir.join("input.jpg");
    let meta_path = dir.join("meta.json");
    let out_path = dir.join("out.bin");
    std::fs::write(&input_path, &input).expect("write input");

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wasm_sanitize.mjs");
    let output = Command::new("node")
        .arg(&script)
        .arg(&input_path)
        .arg(&meta_path)
        .arg(&out_path)
        .output()
        .expect("run node");
    assert!(
        output.status.success(),
        "wasm sanitizer failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&meta_path).expect("read meta")).expect("parse meta");
    let cleaned = std::fs::read(&out_path).expect("read cleaned photo");

    assert_eq!(meta["mime"].as_str(), Some("image/jpeg"));
    assert_eq!(meta["strippedMetadata"].as_bool(), Some(true));
    assert_eq!(meta["width"].as_u64(), Some(48));
    assert_eq!(meta["height"].as_u64(), Some(80));
    assert!(!contains(&cleaned, b"Exif"));
    assert!(!contains(&cleaned, b"Canon"));
    assert!(!contains(&cleaned, b"GPS"));
    let decoded = image::load_from_memory(&cleaned).expect("browser output decodes");
    assert_eq!((decoded.width(), decoded.height()), (48, 80));

    let _ = std::fs::remove_dir_all(&dir);
}
