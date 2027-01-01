#include "ui_config.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstring>
#include <unordered_map>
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
// Recent screenshots: a filmstrip of thumbnails from the save
// directory. Every filesystem touch (listing, decoding, clipboard
// preparation) runs on the RecentScreenshots worker thread; this
// side only drains finished results, uploads at most a few textures
// per frame, and draws the cells near the viewport.

constexpr int kMaxRecentTextures = 64;
constexpr int kUploadsPerFrame = 4;
constexpr float kRecentCellW = 112.0f;
constexpr float kRecentCellGap = 8.0f;
constexpr float kRecentImgH = 63.0f;

void DestroyEntryTexture(ConfigUiState &state, ConfigUiState::RecentEntry &entry) {
    if (entry.texture && state.destroy_texture) state.destroy_texture(entry.texture);
    entry.texture = 0;
    entry.tex_w = entry.tex_h = 0;
}

std::string EffectiveRecentDir(const ConfigUiState &state) {
    std::string dir = TrimCopy(state.save_dir_buf.data());
    return dir.empty() ? state.base.save_dir : dir;
}

void EvictRecentTexturesIfNeeded(ConfigUiState &state) {
    int count = 0;
    for (const auto &e : state.recent_entries)
        if (e.texture) count++;
    const int center = state.recent_visible_first >= 0
                           ? (state.recent_visible_first + state.recent_visible_last) / 2
                           : 0;
    while (count >= kMaxRecentTextures) {
        int best = -1, bestDist = -1;
        for (size_t i = 0; i < state.recent_entries.size(); i++) {
            const auto &e = state.recent_entries[i];
            if (!e.texture) continue;
            if (static_cast<int>(i) >= state.recent_visible_first &&
                static_cast<int>(i) <= state.recent_visible_last)
                continue; // never evict what's on screen
            const int dist = std::abs(static_cast<int>(i) - center);
            if (dist > bestDist) {
                bestDist = dist;
                best = static_cast<int>(i);
            }
        }
        if (best < 0) break;
        auto &victim = state.recent_entries[static_cast<size_t>(best)];
        state.recent.ForgetThumbnail(victim.info.path); // allow re-decode
        DestroyEntryTexture(state, victim);
        count--;
    }
}

// Drain worker results and trigger scans. Runs before any widget is
// drawn this frame; all work here is bounded and I/O-free.
void PollRecentScreenshots(ConfigUiState &state) {
    const double now = ImGui::GetTime();
    const std::string effDir = EffectiveRecentDir(state);

    // Scan triggering: debounced directory changes, then a periodic
    // rescan (5s) while open so shots taken/saved meanwhile appear.
    if (effDir != state.recent_pending_dir) {
        state.recent_pending_dir = effDir;
        state.recent_pending_since = now;
    }
    const bool settled =
        !state.recent_scanned || (now - state.recent_pending_since >= 0.4);
    if (!effDir.empty() && !state.recent_scan_outstanding && settled &&
        (effDir != state.recent_dir ||
         (state.recent_open && now - state.recent_last_scan >= 5.0))) {
        state.recent.RequestScan(effDir);
        state.recent_scan_outstanding = true;
    }

    // Apply scan results, merging by path so surviving entries keep
    // their uploaded textures across rescans.
    RecentScreenshots::ScanResult scan;
    while (state.recent.PollScan(scan)) {
        state.recent_scan_outstanding = false;
        if (scan.dir != effDir) continue; // stale: dir changed meanwhile
        std::unordered_map<std::string, size_t> oldIndex;
        for (size_t i = 0; i < state.recent_entries.size(); i++)
            oldIndex[state.recent_entries[i].info.path] = i;
        std::vector<char> carried(state.recent_entries.size(), 0);
        std::vector<ConfigUiState::RecentEntry> fresh;
        fresh.reserve(scan.entries.size());
        for (const ScreenshotEntryInfo &info : scan.entries) {
            const auto it = oldIndex.find(info.path);
            if (it != oldIndex.end() && !carried[it->second]) {
                carried[it->second] = 1;
                ConfigUiState::RecentEntry entry = std::move(state.recent_entries[it->second]);
                // A changed file (e.g. one still being written when
                // its first decode failed) gets another chance.
                if (entry.info.size != info.size || entry.info.mtime != info.mtime)
                    entry.failed = false;
                entry.info = info;
                fresh.push_back(std::move(entry));
            } else {
                ConfigUiState::RecentEntry entry;
                entry.info = info;
                fresh.push_back(std::move(entry));
            }
        }
        for (size_t i = 0; i < state.recent_entries.size(); i++)
            if (!carried[i]) DestroyEntryTexture(state, state.recent_entries[i]);
        const bool dirChanged = scan.dir != state.recent_dir;
        state.recent_entries = std::move(fresh);
        state.recent_dir = scan.dir;
        state.recent_dir_exists = scan.dir_exists;
        state.recent_scanned = true;
        state.recent_last_scan = now;
        if (dirChanged) {
            state.recent_reset_scroll = true;
            state.recent_scroll_target = -1.0f;
            state.recent_scroll_applied = -1.0f;
        }
    }

    // Thumbnail results land as pending pixels on their entries.
    RecentScreenshots::ThumbResult thumb;
    std::unordered_map<std::string, size_t> index;
    bool haveIndex = false;
    while (state.recent.PollThumb(thumb)) {
        if (!haveIndex) {
            haveIndex = true;
            for (size_t i = 0; i < state.recent_entries.size(); i++)
                index[state.recent_entries[i].info.path] = i;
        }
        const auto it = index.find(thumb.path);
        if (it == index.end()) continue; // file vanished in a rescan
        ConfigUiState::RecentEntry &entry = state.recent_entries[it->second];
        if (thumb.ok) {
            entry.orig_w = thumb.width;
            entry.orig_h = thumb.height;
            // A duplicate delivery (requested set was cleared by a
            // rescan mid-decode) must not strand pixels on an entry
            // that already has its texture.
            if (!entry.texture) {
                entry.pending_w = thumb.thumb_w;
                entry.pending_h = thumb.thumb_h;
                entry.pending_rgba = std::move(thumb.rgba);
            }
            entry.failed = false;
        } else {
            entry.failed = true;
            entry.pending_rgba.clear();
            entry.pending_w = entry.pending_h = 0;
        }
    }

    // Copy feedback from the worker.
    RecentScreenshots::CopyResult copy;
    while (state.recent.PollCopy(copy)) {
        state.recent_copy_pending = false;
        if (copy.ok) {
            state.recent_status = "Copied to clipboard";
            state.recent_status_ok = true;
            state.recent_status_until = now + 3.5;
        } else {
            state.recent_status = copy.error.empty() ? "Copy failed." : copy.error;
            state.recent_status_ok = false;
            state.recent_status_until = now + 6.0;
        }
    }

    // Upload a bounded number of decoded thumbnails this frame;
    // texture creation is the only GPU work and it stays off the
    // critical path by being spread across frames.
    int uploads = 0;
    for (auto &entry : state.recent_entries) {
        if (uploads >= kUploadsPerFrame) break;
        if (entry.pending_rgba.empty() || entry.texture) continue;
        if (!state.create_texture) {
            entry.failed = true;
            entry.pending_rgba.clear();
            continue;
        }
        EvictRecentTexturesIfNeeded(state);
        entry.texture = state.create_texture(entry.pending_w, entry.pending_h,
                                             entry.pending_rgba.data());
        if (!entry.texture) entry.failed = true; // GPU rejected it; show tile
        entry.tex_w = entry.pending_w;
        entry.tex_h = entry.pending_h;
        std::vector<uint8_t>().swap(entry.pending_rgba);
        entry.pending_w = entry.pending_h = 0;
        uploads++;
    }
}

std::string EllipsizeToWidth(const std::string &text, float maxWidth) {
    if (ImGui::CalcTextSize(text.c_str()).x <= maxWidth) return text;
    std::string out = text;
    while (!out.empty() && ImGui::CalcTextSize((out + "...").c_str()).x > maxWidth)
        out.pop_back();
    return out + "...";
}

// "oneshot-20261224-203033.png" -> "2026-12-24 20:30:33"; other names
// pass through unchanged (the caller ellipsizes to the cell width).
std::string RecentDisplayName(const std::string &filename) {
    const std::string prefix = "oneshot-";
    if (filename.rfind(prefix, 0) == 0 && filename.size() == prefix.size() + 15 + 4 &&
        filename.compare(filename.size() - 4, 4, ".png") == 0) {
        const std::string s = filename.substr(prefix.size(), 15);
        return s.substr(0, 4) + "-" + s.substr(4, 2) + "-" + s.substr(6, 2) + " " +
               s.substr(9, 2) + ":" + s.substr(11, 2) + ":" + s.substr(13, 2);
    }
    return filename;
}

std::string FormatFileSize(uint64_t size) {
    char buf[40];
    if (size >= 1024 * 1024)
        std::snprintf(buf, sizeof(buf), "%.1f MB", static_cast<double>(size) / (1024 * 1024));
    else if (size >= 1024)
        std::snprintf(buf, sizeof(buf), "%.1f KB", static_cast<double>(size) / 1024);
    else
        std::snprintf(buf, sizeof(buf), "%llu B", static_cast<unsigned long long>(size));
    return buf;
}

void DrawRecentScreenshots(ConfigUiState &state) {
    ImGui::Spacing();
    DrawSeparator(state);

    const std::string effDir = EffectiveRecentDir(state);
    const float refreshW = SmallButtonSize("Refresh").x;
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        const ImVec2 size(ImGui::CalcTextSize("Recent screenshots").x +
                              ImGui::GetFrameHeight(),
                          ImGui::GetTextLineHeight());
        PushControls(LightAt(state, pos, size));
        // recent_open defaults to true; ImGui's own tree state defaults
        // to closed, so seed it once (later frames keep the user's).
        ImGui::SetNextItemOpen(state.recent_open, ImGuiCond_Once);
        state.recent_open = ImGui::CollapsingHeader("Recent screenshots");
        PopControls();
    }
    ImGui::SameLine();
    ImGui::SetCursorPosX(ImGui::GetWindowWidth() - ImGui::GetStyle().WindowPadding.x -
                         refreshW);
    {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImVec2(refreshW, ImGui::GetFrameHeight())));
        const bool clicked = ImGui::Button("Refresh", ImVec2(refreshW, 0.0f));
        PopControls();
        if (clicked && !effDir.empty()) {
            state.recent.RequestScan(effDir);
            state.recent_scan_outstanding = true;
        }
    }
    if (!state.recent_open) {
        state.recent_visible_first = state.recent_visible_last = -1;
        return;
    }

    auto drawDisabledLine = [&state](const std::string &text) {
        const ImVec2 pos = ImGui::GetCursorScreenPos();
        PushControls(LightAt(state, pos, ImGui::CalcTextSize(text.c_str())));
        ImGui::TextDisabled("%s", text.c_str());
        PopControls();
    };

    if (effDir.empty()) {
        drawDisabledLine("Set a save directory above to see recent screenshots.");
        return;
    }
    if (!state.recent_scanned) {
        drawDisabledLine("Looking for screenshots...");
        return;
    }
    if (state.recent_entries.empty()) {
        if (!state.recent_dir_exists) {
            drawDisabledLine("Save folder doesn't exist yet:");
            const float w = ImGui::GetContentRegionAvail().x;
            drawDisabledLine(EllipsizeToWidth(effDir, w));
        } else {
            drawDisabledLine("No PNG screenshots in this folder yet.");
            const float w = ImGui::GetContentRegionAvail().x;
            drawDisabledLine(EllipsizeToWidth(effDir, w));
        }
        return;
    }

    const float captionH = ImGui::GetTextLineHeightWithSpacing() * 2.0f;
    const float cellH = kRecentImgH + 2.0f + captionH;
    const float stripH = cellH + 16.0f;
    const float stride = kRecentCellW + kRecentCellGap;
    const int count = static_cast<int>(state.recent_entries.size());

    ImGui::PushStyleVar(ImGuiStyleVar_WindowPadding, ImVec2(8.0f, 8.0f));
    ImGui::PushStyleVar(ImGuiStyleVar_ScrollbarSize, 10.0f);
    if (!ImGui::BeginChild("##recentstrip", ImVec2(-1.0f, stripH),
                           ImGuiChildFlags_Borders,
                           ImGuiWindowFlags_HorizontalScrollbar)) {
        ImGui::EndChild();
        ImGui::PopStyleVar(2);
        return;
    }

    if (state.recent_reset_scroll) {
        ImGui::SetScrollX(0.0f);
        state.recent_scroll_target = -1.0f;
        state.recent_scroll_applied = 0.0f;
        state.recent_reset_scroll = false;
    }

    // Smooth wheel scrolling: wheel input moves a target, the actual
    // scroll eases toward it. Grabbing the scrollbar resyncs instantly.
    {
        const float scrollX0 = ImGui::GetScrollX();
        const float maxX = ImGui::GetScrollMaxX();
        if (state.recent_scroll_applied < 0.0f)
            state.recent_scroll_applied = scrollX0;
        if (std::fabs(scrollX0 - state.recent_scroll_applied) > 1.0f) {
            state.recent_scroll_target = scrollX0;
            state.recent_scroll_applied = scrollX0;
        }
        const ImGuiIO &io = ImGui::GetIO();
        if (ImGui::IsWindowHovered()) {
            // Shift+wheel is normalized into MouseWheelH by ImGui, so
            // plain wheel and trackpad horizontal scrolls both land here.
            const float wheel = io.MouseWheelH + io.MouseWheel;
            if (wheel != 0.0f) {
                const float base = state.recent_scroll_target >= 0.0f
                                       ? state.recent_scroll_target
                                       : scrollX0;
                state.recent_scroll_target =
                    std::clamp(base - wheel * 72.0f, 0.0f, maxX);
            }
        }
        if (state.recent_scroll_target >= 0.0f) {
            const float diff = state.recent_scroll_target - scrollX0;
            const float step = diff * (1.0f - std::exp(-io.DeltaTime * 14.0f));
            if (std::fabs(diff) < 0.5f || std::fabs(step) < 0.01f) {
                ImGui::SetScrollX(state.recent_scroll_target);
                state.recent_scroll_applied = state.recent_scroll_target;
                state.recent_scroll_target = -1.0f;
            } else {
                const float next = scrollX0 + step;
                ImGui::SetScrollX(next);
                state.recent_scroll_applied = next;
            }
        }
    }

    const float scrollX = ImGui::GetScrollX();
    const float availW = ImGui::GetContentRegionAvail().x;
    const int first = std::clamp(static_cast<int>(scrollX / stride) - 2, 0, count - 1);
    const int last = std::clamp(static_cast<int>((scrollX + availW) / stride) + 2, first,
                                count - 1);
    state.recent_visible_first = first;
    state.recent_visible_last = last;

    // Ask the worker for visible thumbnails we don't have yet,
    // nearest the viewport first (plain left-to-right order here).
    for (int i = first; i <= last; i++) {
        ConfigUiState::RecentEntry &entry = state.recent_entries[static_cast<size_t>(i)];
        if (!entry.texture && !entry.failed && entry.pending_rgba.empty())
            state.recent.RequestThumbnail(entry.info.path);
    }

    const ImVec2 origin = ImGui::GetCursorPos();
    const ImVec2 stripMin = ImGui::GetWindowPos();
    const bool light = LightAt(state, stripMin, ImVec2(ImGui::GetWindowWidth(), stripH));
    const ImVec4 cellBg = light ? ImVec4(0.05f, 0.05f, 0.07f, 0.10f)
                                : ImVec4(1.0f, 1.0f, 1.0f, 0.10f);
    const ImU32 cellBgU32 = ImGui::ColorConvertFloat4ToU32(cellBg);
    const ImU32 placeholderU32 = ImGui::ColorConvertFloat4ToU32(
        light ? ImVec4(0.07f, 0.07f, 0.09f, 0.65f) : ImVec4(0.93f, 0.93f, 0.95f, 0.65f));
    const double now = ImGui::GetTime();
    ImDrawList *dl = ImGui::GetWindowDrawList();

    PushControls(light);
    for (int i = first; i <= last; i++) {
        ConfigUiState::RecentEntry &entry = state.recent_entries[static_cast<size_t>(i)];
        const float cellX = origin.x + static_cast<float>(i) * stride;
        ImGui::PushID(i);
        ImGui::SetCursorPos(ImVec2(cellX, origin.y));
        const ImVec2 cellMin = ImGui::GetCursorScreenPos();
        dl->AddRectFilled(cellMin, ImVec2(cellMin.x + kRecentCellW, cellMin.y + cellH),
                          cellBgU32, 8.0f);

        ImGui::InvisibleButton("##cell", ImVec2(kRecentCellW, cellH));
        const bool hovered = ImGui::IsItemHovered();

        // Drag-out: a left press on the cell that moves past a small
        // threshold hands the file to the platform's native drag
        // loop (Telegram/Discord/Explorer targets accept it).
        if (ImGui::IsItemActivated()) {
            state.recent_press_index = i;
            state.recent_press_start = ImGui::GetIO().MousePos;
            state.recent_external_dragging = false;
        }
        if (hovered && state.drag_image_out)
            ImGui::SetMouseCursor(ImGuiMouseCursor_Hand);
        if (state.drag_image_out && state.recent_press_index == i &&
            ImGui::IsItemActive() && !state.recent_external_dragging) {
            const ImVec2 delta(ImGui::GetIO().MousePos.x - state.recent_press_start.x,
                               ImGui::GetIO().MousePos.y - state.recent_press_start.y);
            if (std::sqrt(delta.x * delta.x + delta.y * delta.y) > 8.0f) {
                state.recent_external_dragging = true;
                state.drag_image_out(entry.info.path);
            }
        }

        if (ImGui::BeginPopupContextItem("##shotctx")) {
            if (ImGui::MenuItem("Copy image")) {
                state.recent.RequestCopy(entry.info.path);
                state.recent_copy_pending = true;
            }
#if defined(_WIN32)
            const char *revealLabel = "Show in Explorer";
#else
            const char *revealLabel = "Show in file manager";
#endif
            if (ImGui::MenuItem(revealLabel) && state.reveal_screenshot) {
                std::string error;
                if (!state.reveal_screenshot(entry.info.path, error)) {
                    state.recent_status =
                        error.empty() ? "Couldn't open the file manager." : error;
                    state.recent_status_ok = false;
                    state.recent_status_until = ImGui::GetTime() + 6.0;
                }
            }
            ImGui::EndPopup();
        }
        if (hovered) {
            ImGui::BeginTooltip();
            ImGui::TextUnformatted(entry.info.filename.c_str());
            if (entry.orig_w > 0)
                ImGui::TextDisabled("%dx%d  ·  %s", entry.orig_w, entry.orig_h,
                                    FormatFileSize(entry.info.size).c_str());
            else
                ImGui::TextDisabled("%s", FormatFileSize(entry.info.size).c_str());
            if (!entry.info.display_datetime.empty())
                ImGui::TextDisabled("%s", entry.info.display_datetime.c_str());
            ImGui::TextDisabled("%s", entry.info.path.c_str());
            if (state.drag_image_out)
                ImGui::TextDisabled("Drag into another app to share");
            ImGui::EndTooltip();
        }

        // Thumbnail, letterboxed into the image box.
        if (entry.texture) {
            const float aspect = entry.tex_h > 0
                                     ? static_cast<float>(entry.tex_w) /
                                           static_cast<float>(entry.tex_h)
                                     : 16.0f / 9.0f;
            float dispW = kRecentCellW, dispH = kRecentCellW / aspect;
            if (dispH > kRecentImgH) {
                dispH = kRecentImgH;
                dispW = kRecentImgH * aspect;
            }
            const float offX = (kRecentCellW - dispW) * 0.5f;
            const float offY = (kRecentImgH - dispH) * 0.5f;
            ImGui::SetCursorPos(ImVec2(cellX + offX, origin.y + offY));
            ImGui::Image(entry.texture, ImVec2(dispW, dispH));
        } else {
            const char *label = entry.failed ? "No preview" : "...";
            if (!entry.failed) {
                const int dots = static_cast<int>(now * 2.0) % 3 + 1;
                label = dots == 1 ? "." : (dots == 2 ? ".." : "...");
            }
            const ImVec2 ts = ImGui::CalcTextSize(label);
            dl->AddText(ImGui::GetFont(), ImGui::GetFontSize(),
                        ImVec2(cellMin.x + (kRecentCellW - ts.x) * 0.5f,
                               cellMin.y + (kRecentImgH - ts.y) * 0.5f),
                        placeholderU32, label);
        }

        // Caption: name, then capture time.
        ImGui::SetCursorPos(ImVec2(cellX, origin.y + kRecentImgH + 2.0f));
        const std::string name =
            EllipsizeToWidth(RecentDisplayName(entry.info.filename), kRecentCellW - 4.0f);
        ImGui::TextUnformatted(name.c_str());
        ImGui::SetCursorPosX(cellX);
        ImGui::TextDisabled("%s",
                            entry.info.display_time.empty() ? "" : entry.info.display_time.c_str());
        ImGui::PopID();
    }
    PopControls();

    if (!ImGui::IsMouseDown(ImGuiMouseButton_Left)) {
        state.recent_press_index = -1;
        state.recent_external_dragging = false;
    }

    // Reserve the full content width even though only the visible
    // cells were drawn, so the scrollbar range covers every entry.
    ImGui::SetCursorPos(ImVec2(origin.x + static_cast<float>(count) * stride -
                                   kRecentCellGap,
                               origin.y));
    ImGui::Dummy(ImVec2(kRecentCellW, cellH));

    ImGui::EndChild();
    ImGui::PopStyleVar(2);

    // Footer: transient copy feedback, else the folder being shown.
    if (state.recent_copy_pending) {
        drawDisabledLine("Copying...");
    } else if (!state.recent_status.empty() && now < state.recent_status_until) {
        const ImVec4 color =
            state.recent_status_ok
                ? AccentAt(state, ImVec4(0.45f, 0.85f, 0.50f, 1.0f),
                           ImVec4(0.15f, 0.50f, 0.20f, 1.0f), state.recent_status.c_str())
                : AccentAt(state, ImVec4(1.0f, 0.45f, 0.40f, 1.0f),
                           ImVec4(0.85f, 0.15f, 0.10f, 1.0f), state.recent_status.c_str());
        ImGui::TextColored(color, "%s", state.recent_status.c_str());
    } else {
        std::string line = EllipsizeToWidth(effDir, ImGui::GetContentRegionAvail().x - 140.0f);
        char suffix[64];
        std::snprintf(suffix, sizeof(suffix), "  ·  %d recent", count);
        line += suffix;
        drawDisabledLine(line);
    }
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

void ConfigUiState::ReleaseRecentTextures() {
    for (auto &entry : recent_entries) DestroyEntryTexture(*this, entry);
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
    PollRecentScreenshots(state); // worker results in; uploads bounded/frame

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

    DrawRecentScreenshots(state);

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
    // panel_height is measured from the drawn content at the end of
    // the frame (below), so expanded sections (glass sliders, the
    // recent-screenshots strip) grow the window upward from the
    // bottom anchor while the buttons keep their screen position.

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

    // Measure the content we just drew (cursor sits below the Cancel
    // button) plus the window's bottom padding. The platform resizes
    // to this height from the next frame on.
    state.panel_height =
        ImGui::GetCursorPosY() + ImGui::GetStyle().WindowPadding.y + 2.0f;

    glass_rects.push_back(GlassRect{ImGui::GetWindowPos(), ImGui::GetWindowSize(), 18.0f});
    ImGui::End();
}
