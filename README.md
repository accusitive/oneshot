# oneshot

A super fast, lightweight screenshot tool for Windows and X11/Linux.

Press a global hotkey → a fullscreen overlay of your whole desktop appears
instantly → drag to select a region →

| Key              | Action                                             |
|------------------|----------------------------------------------------|
| `Enter` / `Ctrl+C` | Copy the selection (or full screen) to the clipboard |
| `Ctrl+S`         | Save the selection as PNG                          |
| `Esc`            | Cancel                                             |
| Right-click      | Clear the selection (again to cancel)              |

On Windows it lives in the system tray (double-click the tray icon, or use
its menu to screenshot/quit). On Linux it runs as a background daemon.

**Default hotkeys:** `PrintScreen` and `Ctrl+Alt+Shift+S`.
Override with `--key`, e.g. `--key super+shift+s`.

```sh
oneshot [--key <spec>] [--save-dir <dir>] [--daemonize]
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

Run `oneshot.exe`; it appears in the tray. For autostart, put a shortcut in
`shell:startup`.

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
