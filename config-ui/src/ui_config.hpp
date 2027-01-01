#pragma once

#include "config_file.hpp"
#include "imgui.h"

#include <array>
#include <functional>
#include <string>
#include <vector>

// A glass panel rectangle, filled in by draw_config_ui(). The platform
// layer draws the liquid-glass shader into it before rendering ImGui,
// so the ImGui window itself stays transparent (as in ../imguiglass).
struct GlassRect {
    ImVec2 min;
    ImVec2 size;
    float radius = 18.0f;
};

inline constexpr float kPanelMargin = 24.0f; // glass shadow room around the panel
inline constexpr float kPanelWidth = 440.0f;
// Panel heights for the collapsed / expanded "Liquid glass" section.
// The platform window is resized (bottom-anchored) to match, so the
// section's tree state lives in ConfigUiState::panel_height.
inline constexpr float kPanelHeightCollapsed = 372.0f;
// Collapsed + the glass section's measured content height (~92px of
// sliders/header), so the buttons below it stay at the same screen
// position whether the tree is open or closed.
inline constexpr float kPanelHeightExpanded = 472.0f;

// Editable state for the one settings panel. Hotkey rows are fixed-size
// char buffers because that is what ImGui::InputText edits in place.
struct ConfigUiState {
    struct HotkeyRow {
        std::array<char, 96> buf{};
    };
    std::vector<HotkeyRow> hotkey_rows;
    std::array<char, 1024> save_dir_buf{};

    bool autostart = false;
    bool check_updates = true;
    GlassStyle glass; // live-edited by the sliders; synced back each frame
    bool glass_open = false; // "Liquid glass" tree node expanded?
    float panel_height = kPanelHeightCollapsed; // for the platform resize

    bool request_close = false;
    std::string status_error; // save failure, shown above the buttons

    int capturing_row = -1; // hotkey row recording a key press, or -1
    bool suppress_escape_close = false; // Esc cancelled a recording; ignore
                                        // its (possibly next-frame) keydown
                                        // until the key is seen released

    // Loaded settings kept for the unknown-key preservation in Settings.
    Settings base;

    // Platform services supplied by the platform main (windows_main.cpp
    // on Windows, linux_main.cpp on Linux).
    // Mean sRGB luminance (0..1) of the desktop behind a client-space
    // rect; drives per-widget light/dark text inversion. Unset = dark.
    std::function<float(const ImVec2 &, const ImVec2 &)> backdrop_luma;
    std::function<bool(std::string &)> browse_save_dir; // in/out path text
    std::function<bool(const Settings &, std::string &)> apply_and_save;
    // Physical down-state of a key, by ImGuiKey value, polled directly
    // from the OS (GetAsyncKeyState on Windows, XQueryKeymap on Linux)
    // for hotkey recording: a combo the daemon has grabbed globally is
    // eaten by the grab and never arrives as a window key event, but
    // its physical state is still visible. Unset = fall back to
    // ImGui's own key state.
    std::function<bool(int)> key_down_async;

    void InitFromSettings(const Settings &settings);
    Settings BuildSettings() const; // UI fields folded back into base
};

// Draw the settings panel at the fixed position/size the platform
// window was created with. Sets state.request_close on Save (after a
// successful apply), Cancel, the header ×, or Esc while focused.
void draw_config_ui(ConfigUiState &state, std::vector<GlassRect> &glass_rects);
