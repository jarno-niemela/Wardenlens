//! Unit tests of the PNG codec: checksum vectors, files from an independent writer (every filter, RGB and RGBA,
//! several `IDAT`s, dynamic Huffman) and a real Chrome screenshot, the round trip, tables of every error, the
//! bounds at their boundaries, and a seeded mutation loop.

#![expect(
    clippy::too_many_lines,
    reason = "each table lists every case of its class in one place (TEST-9)"
)]

use std::error::Error as _;

use super::checksum::{adler32, crc32};
use super::encode::deflate_stored;
use super::png_vectors as v;
use super::*;

// ---- helpers ----

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// The pseudo-random bytes the generator script used (five values, so filters see ties and wrap-around).
fn lcg_bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut v = seed;
    (0..n)
        .map(|_| {
            v = (v * 1_103_515_245 + 12345) & 0x7fff_ffff;
            [0, 7, 100, 200, 255][usize::try_from((v >> 16) % 5).unwrap()]
        })
        .collect()
}

fn chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[&kind, data]).to_be_bytes());
    out
}

fn ihdr(
    w: u32,
    h: u32,
    depth: u8,
    colour: u8,
    compression: u8,
    filter: u8,
    interlace: u8,
) -> Vec<u8> {
    let mut d = w.to_be_bytes().to_vec();
    d.extend_from_slice(&h.to_be_bytes());
    d.extend_from_slice(&[depth, colour, compression, filter, interlace]);
    d
}

/// The `FLG` byte that makes `cmf` a header whose check bits are right (nothing else about it is).
fn header_check(cmf: u8) -> u8 {
    u8::try_from((31 - u16::from(cmf) * 256 % 31) % 31).unwrap()
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    z.extend_from_slice(&deflate_stored(raw));
    z.extend_from_slice(&adler32(raw).to_be_bytes());
    z
}

fn assemble(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
    for c in chunks {
        out.extend_from_slice(c);
    }
    out
}

/// Scanlines of an RGBA `w` x `h` picture, each with filter byte `filter` (filter 0 means the bytes are the pixels).
fn raw_rows(w: usize, h: usize, filter: u8) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(filter);
        raw.extend(lcg_bytes(w * 4, 1 + u64::try_from(y).unwrap()));
    }
    raw
}

/// A valid 3 x 2 RGBA PNG with stored deflate.
fn base() -> Vec<u8> {
    from_parts(&ihdr(3, 2, 8, 6, 0, 0, 0), &zlib_stored(&raw_rows(3, 2, 0)))
}

fn from_parts(ihdr: &[u8], zlib: &[u8]) -> Vec<u8> {
    assemble(&[
        chunk(*b"IHDR", ihdr),
        chunk(*b"IDAT", zlib),
        chunk(*b"IEND", &[]),
    ])
}

// ---- checksums ----

#[test]
fn crc32_and_adler32_match_the_published_vectors() {
    assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    assert_eq!(
        crc32(&[b"1234", b"56789"]),
        0xCBF4_3926,
        "parts are one stream"
    );
    assert_eq!(crc32(&[]), 0);
    assert_eq!(crc32(&[&[0xFF; 1000]]), 0xE053_3230);
    assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    assert_eq!(adler32(b""), 1);
    // Long enough to wrap both sums many times.
    assert_eq!(adler32(&vec![0xFF; 100_000]), 0x149A_302C);
    // The IEND chunk's well-known CRC.
    assert_eq!(
        chunk(*b"IEND", &[]),
        [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]
    );
}

// ---- files from an independent writer ----

fn assert_rgba_matches(image: &Image, w: u32, h: u32, expected: &[u8]) {
    assert_eq!((image.width(), image.height()), (w, h));
    assert_eq!(image.rgba(), expected);
}

#[test]
fn every_filter_type_in_rgba_and_in_rgb_decodes_to_the_pixels_the_writer_filtered() {
    let alpha_files = [
        v::RGBA_FILTER_0,
        v::RGBA_FILTER_1,
        v::RGBA_FILTER_2,
        v::RGBA_FILTER_3,
        v::RGBA_FILTER_4,
    ];
    let opaque_files = [
        v::RGB_FILTER_0,
        v::RGB_FILTER_1,
        v::RGB_FILTER_2,
        v::RGB_FILTER_3,
        v::RGB_FILTER_4,
    ];
    let rgba = lcg_bytes(8 * 6 * 4, 99 + 4);
    let rgb = lcg_bytes(8 * 6 * 3, 99 + 3);
    let rgb_as_rgba: Vec<u8> = rgb
        .chunks(3)
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    for (a, b) in alpha_files.iter().zip(opaque_files) {
        assert_rgba_matches(&decode(&unhex(a)).unwrap(), 8, 6, &rgba);
        assert_rgba_matches(&decode(&unhex(b)).unwrap(), 8, 6, &rgb_as_rgba);
    }
}

#[test]
fn the_files_really_use_the_filters_they_are_named_for() {
    // Inflate the IDAT of each vector and read the filter byte of every row: the vectors are what they say.
    for (filter, hex) in [
        v::RGBA_FILTER_0,
        v::RGBA_FILTER_1,
        v::RGBA_FILTER_2,
        v::RGBA_FILTER_3,
        v::RGBA_FILTER_4,
    ]
    .iter()
    .enumerate()
    {
        let bytes = unhex(hex);
        let c = super::decode::read_chunk_for_test(&bytes, 8 + 25);
        let (raw, _) = super::inflate::inflate(&c[2..], 1 << 16).unwrap();
        let stride = 8 * 4 + 1;
        for row in raw.chunks(stride) {
            assert_eq!(usize::from(row[0]), filter);
        }
    }
}

#[test]
fn mixed_filters_over_three_idats_and_a_dynamic_block_decode() {
    let bytes = unhex(v::RGBA_MIXED_3_IDAT);
    assert_eq!(bytes.windows(4).filter(|w| w == b"IDAT").count(), 3);
    let (w, h) = (40_u32, 30_u32);
    let mut expected = Vec::new();
    for y in 0..h {
        for x in 0..w {
            expected.extend_from_slice(&[
                u8::try_from((x * 7 + y * 3) % 256).unwrap(),
                u8::try_from((x * x + y) % 256).unwrap(),
                u8::try_from((x ^ (y * 5)) % 256).unwrap(),
                255,
            ]);
        }
    }
    assert_rgba_matches(&decode(&bytes).unwrap(), w, h, &expected);
}

/// The committed screenshot of a static page of solid blocks (`tests/png_chrome.rs` takes and checks it
/// live): a real Chrome PNG, RGB, two `IDAT`s, dynamic Huffman. The pixel values are the ones the page's
/// stylesheet states, independent of any decoder.
#[test]
fn a_real_chrome_screenshot_decodes_to_the_blocks_the_page_paints() {
    type Block = (&'static str, u32, u32, u32, u32, [u8; 3]);
    const BLOCKS: [Block; 5] = [
        ("red", 0, 0, 100, 50, [0xFF, 0x00, 0x00]),
        ("green", 200, 10, 60, 60, [0x00, 0xFF, 0x00]),
        ("blue", 10, 100, 40, 30, [0x00, 0x00, 0xFF]),
        ("slate", 300, 300, 20, 20, [0x12, 0x34, 0x56]),
        ("pink", 500, 200, 8, 8, [0xFE, 0xDC, 0xBA]),
    ];
    let bytes = include_bytes!("../../tests/fixtures/chrome-blocks.png");
    let idats = bytes.windows(4).filter(|w| *w == b"IDAT").count();
    assert!(
        idats >= 2,
        "the fixture exercises more than one IDAT, it has {idats}"
    );
    let image = decode(bytes).unwrap();
    assert_eq!((image.width(), image.height()), (780, 437));
    for (name, left, top, w, h, [r, g, b]) in BLOCKS {
        let (right, bottom) = (left + w - 1, top + h - 1);
        for (x, y) in [
            (left, top),
            (right, top),
            (left, bottom),
            (right, bottom),
            (left + w / 2, top + h / 2),
        ] {
            assert_eq!(
                image.pixel(x, y),
                Some([r, g, b, 0xFF]),
                "{name} at ({x}, {y})"
            );
        }
        for (x, y) in [
            (right + 1, top),
            (left, bottom + 1),
            (right + 1, bottom + 1),
        ] {
            assert_eq!(
                image.pixel(x, y),
                Some([0xFF; 4]),
                "just outside {name} at ({x}, {y})"
            );
        }
    }
    // Every pixel is white or one of the five colours: nothing else is on the page.
    let mut seen = std::collections::BTreeSet::new();
    for px in image.rgba().chunks(4) {
        seen.insert([px[0], px[1], px[2], px[3]]);
    }
    assert_eq!(seen.len(), 6, "{seen:?}");
    // And the encoder reads it back byte-exactly.
    assert_eq!(decode(&encode(&image)).unwrap(), image);
}

// ---- the encoder ----

fn picture(w: u32, h: u32, seed: u64) -> Image {
    let n = usize::try_from(w).unwrap() * usize::try_from(h).unwrap() * 4;
    Image::new(w, h, lcg_bytes(n, seed)).unwrap()
}

#[test]
fn both_encoders_round_trip_byte_exactly_over_a_table_of_sizes() {
    for (w, h) in [
        (1, 1),
        (1, 9),
        (9, 1),
        (2, 2),
        (7, 5),
        (64, 3),
        (300, 2),
        (130, 130),
    ] {
        let image = picture(w, h, u64::from(w * 31 + h));
        assert_eq!(decode(&encode(&image)).unwrap(), image, "fixed {w}x{h}");
        assert_eq!(
            decode(&encode_stored(&image)).unwrap(),
            image,
            "stored {w}x{h}"
        );
    }
    // A flat picture (a diff image is mostly one colour) round-trips, and the fixed encoder shrinks it.
    let flat = Image::new(200, 100, [9, 9, 9, 9].repeat(200 * 100)).unwrap();
    assert_eq!(decode(&encode(&flat)).unwrap(), flat);
    assert!(encode(&flat).len() * 20 < encode_stored(&flat).len());
}

/// The fixed encoder really uses matches: exact sizes (a run of 3 after the literal, and the 258 limit).
#[test]
fn the_fixed_encoder_matches_runs_from_three_bytes_up_to_258() {
    use super::encode::deflate_fixed;
    // [7; 4]: 3 header bits + literal (8) + match 3 (7 + 5) + end (7) = 30 bits.
    assert_eq!(deflate_fixed(&[7; 4]).len(), 4);
    // [7; 3]: the run after the literal is 2: two more literals: 3 + 24 + 7 = 34 bits.
    assert_eq!(deflate_fixed(&[7; 3]).len(), 5);
    // [7; 260]: literal + one match of 258 (symbol 285: 8 bits, distance 5) + literal + end = 39 bits.
    assert_eq!(deflate_fixed(&[7; 260]).len(), 5);
}

#[test]
fn the_encoded_file_is_signature_ihdr_idat_iend_with_valid_checksums() {
    for bytes in [encode(&picture(5, 4, 1)), encode_stored(&picture(5, 4, 1))] {
        assert_eq!(
            &bytes[..8],
            &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']
        );
        let mut kinds = Vec::new();
        let mut pos = 8;
        while pos < bytes.len() {
            let c = super::decode::read_chunk_for_test(&bytes, pos);
            kinds.push(String::from_utf8(bytes[pos + 4..pos + 8].to_vec()).unwrap());
            pos += 12 + c.len();
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        // IHDR: 5 x 4, depth 8, colour type 6, no interlace.
        assert_eq!(&bytes[16..29], &ihdr(5, 4, 8, 6, 0, 0, 0)[..]);
    }
}

#[test]
fn an_image_is_built_only_from_a_buffer_of_its_size_within_the_limits() {
    assert_eq!(Image::new(0, 1, vec![]), Err(PngError::ZeroDimension));
    assert_eq!(Image::new(1, 0, vec![]), Err(PngError::ZeroDimension));
    assert_eq!(
        Image::new(16385, 1, vec![0; 16385 * 4]),
        Err(PngError::DimensionTooLarge {
            width: 16385,
            height: 1,
            max: 16384
        })
    );
    assert!(matches!(
        Image::new(16384, 16384, vec![]),
        Err(PngError::TooManyPixels { .. })
    ));
    for len in [0, 15, 17, 32] {
        assert_eq!(
            Image::new(2, 2, vec![0; len]),
            Err(PngError::BadImage {
                width: 2,
                height: 2,
                len
            }),
            "len {len}"
        );
    }
    let image = Image::new(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    assert_eq!(image.pixel(0, 0), Some([1, 2, 3, 4]));
    assert_eq!(image.pixel(1, 0), Some([5, 6, 7, 8]));
    assert_eq!(image.pixel(2, 0), None);
    assert_eq!(image.pixel(0, 1), None);
    assert_eq!(image.pixel(u32::MAX, u32::MAX), None);
    assert_eq!(image.rgba().len(), 8);
}

// ---- errors ----

#[test]
fn the_base_picture_decodes() {
    let image = decode(&base()).unwrap();
    assert_eq!((image.width(), image.height()), (3, 2));
    assert_eq!(
        image.rgba(),
        &raw_rows(3, 2, 0)
            .chunks(13)
            .flat_map(|r| r[1..].to_vec())
            .collect::<Vec<_>>()[..]
    );
}

fn flip(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut b = bytes.to_vec();
    b[at] ^= 0x01;
    b
}

#[test]
fn a_table_of_corrupt_files_each_gives_its_own_error() {
    let good = base();
    // Offsets in `base()`: signature 0..8, IHDR chunk 8..33 (data 16..29, crc 29..33), IDAT chunk from 33.
    let idat_len = usize::try_from(u32::from_be_bytes(good[33..37].try_into().unwrap())).unwrap();
    let idat_data = 41..41 + idat_len;
    let idat_crc = idat_data.end..idat_data.end + 4;
    let iend = idat_crc.end;
    assert_eq!(good.len(), iend + 12);

    let mut table: Vec<(String, Vec<u8>, PngError)> = vec![
        ("empty input".into(), vec![], PngError::BadSignature),
        (
            "seven bytes of signature".into(),
            good[..7].to_vec(),
            PngError::BadSignature,
        ),
        (
            "bad signature".into(),
            flip(&good, 1),
            PngError::BadSignature,
        ),
        (
            "signature of a JPEG".into(),
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0],
            PngError::BadSignature,
        ),
        (
            "IHDR CRC".into(),
            flip(&good, 29),
            PngError::BadCrc {
                chunk: *b"IHDR",
                stored: 0,
                computed: 0,
            },
        ),
        (
            "IDAT data".into(),
            flip(&good, idat_data.start + 3),
            PngError::BadCrc {
                chunk: *b"IDAT",
                stored: 0,
                computed: 0,
            },
        ),
        (
            "IDAT CRC".into(),
            flip(&good, idat_crc.start + 3),
            PngError::BadCrc {
                chunk: *b"IDAT",
                stored: 0,
                computed: 0,
            },
        ),
        (
            "IEND CRC".into(),
            flip(&good, good.len() - 1),
            PngError::BadCrc {
                chunk: *b"IEND",
                stored: 0,
                computed: 0,
            },
        ),
        (
            "chunk type changed".into(),
            flip(&good, 36 + 4),
            PngError::BadCrc {
                chunk: *b"IDAU",
                stored: 0,
                computed: 0,
            },
        ),
        (
            "trailing byte".into(),
            [good.clone(), vec![0]].concat(),
            PngError::TrailingData {
                offset: good.len(),
                len: 1,
            },
        ),
        (
            "a chunk after IEND".into(),
            [good.clone(), chunk(*b"tEXt", b"x")].concat(),
            PngError::TrailingData {
                offset: good.len(),
                len: 13,
            },
        ),
        (
            "chunk type with a digit".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"ID4T", &[]),
            ]),
            PngError::BadChunkType { chunk: *b"ID4T" },
        ),
        (
            "IDAT first".into(),
            assemble(&[chunk(*b"IDAT", &[0]), chunk(*b"IEND", &[])]),
            PngError::FirstChunkNotIhdr { chunk: *b"IDAT" },
        ),
        (
            "IEND first".into(),
            assemble(&[chunk(*b"IEND", &[])]),
            PngError::FirstChunkNotIhdr { chunk: *b"IEND" },
        ),
        (
            "IHDR of 12 bytes".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)[..12]),
                chunk(*b"IEND", &[]),
            ]),
            PngError::BadIhdrLength(12),
        ),
        (
            "IHDR of 14 bytes".into(),
            assemble(&[
                chunk(*b"IHDR", &[ihdr(3, 2, 8, 6, 0, 0, 0), vec![0]].concat()),
                chunk(*b"IEND", &[]),
            ]),
            PngError::BadIhdrLength(14),
        ),
        (
            "two IHDRs".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
            ]),
            PngError::DuplicateIhdr,
        ),
        (
            "no IDAT".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"IEND", &[]),
            ]),
            PngError::NoIdat,
        ),
        (
            "IEND with data".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"IDAT", &[1]),
                chunk(*b"IEND", &[0]),
            ]),
            PngError::BadIendLength(1),
        ),
        (
            "IDATs split by another chunk".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"IDAT", &[1]),
                chunk(*b"tEXt", b"k\0v"),
                chunk(*b"IDAT", &[2]),
                chunk(*b"IEND", &[]),
            ]),
            PngError::IdatNotContiguous,
        ),
        (
            "an unknown critical chunk".into(),
            assemble(&[
                chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
                chunk(*b"XYZW", &[]),
                chunk(*b"IEND", &[]),
            ]),
            PngError::UnknownCriticalChunk { chunk: *b"XYZW" },
        ),
    ];
    // The file cut at every length is `Truncated` at the end of what is there (or a signature error before 8 bytes).
    for cut in 8..good.len() {
        table.push((
            format!("cut at {cut}"),
            good[..cut].to_vec(),
            if cut == iend + 12 {
                unreachable!()
            } else {
                PngError::Truncated { offset: cut }
            },
        ));
    }
    for (name, bytes, expected) in table {
        let got = decode(&bytes).unwrap_err();
        match (&got, &expected) {
            // The CRC values are not part of the table; the chunk is.
            (
                PngError::BadCrc {
                    chunk: a,
                    stored,
                    computed,
                },
                PngError::BadCrc { chunk: b, .. },
            ) => {
                assert_eq!(a, b, "{name}");
                assert_ne!(stored, computed, "{name}");
            }
            _ => assert_eq!(got, expected, "{name}"),
        }
    }
}

#[test]
fn ancillary_chunks_are_skipped_but_their_crc_is_checked_and_private_ones_too() {
    let png = |extra: Vec<u8>| {
        let idat = zlib_stored(&raw_rows(3, 2, 0));
        [
            assemble(&[chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0))]),
            extra,
            chunk(*b"IDAT", &idat),
            chunk(*b"IEND", &[]),
        ]
        .concat()
    };
    let expected = decode(&base()).unwrap();
    for (name, kind) in [
        ("text", *b"tEXt"),
        ("private", *b"prVt"),
        ("palette hint", *b"PLTE"),
        ("gamma", *b"gAMA"),
    ] {
        let c = chunk(kind, &[1, 2, 3]);
        assert_eq!(decode(&png(c.clone())).unwrap(), expected, "{name}");
        let mut bad = c;
        let last = bad.len() - 1;
        bad[last] ^= 0x80;
        assert!(
            matches!(decode(&png(bad)), Err(PngError::BadCrc { .. })),
            "{name} with a bad CRC"
        );
    }
    // After IDAT too.
    let idat = zlib_stored(&raw_rows(3, 2, 0));
    let after = assemble(&[
        chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
        chunk(*b"IDAT", &idat),
        chunk(*b"tEXt", b"after"),
        chunk(*b"IEND", &[]),
    ]);
    assert_eq!(decode(&after).unwrap(), expected);
}

/// TEST-9: every IHDR field, every value class.
#[test]
fn the_ihdr_table_dimensions_and_formats() {
    let zl = zlib_stored(&raw_rows(3, 2, 0));
    let with = |h: Vec<u8>| decode(&from_parts(&h, &zl));
    let table: Vec<(&str, Vec<u8>, PngError)> = vec![
        (
            "width 0",
            ihdr(0, 2, 8, 6, 0, 0, 0),
            PngError::ZeroDimension,
        ),
        (
            "height 0",
            ihdr(3, 0, 8, 6, 0, 0, 0),
            PngError::ZeroDimension,
        ),
        (
            "width over the side limit",
            ihdr(16385, 1, 8, 6, 0, 0, 0),
            PngError::DimensionTooLarge {
                width: 16385,
                height: 1,
                max: 16384,
            },
        ),
        (
            "height over the side limit",
            ihdr(1, 16385, 8, 6, 0, 0, 0),
            PngError::DimensionTooLarge {
                width: 1,
                height: 16385,
                max: 16384,
            },
        ),
        (
            "both 2^32 - 1",
            ihdr(u32::MAX, u32::MAX, 8, 6, 0, 0, 0),
            PngError::DimensionTooLarge {
                width: u32::MAX,
                height: u32::MAX,
                max: 16384,
            },
        ),
        (
            "16384 x 16384 is over the pixel limit",
            ihdr(16384, 16384, 8, 6, 0, 0, 0),
            PngError::TooManyPixels {
                width: 16384,
                height: 16384,
                max: 32 * 1024 * 1024,
            },
        ),
        (
            "one pixel over the pixel limit",
            ihdr(16384, 2049, 8, 6, 0, 0, 0),
            PngError::TooManyPixels {
                width: 16384,
                height: 2049,
                max: 32 * 1024 * 1024,
            },
        ),
        (
            "depth 16",
            ihdr(3, 2, 16, 6, 0, 0, 0),
            PngError::UnsupportedBitDepth(16),
        ),
        (
            "depth 1",
            ihdr(3, 2, 1, 6, 0, 0, 0),
            PngError::UnsupportedBitDepth(1),
        ),
        (
            "depth 0",
            ihdr(3, 2, 0, 6, 0, 0, 0),
            PngError::UnsupportedBitDepth(0),
        ),
        (
            "greyscale",
            ihdr(3, 2, 8, 0, 0, 0, 0),
            PngError::UnsupportedColourType(0),
        ),
        (
            "palette",
            ihdr(3, 2, 8, 3, 0, 0, 0),
            PngError::UnsupportedColourType(3),
        ),
        (
            "grey + alpha",
            ihdr(3, 2, 8, 4, 0, 0, 0),
            PngError::UnsupportedColourType(4),
        ),
        (
            "colour type 7",
            ihdr(3, 2, 8, 7, 0, 0, 0),
            PngError::UnsupportedColourType(7),
        ),
        (
            "compression 1",
            ihdr(3, 2, 8, 6, 1, 0, 0),
            PngError::UnsupportedCompression(1),
        ),
        (
            "filter method 1",
            ihdr(3, 2, 8, 6, 0, 1, 0),
            PngError::UnsupportedFilterMethod(1),
        ),
        (
            "Adam7",
            ihdr(3, 2, 8, 6, 0, 0, 1),
            PngError::UnsupportedInterlace(1),
        ),
        (
            "interlace 2",
            ihdr(3, 2, 8, 6, 0, 0, 2),
            PngError::UnsupportedInterlace(2),
        ),
    ];
    for (name, h, expected) in table {
        assert_eq!(with(h).unwrap_err(), expected, "{name}");
    }
    // The pixel limit is exact: 16384 x 2048 is exactly 32 Mpx and passes the header (the data is then wrong).
    let at_limit = with(ihdr(16384, 2048, 8, 6, 0, 0, 0)).unwrap_err();
    assert!(
        !matches!(
            at_limit,
            PngError::TooManyPixels { .. } | PngError::DimensionTooLarge { .. }
        ),
        "{at_limit:?}"
    );
    // RGB is accepted: 3 x 2 RGB wants 20 bytes, and the 26 of RGBA data are over that bound.
    assert_eq!(
        with(ihdr(3, 2, 8, 2, 0, 0, 0)).unwrap_err(),
        PngError::Inflate(InflateError::OutputTooLarge { limit: 20 })
    );
}

/// The IHDR limits are the ones in `Limits`, each exact at its boundary, on a real picture.
#[test]
fn the_limits_are_exact_at_their_boundaries() {
    let bytes = unhex(v::RGBA_FILTER_0); // 8 x 6
    let lim = |d, p, c| Limits {
        max_dimension: d,
        max_pixels: p,
        max_chunk: c,
    };
    let c = 1 << 20;
    assert!(decode_with(&bytes, &lim(8, 48, c)).is_ok());
    assert_eq!(
        decode_with(&bytes, &lim(7, 48, c)).unwrap_err(),
        PngError::DimensionTooLarge {
            width: 8,
            height: 6,
            max: 7
        }
    );
    assert_eq!(
        decode_with(&bytes, &lim(8, 47, c)).unwrap_err(),
        PngError::TooManyPixels {
            width: 8,
            height: 6,
            max: 47
        }
    );
    // Height is bounded by the side limit too.
    assert_eq!(
        decode_with(&bytes, &lim(5, 1 << 40, c)).unwrap_err(),
        PngError::DimensionTooLarge {
            width: 8,
            height: 6,
            max: 5
        }
    );
    let wide = decode_with(&bytes, &lim(8, 1 << 40, c)).unwrap();
    assert_eq!(wide.width(), 8);
    // The chunk limit: the longest chunk of the file is the IDAT.
    let idat_len = u32::from_be_bytes(bytes[33..37].try_into().unwrap());
    assert!(decode_with(&bytes, &lim(8, 48, idat_len)).is_ok());
    assert_eq!(
        decode_with(&bytes, &lim(8, 48, idat_len - 1)).unwrap_err(),
        PngError::ChunkTooLong {
            chunk: *b"IDAT",
            len: idat_len,
            max: idat_len - 1
        }
    );
}

#[test]
fn a_chunk_length_is_checked_against_the_limit_before_its_data() {
    // Default limit: a length of 2^32 - 1 and 2^28 + 1 is refused as too long, not as truncated.
    for len in [u32::MAX, 0x8000_0000, (1 << 28) + 1] {
        let mut b = assemble(&[chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0))]);
        b.extend_from_slice(&len.to_be_bytes());
        b.extend_from_slice(b"IDAT");
        assert_eq!(
            decode(&b).unwrap_err(),
            PngError::ChunkTooLong {
                chunk: *b"IDAT",
                len,
                max: 1 << 28
            },
            "{len:#x}"
        );
    }
    // At the limit the length is accepted, and then the missing data is a truncation.
    let mut b = assemble(&[chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0))]);
    b.extend_from_slice(&(1_u32 << 28).to_be_bytes());
    b.extend_from_slice(b"IDAT");
    assert_eq!(
        decode(&b).unwrap_err(),
        PngError::Truncated { offset: b.len() }
    );
    // A chunk of exactly the limit passes, one byte more does not, with the data all present.
    let lim = |c| Limits {
        max_chunk: c,
        ..Limits::default()
    };
    let b = assemble(&[
        chunk(*b"IHDR", &ihdr(3, 2, 8, 6, 0, 0, 0)),
        chunk(*b"tEXt", &[0; 20]),
        chunk(*b"IEND", &[]),
    ]);
    assert_eq!(decode_with(&b, &lim(20)).unwrap_err(), PngError::NoIdat);
    assert_eq!(
        decode_with(&b, &lim(19)).unwrap_err(),
        PngError::ChunkTooLong {
            chunk: *b"tEXt",
            len: 20,
            max: 19
        }
    );
}

#[test]
fn zlib_header_and_checksum_errors() {
    let raw = raw_rows(3, 2, 0);
    let good = zlib_stored(&raw);
    let adler_at = good.len() - 4;
    let with = |z: &[u8]| decode(&from_parts(&ihdr(3, 2, 8, 6, 0, 0, 0), z));
    let mut table: Vec<(String, Vec<u8>, PngError)> = vec![
        (
            "no bytes".into(),
            vec![],
            PngError::Inflate(InflateError::Truncated),
        ),
        (
            "one byte".into(),
            vec![0x78],
            PngError::Inflate(InflateError::Truncated),
        ),
        (
            "method 7".into(),
            [&[0x77, header_check(0x77)][..], &good[2..]].concat(),
            PngError::BadZlibHeader {
                cmf: 0x77,
                flg: header_check(0x77),
            },
        ),
        (
            "window 64 KiB".into(),
            [&[0x88, header_check(0x88)][..], &good[2..]].concat(),
            PngError::BadZlibHeader {
                cmf: 0x88,
                flg: header_check(0x88),
            },
        ),
        (
            "check bits".into(),
            [&[0x78, 0x00][..], &good[2..]].concat(),
            PngError::BadZlibHeader { cmf: 0x78, flg: 0 },
        ),
        (
            "preset dictionary".into(),
            [&[0x78, 0x20][..], &good[2..]].concat(),
            PngError::ZlibDictionary,
        ),
        (
            "reserved block".into(),
            vec![0x78, 0x01, 0x07],
            PngError::Inflate(InflateError::ReservedBlockType),
        ),
        (
            "no Adler".into(),
            good[..adler_at].to_vec(),
            PngError::MissingAdler,
        ),
        (
            "short Adler".into(),
            good[..adler_at + 3].to_vec(),
            PngError::MissingAdler,
        ),
        (
            "trailing byte".into(),
            [good.clone(), vec![0]].concat(),
            PngError::ZlibTrailing { len: 1 },
        ),
        (
            "trailing bytes".into(),
            [good.clone(), vec![0; 7]].concat(),
            PngError::ZlibTrailing { len: 7 },
        ),
    ];
    // Each of the four Adler bytes, and a byte of the data under a stored block (its CRC is rebuilt around it).
    for i in 0..4 {
        let mut z = good.clone();
        z[adler_at + i] ^= 0x10;
        table.push((
            format!("Adler byte {i}"),
            z,
            PngError::AdlerMismatch {
                stored: 0,
                computed: 0,
            },
        ));
    }
    let mut z = good.clone();
    z[adler_at - 1] ^= 0x01;
    table.push((
        "data byte under a stored block".into(),
        z,
        PngError::AdlerMismatch {
            stored: 0,
            computed: 0,
        },
    ));
    for (name, z, expected) in table {
        let got = with(&z).unwrap_err();
        if let (PngError::AdlerMismatch { stored, computed }, PngError::AdlerMismatch { .. }) =
            (&got, &expected)
        {
            assert_ne!(stored, computed, "{name}");
        } else {
            assert_eq!(got, expected, "{name}");
        }
    }
}

#[test]
fn the_inflated_size_must_be_the_size_the_header_implies() {
    // 3 x 2 RGBA wants 2 * (1 + 12) = 26 bytes.
    let with = |raw: &[u8]| decode(&from_parts(&ihdr(3, 2, 8, 6, 0, 0, 0), &zlib_stored(raw)));
    let rows = raw_rows(3, 2, 0);
    assert!(with(&rows).is_ok());
    assert_eq!(
        with(&rows[..25]).unwrap_err(),
        PngError::WrongDataSize {
            expected: 26,
            actual: 25
        }
    );
    assert_eq!(
        with(&[]).unwrap_err(),
        PngError::WrongDataSize {
            expected: 26,
            actual: 0
        }
    );
    assert_eq!(
        with(&rows[..13]).unwrap_err(),
        PngError::WrongDataSize {
            expected: 26,
            actual: 13
        }
    );
    // One byte too many is refused by the bound, before it is stored.
    let mut long = rows.clone();
    long.push(0);
    assert_eq!(
        with(&long).unwrap_err(),
        PngError::Inflate(InflateError::OutputTooLarge { limit: 26 })
    );
}

#[test]
fn a_zip_bomb_is_refused_at_the_size_the_header_implies() {
    // 100 x 100 RGBA wants 40 100 bytes; the stream is 30 MB of zeros in about 120 KB.
    let bomb = {
        let raw = vec![0_u8; 30_000_000];
        let mut z = vec![0x78, 0x01];
        z.extend_from_slice(&super::encode::deflate_fixed(&raw));
        z.extend_from_slice(&adler32(&raw).to_be_bytes());
        z
    };
    assert!(bomb.len() < 400_000);
    let bytes = from_parts(&ihdr(100, 100, 8, 6, 0, 0, 0), &bomb);
    assert_eq!(
        decode(&bytes).unwrap_err(),
        PngError::Inflate(InflateError::OutputTooLarge { limit: 40_100 })
    );
}

#[test]
fn a_bad_filter_byte_names_its_row() {
    for (row, byte) in [(0_usize, 5_u8), (1, 6), (2, 255), (3, 128)] {
        let mut raw = raw_rows(3, 4, 0);
        raw[row * 13] = byte;
        let bytes = from_parts(&ihdr(3, 4, 8, 6, 0, 0, 0), &zlib_stored(&raw));
        assert_eq!(
            decode(&bytes).unwrap_err(),
            PngError::BadFilter { row, byte }
        );
    }
}

/// The five filter types against values worked by hand (the reference writer's files above cover the
/// rest): row 0 of 4 pixels and row 1 filtered with each type, bytes per pixel 4.
#[test]
fn each_filter_type_against_hand_worked_values() {
    // Row 0: unfiltered 10 20 30 40 | 50 60 70 80. Row 1 filtered bytes are all 1, so the output of row 1 is
    // 1 + predictor.
    let prev = [10_u8, 20, 30, 40, 50, 60, 70, 80];
    // (filter, expected row 1)
    let table: [(u8, [u8; 8]); 5] = [
        (0, [1; 8]),
        // Sub: left is 0 for the first pixel, then the first pixel's (updated) bytes.
        (1, [1, 1, 1, 1, 2, 2, 2, 2]),
        // Up: the row above.
        (2, [11, 21, 31, 41, 51, 61, 71, 81]),
        // Average of left and up, floor: pixel 0: (0 + up)/2; pixel 1: (left + up) / 2.
        (3, [6, 11, 16, 21, 29, 36, 44, 51]),
        // Paeth: pixel 0: a = c = 0 so p = b: the predictor is b (pb = 0). Pixel 1: a = 11, b = 50, c = 10.
        (4, [11, 21, 31, 41, 1 + 50, 1 + 60, 1 + 70, 1 + 80]),
    ];
    for (filter, expected) in table {
        let mut cur = [1_u8; 8];
        super::decode::unfilter_for_test(filter, &mut cur, &prev, 4);
        assert_eq!(cur, expected, "filter {filter}");
    }
    // Paeth tie-breaking (a, b, c order) and wrap-around.
    assert_eq!(super::decode::paeth_for_test(10, 10, 10), 10);
    assert_eq!(super::decode::paeth_for_test(5, 9, 5), 9); // pa = 4, pb = 0 (p = 9): b
    assert_eq!(super::decode::paeth_for_test(9, 5, 5), 9); // p = 9, pa = 0: a
    assert_eq!(super::decode::paeth_for_test(0, 0, 255), 0); // p = -255: pa = 255, pb = 255, pc = 510: a
    // The order of the tie-breaks: a over b over c, each only when it is no further from p.
    assert_eq!(
        super::decode::paeth_for_test(30, 0, 10),
        30,
        "pa == pc < pb: a"
    );
    assert_eq!(
        super::decode::paeth_for_test(0, 30, 10),
        30,
        "pb == pc < pa: b"
    );
    let mut cur = [200_u8];
    super::decode::unfilter_for_test(1, &mut cur, &[0], 1);
    assert_eq!(cur, [200]);
    let mut cur = [200_u8, 100];
    super::decode::unfilter_for_test(1, &mut cur, &[0, 0], 1);
    assert_eq!(cur, [200, 44], "Sub wraps modulo 256");
}

// ---- display and source ----

#[test]
fn every_error_names_its_cause() {
    let k = *b"IDAT";
    let table: Vec<(PngError, &str)> = vec![
        (PngError::BadSignature, "signature"),
        (PngError::Truncated { offset: 7 }, "offset 7"),
        (PngError::BadChunkType { chunk: *b"ID4T" }, "ID4T"),
        (
            PngError::ChunkTooLong {
                chunk: k,
                len: 9,
                max: 8,
            },
            "IDAT chunk declares 9",
        ),
        (
            PngError::BadCrc {
                chunk: k,
                stored: 1,
                computed: 2,
            },
            "0x00000001",
        ),
        (PngError::FirstChunkNotIhdr { chunk: k }, "not IHDR"),
        (PngError::BadIhdrLength(12), "12 bytes"),
        (PngError::DuplicateIhdr, "second IHDR"),
        (PngError::ZeroDimension, "zero"),
        (
            PngError::DimensionTooLarge {
                width: 5,
                height: 6,
                max: 4,
            },
            "5 x 6",
        ),
        (
            PngError::TooManyPixels {
                width: 5,
                height: 6,
                max: 4,
            },
            "4 pixels",
        ),
        (PngError::UnsupportedBitDepth(16), "bit depth 16"),
        (PngError::UnsupportedColourType(3), "colour type 3"),
        (PngError::UnsupportedCompression(1), "compression method 1"),
        (PngError::UnsupportedFilterMethod(1), "filter method 1"),
        (PngError::UnsupportedInterlace(1), "interlace method 1"),
        (PngError::UnknownCriticalChunk { chunk: *b"XYZW" }, "XYZW"),
        (PngError::IdatNotContiguous, "consecutive"),
        (PngError::NoIdat, "no IDAT"),
        (PngError::BadIendLength(3), "3 bytes of data"),
        (
            PngError::TrailingData { offset: 9, len: 2 },
            "2 bytes after IEND, from offset 9",
        ),
        (PngError::BadZlibHeader { cmf: 0x77, flg: 1 }, "0x77"),
        (PngError::ZlibDictionary, "dictionary"),
        (
            PngError::Inflate(InflateError::ReservedBlockType),
            "block type 3",
        ),
        (PngError::MissingAdler, "no Adler-32"),
        (
            PngError::AdlerMismatch {
                stored: 1,
                computed: 2,
            },
            "Adler-32 0x00000001",
        ),
        (PngError::ZlibTrailing { len: 4 }, "4 bytes after the zlib"),
        (
            PngError::WrongDataSize {
                expected: 26,
                actual: 25,
            },
            "inflated 25 bytes",
        ),
        (
            PngError::BadFilter { row: 2, byte: 9 },
            "row 2 has filter byte 9",
        ),
        (
            PngError::BadImage {
                width: 2,
                height: 2,
                len: 3,
            },
            "3 bytes are not a 2 x 2",
        ),
    ];
    for (e, needle) in table {
        assert!(e.to_string().contains(needle), "{e:?} says {e}");
    }
    assert!(
        PngError::Inflate(InflateError::Truncated)
            .source()
            .is_some()
    );
    assert!(PngError::NoIdat.source().is_none());
    let inflate: Vec<(InflateError, &str)> = vec![
        (InflateError::Truncated, "ends inside"),
        (
            InflateError::StoredLengthMismatch { len: 1, nlen: 2 },
            "0x0001",
        ),
        (
            InflateError::TooManyCodes {
                literals: 287,
                distances: 1,
            },
            "287",
        ),
        (InflateError::OverSubscribed, "over-subscribed"),
        (InflateError::Incomplete, "incomplete"),
        (InflateError::InvalidCode, "no Huffman code"),
        (InflateError::InvalidSymbol(30), "symbol 30"),
        (InflateError::NoEndOfBlock, "end-of-block"),
        (InflateError::RepeatWithoutPrevious, "no previous"),
        (InflateError::RepeatOverflow, "past the declared"),
        (
            InflateError::DistanceTooFar {
                distance: 9,
                produced: 3,
            },
            "distance 9",
        ),
        (InflateError::OutputTooLarge { limit: 77 }, "limit of 77"),
    ];
    for (e, needle) in inflate {
        assert!(e.to_string().contains(needle), "{e:?} says {e}");
    }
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
    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }
}

/// Recomputes every chunk's CRC where the chunk is whole, so a mutation reaches the code behind the CRC check.
fn fix_crcs(bytes: &mut [u8]) {
    let mut pos = 8;
    while pos + 12 <= bytes.len() {
        let len = usize::try_from(u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()))
            .unwrap_or(usize::MAX);
        let Some(end) = pos.checked_add(8).and_then(|d| d.checked_add(len)) else {
            return;
        };
        if end + 4 > bytes.len() {
            return;
        }
        let crc = crc32(&[&bytes[pos + 4..pos + 8], &bytes[pos + 8..end]]);
        bytes[end..end + 4].copy_from_slice(&crc.to_be_bytes());
        pos = end + 4;
    }
}

fn mutate(rng: &mut Rng, original: &[u8]) -> Vec<u8> {
    let mut b = original.to_vec();
    for _ in 0..=rng.below(3) {
        if b.is_empty() {
            break;
        }
        let i = rng.below(b.len());
        match rng.below(7) {
            0 => b[i] ^= 1 << rng.below(8),
            1 => b[i] = rng.byte(),
            2 => b.truncate(i),
            3 => b.insert(i, rng.byte()),
            4 => {
                b.remove(i);
            }
            5 => {
                // A hostile chunk length or IHDR size: random bytes over four consecutive bytes.
                for k in i..(i + 4).min(b.len()) {
                    b[k] = rng.byte();
                }
            }
            _ => {
                let j = rng.below(b.len());
                b.swap(i, j);
            }
        }
    }
    if rng.below(4) != 0 {
        fix_crcs(&mut b);
    }
    b
}

#[test]
fn mutated_files_never_panic_and_an_accepted_one_is_a_well_formed_picture() {
    let limits = Limits {
        max_dimension: 64,
        max_pixels: 4096,
        max_chunk: 1 << 16,
    };
    let mut corpus: Vec<Vec<u8>> = [
        v::RGBA_FILTER_0,
        v::RGBA_FILTER_4,
        v::RGB_FILTER_1,
        v::RGB_FILTER_3,
        v::RGBA_MIXED_3_IDAT,
    ]
    .iter()
    .map(|h| unhex(h))
    .collect();
    corpus.push(base());
    corpus.push(encode(&picture(9, 7, 4)));
    corpus.push(encode_stored(&picture(9, 7, 5)));
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut accepted = 0;
    for round in 0..12_000 {
        let original = &corpus[round % corpus.len()];
        let bytes = mutate(&mut rng, original);
        if let Ok(image) = decode_with(&bytes, &limits) {
            accepted += 1;
            assert!(image.width() <= 64 && image.height() <= 64);
            assert_eq!(
                image.rgba().len(),
                usize::try_from(image.width()).unwrap()
                    * usize::try_from(image.height()).unwrap()
                    * 4
            );
        }
    }
    // The loop is not vacuous: unchanged and CRC-fixed no-op mutations (and ancillary damage) still decode.
    assert!(accepted > 0);
    // Pure noise and every prefix of a real file.
    for _ in 0..500 {
        let n = rng.below(200);
        let mut noise: Vec<u8> = (0..n).map(|_| rng.byte()).collect();
        let _ = decode_with(&noise, &limits);
        noise.splice(0..0, [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']);
        let _ = decode_with(&noise, &limits);
    }
    let real = unhex(v::RGBA_MIXED_3_IDAT);
    for cut in 0..real.len() {
        assert!(decode(&real[..cut]).is_err(), "cut at {cut}");
    }
}

#[test]
fn a_mutated_screenshot_never_panics_either() {
    let real = include_bytes!("../../tests/fixtures/chrome-blocks.png");
    let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
    for _ in 0..40 {
        let bytes = mutate(&mut rng, real);
        let _ = decode(&bytes);
    }
}
