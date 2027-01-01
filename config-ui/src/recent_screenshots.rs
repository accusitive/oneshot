//! Recent-screenshots engine for the config panel: everything that
//! touches the filesystem or decodes image data happens on a single
//! worker thread, so the rendering thread never blocks on file I/O,
//! PNG decoding, or clipboard preparation. The UI thread only polls
//! for finished results (cheap queue drains under a brief lock) and
//! uploads a bounded number of thumbnails to the GPU per frame.
//!
//! Platform specifics are injected as callbacks (see
//! `PlatformServices` in `ui_config.rs`): texture creation (DX11 vs
//! GL), putting an image on the clipboard, and revealing a file in
//! the file manager. The copy callback runs on the worker thread,
//! so it may read/decode files freely; it must not touch ImGui or
//! the UI.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone)]
pub struct ScreenshotEntryInfo {
    pub path: PathBuf,     // full path
    pub filename: String,  // basename
    pub mtime: i64,        // seconds since epoch (local display below)
    pub size: u64,         // bytes
    // Preformatted on the worker thread, so the UI thread never has
    // to convert times. short: "Aug 15 14:30"; long: "Aug 15, 2026 14:30".
    pub display_time: String,
    pub display_datetime: String,
}

/// Runs an image copy for `path` (e.g. Windows CF_DIB / wl-copy).
/// Invoked on the worker thread; `Err` carries a user-facing message.
pub type CopyFn = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

#[derive(Debug)]
pub struct ScanResult {
    pub dir: PathBuf,
    pub dir_exists: bool,
    pub entries: Vec<ScreenshotEntryInfo>, // newest first, capped
}

#[derive(Debug)]
pub struct ThumbResult {
    pub path: PathBuf,
    pub width: u32,    // original image size
    pub height: u32,
    pub thumb_w: u32,  // decoded thumbnail size
    pub thumb_h: u32,
    pub rgba: Vec<u8>, // packed RGBA8 thumbnail
    pub ok: bool,
}

#[derive(Debug)]
pub struct CopyResult {
    #[allow(dead_code)] // carried for the UI's benefit; currently unread
    pub path: PathBuf,
    pub ok: bool,
    pub error: String,
}

// ---------------------------------------------------------------------------
// PNG decoding (8-bit, non-interlaced). The oneshot daemon writes
// 8-bit RGBA PNGs; 8-bit gray/gray+alpha/RGB are also handled. The
// header constraints below mirror what the hand-rolled C++ decoder
// this replaces accepted, so error messages and refusals line up;
// the actual DEFLATE work is the `png` crate's.

/// Decode a PNG file fully to packed RGBA8 (top-down).
pub fn decode_png_file_to_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file = std::fs::read(path).map_err(|_| "Couldn't open the image file.".to_string())?;
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if file.len() < 8 || file[..8] != SIG {
        return Err("That file is not a PNG image.".to_string());
    }

    // Header walk: find IHDR constraints before handing off to the
    // decoder (which would happily accept much more).
    let (width, height, channels) = parse_ihdr(&file)?;

    let mut decoder = png::Decoder::new(&file[..]);
    // Expand palette/gray/RGB as the decoder prefers; we then map
    // whatever channel layout comes back onto RGBA ourselves. Our
    // IHDR gate already refused palette color type 3, so EXPAND here
    // only normalises bit-depth/channel edge cases.
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|e| map_png_error(&e))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| map_png_error(&e))?;
    let raw = &buf[..info.buffer_size()];
    let out_channels = match info.color_type {
        png::ColorType::Grayscale => 1usize,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => {
            return Err("That PNG color type is not supported.".to_string())
        }
    };
    if raw.len() != width as usize * height as usize * out_channels {
        return Err("The PNG image data is corrupt.".to_string());
    }
    // The IHDR channels and the decoded layout must agree when no
    // expansion was needed; EXPAND only ever adds channels (gray ->
    // gray is untouched, RGB stays RGB), so just use what came back.
    let _ = channels;

    let mut rgba = vec![255u8; width as usize * height as usize * 4];
    for (dst, src) in rgba
        .chunks_exact_mut(4)
        .zip(raw.chunks_exact(out_channels))
    {
        match out_channels {
            1 => {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
            }
            2 => {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
            3 => {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
            }
            _ => dst.copy_from_slice(src),
        }
    }
    Ok((width, height, rgba))
}

fn map_png_error(e: &png::DecodingError) -> String {
    match e {
        png::DecodingError::IoError(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => {
            "The PNG file is truncated.".to_string()
        }
        _ => {
            // CRC/format problems read as corruption — unless the file
            // simply ran out mid-chunk, which the png crate reports as
            // a format error carrying "truncated" text on some paths.
            if e.to_string().contains("truncated") {
                "The PNG file is truncated.".to_string()
            } else {
                "The PNG image data is corrupt.".to_string()
            }
        }
    }
}

/// Walk chunks to the IHDR and apply the decoder gates. Returns
/// (width, height, channels).
fn parse_ihdr(file: &[u8]) -> Result<(u32, u32, usize), String> {
    let mut pos = 8usize;
    while pos + 8 <= file.len() {
        let len = u32::from_be_bytes([file[pos], file[pos + 1], file[pos + 2], file[pos + 3]])
            as usize;
        let ctype = &file[pos + 4..pos + 8];
        let data_pos = pos + 8;
        if data_pos + len + 4 > file.len() {
            return Err("The PNG file is truncated.".to_string());
        }
        if ctype == b"IHDR" {
            if len != 13 {
                return Err("The PNG file is corrupt.".to_string());
            }
            let u32_at = |off: usize| {
                u32::from_be_bytes([
                    file[data_pos + off],
                    file[data_pos + off + 1],
                    file[data_pos + off + 2],
                    file[data_pos + off + 3],
                ])
            };
            let (w, h) = (u32_at(0), u32_at(4));
            let depth = file[data_pos + 8];
            let color = file[data_pos + 9];
            let interlace = file[data_pos + 12];
            if w == 0 || h == 0 || w > 16384 || h > 16384 || (w as u64) * (h as u64) > 100_000_000
            {
                return Err("That image is unusually large.".to_string());
            }
            if depth != 8 {
                return Err("Only 8-bit PNG images are supported.".to_string());
            }
            let channels = match color {
                0 => 1, // gray
                2 => 3, // RGB
                4 => 2, // gray+alpha
                6 => 4, // RGBA
                _ => return Err("That PNG color type is not supported.".to_string()),
            };
            if interlace != 0 {
                return Err("Interlaced PNG images are not supported.".to_string());
            }
            return Ok((w, h, channels));
        }
        pos = data_pos + len + 4;
    }
    Err("The PNG file is corrupt.".to_string())
}

/// Box-average downsample of packed RGBA8 so the largest side is at
/// most `max_dim`. Returns the input unchanged when already small.
pub fn downscale_rgba(
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    max_dim: u32,
) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_dim || w == 0 || h == 0 {
        return (w, h, rgba);
    }
    let scale = max_dim as f32 / longest as f32;
    let out_w = ((w as f32 * scale) + 0.5) as u32;
    let out_h = ((h as f32 * scale) + 0.5) as u32;
    let out_w = out_w.max(1);
    let out_h = out_h.max(1);
    let (w_us, h_us) = (w as usize, h as usize);
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    for y in 0..out_h as usize {
        let y0 = y * h_us / out_h as usize;
        let y1 = ((y + 1) * h_us / out_h as usize).max(y0 + 1);
        for x in 0..out_w as usize {
            let x0 = x * w_us / out_w as usize;
            let x1 = ((x + 1) * w_us / out_w as usize).max(x0 + 1);
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                let row = &rgba[(sy * w_us + x0) * 4..];
                for sx in 0..(x1 - x0) {
                    let px = &row[sx * 4..sx * 4 + 4];
                    r += px[0] as u32;
                    g += px[1] as u32;
                    b += px[2] as u32;
                    a += px[3] as u32;
                }
            }
            let count = ((x1 - x0) * (y1 - y0)) as u32;
            let dst = &mut out[(y * out_w as usize + x) * 4..];
            dst[0] = ((r + count / 2) / count) as u8;
            dst[1] = ((g + count / 2) / count) as u8;
            dst[2] = ((b + count / 2) / count) as u8;
            dst[3] = ((a + count / 2) / count) as u8;
        }
    }
    (out_w, out_h, out)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Local-time breakdown for an epoch second, formatted like the old
/// `strftime("%b %d %H:%M")` / `("%b %d, %Y %H:%M")` output. Empty
/// strings when the local time cannot be determined.
fn format_local_times(epoch: i64) -> (String, String) {
    match local_breakdown(epoch) {
        Some((year, month, day, hour, minute)) => {
            let mon = MONTHS.get((month as usize).saturating_sub(1)).copied().unwrap_or("");
            (
                format!("{mon} {day:02} {hour:02}:{minute:02}"),
                format!("{mon} {day:02}, {year:04} {hour:02}:{minute:02}"),
            )
        }
        None => (String::new(), String::new()),
    }
}

#[cfg(windows)]
fn local_breakdown(epoch: i64) -> Option<(i32, u32, u32, u32, u32)> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::FileTimeToSystemTime;
    // Unix epoch in 100-ns ticks since 1601-01-01.
    let ticks = (epoch + 11_644_473_600).checked_mul(10_000_000)?;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut st = SYSTEMTIME::default();
    unsafe { FileTimeToSystemTime(&ft, &mut st).ok()? };
    Some((
        st.wYear as i32,
        st.wMonth as u32,
        st.wDay as u32,
        st.wHour as u32,
        st.wMinute as u32,
    ))
}

#[cfg(target_os = "linux")]
fn local_breakdown(epoch: i64) -> Option<(i32, u32, u32, u32, u32)> {
    unsafe {
        let t = epoch as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        Some((
            tm.tm_year + 1900,
            (tm.tm_mon + 1) as u32,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
        ))
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn local_breakdown(epoch: i64) -> Option<(i32, u32, u32, u32, u32)> {
    // UTC fallback (Howard Hinnant's civil_from_days).
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    Some((
        (y + if m <= 2 { 1 } else { 0 }) as i32,
        m as u32,
        d as u32,
        (secs / 3600) as u32,
        ((secs % 3600) / 60) as u32,
    ))
}

// ---------------------------------------------------------------------------
// Engine

enum JobKind {
    Scan,
    Thumb,
    Copy,
}

struct Job {
    kind: JobKind,
    arg: PathBuf, // dir for Scan, path otherwise
}

struct State {
    stop: bool,
    urgent: VecDeque<Job>, // thumbnails + copies (user-visible work first)
    normal: VecDeque<Job>, // scans
    // Scan coalescing: at most one running and one pending (latest) dir.
    scan_active: bool,
    scan_active_dir: PathBuf,
    scan_pending: bool,
    scan_pending_dir: PathBuf,
    thumb_requested: HashSet<PathBuf>,
    scan_results: VecDeque<ScanResult>,
    thumb_results: VecDeque<ThumbResult>,
    copy_results: VecDeque<CopyResult>,
}

struct Inner {
    state: Mutex<State>,
    cv: Condvar,
    copy_fn: Mutex<Option<CopyFn>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

pub struct RecentScreenshots {
    inner: Arc<Inner>,
}

impl RecentScreenshots {
    pub fn new() -> Self {
        RecentScreenshots {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    stop: false,
                    urgent: VecDeque::new(),
                    normal: VecDeque::new(),
                    scan_active: false,
                    scan_active_dir: PathBuf::new(),
                    scan_pending: false,
                    scan_pending_dir: PathBuf::new(),
                    thumb_requested: HashSet::new(),
                    scan_results: VecDeque::new(),
                    thumb_results: VecDeque::new(),
                    copy_results: VecDeque::new(),
                }),
                cv: Condvar::new(),
                copy_fn: Mutex::new(None),
                worker: Mutex::new(None),
            }),
        }
    }

    pub fn set_copy_fn(&self, f: CopyFn) {
        *self.inner.copy_fn.lock().unwrap() = Some(f);
    }

    fn ensure_worker(&self) {
        let mut worker = self.inner.worker.lock().unwrap();
        if worker.is_some() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        *worker = Some(std::thread::spawn(move || worker_main(inner)));
    }

    /// Queue a directory scan. Repeated requests for a scan that is
    /// already running coalesce into one follow-up scan for the
    /// latest directory.
    pub fn request_scan(&self, dir: &Path) {
        if dir.as_os_str().is_empty() {
            return;
        }
        {
            let mut st = self.inner.state.lock().unwrap();
            if st.scan_active {
                if st.scan_active_dir == dir && !st.scan_pending {
                    return;
                }
                st.scan_pending = true;
                st.scan_pending_dir = dir.to_path_buf();
                return;
            }
            // De-duplicate against the same scan already queued.
            if st
                .normal
                .iter()
                .any(|j| matches!(j.kind, JobKind::Scan) && j.arg == dir)
            {
                return;
            }
            st.normal.push_back(Job {
                kind: JobKind::Scan,
                arg: dir.to_path_buf(),
            });
        }
        self.ensure_worker();
        self.inner.cv.notify_one();
    }

    /// Queue a thumbnail decode for `path` (deduplicated until the
    /// next completed scan, or until `forget_thumbnail`).
    pub fn request_thumbnail(&self, path: &Path) {
        {
            let mut st = self.inner.state.lock().unwrap();
            if !st.thumb_requested.insert(path.to_path_buf()) {
                return;
            }
            // Thumbnails jump ahead of scans but stay behind copies
            // already queued, and each new request goes to the back
            // of the urgent queue, so the order the UI asks
            // (left-to-right in the viewport) is the decode order.
            st.urgent.push_back(Job {
                kind: JobKind::Thumb,
                arg: path.to_path_buf(),
            });
        }
        self.ensure_worker();
        self.inner.cv.notify_one();
    }

    /// Drop a path from the requested set (its thumbnail was evicted
    /// on the UI side), so the next `request_thumbnail` re-decodes it.
    pub fn forget_thumbnail(&self, path: &Path) {
        self.inner
            .state
            .lock()
            .unwrap()
            .thumb_requested
            .remove(path);
    }

    pub fn request_copy(&self, path: &Path) {
        {
            let mut st = self.inner.state.lock().unwrap();
            st.urgent.push_front(Job {
                kind: JobKind::Copy,
                arg: path.to_path_buf(),
            });
        }
        self.ensure_worker();
        self.inner.cv.notify_one();
    }

    // Drain one finished result of each kind, if any. UI thread only;
    // each call is a short lock + move, never any I/O.
    pub fn poll_scan(&self) -> Option<ScanResult> {
        self.inner.state.lock().unwrap().scan_results.pop_front()
    }

    pub fn poll_thumb(&self) -> Option<ThumbResult> {
        self.inner.state.lock().unwrap().thumb_results.pop_front()
    }

    pub fn poll_copy(&self) -> Option<CopyResult> {
        self.inner.state.lock().unwrap().copy_results.pop_front()
    }

    /// Stop and join the worker thread. Safe to call more than once;
    /// the destructor calls it too.
    pub fn stop(&self) {
        {
            let mut st = self.inner.state.lock().unwrap();
            st.stop = true;
        }
        self.inner.cv.notify_all();
        if let Some(handle) = self.inner.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Default for RecentScreenshots {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RecentScreenshots {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_main(inner: Arc<Inner>) {
    loop {
        let job = {
            let mut st = inner.state.lock().unwrap();
            loop {
                if st.stop {
                    return;
                }
                if let Some(job) = st.urgent.pop_front() {
                    break job;
                }
                if let Some(mut job) = st.normal.pop_front() {
                    st.scan_active = true;
                    st.scan_active_dir = job.arg.clone();
                    break std::mem::replace(
                        &mut job,
                        Job {
                            kind: JobKind::Thumb,
                            arg: PathBuf::new(),
                        },
                    );
                }
                st = inner.cv.wait(st).unwrap();
            }
        };
        match job.kind {
            JobKind::Scan => {
                let result = do_scan(&job.arg);
                let mut st = inner.state.lock().unwrap();
                st.scan_active = false;
                st.thumb_requested.clear(); // new listing: allow re-decodes
                st.scan_results.push_back(result);
                if st.scan_pending {
                    st.scan_pending = false;
                    let pending_dir = std::mem::take(&mut st.scan_pending_dir);
                    st.normal.push_back(Job {
                        kind: JobKind::Scan,
                        arg: pending_dir,
                    });
                }
            }
            JobKind::Thumb => {
                let result = match decode_png_file_to_rgba(&job.arg) {
                    Ok((w, h, rgba)) => {
                        let (tw, th, thumb) = downscale_rgba(w, h, rgba, 256);
                        ThumbResult {
                            path: job.arg,
                            width: w,
                            height: h,
                            thumb_w: tw,
                            thumb_h: th,
                            rgba: thumb,
                            ok: true,
                        }
                    }
                    Err(_) => ThumbResult {
                        path: job.arg,
                        width: 0,
                        height: 0,
                        thumb_w: 0,
                        thumb_h: 0,
                        rgba: Vec::new(),
                        ok: false,
                    },
                };
                inner
                    .state
                    .lock()
                    .unwrap()
                    .thumb_results
                    .push_back(result);
            }
            JobKind::Copy => {
                let copy_fn = inner.copy_fn.lock().unwrap().clone();
                let (ok, error) = match &copy_fn {
                    Some(f) => match f(&job.arg) {
                        Ok(()) => (true, String::new()),
                        Err(e) => (false, e),
                    },
                    None => (false, "Copy is not available.".to_string()),
                };
                inner.state.lock().unwrap().copy_results.push_back(CopyResult {
                    path: job.arg,
                    ok,
                    error,
                });
            }
        }
    }
}

fn do_scan(dir: &Path) -> ScanResult {
    let mut result = ScanResult {
        dir: dir.to_path_buf(),
        dir_exists: false,
        entries: Vec::new(),
    };
    let Ok(meta) = std::fs::metadata(dir) else {
        return result;
    };
    if !meta.is_dir() {
        return result;
    }
    result.dir_exists = true;

    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return result;
    };
    for entry in read_dir.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let path = entry.path();
        let is_png = path
            .extension()
            .map(|e| e.to_string_lossy().eq_ignore_ascii_case("png"))
            .unwrap_or(false);
        if !is_png {
            continue;
        }
        let mtime = match meta.modified() {
            Ok(t) => match t.duration_since(UNIX_EPOCH) {
                Ok(d) => d.as_secs() as i64,
                Err(e) => -(e.duration().as_secs() as i64),
            },
            Err(_) => continue,
        };
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (display_time, display_datetime) = format_local_times(mtime);
        result.entries.push(ScreenshotEntryInfo {
            path,
            filename,
            mtime,
            size: meta.len(),
            display_time,
            display_datetime,
        });
    }
    result.entries.sort_by(|a, b| {
        b.mtime
            .cmp(&a.mtime)
            .then_with(|| b.filename.cmp(&a.filename))
    });
    result.entries.truncate(200);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
        // BGRA top-down frame -> encode via the png crate directly.
        let mut file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(&mut file, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(rgba).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn decode_roundtrip_and_downscale() {
        let dir = std::env::temp_dir().join(format!("oneshot-recent-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        // 4x2 RGBA, distinct pixels.
        let mut px = Vec::new();
        for i in 0..8u8 {
            px.extend_from_slice(&[i * 10, i * 20, i * 30, 255]);
        }
        write_png(&path, 4, 2, &px);
        let (w, h, rgba) = decode_png_file_to_rgba(&path).unwrap();
        assert_eq!((w, h), (4, 2));
        assert_eq!(rgba, px);

        // Downscale 4x2 -> max 2: box average of 2x2 blocks.
        let (tw, th, thumb) = downscale_rgba(4, 2, px.clone(), 2);
        assert_eq!((tw, th), (2, 1));
        assert_eq!(thumb.len(), 8);
        // First output pixel averages (0,0,0,255),(10,20,30,255),
        // (40,80,120,255),(50,100,150,255) -> (25,50,75,255).
        assert_eq!(&thumb[0..4], &[25, 50, 75, 255]);

        // Non-PNG and missing files carry the documented messages.
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"not a png").unwrap();
        assert_eq!(
            decode_png_file_to_rgba(&bad).unwrap_err(),
            "That file is not a PNG image."
        );
        assert_eq!(
            decode_png_file_to_rgba(&dir.join("missing.png")).unwrap_err(),
            "Couldn't open the image file."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_lists_newest_png_first() {
        let dir = std::env::temp_dir().join(format!("oneshot-scan-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_png(&dir.join("a.png"), 1, 1, &[0, 0, 0, 255]);
        write_png(&dir.join("b.PNG"), 1, 1, &[0, 0, 0, 255]);
        std::fs::write(dir.join("c.txt"), b"x").unwrap();
        std::fs::create_dir(dir.join("d.png")).unwrap();
        let result = do_scan(&dir);
        assert!(result.dir_exists);
        assert_eq!(result.entries.len(), 2);
        // Same mtime (written back to back, second-granularity ties
        // broken by filename descending): b.PNG then a.png.
        let names: Vec<&str> = result.entries.iter().map(|e| e.filename.as_str()).collect();
        assert_eq!(names, vec!["b.PNG", "a.png"]);
        let missing = do_scan(&dir.join("nope"));
        assert!(!missing.dir_exists);
        assert!(missing.entries.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
