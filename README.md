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
opens a separate liquid-glass settings window (`oneshot-config.exe`, shipped
next to `oneshot.exe` by the installer) for the hotkeys, save directory,
update checks, and autostart; saving there reloads the running daemon live.
On Linux it runs as a background daemon.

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
command-line flags override the file. On Windows the daemon re-reads it
live when the Configure… window saves; on Linux (where the editor doesn't
run) restart the daemon to apply edits.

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
  APIs used), raw libxcb FFI on Linux. Everything the hot path needs (window
  classes, tray icon, atoms, keycode map) is created once at startup.
- **Capture never touches client RAM on the display path.**
  Windows: `BitBlt` screen → GDI bitmap → overlay paints from that bitmap.
  Linux: the `xcb_get_image` reply allocation *is* the frame buffer and is
  handed straight to `xcb_put_image`, tiled under the 256 KiB request size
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

Needs a Rust toolchain, a C linker, and libxcb development files to link
(only the runtime `libxcb.so.1` is needed afterwards), e.g.
`sudo apt install cargo libxcb1-dev` or `sudo dnf install libxcb-devel`.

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

### Windows

For end users, the installer above. From source, `cargo build --release`
produces just the daemon; the Configure… window is a separate C++ binary
under `config-ui\` (CMake + MSVC, adapted from the sibling
`../imguiglass` proof of concept):

```powershell
cmake -S config-ui -B target\config-ui
cmake --build target\config-ui --config Release
copy target\config-ui\bin\oneshot-config.exe target\release\
```

`installer\build.ps1` runs both builds. The same build plus
[Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install
JRSoftware.InnoSetup`) produces `target\installer\oneshot-setup.exe`:

```powershell
.\installer\build.ps1            # cargo build --release + installer
.\installer\build.ps1 -SkipCargoBuild
```

Every push runs CI (`.github/workflows/ci.yml`): tests, release build,
installer compile, and the setup/portable exes as a workflow artifact.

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
- The Configure… window (`oneshot-config.exe`, Windows only) samples a
  live desktop capture excluded from screen capture, so screenshots
  (including oneshot's own) can't include it — set
  `ONESHOT_GLASS_ALLOW_CAPTURE=1` when launching it to opt out for
  screenshots/sharing (backdrop then uses a masked fallback). Its glass sliders live
  under a collapsed "Liquid glass" section and persist to the `glass.*`
  values in `config.ini` (defaults: blur 25px, refraction 8px,
  dispersion 0.63, tint 0).
