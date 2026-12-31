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
    // Retained as the canonical row-copy crop; platform capture paths crop
    // directly from their native surfaces where that is cheaper.
    #[allow(dead_code)]
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Frame {
        debug_assert!(x + w <= self.width && y + h <= self.height);
        let stride = self.width as usize * 4;
        let row_bytes = w as usize * 4;
        let mut out = vec![0u8; row_bytes * h as usize];
        for row in 0..h as usize {
            let src = (y as usize + row) * stride + x as usize * 4;
            let dst = row * row_bytes;
            out[dst..dst + row_bytes].copy_from_slice(&self.pixels[src..src + row_bytes]);
        }
        // Normalise alpha: capture surfaces often leave the 4th byte 0.
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Frame { width: w, height: h, pixels: out }
    }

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
        for px in pixels.chunks_exact_mut(4) {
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
    format!("oneshot-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}.png")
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

/// Days-since-epoch -> civil date (Howard Hinnant's algorithm), UTC.
pub fn utc_now() -> (i32, u32, u32, u32, u32, u32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0,399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0,365]
    let mp = (5 * doy + 2) / 153; // [0,11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1,31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1,12]
    let year = if m <= 2 { y + 1 } else { y } as i32;
    (
        year,
        m as u32,
        d as u32,
        (tod / 3600) as u32,
        ((tod % 3600) / 60) as u32,
        (tod % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_copies_right_pixels() {
        // 2x2: red green / blue white, in BGRA.
        let mut px = vec![0u8; 16];
        let set = |px: &mut [u8], i: usize, b: u8, g: u8, r: u8| {
            px[i * 4] = b;
            px[i * 4 + 1] = g;
            px[i * 4 + 2] = r;
            px[i * 4 + 3] = 0;
        };
        set(&mut px, 0, 0, 0, 255);
        set(&mut px, 1, 0, 255, 0);
        set(&mut px, 2, 255, 0, 0);
        set(&mut px, 3, 255, 255, 255);
        let f = Frame { width: 2, height: 2, pixels: px };
        let c = f.crop(1, 0, 1, 2);
        assert_eq!(&c.pixels[0..4], &[0, 255, 0, 255]); // green, alpha forced
        assert_eq!(&c.pixels[4..8], &[255, 255, 255, 255]);
    }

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
        let (y, mo, d, h, mi, s) = (0i64, 0, 0, 0, 0, 0);
        let _ = (y, mo, d, h, mi, s);
        let (y, mo, d, ..) = utc_now();
        assert!((2024..=2100).contains(&y), "sane year {y}");
        assert!((1..=12).contains(&mo));
        assert!((1..=31).contains(&d));
    }
}
