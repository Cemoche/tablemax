fn main() {
    // Integration test binaries on Windows get the Common Controls v6 manifest that
    // tauri-build embeds in the app binary only: `tests/ipc_real_runtime.rs` opens a real
    // window (#730), and `tests/mock_app.rs` builds mock apps (#753). Without it they do not
    // start (STATUS_ENTRYPOINT_NOT_FOUND). `rustc-link-arg-tests` reaches integration test
    // targets only (cargo: `LinkArgTarget::Test => target.is_test()`), not the lib's own
    // unit-test harness; the only instruction that does is `rustc-link-arg`, which also
    // reaches the app binary and would duplicate the manifest tauri-build embeds there. So
    // unit tests (`--lib`) stay without it, and keep their rule of building no Tauri app on
    // Windows (CLAUDE.md, Tests).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("tests")
            .join("windows-test.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{}", manifest.display());
    }
    tauri_build::build()
}
