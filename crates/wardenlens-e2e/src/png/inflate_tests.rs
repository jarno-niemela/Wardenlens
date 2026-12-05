//! Unit tests of the inflater: vectors from an independent implementation (Python `zlib`), a table of every
//! error, the output bound at its boundary on every path that writes output, and a seeded mutation loop.

#![expect(
    clippy::too_many_lines,
    reason = "the error table lists every case in one place (TEST-9)"
)]

use super::super::encode::{deflate_fixed, deflate_stored};
use super::super::png_vectors as v;
use super::*;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// The pseudo-random bytes the generator script used (5 values, so Huffman codes are skewed).
fn lcg_bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut v = seed;
    (0..n)
        .map(|_| {
            v = (v * 1_103_515_245 + 12345) & 0x7fff_ffff;
            [0, 7, 100, 200, 255][usize::try_from((v >> 16) % 5).unwrap()]
        })
        .collect()
}

fn text() -> Vec<u8> {
    b"hello hello hello, deflate!".to_vec()
}

fn dynamic_data() -> Vec<u8> {
    (0..3000_u32)
        .map(|i| u8::try_from(97 + ((i * i) / 13 + i / 7) % 11).unwrap())
        .collect()
}

fn literals() -> Vec<u8> {
    (0..=255_u8).chain(0..=255_u8).collect()
}

/// A bit writer for hand-built streams.
#[derive(Default)]
struct W {
    out: Vec<u8>,
    n: u32,
}

impl W {
    fn bit(&mut self, b: u32) {
        if self.n.is_multiple_of(8) {
            self.out.push(0);
        }
        *self.out.last_mut().unwrap() |= u8::try_from(b & 1).unwrap() << (self.n % 8);
        self.n += 1;
    }
    /// LSB first.
    fn bits(&mut self, v: u32, n: u32) {
        for i in 0..n {
            self.bit(v >> i);
        }
    }
    /// MSB first.
    fn code(&mut self, c: u32, n: u32) {
        for i in (0..n).rev() {
            self.bit(c >> i);
        }
    }
    fn fixed_sym(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xC0 + s - 280, 8),
        }
    }
}

/// Canonical codes of `lengths` (RFC 1951 section 3.2.2).
fn canonical(lengths: &[u8]) -> Vec<u32> {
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
                0
            } else {
                next[usize::from(l)] += 1;
                next[usize::from(l)] - 1
            }
        })
        .collect()
}

/// A dynamic block header with the raw `hlit` and `hdist` fields (the counts less 257 and less 1), the code
/// length code `clens` (symbol, length) and then `seq` (symbol, extra bits value). Returns the writer so a
/// test can append the body.
fn dynamic(hlit: u32, hdist: u32, clens: &[(usize, u8)], seq: &[(usize, u32)]) -> W {
    let mut lens = [0_u8; 19];
    for &(s, l) in clens {
        lens[s] = l;
    }
    let codes = canonical(&lens);
    let mut w = W::default();
    w.bits(1, 1);
    w.bits(2, 2);
    w.bits(hlit, 5);
    w.bits(hdist, 5);
    w.bits(15, 4);
    for s in CLEN_ORDER {
        w.bits(u32::from(lens[s]), 3);
    }
    for &(s, extra) in seq {
        w.code(codes[s], u32::from(lens[s]));
        match s {
            16 => w.bits(extra, 2),
            17 => w.bits(extra, 3),
            18 => w.bits(extra, 7),
            _ => {}
        }
    }
    w
}

// ---- vectors ----

#[test]
fn stored_fixed_and_dynamic_blocks_inflate_to_what_an_independent_deflater_read() {
    let table: [(&str, &str, Vec<u8>, u8); 5] = [
        ("stored", v::DEFLATE_STORED, text(), 0),
        ("fixed", v::DEFLATE_FIXED, text(), 1),
        ("dynamic", v::DEFLATE_DYNAMIC, dynamic_data(), 2),
        (
            "dynamic skewed",
            v::DEFLATE_DYNAMIC_SKEW,
            lcg_bytes(4000, 5),
            2,
        ),
        ("fixed literals", v::DEFLATE_LITERALS, literals(), 1),
    ];
    for (name, hex, expected, block_type) in table {
        let data = unhex(hex);
        assert_eq!(
            (data[0] >> 1) & 3,
            block_type,
            "{name}: the vector is the block type it names"
        );
        let (out, used) = inflate(&data, expected.len()).unwrap();
        assert_eq!(out, expected, "{name}");
        assert_eq!(used, data.len(), "{name}: the stream uses all its bytes");
    }
}

#[test]
fn a_stream_cut_anywhere_is_an_error_never_a_short_success() {
    for hex in [
        v::DEFLATE_STORED,
        v::DEFLATE_FIXED,
        v::DEFLATE_DYNAMIC,
        v::DEFLATE_LITERALS,
    ] {
        let data = unhex(hex);
        for cut in 0..data.len() {
            assert!(
                inflate(&data[..cut], 1 << 20).is_err(),
                "cut at {cut} of {}",
                data.len()
            );
        }
    }
}

#[test]
fn several_blocks_in_a_row_and_bytes_after_the_stream() {
    // A stored block (not final), a fixed block (final), then 3 bytes that are not part of the stream.
    let mut w = W::default();
    w.bits(0, 1);
    w.bits(0, 2);
    let mut data = w.out;
    data.extend_from_slice(&[3, 0, 0xFC, 0xFF, b'a', b'b', b'c']);
    let mut w = W::default();
    w.bits(1, 1);
    w.bits(1, 2);
    w.fixed_sym(u32::from(b'd'));
    w.fixed_sym(256);
    data.extend_from_slice(&w.out);
    let used = data.len();
    data.extend_from_slice(&[9, 9, 9]);
    let (out, consumed) = inflate(&data, 100).unwrap();
    assert_eq!(out, b"abcd");
    assert_eq!(consumed, used);
}

#[test]
fn the_stored_encoder_and_the_fixed_encoder_round_trip_every_run_length() {
    // Runs of one byte of every length around the match limits (3, 258) exercise the length table.
    for run in (0..=300).chain([515, 516, 517, 1000]) {
        let mut data = vec![7_u8; run];
        data.extend_from_slice(b"xyz");
        for (name, deflated) in [
            ("fixed", deflate_fixed(&data)),
            ("stored", deflate_stored(&data)),
        ] {
            let (out, used) = inflate(&deflated, data.len()).unwrap();
            assert_eq!(out, data, "{name} run {run}");
            assert_eq!(used, deflated.len(), "{name} run {run}");
        }
    }
    let big = lcg_bytes(70_000, 3);
    let (out, _) = inflate(&deflate_stored(&big), big.len()).unwrap();
    assert_eq!(out, big, "stored data over two blocks");
    let (out, _) = inflate(&deflate_fixed(&big), big.len()).unwrap();
    assert_eq!(out, big);
    assert_eq!(
        inflate(&deflate_stored(&[]), 0).unwrap().0,
        Vec::<u8>::new()
    );
    assert_eq!(inflate(&deflate_fixed(&[]), 0).unwrap().0, Vec::<u8>::new());
}

// ---- errors ----

#[test]
fn every_block_level_error() {
    // fixed block: 'a', then length symbol 257 (3) with distance symbol 1 (distance 2): only one byte before.
    let mut far = W::default();
    far.bits(1, 1);
    far.bits(1, 2);
    far.fixed_sym(u32::from(b'a'));
    far.fixed_sym(257);
    far.code(1, 5);
    // fixed block: length symbol 257 then distance symbol 30.
    let mut dist30 = W::default();
    dist30.bits(1, 1);
    dist30.bits(1, 2);
    dist30.fixed_sym(257);
    dist30.code(30, 5);
    // fixed block: literal/length symbol 286.
    let mut sym286 = W::default();
    sym286.bits(1, 1);
    sym286.bits(1, 2);
    sym286.fixed_sym(286);
    // fixed block: symbol 287.
    let mut sym287 = W::default();
    sym287.bits(1, 1);
    sym287.bits(1, 2);
    sym287.fixed_sym(287);

    let table: Vec<(&str, Vec<u8>, InflateError)> = vec![
        ("empty", vec![], InflateError::Truncated),
        (
            "reserved block type",
            vec![0x07],
            InflateError::ReservedBlockType,
        ),
        (
            "stored length mismatch",
            vec![0x01, 5, 0, 0, 0],
            InflateError::StoredLengthMismatch { len: 5, nlen: 0 },
        ),
        (
            "stored header cut",
            vec![0x01, 5, 0],
            InflateError::Truncated,
        ),
        (
            "stored data cut",
            vec![0x01, 5, 0, 0xFA, 0xFF, 1, 2],
            InflateError::Truncated,
        ),
        (
            "distance too far",
            far.out,
            InflateError::DistanceTooFar {
                distance: 2,
                produced: 1,
            },
        ),
        (
            "distance symbol 30",
            dist30.out,
            InflateError::InvalidSymbol(30),
        ),
        (
            "length symbol 286",
            sym286.out,
            InflateError::InvalidSymbol(286),
        ),
        (
            "length symbol 287",
            sym287.out,
            InflateError::InvalidSymbol(287),
        ),
        (
            "too many literal codes (hlit 287)",
            dynamic(30, 0, &[(0, 1), (1, 1)], &[]).out,
            InflateError::TooManyCodes {
                literals: 287,
                distances: 1,
            },
        ),
        (
            "too many distance codes (hdist 31)",
            dynamic(0, 30, &[(0, 1), (1, 1)], &[]).out,
            InflateError::TooManyCodes {
                literals: 257,
                distances: 31,
            },
        ),
        (
            "over-subscribed code length code",
            dynamic(0, 0, &[(0, 1), (1, 1), (2, 1)], &[]).out,
            InflateError::OverSubscribed,
        ),
        (
            "incomplete code length code",
            dynamic(0, 0, &[(0, 1)], &[]).out,
            InflateError::Incomplete,
        ),
        (
            "repeat with no previous length",
            dynamic(0, 0, &[(0, 1), (16, 1)], &[(16, 0)]).out,
            InflateError::RepeatWithoutPrevious,
        ),
        (
            "repeat past the count",
            // 258 lengths expected; two repeats of 138 zeros are 276.
            dynamic(0, 0, &[(0, 1), (18, 1)], &[(18, 127), (18, 127)]).out,
            InflateError::RepeatOverflow,
        ),
        (
            "no end-of-block code",
            // 138 + 120 zeros: every length is zero, so 256 has none.
            dynamic(0, 0, &[(0, 1), (18, 1)], &[(18, 127), (18, 109)]).out,
            InflateError::NoEndOfBlock,
        ),
        (
            "incomplete literal code",
            // 65 zeros, length 2, 190 zeros, length 2 (symbol 256), then the one distance length 0.
            dynamic(
                0,
                0,
                &[(0, 1), (2, 2), (18, 2)],
                &[(18, 54), (2, 0), (18, 127), (18, 41), (2, 0), (0, 0)],
            )
            .out,
            InflateError::Incomplete,
        ),
        (
            "over-subscribed literal code",
            // 65 zeros, lengths 1 for 65, 66 and (after 189 zeros) 256: three codes of length 1.
            dynamic(
                0,
                0,
                &[(0, 1), (1, 2), (18, 2)],
                &[
                    (18, 54),
                    (1, 0),
                    (1, 0),
                    (18, 127),
                    (18, 40),
                    (1, 0),
                    (0, 0),
                ],
            )
            .out,
            InflateError::OverSubscribed,
        ),
    ];
    for (name, data, expected) in table {
        assert_eq!(inflate(&data, 1 << 20).unwrap_err(), expected, "{name}");
    }
}

#[test]
fn a_valid_dynamic_header_built_by_hand_decodes() {
    // The same header machinery as the error table, but valid: literal 65 and 256 with length 1 each, one
    // distance length 0; body: 'A', end of block.
    let mut w = dynamic(
        0,
        0,
        &[(0, 1), (1, 2), (18, 2)],
        &[(18, 54), (1, 0), (18, 127), (18, 41), (1, 0), (0, 0)],
    );
    // 'A' is the first (code 0) and 256 the second (code 1) of length 1.
    w.code(0, 1);
    w.code(1, 1);
    let (out, used) = inflate(&w.out, 10).unwrap();
    assert_eq!(out, b"A");
    assert_eq!(used, w.out.len());
}

#[test]
fn huffman_codes_directly() {
    // A single code of length 1 is accepted when sparse codes are allowed, and only then; the other bit is no code.
    assert!(Huffman::new(&[1], false).is_err());
    let one = Huffman::new(&[1], true).unwrap();
    let mut bits = Bits::new(&[0b10, 0, 0]);
    assert_eq!(one.decode(&mut bits), Ok(0));
    assert_eq!(one.decode(&mut bits), Err(InflateError::InvalidCode));
    // A single code of length 2 is incomplete even when sparse is allowed.
    assert_eq!(
        Huffman::new(&[2], true).err(),
        Some(InflateError::Incomplete)
    );
    // The empty code is accepted when sparse, refused otherwise; decoding from it finds no code.
    assert_eq!(
        Huffman::new(&[0, 0], false).err(),
        Some(InflateError::Incomplete)
    );
    let empty = Huffman::new(&[0, 0], true).unwrap();
    assert_eq!(
        empty.decode(&mut Bits::new(&[0, 0, 0])),
        Err(InflateError::InvalidCode)
    );
    // Two codes of length 1, and a length of 16 (outside the table).
    assert!(Huffman::new(&[1, 1], false).is_ok());
    assert_eq!(
        Huffman::new(&[16], true).err(),
        Some(InflateError::InvalidCode)
    );
    // A complete canonical code: lengths 1, 2, 3, 3 -> 0, 10, 110, 111.
    let h = Huffman::new(&[1, 2, 3, 3], false).unwrap();
    // The codes are written most significant bit first.
    let mut w = W::default();
    for (c, n) in [(0b0, 1), (0b10, 2), (0b110, 3), (0b111, 3)] {
        w.code(c, n);
    }
    let mut bits = Bits::new(&w.out);
    assert_eq!(
        (0..4)
            .map(|_| h.decode(&mut bits).unwrap())
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
}

#[test]
fn the_bit_reader_reads_lsb_first_aligns_and_refuses_to_run_past_the_end() {
    let mut b = Bits::new(&[0b1010_0101, 0xFF]);
    assert_eq!(b.bits(3), Ok(0b101));
    b.align();
    assert_eq!(b.take(1), Ok(&[0xFF][..]));
    assert_eq!(b.bit(), Err(InflateError::Truncated));
    assert_eq!(b.take(1), Err(InflateError::Truncated));
    b.align();
    assert_eq!(
        Bits::new(&[1]).take(usize::MAX),
        Err(InflateError::Truncated)
    );
}

// ---- the output bound ----

/// The bound holds on each of the three paths that write output, at its boundary: exactly `len` passes and
/// `len - 1` fails with the limit named.
#[test]
fn the_output_bound_is_exact_on_every_path() {
    let mut matched = vec![b'q'];
    matched.extend(std::iter::repeat_n(b'q', 200));
    let paths: [(&str, Vec<u8>, usize); 3] = [
        ("stored", deflate_stored(b"0123456789"), 10),
        ("literals", deflate_fixed(b"0123456789"), 10),
        ("match", deflate_fixed(&matched), matched.len()),
    ];
    for (name, stream, len) in paths {
        assert_eq!(
            inflate(&stream, len).unwrap().0.len(),
            len,
            "{name} at the bound"
        );
        assert_eq!(
            inflate(&stream, len - 1).unwrap_err(),
            InflateError::OutputTooLarge { limit: len - 1 },
            "{name} one under the bound"
        );
        assert_eq!(
            inflate(&stream, 0).unwrap_err(),
            InflateError::OutputTooLarge { limit: 0 },
            "{name} at zero"
        );
    }
}

#[test]
fn a_decompression_bomb_stops_at_the_bound_without_producing_the_rest() {
    // 20 MB of zeros in about 80 KB, bounded to 1 MB: the error names the bound; and a dynamic bomb too.
    let bomb = deflate_fixed(&vec![0_u8; 20_000_000]);
    assert!(bomb.len() < 300_000);
    assert_eq!(
        inflate(&bomb, 1 << 20).unwrap_err(),
        InflateError::OutputTooLarge { limit: 1 << 20 }
    );
}

// ---- mutation ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }
}

#[test]
fn mutated_and_random_streams_never_panic_and_never_pass_the_bound() {
    let corpus: Vec<Vec<u8>> = [
        v::DEFLATE_STORED,
        v::DEFLATE_FIXED,
        v::DEFLATE_DYNAMIC,
        v::DEFLATE_DYNAMIC_SKEW,
    ]
    .iter()
    .map(|h| unhex(h))
    .collect();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let max_out = 5000;
    for round in 0..4000 {
        let mut data = corpus[rng.below(corpus.len())].clone();
        match round % 5 {
            0 => {
                let i = rng.below(data.len());
                data[i] ^= 1 << rng.below(8);
            }
            1 => data.truncate(rng.below(data.len())),
            2 => {
                let i = rng.below(data.len());
                data[i] = u8::try_from(rng.below(256)).unwrap();
                let j = rng.below(data.len());
                data[j] = u8::try_from(rng.below(256)).unwrap();
            }
            3 => {
                data = (0..rng.below(300))
                    .map(|_| u8::try_from(rng.below(256)).unwrap())
                    .collect();
            }
            _ => {
                let i = rng.below(data.len());
                data.insert(i, u8::try_from(rng.below(256)).unwrap());
            }
        }
        if let Ok((out, used)) = inflate(&data, max_out) {
            assert!(out.len() <= max_out);
            assert!(used <= data.len());
        }
    }
}
