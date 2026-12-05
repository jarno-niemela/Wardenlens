//! The PNG writer: RGBA, filter type 0 on every row, one `IDAT`, zlib with fixed-Huffman or stored blocks.

use super::Image;
use super::checksum::{adler32, crc32};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// The base of each length symbol 257 to 285 (the table of RFC 1951 section 3.2.5).
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

/// A bit writer: least significant bit first, Huffman codes most significant bit first.
struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            acc: 0,
            n: 0,
        }
    }

    fn push_bit(&mut self, bit: u32) {
        self.acc |= (bit & 1) << self.n;
        self.n = self.n.saturating_add(1);
        if self.n == 8 {
            self.out.push(u8::try_from(self.acc & 0xFF).unwrap_or(0));
            self.acc = 0;
            self.n = 0;
        }
    }

    /// `count` bits of `value`, the least significant first (block headers, extra bits).
    fn bits(&mut self, value: u32, count: u32) {
        for i in 0..count {
            self.push_bit(value >> i);
        }
    }

    /// A Huffman code of `count` bits, the most significant first.
    fn code(&mut self, code: u32, count: u32) {
        for i in (0..count).rev() {
            self.push_bit(code >> i);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(u8::try_from(self.acc & 0xFF).unwrap_or(0));
        }
        self.out
    }
}

/// The fixed code of literal/length symbol `symbol` (RFC 1951 section 3.2.6).
fn fixed_symbol(w: &mut BitWriter, symbol: u32) {
    match symbol {
        0..=143 => w.code(0x30_u32.saturating_add(symbol), 8),
        144..=255 => w.code(0x190_u32.saturating_add(symbol.saturating_sub(144)), 9),
        256..=279 => w.code(symbol.saturating_sub(256), 7),
        _ => w.code(0xC0_u32.saturating_add(symbol.saturating_sub(280)), 8),
    }
}

/// Deflate with one fixed-Huffman block: literals, and runs of one repeated byte as a match at distance 1.
pub(super) fn deflate_fixed(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.bits(1, 1); // final block
    w.bits(1, 2); // fixed Huffman
    let mut i = 0;
    while let Some(&byte) = data.get(i) {
        // The run of `byte` after this one (a match at distance 1 copies the byte just written).
        let run = data
            .get(i.saturating_add(1)..)
            .unwrap_or(&[])
            .iter()
            .take(258)
            .take_while(|b| **b == byte)
            .count();
        fixed_symbol(&mut w, u32::from(byte));
        i = i.saturating_add(1);
        if run >= 3 {
            let index = LENGTH_BASE
                .iter()
                .rposition(|base| usize::from(*base) <= run)
                .unwrap_or(0);
            let base = usize::from(LENGTH_BASE.get(index).copied().unwrap_or(3));
            fixed_symbol(
                &mut w,
                u32::try_from(index.saturating_add(257)).unwrap_or(257),
            );
            w.bits(
                u32::try_from(run.saturating_sub(base)).unwrap_or(0),
                u32::from(LENGTH_EXTRA.get(index).copied().unwrap_or(0)),
            );
            w.code(0, 5); // distance symbol 0: distance 1
            i = i.saturating_add(run);
        }
    }
    fixed_symbol(&mut w, 256);
    w.finish()
}

/// Deflate as stored blocks of at most 65535 bytes (one empty final block for no data).
pub(super) fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        data.len()
            .saturating_add((data.len() / 65535).saturating_add(1).saturating_mul(5)),
    );
    let mut blocks = data.chunks(65535).peekable();
    if blocks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none()));
        let len = u16::try_from(block.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    out
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[&kind, data]).to_be_bytes());
}

fn png(image: &Image, deflate: fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let stride = usize::try_from(image.width).unwrap_or(0).saturating_mul(4);
    let mut raw = Vec::with_capacity(
        image
            .rgba
            .len()
            .saturating_add(usize::try_from(image.height).unwrap_or(0)),
    );
    for row in image.rgba.chunks_exact(stride.max(1)) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    zlib.extend_from_slice(&deflate(&raw));
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = SIGNATURE.to_vec();
    chunk(&mut out, *b"IHDR", &ihdr);
    chunk(&mut out, *b"IDAT", &zlib);
    chunk(&mut out, *b"IEND", &[]);
    out
}

/// `image` as a PNG with fixed-Huffman deflate (runs of one byte compressed, which is most of a diff image).
pub fn encode(image: &Image) -> Vec<u8> {
    png(image, deflate_fixed)
}

/// `image` as a PNG with stored deflate blocks (no compression).
pub fn encode_stored(image: &Image) -> Vec<u8> {
    png(image, deflate_stored)
}
