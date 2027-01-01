// oneshot-config: the settings window on Linux.
//
// A normal GLFW window (X11 flavour, like the daemon itself) with an
// OpenGL 3.3 core context, rendering the same ImGui panel as the
// Windows build (ui_config.cpp). What it deliberately does not do:
// the Windows version refracts a live DXGI desktop-duplication
// capture behind its glass panel; there is no equivalent "capture
// the desktop behind this window" path here, so the panel backdrop
// is a flat translucent rounded rect instead. The glass sliders
// still persist (see GlassStyle) and alpha the panel; everything
// else — hotkeys, save dir, autostart (systemd --user), update
// toggle — is fully functional, and Save tells a running daemon to
// reload immediately (SIGUSR1, see linux.rs).
//
// Usage: oneshot-config [--frames=N]
//   --frames=N is the same smoke-test mode as the Windows build:
//   render N frames, then exit 0. (--anchor-x/--anchor-y are accepted
//   and ignored, for call-site parity with the tray-launched Windows
//   window; Linux has no tray flyout anchoring.)

#include <GLFW/glfw3.h>
#include <X11/Xlib.h>
#include <X11/keysym.h>
#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "imgui.h"
#include "backends/imgui_impl_glfw.h"
#include "backends/imgui_impl_opengl3.h"
#include "config_file.hpp"
#include "ui_config.hpp"

namespace {

std::string Trimmed(const std::string &s) {
    const size_t b = s.find_first_not_of(" \t\r\n");
    if (b == std::string::npos) return "";
    const size_t e = s.find_last_not_of(" \t\r\n");
    return s.substr(b, e - b + 1);
}

// Run a folder-dialog helper (zenity/kdialog), capturing its stdout:
// the chosen path on success (exit 0), like the daemon's save dialog.
enum class DialogResult { Path, Cancelled, Unavailable };

DialogResult RunDialog(const std::vector<std::string> &argvIn, std::string &out) {
    std::vector<std::string> argv = argvIn; // owns the strings
    std::vector<char *> ptrs;
    for (auto &a : argv) ptrs.push_back(a.data());
    ptrs.push_back(nullptr);

    int fds[2];
    if (pipe(fds) != 0) return DialogResult::Unavailable;
    const pid_t pid = fork();
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], STDOUT_FILENO);
        close(fds[1]);
        execvp(ptrs[0], ptrs.data());
        _exit(127); // not installed
    }
    if (pid < 0) {
        close(fds[0]);
        close(fds[1]);
        return DialogResult::Unavailable;
    }
    close(fds[1]);
    std::string text;
    char buf[512];
    for (;;) {
        const ssize_t n = read(fds[0], buf, sizeof(buf));
        if (n > 0) {
            text.append(buf, static_cast<size_t>(n));
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            break;
        }
    }
    close(fds[0]);
    int status = 0;
    while (waitpid(pid, &status, 0) < 0 && errno == EINTR) {
    }
    if (!WIFEXITED(status)) return DialogResult::Cancelled;
    switch (WEXITSTATUS(status)) {
        case 0: {
            const std::string path = Trimmed(text.substr(0, text.find('\n')));
            if (path.empty()) return DialogResult::Cancelled;
            out = path;
            return DialogResult::Path;
        }
        case 127:
            return DialogResult::Unavailable;
        default:
            return DialogResult::Cancelled;
    }
}

bool BrowseForFolder(std::string &io) {
    const std::vector<std::vector<std::string>> attempts = {
        {"zenity", "--file-selection", "--directory",
         "--title=Save directory", "--filename=" + io},
        {"kdialog", "--getexistingdirectory", io},
    };
    for (const auto &argv : attempts) {
        std::string chosen;
        switch (RunDialog(argv, chosen)) {
            case DialogResult::Path:
                io = chosen;
                return true;
            case DialogResult::Cancelled:
                return false;
            case DialogResult::Unavailable:
                continue;
        }
    }
    return false; // no dialog helper installed; the field is editable
}

// ImGuiKey -> GLFW key code, for the glfwGetKey fallback in the
// physical-state poll (used when no X connection is available for
// XQueryKeymap, e.g. a Wayland-only session).
int GlfwKeyFor(ImGuiKey key) {
    switch (key) {
        case ImGuiKey_Escape: return GLFW_KEY_ESCAPE;
        case ImGuiKey_Backspace: return GLFW_KEY_BACKSPACE;
        case ImGuiKey_PrintScreen: return GLFW_KEY_PRINT_SCREEN;
        case ImGuiKey_Insert: return GLFW_KEY_INSERT;
        case ImGuiKey_Delete: return GLFW_KEY_DELETE;
        case ImGuiKey_Home: return GLFW_KEY_HOME;
        case ImGuiKey_End: return GLFW_KEY_END;
        case ImGuiKey_LeftCtrl: return GLFW_KEY_LEFT_CONTROL;
        case ImGuiKey_RightCtrl: return GLFW_KEY_RIGHT_CONTROL;
        case ImGuiKey_LeftAlt: return GLFW_KEY_LEFT_ALT;
        case ImGuiKey_RightAlt: return GLFW_KEY_RIGHT_ALT;
        case ImGuiKey_LeftShift: return GLFW_KEY_LEFT_SHIFT;
        case ImGuiKey_RightShift: return GLFW_KEY_RIGHT_SHIFT;
        case ImGuiKey_LeftSuper: return GLFW_KEY_LEFT_SUPER;
        case ImGuiKey_RightSuper: return GLFW_KEY_RIGHT_SUPER;
        default: break;
    }
    // GLFW letter/digit/F-key codes are likewise contiguous ranges.
    if (key >= ImGuiKey_A && key <= ImGuiKey_Z)
        return GLFW_KEY_A + (key - ImGuiKey_A);
    if (key >= ImGuiKey_0 && key <= ImGuiKey_9)
        return GLFW_KEY_0 + (key - ImGuiKey_0);
    if (key >= ImGuiKey_F1 && key <= ImGuiKey_F24)
        return GLFW_KEY_F1 + (key - ImGuiKey_F1);
    return GLFW_KEY_UNKNOWN;
}

// ImGuiKey -> X keycodes, for physical-state hotkey recording
// (XQueryKeymap) on X11 — the analogue of the Windows build's
// GetAsyncKeyState poll. A combo the daemon grabbed globally never
// reaches the window as a key event, but its key bits are visible
// here. A dedicated Display connection is used (GLFW owns the
// window's own); it is null on non-X11 sessions, where the poll
// falls back to glfwGetKey above.
std::vector<std::vector<int>> BuildKeycodeMap(Display *dpy) {
    std::vector<std::vector<int>> map(static_cast<size_t>(ImGuiKey_COUNT));
    if (!dpy) return map;
    int minKc = 0, maxKc = 0;
    if (!XDisplayKeycodes(dpy, &minKc, &maxKc)) return map;
    int per = 0;
    KeySym *syms = XGetKeyboardMapping(dpy, minKc, maxKc - minKc + 1, &per);
    if (!syms || per <= 0) return map;
    auto addKeysym = [&](ImGuiKey key, KeySym sym) {
        for (int kc = minKc; kc <= maxKc; kc++) {
            for (int i = 0; i < per; i++) {
                if (syms[(kc - minKc) * per + i] == sym) {
                    map[static_cast<size_t>(key)].push_back(kc);
                    break;
                }
            }
        }
    };
    for (int i = 0; i < 26; i++)
        addKeysym(static_cast<ImGuiKey>(ImGuiKey_A + i), 'a' + i);
    for (int i = 0; i < 10; i++)
        addKeysym(static_cast<ImGuiKey>(ImGuiKey_0 + i), '0' + i);
    for (int i = 0; i < 24; i++)
        addKeysym(static_cast<ImGuiKey>(ImGuiKey_F1 + i), XK_F1 + i);
    addKeysym(ImGuiKey_PrintScreen, XK_Print);
    addKeysym(ImGuiKey_Insert, XK_Insert);
    addKeysym(ImGuiKey_Delete, XK_Delete);
    addKeysym(ImGuiKey_Home, XK_Home);
    addKeysym(ImGuiKey_End, XK_End);
    addKeysym(ImGuiKey_Escape, XK_Escape);
    addKeysym(ImGuiKey_Backspace, XK_BackSpace);
    addKeysym(ImGuiKey_LeftCtrl, XK_Control_L);
    addKeysym(ImGuiKey_RightCtrl, XK_Control_R);
    addKeysym(ImGuiKey_LeftAlt, XK_Alt_L);
    addKeysym(ImGuiKey_RightAlt, XK_Alt_R);
    addKeysym(ImGuiKey_LeftShift, XK_Shift_L);
    addKeysym(ImGuiKey_RightShift, XK_Shift_R);
    addKeysym(ImGuiKey_LeftSuper, XK_Super_L);
    addKeysym(ImGuiKey_RightSuper, XK_Super_R);
    XFree(syms);
    return map;
}

bool KeycodeDown(Display *dpy, const std::vector<int> &keycodes) {
    if (!dpy || keycodes.empty()) return false;
    char keys[32];
    XQueryKeymap(dpy, keys);
    for (const int kc : keycodes)
        if (keys[kc / 8] & (1 << (kc % 8))) return true;
    return false;
}

struct FramebufferSize {
    int w = 0, h = 0;
};

} // namespace

int main(int argc, char **argv) {
    long frameLimit = -1;
    for (int i = 1; i < argc; i++) {
        const std::string a = argv[i];
        if (a.rfind("--frames=", 0) == 0) {
            frameLimit = std::strtol(a.c_str() + 9, nullptr, 10);
        } else if (a == "--help") {
            std::printf("oneshot-config [--frames=N]\n"
                        "Settings window for oneshot; writes "
                        "~/.config/oneshot/config.ini\n"
                        "and tells a running daemon to reload.\n");
            return 0;
        }
        // --anchor-x=/--anchor-y= accepted and ignored (see header).
    }

    if (!glfwInit()) {
        std::fprintf(stderr, "oneshot-config: glfwInit failed "
                             "(no display? oneshot needs an X11 session)\n");
        return 1;
    }
    glfwWindowHint(GLFW_CONTEXT_VERSION_MAJOR, 3);
    glfwWindowHint(GLFW_CONTEXT_VERSION_MINOR, 3);
    glfwWindowHint(GLFW_OPENGL_PROFILE, GLFW_OPENGL_CORE_PROFILE);

    const int winW = static_cast<int>(kPanelWidth + 2 * kPanelMargin);
    int winH = static_cast<int>(kPanelHeightCollapsed + 2 * kPanelMargin);
    GLFWwindow *window = glfwCreateWindow(winW, winH, "oneshot configure",
                                          nullptr, nullptr);
    if (!window) {
        std::fprintf(stderr, "oneshot-config: could not create window\n");
        glfwTerminate();
        return 1;
    }
    glfwMakeContextCurrent(window);
    glfwSwapInterval(1);

    FramebufferSize fbSize{};
    glfwGetFramebufferSize(window, &fbSize.w, &fbSize.h);
    glfwSetWindowUserPointer(window, &fbSize);
    glfwSetFramebufferSizeCallback(
        window, [](GLFWwindow *w, int width, int height) {
            auto *size = static_cast<FramebufferSize *>(
                glfwGetWindowUserPointer(w));
            size->w = width;
            size->h = height;
        });

    IMGUI_CHECKVERSION();
    ImGui::CreateContext();
    ImGuiIO &io = ImGui::GetIO();
    io.IniFilename = nullptr; // fixed layout; don't litter the cwd
    ImGui::StyleColorsDark();
    ImGui_ImplGlfw_InitForOpenGL(window, true);
    ImGui_ImplOpenGL3_Init("#version 330");

    // Settings + platform actions for the panel.
    const std::string configDir = ConfigFilePath();
    ConfigUiState ui;
    ui.InitFromSettings(LoadSettings(configDir));
    ui.browse_save_dir = [](std::string &ioText) {
        return BrowseForFolder(ioText);
    };
    ui.apply_and_save = [&configDir](const Settings &s, std::string &error) {
        return ApplyAndPersist(s, configDir, error);
    };
    // backdrop_luma intentionally unset: flat dark panel (see header).
    Display *keyDpy = XOpenDisplay(nullptr); // may be null (Wayland)
    const std::vector<std::vector<int>> keycodeMap = BuildKeycodeMap(keyDpy);
    ui.key_down_async = [&keycodeMap, keyDpy, window](int key) {
        if (key < 0 || key >= ImGuiKey_COUNT) return false;
        const auto &kcs = keycodeMap[static_cast<size_t>(key)];
        if (!kcs.empty()) return KeycodeDown(keyDpy, kcs);
        const int glfwKey = GlfwKeyFor(static_cast<ImGuiKey>(key));
        return glfwKey != GLFW_KEY_UNKNOWN &&
               glfwGetKey(window, glfwKey) == GLFW_PRESS;
    };

    std::vector<GlassRect> glassRects;
    long frames = 0;
    while (!glfwWindowShouldClose(window)) {
        glfwWaitEventsTimeout(0.016); // ~60fps ceiling; wakes on input

        // The platform window follows the panel height (the
        // "Liquid glass" tree expands/collapses it), as on Windows.
        const int wantH =
            static_cast<int>(ui.panel_height + 2 * kPanelMargin);
        if (wantH != winH) {
            winH = wantH;
            glfwSetWindowSize(window, winW, winH);
        }
        if (fbSize.w <= 0 || fbSize.h <= 0)
            glfwGetFramebufferSize(window, &fbSize.w, &fbSize.h);
        if (fbSize.w <= 0 || fbSize.h <= 0) continue; // minimized

        ImGui_ImplOpenGL3_NewFrame();
        ImGui_ImplGlfw_NewFrame();
        ImGui::NewFrame();
        draw_config_ui(ui, glassRects);
        // Flat panel backdrop in place of the Windows glass shader
        // pass; the background draw list renders behind the window
        // regardless of when it is submitted during the frame.
        if (!glassRects.empty()) {
            const GlassRect &r = glassRects[0];
            ImDrawList *dl = ImGui::GetBackgroundDrawList();
            const float alpha = 0.96f - ui.glass.tint_alpha * 0.4f;
            dl->AddRectFilled(
                r.min, ImVec2(r.min.x + r.size.x, r.min.y + r.size.y),
                ImGui::ColorConvertFloat4ToU32(
                    ImVec4(0.075f, 0.085f, 0.105f, alpha)),
                r.radius);
            dl->AddRect(r.min, ImVec2(r.min.x + r.size.x, r.min.y + r.size.y),
                        ImGui::ColorConvertFloat4ToU32(
                            ImVec4(1.0f, 1.0f, 1.0f, 0.18f)),
                        r.radius, 0, 1.0f);
        }
        ImGui::Render();

        glViewport(0, 0, fbSize.w, fbSize.h);
        glClearColor(0.05f, 0.06f, 0.08f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        ImGui_ImplOpenGL3_RenderDrawData(ImGui::GetDrawData());
        glfwSwapBuffers(window);

        if (ui.request_close) glfwSetWindowShouldClose(window, GLFW_TRUE);
        if (frameLimit > 0 && ++frames >= frameLimit) break;
    }

    ImGui_ImplOpenGL3_Shutdown();
    ImGui_ImplGlfw_Shutdown();
    ImGui::DestroyContext();
    if (keyDpy) XCloseDisplay(keyDpy);
    glfwDestroyWindow(window);
    glfwTerminate();
    return 0;
}
