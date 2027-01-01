# oneshot

A super fast, lightweight screenshot tool for Windows and X11/Linux.

Press a global hotkey → a fullscreen overlay of your whole desktop appears
instantly → drag to select a region →

| Key              | Action                                             |
|------------------|----------------------------------------------------|
| `Enter` / `Ctrl+C` | Copy the selection (or full screen) to the clipboard |
| `Ctrl+S`         | Save the selection as PNG (save-file dialog)       |
| `Esc`            | Cancel                                             |
| Right-click      | Clear the selection (again to cancel)              |

On Windows it lives in the system tray (double-click the tray icon, or use
its menu to screenshot/quit). Right-click the tray icon → **Configure…**
opens the settings window (`oneshot-config.exe`, shipped next to
`oneshot.exe` by the installer) for the hotkeys, save directory,
update checks, and autostart; saving there reloads the running daemon live.
On Linux the same settings window is `oneshot-config` (a normal X11
window; the Arch package installs a desktop entry for it) — saving
there also reloads the running daemon live (via `SIGUSR1`). The
liquid-glass backdrop effect is Windows-only; see Limitations.

`Ctrl+S` opens the system save-file dialog, pre-filled with a timestamped
filename in `--save-dir` (default `~/Pictures/Screenshots` on both
platforms). On Linux the dialog is provided by `zenity` or `kdialog` when
available; with neither installed, oneshot falls back to saving directly
to that timestamped path in the save directory.

**Default hotkeys:** `PrintScreen` and `Ctrl+Alt+Shift+S`.
Override with `--key`, e.g. `--key super+shift+s`.

**Configuration file:** hotkeys, save directory, and the update-check
toggle persist in `config.ini` — `%LOCALAPPDATA%\oneshot\config.ini` on
Windows, `~/.config/oneshot/config.ini` on Linux. It's flat `key = value`
lines (`hotkey = …` repeatable, `save_dir = …`, `check_updates = …`,
`autostart = …`, plus `glass.*` appearance values for the config window);
command-line flags override the file. Saving from the Configure… window
makes a running daemon re-read it live on both platforms (Windows tray
message, Linux `SIGUSR1` — `kill -USR1 $(pgrep oneshot)` does the same
after hand-editing the file on Linux).

## Install (Windows)

Download `oneshot-setup.exe` from the
[latest release](https://github.com/accusitive/oneshot/releases/latest)
and run it. It's a per-user install (no administrator rights, no
services): it puts `oneshot.exe` in `%LOCALAPPDATA%\Programs\oneshot`,
adds Start Menu shortcuts, and by default starts oneshot at every login.
Uninstall from **Settings → Apps** or the Start Menu shortcut (your
screenshots in `Pictures\Screenshots` are kept).

`oneshot.exe` from the same release page is a portable build — run it
from anywhere without installing. The installer is currently unsigned,
so SmartScreen may warn: **More info → Run anyway**.

**Updates:** the tray app checks GitHub Releases once a day (and whenever
you choose *Check for updates* in the tray menu, or run
`oneshot --check-update`). When a newer release exists it adds an
*Update oneshot to v…* tray-menu item and shows a balloon; clicking the
tray icon (or the menu item) downloads the installer, verifies its
SHA-256 against the release manifest, and installs it — oneshot closes
and restarts as part of the upgrade.

```sh
oneshot [--key <spec>] [--save-dir <dir>] [--daemonize] [--no-check-update]
```

Modifiers: `ctrl`, `alt`, `shift`, `super`. Keys: `a–z`, `0–9`, `f1–f24`,
`printscreen`, `insert`, `delete`, `home`, `end`.

## Design: idle memory and time-to-first-frame first

Every choice below is in service of those two numbers. Measured on the
development machine (Windows, 5760×1080 virtual screen, release build):

- **~252 KB** stripped executable (includes the `png` compression stack)
- Idle: **~1.5 MB private memory**, ~9 MB working set (mostly shared system
  DLL pages), **0% CPU** (single thread blocked in the OS event wait)
- After an overlay closes, the working set is trimmed back to **~4 MB**
- Hotkey → overlay visible: **~50–60 ms** with synthetic input injection
  (includes injection overhead; the capture itself is one `BitBlt`)

How:

- **No GUI framework, no async runtime, no threads.** Official Win32
  bindings via the `windows` crate on Windows (feature-gated to only the
  APIs used), pure-Rust [`x11rb`](https://crates.io/crates/x11rb) bindings
  on Linux (core protocol only — no libxcb/libX11 linked at build or run
  time). Everything the hot path needs (window
  classes, tray icon, atoms, keycode map) is created once at startup.
- **Capture never touches client RAM on the display path.**
  Windows: `BitBlt` screen → GDI bitmap → overlay paints from that bitmap.
  Linux: the `GetImage` reply allocation *is* the frame buffer and is
  handed straight to `PutImage`, tiled under the 256 KiB request size
  limit. Pixels cross socket→client→socket once each, with no user-space
  memcpy in between.
- **The framebuffer exists only while the overlay is open.** It is freed on
  close (Linux also `malloc_trim`s; Windows calls `EmptyWorkingSet`), so
  the daemon's steady-state footprint is just the process and shared libs.
  While owning a Linux clipboard selection only the *cropped* image is
  retained, and it's freed the moment another app takes ownership.
- **PNG encoding uses real DEFLATE** via the `png` crate (see `src/png.rs`).
  Rows are streamed in RGBA8 with the crate's default compression level, so
  saved files are compressed instead of stored at ~4 bytes/pixel. Trade-off:
  saving spends CPU compressing and the encoder stack adds ~84 KB to the
  stripped binary; the capture/display hot path is unaffected.
- **Clipboard:** Windows uses `CF_DIB` (the system owns the copy, we free
  ours immediately). Linux serves `image/png` via the ICCCM **INCR**
  protocol for large images, since a single `ChangeProperty` request is
  capped at ~256 KiB.

## Build

```sh
cargo build --release
```

### Linux

Needs only a Rust toolchain and a C linker — the X11 bindings are the
pure-Rust `x11rb` crate, so there are no X libraries to install or link
at build or run time, just an X11 server to talk to, e.g.
`sudo apt install cargo` or `sudo dnf install cargo`.

Run it under a systemd user service (see `examples/oneshot.service`):

```sh
cargo build --release
mkdir -p ~/.config/systemd/user
cp examples/oneshot.service ~/.config/systemd/user/
# adjust ExecStart path if needed
systemctl --user daemon-reload
systemctl --user enable --now oneshot
```

Or just launch `oneshot --daemonize` from your autostart/`exec` line.

#### Arch Linux (packaged)

Arch users should build the package instead of downloading binaries:

```sh
cd packaging/arch
makepkg -si
```

This builds the daemon and `oneshot-config` from source with clang
and installs `/usr/bin/oneshot`, `/usr/bin/oneshot-config`, a systemd
user unit (`/usr/lib/systemd/user/oneshot.service`), a desktop entry,
and the icon. The in-tree `PKGBUILD` builds the checkout it lives in
(including uncommitted changes); `packaging/arch/.SRCINFO` is the
AUR form of the same package (tagged upstream release). Enable
autostart with `systemctl --user enable oneshot` — or the GUI's
"Start on login" checkbox, which does the same thing. Other distros
are not packaged; build from source as above.

The config GUI also builds standalone with clang (`cmake`, `ninja`,
X11 and OpenGL headers required for GLFW):

```sh
cmake -S config-ui -B target/config-ui -G Ninja \
    -DCMAKE_BUILD_TYPE=Release
cmake --build target/config-ui
target/config-ui/bin/oneshot-config
```

### Windows

For end users, the installer above. From source, `cargo build --release`
produces just the daemon; the Configure… window is a separate C++ binary
under `config-ui\` (CMake, adapted from the sibling `../imguiglass`
proof of concept). CMake builds it with clang on every platform —
`clang-cl` + Ninja on Windows when available (the VS/MSVC generator
is the fallback; `packaging\windows\build.ps1` picks automatically):

```powershell
cd config-ui
cmake --preset native
cmake --build --preset native
copy ..\target\config-ui\native\bin\oneshot-config.exe ..\target\release\
```

`packaging\windows\build.ps1` runs both builds. The same build plus
[Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install
JRSoftware.InnoSetup`) produces `target\installer\oneshot-setup.exe`:

```powershell
.\packaging\windows\build.ps1            # cargo build --release + installer
.\packaging\windows\build.ps1 -SkipCargoBuild
```

Every push runs CI (`.github/workflows/ci.yml`) on Linux runners:
tests, a release build, and the config GUI build + `--frames` smoke
run under Xvfb. (No synthetic-input end-to-end in CI: fake events
that trigger passive grabs differ too much across distro xdotool
versions to be reliable there; that flow is exercised locally.)
The Windows binaries are cross-compiled there too (`cargo`
windows-gnu target + clang/MinGW config GUI + Inno Setup under
Wine, all via `packaging/windows/build.sh`) and smoke-tested under
Wine — no Windows VM needed. The release workflow
(`.github/workflows/release.yml`) publishes from a tag the same way.

### Cross-building the config GUI

Both directions go through the toolchain files in
`config-ui/cmake/` (presets are in `config-ui/CMakePresets.json`;
run the commands from inside `config-ui\`):

- **Windows exe from Linux** (needs clang, lld, and a MinGW-w64
  sysroot — Arch: the `mingw-w64-*` packages):

  ```sh
  cmake --preset cross-windows-gnu
  cmake --build --preset cross-windows-gnu
  # → target/config-ui/cross-windows-gnu/bin/oneshoot-config.exe
  #   (GUI subsystem, statically linked runtime: no MinGW/MSVC DLLs)
  ```

- **Linux binary from Windows** (needs the GNU-driver `clang++` from
  the LLVM Windows install and a Linux sysroot — e.g. an extracted
  Arch bootstrap tarball — pointed to by `LINUX_SYSROOT`):

  ```powershell
  $env:LINUX_SYSROOT = "C:\sysroot"
  cmake --preset cross-linux-gnu
  cmake --build --preset cross-linux-gnu
  ```

  The binary links the sysroot's glibc/libX11/libGL, so a current
  Arch sysroot produces a binary needing a comparably current glibc.

Or just run `target\release\oneshot.exe`; it appears in the tray. For
autostart without the installer, put a shortcut in `shell:startup`.

### Releasing

Bump `version` in `Cargo.toml`, commit, then tag and push the tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

`.github/workflows/release.yml` fails if the tag doesn't match
`Cargo.toml`, then publishes a GitHub release with `oneshot-setup.exe`,
the portable `oneshot.exe` + `oneshot-config.exe`, `SHA256SUMS.txt`, and
`latest.json` (the manifest the in-app updater polls — its `sha256` is
the installer's).

## Limitations / roadmap

- **X11 only on Linux** (first X screen; the usual XRandR multi-monitor
  setup is one X screen). Wayland has no equivalent global-grab/root-capture
  model and is out of scope for now.
- Linux clipboard offers `TARGETS` + `image/png` only (no `PRIMARY`).
- PNG compression uses the `png` crate's default settings; no CLI control
  over compression level yet.
- Possible speedups not yet done: DXGI desktop duplication on Windows and
  MIT-SHM `GetImage`/`PutImage` on Linux would avoid the remaining copies.
- Possible features not yet done: delayed capture, selection-size label,
  arrow-key nudging, annotation, scrolling capture.
- On Windows, `PrintScreen` may be claimed by the Snipping Tool's
  "use Print Screen to open screen snipping" setting; `Ctrl+Alt+Shift+S`
  is always registered as a fallback.
- On Windows, the Configure… window samples a live desktop capture
  excluded from screen capture, so screenshots (including oneshot's
  own) can't include it — set `ONESHOT_GLASS_ALLOW_CAPTURE=1` when
  launching it to opt out for screenshots/sharing (backdrop then uses
  a masked fallback). The Linux config window has no backdrop capture
  (flat translucent panel instead of the glass shader) and is not
  excluded from screenshots. Its glass sliders live under a collapsed
  "Liquid glass" section (Linux: they only affect the panel's alpha)
  and persist to the `glass.*` values in `config.ini` (defaults:
  blur 25px, refraction 8px, dispersion 0.63, tint 0).
