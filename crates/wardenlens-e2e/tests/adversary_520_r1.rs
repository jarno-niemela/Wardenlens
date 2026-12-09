//! Adversary round 1 for #520: hand-built hostile PNG and zlib streams against the in-crate decoder. Every
//! stream is written bit by bit here (RFC 1951 and RFC 2083), and every expected picture comes from the test's
//! own reference unfilter, not from the decoder. The edges: 15-bit codes, a one-symbol distance tree, length
//! 258 at distance 32768, stored blocks at LEN 0 and 65535 with non-zero padding, an `IDAT` per byte, every
//! filter byte value, the final-block bit missing, the dimension caps, and the cost of empty blocks.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::many_single_char_names,
    reason = "helpers outside #[test] fns build test streams; clippy.toml's in-test allowances do not reach them"
)]

#[cfg(feature = "known-failing")]
use std::time::{Duration, Instant};

use wardenlens_e2e::png::{self, InflateError, PngError};

// ---- independent writers and reference ----

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    n: u32,
}

impl Bits {
    fn bit(&mut self, b: u32) {
        if self.n.is_multiple_of(8) {
            self.out.push(0);
        }
        *self.out.last_mut().unwrap() |= ((b & 1) as u8) << (self.n % 8);
        self.n += 1;
    }
    /// LSB first (header fields, extra bits).
    fn bits(&mut self, v: u32, n: u32) {
        for i in 0..n {
            self.bit(v >> i);
        }
    }
    /// MSB first (Huffman codes).
    fn code(&mut self, (c, n): (u32, u8)) {
        for i in (0..u32::from(n)).rev() {
            self.bit(c >> i);
        }
    }
    /// Pads to a byte boundary with `fill` bits.
    fn align_with(&mut self, fill: u32) {
        while !self.n.is_multiple_of(8) {
            self.bit(fill);
        }
    }
    fn bytes(&mut self, b: &[u8]) {
        assert!(self.n.is_multiple_of(8));
        self.out.extend_from_slice(b);
        self.n += 8 * b.len() as u32;
    }
}

/// Canonical (code, length) per symbol (RFC 1951 section 3.2.2).
fn canonical(lengths: &[u8]) -> Vec<(u32, u8)> {
    let mut count = [0_u32; 16];
    for &l in lengths {
        count[usize::from(l)] += 1;
    }
    count[0] = 0;
    let mut next = [0_u32; 16];
    let mut code = 0;
    for len in 1..16 {
        code = (code + count[len - 1]) << 1;
        next[len] = code;
    }
    lengths
        .iter()
        .map(|&l| {
            if l == 0 {
                (0, 0)
            } else {
                next[usize::from(l)] += 1;
                (next[usize::from(l)] - 1, l)
            }
        })
        .collect()
}

fn fixed(w: &mut Bits, s: u32) {
    match s {
        0..=143 => w.code((0x30 + s, 8)),
        144..=255 => w.code((0x190 + s - 144, 9)),
        256..=279 => w.code((s - 256, 7)),
        _ => w.code((0xC0 + s - 280, 8)),
    }
}

const CLEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// A dynamic block header. `clens` gives the code length code (symbol, length); `seq` the code length symbols
/// with their extra-bit values. Returns nothing: it writes into `w`.
fn dynamic_header(
    w: &mut Bits,
    last: bool,
    hlit: u32,
    hdist: u32,
    clens: &[(usize, u8)],
    seq: &[(usize, u32)],
) {
    let mut lens = [0_u8; 19];
    for &(s, l) in clens {
        lens[s] = l;
    }
    let codes = canonical(&lens);
    w.bits(u32::from(last), 1);
    w.bits(2, 2);
    w.bits(hlit, 5);
    w.bits(hdist, 5);
    w.bits(15, 4);
    for s in CLEN_ORDER {
        w.bits(u32::from(lens[s]), 3);
    }
    for &(s, extra) in seq {
        w.code(codes[s]);
        match s {
            16 => w.bits(extra, 2),
            17 => w.bits(extra, 3),
            18 => w.bits(extra, 7),
            _ => {}
        }
    }
}

fn crc32(kind: &[u8], data: &[u8]) -> u32 {
    let mut c = !0_u32;
    for &b in kind.iter().chain(data) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1_u32, 0_u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&kind, data).to_be_bytes());
}

/// A PNG of `width` x `height` (colour type `colour`) whose image data is `idats`, one chunk each.
fn png_of(width: u32, height: u32, colour: u8, idats: &[&[u8]]) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, colour, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &ihdr);
    for d in idats {
        chunk(&mut out, *b"IDAT", d);
    }
    chunk(&mut out, *b"IEND", &[]);
    out
}

/// zlib around a raw deflate `body` whose inflated content is `raw`.
fn zlib(body: &[u8], raw: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    z.extend_from_slice(body);
    z.extend_from_slice(&adler32(raw).to_be_bytes());
    z
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let (pa, pb, pc) = (
        (p - i32::from(a)).abs(),
        (p - i32::from(b)).abs(),
        (p - i32::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// The reference decode of inflated scanlines (RFC 2083 section 6) to RGBA.
fn reference(raw: &[u8], width: usize, bpp: usize) -> Vec<u8> {
    let stride = width * bpp;
    let mut prev = vec![0_u8; stride];
    let mut rgba = Vec::new();
    for line in raw.chunks_exact(stride + 1) {
        let f = line[0];
        let mut cur = line[1..].to_vec();
        for i in 0..stride {
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            let p = match f {
                0 => 0,
                1 => a,
                2 => b,
                3 => u16::midpoint(u16::from(a), u16::from(b)) as u8,
                4 => paeth(a, b, c),
                _ => panic!("reference given filter {f}"),
            };
            cur[i] = cur[i].wrapping_add(p);
        }
        if bpp == 4 {
            rgba.extend_from_slice(&cur);
        } else {
            for px in cur.as_chunks::<3>().0 {
                rgba.extend_from_slice(px);
                rgba.push(0xFF);
            }
        }
        prev = cur;
    }
    rgba
}

fn assert_decodes_to(png_bytes: &[u8], width: u32, height: u32, raw: &[u8], bpp: usize) {
    let image = png::decode(png_bytes).unwrap_or_else(|e| panic!("refused: {e}"));
    assert_eq!((image.width(), image.height()), (width, height));
    assert_eq!(
        image.rgba(),
        reference(raw, width as usize, bpp).as_slice(),
        "pixels differ from the reference unfilter"
    );
}

/// Scanlines of `height` rows of `stride` bytes whose filter bytes are `i % 5` and whose other bytes come from
/// `byte(i)`.
fn scanlines(height: usize, stride: usize, byte: impl Fn(usize) -> u8) -> Vec<u8> {
    (0..height * (stride + 1))
        .map(|i| {
            if i % (stride + 1) == 0 {
                ((i / (stride + 1)) % 5) as u8
            } else {
                byte(i)
            }
        })
        .collect()
}

/// The reference values and checksums agree with published vectors, so the helpers are not wrong together
/// with the decoder.
#[test]
fn the_test_checksums_match_published_vectors() {
    assert_eq!(crc32(b"", b"123456789"), 0xCBF4_3926);
    assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    assert_eq!(paeth(10, 20, 15), 15);
}

// ---- Huffman edges ----

/// A literal tree with codes of every length from 1 to 15 (the RFC maximum), the 15-bit ones used. The code
/// length code is a complete 4/5-bit code; the distance tree is one unused 1-bit code.
#[test]
fn fifteen_bit_literal_codes_decode() {
    let (w, h) = (4_u32, 3_usize);
    let stride = 16;
    // Bytes 0..=14 only (the alphabet), filter bytes 0..=4.
    let raw = scanlines(h, stride, |i| (i % 15) as u8);
    assert!(
        raw.contains(&13) && raw.contains(&14),
        "15-bit codes unused"
    );

    let mut lit = vec![0_u8; 257];
    for (s, slot) in lit.iter_mut().enumerate().take(14) {
        *slot = s as u8 + 1;
    }
    lit[14] = 15;
    lit[256] = 15;
    let codes = canonical(&lit);

    // Code length code: 0..=13 four bits, 14, 15, 17, 18 five bits (14/16 + 4/32 = 1).
    let mut clens: Vec<(usize, u8)> = (0..14).map(|s| (s, 4)).collect();
    clens.extend([(14, 5), (15, 5), (17, 5), (18, 5)]);
    let mut seq: Vec<(usize, u32)> = (0..14).map(|s| (s + 1, 0)).collect();
    seq.push((15, 0)); // symbol 14: length 15
    seq.push((18, 127)); // 138 zeros
    seq.push((18, 92)); // 103 zeros: symbols 15..=255
    seq.push((15, 0)); // 256: length 15
    seq.push((1, 0)); // the one distance code
    let mut b = Bits::default();
    dynamic_header(&mut b, true, 0, 0, &clens, &seq);
    for &byte in &raw {
        b.code(codes[usize::from(byte)]);
    }
    b.code(codes[256]);
    let file = png_of(w, h as u32, 6, &[&zlib(&b.out, &raw)]);
    assert_decodes_to(&file, w, h as u32, &raw, 4);
}

/// The first 32768 bytes stored, then a dynamic block whose distance tree has a single code (symbol 29, one
/// bit) and whose only length is symbol 285: 72 copies of 258 bytes from exactly 32768 back, then literals.
/// The same stream split into one-byte `IDAT`s, with empty `IDAT`s between, decodes the same.
#[test]
fn length_258_at_distance_32768_through_a_one_symbol_distance_tree() {
    let (w, h) = (64_u32, 200_usize);
    let stride = 256;
    let total = h * (stride + 1);
    let pattern = |i: usize| ((i * 7 + i / 11) % 5) as u8;
    let mut raw: Vec<u8> = (0..32768).map(pattern).collect();
    for _ in 0..72 * 258 {
        raw.push(raw[raw.len() - 32768]);
    }
    while raw.len() < total {
        raw.push(pattern(raw.len()));
    }
    // Every byte is 0..=4, so every row start is a valid filter byte.

    let mut b = Bits::default();
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(1); // non-zero padding before LEN must be ignored
    b.bytes(&[0x00, 0x80, 0xFF, 0x7F]);
    b.bytes(&raw[..32768]);

    // Literal/length lengths: 0..=4 -> 2,2,3,3,3; 256 -> 4; 285 -> 4 (1/2 + 3/8 + 2/16 = 1).
    let mut lit = vec![0_u8; 286];
    lit[..5].copy_from_slice(&[2, 2, 3, 3, 3]);
    lit[256] = 4;
    lit[285] = 4;
    let codes = canonical(&lit);
    let clens = [(1, 2), (2, 2), (3, 2), (4, 3), (18, 3)];
    let seq = [
        (2, 0),
        (2, 0),
        (3, 0),
        (3, 0),
        (3, 0),
        (18, 127), // 138 zeros
        (18, 102), // 113 zeros: 5..=255
        (4, 0),    // 256
        (18, 17),  // 28 zeros: 257..=284
        (4, 0),    // 285
        (18, 18),  // 29 zeros: distance symbols 0..=28
        (1, 0),    // distance symbol 29: one bit
    ];
    dynamic_header(&mut b, true, 29, 29, &clens, &seq);
    for _ in 0..72 {
        b.code(codes[285]);
        b.code((0, 1)); // distance symbol 29
        b.bits(8191, 13); // 24577 + 8191 = 32768
    }
    for &byte in &raw[32768 + 72 * 258..] {
        b.code(codes[usize::from(byte)]);
    }
    b.code(codes[256]);
    let z = zlib(&b.out, &raw);

    let one = png_of(w, h as u32, 6, &[&z]);
    assert_decodes_to(&one, w, h as u32, &raw, 4);

    let mut pieces: Vec<&[u8]> = Vec::new();
    for byte in z.chunks(1) {
        pieces.push(byte);
        pieces.push(&[]);
    }
    let split = png_of(w, h as u32, 6, &pieces);
    assert_decodes_to(&split, w, h as u32, &raw, 4);
}

/// Distance 32768 one byte too early is refused, not read from before the output.
#[test]
fn distance_32768_with_32767_bytes_produced_is_refused() {
    let raw = vec![0_u8; 32767];
    let mut b = Bits::default();
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(0);
    b.bytes(&[0xFF, 0x7F, 0x00, 0x80]);
    b.bytes(&raw);
    b.bits(1, 1);
    b.bits(1, 2);
    fixed(&mut b, 285);
    b.code((29, 5));
    b.bits(8191, 13);
    fixed(&mut b, 256);
    let mut full = raw.clone();
    full.extend(std::iter::repeat_n(0, 258));
    // 33025 = 1321 rows of 6 RGBA pixels (stride 24 + 1): sized so only the distance is wrong.
    let file = png_of(6, 1321, 6, &[&zlib(&b.out, &full)]);
    assert_eq!(full.len(), 1321 * 25);
    assert_eq!(
        png::decode(&file),
        Err(PngError::Inflate(InflateError::DistanceTooFar {
            distance: 32768,
            produced: 32767
        }))
    );
}

/// Length symbol 284 with extra bits 31 means 258 (zlib accepts it too).
#[test]
fn length_symbol_284_with_all_extra_bits_set_is_258() {
    // 1 x 52 RGBA rows of 5 bytes: 260 bytes, all zero.
    let raw = vec![0_u8; 260];
    let mut b = Bits::default();
    b.bits(1, 1);
    b.bits(1, 2);
    fixed(&mut b, 0);
    fixed(&mut b, 0);
    fixed(&mut b, 284);
    b.bits(31, 5);
    b.code((0, 5));
    fixed(&mut b, 256);
    let file = png_of(1, 52, 6, &[&zlib(&b.out, &raw)]);
    assert_decodes_to(&file, 1, 52, &raw, 4);
}

/// A literal tree whose only code is the end of block (one bit), and an empty distance tree: zlib accepts
/// both. The block adds nothing to the data of the stored block before it.
#[test]
fn an_end_of_block_only_tree_and_an_empty_distance_tree() {
    let raw = scanlines(2, 6, |i| (i * 13) as u8);
    let mut b = Bits::default();
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(0);
    let len = raw.len() as u16;
    b.bytes(&len.to_le_bytes());
    b.bytes(&(!len).to_le_bytes());
    b.bytes(&raw);
    // 257 literal lengths: 256 zeros then 1; one distance length: 0.
    dynamic_header(
        &mut b,
        true,
        0,
        0,
        &[(0, 1), (1, 2), (18, 2)],
        &[(18, 127), (18, 107), (1, 0), (0, 0)],
    );
    b.bit(0); // end of block
    let file = png_of(2, 2, 2, &[&zlib(&b.out, &raw)]);
    assert_decodes_to(&file, 2, 2, &raw, 3);
}

/// Repeat code 16 may copy the last literal/length length into the distance lengths (one sequence).
#[test]
fn a_repeat_crossing_from_literal_to_distance_lengths_is_valid() {
    let raw = scanlines(1, 3, |_| 0);
    // Literal lengths: 0 -> 1, 256 -> 2, 257 -> 2; distance: 3 codes of 2 bits (copied by 16), plus symbol
    // 3 of 2 bits. 1/2 + 2/4 = 1; 4/4 = 1.
    let clens = [(0, 2), (1, 2), (2, 2), (16, 3), (18, 3)];
    let seq = [
        (1, 0),    // 0: 1
        (18, 127), // 138 zeros
        (18, 106), // 117 zeros: 1..=255
        (2, 0),    // 256
        (2, 0),    // 257
        (16, 1),   // four more 2s: distance 0..=3
    ];
    let mut b = Bits::default();
    dynamic_header(&mut b, true, 1, 3, &clens, &seq);
    let lit_codes = canonical(&{
        let mut l = vec![0_u8; 258];
        l[0] = 1;
        l[256] = 2;
        l[257] = 2;
        l
    });
    b.code(lit_codes[0]);
    b.code(lit_codes[257]); // length 3
    b.code((0, 2)); // distance 1
    b.code(lit_codes[256]);
    let file = png_of(1, 1, 2, &[&zlib(&b.out, &raw)]);
    assert_decodes_to(&file, 1, 1, &raw, 3);
}

// ---- stored blocks ----

/// LEN 0 blocks, LEN 65535 exactly, padding bits set to 1 after a fixed block, and the rest in a final stored
/// block.
#[test]
fn stored_blocks_at_len_0_and_65535_with_set_padding() {
    let (w, h) = (128_u32, 200_usize);
    let stride = 512;
    let raw = scanlines(h, stride, |i| (i * 31 + i / 7) as u8);
    let mut b = Bits::default();
    // A fixed block of the first three bytes.
    b.bits(0, 1);
    b.bits(1, 2);
    for &byte in &raw[..3] {
        fixed(&mut b, u32::from(byte));
    }
    fixed(&mut b, 256);
    // Empty stored block, padding set.
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(1);
    b.bytes(&[0, 0, 0xFF, 0xFF]);
    // 65535 bytes.
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(1);
    b.bytes(&[0xFF, 0xFF, 0, 0]);
    b.bytes(&raw[3..3 + 65535]);
    // Another empty one, then the rest, final.
    b.bits(0, 1);
    b.bits(0, 2);
    b.align_with(0);
    b.bytes(&[0, 0, 0xFF, 0xFF]);
    let rest = &raw[3 + 65535..];
    b.bits(1, 1);
    b.bits(0, 2);
    b.align_with(1);
    let len = rest.len() as u16;
    b.bytes(&len.to_le_bytes());
    b.bytes(&(!len).to_le_bytes());
    b.bytes(rest);
    let file = png_of(w, h as u32, 6, &[&zlib(&b.out, &raw)]);
    assert_decodes_to(&file, w, h as u32, &raw, 4);
}

/// A stored block whose LEN runs one byte past the stream is truncation, never a short success.
#[test]
fn a_stored_len_one_past_the_data_is_an_error() {
    let raw = scanlines(1, 3, |_| 9);
    let mut body = vec![1, 5, 0, !5, 0xFF];
    body.extend_from_slice(&raw[..3]);
    // Adler of the four bytes there are: the stream itself is short.
    let file = png_of(1, 1, 2, &[&zlib(&body, &raw[..3])]);
    assert!(png::decode(&file).is_err());
}

// ---- stream structure ----

/// The data in a non-final block followed directly by the Adler-32: the inflater must not take the
/// checksum for a block, and must not return success.
#[test]
fn a_stream_without_the_final_block_bit_is_refused() {
    let raw = scanlines(2, 3, |i| i as u8);
    for adler_first in [false, true] {
        let mut b = Bits::default();
        b.bits(0, 1);
        b.bits(1, 2);
        for &byte in &raw {
            fixed(&mut b, u32::from(byte));
        }
        fixed(&mut b, 256);
        let mut z = zlib(&b.out, &raw);
        if adler_first {
            // Make the Adler bytes themselves look like an empty final fixed block (bits 1, 01, 0000000).
            let n = z.len();
            z[n - 4] = 0x03;
            z[n - 3] = 0x00;
        }
        let file = png_of(1, 2, 2, &[&z]);
        assert!(png::decode(&file).is_err(), "adler_first={adler_first}");
    }
    // The same block, ended by an empty final block that starts mid-byte and runs into the next IDAT, is fine.
    let mut b = Bits::default();
    b.bits(0, 1);
    b.bits(1, 2);
    for &byte in &raw {
        fixed(&mut b, u32::from(byte));
    }
    fixed(&mut b, 256);
    let cut = 2 + b.out.len() - 1;
    b.bits(1, 1);
    b.bits(1, 2);
    fixed(&mut b, 256);
    let z = zlib(&b.out, &raw);
    let file = png_of(1, 2, 2, &[&z[..cut], &z[cut..]]);
    assert_decodes_to(&file, 1, 2, &raw, 3);
}

/// Each filter byte value on the second row: 0 to 4 decode to the reference, 5 to 255 name row 1 and the
/// byte.
#[test]
fn every_filter_byte_value_on_the_second_row() {
    for f in 0..=255_u8 {
        let mut raw = scanlines(3, 6, |i| (i * 37 + 11) as u8);
        raw[7] = f;
        let mut body = vec![1];
        let len = raw.len() as u16;
        body.extend_from_slice(&len.to_le_bytes());
        body.extend_from_slice(&(!len).to_le_bytes());
        body.extend_from_slice(&raw);
        let file = png_of(2, 3, 2, &[&zlib(&body, &raw)]);
        if f <= 4 {
            assert_decodes_to(&file, 2, 3, &raw, 3);
        } else {
            assert_eq!(
                png::decode(&file),
                Err(PngError::BadFilter { row: 1, byte: f }),
                "filter {f}"
            );
        }
    }
}

/// A code length code and a code length sequence.
type Table<'a> = (&'a [(usize, u8)], &'a [(usize, u32)]);

/// Bad Huffman tables zlib also refuses: an incomplete literal tree, an over-subscribed one, a code length
/// code with one code, a repeat with nothing before it.
#[test]
fn bad_tables_are_refused() {
    let raw = scanlines(1, 3, |_| 0);
    let cases: [Table<'_>; 4] = [
        // Two literal codes of 2 bits: incomplete.
        (
            &[(0, 2), (2, 2), (18, 2), (17, 2)],
            &[(2, 0), (18, 127), (18, 106), (2, 0), (0, 0)],
        ),
        // Three 1-bit codes: over-subscribed.
        (
            &[(0, 2), (1, 2), (18, 2), (17, 2)],
            &[(1, 0), (1, 0), (18, 127), (18, 105), (1, 0), (0, 0)],
        ),
        // A code length code with one 1-bit code.
        (&[(18, 1)], &[(18, 127)]),
        // 16 first.
        (&[(16, 1), (0, 1)], &[(16, 0)]),
    ];
    for (i, (clens, seq)) in cases.iter().enumerate() {
        let mut b = Bits::default();
        dynamic_header(&mut b, true, 0, 0, clens, seq);
        b.bits(0, 16);
        let file = png_of(1, 1, 2, &[&zlib(&b.out, &raw)]);
        assert!(
            matches!(png::decode(&file), Err(PngError::Inflate(_))),
            "case {i}: {:?}",
            png::decode(&file)
        );
    }
}

// ---- dimension caps ----

/// The largest width decodes with real data; one more is refused; the largest picture by pixels is refused
/// by its data size, not allocated; one more row is refused by the pixel cap.
#[test]
fn dimensions_at_and_over_the_caps() {
    let stride = 16384 * 3;
    let raw = scanlines(1, stride, |i| (i % 251) as u8);
    let mut body = Vec::new();
    for (k, part) in raw.chunks(65535).enumerate() {
        body.push(u8::from(k == raw.len() / 65535));
        let len = part.len() as u16;
        body.extend_from_slice(&len.to_le_bytes());
        body.extend_from_slice(&(!len).to_le_bytes());
        body.extend_from_slice(part);
    }
    let z = zlib(&body, &raw);
    assert_decodes_to(&png_of(16384, 1, 2, &[&z]), 16384, 1, &raw, 3);
    assert!(matches!(
        png::decode(&png_of(16385, 1, 2, &[&z])),
        Err(PngError::DimensionTooLarge { .. })
    ));
    assert!(matches!(
        png::decode(&png_of(1, 16385, 2, &[&z])),
        Err(PngError::DimensionTooLarge { .. })
    ));
    let empty = zlib(&[0x03, 0x00], &[]);
    assert!(matches!(
        png::decode(&png_of(16384, 2048, 6, &[&empty])),
        Err(PngError::WrongDataSize { actual: 0, .. })
    ));
    assert!(matches!(
        png::decode(&png_of(16384, 2049, 6, &[&empty])),
        Err(PngError::TooManyPixels { .. })
    ));
}

// ---- cost ----

/// A zlib stream of `size` bytes of empty non-final fixed blocks (10 bits each) and then a final stored block
/// with the 5 bytes of a 1 x 1 RGBA picture.
#[cfg(feature = "known-failing")]
fn empty_block_png(size: usize) -> Vec<u8> {
    let raw = [0_u8; 5];
    let mut b = Bits::default();
    while b.out.len() < size {
        b.bits(0, 1);
        b.bits(1, 2);
        fixed(&mut b, 256);
    }
    b.bits(1, 1);
    b.bits(0, 2);
    b.align_with(0);
    b.bytes(&[5, 0, !5, 0xFF]);
    b.bytes(&raw);
    png_of(1, 1, 6, &[&zlib(&b.out, &raw)])
}

/// Equal-work ratio (TEST-8): 64 KiB of empty fixed blocks (10 bits each) must not cost much more to decode
/// than at least as many bytes of fixed-Huffman literals (8 or 9 bits each): both are a Huffman decode per
/// few bits. A per-block rebuild of the fixed tables (288 + 32 lengths) makes the empty blocks about two
/// orders of magnitude dearer per byte, so a 256 MiB IDAT of them (the chunk cap; IDATs are not capped in
/// number) holds the harness for minutes where zlib takes a fraction of a second.
#[test]
#[cfg(feature = "known-failing")]
#[ignore = "#529: the fixed tables are rebuilt per block; un-ignore with the fix"]
fn empty_fixed_blocks_cost_about_what_the_same_bytes_of_fixed_literals_cost() {
    let bomb = empty_block_png(1 << 16);
    // Pseudo-random pixels: the fixed encoder writes almost only literals.
    let mut v = 0x1234_5678_u32;
    let rgba: Vec<u8> = (0..128 * 128 * 4)
        .map(|_| {
            v = v.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (v >> 16) as u8
        })
        .collect();
    let literals = png::encode(&png::Image::new(128, 128, rgba).unwrap());
    assert!(literals.len() >= bomb.len());
    let time = |bytes: &[u8]| {
        let t = Instant::now();
        assert!(png::decode(bytes).is_ok());
        t.elapsed()
    };
    // Best of three each, to keep scheduler noise out of the ratio.
    let bomb_t = (0..3).map(|_| time(&bomb)).min().unwrap();
    let literal_t = (0..3)
        .map(|_| time(&literals))
        .min()
        .unwrap()
        .max(Duration::from_millis(1));
    let ratio = bomb_t.as_secs_f64() / literal_t.as_secs_f64();
    assert!(
        ratio < 10.0,
        "{} bytes of empty blocks took {bomb_t:?}, {} bytes of literals {literal_t:?} ({ratio:.0}x)",
        bomb.len(),
        literals.len()
    );
}
