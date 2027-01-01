#!/usr/bin/env bash
# Cross-build the Windows release binaries from a Linux host, the
# counterpart of packaging/windows/build.ps1 (which builds natively
# on Windows): cargo cross-compiles both oneshot.exe and
# oneshot-config.exe for x86_64-pc-windows-gnu, and Inno Setup —
# run under Wine — compiles the installer. (The Dear ImGui C++
# core is compiled by imgui-sys's build script with the MinGW
# C++ compiler, like everything else.)
#
# Outputs (same layout build.ps1 produces):
#   target/release/oneshot.exe
#   target/release/oneshot-config.exe
#   target/installer/oneshot-setup.exe
#
# Requirements: cargo (rustup target x86_64-pc-windows-gnu is added
# automatically when rustup is present), a MinGW-w64 cross compiler
# (x86_64-w64-mingw32-gcc/g++ on PATH), and — unless
# --skip-installer — wine, curl, and either a DISPLAY or xvfb-run.
# Inno Setup 6.4.1 is downloaded once (pinned URL) into a Wine
# prefix under target/.
#
# Options:
#   --skip-cargo-build   reuse the exes already built under
#                        target/x86_64-pc-windows-gnu/release/
#   --skip-installer     build only the two exes

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

skip_cargo_build=false
skip_installer=false
for arg in "$@"; do
    case "$arg" in
        --skip-cargo-build) skip_cargo_build=true ;;
        --skip-installer) skip_installer=true ;;
        -h|--help)
            sed -n '2,20p' "${BASH_SOURCE[0]}"
            exit 0
            ;;
        *) echo "build.sh: unknown argument $arg" >&2; exit 2 ;;
    esac
done

version="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)"/\1/p' Cargo.toml | head -n1)"
test -n "$version" || { echo "build.sh: could not determine version from Cargo.toml" >&2; exit 1; }

mkdir -p target/release target/installer

# --- daemon (Rust, windows-gnu cross) --------------------------------------
if ! $skip_cargo_build; then
    if command -v rustup >/dev/null 2>&1; then
        rustup target add x86_64-pc-windows-gnu
    fi
    cargo build --release --locked --target x86_64-pc-windows-gnu
fi
cp target/x86_64-pc-windows-gnu/release/oneshot.exe target/release/oneshot.exe

# --- config GUI (cargo, windows-gnu cross) ---------------------------------
if ! $skip_cargo_build; then
    cargo build --release --locked -p oneshot-config --target x86_64-pc-windows-gnu
fi
cp target/x86_64-pc-windows-gnu/release/oneshot-config.exe target/release/oneshot-config.exe

ls -lh target/release/oneshot.exe target/release/oneshot-config.exe

# --- installer (Inno Setup under Wine) -------------------------------------
if $skip_installer; then
    exit 0
fi

# Wine GUI processes want a display; borrow an Xvfb if there is none.
run_wine() {
    if [ -n "${DISPLAY:-}" ]; then
        wine "$@"
    elif command -v xvfb-run >/dev/null 2>&1; then
        xvfb-run -a wine "$@"
    else
        echo "build.sh: wine needs a DISPLAY or xvfb-run (install xvfb)" >&2
        exit 1
    fi
}

export WINEDEBUG="${WINEDEBUG:--all}"
export WINEPREFIX="${WINEPREFIX:-$root/target/wine-inno-prefix}"
export WINEARCH="${WINEARCH:-win64}"

inno_version=6.4.1
inno_cache="${XDG_CACHE_HOME:-$HOME/.cache}/oneshot-inno/$inno_version"
iscc="$WINEPREFIX/drive_c/Program Files (x86)/Inno Setup 6/ISCC.exe"

if [ ! -f "$iscc" ]; then
    command -v wine >/dev/null 2>&1 || {
        echo "build.sh: wine not found; install wine or pass --skip-installer" >&2
        exit 1
    }
    mkdir -p "$inno_cache"
    if [ ! -f "$inno_cache/innosetup.exe" ]; then
        curl -fL -o "$inno_cache/innosetup.exe" \
            "https://github.com/jrsoftware/issrc/releases/download/is-${inno_version//./_}/innosetup-$inno_version.exe"
    fi
    run_wine "$inno_cache/innosetup.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-
fi
test -f "$iscc" || { echo "build.sh: ISCC.exe not found at $iscc after Inno install" >&2; exit 1; }

run_wine "$iscc" "/DMyAppVersion=$version" "Z:$root/packaging/windows/oneshot.iss"

setup="$root/target/installer/oneshot-setup.exe"
echo "Built $setup"
sha256sum "$setup" | awk '{print $1}'
