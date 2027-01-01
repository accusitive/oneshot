#include "config_file.hpp"

#include <algorithm>
#include <cerrno>
#include <cctype>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <optional>
#include <sstream>

#if defined(_WIN32)
#include <windows.h>
#else
#include <dirent.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#endif

namespace {

std::string Trim(const std::string &s) {
    size_t b = 0, e = s.size();
    while (b < e && std::isspace(static_cast<unsigned char>(s[b]))) b++;
    while (e > b && std::isspace(static_cast<unsigned char>(s[e - 1]))) e--;
    return s.substr(b, e - b);
}

std::string Lower(std::string s) {
    std::transform(s.begin(), s.end(), s.begin(),
                   [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
    return s;
}

bool ParseBool(const std::string &value, bool &out) {
    const std::string v = Lower(Trim(value));
    if (v == "true" || v == "1" || v == "on" || v == "yes") { out = true; return true; }
    if (v == "false" || v == "0" || v == "off" || v == "no") { out = false; return true; }
    return false;
}

bool ParseClampedFloat(const std::string &value, float lo, float hi, float &out) {
    char *end = nullptr;
    const float v = std::strtof(value.c_str(), &end);
    if (end == value.c_str() || !std::isfinite(v)) return false;
    out = std::clamp(v, lo, hi);
    return true;
}

std::string FormatFloat(float v) {
    char buf[32];
    std::snprintf(buf, sizeof(buf), "%.3f", static_cast<double>(v));
    std::string s = buf;
    if (s.find('.') != std::string::npos) {
        while (!s.empty() && s.back() == '0') s.pop_back();
        if (!s.empty() && s.back() == '.') s.pop_back();
    }
    return s.empty() ? "0" : s;
}

// std::getenv (both toolchains), copied so callers never free environ.
std::optional<std::string> GetEnv(const char *name) {
    const char *value = std::getenv(name);
    if (!value || !*value) return std::nullopt;
    return std::string(value);
}

std::filesystem::path ConfigPathIn(const std::string &dir, const char *name) {
    return std::filesystem::path(dir) / name;
}

#if defined(_WIN32)

std::string SiblingExePath(const char *exeName) {
    char path[MAX_PATH * 2];
    const DWORD n = GetModuleFileNameA(nullptr, path, static_cast<DWORD>(sizeof(path)));
    if (n == 0 || n >= sizeof(path)) return exeName;
    const std::string full(path, n);
    const size_t slash = full.find_last_of("\\/");
    if (slash == std::string::npos) return exeName;
    return full.substr(0, slash + 1) + exeName;
}

std::wstring Widen(const std::string &s) {
    if (s.empty()) return L"";
    const int n = MultiByteToWideChar(CP_ACP, 0, s.c_str(), -1, nullptr, 0);
    std::wstring wide(static_cast<size_t>(std::max(n - 1, 0)), L'\0');
    if (n > 1)
        MultiByteToWideChar(CP_ACP, 0, s.c_str(), -1, wide.data(), n);
    return wide;
}

constexpr const wchar_t *kRunSubKey =
    L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
constexpr const wchar_t *kRunValueName = L"oneshot";

#else // !_WIN32

// ~/.config/systemd/user (honoring XDG_CONFIG_HOME), where
// `systemctl --user enable` puts its wants/ symlinks.
std::filesystem::path SystemdUserDir() {
    if (auto xdg = GetEnv("XDG_CONFIG_HOME"))
        return std::filesystem::path(*xdg) / "systemd" / "user";
    if (auto home = GetEnv("HOME"))
        return std::filesystem::path(*home) / ".config" / "systemd" / "user";
    return std::filesystem::path(".config") / "systemd" / "user";
}

bool RunSystemctlUser(const char *verb) {
    const pid_t pid = fork();
    if (pid == 0) {
        const int devnull = open("/dev/null", O_WRONLY);
        if (devnull >= 0) {
            dup2(devnull, STDOUT_FILENO);
            dup2(devnull, STDERR_FILENO);
        }
        execlp("systemctl", "systemctl", "--user", verb, "oneshot.service",
               static_cast<char *>(nullptr));
        _exit(127);
    }
    if (pid < 0) return false;
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return false;
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

#endif // _WIN32

} // namespace

std::string ConfigFilePath() {
    std::filesystem::path base;
#if defined(_WIN32)
    if (auto local = GetEnv("LOCALAPPDATA")) {
        base = *local;
    } else if (auto profile = GetEnv("USERPROFILE")) {
        base = std::filesystem::path(*profile) / "AppData" / "Local";
    } else {
        base = ".";
    }
#else
    // Same rule as the daemon (src/config.rs): $XDG_CONFIG_HOME, else
    // ~/.config.
    if (auto xdg = GetEnv("XDG_CONFIG_HOME")) {
        base = *xdg;
    } else if (auto home = GetEnv("HOME")) {
        base = std::filesystem::path(*home) / ".config";
    } else {
        base = ".config";
    }
#endif
    return (base / "oneshot").string();
}

Settings LoadSettings(const std::string &path) {
    Settings s;
    s.hotkeys = {"printscreen", "ctrl+alt+shift+s"};
#if defined(_WIN32)
    if (auto profile = GetEnv("USERPROFILE"))
        s.save_dir =
            (std::filesystem::path(*profile) / "Pictures" / "Screenshots").string();
#else
    if (auto home = GetEnv("HOME"))
        s.save_dir =
            (std::filesystem::path(*home) / "Pictures" / "Screenshots").string();
#endif
    s.autostart = ReadAutostart();

    std::ifstream in(ConfigPathIn(path, "config.ini"));
    if (!in) return s;

    bool fileHotkeys = false;
    std::string line;
    while (std::getline(in, line)) {
        const std::string trimmed = Trim(line);
        if (trimmed.empty() || trimmed[0] == '#') continue;
        const size_t eq = trimmed.find('=');
        if (eq == std::string::npos) continue; // daemon warns; editor ignores
        const std::string key = Lower(Trim(trimmed.substr(0, eq)));
        const std::string value = Trim(trimmed.substr(eq + 1));
        bool b = false;
        if (key == "hotkey") {
            if (!fileHotkeys) { s.hotkeys.clear(); fileHotkeys = true; }
            if (s.hotkeys.size() < 8) s.hotkeys.push_back(value);
        } else if (key == "save_dir") {
            s.save_dir = value;
        } else if (key == "autostart") {
            if (ParseBool(value, b)) s.autostart = b;
        } else if (key == "check_updates") {
            if (ParseBool(value, b)) s.check_updates = b;
        } else if (key == "glass.blur_radius_px" &&
                   ParseClampedFloat(value, 0.0f, 64.0f, s.glass.blur_radius_px)) {
        } else if (key == "glass.refraction_px" &&
                   ParseClampedFloat(value, 0.0f, 40.0f, s.glass.refraction_px)) {
        } else if (key == "glass.dispersion" &&
                   ParseClampedFloat(value, 0.0f, 2.0f, s.glass.dispersion)) {
        } else if (key == "glass.tint_alpha" &&
                   ParseClampedFloat(value, 0.0f, 0.5f, s.glass.tint_alpha)) {
        } else if (key == "glass.blur_radius_px" || key == "glass.refraction_px" ||
                   key == "glass.dispersion" || key == "glass.tint_alpha") {
            // Recognized but unparsable: ignore like the daemon does,
            // rather than preserving it as an unknown key.
        } else {
            s.extra.emplace_back(key, value);
        }
    }
    return s;
}

bool SaveSettings(const std::string &path, const Settings &s) {
    std::error_code ec;
    std::filesystem::create_directories(path, ec);

    std::ostringstream out;
    out << "# oneshot settings (edited by oneshot-config)\n";
    for (const std::string &hk : s.hotkeys)
        if (!Trim(hk).empty()) out << "hotkey = " << Trim(hk) << "\n";
    if (!Trim(s.save_dir).empty()) out << "save_dir = " << Trim(s.save_dir) << "\n";
    out << "check_updates = " << (s.check_updates ? "true" : "false") << "\n";
    out << "autostart = " << (s.autostart ? "true" : "false") << "\n";
    out << "glass.blur_radius_px = " << FormatFloat(s.glass.blur_radius_px) << "\n";
    out << "glass.refraction_px = " << FormatFloat(s.glass.refraction_px) << "\n";
    out << "glass.dispersion = " << FormatFloat(s.glass.dispersion) << "\n";
    out << "glass.tint_alpha = " << FormatFloat(s.glass.tint_alpha) << "\n";
    for (const auto &[key, value] : s.extra)
        out << key << " = " << value << "\n";

    const std::filesystem::path tmpPath = ConfigPathIn(path, "config.ini.tmp");
    const std::filesystem::path finalPath = ConfigPathIn(path, "config.ini");
    {
        std::ofstream file(tmpPath, std::ios::trunc);
        if (!file) return false;
        file << out.str();
        file.flush();
        if (!file) return false;
    }
#if defined(_WIN32)
    return MoveFileExA(tmpPath.string().c_str(), finalPath.string().c_str(),
                       MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) != 0;
#else
    std::filesystem::rename(tmpPath, finalPath, ec);
    return !ec;
#endif
}

#if defined(_WIN32)

bool ReadAutostart() {
    HKEY key = nullptr;
    if (RegOpenKeyExW(HKEY_CURRENT_USER, kRunSubKey, 0, KEY_QUERY_VALUE, &key) != ERROR_SUCCESS)
        return false;
    wchar_t buf[64];
    DWORD size = sizeof(buf);
    const bool found =
        RegQueryValueExW(key, kRunValueName, nullptr, nullptr,
                         reinterpret_cast<LPBYTE>(buf), &size) == ERROR_SUCCESS;
    RegCloseKey(key);
    return found;
}

bool ApplyAutostart(bool on, std::string &error) {
    HKEY key = nullptr;
    if (RegCreateKeyExW(HKEY_CURRENT_USER, kRunSubKey, 0, nullptr, 0,
                        KEY_SET_VALUE, nullptr, &key, nullptr) != ERROR_SUCCESS) {
        error = "Couldn't open the autostart setting.";
        return false;
    }
    bool ok = true;
    if (on) {
        const std::string value = "\"" + SiblingExePath("oneshot.exe") + "\"";
        const std::wstring wide = Widen(value);
        ok = RegSetValueExW(key, kRunValueName, 0, REG_SZ,
                            reinterpret_cast<const BYTE *>(wide.c_str()),
                            static_cast<DWORD>((wide.size() + 1) * sizeof(wchar_t))) == ERROR_SUCCESS;
        if (!ok) error = "Couldn't write the autostart setting.";
    } else {
        const LSTATUS st = RegDeleteValueW(key, kRunValueName);
        ok = st == ERROR_SUCCESS || st == ERROR_FILE_NOT_FOUND;
        if (!ok) error = "Couldn't remove the autostart setting.";
    }
    RegCloseKey(key);
    return ok;
}

void PostReloadToDaemon() {
    // Must match WM_RELOAD_CONFIG in src/platform/windows.rs.
    constexpr UINT kWmReloadConfig = WM_USER + 101;
    const HWND tray = FindWindowW(L"OneShot.Tray", nullptr);
    if (tray) PostMessageW(tray, kWmReloadConfig, 0, 0);
}

#else // !_WIN32

bool ReadAutostart() {
    const std::filesystem::path link =
        SystemdUserDir() / "default.target.wants" / "oneshot.service";
    std::error_code ec;
    return std::filesystem::is_symlink(link, ec) || std::filesystem::exists(link, ec);
}

bool ApplyAutostart(bool on, std::string &error) {
    if (RunSystemctlUser(on ? "enable" : "disable")) return true;
    error = on ? "Couldn't enable the oneshot systemd user service "
                 "(is oneshot.service installed? see packaging/arch)."
               : "Couldn't disable the oneshot systemd user service.";
    return false;
}

void PostReloadToDaemon() {
    // The Linux daemon reloads config.ini on SIGUSR1 (see
    // src/platform/linux.rs). Find oneshot processes owned by us in
    // /proc and signal them; no pidfile exists to read instead.
    DIR *proc = opendir("/proc");
    if (!proc) return;
    const uid_t me = geteuid();
    while (const dirent *entry = readdir(proc)) {
        const char *name = entry->d_name;
        if (name[0] < '0' || name[0] > '9') continue;
        const std::string pidDir = std::string("/proc/") + name;
        std::ifstream comm(pidDir + "/comm");
        std::string exe;
        if (!(comm >> exe) || exe != "oneshot") continue;
        struct stat st {};
        if (stat(pidDir.c_str(), &st) != 0 || st.st_uid != me) continue;
        kill(static_cast<pid_t>(std::atoi(name)), SIGUSR1);
    }
    closedir(proc);
}

#endif // _WIN32

bool ApplyAndPersist(const Settings &settings, const std::string &dir,
                     std::string &error) {
    if (!SaveSettings(dir, settings)) {
        error = "Couldn't write " +
                ConfigPathIn(dir, "config.ini").string() + ".";
        return false;
    }
    if (!ApplyAutostart(settings.autostart, error)) return false;
    PostReloadToDaemon();
    return true;
}

std::string ValidateHotkeySpec(const std::string &specIn) {
    const std::string spec = Trim(specIn);
    if (spec.empty()) return "empty";
    std::vector<std::string> parts;
    size_t start = 0;
    for (;;) {
        const size_t plus = spec.find('+', start);
        if (plus == std::string::npos) { parts.push_back(Trim(spec.substr(start))); break; }
        parts.push_back(Trim(spec.substr(start, plus - start)));
        start = plus + 1;
    }
    for (const std::string &p : parts)
        if (p.empty()) return "empty component";

    for (size_t i = 0; i + 1 < parts.size(); i++) {
        const std::string m = Lower(parts[i]);
        if (m != "ctrl" && m != "control" && m != "alt" && m != "shift" &&
            m != "super" && m != "win" && m != "meta" && m != "cmd")
            return "unknown modifier \"" + parts[i] + "\"";
    }

    const std::string k = Lower(parts.back());
    if (k.size() == 1) {
        const unsigned char c = static_cast<unsigned char>(k[0]);
        return std::isalnum(c) ? "" : "unsupported key \"" + parts.back() + "\"";
    }
    if (k[0] == 'f') {
        // Mirror the daemon: f<digits> in 1..24, anything else starting
        // with f is an error rather than falling through to named keys.
        bool digits = k.size() > 1;
        for (size_t i = 1; i < k.size(); i++)
            digits = digits && std::isdigit(static_cast<unsigned char>(k[i]));
        if (digits) {
            const int n = std::stoi(k.substr(1));
            return (n >= 1 && n <= 24) ? "" : "unsupported function key (use f1-f24)";
        }
        return "unsupported function key \"" + parts.back() + "\" (use f1-f24)";
    }
    static const char *named[] = {"print", "printscreen", "prtsc", "prtscr",
                                  "snapshot", "insert", "ins", "delete", "del",
                                  "home", "end"};
    for (const char *n : named)
        if (k == n) return "";
    return "unknown key \"" + parts.back() + "\"";
}
