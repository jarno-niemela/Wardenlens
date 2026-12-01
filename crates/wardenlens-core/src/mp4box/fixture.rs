//! Synthetic fMP4 builders for the table and clip tests (test code only).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    reason = "test fixtures over synthetic data; a panic is a failing test"
)]

pub(crate) fn mk_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len() + 8).unwrap();
    let mut v = size.to_be_bytes().to_vec();
    v.extend_from_slice(fourcc);
    v.extend_from_slice(payload);
    v
}

/// `ftyp` + `moov` with the given `avcC` payload and `mdhd` / `mvhd` timescales.
pub(crate) fn init(avcc: &[u8], mdhd_ts: u32, mvhd_ts: u32) -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0; 8]);
    mvhd.extend_from_slice(&mvhd_ts.to_be_bytes());
    mvhd.extend_from_slice(&[0xee; 4]); // duration
    mvhd.extend_from_slice(&[0; 80]);
    let mut mdhd = vec![0u8; 4];
    mdhd.extend_from_slice(&[0; 8]);
    mdhd.extend_from_slice(&mdhd_ts.to_be_bytes());
    mdhd.extend_from_slice(&[0; 4]);
    let mut avc1 = vec![0u8; 78];
    avc1.extend_from_slice(&mk_box(b"avcC", avcc));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend_from_slice(&mk_box(b"avc1", &avc1));
    let stbl = mk_box(b"stbl", &mk_box(b"stsd", &stsd));
    let mdia = mk_box(
        b"mdia",
        &[mk_box(b"mdhd", &mdhd), mk_box(b"minf", &stbl)].concat(),
    );
    let mut mehd = vec![1u8, 0, 0, 0];
    mehd.extend_from_slice(&[0xee; 8]);
    let moov = mk_box(
        b"moov",
        &[
            mk_box(b"mvhd", &mvhd),
            mk_box(b"trak", &mdia),
            mk_box(b"mvex", &mk_box(b"mehd", &mehd)),
        ]
        .concat(),
    );
    [mk_box(b"ftyp", b"isom\0\0\0\0isom"), moov].concat()
}

/// `(duration ticks, sample bytes, is sync)`.
pub(crate) type Sample = (u32, u32, bool);

pub(crate) fn tfhd(flags: u32) -> Vec<u8> {
    let mut p = flags.to_be_bytes().to_vec();
    p.extend_from_slice(&1u32.to_be_bytes());
    if flags & 1 != 0 {
        p.extend_from_slice(&[0; 8]);
    }
    mk_box(b"tfhd", &p)
}

pub(crate) fn tfdt(v1: bool, value: u64) -> Vec<u8> {
    if v1 {
        let mut p = vec![1u8, 0, 0, 0];
        p.extend_from_slice(&value.to_be_bytes());
        mk_box(b"tfdt", &p)
    } else {
        let mut p = vec![0u8; 4];
        p.extend_from_slice(&u32::try_from(value).unwrap().to_be_bytes());
        mk_box(b"tfdt", &p)
    }
}

/// The writer's `trun`: flags 0x701 (data offset, duration, size, per-sample flags).
pub(crate) fn trun(samples: &[Sample]) -> Vec<u8> {
    let mut p = 0x0000_0701u32.to_be_bytes().to_vec();
    p.extend_from_slice(&u32::try_from(samples.len()).unwrap().to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes());
    for (d, n, sync) in samples {
        p.extend_from_slice(&d.to_be_bytes());
        p.extend_from_slice(&n.to_be_bytes());
        let flags: u32 = if *sync { 0x0200_0000 } else { 0x0101_0000 };
        p.extend_from_slice(&flags.to_be_bytes());
    }
    mk_box(b"trun", &p)
}

pub(crate) fn mfhd(seq: u32) -> Vec<u8> {
    let mut p = vec![0u8; 4];
    p.extend_from_slice(&seq.to_be_bytes());
    mk_box(b"mfhd", &p)
}

pub(crate) fn moof(seq: u32, traf_children: &[Vec<u8>]) -> Vec<u8> {
    let mut m = mk_box(
        b"moof",
        &[mfhd(seq), mk_box(b"traf", &traf_children.concat())].concat(),
    );
    // Point the first `trun` that has a data offset at the byte after the following mdat header,
    // as the writer does.
    let data_offset = u32::try_from(m.len() + 8).unwrap().to_be_bytes();
    let runs: Vec<usize> = (0..=m.len().saturating_sub(16))
        .filter(|p| &m[*p..*p + 4] == b"trun")
        .collect();
    for p in runs {
        let flags = u32::from_be_bytes(m[p + 4..p + 8].try_into().unwrap());
        if flags & 1 != 0 {
            m[p + 12..p + 16].copy_from_slice(&data_offset);
            break;
        }
    }
    m
}

/// A standard fragment: `moof` (`mfhd`, `traf` with `tfhd`, `tfdt` v1, `trun`) then an `mdat`
/// whose bytes are all `tag`.
pub(crate) fn fragment(seq: u32, base: u64, samples: &[Sample], tag: u8) -> Vec<u8> {
    let total: u32 = samples.iter().map(|s| s.1).sum();
    let m = moof(seq, &[tfhd(0x02_0000), tfdt(true, base), trun(samples)]);
    [m, mk_box(b"mdat", &vec![tag; total as usize])].concat()
}

/// A whole segment: init then one fragment per `(tfdt, samples)` (sequence numbers 1, 2, ...;
/// `mdat` filled with the fragment's 1-based number).
pub(crate) fn segment(avcc: &[u8], frags: &[(u64, Vec<Sample>)]) -> Vec<u8> {
    let mut out = init(avcc, 90_000, 90_000);
    for (i, (base, samples)) in frags.iter().enumerate() {
        let n = u32::try_from(i + 1).unwrap();
        out.extend_from_slice(&fragment(n, *base, samples, u8::try_from(n % 251).unwrap()));
    }
    out
}
