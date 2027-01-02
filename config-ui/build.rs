fn main() {
    // NOTE: cfg(windows) here would describe the *host*; the resource
    // is for the *target*, so key off the TARGET env var instead
    // (cargo sets it for build scripts).
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows-gnu") {
        // imgui-sys compiles ImGui's C++ with the MinGW g++, which
        // by default links libstdc++ dynamically; Wine (and a stock
        // Windows install) has no libstdc++-6.dll, so the exe must
        // static-link the C++ runtime. Neither `-static-libstdc++`
        // (lands after `-lstdc++` on the link line) nor
        // `rustc-link-lib=static=stdc++` (searched before imgui's
        // objects introduce their stdc++ references, so the later
        // dynamic `-lstdc++` still binds them) works on its own.
        // Stage the static archives in a directory added to the
        // library search path: with only .a files present there,
        // every `-lstdc++`/`-lpthread` search finds them before
        // the import libraries in the sysroot.
        println!("cargo:rustc-link-arg=-static-libgcc");
        println!("cargo:rustc-link-lib=static=stdc++");
        match stage_static_cxx_archives(&target) {
            Some(dir) => {
                println!("cargo:rustc-link-search=native={}", dir.display());
            }
            None => {
                println!(
                    "cargo:warning=windows-gnu: static libstdc++ not found; \
                     the exe will require libstdc++-6.dll at runtime"
                );
            }
        }
    }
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

/// Copy the MinGW static C++ runtime archives (`libstdc++.a`,
/// `libwinpthread.a`) into `OUT_DIR/static-libs` and return that
/// directory, locating them through the C++ compiler driver.
fn stage_static_cxx_archives(target: &str) -> Option<std::path::PathBuf> {
    let cxx = find_cxx(target)?;
    let out_dir = std::env::var_os("OUT_DIR")?;
    let dir = std::path::PathBuf::from(out_dir).join("static-libs");
    std::fs::create_dir_all(&dir).ok()?;
    let mut staged = 0;
    for lib in ["libstdc++.a", "libwinpthread.a"] {
        let found = print_file_name(&cxx, lib);
        if let Some(src) = found {
            // Only ever stage MinGW archives (an ELF host archive
            // would poison the PE link).
            let mingw = src
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("mingw");
            if mingw && std::fs::copy(&src, dir.join(lib)).is_ok() {
                staged += 1;
                println!("cargo:warning=staging static {lib} from {}", src.display());
            }
        }
    }
    if staged > 0 {
        Some(dir)
    } else {
        None
    }
}

fn find_cxx(target: &str) -> Option<String> {
    let target_key = target.replace('-', "_");
    for var in [
        format!("CXX_{target_key}"),
        format!("CXX_{target}"),
        "CXX".to_string(),
    ] {
        if let Ok(v) = std::env::var(&var) {
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    // The MinGW cross driver for this target. (Not derived from
    // the target triple: x86_64-pc-windows-gnu's compiler is
    // x86_64-w64-mingw32-g++, and a host g++ would stage ELF
    // archives that must never enter this link.)
    let _ = target;
    for cand in [
        "x86_64-w64-mingw32-g++".to_string(),
        "x86_64-w64-mingw32-g++-posix".to_string(),
    ] {
        let ok = std::process::Command::new(&cand)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(cand);
        }
    }
    None
}

fn print_file_name(cxx: &str, lib: &str) -> Option<std::path::PathBuf> {
    let out = std::process::Command::new(cxx)
        .arg(format!("-print-file-name={lib}"))
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let path = std::path::PathBuf::from(text);
    // Not found is echoed back as the bare library name.
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}
