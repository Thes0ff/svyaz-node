fn main() {
    // Stage 1C: the node binary is bundled as a Tauri sidecar only for a real
    // release build. Listing it in `tauri.conf.json` unconditionally would make
    // every `cargo check`/`dev` run fail while `binaries/` is empty, so the
    // release script places the file and sets this flag; `tauri-build` then sees
    // the extra `bundle.externalBin` through `TAURI_CONFIG`.
    println!("cargo:rerun-if-env-changed=SVYAZ_BUNDLE_SIDECAR");
    println!("cargo:rerun-if-changed=binaries");
    if std::env::var_os("SVYAZ_BUNDLE_SIDECAR").is_some() {
        let mut config: serde_json::Value = std::env::var("TAURI_CONFIG")
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        config["bundle"]["externalBin"] = serde_json::json!(["binaries/svyaz-server"]);
        std::env::set_var("TAURI_CONFIG", config.to_string());
    }

    // Generate the Tauri context (including the embedded `frontendDist` assets)
    // in the build script: this registers `dist/` with `rerun-if-changed`, so a
    // rebuilt frontend always produces a rebuilt binary instead of stale UI.
    let attributes = tauri_build::Attributes::new().codegen(tauri_build::CodegenContext::new());
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
