#pragma once

// Recent-screenshots engine for the config panel: everything that
// touches the filesystem or decodes image data happens on a single
// worker thread, so the rendering thread never blocks on file I/O,
// PNG decoding, or clipboard preparation. The UI thread only polls
// for finished results (cheap queue drains under a brief lock) and
// uploads a bounded number of thumbnails to the GPU per frame.
//
// Platform specifics are injected as callbacks (see ConfigUiState in
// ui_config.hpp): texture creation (DX11 vs GL), putting an image on
// the clipboard, and revealing a file in the file manager. The copy
// callback runs on the worker thread, so it may read/decode files and
// box in Clipboard calls freely; it must not touch ImGui or the UI.

#include <cstdint>
#include <functional>
#include <string>
#include <vector>

struct ScreenshotEntryInfo {
    std::string path;     // full path
    std::string filename; // basename
    int64_t mtime = 0;    // seconds since epoch (local display below)
    uint64_t size = 0;    // bytes
    // Preformatted on the worker thread, so the UI thread never has to
    // convert times. short: "Aug 15 14:30"; long: "Aug 15, 2026 14:30".
    std::string display_time;
    std::string display_datetime;
};

// Decode a PNG file fully to packed RGBA8 (top-down). The oneshot
// daemon writes 8-bit RGBA PNGs; 8-bit gray/gray+alpha/RGB are also
// handled, interlaced files are rejected. Worker-thread safe; used
// for clipboard copies as well as (internally) thumbnails.
bool DecodePngFileToRgba(const std::string &path, int &width, int &height,
                        std::vector<uint8_t> &rgba, std::string &error);

class RecentScreenshots {
  public:
    // Runs an image copy for `path` (e.g. Windows CF_DIB / wl-copy).
    // Invoked on the worker thread; returns false with a user-facing
    // message on failure.
    using CopyFn = std::function<bool(const std::string &path, std::string &error)>;

    struct ScanResult {
        std::string dir;
        bool dir_exists = false;
        std::vector<ScreenshotEntryInfo> entries; // newest first, capped
    };
    struct ThumbResult {
        std::string path;
        int width = 0, height = 0;           // original image size
        int thumb_w = 0, thumb_h = 0;        // decoded thumbnail size
        std::vector<uint8_t> rgba;           // packed RGBA8 thumbnail
        bool ok = false;
    };
    struct CopyResult {
        std::string path;
        bool ok = false;
        std::string error;
    };

    RecentScreenshots();
    ~RecentScreenshots();
    RecentScreenshots(const RecentScreenshots &) = delete;
    RecentScreenshots &operator=(const RecentScreenshots &) = delete;

    void SetCopyFn(CopyFn fn);

    // Queue work (all cheap and non-blocking). Repeated requests for a
    // scan that is already running coalesce into one follow-up scan
    // for the latest directory; thumbnail requests are de-duplicated
    // until the next completed scan.
    void RequestScan(const std::string &dir);
    void RequestThumbnail(const std::string &path);
    // Drop a path from the requested set (its thumbnail was evicted
    // on the UI side), so the next RequestThumbnail re-decodes it.
    void ForgetThumbnail(const std::string &path);
    void RequestCopy(const std::string &path);

    // Drain one finished result of each kind, if any. UI thread only;
    // each call is a short lock + move, never any I/O.
    bool PollScan(ScanResult &out);
    bool PollThumb(ThumbResult &out);
    bool PollCopy(CopyResult &out);

    // Stop and join the worker thread. Safe to call more than once,
    // and the destructor calls it too.
    void Stop();

  private:
    struct Impl;
    // Shared state lives in a heap Impl so the worker thread function
    // (in the .cpp) can name the type.
    Impl *impl_;
};
