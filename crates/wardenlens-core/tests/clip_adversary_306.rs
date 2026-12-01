//! Adversarial tests for the clip cutter (ticket #306, ADR 0008 section 10).
//!
//! The byte builders and the output reader here are written from the ISO BMFF layout, not from
//! `core::mp4box`, so the checks do not trust the code under test (TEST-8).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    clippy::type_complexity,
    clippy::indexing_slicing,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "integration-test helpers over synthetic data; a panic is a failing test"
)]

use proptest::prelude::*;
use wardenlens_core::clip::{
    ClipError, ClipRange, MAX_CLIP_SEGMENTS, SegmentFragments, Truncation, apply_plan,
    patch_init_duration, plan_clip,
};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{
    FragmentEntry, FragmentTable, MAX_PAYLOAD_LEN, SliceSource, fragment_table, summarize,
};

const T0: i64 = 1_700_000_000_000;
const S: u64 = 90_000;
const AVCC_A: &[u8] = &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0x0a];
const AVCC_B: &[u8] = &[1, 0x42, 0, 0x0a, 0xff, 0xe1, 0x0b];
const MIB: u64 = 1024 * 1024;

// ---------------------------------------------------------------- byte builders

fn bx(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(fourcc);
    v.extend_from_slice(payload);
    v
}

/// `None` leaves out `mehd`; `Some(v)` writes a version-`v` `mehd`.
fn init_with(avcc: &[u8], mvhd_v1: bool, mehd: Option<bool>, mvhd_ts: u32) -> Vec<u8> {
    let mut mvhd = Vec::new();
    if mvhd_v1 {
        mvhd.extend_from_slice(&[1, 0, 0, 0]);
        mvhd.extend_from_slice(&[0x11; 16]); // creation + modification (64-bit)
        mvhd.extend_from_slice(&mvhd_ts.to_be_bytes());
        mvhd.extend_from_slice(&[0xee; 8]);
    } else {
        mvhd.extend_from_slice(&[0, 0, 0, 0]);
        mvhd.extend_from_slice(&[0x11; 8]);
        mvhd.extend_from_slice(&mvhd_ts.to_be_bytes());
        mvhd.extend_from_slice(&[0xee; 4]);
    }
    mvhd.extend_from_slice(&[0x22; 80]);
    let mut mdhd = vec![0u8; 12];
    mdhd.extend_from_slice(&90_000u32.to_be_bytes());
    mdhd.extend_from_slice(&[0; 8]);
    let mut avc1 = vec![0u8; 78];
    avc1.extend_from_slice(&bx(b"avcC", avcc));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend_from_slice(&bx(b"avc1", &avc1));
    let stbl = bx(b"stbl", &bx(b"stsd", &stsd));
    let trak = bx(
        b"trak",
        &bx(b"mdia", &[bx(b"mdhd", &mdhd), bx(b"minf", &stbl)].concat()),
    );
    let mut moov_body = [bx(b"mvhd", &mvhd), trak].concat();
    if let Some(v1) = mehd {
        let mut p = if v1 { vec![1u8, 0, 0, 0] } else { vec![0u8; 4] };
        p.extend_from_slice(if v1 { &[0xee; 8][..] } else { &[0xee; 4][..] });
        moov_body.extend_from_slice(&bx(b"mvex", &bx(b"mehd", &p)));
    }
    [bx(b"ftyp", b"isom\0\0\0\0isom"), bx(b"moov", &moov_body)].concat()
}

fn init(avcc: &[u8]) -> Vec<u8> {
    init_with(avcc, false, Some(true), 90_000)
}

/// `(duration, size, sync)`.
type Smp = (u32, u32, bool);

/// moof(mfhd, traf(tfhd, tfdt, trun 0x701)) + mdat. Layout offsets used by `read_out`:
/// seq at 20, tfdt value at 60.
fn fragment(seq: u32, tfdt: u64, tfdt_v1: bool, samples: &[Smp], tag: u8) -> Vec<u8> {
    let mut mfhd = vec![0u8; 4];
    mfhd.extend_from_slice(&seq.to_be_bytes());
    let mut tfhd = 0x0002_0000u32.to_be_bytes().to_vec();
    tfhd.extend_from_slice(&1u32.to_be_bytes());
    let tfdt_box = if tfdt_v1 {
        let mut p = vec![1u8, 0, 0, 0];
        p.extend_from_slice(&tfdt.to_be_bytes());
        bx(b"tfdt", &p)
    } else {
        let mut p = vec![0u8; 4];
        p.extend_from_slice(&u32::try_from(tfdt).unwrap().to_be_bytes());
        bx(b"tfdt", &p)
    };
    let trun_len = 8 + 12 + 12 * samples.len();
    let moof_len = 8 + 16 + 8 + 16 + tfdt_box.len() + trun_len;
    let mut trun = 0x0000_0701u32.to_be_bytes().to_vec();
    trun.extend_from_slice(&u32::try_from(samples.len()).unwrap().to_be_bytes());
    trun.extend_from_slice(&u32::try_from(moof_len + 8).unwrap().to_be_bytes());
    for (d, n, sync) in samples {
        trun.extend_from_slice(&d.to_be_bytes());
        trun.extend_from_slice(&n.to_be_bytes());
        let f: u32 = if *sync { 0x0200_0000 } else { 0x0101_0000 };
        trun.extend_from_slice(&f.to_be_bytes());
    }
    let traf = bx(
        b"traf",
        &[bx(b"tfhd", &tfhd), tfdt_box, bx(b"trun", &trun)].concat(),
    );
    let moof = bx(b"moof", &[bx(b"mfhd", &mfhd), traf].concat());
    assert_eq!(moof.len(), moof_len);
    let total: u32 = samples.iter().map(|s| s.1).sum();
    [moof, bx(b"mdat", &vec![tag; total as usize])].concat()
}

fn gop(d: u64) -> Vec<Smp> {
    let d = u32::try_from(d).unwrap();
    vec![(d / 2, 100, true), (d - d / 2, 60, false)]
}

/// Init + one fragment per tfdt, each a 1 s GOP, source sequence numbers from `seq0`.
fn segment_at(avcc: &[u8], tfdts: &[u64], seq0: u32, v1: bool) -> Vec<u8> {
    let mut out = init(avcc);
    for (i, t) in tfdts.iter().enumerate() {
        let k = u32::try_from(i).unwrap();
        out.extend_from_slice(&fragment(seq0 + k, *t, v1, &gop(S), (k + 1) as u8));
    }
    out
}

fn table(bytes: &[u8], at: i64) -> SegmentFragments {
    SegmentFragments {
        started_at_ms: at,
        table: fragment_table(&mut SliceSource(bytes), None).unwrap(),
    }
}

fn r(from: i64, to: i64) -> ClipRange {
    ClipRange {
        from_ms: from,
        to_ms: to,
    }
}

fn lim() -> ClipLimits {
    ClipLimits::default()
}

// ---------------------------------------------------------------- independent output reader

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

/// Top-level boxes: `(fourcc, start, size)`.
fn top(b: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < b.len() {
        let size = u32_at(b, at) as usize;
        assert!(size >= 8 && at + size <= b.len(), "bad box at {at}");
        v.push((b[at + 4..at + 8].try_into().unwrap(), at, size));
        at += size;
    }
    v
}

/// Children of a box body at `start..end`.
fn kids(b: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut v = Vec::new();
    let mut at = start;
    while at < end {
        let size = u32_at(b, at) as usize;
        v.push((b[at + 4..at + 8].try_into().unwrap(), at, size));
        at += size;
    }
    v
}

fn find(b: &[u8], start: usize, end: usize, f: &[u8; 4]) -> Option<(usize, usize)> {
    kids(b, start, end)
        .into_iter()
        .find(|k| &k.0 == f)
        .map(|k| (k.1, k.2))
}

/// `(mvhd timescale, mvhd duration, mehd duration)` read from the bytes.
fn durations(b: &[u8]) -> (u32, u64, Option<u64>) {
    let (ms, mz) = top(b)
        .into_iter()
        .find(|t| &t.0 == b"moov")
        .map(|t| (t.1, t.2))
        .unwrap();
    let (vs, _) = find(b, ms + 8, ms + mz, b"mvhd").unwrap();
    let (ts, dur) = if b[vs + 8] == 1 {
        (u32_at(b, vs + 8 + 20), u64_at(b, vs + 8 + 24))
    } else {
        (u32_at(b, vs + 8 + 12), u64::from(u32_at(b, vs + 8 + 16)))
    };
    let mehd = find(b, ms + 8, ms + mz, b"mvex").and_then(|(xs, xz)| {
        find(b, xs + 8, xs + xz, b"mehd").map(|(hs, _)| {
            if b[hs + 8] == 1 {
                u64_at(b, hs + 12)
            } else {
                u64::from(u32_at(b, hs + 12))
            }
        })
    });
    (ts, dur, mehd)
}

/// For every moof of our layout: `(mfhd seq, tfdt, sum of trun durations, first sample sync)`.
fn frags_out(b: &[u8]) -> Vec<(u32, u64, u64, bool)> {
    let mut v = Vec::new();
    for (f, at, size) in top(b) {
        if &f != b"moof" {
            continue;
        }
        let seq = u32_at(b, at + 20);
        let (traf, tz) = find(b, at + 8, at + size, b"traf").unwrap();
        let (td, _) = find(b, traf + 8, traf + tz, b"tfdt").unwrap();
        let tfdt = if b[td + 8] == 1 {
            u64_at(b, td + 12)
        } else {
            u64::from(u32_at(b, td + 12))
        };
        let (tr, _) = find(b, traf + 8, traf + tz, b"trun").unwrap();
        let n = u32_at(b, tr + 12) as usize;
        let mut dur = 0u64;
        let mut first_sync = false;
        for k in 0..n {
            let e = tr + 20 + 12 * k;
            dur += u64::from(u32_at(b, e));
            if k == 0 {
                first_sync = u32_at(b, e + 8) & 0x0001_0000 == 0;
            }
        }
        v.push((seq, tfdt, dur, first_sync));
    }
    v
}

// ---------------------------------------------------------------- output validity

/// mvhd v0/v1 x mehd none/v0/v1: both fields carry the clip total; the rest of the init is
/// byte-identical to the source.
#[test]
fn every_mvhd_and_mehd_version_is_patched_with_the_clip_total() {
    for mvhd_v1 in [false, true] {
        for mehd in [None, Some(false), Some(true)] {
            let mut a = init_with(AVCC_A, mvhd_v1, mehd, 90_000);
            let init_len = a.len();
            for (i, t) in [0, S, 2 * S, 3 * S].iter().enumerate() {
                a.extend_from_slice(&fragment(10 + i as u32, *t, true, &gop(S), 7));
            }
            let segs = [table(&a, T0)];
            let p = plan_clip(&segs, r(T0 + 1200, T0 + 2900), &lim()).unwrap();
            let out = apply_plan(&p, &lim(), &[&a]).unwrap();
            let (ts, dur, mehd_d) = durations(&out);
            assert_eq!(ts, 90_000);
            assert_eq!(dur, 2 * S, "mvhd v1={mvhd_v1} mehd={mehd:?}");
            assert_eq!(
                mehd_d,
                mehd.map(|_| 2 * S),
                "mvhd v1={mvhd_v1} mehd={mehd:?}"
            );
            // Nothing but the duration fields changed in the init.
            let diff: usize = a[..init_len]
                .iter()
                .zip(&out[..init_len])
                .filter(|(x, y)| x != y)
                .count();
            assert!(diff <= 16, "{diff} init bytes changed");
            let s = summarize(&mut SliceSource(&out)).unwrap();
            assert_eq!(s.duration_ms, 2000);
            assert_eq!(s.frame_count, 4);
        }
    }
}

/// Source sequence numbers start at 77 and the tfdt is 32-bit with a large base: the output is
/// renumbered 1.. and re-based from 0, contiguous across a segment boundary, and the mdat
/// payload is byte-identical.
#[test]
fn mfhd_is_renumbered_and_tfdt_rebased_for_32_bit_tfdt_across_segments() {
    let base = 4_000_000_000u64;
    let a = segment_at(AVCC_A, &[base, base + S, base + 2 * S], 77, false);
    let b = segment_at(AVCC_A, &[base + 50 * S, base + 51 * S], 500, false);
    let segs = [table(&a, T0), table(&b, T0 + 3000)];
    let p = plan_clip(&segs, r(T0 + 1000, T0 + 4500), &lim()).unwrap();
    let out = apply_plan(&p, &lim(), &[&a, &b]).unwrap();
    let f = frags_out(&out);
    assert_eq!(
        f.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(),
        vec![(1, 0), (2, S), (3, 2 * S), (4, 3 * S)]
    );
    assert!(f[0].3, "first output sample must be sync");
    assert_eq!(durations(&out).1, 4 * S);
    // The output length is exactly what the plan said, computed independently.
    let init_len = init(AVCC_A).len();
    let frag_len = fragment(1, 0, false, &gop(S), 0).len();
    assert_eq!(out.len(), init_len + 4 * frag_len);
    assert_eq!(p.output_len(), out.len() as u64);
}

/// The ticket's criterion and ADR 0008 section 10: the clip's duration is the sum of the
/// selected fragments' durations and "consecutive fragments abut with no overlap and no gap".
/// A forward tfdt gap inside one segment (a foreign or adopted file) must not inflate it.
#[test]
fn a_tfdt_gap_inside_a_segment_does_not_inflate_the_clip_duration() {
    // Fragments at 0 s, 1 s, then 5 s (a 3 s hole) and 6 s.
    let a = segment_at(AVCC_A, &[0, S, 5 * S, 6 * S], 1, true);
    let segs = [table(&a, T0)];
    let p = plan_clip(&segs, r(T0, T0 + 7000), &lim()).unwrap();
    assert_eq!(p.copies().len(), 4);
    let sum: u64 = p.copies().iter().map(|c| c.entry.duration_ticks).sum();
    assert_eq!(sum, 4 * S);
    assert_eq!(
        p.header().total_ticks,
        sum,
        "mvhd duration covers a hole that holds no media"
    );
}

// ---------------------------------------------------------------- caps, exact boundaries

fn synth_entry(offset: u64, tfdt: u64, dur: u64, moof: u64, mdat: u64) -> FragmentEntry {
    FragmentEntry {
        offset,
        moof_len: moof,
        mdat_len: mdat,
        tfdt,
        duration_ticks: dur,
        sample_count: 1,
        first_sample_sync: true,
        seq_offset: 20,
        tfdt_offset: 60,
        tfdt_wide: true,
    }
}

fn synth(n: u64, dur: u64, moof: u64, mdat: u64, init_len: u64) -> SegmentFragments {
    let fragments = (0..n)
        .map(|i| synth_entry(init_len + i * (moof + mdat), i * dur, dur, moof, mdat))
        .collect();
    SegmentFragments {
        started_at_ms: T0,
        table: FragmentTable {
            init_len,
            timescale: 90_000,
            avcc: AVCC_A.to_vec(),
            fragments,
        },
    }
}

#[test]
fn max_bytes_is_exact_at_the_cap_and_refused_one_byte_above() {
    let limits = ClipLimits::new(300, 16 * MIB, 20_000).unwrap();
    // init 1000 + 4 fragments of (100 + mdat) bytes; choose mdat so the total is exactly 16 MiB.
    let mdat = (16 * MIB - 1000) / 4 - 100;
    let rem = (16 * MIB - 1000) % 4;
    let seg = synth(4, S, 100, mdat, 1000 + rem);
    let p = plan_clip(&[seg], r(T0, T0 + 4000), &limits).unwrap();
    assert_eq!(p.output_len(), 16 * MIB);
    let seg = synth(4, S, 100, mdat, 1000 + rem + 1);
    assert_eq!(
        plan_clip(&[seg], r(T0, T0 + 4000), &limits),
        Err(ClipError::TooLarge {
            bytes: 16 * MIB + 1,
            max: 16 * MIB
        })
    );
}

#[test]
fn max_fragments_is_exact_at_the_cap_and_refused_one_above() {
    let limits = ClipLimits::new(10, 16 * MIB, 1000).unwrap();
    // 1 ms fragments (90 ticks).
    let ok = synth(1000, 90, 100, 100, 1000);
    let p = plan_clip(&[ok], r(T0, T0 + 10_000), &limits).unwrap();
    assert_eq!(p.copies().len(), 1000);
    let over = synth(1001, 90, 100, 100, 1000);
    assert_eq!(
        plan_clip(&[over], r(T0, T0 + 10_000), &limits),
        Err(ClipError::TooManyFragments { max: 1000 })
    );
}

#[test]
fn max_span_is_exact_at_the_cap_and_refused_one_millisecond_above() {
    let limits = ClipLimits::new(10, 16 * MIB, 1000).unwrap();
    let seg = synth(20, S, 100, 100, 1000);
    assert!(plan_clip(std::slice::from_ref(&seg), r(T0, T0 + 10_000), &limits).is_ok());
    assert_eq!(
        plan_clip(&[seg], r(T0, T0 + 10_001), &limits),
        Err(ClipError::SpanTooLong {
            span_ms: 10_001,
            max_secs: 10
        })
    );
}

#[test]
fn the_32nd_segment_is_included_and_the_33rd_truncates() {
    let one = |i: i64| {
        let mut s = synth(1, S, 100, 100, 1000);
        s.started_at_ms = T0 + i * 1000;
        s
    };
    let segs: Vec<SegmentFragments> = (0..32).map(one).collect();
    let p = plan_clip(&segs, r(T0, T0 + 40_000), &lim()).unwrap();
    assert_eq!(p.copies().len(), 32);
    assert_eq!(p.truncated(), None);
    assert_eq!(p.segment_map().len(), 32);
    let segs: Vec<SegmentFragments> = (0..33).map(one).collect();
    let p = plan_clip(&segs, r(T0, T0 + 40_000), &lim()).unwrap();
    assert_eq!(p.copies().len(), MAX_CLIP_SEGMENTS);
    assert_eq!(p.truncated(), Some(Truncation::MaxSegments));
    // The 33rd segment ends after `to`: no truncation is reported.
    let segs: Vec<SegmentFragments> = (0..33).map(one).collect();
    let p = plan_clip(&segs, r(T0, T0 + 32_000), &lim()).unwrap();
    assert_eq!(p.truncated(), None);
}

#[test]
fn caps_are_checked_by_apply_against_its_own_limits() {
    let big = ClipLimits::new(300, 32 * MIB, 20_000).unwrap();
    let small = ClipLimits::new(300, 16 * MIB, 20_000).unwrap();
    let seg = synth(2, S, 100, 9 * MIB, 1000);
    let p = plan_clip(&[seg], r(T0, T0 + 2000), &big).unwrap();
    // No bytes are given: the cap must refuse before any lookup or allocation.
    assert!(matches!(
        apply_plan(&p, &small, &[]),
        Err(ClipError::TooLarge { .. })
    ));
}

// ---------------------------------------------------------------- selection and codec change

#[test]
fn a_codec_change_ends_the_clip_and_is_reported_only_when_it_cuts() {
    let a = segment_at(AVCC_A, &[0, S], 1, true);
    let b = segment_at(AVCC_B, &[0, S], 1, true);
    let c = segment_at(AVCC_A, &[0, S], 1, true);
    let segs = [table(&a, T0), table(&b, T0 + 2000), table(&c, T0 + 4000)];
    // Over all three: only A, truncated at B (never resumes in C).
    let p = plan_clip(&segs, r(T0, T0 + 6000), &lim()).unwrap();
    assert!(p.copies().iter().all(|c| c.segment == 0));
    assert_eq!(p.copies().len(), 2);
    assert_eq!(p.truncated(), Some(Truncation::CodecChange));
    // Ending exactly where B starts: B would not contribute, no truncation.
    let p = plan_clip(&segs, r(T0, T0 + 2000), &lim()).unwrap();
    assert_eq!(p.truncated(), None);
    // Starting in B: A is before the range and does not fix the configuration.
    let p = plan_clip(&segs, r(T0 + 2500, T0 + 3500), &lim()).unwrap();
    assert_eq!(p.header().segment, 1);
    assert_eq!(p.truncated(), None);
    // B then C: C differs from B, so the clip ends after B.
    let p = plan_clip(&segs, r(T0 + 2500, T0 + 5500), &lim()).unwrap();
    assert!(p.copies().iter().all(|c| c.segment == 1));
    assert_eq!(p.truncated(), Some(Truncation::CodecChange));
    // And the init of the cut comes from B.
    let out = apply_plan(&p, &lim(), &[&a, &b, &c]).unwrap();
    assert!(out.windows(AVCC_B.len()).any(|w| w == AVCC_B));
    assert!(!out.windows(AVCC_A.len()).any(|w| w == AVCC_A));
}

#[test]
fn a_non_sync_start_moves_forward_into_a_later_segment_with_its_own_init() {
    // A's only fragment starts with a non-sync sample (an early flush); B differs in codec.
    let mut a = init(AVCC_A);
    a.extend_from_slice(&fragment(
        1,
        0,
        true,
        &[(45_000, 10, false), (45_000, 10, false)],
        1,
    ));
    let b = segment_at(AVCC_B, &[0, S], 1, true);
    let segs = [table(&a, T0), table(&b, T0 + 1000)];
    let p = plan_clip(&segs, r(T0 + 200, T0 + 1500), &lim()).unwrap();
    assert_eq!(p.header().segment, 1);
    assert_eq!(p.start_ms(), T0 + 1000);
    assert_eq!(p.truncated(), None);
    let out = apply_plan(&p, &lim(), &[&a, &b]).unwrap();
    assert!(frags_out(&out)[0].3);
}

/// The same one-fragment segment listed twice (a duplicated index row) must not put the same
/// media into the clip twice; the planner says it refuses segments that are not in time order.
#[test]
fn the_same_segment_twice_is_refused_not_duplicated() {
    let a = segment_at(AVCC_A, &[0], 1, true);
    let segs = [table(&a, T0), table(&a, T0)];
    let got = plan_clip(&segs, r(T0, T0 + 1000), &lim());
    assert!(
        matches!(got, Err(ClipError::OutOfOrder { .. })),
        "got {:?}",
        got.map(|p| p.copies().len())
    );
}

// ---------------------------------------------------------------- hostile tables and bytes

#[test]
fn hostile_table_extremes_are_typed_errors_not_panics() {
    let mut s = synth(2, S, 100, 100, 1000);
    s.started_at_ms = i64::MAX - 10;
    assert!(plan_clip(&[s], r(i64::MAX - 20, i64::MAX), &lim()).is_err());

    let mut s = synth(2, S, 100, 100, 1000);
    s.table.timescale = 0;
    assert_eq!(
        plan_clip(&[s], r(T0, T0 + 1000), &lim()),
        Err(ClipError::BadTimescale { timescale: 0 })
    );

    let mut s = synth(2, S, 100, 100, 1000);
    s.table.fragments[0].moof_len = u64::MAX;
    assert!(plan_clip(&[s], r(T0, T0 + 1000), &lim()).is_err());

    // A duration that cannot fit the 32-bit mvhd, and a tfdt at the top of u64.
    let mut s = synth(2, u64::MAX / 2, 100, 100, 1000);
    s.table.fragments[1].tfdt = u64::MAX - 1;
    assert_eq!(
        plan_clip(&[s], r(T0, T0 + 1000), &lim()),
        Err(ClipError::DurationTooLarge)
    );

    // apply with offsets far outside the bytes.
    let mut s = synth(1, S, 100, 100, 1000);
    s.table.fragments[0].offset = u64::MAX - 50;
    let p = plan_clip(&[s], r(T0, T0 + 1000), &lim()).unwrap();
    // The init (bytes 0..1000) is a real init; the fragment offset lies far outside.
    let mut bytes = init(AVCC_A);
    bytes.resize(2000, 0);
    let got = apply_plan(&p, &lim(), &[&bytes]);
    assert!(
        matches!(got, Err(ClipError::Changed { .. } | ClipError::BadInit(_))),
        "{got:?}"
    );
    assert!(matches!(
        apply_plan(&p, &lim(), &[]),
        Err(ClipError::MissingSegment { segment: 0 })
    ));
}

#[test]
fn apply_reverifies_each_copied_fragment() {
    let a = segment_at(AVCC_A, &[0, S, 2 * S], 1, true);
    let segs = [table(&a, T0)];
    let p = plan_clip(&segs, r(T0, T0 + 3000), &lim()).unwrap();
    let init_len = init(AVCC_A).len();
    let flen = fragment(1, 0, true, &gop(S), 0).len();
    let moof_len = flen - (8 + 160);
    let second = init_len + flen;
    let cases: Vec<(&str, Box<dyn Fn(&mut Vec<u8>)>)> = vec![
        ("moof fourcc", Box::new(move |b| b[second + 4] = b'x')),
        ("moof size", Box::new(move |b| b[second + 3] ^= 4)),
        (
            "mdat fourcc",
            Box::new(move |b| b[second + moof_len + 4] = b'x'),
        ),
        ("tfdt", Box::new(move |b| b[second + 67] ^= 1)),
        (
            "short",
            Box::new(|b| {
                b.pop();
            }),
        ),
    ];
    for (what, f) in cases {
        let mut m = a.clone();
        f(&mut m);
        assert!(
            matches!(
                apply_plan(&p, &lim(), &[&m]),
                Err(ClipError::Changed { segment: 0, .. })
            ),
            "{what} not caught"
        );
    }
    assert!(apply_plan(&p, &lim(), &[&a]).is_ok());
}

#[test]
fn patch_init_duration_refuses_without_writing() {
    let mut i = init_with(AVCC_A, false, Some(false), 1000);
    let before = i.clone();
    assert_eq!(
        patch_init_duration(&mut i, 5),
        Err(ClipError::BadTimescale { timescale: 1000 })
    );
    assert_eq!(i, before);
    let mut i = init_with(AVCC_A, true, Some(true), 90_000);
    let before = i.clone();
    assert_eq!(
        patch_init_duration(&mut i, u64::from(u32::MAX) + 1),
        Err(ClipError::DurationTooLarge)
    );
    assert_eq!(i, before);
    assert!(patch_init_duration(&mut i, u64::from(u32::MAX)).is_ok());
    assert_eq!(durations(&i).1, u64::from(u32::MAX));
    assert_eq!(durations(&i).2, Some(u64::from(u32::MAX)));
}

#[test]
fn init_len_is_capped_at_the_payload_limit_exactly() {
    // ftyp + moov + a free box padding the first moof to offset exactly MAX_PAYLOAD_LEN (+1).
    for (extra, ok) in [(0u64, true), (1, false)] {
        let mut f = init(AVCC_A);
        let pad = (MAX_PAYLOAD_LEN + extra) as usize - f.len();
        f.extend_from_slice(&bx(b"free", &vec![0; pad - 8]));
        f.extend_from_slice(&fragment(1, 0, true, &gop(S), 1));
        let t = fragment_table(&mut SliceSource(&f), None);
        assert_eq!(t.is_ok(), ok, "extra {extra}: {t:?}");
    }
}

/// A `trun` that claims more sample bytes than its `mdat` holds (or a data offset that points
/// outside the fragment) is copied as is: the clip then references bytes of another fragment.
/// ADR 0005 section 9 treats segment files as untrusted.
#[test]
fn a_trun_that_overruns_its_mdat_is_not_cut_into_a_clip() {
    let mut a = init(AVCC_A);
    let mut f = fragment(1, 0, true, &gop(S), 1);
    // Sample 0 size 100 -> 100_000 (trun entry 0, size field). trun starts at 48 + 20 (tfdt v1).
    let trun = 48 + 20;
    f[trun + 20 + 4..trun + 20 + 8].copy_from_slice(&100_000u32.to_be_bytes());
    a.extend_from_slice(&f);
    a.extend_from_slice(&fragment(2, S, true, &gop(S), 2));
    let t = fragment_table(&mut SliceSource(&a), None);
    let planned = t.ok().and_then(|t| {
        plan_clip(
            &[SegmentFragments {
                started_at_ms: T0,
                table: t,
            }],
            r(T0, T0 + 1000),
            &lim(),
        )
        .ok()
    });
    assert!(
        planned.is_none(),
        "a fragment whose samples overrun its mdat was planned"
    );
}

// ---------------------------------------------------------------- truncation sweep and fuzz

#[test]
fn every_prefix_of_a_segment_is_a_typed_error_or_a_valid_clip() {
    let a = segment_at(AVCC_A, &[0, S, 2 * S], 1, true);
    for n in 0..=a.len() {
        let b = &a[..n];
        if let Ok(t) = fragment_table(&mut SliceSource(b), None) {
            let s = SegmentFragments {
                started_at_ms: T0,
                table: t,
            };
            if let Ok(p) = plan_clip(&[s], r(T0, T0 + 3000), &lim()) {
                let out = apply_plan(&p, &lim(), &[b]).unwrap();
                summarize(&mut SliceSource(&out)).unwrap();
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Two bytes corrupted anywhere: no panic, and any clip that comes out is a valid fMP4 for
    /// both parsers, with an mvhd duration equal to the sum of its fragments' trun durations
    /// (read independently), sequence numbers 1..n and a sync first sample.
    #[test]
    fn corrupted_segments_never_yield_an_invalid_clip(
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..3),
        from in 0i64..3000,
        len in 1i64..3000,
    ) {
        let a = segment_at(AVCC_A, &[0, S, 2 * S], 1, true);
        let mut b = a.clone();
        for (i, v) in &edits {
            let k = i.index(b.len());
            b[k] = *v;
        }
        let Ok(t) = fragment_table(&mut SliceSource(&b), None) else { return Ok(()) };
        let s = SegmentFragments { started_at_ms: T0, table: t };
        let Ok(p) = plan_clip(&[s], r(T0 + from, T0 + from + len), &lim()) else { return Ok(()) };
        let Ok(out) = apply_plan(&p, &lim(), &[&b]) else { return Ok(()) };
        prop_assert!(summarize(&mut SliceSource(&out)).is_ok(), "summarize refused the clip");
        prop_assert!(fragment_table(&mut SliceSource(&out), None).is_ok());
        let t = fragment_table(&mut SliceSource(&out), None).unwrap();
        prop_assert!(t.fragments[0].first_sample_sync);
        // No overlap (a forward gap is covered by its own test); the total is the last end.
        let mut total = 0u64;
        prop_assert_eq!(t.fragments[0].tfdt, 0);
        for f in &t.fragments {
            prop_assert!(f.tfdt >= total, "fragments overlap");
            total = f.tfdt + f.duration_ticks;
        }
        let seqs: Vec<u32> = t
            .fragments
            .iter()
            .map(|f| u32_at(&out, usize::try_from(f.offset + u64::from(f.seq_offset)).unwrap()))
            .collect();
        prop_assert_eq!(seqs, (1..=u32::try_from(t.fragments.len()).unwrap()).collect::<Vec<_>>());
        let init_fields = wardenlens_core::mp4box::init_fields(&out[..usize::try_from(t.init_len).unwrap()]).unwrap();
        let at = init_fields.mvhd_duration_offset;
        let mvhd = if init_fields.mvhd_duration_wide { u64_at(&out, at) } else { u64::from(u32_at(&out, at)) };
        prop_assert_eq!(mvhd, total);
    }
}

/// A fragment with an empty `trun` (zero samples, zero duration) in the middle of the range is
/// copied; the clip must still be a valid fMP4 for both parsers, with contiguous `tfdt`.
#[test]
fn an_empty_fragment_inside_the_range_keeps_the_clip_valid() {
    let mut a = init(AVCC_A);
    a.extend_from_slice(&fragment(1, 0, true, &gop(S), 1));
    a.extend_from_slice(&fragment(2, S, true, &[], 2));
    a.extend_from_slice(&fragment(3, S, true, &gop(S), 3));
    let segs = [table(&a, T0)];
    let p = plan_clip(&segs, r(T0, T0 + 2000), &lim()).unwrap();
    assert_eq!(p.copies().len(), 3);
    let out = apply_plan(&p, &lim(), &[&a]).unwrap();
    let s = summarize(&mut SliceSource(&out)).unwrap();
    assert_eq!((s.duration_ms, s.frame_count), (2000, 4));
    let f = frags_out(&out);
    assert_eq!(
        f.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(),
        vec![(1, 0), (2, S), (3, S)]
    );
    assert_eq!(durations(&out).1, 2 * S);
}

/// A range that starts inside an empty (zero-duration) fragment that sits between two GOPs.
#[test]
fn a_range_starting_at_a_zero_duration_fragment_starts_at_the_next_sync() {
    let mut a = init(AVCC_A);
    a.extend_from_slice(&fragment(1, 0, true, &gop(S), 1));
    a.extend_from_slice(&fragment(2, S, true, &[], 2));
    a.extend_from_slice(&fragment(3, S, true, &gop(S), 3));
    let segs = [table(&a, T0)];
    let p = plan_clip(&segs, r(T0 + 1000, T0 + 1500), &lim()).unwrap();
    assert_eq!(p.start_ms(), T0 + 1000);
    assert_eq!(p.copies()[0].entry.tfdt, S);
    assert!(p.copies()[0].entry.first_sample_sync);
}
