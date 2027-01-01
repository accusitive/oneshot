#pragma once

#include "config_file.hpp"
#include "imgui.h"
#include "recent_screenshots.hpp"

#include <array>
#include <cstdint>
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
// Initial panel heights (before the first frame's measured height
// replaces them; see draw_config_ui). Collapsed assumes the recent-
// screenshots strip open and the "Liquid glass" tree closed.
inline constexpr float kPanelHeightCollapsed = 560.0f;
// Collapsed + the glass sliders (~100px), so the buttons below stay
// at the same screen position whether the tree is open or closed.
inline constexpr float kPanelHeightExpanded = 660.0f;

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

    // Recent-screenshots panel services, supplied by the platform
    // main. create/destroy_texture make GPU thumbnails from decoded
    // RGBA (DX11 shader-resource views on Windows, GL textures on
    // Linux) and are only ever called on the rendering thread, a
    // bounded number per frame. copy_screenshot is handed to the
    // worker thread (see RecentScreenshots::CopyFn), so it may do
    // file I/O and decoding. reveal_screenshot shows the file in the
    // OS file manager and is called from the UI thread.
    std::function<ImTextureID(int, int, const void *)> create_texture;
    std::function<void(ImTextureID)> destroy_texture;
    RecentScreenshots::CopyFn copy_screenshot;
    std::function<bool(const std::string &, std::string &)> reveal_screenshot;
    // Begin a native drag of the image file out of the panel (so it
    // can be dropped on Telegram/Discord/Explorer...). Called on
    // the UI thread once a thumbnail press turns into a drag past
    // the threshold; runs the OS drag loop, so it only returns
    // when the drag ends. Unset on platforms without drag-out.
    std::function<void(const std::string &)> drag_image_out;

    // One row of the filmstrip. `pending_rgba` holds a decoded
    // thumbnail waiting for its per-frame upload slot.
    struct RecentEntry {
        ScreenshotEntryInfo info;
        ImTextureID texture = 0;
        int orig_w = 0, orig_h = 0;
        int tex_w = 0, tex_h = 0;
        bool failed = false; // decode failed; show a placeholder tile
        std::vector<uint8_t> pending_rgba;
        int pending_w = 0, pending_h = 0;
    };

    RecentScreenshots recent; // worker-thread engine; never blocks us
    std::vector<RecentEntry> recent_entries;
    bool recent_open = true;
    bool recent_scanned = false;   // at least one scan result applied
    bool recent_dir_exists = false;
    std::string recent_dir;        // directory recent_entries came from
    double recent_last_scan = -1.0; // ImGui time of last applied scan
    std::string recent_pending_dir; // save-dir text being debounced
    double recent_pending_since = 0.0;
    bool recent_scan_outstanding = false;
    bool recent_reset_scroll = false;
    int recent_visible_first = -1, recent_visible_last = -1;
    float recent_scroll_target = -1.0f; // smooth-scroll destination
    float recent_scroll_applied = -1.0f; // last scroll X we set/synced
    bool recent_copy_pending = false;
    int recent_press_index = -1; // cell a left press started on, or -1
    ImVec2 recent_press_start{}; // mouse position at that press
    bool recent_external_dragging = false; // native drag already launched
    std::string recent_status; // transient copy feedback under the strip
    bool recent_status_ok = false;
    double recent_status_until = 0.0;

    void InitFromSettings(const Settings &settings);
    Settings BuildSettings() const; // UI fields folded back into base
    // Destroy every thumbnail texture. Call before the renderer's
    // context/device goes away (the platform mains do this at exit).
    void ReleaseRecentTextures();
};

// Draw the settings panel at the fixed position/size the platform
// window was created with. Sets state.request_close on Save (after a
// successful apply), Cancel, the header ×, or Esc while focused.
void draw_config_ui(ConfigUiState &state, std::vector<GlassRect> &glass_rects);
