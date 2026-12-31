#pragma once

// The persisted-configuration layer shared with the oneshot daemon:
// reads/writes %LOCALAPPDATA%\oneshot\config.ini, a flat `key = value`
// text format (with `#` comments). The daemon (src/config.rs) parses
// the same file, so keep the key names and ranges in sync there.

#include <string>
#include <utility>
#include <vector>

// Liquid-glass appearance of this window. The defaults are the
// preferred look; the values live in the config file and are edited
// from the "Liquid glass" section of the settings panel.
struct GlassStyle {
    float blur_radius_px = 25.0f;
    float refraction_px = 8.0f;
    float dispersion = 0.63f;
    float tint_alpha = 0.0f;
};

struct Settings {
    std::vector<std::string> hotkeys; // spec strings, e.g. "ctrl+alt+shift+s"
    std::string save_dir;             // initial Ctrl+S dialog directory
    bool autostart = false;           // HKCU Run key (see ApplyAutostart)
    bool check_updates = true;        // daily background update check
    GlassStyle glass;
    // Keys this build doesn't understand, preserved verbatim across a
    // save so hand-edits and future settings survive the editor.
    std::vector<std::pair<std::string, std::string>> extra;
};

// %LOCALAPPDATA%\oneshot\config.ini (ANSI paths, like the rest of the UI).
std::string ConfigFilePath();

// LoadSettings with file values layered over built-in defaults
// (default hotkeys, Pictures\Screenshots, update checks on, autostart
// from the current Run-key state). A missing file is not an error.
Settings LoadSettings(const std::string &path);

// Write all settings (plus preserved unknown keys) atomically:
// config.ini.tmp, then a replacing move over config.ini.
bool SaveSettings(const std::string &path, const Settings &settings);

// Full save path used by the UI's Save button: persist the file, apply
// the autostart Run value, then tell a running daemon to reload.
// `error` is a user-facing message on failure.
bool ApplyAndPersist(const Settings &settings, const std::string &path,
                     std::string &error);

// HKCU\Software\Microsoft\Windows\CurrentVersion\Run "oneshot" pointing
// at the oneshot.exe next to this binary.
bool ReadAutostartRegistry();
bool ApplyAutostart(bool on, std::string &error);

// Post WM_RELOAD_CONFIG (WM_USER + 101, must match windows.rs) to the
// daemon's tray window (class "OneShot.Tray"), if it is running.
void PostReloadToDaemon();

// Validate a hotkey spec with the same rules as the daemon's
// --key parser. Returns "" when valid, else a short reason.
std::string ValidateHotkeySpec(const std::string &spec);
