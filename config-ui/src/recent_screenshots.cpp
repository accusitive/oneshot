#include "recent_screenshots.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <deque>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <thread>
#include <unordered_set>
#include <utility>

// ---------------------------------------------------------------------------
// PNG decoding (8-bit, non-interlaced) with a self-contained DEFLATE
// (RFC 1951) / zlib (RFC 1950) inflater. The daemon only ever writes
// 8-bit RGBA PNGs, but gray and RGB are handled too. No zlib/libpng
// dependency is taken on either platform, keeping the config UI's
// build identical to the daemon's.

namespace {

struct BitReader {
    const uint8_t *data;
    size_t size;
    size_t byte_pos = 0;
    uint32_t bitbuf = 0;
    int bitcnt = 0;

    int GetBit() {
        if (bitcnt == 0) {
            if (byte_pos >= size) return -1;
            bitbuf = data[byte_pos++];
            bitcnt = 8;
        }
        const int bit = static_cast<int>(bitbuf & 1u);
        bitbuf >>= 1;
        bitcnt--;
        return bit;
    }
    int GetBits(int n) {
        int value = 0;
        for (int i = 0; i < n; i++) {
            const int bit = GetBit();
            if (bit < 0) return -1;
            value |= bit << i;
        }
        return value;
    }
    void AlignByte() { bitcnt = 0; }
};

// Canonical Huffman codes in the classic "counts + first code" form
// (the algorithm from Mark Adler's puff.c).
struct Huffman {
    std::array<short, 16> count{}; // codes per length
    std::vector<short> symbol;     // symbols sorted by code

    // Build from code lengths (0 = unused). Returns false on an
    // oversubscribed or empty set.
    bool Build(const std::vector<uint8_t> &lengths) {
        count.fill(0);
        for (uint8_t len : lengths) {
            if (len > 15) return false;
            count[len]++;
        }
        if (count[0] == static_cast<int>(lengths.size())) return false;
        // Check for an oversubscribed set.
        int left = 1;
        for (int len = 1; len <= 15; len++) {
            left <<= 1;
            left -= count[len];
            if (left < 0) return false;
        }
        std::array<short, 16> offs{};
        offs[1] = 0;
        for (int len = 1; len < 15; len++) offs[len + 1] = offs[len] + count[len];
        symbol.assign(lengths.size(), 0);
        for (size_t sym = 0; sym < lengths.size(); sym++)
            if (lengths[sym] != 0) symbol[offs[lengths[sym]]++] = static_cast<short>(sym);
        return true;
    }

    int Decode(BitReader &br) const {
        int code = 0, first = 0, index = 0;
        for (int len = 1; len <= 15; len++) {
            const int bit = br.GetBit();
            if (bit < 0) return -1;
            code |= bit;
            const int cnt = count[len];
            if (code - cnt < first)
                return symbol[static_cast<size_t>(index + (code - first))];
            index += cnt;
            first = (first + cnt) << 1;
            code <<= 1;
        }
        return -1;
    }
};

constexpr int kLengthBases[29] = {
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
    35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258};
constexpr int kLengthExtra[29] = {
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
    3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0};
constexpr int kDistBases[30] = {
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
    257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577};
constexpr int kDistExtra[30] = {
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
    7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13};

// Inflate `input` (a zlib stream, Adler-32 largely ignored) into
// `out`, refusing to produce more than `max_out` bytes so a corrupt
// or hostile file cannot balloon memory.
bool Inflate(const std::vector<uint8_t> &input, std::vector<uint8_t> &out,
             size_t max_out) {
    if (input.size() < 2) return false;
    // zlib header: CMF/FLG. 32K window, deflate, no preset dictionary.
    if ((input[0] & 0x0f) != 8) return false;          // CM != deflate
    if ((input[1] & 0x20) != 0) return false;          // FDICT set
    if (((input[0] << 8) + input[1]) % 31 != 0) return false; // FCHECK

    BitReader br{input.data() + 2, input.size() - 2};
    out.clear();

    auto getbits = [&br](int n) { return br.GetBits(n); };

    for (;;) {
        const int last = getbits(1);
        const int type = getbits(2);
        if (last < 0 || type < 0) return false;

        Huffman litlen, dist;
        if (type == 0) {
            // Stored block.
            br.AlignByte();
            if (br.byte_pos + 4 > br.size) return false;
            const uint8_t *p = input.data() + 2 + br.byte_pos;
            const size_t len = p[0] | (p[1] << 8);
            const size_t nlen = p[2] | (p[3] << 8);
            if ((len & 0xffff) != (~nlen & 0xffff)) return false;
            br.byte_pos += 4;
            if (br.byte_pos + len > br.size) return false;
            if (out.size() + len > max_out) return false;
            out.insert(out.end(), input.data() + 2 + br.byte_pos,
                       input.data() + 2 + br.byte_pos + len);
            br.byte_pos += len;
        } else {
            if (type == 1) {
                std::vector<uint8_t> ll(288), dd(32, 5);
                for (int i = 0; i < 144; i++) ll[i] = 8;
                for (int i = 144; i < 256; i++) ll[i] = 9;
                for (int i = 256; i < 280; i++) ll[i] = 7;
                for (int i = 280; i < 288; i++) ll[i] = 8;
                if (!litlen.Build(ll) || !dist.Build(dd)) return false;
            } else if (type == 2) {
                const int hlit = getbits(5);
                const int hdist = getbits(5);
                const int hclen = getbits(4);
                if (hlit < 0 || hdist < 0 || hclen < 0) return false;
                static constexpr int kOrder[19] = {16, 17, 18, 0, 8, 7, 9, 6, 10,
                                                   5, 11, 4, 12, 3, 13, 2, 14, 1, 15};
                std::vector<uint8_t> clen(19, 0);
                const int nclen = hclen + 4;
                for (int i = 0; i < nclen; i++) {
                    const int v = getbits(3);
                    if (v < 0) return false;
                    clen[kOrder[i]] = static_cast<uint8_t>(v);
                }
                Huffman clenHuff;
                if (!clenHuff.Build(clen)) return false;

                std::vector<uint8_t> lengths(
                    static_cast<size_t>(hlit + 257 + hdist + 1), 0);
                size_t i = 0;
                while (i < lengths.size()) {
                    const int sym = clenHuff.Decode(br);
                    if (sym < 0) return false;
                    if (sym < 16) {
                        lengths[i++] = static_cast<uint8_t>(sym);
                    } else if (sym == 16) {
                        if (i == 0) return false;
                        const int prev = lengths[i - 1];
                        const int rep = getbits(2);
                        if (rep < 0) return false;
                        size_t n = static_cast<size_t>(rep + 3);
                        if (i + n > lengths.size()) return false;
                        while (n--) lengths[i++] = static_cast<uint8_t>(prev);
                    } else if (sym == 17) {
                        const int rep = getbits(3);
                        if (rep < 0) return false;
                        const size_t n = static_cast<size_t>(rep + 3);
                        if (i + n > lengths.size()) return false;
                        i += n; // zeroes already
                    } else { // 18
                        const int rep = getbits(7);
                        if (rep < 0) return false;
                        const size_t n = static_cast<size_t>(rep + 11);
                        if (i + n > lengths.size()) return false;
                        i += n;
                    }
                }
                const size_t litCount = static_cast<size_t>(hlit + 257);
                std::vector<uint8_t> ll(lengths.begin(), lengths.begin() + litCount);
                std::vector<uint8_t> dd(lengths.begin() + litCount, lengths.end());
                // A single unused distance code is how encoders say
                // "no distances in this block"; give it a dummy code
                // so an actual distance symbol still errors via the
                // symbol range check below.
                if (dd.size() == 1 && dd[0] == 0) dd[0] = 1;
                if (!litlen.Build(ll) || !dist.Build(dd)) return false;
            } else {
                return false; // reserved block type
            }

            for (;;) {
                const int sym = litlen.Decode(br);
                if (sym < 0) return false;
                if (sym < 256) {
                    if (out.size() + 1 > max_out) return false;
                    out.push_back(static_cast<uint8_t>(sym));
                } else if (sym == 256) {
                    break;
                } else {
                    const int idx = sym - 257;
                    if (idx < 0 || idx >= 29) return false;
                    int length = kLengthBases[idx];
                    if (kLengthExtra[idx] > 0) {
                        const int extra = getbits(kLengthExtra[idx]);
                        if (extra < 0) return false;
                        length += extra;
                    }
                    const int dsym = dist.Decode(br);
                    if (dsym < 0 || dsym >= 30) return false;
                    int distance = kDistBases[dsym];
                    if (kDistExtra[dsym] > 0) {
                        const int extra = getbits(kDistExtra[dsym]);
                        if (extra < 0) return false;
                        distance += extra;
                    }
                    if (distance > static_cast<int>(out.size())) return false;
                    if (out.size() + static_cast<size_t>(length) > max_out) return false;
                    const size_t from = out.size() - static_cast<size_t>(distance);
                    for (int k = 0; k < length; k++)
                        out.push_back(out[from + static_cast<size_t>(k)]);
                }
            }
        }
        if (last) break;
    }
    return true;
}

// Box-average downsample of packed RGBA8 so the largest side is at
// most max_dim. Returns the input unchanged (move) when already small.
void DownscaleRgba(int w, int h, std::vector<uint8_t> &&rgba, int max_dim, int &out_w,
                   int &out_h, std::vector<uint8_t> &out) {
    out_w = w;
    out_h = h;
    const int longest = std::max(w, h);
    if (longest <= max_dim || w <= 0 || h <= 0) {
        out = std::move(rgba);
        return;
    }
    const float scale = static_cast<float>(max_dim) / static_cast<float>(longest);
    out_w = std::max(1, static_cast<int>(w * scale + 0.5f));
    out_h = std::max(1, static_cast<int>(h * scale + 0.5f));
    out.assign(static_cast<size_t>(out_w) * static_cast<size_t>(out_h) * 4, 0);
    for (int y = 0; y < out_h; y++) {
        const int y0 = y * h / out_h;
        const int y1 = std::max(y0 + 1, (y + 1) * h / out_h);
        for (int x = 0; x < out_w; x++) {
            const int x0 = x * w / out_w;
            const int x1 = std::max(x0 + 1, (x + 1) * w / out_w);
            uint32_t r = 0, g = 0, b = 0, a = 0;
            for (int sy = y0; sy < y1; sy++) {
                const uint8_t *row = &rgba[(static_cast<size_t>(sy) * w + x0) * 4];
                for (int sx = x0; sx < x1; sx++) {
                    r += row[0];
                    g += row[1];
                    b += row[2];
                    a += row[3];
                    row += 4;
                }
            }
            const uint32_t count = static_cast<uint32_t>((x1 - x0) * (y1 - y0));
            uint8_t *dst = &out[(static_cast<size_t>(y) * out_w + x) * 4];
            dst[0] = static_cast<uint8_t>((r + count / 2) / count);
            dst[1] = static_cast<uint8_t>((g + count / 2) / count);
            dst[2] = static_cast<uint8_t>((b + count / 2) / count);
            dst[3] = static_cast<uint8_t>((a + count / 2) / count);
        }
    }
}

std::string LowerAscii(std::string s) {
    for (char &c : s)
        if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
    return s;
}

bool FormatLocalTime(int64_t epoch, const char *fmt, std::string &out) {
    const std::time_t t = static_cast<std::time_t>(epoch);
    std::tm tm{};
#if defined(_WIN32)
    if (localtime_s(&tm, &t) != 0) return false;
#else
    if (!localtime_r(&t, &tm)) return false;
#endif
    char buf[64];
    if (std::strftime(buf, sizeof(buf), fmt, &tm) == 0) return false;
    out = buf;
    return true;
}

} // namespace

bool DecodePngFileToRgba(const std::string &path, int &width, int &height,
                         std::vector<uint8_t> &rgba, std::string &error) {
    width = height = 0;
    rgba.clear();
    std::ifstream in(path, std::ios::binary);
    if (!in) {
        error = "Couldn't open the image file.";
        return false;
    }
    std::vector<uint8_t> file((std::istreambuf_iterator<char>(in)),
                              std::istreambuf_iterator<char>());
    static constexpr uint8_t kSig[8] = {137, 80, 78, 71, 13, 10, 26, 10};
    if (file.size() < 8 || std::memcmp(file.data(), kSig, 8) != 0) {
        error = "That file is not a PNG image.";
        return false;
    }

    int w = 0, h = 0, channels = 0;
    bool haveIhdr = false;
    std::vector<uint8_t> idat;
    size_t pos = 8;
    while (pos + 8 <= file.size()) {
        const uint32_t len = (static_cast<uint32_t>(file[pos]) << 24) |
                             (static_cast<uint32_t>(file[pos + 1]) << 16) |
                             (static_cast<uint32_t>(file[pos + 2]) << 8) |
                             file[pos + 3];
        const char *type = reinterpret_cast<const char *>(&file[pos + 4]);
        const size_t dataPos = pos + 8;
        if (dataPos + len + 4 > file.size()) {
            error = "The PNG file is truncated.";
            return false;
        }
        if (std::memcmp(type, "IHDR", 4) == 0) {
            if (len != 13 || haveIhdr) {
                error = "The PNG file is corrupt.";
                return false;
            }
            auto u32 = [&](size_t off) {
                return (static_cast<uint32_t>(file[dataPos + off]) << 24) |
                       (static_cast<uint32_t>(file[dataPos + off + 1]) << 16) |
                       (static_cast<uint32_t>(file[dataPos + off + 2]) << 8) |
                       file[dataPos + off + 3];
            };
            const uint32_t uw = u32(0), uh = u32(4);
            const int depth = file[dataPos + 8];
            const int color = file[dataPos + 9];
            const int interlace = file[dataPos + 12];
            if (uw == 0 || uh == 0 || uw > 16384 || uh > 16384 ||
                static_cast<uint64_t>(uw) * uh > 100'000'000ull) {
                error = "That image is unusually large.";
                return false;
            }
            if (depth != 8) {
                error = "Only 8-bit PNG images are supported.";
                return false;
            }
            switch (color) {
                case 0: channels = 1; break; // gray
                case 2: channels = 3; break; // RGB
                case 4: channels = 2; break; // gray+alpha
                case 6: channels = 4; break; // RGBA
                default:
                    error = "That PNG color type is not supported.";
                    return false;
            }
            if (interlace != 0) {
                error = "Interlaced PNG images are not supported.";
                return false;
            }
            w = static_cast<int>(uw);
            h = static_cast<int>(uh);
            haveIhdr = true;
        } else if (std::memcmp(type, "IDAT", 4) == 0) {
            idat.insert(idat.end(), file.begin() + static_cast<std::ptrdiff_t>(dataPos),
                        file.begin() + static_cast<std::ptrdiff_t>(dataPos + len));
        } else if (std::memcmp(type, "IEND", 4) == 0) {
            break;
        }
        pos = dataPos + len + 4;
    }
    if (!haveIhdr || idat.empty()) {
        error = "The PNG file is corrupt.";
        return false;
    }

    const size_t rowBytes = static_cast<size_t>(w) * static_cast<size_t>(channels);
    const size_t expected = static_cast<size_t>(h) * (rowBytes + 1);
    std::vector<uint8_t> raw;
    if (!Inflate(idat, raw, expected)) {
        error = "The PNG image data is corrupt.";
        return false;
    }
    if (raw.size() != expected) {
        error = "The PNG image data is corrupt.";
        return false;
    }

    // Undo the per-row filters in place.
    const size_t stride = rowBytes + 1;
    for (int y = 0; y < h; y++) {
        uint8_t *row = &raw[static_cast<size_t>(y) * stride + 1];
        const uint8_t *prev = y > 0 ? &raw[static_cast<size_t>(y - 1) * stride + 1]
                                    : nullptr;
        auto at = [](const uint8_t *r, size_t i) { return r ? r[i] : 0; };
        switch (raw[static_cast<size_t>(y) * stride]) {
            case 0:
                break;
            case 1:
                for (size_t x = static_cast<size_t>(channels); x < rowBytes; x++)
                    row[x] = static_cast<uint8_t>(row[x] + row[x - channels]);
                break;
            case 2:
                if (prev)
                    for (size_t x = 0; x < rowBytes; x++)
                        row[x] = static_cast<uint8_t>(row[x] + prev[x]);
                break;
            case 3:
                for (size_t x = 0; x < rowBytes; x++) {
                    const int left = x >= static_cast<size_t>(channels) ? row[x - channels] : 0;
                    const int up = at(prev, x);
                    row[x] = static_cast<uint8_t>(row[x] + ((left + up) >> 1));
                }
                break;
            case 4:
                for (size_t x = 0; x < rowBytes; x++) {
                    const int a = x >= static_cast<size_t>(channels) ? row[x - channels] : 0;
                    const int b = at(prev, x);
                    const int c = (prev && x >= static_cast<size_t>(channels))
                                      ? prev[x - channels]
                                      : 0;
                    const int p = a + b - c;
                    const int pa = std::abs(p - a);
                    const int pb = std::abs(p - b);
                    const int pc = std::abs(p - c);
                    const int qr = (pa <= pb && pa <= pc) ? a : (pb <= pc ? b : c);
                    row[x] = static_cast<uint8_t>(row[x] + qr);
                }
                break;
            default:
                error = "The PNG filter type is corrupt.";
                return false;
        }
    }

    // Expand to RGBA8.
    rgba.assign(static_cast<size_t>(w) * static_cast<size_t>(h) * 4, 255);
    for (int y = 0; y < h; y++) {
        const uint8_t *row = &raw[static_cast<size_t>(y) * stride + 1];
        uint8_t *dstRow = &rgba[static_cast<size_t>(y) * static_cast<size_t>(w) * 4];
        for (int x = 0; x < w; x++) {
            uint8_t *dst = dstRow + static_cast<size_t>(x) * 4;
            const uint8_t *s = row + static_cast<size_t>(x) * static_cast<size_t>(channels);
            switch (channels) {
                case 1:
                    dst[0] = dst[1] = dst[2] = s[0];
                    break;
                case 2:
                    dst[0] = dst[1] = dst[2] = s[0];
                    dst[3] = s[1];
                    break;
                case 3:
                    dst[0] = s[0];
                    dst[1] = s[1];
                    dst[2] = s[2];
                    break;
                default:
                    dst[0] = s[0];
                    dst[1] = s[1];
                    dst[2] = s[2];
                    dst[3] = s[3];
                    break;
            }
        }
    }
    width = w;
    height = h;
    return true;
}

// ---------------------------------------------------------------------------
// Engine

struct RecentScreenshots::Impl {
    struct Job {
        enum Kind { Scan, Thumb, Copy } kind;
        std::string arg; // dir for Scan, path otherwise
    };

    std::thread worker;
    bool started = false;
    bool stop = false;

    std::mutex mutex;
    std::condition_variable cv;
    std::deque<Job> urgent; // thumbnails + copies (user-visible work first)
    std::deque<Job> normal; // scans

    // Scan coalescing: at most one running and one pending (latest) dir.
    bool scan_active = false;
    std::string scan_active_dir;
    bool scan_pending = false;
    std::string scan_pending_dir;

    std::unordered_set<std::string> thumb_requested;

    std::deque<RecentScreenshots::ScanResult> scan_results;
    std::deque<RecentScreenshots::ThumbResult> thumb_results;
    std::deque<RecentScreenshots::CopyResult> copy_results;

    CopyFn copy_fn;

    void EnsureWorker() {
        if (started) return;
        started = true;
        stop = false;
        worker = std::thread([this] { WorkerMain(); });
    }

    void WorkerMain() {
        for (;;) {
            Job job;
            {
                std::unique_lock<std::mutex> lock(mutex);
                cv.wait(lock, [this] { return stop || !urgent.empty() || !normal.empty(); });
                if (stop) return;
                if (!urgent.empty()) {
                    job = urgent.front();
                    urgent.pop_front();
                } else {
                    job = normal.front();
                    normal.pop_front();
                    scan_active = true;
                    scan_active_dir = job.arg;
                }
            }
            if (job.kind == Job::Scan) {
                ScanResult result = DoScan(job.arg);
                {
                    std::lock_guard<std::mutex> lock(mutex);
                    scan_active = false;
                    scan_results.push_back(std::move(result));
                    thumb_requested.clear(); // new listing: allow re-decodes
                    if (scan_pending) {
                        scan_pending = false;
                        normal.push_back(Job{Job::Scan, scan_pending_dir});
                        scan_pending_dir.clear();
                    }
                }
            } else if (job.kind == Job::Thumb) {
                ThumbResult result;
                result.path = job.arg;
                int w = 0, h = 0;
                std::string error;
                if (DecodePngFileToRgba(job.arg, w, h, result.rgba, error)) {
                    result.width = w;
                    result.height = h;
                    DownscaleRgba(w, h, std::move(result.rgba), 256, result.thumb_w,
                                  result.thumb_h, result.rgba);
                    result.ok = true;
                }
                {
                    std::lock_guard<std::mutex> lock(mutex);
                    thumb_results.push_back(std::move(result));
                }
            } else { // Copy
                CopyResult result;
                result.path = job.arg;
                CopyFn fn;
                {
                    std::lock_guard<std::mutex> lock(mutex);
                    fn = copy_fn;
                }
                if (fn) {
                    result.ok = fn(job.arg, result.error);
                } else {
                    result.error = "Copy is not available.";
                }
                {
                    std::lock_guard<std::mutex> lock(mutex);
                    copy_results.push_back(std::move(result));
                }
            }
        }
    }

    static ScanResult DoScan(const std::string &dir) {
        ScanResult result;
        result.dir = dir;
        std::error_code ec;
        const std::filesystem::path root(dir);
        result.dir_exists = std::filesystem::is_directory(root, ec);
        if (!result.dir_exists) return result;

        // file_time_type -> system_clock conversion via a now/now pair
        // (the two clocks' epochs differ, but both tick in real time,
        // so the offset between simultaneous samples is the epoch gap).
        const auto sysNow = std::chrono::system_clock::now();
        const auto fileNow = std::filesystem::file_time_type::clock::now();

        std::filesystem::directory_iterator it(root, ec), end;
        for (; !ec && it != end; it.increment(ec)) {
            const auto &entry = *it;
            if (!entry.is_regular_file(ec)) {
                ec.clear(); // one bad entry must not abort the listing
                continue;
            }
            if (LowerAscii(entry.path().extension().string()) != ".png") continue;
            ScreenshotEntryInfo info;
            info.path = entry.path().string();
            info.filename = entry.path().filename().string();
            info.size = entry.file_size(ec);
            if (ec) {
                ec.clear();
                continue;
            }
            const auto ft = entry.last_write_time(ec);
            if (ec) {
                ec.clear();
                continue;
            }
            const auto st = sysNow + (ft - fileNow);
            info.mtime = std::chrono::system_clock::to_time_t(st);
            // Formatting happens here, off the rendering thread.
            FormatLocalTime(info.mtime, "%b %d %H:%M", info.display_time);
            FormatLocalTime(info.mtime, "%b %d, %Y %H:%M", info.display_datetime);
            result.entries.push_back(std::move(info));
        }
        std::sort(result.entries.begin(), result.entries.end(),
                  [](const ScreenshotEntryInfo &a, const ScreenshotEntryInfo &b) {
                      if (a.mtime != b.mtime) return a.mtime > b.mtime;
                      return a.filename > b.filename;
                  });
        constexpr size_t kMaxEntries = 200;
        if (result.entries.size() > kMaxEntries)
            result.entries.resize(kMaxEntries);
        return result;
    }
};

RecentScreenshots::RecentScreenshots() : impl_(new Impl()) {}
RecentScreenshots::~RecentScreenshots() {
    Stop();
    delete impl_;
}

void RecentScreenshots::Stop() {
    if (!impl_->started) return;
    {
        std::lock_guard<std::mutex> lock(impl_->mutex);
        impl_->stop = true;
    }
    impl_->cv.notify_all();
    if (impl_->worker.joinable()) impl_->worker.join();
    impl_->started = false;
}

void RecentScreenshots::SetCopyFn(CopyFn fn) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    impl_->copy_fn = std::move(fn);
}

void RecentScreenshots::RequestScan(const std::string &dir) {
    if (dir.empty()) return;
    std::lock_guard<std::mutex> lock(impl_->mutex);
    impl_->EnsureWorker();
    if (impl_->scan_active) {
        if (impl_->scan_active_dir == dir && !impl_->scan_pending) return;
        impl_->scan_pending = true;
        impl_->scan_pending_dir = dir;
        return;
    }
    // De-duplicate against the same scan already queued.
    for (const auto &job : impl_->normal)
        if (job.kind == Impl::Job::Scan && job.arg == dir) return;
    impl_->normal.push_back(Impl::Job{Impl::Job::Scan, dir});
    impl_->cv.notify_one();
}

void RecentScreenshots::RequestThumbnail(const std::string &path) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    if (!impl_->thumb_requested.insert(path).second) return;
    impl_->EnsureWorker();
    // Thumbnails jump ahead of scans but stay behind copies already
    // queued, and each new request goes to the back of the urgent
    // queue, so the order the UI asks (left-to-right in the viewport)
    // is the decode order.
    impl_->urgent.push_back(Impl::Job{Impl::Job::Thumb, path});
    impl_->cv.notify_one();
}

void RecentScreenshots::ForgetThumbnail(const std::string &path) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    impl_->thumb_requested.erase(path);
}

void RecentScreenshots::RequestCopy(const std::string &path) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    impl_->EnsureWorker();
    impl_->urgent.push_front(Impl::Job{Impl::Job::Copy, path});
    impl_->cv.notify_one();
}

bool RecentScreenshots::PollScan(ScanResult &out) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    if (impl_->scan_results.empty()) return false;
    out = std::move(impl_->scan_results.front());
    impl_->scan_results.pop_front();
    return true;
}

bool RecentScreenshots::PollThumb(ThumbResult &out) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    if (impl_->thumb_results.empty()) return false;
    out = std::move(impl_->thumb_results.front());
    impl_->thumb_results.pop_front();
    return true;
}

bool RecentScreenshots::PollCopy(CopyResult &out) {
    std::lock_guard<std::mutex> lock(impl_->mutex);
    if (impl_->copy_results.empty()) return false;
    out = std::move(impl_->copy_results.front());
    impl_->copy_results.pop_front();
    return true;
}
