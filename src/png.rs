//! PNG writer backed by the `png` crate: real DEFLATE compression in RGBA8.
//!
//! Rows are streamed through the encoder so saving only holds one converted
//! RGBA row in memory on top of the encoder's internal buffers.

use std::io::{self, Write};

use crate::frame::Frame;

fn png_err(err: png::EncodingError) -> io::Error {
    io::Error::new(io::ErrorKind::Other, err.to_string())
}

pub fn write_png<W: Write>(w: &mut W, frame: &Frame) -> io::Result<()> {
    let mut encoder = png::Encoder::new(w, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Default);
    let mut writer = encoder.write_header().map_err(png_err)?;
    {
        let mut stream = writer.stream_writer().map_err(png_err)?;
        let row_bytes = frame.width as usize * 4;
        let mut row = vec![0u8; row_bytes];
        for y in 0..frame.height as usize {
            let src = &frame.pixels[y * row_bytes..(y + 1) * row_bytes];
            for (dst, src_px) in row.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                dst[0] = src_px[2]; // R
                dst[1] = src_px[1]; // G
                dst[2] = src_px[0]; // B
                dst[3] = 255; // screenshots are opaque
            }
            stream.write_all(&row)?;
        }
        stream.finish().map_err(png_err)?;
    }
    writer.finish().map_err(png_err)
}

#[allow(dead_code)] // used by the Linux clipboard path
pub fn png_to_vec(frame: &Frame) -> Vec<u8> {
    let mut v = Vec::with_capacity(1024 + frame.pixels.len() / 4);
    // Writing to a Vec cannot fail in practice.
    let _ = write_png(&mut v, frame);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_structure() {
        let frame = Frame { width: 2, height: 1, pixels: vec![10, 20, 30, 255, 40, 50, 60, 255] };
        let png = png_to_vec(&frame);
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..20], &2u32.to_be_bytes());
        assert_eq!(&png[20..24], &1u32.to_be_bytes());
        assert_eq!(png[24], 8);
        assert_eq!(png[25], 6); // RGBA
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

        let decoder = png::Decoder::new(&png[..]);
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut out).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(&out[..info.buffer_size()], &[30, 20, 10, 255, 60, 50, 40, 255]);
    }

    #[test]
    fn png_is_compressed() {
        let frame = Frame {
            width: 128,
            height: 128,
            pixels: [10u8, 20, 30, 255].repeat(128 * 128),
        };
        let png = png_to_vec(&frame);
        assert!(
            png.len() < frame.pixels.len() / 10,
            "expected compressed PNG, got {} bytes for {} raw bytes",
            png.len(),
            frame.pixels.len()
        );
    }
}
