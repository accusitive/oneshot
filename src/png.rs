//! Minimal PNG writer: DEFLATE *stored* blocks, so encoding is essentially
//! memcpy-speed with zero dependencies and zero compression CPU.
//!
//! Trade-off (deliberate): files are large (~width*height*4 bytes). That is
//! the right trade for this tool — saving happens in the foreground and a
//! 1080p photo-like screenshot compresses slowly, while a stored PNG writes
//! in ~10ms and every image viewer still opens it instantly. If file size
//! ever matters more, this module is the single place to swap in a real
//! deflate compressor; nothing else changes.

use std::io::{self, Write};

use crate::frame::Frame;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_BLOCK: usize = 65_535;

// CRC32 (IEEE) table, generated at compile time.
const fn make_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}
const CRC_TABLE: [u32; 256] = make_crc_table();

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn adler32_update(a: u32, data: &[u8]) -> u32 {
    // a = (b << 16) | s, both mod 65521. Process in chunks small enough
    // that the sums cannot overflow u32 (6552 bytes is the classic bound).
    let mut s = a & 0xFFFF;
    let mut b = a >> 16;
    for chunk in data.chunks(5552) {
        for &x in chunk {
            s += x as u32;
            b += s;
        }
        s %= 65521;
        b %= 65521;
    }
    (b << 16) | s
}

fn write_chunk<W: Write>(w: &mut W, ty: &[u8; 4], data: &[u8]) -> io::Result<()> {
    w.write_all(&(data.len() as u32).to_be_bytes())?;
    w.write_all(ty)?;
    w.write_all(data)?;
    let mut crc = crc32_update(0xFFFF_FFFF, ty);
    crc = crc32_update(crc, data);
    w.write_all(&(crc ^ 0xFFFF_FFFF).to_be_bytes())
}

/// Streaming stored-deflate encoder wrapped in PNG IDAT chunks.
struct IdatWriter<'w, W: Write> {
    out: &'w mut W,
    adler: u32,
    block: Vec<u8>,
    first: bool,
}

impl<W: Write> IdatWriter<'_, W> {
    fn flush_block(&mut self, is_final: bool, trailer: &[u8]) -> io::Result<()> {
        let mut payload = Vec::with_capacity(5 + self.block.len() + trailer.len());
        if self.first {
            payload.extend_from_slice(&[0x78, 0x01]); // zlib header, fastest/no compression
            self.first = false;
        }
        payload.push(if is_final { 0x01 } else { 0x00 }); // BFINAL | BTYPE=00 (stored)
        let len = self.block.len() as u16;
        payload.extend_from_slice(&len.to_le_bytes());
        payload.extend_from_slice(&(!len).to_le_bytes());
        payload.extend_from_slice(&self.block);
        payload.extend_from_slice(trailer);
        self.block.clear();
        write_chunk(self.out, b"IDAT", &payload)
    }

    fn feed(&mut self, mut data: &[u8]) -> io::Result<()> {
        self.adler = adler32_update(self.adler, data);
        while !data.is_empty() {
            let take = (MAX_BLOCK - self.block.len()).min(data.len());
            self.block.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.block.len() == MAX_BLOCK {
                self.flush_block(false, &[])?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        let trailer = self.adler.to_be_bytes();
        self.flush_block(true, &trailer)
    }
}

pub fn write_png<W: Write>(w: &mut W, frame: &Frame) -> io::Result<()> {
    w.write_all(&PNG_SIG)?;

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&frame.width.to_be_bytes());
    ihdr.extend_from_slice(&frame.height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // colour type RGBA
    ihdr.extend_from_slice(&[0, 0, 0]); // compression, filter, interlace
    write_chunk(w, b"IHDR", &ihdr)?;

    let mut idat = IdatWriter { out: w, adler: 1, block: Vec::with_capacity(MAX_BLOCK), first: true };
    let row_bytes = frame.width as usize * 4;
    let mut row = vec![0u8; row_bytes + 1];
    for y in 0..frame.height as usize {
        row[0] = 0; // filter: none
        let src = &frame.pixels[y * row_bytes..(y + 1) * row_bytes];
        for (dst, src_px) in row[1..].chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            dst[0] = src_px[2]; // R
            dst[1] = src_px[1]; // G
            dst[2] = src_px[0]; // B
            dst[3] = 255; // screenshots are opaque
        }
        idat.feed(&row)?;
    }
    idat.finish()?;
    write_chunk(w, b"IEND", &[])
}

#[allow(dead_code)] // used by the Linux clipboard path
pub fn png_to_vec(frame: &Frame) -> Vec<u8> {
    let mut v = Vec::with_capacity(1024 + frame.pixels.len());
    // Writing to a Vec cannot fail in practice.
    let _ = write_png(&mut v, frame);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_known_value() {
        // CRC32("123456789") == 0xCBF43926 (check value for IEEE CRC-32).
        let crc = crc32_update(0xFFFF_FFFF, b"123456789") ^ 0xFFFF_FFFF;
        assert_eq!(crc, 0xCBF4_3926);
    }

    #[test]
    fn adler_known_value() {
        // Adler-32("Wikipedia") == 0x11E60398.
        assert_eq!(adler32_update(1, b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn png_roundtrip_structure() {
        let frame = Frame { width: 2, height: 1, pixels: vec![10, 20, 30, 255, 40, 50, 60, 255] };
        let png = png_to_vec(&frame);
        assert_eq!(&png[0..8], &PNG_SIG);
        // IHDR length/type right after signature.
        assert_eq!(&png[8..12], &13u32.to_be_bytes());
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..20], &2u32.to_be_bytes());
        assert_eq!(&png[20..24], &1u32.to_be_bytes());
        assert_eq!(png[24], 8);
        assert_eq!(png[25], 6);
        // Stored data must contain the RGBA conversion of our BGRA pixels.
        assert!(png.windows(8).any(|w| w == [30, 20, 10, 255, 60, 50, 40, 255]));
        // Ends with an empty IEND chunk.
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        assert_eq!(&png[png.len() - 12..png.len() - 8], &0u32.to_be_bytes());
    }
}
