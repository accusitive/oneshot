//! One captured screen, as tightly packed BGRA pixels (top-down).
//!
//! BGRA is the native byte order of both capture paths with zero fuss:
//! Windows 32bpp DIBs and little-endian X11 ZPixmap data are both
//! B,G,R,x per pixel. Nothing is converted until the user asks for an
//! output format (clipboard DIB, PNG), and that conversion touches only
//! the cropped region, never the full screen.

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// BGRA, top-down, row stride == width * 4. Alpha bytes are set to 255
    /// (screenshots are opaque).
    pub pixels: Vec<u8>,
}

impl Frame {
    /// Build a top-down frame from bottom-up BGRA rows (Windows DIB order).
    #[allow(dead_code)] // Windows path only; Linux rows are already top-down
    pub fn from_bottom_up(mut pixels: Vec<u8>, width: u32, height: u32) -> Frame {
        let stride = width as usize * 4;
        let mut row = vec![0u8; stride];
        for i in 0..(height as usize / 2) {
            let a = i * stride;
            let b = (height as usize - 1 - i) * stride;
            row.copy_from_slice(&pixels[a..a + stride]);
            pixels.copy_within(b..b + stride, a);
            pixels[b..b + stride].copy_from_slice(&row);
        }
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Frame { width, height, pixels }
    }

    pub fn save_png(&self, path: &std::path::Path) -> io::Result<()> {
        let mut f = File::create(path)?;
        crate::png::write_png(&mut f, self)
    }
}

/// `oneshot-20260815-143022.png`, local time (via the platform module)
/// so filenames match what the user sees. Used as the pre-filled name
/// in the Ctrl+S save-file dialog.
pub fn timestamped_name() -> String {
    let (y, mo, d, h, mi, s) = crate::platform::local_now();
    oneshot_common::format_screenshot_name(y, mo, d, h, mi, s)
}

/// `oneshot-20260815-143022.png` inside `dir`.
#[allow(dead_code)] // used by the Linux save path; Windows uses timestamped_name
pub fn timestamped_path(dir: &std::path::Path) -> PathBuf {
    dir.join(timestamped_name())
}

/// Append `.png` when `path` has no extension (the user typed a bare
/// name into a save dialog); an existing extension is left alone.
#[allow(dead_code)] // used by the Linux save dialog; Windows relies on DefExt
pub fn with_png_extension(path: PathBuf) -> PathBuf {
    match path.extension() {
        None => {
            let mut os = path.into_os_string();
            os.push(".png");
            PathBuf::from(os)
        }
        Some(_) => path,
    }
}

/// Seconds since the Unix epoch (0 before the epoch / on clock error).
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Current UTC time, broken down.
pub fn utc_now() -> (i32, u32, u32, u32, u32, u32) {
    oneshot_common::utc_breakdown(now_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_up_is_flipped() {
        let f = Frame::from_bottom_up(vec![1, 2, 3, 4, 5, 6, 7, 8], 1, 2);
        assert_eq!(&f.pixels[0..3], &[5, 6, 7]);
        assert_eq!(f.pixels[3], 255);
    }

    #[test]
    fn png_extension_added_only_when_missing() {
        assert_eq!(
            with_png_extension(PathBuf::from("shot")),
            PathBuf::from("shot.png")
        );
        assert_eq!(
            with_png_extension(PathBuf::from("shot.png")),
            PathBuf::from("shot.png")
        );
        assert_eq!(
            with_png_extension(PathBuf::from("shot.PNG")),
            PathBuf::from("shot.PNG")
        );
        assert_eq!(
            with_png_extension(PathBuf::from("dir.with.dots/shot")),
            PathBuf::from("dir.with.dots/shot.png")
        );
    }

    #[test]
    fn utc_epoch() {
        let (y, mo, d, ..) = utc_now();
        assert!((2024..=2100).contains(&y), "sane year {y}");
        assert!((1..=12).contains(&mo));
        assert!((1..=31).contains(&d));
    }
}
