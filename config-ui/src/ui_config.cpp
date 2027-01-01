#include "ui_config.hpp"

#include <algorithm>
#include <array>
#include <cstring>
#include <utility>

namespace {

void apply_glass_style() {
    // Panels are drawn by the platform glass pass; let them show through.
    ImGuiStyle &style = ImGui::GetStyle();
    style.Colors[ImGuiCol_WindowBg] = ImVec4(0, 0, 0, 0);
    style.Colors[ImGuiCol_ChildBg] = ImVec4(0, 0, 0, 0);
    style.Colors[ImGuiCol_PopupBg] = ImVec4(0.08f, 0.09f, 0.11f, 0.92f);
    style.Colors[ImGuiCol_Border] = ImVec4(1, 1, 1, 0.18f);
    // Base palette for dark backdrops; PushControls() inverts per widget
    // when the desktop behind that widget is bright (see below).
    style.Colors[ImGuiCol_FrameBg] = ImVec4(1, 1, 1, 0.22f);
    style.Colors[ImGuiCol_FrameBgHovered] = ImVec4(1, 1, 1, 0.32f);
    style.Colors[ImGuiCol_FrameBgActive] = ImVec4(1, 1, 1, 0.40f);
    style.Colors[ImGuiCol_Button] = ImVec4(1, 1, 1, 0.20f);
    style.Colors[ImGuiCol_ButtonHovered] = ImVec4(1, 1, 1, 0.32f);
    style.Colors[ImGuiCol_ButtonActive] = ImVec4(1, 1, 1, 0.45f);
    style.Colors[ImGuiCol_Header] = ImVec4(1, 1, 1, 0.18f);
    style.Colors[ImGuiCol_HeaderHovered] = ImVec4(1, 1, 1, 0.28f);
    style.Colors[ImGuiCol_SliderGrab] = ImVec4(1, 1, 1, 0.75f);
    style.Colors[ImGuiCol_SliderGrabActive] = ImVec4(1, 1, 1, 0.95f);
    style.Colors[ImGuiCol_CheckMark] = ImVec4(1, 1, 1, 0.9f);
    style.WindowRounding = 18.0f;
    style.ChildRounding = 14.0f;
    style.FrameRounding = 8.0f;
}

std::string TrimCopy(const std::string &s) {
    const size_t b = s.find_first_not_of(" \t\r\n");
    if (b == std::string::npos) return "";
    const size_t e = s.find_last_not_of(" \t\r\n");
    return s.substr(b, e - b + 1);
}

template <size_t N>
void CopyText(std::array<char, N> &buf, const std::string &text) {
    const size_t n = std::min(text.size(), N - 1);
    std::memcpy(buf.data(), text.data(), n);
    buf[n] = '\0';
}

void CopyToBuf(std::array<char, 96> &buf, const std::string &text) {
    CopyText(buf, text);
}

// ---------------------------------------------------------------------------
// Contrast adaptation: the glass shows the real desktop, so over a white
// backdrop the usual near-white text vanishes. The platform samples the
// desktop luminance behind a widget's rect (backdrop_luma); bright
// regions get a dark palette, dark regions keep the light one. Widget
// fills are translucent, so their alphas are tuned for the result.

constexpr int kControlColorCount = 12;

bool LightAt(const ConfigUiState &state, const ImVec2 &min, const ImVec2 &size) {
    if (!state.backdrop_luma) return false;
    // Expand a little: the glass blurs over ~25px, and text glyphs only
    // cover part of their bounding box.
    const ImVec2 exMin(min.x - 12.0f, min.y - 6.0f);
    const ImVec2 exSize(size.x + 24.0f, size.y + 12.0f);
    return state.backdrop_luma(exMin, exSize) > 0.5f;
}

void PushControls(bool light) {
    const ImVec4 text = light ? ImVec4(0.07f, 0.07f, 0.09f, 1.0f)
                              : ImVec4(0.93f, 0.93f, 0.95f, 1.0f);
    const ImVec4 disabled = light ? ImVec4(0.07f, 0.07f, 0.09f, 0.55f)
                                  : ImVec4(0.93f, 0.93f, 0.95f, 0.50f);
    const ImVec4 frame = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.16f)
                               : ImVec4(1.0f, 1.0f, 1.0f, 0.22f);
    const ImVec4 frameHover = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.24f)
                                    : ImVec4(1.0f, 1.0f, 1.0f, 0.32f);
    const ImVec4 frameActive = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.32f)
                                     : ImVec4(1.0f, 1.0f, 1.0f, 0.40f);
    const ImVec4 button = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.20f)
                                : ImVec4(1.0f, 1.0f, 1.0f, 0.20f);
    const ImVec4 buttonHover = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.30f)
                                     : ImVec4(1.0f, 1.0f, 1.0f, 0.32f);
    const ImVec4 buttonActive = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.40f)
                                      : ImVec4(1.0f, 1.0f, 1.0f, 0.45f);
    const ImVec4 grab = light ? ImVec4(0.07f, 0.07f, 0.09f, 0.80f)
                              : ImVec4(1.0f, 1.0f, 1.0f, 0.75f);
    const ImVec4 grabActive = light ? ImVec4(0.07f, 0.07f, 0.09f, 0.95f)
                                    : ImVec4(1.0f, 1.0f, 1.0f, 0.95f);
    const ImVec4 separator = light ? ImVec4(0.0f, 0.0f, 0.0f, 0.35f)
                                   : ImVec4(1.0f, 1.0f, 1.0f, 0.25f);
    ImGui::PushStyleColor(ImGuiCol_Text, text);
    ImGui::PushStyleColor(ImGuiCol_TextDisabled, disabled);
    ImGui::PushStyleColor(ImGuiCol_FrameBg, frame);
    ImGui::PushStyleColor(ImGuiCol_FrameBgHovered, frameHover);
    ImGui::PushStyleColor(ImGuiCol_FrameBgActive, frameActive);
    ImGui::PushStyleColor(ImGuiCol_Button, button);
    ImGui::PushStyleColor(ImGuiCol_ButtonHovered, buttonHover);
    ImGui::PushStyleColor(ImGuiCol_ButtonActive, buttonActive);
    ImGui::PushStyleColor(ImGuiCol_CheckMark, text);
    ImGui::PushStyleColor(ImGuiCol_SliderGrab, grab);
    ImGui::PushStyleColor(ImGuiCol_SliderGrabActive, grabActive);
    ImGui::PushStyleColor(ImGuiCol_Separator, separator);
}

void PopControls() { ImGui::PopStyleColor(kControlColorCount); }

ImVec2 SmallButtonSize(const char *label) {
    const ImVec2 text = ImGui::CalcTextSize(label);
    const ImVec2 pad = ImGui::GetStyle().FramePadding;
    return ImVec2(text.x + pad.x * 2.0f, ImGui::GetFrameHeight());
}

void DrawSeparator(const ConfigUiState &state) {
    const ImVec2 pos = ImGui::GetCursorScreenPos();
    const ImVec2 size(ImGui::GetContentRegionAvail().x, ImGui::GetTextLineHeight());
    PushControls(LightAt(state, pos, size));
    ImGui::Separator();
    PopControls();
}

// Error/accent text color for the backdrop behind the cursor line.
ImVec4 AccentAt(const ConfigUiState &state, const ImVec4 &onDark, const ImVec4 &onLight,
                const char *text) {
    const ImVec2 pos = ImGui::GetCursorScreenPos();
    return LightAt(state, pos, ImGui::CalcTextSize(text)) ? onLight : onDark;
}

// ---------------------------------------------------------------------------
// Hotkey recording: while a row is capturing, the next non-modifier key
// press (with whatever modifiers are held) becomes its spec, spelled in
// the daemon's --key vocabulary.
//
// Detection polls the physical key state (ConfigUiState::key_down_async:
// GetAsyncKeyState on Windows, XQueryKeymap on Linux) instead of ImGui's
// message-fed key state, deliberately: a combo the daemon currently has
// registered globally (e.g. the default ctrl+alt+shift+s) is eaten by
// the global grab and never delivered to this window as a key event,
// but its physical key state is still visible here. Modifiers are read
// live the same way, so ctrl+alt+shift+s records correctly while held.

enum class CaptureResult { None, Cancelled, Cleared, Captured };

struct Modifiers {
    bool ctrl = false, alt = false, shift = false, super = false;
};

// Key identity throughout the capture logic is the ImGuiKey value; the
// platform callback maps it to whatever its OS polling needs.
bool KeyDownFor(const ConfigUiState &state, ImGuiKey key) {
    if (state.key_down_async) return state.key_down_async(static_cast<int>(key));
    return ImGui::IsKeyDown(key);
}

Modifiers CurrentModifiers(const ConfigUiState &state) {
    const ImGuiIO &io = ImGui::GetIO();
    Modifiers m;
    m.ctrl = io.KeyCtrl || KeyDownFor(state, ImGuiKey_LeftCtrl) ||
             KeyDownFor(state, ImGuiKey_RightCtrl);
    m.alt = io.KeyAlt || KeyDownFor(state, ImGuiKey_LeftAlt) ||
            KeyDownFor(state, ImGuiKey_RightAlt);
    m.shift = io.KeyShift || KeyDownFor(state, ImGuiKey_LeftShift) ||
              KeyDownFor(state, ImGuiKey_RightShift);
    m.super = io.KeySuper || KeyDownFor(state, ImGuiKey_LeftSuper) ||
              KeyDownFor(state, ImGuiKey_RightSuper);
    return m;
}

std::string PendingModifiersText(const ConfigUiState &state) {
    const Modifiers m = CurrentModifiers(state);
    std::string out;
    if (m.ctrl) out += "ctrl+";
    if (m.alt) out += "alt+";
    if (m.shift) out += "shift+";
    if (m.super) out += "super+";
    return out;
}

CaptureResult PollKeyCapture(const ConfigUiState &state, std::string &specOut) {
    struct Candidate {
        ImGuiKey key;
        const char *name;
    };
    static const std::array<Candidate, 65> candidates = [] {
        std::array<Candidate, 65> c{};
        size_t n = 0;
        // One literal per key: pointing into a shared alphabet string
        // would append the whole remaining suffix ("s" -> "stuvwxyz").
        // ImGuiKey letters/digits/F-keys are contiguous enum ranges.
        static const char *letterNames[] = {
            "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m",
            "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z"};
        static const char *digitNames[] = {"0", "1", "2", "3", "4",
                                           "5", "6", "7", "8", "9"};
        for (int i = 0; i < 26; i++)
            c[n++] = {static_cast<ImGuiKey>(ImGuiKey_A + i), letterNames[i]};
        for (int i = 0; i < 10; i++)
            c[n++] = {static_cast<ImGuiKey>(ImGuiKey_0 + i), digitNames[i]};
        static const char *fnames[] = {
            "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
            "f13", "f14", "f15", "f16", "f17", "f18", "f19", "f20", "f21", "f22",
            "f23", "f24"};
        for (int i = 0; i < 24; i++)
            c[n++] = {static_cast<ImGuiKey>(ImGuiKey_F1 + i), fnames[i]};
        c[n++] = {ImGuiKey_PrintScreen, "printscreen"};
        c[n++] = {ImGuiKey_Insert, "insert"};
        c[n++] = {ImGuiKey_Delete, "delete"};
        c[n++] = {ImGuiKey_Home, "home"};
        c[n++] = {ImGuiKey_End, "end"};
        return c;
    }();

    // Edge detection over candidate keys. The baseline frame only
    // snapshots current state, so a key already held when recording
    // starts (e.g. the click's own keystrokes) can't fire instantly.
    static bool prev[ImGuiKey_COUNT] = {};
    static bool haveBaseline = false;
    bool cur[ImGuiKey_COUNT] = {};
    for (const Candidate &c : candidates) cur[c.key] = KeyDownFor(state, c.key);
    cur[ImGuiKey_Escape] = KeyDownFor(state, ImGuiKey_Escape);
    cur[ImGuiKey_Backspace] = KeyDownFor(state, ImGuiKey_Backspace);
    auto commitPrev = [&] {
        for (const Candidate &c : candidates) prev[c.key] = cur[c.key];
        prev[ImGuiKey_Escape] = cur[ImGuiKey_Escape];
        prev[ImGuiKey_Backspace] = cur[ImGuiKey_Backspace];
    };
    if (!haveBaseline) {
        commitPrev();
        haveBaseline = true;
        return CaptureResult::None;
    }
    auto edge = [&](ImGuiKey key) { return cur[key] && !prev[key]; };

    CaptureResult result = CaptureResult::None;
    const Candidate *hit = nullptr;
    if (edge(ImGuiKey_Escape)) {
        result = CaptureResult::Cancelled;
    } else if (edge(ImGuiKey_Backspace)) {
        result = CaptureResult::Cleared;
    } else {
        for (const Candidate &c : candidates) {
            if (edge(c.key)) { hit = &c; break; }
        }
        if (hit) {
            const Modifiers m = CurrentModifiers(state);
            specOut.clear();
            if (m.ctrl) specOut += "ctrl+";
            if (m.alt) specOut += "alt+";
            if (m.shift) specOut += "shift+";
            if (m.super) specOut += "super+";
            specOut += hit->name;
            result = CaptureResult::Captured;
        }
    }
    commitPrev();
    return result;
}

} // namespace

void ConfigUiState::InitFromSettings(const Settings &settings) {
    base = settings;
    hotkey_rows.clear();
    for (const std::string &hk : settings.hotkeys) {
        HotkeyRow row{};
        CopyToBuf(row.buf, hk);
        hotkey_rows.push_back(row);
    }
    if (hotkey_rows.empty()) hotkey_rows.push_back(HotkeyRow{});
    CopyText(save_dir_buf, settings.save_dir);
    autostart = settings.autostart;
    check_updates = settings.check_updates;
    glass = settings.glass;
    capturing_row = -1;
    suppress_escape_close = false;
}

Settings ConfigUiState::BuildSettings() const {
    Settings out = base; // preserves unknown keys
    out.hotkeys.clear();
    for (const HotkeyRow &row : hotkey_rows) {
        const std::string spec = TrimCopy(row.buf.data());
        if (!spec.empty()) out.hotkeys.push_back(spec);
    }
    out.save_dir = TrimCopy(save_dir_buf.data());
    out.autostart = autostart;
    out.check_updates = check_updates;
    out.glass = glass;
    return out;
}

void draw_config_ui(ConfigUiState &state, std::vector<GlassRect> &glass_rects) {
    glass_rects.clear();
    apply_glass_style();

    // Resolve hotkey recording before any widget consumes the keys.
    // An Escape that cancels recording must not fall through to the
    // panel-close Escape check at the bottom of this frame.
    bool esc_consumed_by_capture = false;
    if (state.capturing_row >= 0 &&
        state.capturing_row >= static_cast<int>(state.hotkey_rows.size()))
        state.capturing_row = -1;
    if (state.capturing_row >= 0) {
        std::string captured;
        switch (PollKeyCapture(state, captured)) {
            case CaptureResult::Captured:
                CopyToBuf(state.hotkey_rows[static_cast<size_t>(state.capturing_row)].buf,
                          captured);
                state.capturing_row = -1;
                break;
            case CaptureResult::Cleared:
                state.hotkey_rows[static_cast<size_t>(state.capturing_row)].buf.fill('\0');
                state.capturing_row = -1;
                break;
            case CaptureResult::Cancelled:
                state.capturing_row = -1;
                esc_consumed_by_capture = true;
                // The async poll can see Escape a frame before its
                // WM_KEYDOWN is pumped and reaches ImGui::IsKeyPressed;
                // keep suppressing the panel-close until release.
                state.suppress_escape_close = true;
                break;
            case CaptureResult::None:
                break;
        }
    }

    const ImGuiWindowFlags flags = ImGuiWindowFlags_NoBackground |
                                   ImGuiWindowFlags_NoTitleBar |
                                   ImGuiWindowFlags_NoResize |
                                   ImGuiWindowFlags_NoMove |
                                   ImGuiWindowFlags_NoCollapse |
                                   ImGuiWindowFlags_NoScrollbar;
    ImGui::SetNextWindowPos(ImVec2(kPanelMargin, kPanelMargin), ImGuiCond_Always);
    ImGui::SetNextWindowSize(ImVec2(kPanelWidth, state.panel_height), ImGuiCond_Always);
    if (!ImGui::Begin("oneshot-config", nullptr, flags)) {
        ImGui::End();
        return;
    }

    // Header: title + close button. The window is not draggable: it
    // flies out anchored at the tray and stays put (see windows_main).
    const float closeW = 30.0f;
    const ImVec2 headerPos = ImGui::GetCursorPos();
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        const ImVec2 size(ImGui::CalcTextSize("oneshot configure").x +
                              ImGui::GetStyle().ItemSpacing.x,
                          ImGui::GetTextLineHeight());
        PushControls(LightAt(state, pos, size));
        ImGui::TextUnformatted("oneshot");
        ImGui::SameLine();
        ImGui::TextDisabled("configure");
        PopControls();
    }
    ImGui::SetCursorPos(ImVec2(kPanelWidth - closeW - ImGui::GetStyle().WindowPadding.x,
                               headerPos.y));
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImVec2(closeW, 24.0f)));
        const bool close = ImGui::Button("x", ImVec2(closeW, 24.0f));
        PopControls();
        if (close) state.request_close = true;
    }
    ImGui::SetCursorPosY(headerPos.y + 24.0f + ImGui::GetStyle().ItemSpacing.y);
    DrawSeparator(state);

    // Hotkeys ------------------------------------------------------------
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImGui::CalcTextSize("Hotkeys")));
        ImGui::TextUnformatted("Hotkeys");
        PopControls();
    }
    if (state.capturing_row >= 0) {
        // Live feedback: held modifiers appear as you press them, so
        // ctrl+alt+shift+... builds up visibly before the main key.
        const std::string pending = PendingModifiersText(state);
        const std::string hint = pending.empty()
                                     ? "Press keys. Esc cancels, Backspace clears."
                                     : pending + "\xE2\x80\xA6";
        const ImVec4 color = AccentAt(state, ImVec4(1.0f, 0.70f, 0.35f, 1.0f),
                                      ImVec4(0.80f, 0.35f, 0.05f, 1.0f), hint.c_str());
        ImGui::TextColored(color, "%s", hint.c_str());
    }

    bool any_invalid = false;
    bool any_nonempty = false;
    int remove_index = -1;
    const float rowInputW = 244.0f;
    const float rowButtonH = ImGui::GetFrameHeight();
    for (size_t i = 0; i < state.hotkey_rows.size(); i++) {
        auto &row = state.hotkey_rows[i];
        const bool capturing = state.capturing_row == static_cast<int>(i);
        ImGui::PushID(static_cast<int>(i));

        ImGui::SetNextItemWidth(rowInputW);
        {
            const ImVec2 pos = ImGui::GetCursorScreenPos();
            PushControls(LightAt(state, pos, ImVec2(rowInputW, rowButtonH)));
            ImGui::InputTextWithHint(
                "##hotkey", capturing ? "press keys..." : "ctrl+alt+shift+s",
                row.buf.data(), row.buf.size(),
                capturing ? ImGuiInputTextFlags_ReadOnly : 0);
            PopControls();
        }
        ImGui::SameLine();
        {
            const char *label = capturing ? "..." : "Record";
            const ImVec2 size(64.0f, rowButtonH);
            const ImVec2 pos = ImGui::GetCursorScreenPos();
            PushControls(LightAt(state, pos, size));
            const bool clicked = ImGui::Button(label, size);
            PopControls();
            if (clicked) state.capturing_row = capturing ? -1 : static_cast<int>(i);
        }
        if (state.hotkey_rows.size() > 1) {
            ImGui::SameLine();
            const ImVec2 size = SmallButtonSize("Remove");
            const ImVec2 pos = ImGui::GetCursorScreenPos();
            PushControls(LightAt(state, pos, size));
            const bool clicked = ImGui::Button("Remove", size);
            PopControls();
            if (clicked) remove_index = static_cast<int>(i);
        }

        const std::string spec = TrimCopy(row.buf.data());
        if (!spec.empty()) {
            any_nonempty = true;
            const std::string error = ValidateHotkeySpec(spec);
            if (!error.empty()) {
                any_invalid = true;
                const ImVec4 color = AccentAt(state, ImVec4(1.0f, 0.45f, 0.40f, 1.0f),
                                              ImVec4(0.85f, 0.15f, 0.10f, 1.0f), error.c_str());
                ImGui::TextColored(color, "%s", error.c_str());
            }
        }
        ImGui::PopID();
    }
    if (remove_index >= 0) {
        state.hotkey_rows.erase(state.hotkey_rows.begin() + remove_index);
        if (state.capturing_row == remove_index)
            state.capturing_row = -1;
        else if (state.capturing_row > remove_index)
            state.capturing_row--;
    }
    if (state.hotkey_rows.size() < 4) {
        const ImVec2 size = SmallButtonSize("+ Add hotkey");
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, size));
        const bool clicked = ImGui::Button("+ Add hotkey", size);
        PopControls();
        if (clicked) {
            state.hotkey_rows.push_back(ConfigUiState::HotkeyRow{});
            // Recording straight away: the click-click-press flow is the
            // point of the button.
            state.capturing_row = static_cast<int>(state.hotkey_rows.size()) - 1;
        }
    }

    ImGui::Spacing();
    DrawSeparator(state);

    // Save directory -----------------------------------------------------
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImGui::CalcTextSize("Save directory")));
        ImGui::TextUnformatted("Save directory");
        PopControls();
    }
    ImGui::SetNextItemWidth(300.0f);
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImVec2(300.0f, ImGui::GetFrameHeight())));
#if defined(_WIN32)
        const char *saveDirHint = "C:\\Users\\you\\Pictures\\Screenshots";
#else
        const char *saveDirHint = "/home/you/Pictures/Screenshots";
#endif
        ImGui::InputTextWithHint("##savedir", saveDirHint,
                                 state.save_dir_buf.data(), state.save_dir_buf.size());
        PopControls();
    }
    ImGui::SameLine();
    {
        const ImVec2 size = SmallButtonSize("Browse...");
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, size));
        const bool clicked = ImGui::Button("Browse...", size);
        PopControls();
        if (clicked && state.browse_save_dir) {
            std::string current = state.save_dir_buf.data();
            if (state.browse_save_dir(current)) CopyText(state.save_dir_buf, current);
        }
    }

    ImGui::Spacing();
    auto drawCheckbox = [&state](const char *label, bool *value) {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        const ImVec2 size(ImGui::CalcTextSize(label).x + ImGui::GetFrameHeight(),
                          ImGui::GetTextLineHeightWithSpacing());
        PushControls(LightAt(state, pos, size));
        ImGui::Checkbox(label, value);
        PopControls();
    };
#if defined(_WIN32)
    drawCheckbox("Start with Windows", &state.autostart);
#else
    drawCheckbox("Start on login (systemd --user)", &state.autostart);
#endif
    drawCheckbox("Check for updates daily", &state.check_updates);
    if (!state.check_updates) {
#if defined(_WIN32)
        const char *hint = "Off also hides the tray menu item.";
#else
        const char *hint = "Update checks are Windows-only; ignored on Linux.";
#endif
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImGui::CalcTextSize(hint)));
        ImGui::TextDisabled("%s", hint);
        PopControls();
    }

    // Liquid-glass tuning, tucked under a collapsed tree node so the
    // common path stays short. Defaults: blur 25, refraction 8,
    // dispersion 0.63, tint 0 (see GlassStyle in config_file.hpp).
    DrawSeparator(state);
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        const ImVec2 size(ImGui::GetContentRegionAvail().x, ImGui::GetTextLineHeight());
        PushControls(LightAt(state, pos, size));
        state.glass_open = ImGui::CollapsingHeader("Liquid glass");
        PopControls();
    }
    if (state.glass_open) {
        auto drawSlider = [&state](const char *label, float *value, float lo, float hi,
                                   const char *format) {
            const ImVec2 pos = ImGui::GetCursorScreenPos();
            const ImVec2 size(ImGui::GetContentRegionAvail().x, ImGui::GetFrameHeight());
            PushControls(LightAt(state, pos, size));
            ImGui::SliderFloat(label, value, lo, hi, format);
            PopControls();
        };
        drawSlider("Blur radius", &state.glass.blur_radius_px, 0.0f, 64.0f, "%.0f px");
        drawSlider("Refraction", &state.glass.refraction_px, 0.0f, 40.0f, "%.0f px");
        drawSlider("Dispersion", &state.glass.dispersion, 0.0f, 2.0f, "%.2f");
        drawSlider("Tint", &state.glass.tint_alpha, 0.0f, 0.5f, "%.2f");
    }
    // The platform resizes the window to this height (bottom-anchored
    // at the tray) from the next frame on.
    state.panel_height =
        state.glass_open ? kPanelHeightExpanded : kPanelHeightCollapsed;

    if (!state.status_error.empty()) {
        const ImVec4 color = AccentAt(state, ImVec4(1.0f, 0.45f, 0.40f, 1.0f),
                                      ImVec4(0.85f, 0.15f, 0.10f, 1.0f),
                                      state.status_error.c_str());
        ImGui::TextColored(color, "%s", state.status_error.c_str());
    }

    DrawSeparator(state);
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImVec2(110.0f, 28.0f)));
        const bool save = ImGui::Button("Save", ImVec2(110.0f, 28.0f));
        PopControls();
        if (save) {
            if (any_invalid || !any_nonempty) {
                state.status_error = any_nonempty
                                         ? "Fix the hotkey above, then Save."
                                         : "Add at least one hotkey, then Save.";
            } else if (state.apply_and_save) {
                std::string error;
                if (state.apply_and_save(state.BuildSettings(), error)) {
                    state.request_close = true;
                } else {
                    state.status_error = error;
                }
            }
        }
    }
    ImGui::SameLine();
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImVec2(110.0f, 28.0f)));
        const bool cancel = ImGui::Button("Cancel", ImVec2(110.0f, 28.0f));
        PopControls();
        if (cancel) state.request_close = true;
    }

    // Esc closes the panel (but not while recording a hotkey, not on
    // the frame where Escape cancelled recording, not while the
    // cancelled Escape is still travelling through the message queue,
    // and not while a text field is capturing keys). repeat=false
    // matters: with the default, IsKeyPressed stays true on every
    // frame the key is held.
    if (state.suppress_escape_close && !esc_consumed_by_capture &&
        !ImGui::IsKeyDown(ImGuiKey_Escape))
        state.suppress_escape_close = false;
    if (ImGui::IsWindowFocused() && !ImGui::GetIO().WantCaptureKeyboard &&
        state.capturing_row < 0 && !esc_consumed_by_capture &&
        !state.suppress_escape_close &&
        ImGui::IsKeyPressed(ImGuiKey_Escape, false))
        state.request_close = true;

    glass_rects.push_back(GlassRect{ImGui::GetWindowPos(), ImGui::GetWindowSize(), 18.0f});
    ImGui::End();
}
