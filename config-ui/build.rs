fn main() {
    // NOTE: cfg(windows) here would describe the *host*; the resource
    // is for the *target*, so key off the TARGET env var instead
    // (cargo sets it for build scripts).
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }
    let ver = env!("CARGO_PKG_VERSION");
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent().expect("config-ui has a parent dir");
    let icon = root.join("packaging/windows/oneshot.ico");
    let mut res = winres::WindowsResource::new();
    res.set_icon(icon.to_str().expect("icon path is UTF-8"))
        .set("FileVersion", &format!("{ver}.0"))
        .set("ProductVersion", &format!("{ver}.0"))
        .set("FileDescription", "oneshot-config - settings window for oneshot")
        .set("ProductName", "oneshot-config")
        .set("OriginalFilename", "oneshot-config.exe");
    if let Err(e) = res.compile() {
        // The icon is cosmetic: when cross-compiling without a
        // windres on PATH, warn and continue rather than fail the
        // build (native Windows builds still embed it).
        println!("cargo:warning=winres: {e} (continuing without icon)");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", icon.display());
}
