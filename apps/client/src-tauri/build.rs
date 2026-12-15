fn main() {
    // Stage 1C: `bundle.externalBin` lives in the dedicated
    // `tauri.sidecar.conf.json` overlay passed to `tauri build --config` by the
    // release scripts. Keeping it out of `tauri.conf.json` and out of this build
    // script lets `cargo check` / `tauri dev` work with an empty `binaries/`.
    // Generate the Tauri context (including the embedded `frontendDist` assets)
    // in the build script: this registers `dist/` with `rerun-if-changed`, so a
    // rebuilt frontend always produces a rebuilt binary instead of stale UI.
    let attributes = tauri_build::Attributes::new().codegen(tauri_build::CodegenContext::new());
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
