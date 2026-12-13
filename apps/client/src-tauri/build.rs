fn main() {
    // Generate the Tauri context (including the embedded `frontendDist` assets)
    // in the build script: this registers `dist/` with `rerun-if-changed`, so a
    // rebuilt frontend always produces a rebuilt binary instead of stale UI.
    let attributes = tauri_build::Attributes::new().codegen(tauri_build::CodegenContext::new());
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
