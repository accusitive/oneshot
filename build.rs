#[cfg(windows)]
fn main() {
    let ver = env!("CARGO_PKG_VERSION");
    let icon = format!("{}/packaging/windows/oneshot.ico", env!("CARGO_MANIFEST_DIR"));
    let mut res = winres::WindowsResource::new();
    res.set_icon(&icon)
        .set("FileVersion", &format!("{ver}.0"))
        .set("ProductVersion", &format!("{ver}.0"))
        .set("FileDescription", "oneshot - lightweight screenshot tool")
        .set("ProductName", "oneshot")
        .set("OriginalFilename", "oneshot.exe");
    if let Err(e) = res.compile() {
        panic!("winres: {e}");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/oneshot.ico");
}

#[cfg(not(windows))]
fn main() {}
