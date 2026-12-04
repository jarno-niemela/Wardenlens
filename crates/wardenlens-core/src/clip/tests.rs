//! Tests for the clip cutter: every acceptance criterion of #306, the selection rules and every
//! `ClipError` variant. Expected numbers are computed by hand in the comments, not read back from
//! the code (TEST-8).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "test code over synthetic data; a panic is a failing test, and short names keep the tables readable"
)]

use super::*;
use crate::live::ClipLimits;
use crate::mp4box::fixture::{self, Sample};
use crate::mp4box::{
    FragmentEntry, FragmentTable, Mp4BoxError, SliceSource, fragment_table, init_fields, summarize,
};

const AVCC_A: &[u8] = &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0xaa];
const AVCC_B: &[u8] = &[1, 0x42, 0, 0x0a, 0xff, 0xe1, 0xbb];
/// One second at 90 kHz.
const S: u64 = 90_000;
/// A segment of four 1 s fragments, each a keyframe fragment of two samples.
const T0: i64 = 1_000_000_000_000;

fn key(d: u32) -> Vec<Sample> {
    vec![(d / 2, 100, true), (d - d / 2, 50, false)]
}

fn seg_bytes(avcc: &[u8], n: u64) -> Vec<u8> {
    let frags: Vec<(u64, Vec<Sample>)> = (0..n)
        .map(|i| (i * S, key(u32::try_from(S).unwrap())))
        .collect();
    fixture::segment(avcc, &frags)
}

fn frag(bytes: &[u8], started_at_ms: i64) -> SegmentFragments {
    SegmentFragments {
        started_at_ms,
        table: fragment_table(&mut SliceSource(bytes), None).unwrap(),
    }
}

fn limits() -> ClipLimits {
    ClipLimits::default()
}

fn range(from: i64, to: i64) -> ClipRange {
    ClipRange {
        from_ms: from,
        to_ms: to,
    }
}

fn plan(segs: &[SegmentFragments], from: i64, to: i64) -> Result<ClipPlan, ClipError> {
    plan_clip(segs, range(from, to), &limits())
}

/// `(segment, source tfdt)` of every copied fragment.
fn picked(p: &ClipPlan) -> Vec<(usize, u64)> {
    p.copies()
        .iter()
        .map(|c| (c.segment, c.entry.tfdt))
        .collect()
}

fn cut(p: &ClipPlan, segs: &[&[u8]]) -> Vec<u8> {
    apply_plan(p, &limits(), segs).unwrap()
}

// --- Acceptance: range inside one segment, spanning two, mid-GOP, ending on a boundary ---

#[test]
fn a_range_inside_one_segment() {
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    // Fragments span [T0, +1s), [+1, +2), [+2, +3), [+3, +4). 1.5 s .. 2.5 s overlaps #1 and #2.
    let p = plan(&segs, T0 + 1500, T0 + 2500).unwrap();
    assert_eq!(picked(&p), vec![(0, S), (0, 2 * S)]);
    assert_eq!(
        p.copies().iter().map(|c| c.new_tfdt).collect::<Vec<_>>(),
        vec![0, S]
    );
    assert_eq!(
        p.copies()
            .iter()
            .map(|c| c.new_mfhd_seq)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!((p.start_ms(), p.end_ms()), (T0 + 1000, T0 + 3000));
    assert_eq!(p.truncated(), None);
    assert_eq!(p.header().total_ticks, 2 * S);
}

#[test]
fn a_range_spanning_two_segments_has_contiguous_rebased_tfdt() {
    let a = seg_bytes(AVCC_A, 4);
    let b = seg_bytes(AVCC_A, 3);
    // B starts 10 s after A's start: a 6 s wall-clock gap that the media time must not show.
    let segs = [frag(&a, T0), frag(&b, T0 + 10_000)];
    // From the third fragment of A (tfdt 2 s) into B's second fragment.
    let p = plan(&segs, T0 + 2500, T0 + 10_000 + 1500).unwrap();
    assert_eq!(picked(&p), vec![(0, 2 * S), (0, 3 * S), (1, 0), (1, S)]);
    // Starts at 0 on the third fragment of A, abuts across the segment boundary.
    assert_eq!(
        p.copies().iter().map(|c| c.new_tfdt).collect::<Vec<_>>(),
        vec![0, S, 2 * S, 3 * S]
    );
    assert_eq!(
        p.copies()
            .iter()
            .map(|c| c.new_mfhd_seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert_eq!(p.header().total_ticks, 4 * S);
    assert_eq!(p.header().segment, 0);
    assert_eq!(
        p.segment_map(),
        &[
            SegmentMapEntry {
                media_offset_ms: 0,
                wall_ms: T0 + 2000
            },
            SegmentMapEntry {
                media_offset_ms: 2000,
                wall_ms: T0 + 10_000
            },
        ]
    );
    assert_eq!((p.start_ms(), p.end_ms()), (T0 + 2000, T0 + 12_000));
}

#[test]
fn a_range_starting_mid_gop_starts_at_the_fragment_keyframe() {
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    // 1 ms before the end of fragment #1: the clip starts at #1's first sample, up to 999 ms early.
    let p = plan(&segs, T0 + 1999, T0 + 2001).unwrap();
    assert_eq!(picked(&p), vec![(0, S), (0, 2 * S)]);
    assert_eq!(p.start_ms(), T0 + 1000);
    assert!(p.start_ms() <= T0 + 1999);
}

#[test]
fn a_range_ending_exactly_on_a_fragment_boundary() {
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    // `to` is exclusive: ending exactly where fragment #1 ends does not include #2.
    let at = plan(&segs, T0 + 1000, T0 + 2000).unwrap();
    assert_eq!(picked(&at), vec![(0, S)]);
    assert_eq!(at.end_ms(), T0 + 2000);
    // One ms past the boundary includes it, one ms before leaves it as it was.
    assert_eq!(
        picked(&plan(&segs, T0 + 1000, T0 + 2001).unwrap()),
        vec![(0, S), (0, 2 * S)]
    );
    assert_eq!(
        picked(&plan(&segs, T0 + 1000, T0 + 1999).unwrap()),
        vec![(0, S)]
    );
    // `from` exactly on a boundary starts at the fragment that begins there, not the one before.
    let from = plan(&segs, T0 + 2000, T0 + 2500).unwrap();
    assert_eq!(picked(&from), vec![(0, 2 * S)]);
    assert_eq!(
        picked(&plan(&segs, T0 + 1999, T0 + 2500).unwrap()),
        vec![(0, S), (0, 2 * S)]
    );
}

// --- Gaps and out-of-range ---

#[test]
fn from_in_a_gap_starts_at_the_next_fragment_and_to_in_a_gap_ends_before_it() {
    let a = seg_bytes(AVCC_A, 2); // [T0, T0+2s)
    let b = seg_bytes(AVCC_A, 2); // [T0+10s, T0+12s)
    let segs = [frag(&a, T0), frag(&b, T0 + 10_000)];
    // from in the gap, to inside B: starts at B's first fragment.
    let p = plan(&segs, T0 + 5000, T0 + 10_500).unwrap();
    assert_eq!(picked(&p), vec![(1, 0)]);
    // from inside A, to in the gap: ends with A's last fragment.
    let p = plan(&segs, T0 + 1500, T0 + 6000).unwrap();
    assert_eq!(picked(&p), vec![(0, S)]);
    // both in the same gap: nothing to cut.
    assert_eq!(
        plan(&segs, T0 + 3000, T0 + 9000),
        Err(ClipError::NoFragments)
    );
    // wholly before or after the recordings.
    assert_eq!(plan(&segs, T0 - 5000, T0 - 1), Err(ClipError::NoFragments));
    assert_eq!(
        plan(&segs, T0 + 12_000, T0 + 13_000),
        Err(ClipError::NoFragments)
    );
    // to exactly at the first fragment's start: half-open, so nothing.
    assert_eq!(plan(&segs, T0 - 5000, T0), Err(ClipError::NoFragments));
    assert!(plan(&segs, T0 - 5000, T0 + 1).is_ok());
}

// --- A start that is not a keyframe moves forward ---

fn mixed_segment() -> Vec<u8> {
    let f = |i: u64, sync: bool| (i * S, vec![(90_000, 100, sync)]);
    // keyframe, non-key, non-key, keyframe
    fixture::segment(AVCC_A, &[f(0, true), f(1, false), f(2, false), f(3, true)])
}

#[test]
fn a_non_sync_start_moves_forward_to_the_next_sync_fragment() {
    let a = mixed_segment();
    let segs = [frag(&a, T0)];
    let p = plan(&segs, T0 + 1500, T0 + 4000).unwrap();
    assert_eq!(picked(&p), vec![(0, 3 * S)]);
    assert_eq!(p.start_ms(), T0 + 3000);
    // From inside the first (sync) fragment, the non-sync ones that follow are kept.
    let p = plan(&segs, T0 + 500, T0 + 4000).unwrap();
    assert_eq!(picked(&p).len(), 4);
}

#[test]
fn a_non_sync_start_moves_forward_into_the_next_segment() {
    let a = mixed_segment();
    let b = seg_bytes(AVCC_A, 2);
    let segs = [frag(&a[..], T0), frag(&b, T0 + 4000)];
    // `from` in A's second fragment; A's third is non-sync too; A's fourth is sync.
    let p = plan(&segs, T0 + 1500, T0 + 5500).unwrap();
    assert_eq!(picked(&p), vec![(0, 3 * S), (1, 0), (1, S)]);
}

#[test]
fn no_sync_fragment_in_the_range_is_no_sync_start() {
    let f = |i: u64| (i * S, vec![(90_000, 100, false)]);
    let a = fixture::segment(AVCC_A, &[f(0), f(1), f(2)]);
    let segs = [frag(&a, T0)];
    assert_eq!(
        plan(&segs, T0 + 100, T0 + 2900),
        Err(ClipError::NoSyncStart)
    );
    // A sync fragment that lies after `to` does not rescue it.
    let a = mixed_segment();
    let segs = [frag(&a, T0)];
    assert_eq!(
        plan(&segs, T0 + 1500, T0 + 2900),
        Err(ClipError::NoSyncStart)
    );
}

// --- Codec change and segment limits ---

#[test]
fn a_segment_with_different_sps_pps_ends_the_clip() {
    let a = seg_bytes(AVCC_A, 2);
    let b = seg_bytes(AVCC_B, 2);
    let segs = [frag(&a, T0), frag(&b, T0 + 2000)];
    let p = plan(&segs, T0, T0 + 4000).unwrap();
    assert_eq!(picked(&p), vec![(0, 0), (0, S)]);
    assert_eq!(p.truncated(), Some(Truncation::CodecChange));
    // A range that ends before the change is not truncated.
    let p = plan(&segs, T0, T0 + 2000).unwrap();
    assert_eq!(p.truncated(), None);
    // A clip that starts in the new codec is a clip of that codec.
    let p = plan(&segs, T0 + 2000, T0 + 4000).unwrap();
    assert_eq!(picked(&p), vec![(1, 0), (1, S)]);
    assert_eq!(p.truncated(), None);
}

#[test]
fn a_segment_with_a_different_timescale_ends_the_clip_and_a_non_90k_start_is_refused() {
    let a = seg_bytes(AVCC_A, 2);
    let b = seg_bytes(AVCC_A, 2);
    let mut sb = frag(&b, T0 + 2000);
    sb.table.timescale = 48_000;
    let segs = [frag(&a, T0), sb.clone()];
    let p = plan(&segs, T0, T0 + 4000).unwrap();
    assert_eq!(p.truncated(), Some(Truncation::CodecChange));
    assert_eq!(picked(&p).len(), 2);
    // A clip that would start in a 48 kHz segment is refused: the init says 90 kHz.
    assert_eq!(
        plan(&[sb], T0 + 2000, T0 + 4000),
        Err(ClipError::BadTimescale { timescale: 48_000 })
    );
}

#[test]
fn at_most_32_segments_contribute() {
    let bytes = seg_bytes(AVCC_A, 1);
    let one = |i: usize| frag(&bytes, T0 + i64::try_from(i).unwrap() * 1000);
    let segs: Vec<SegmentFragments> = (0..33).map(one).collect();
    let p = plan(&segs, T0, T0 + 33_000).unwrap();
    assert_eq!(p.copies().len(), 32);
    assert_eq!(p.segment_map().len(), 32);
    assert_eq!(p.truncated(), Some(Truncation::MaxSegments));
    // 32 segments are not truncated, and a 33rd that the range does not reach changes nothing.
    let p = plan(&segs[..32], T0, T0 + 33_000).unwrap();
    assert_eq!(p.copies().len(), 32);
    assert_eq!(p.truncated(), None);
    let p = plan(&segs, T0, T0 + 32_000).unwrap();
    assert_eq!(p.copies().len(), 32);
    assert_eq!(p.truncated(), None);
    // Segments before the start do not count against the 32.
    let p = plan(&segs, T0 + 1000, T0 + 33_000).unwrap();
    assert_eq!(p.copies().len(), 32);
    assert_eq!(p.truncated(), None);
}

// --- Output: parses, durations, patched init, renumbering ---

#[test]
fn the_output_parses_and_its_duration_is_the_sum_of_the_selected_fragments() {
    let a = seg_bytes(AVCC_A, 4);
    let b = seg_bytes(AVCC_A, 3);
    let segs = [frag(&a, T0), frag(&b, T0 + 10_000)];
    let p = plan(&segs, T0 + 2500, T0 + 11_500).unwrap();
    let out = cut(&p, &[&a, &b]);
    assert_eq!(u64::try_from(out.len()).unwrap(), p.output_len());
    // Fragments: A#2, A#3, B#0, B#1: four fragments of two samples, 1 s each.
    let s = summarize(&mut SliceSource(&out)).unwrap();
    assert_eq!(s.frame_count, 8);
    assert_eq!(s.duration_ms, 4000);
    let t = fragment_table(&mut SliceSource(&out), None).unwrap();
    assert_eq!(
        t.fragments.iter().map(|f| f.tfdt).collect::<Vec<_>>(),
        vec![0, S, 2 * S, 3 * S]
    );
    assert_eq!(
        t.fragments.iter().map(|f| f.duration_ticks).sum::<u64>(),
        4 * S
    );
    assert_eq!(t.avcc, AVCC_A);
    // mfhd 1..4.
    for (i, e) in t.fragments.iter().enumerate() {
        let at = usize::try_from(e.offset + u64::from(e.seq_offset)).unwrap();
        assert_eq!(
            u32::from_be_bytes(out[at..at + 4].try_into().unwrap()),
            u32::try_from(i + 1).unwrap()
        );
    }
    // The init's durations are patched: 4 s at 90 kHz in both fields.
    let f = init_fields(&out[..usize::try_from(t.init_len).unwrap()]).unwrap();
    let mvhd = f.mvhd_duration_offset;
    assert_eq!(
        u32::from_be_bytes(out[mvhd..mvhd + 4].try_into().unwrap()),
        360_000
    );
    let (mehd, wide) = f.mehd_duration.unwrap();
    assert!(wide);
    assert_eq!(
        u64::from_be_bytes(out[mehd..mehd + 8].try_into().unwrap()),
        360_000
    );
}

#[test]
fn the_copied_fragment_bytes_are_the_source_bytes_except_the_two_patched_fields() {
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    let p = plan(&segs, T0 + 1500, T0 + 2500).unwrap();
    let out = cut(&p, &[&a]);
    let init_len = usize::try_from(p.header().init_len).unwrap();
    // The init differs only in the two duration fields.
    let diff: Vec<usize> = (0..init_len).filter(|i| out[*i] != a[*i]).collect();
    assert!(!diff.is_empty() && diff.len() <= 12, "{diff:?}");
    // Each fragment: identical outside the 4-byte seq and 8-byte tfdt.
    let mut at = init_len;
    for c in p.copies() {
        let e = &c.entry;
        let src = usize::try_from(e.offset).unwrap();
        let len = usize::try_from(e.total_len().unwrap()).unwrap();
        let (s, o) = (&a[src..src + len], &out[at..at + len]);
        let seq = usize::try_from(e.seq_offset).unwrap();
        let td = usize::try_from(e.tfdt_offset).unwrap();
        for i in 0..len {
            let patched = (seq..seq + 4).contains(&i) || (td..td + 8).contains(&i);
            assert!(
                patched || s[i] == o[i],
                "byte {i} of a copied fragment changed"
            );
        }
        at += len;
    }
    assert_eq!(at, out.len());
}

#[test]
fn a_version_zero_tfdt_is_rebased_in_place() {
    // A fragment with a 32-bit tfdt, starting at 5 s: it becomes 0.
    let mut bytes = fixture::init(AVCC_A, 90_000, 90_000);
    let m = fixture::moof(
        9,
        &[
            fixture::tfhd(0x02_0000),
            fixture::tfdt(false, 5 * S),
            fixture::trun(&[(90_000, 10, true)]),
        ],
    );
    bytes.extend_from_slice(&m);
    bytes.extend_from_slice(&fixture::mk_box(b"mdat", &[7; 10]));
    let segs = [frag(&bytes, T0)];
    let p = plan(&segs, T0, T0 + 1000).unwrap();
    let out = cut(&p, &[&bytes]);
    let t = fragment_table(&mut SliceSource(&out), None).unwrap();
    assert_eq!(t.fragments[0].tfdt, 0);
    assert!(!t.fragments[0].tfdt_wide);
    let at = usize::try_from(t.fragments[0].offset + u64::from(t.fragments[0].seq_offset)).unwrap();
    assert_eq!(out[at..at + 4], [0, 0, 0, 1], "renumbered from 9 to 1");
}

// --- Caps: refused before allocation ---

/// A table of `n` fragments of `len` bytes each, no bytes behind it.
fn declared(n: u64, moof_len: u64, mdat_len: u64) -> SegmentFragments {
    let fragments = (0..n)
        .map(|i| FragmentEntry {
            offset: 1000u64.saturating_add(i.saturating_mul(moof_len.saturating_add(mdat_len))),
            moof_len,
            mdat_len,
            tfdt: i * 3000,
            duration_ticks: 3000,
            sample_count: 1,
            first_sample_sync: true,
            seq_offset: 20,
            tfdt_offset: 40,
            tfdt_wide: true,
        })
        .collect();
    SegmentFragments {
        started_at_ms: T0,
        table: FragmentTable {
            init_len: 1000,
            timescale: 90_000,
            avcc: AVCC_A.to_vec(),
            fragments,
        },
    }
}

const MIB: u64 = 1024 * 1024;

#[test]
fn an_output_above_the_cap_is_refused_before_any_allocation() {
    // The cap is its minimum 16 MiB: init 1000 + 2 fragments. No bytes exist anywhere, so the
    // refusal can only come from the headers.
    let l = ClipLimits::new(300, 16 * MIB, 20_000).unwrap();
    let half = (16 * MIB - 1000) / 2;
    let exact = declared(2, 100, half - 100);
    assert_eq!(1000 + 2 * half, 16 * MIB);
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 1000,
    };
    let p = plan_clip(&[exact], r, &l).unwrap();
    assert_eq!(p.output_len(), 16 * MIB);
    // One byte more is refused with the size it needed.
    let over = declared(2, 100, half - 99);
    assert_eq!(
        plan_clip(&[over], r, &l),
        Err(ClipError::TooLarge {
            bytes: 16 * MIB + 2,
            max: 16 * MIB
        })
    );
    // One byte fewer is fine.
    let under = declared(2, 100, half - 101);
    assert_eq!(
        plan_clip(&[under], r, &l).unwrap().output_len(),
        16 * MIB - 2
    );
    // An absurd declared size does not overflow or allocate.
    let huge = declared(2, 100, u64::MAX / 2);
    assert!(matches!(
        plan_clip(&[huge], r, &l),
        Err(ClipError::TooLarge { .. })
    ));
    // A length that overflows u64 is certainly over the cap, and is reported as such.
    let max = declared(2, u64::MAX / 2 + 1, u64::MAX / 2 + 1);
    assert_eq!(
        plan_clip(&[max], r, &l),
        Err(ClipError::TooLarge {
            bytes: u64::MAX,
            max: 16 * MIB
        })
    );
}

#[test]
fn apply_refuses_an_over_cap_plan_before_touching_the_segments() {
    let wide = ClipLimits::new(300, 32 * MIB, 20_000).unwrap();
    let narrow = ClipLimits::new(300, 16 * MIB, 20_000).unwrap();
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 1000,
    };
    // A 20 MiB clip is legal under the wide limit and above the narrow one.
    let p = plan_clip(&[declared(1, 100, 20 * MIB)], r, &wide).unwrap();
    assert_eq!(p.output_len(), 1000 + 100 + 20 * MIB);
    // `apply_plan` is given no segment bytes at all: only a check before any lookup or allocation
    // can answer `TooLarge` (a lookup would say `MissingSegment`).
    assert_eq!(
        apply_plan(&p, &narrow, &[]),
        Err(ClipError::TooLarge {
            bytes: 1000 + 100 + 20 * MIB,
            max: 16 * MIB
        })
    );
    // At exactly the cap the size check passes and the missing bytes are what fail.
    let exact = ClipLimits::new(300, 16 * MIB, 20_000).unwrap();
    let at_cap = plan_clip(&[declared(1, 100, 16 * MIB - 1100)], r, &exact).unwrap();
    assert_eq!(at_cap.output_len(), 16 * MIB);
    assert_eq!(
        apply_plan(&at_cap, &exact, &[]),
        Err(ClipError::MissingSegment { segment: 0 })
    );
    let mut over = at_cap.clone();
    over.output_len = 16 * MIB + 1;
    assert_eq!(
        apply_plan(&over, &exact, &[]),
        Err(ClipError::TooLarge {
            bytes: 16 * MIB + 1,
            max: 16 * MIB
        })
    );
}

#[test]
fn apply_reports_an_overflowing_fragment_length_as_too_large() {
    let l = ClipLimits::default();
    let a = seg_bytes(AVCC_A, 1);
    let mut p = plan(&[frag(&a, T0)], T0, T0 + 1000).unwrap();
    p.copies[0].entry.moof_len = u64::MAX;
    p.copies[0].entry.mdat_len = 1;
    assert_eq!(
        apply_plan(&p, &l, &[&a]),
        Err(ClipError::TooLarge {
            bytes: u64::MAX,
            max: l.max_bytes()
        })
    );
}

#[test]
fn apply_refuses_a_plan_with_more_fragments_than_the_cap() {
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 100_000,
    };
    let big = declared(1001, 100, 10);
    let wide = ClipLimits::new(300, 512 * MIB, 1001).unwrap();
    let p = plan_clip(&[big], r, &wide).unwrap();
    let narrow = ClipLimits::new(300, 512 * MIB, 1000).unwrap();
    assert_eq!(
        apply_plan(&p, &narrow, &[]),
        Err(ClipError::TooManyFragments { max: 1000 })
    );
}

#[test]
fn the_fragment_cap_boundary() {
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 100_000,
    };
    let l = ClipLimits::new(300, 512 * MIB, 1000).unwrap();
    assert_eq!(
        plan_clip(&[declared(1000, 100, 10)], r, &l)
            .unwrap()
            .copies()
            .len(),
        1000
    );
    assert_eq!(
        plan_clip(&[declared(1001, 100, 10)], r, &l),
        Err(ClipError::TooManyFragments { max: 1000 })
    );
    assert_eq!(
        plan_clip(
            &[declared(1001, 100, 10)],
            r,
            &ClipLimits::new(300, 512 * MIB, 1001).unwrap()
        )
        .unwrap()
        .copies()
        .len(),
        1001
    );
}

/// 1000 one-millisecond fragments cut for real: the executor accepts exactly the cap and the
/// planner refuses one more.
#[test]
fn the_fragment_cap_boundary_holds_for_the_executor_too() {
    let frag_n = |n: u64| {
        let frags: Vec<(u64, Vec<Sample>)> =
            (0..n).map(|i| (i * 90, vec![(90, 10, true)])).collect();
        fixture::segment(AVCC_A, &frags)
    };
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 5000,
    };
    let at_cap = ClipLimits::new(300, 512 * MIB, 1000).unwrap();
    let bytes = frag_n(1000);
    let p = plan_clip(&[frag(&bytes, T0)], r, &at_cap).unwrap();
    assert_eq!(p.copies().len(), 1000);
    // Exactly at the limit is not refused for its count.
    let out = apply_plan(&p, &at_cap, &[&bytes]).unwrap();
    assert_eq!(summarize(&mut SliceSource(&out)).unwrap().frame_count, 1000);
    // One fewer allowed fragment refuses the same plan, and the planner refuses 1001 under 1000.
    let below = ClipLimits::new(300, 512 * MIB, 1000).unwrap();
    let more = frag_n(1001);
    assert_eq!(
        plan_clip(&[frag(&more, T0)], r, &below),
        Err(ClipError::TooManyFragments { max: 1000 })
    );
    let mut p1001 = p.clone();
    p1001.copies.push(p.copies[0]);
    assert_eq!(
        apply_plan(&p1001, &below, &[&bytes]),
        Err(ClipError::TooManyFragments { max: 1000 })
    );
}

/// A codec change between two segments that share a configuration (A, B, A): the clip ends at B
/// and never resumes in the second A.
#[test]
fn a_codec_change_never_resumes_the_first_codec() {
    let a = seg_bytes(AVCC_A, 2);
    let b = seg_bytes(AVCC_B, 2);
    let segs = [frag(&a, T0), frag(&b, T0 + 2000), frag(&a, T0 + 4000)];
    let p = plan(&segs, T0, T0 + 6000).unwrap();
    assert_eq!(picked(&p), vec![(0, 0), (0, S)]);
    assert_eq!(p.truncated(), Some(Truncation::CodecChange));
    assert_eq!(p.segment_map().len(), 1);
}

/// The end of a fragment rounds up and its start rounds down (ADR 0008 section 10).
#[test]
fn a_fractional_millisecond_end_rounds_up() {
    // One fragment of 90 001 ticks = 1000.011 ms, then one starting at 90 001.
    let mut s = declared(2, 100, 10);
    s.table.fragments[0].duration_ticks = 90_001;
    s.table.fragments[1].tfdt = 90_001;
    let r = |from, to| ClipRange {
        from_ms: from,
        to_ms: to,
    };
    let p = plan_clip(&[s.clone()], r(T0, T0 + 1000), &limits()).unwrap();
    assert_eq!(p.copies().len(), 1);
    assert_eq!(p.end_ms(), T0 + 1001, "the end rounds up");
    // `from` at the rounded-down end still falls inside the fragment (it ends at 1001).
    let p = plan_clip(&[s.clone()], r(T0 + 1000, T0 + 1001), &limits()).unwrap();
    assert_eq!(picked(&p), vec![(0, 0), (0, 90_001)]);
    assert_eq!(p.start_ms(), T0);
    // `from` at the rounded-up end is past the first fragment.
    let p = plan_clip(&[s], r(T0 + 1001, T0 + 1002), &limits()).unwrap();
    assert_eq!(picked(&p), vec![(0, 90_001)]);
    assert_eq!(p.start_ms(), T0 + 1000, "the start rounds down");
}

#[test]
fn argument_errors() {
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    assert_eq!(plan(&[], 0, 1000), Err(ClipError::NoSegments));
    assert_eq!(
        plan(&segs, T0 + 5, T0 + 5),
        Err(ClipError::EmptyRange {
            from_ms: T0 + 5,
            to_ms: T0 + 5
        })
    );
    assert!(matches!(
        plan(&segs, T0 + 6, T0 + 5),
        Err(ClipError::EmptyRange { .. })
    ));
    // The span cap is inclusive: 300 s is fine, 300.001 s is refused, never truncated.
    assert!(plan(&segs, T0, T0 + 300_000).is_ok());
    assert_eq!(
        plan(&segs, T0, T0 + 300_001),
        Err(ClipError::SpanTooLong {
            span_ms: 300_001,
            max_secs: 300
        })
    );
    // A span between i64 extremes does not overflow.
    assert!(matches!(
        plan(&segs, i64::MIN, i64::MAX),
        Err(ClipError::SpanTooLong { .. })
    ));
}

#[test]
fn a_tfdt_that_goes_backwards_is_refused() {
    let a = seg_bytes(AVCC_A, 4);
    let mut s = frag(&a, T0);
    s.table.fragments[2].tfdt = s.table.fragments[1].tfdt; // overlaps fragment 1
    assert_eq!(
        plan(&[s.clone()], T0, T0 + 4000),
        Err(ClipError::TfdtBackwards { segment: 0 })
    );
    // Exactly abutting is fine; one tick of overlap is not.
    s.table.fragments[2].tfdt = 2 * S;
    assert!(plan(&[s.clone()], T0, T0 + 4000).is_ok());
    s.table.fragments[2].tfdt = 2 * S - 1;
    assert!(plan(&[s.clone()], T0, T0 + 4000).is_err());
    // A tfdt before the first fragment's is backwards too.
    let mut s = frag(&a, T0);
    s.table.fragments[0].tfdt = 10 * S;
    assert_eq!(
        plan(&[s], T0, T0 + 4000),
        Err(ClipError::TfdtBackwards { segment: 0 })
    );
    // Reported against the right segment.
    let mut second = frag(&a, T0 + 4000);
    second.table.fragments[1].tfdt = 0;
    assert_eq!(
        plan(&[frag(&a, T0), second], T0, T0 + 8000),
        Err(ClipError::TfdtBackwards { segment: 1 })
    );
}

#[test]
fn segments_out_of_time_order_are_refused() {
    let a = seg_bytes(AVCC_A, 2); // two 1 s fragments: media [s, s + 2 s)
    let b = seg_bytes(AVCC_A, 2);
    // Only the segment starts are compared: B after A (even before A's media ends) is fine.
    for at in [T0 + 7000, T0 + 6999, T0 + 5001] {
        let segs = [frag(&a, T0 + 5000), frag(&b, at)];
        assert_eq!(
            plan(&segs, T0, T0 + 20_000).map(|p| p.copies().len()),
            Ok(4),
            "{at}"
        );
    }
    // B starting with A, or before it, is refused (equal start: a duplicate).
    for at in [T0 + 5000, T0 + 4999, T0 + 4000] {
        let segs = [frag(&a, T0 + 5000), frag(&b, at)];
        assert_eq!(
            plan(&segs, T0, T0 + 20_000),
            Err(ClipError::OutOfOrder { segment: 1 }),
            "{at}"
        );
    }
    // A segment out of order that the clip never includes is not an error.
    let segs = [frag(&a, T0 + 5000), frag(&b, T0 + 4000)];
    assert!(plan(&segs, T0 + 5000, T0 + 6000).is_ok());
}

#[test]
fn the_same_segment_twice_is_refused_not_duplicated() {
    let a = seg_bytes(AVCC_A, 2);
    let segs = [frag(&a, T0), frag(&a, T0)];
    assert_eq!(
        plan(&segs, T0, T0 + 4000),
        Err(ClipError::OutOfOrder { segment: 1 })
    );
}

/// A segment whose only fragment is shorter than 1 ms, listed twice: the start comparison is on
/// whole segments, so the sub-millisecond case is refused too.
#[test]
fn a_sub_millisecond_segment_listed_twice_is_refused() {
    let mut a = declared(1, 100, 10);
    a.table.fragments[0].duration_ticks = 89;
    assert_eq!(
        plan(&[a.clone(), a], T0, T0 + 10),
        Err(ClipError::OutOfOrder { segment: 1 })
    );
}

/// The next segment starts a few ms before the computed media end of the previous one (arrival
/// jitter, camera clock drift): accepted, and the output does not overlap.
#[test]
fn a_next_segment_starting_before_the_previous_media_end_is_accepted() {
    // A: 30 fragments of 180 009 ticks (2000.1 ms) = 60 003 ms of media, starting at T0.
    let mut a = declared(30, 100, 10);
    for (i, f) in a.table.fragments.iter_mut().enumerate() {
        f.tfdt = u64::try_from(i).unwrap() * 180_009;
        f.duration_ticks = 180_009;
    }
    // B starts at T0 + 60 000: 3 ms before A's media ends.
    let mut b = declared(2, 100, 10);
    b.started_at_ms = T0 + 60_000;
    let r = ClipRange {
        from_ms: T0 + 50_000,
        to_ms: T0 + 70_000,
    };
    let p = plan_clip(&[a, b], r, &limits()).unwrap();
    let from_a = p.copies().iter().filter(|c| c.segment == 0).count();
    let from_b = p.copies().iter().filter(|c| c.segment == 1).count();
    assert!(from_a > 0 && from_b > 0);
    // Re-based: each fragment starts where the previous ended, so nothing overlaps.
    let mut end = 0;
    for c in p.copies() {
        assert_eq!(c.new_tfdt, end);
        end = c.new_tfdt + c.entry.duration_ticks;
    }
    assert_eq!(p.header().total_ticks, end);
    assert_eq!(p.segment_map().len(), 2);
}

/// A: ten 1 s fragments at T0 (media ends at T0 + 10 s). B: three 1 s fragments starting at
/// `b_at`. The range covers the end of A and the start of B.
fn overlap_case(b_at: i64, to: i64) -> Result<ClipPlan, ClipError> {
    let a = seg_bytes(AVCC_A, 10);
    let b = seg_bytes(AVCC_A, 3);
    plan(&[frag(&a, T0), frag(&b, b_at)], T0 + 8500, to)
}

#[test]
fn the_overlap_tolerance_is_exact() {
    assert_eq!(MAX_SEGMENT_OVERLAP_MS, 5_000);
    let a_end = T0 + 10_000;
    let tol = MAX_SEGMENT_OVERLAP_MS;
    // Exactly the tolerance, and one ms less overlap: B abuts A's end.
    for b_at in [a_end - tol, a_end - tol + 1] {
        let p = overlap_case(b_at, T0 + 12_000).unwrap();
        assert_eq!(p.truncated(), None, "{b_at}");
        assert_eq!(p.segment_map().len(), 2, "{b_at}");
        assert_eq!(p.segment_map()[1].wall_ms, a_end, "B is placed at A's end");
        assert!(p.end_ms() >= p.start_ms());
    }
    // One ms more: the clock stepped, the clip ends before B.
    let p = overlap_case(a_end - tol - 1, T0 + 12_000).unwrap();
    assert_eq!(p.truncated(), Some(Truncation::ClockStep));
    assert_eq!(p.segment_map().len(), 1);
    assert!(p.copies().iter().all(|c| c.segment == 0));
    assert!(p.end_ms() >= p.start_ms());
}

#[test]
fn an_eight_second_clock_step_back_ends_the_clip_before_the_stepped_segment() {
    // B is stamped 8 s before A's end; the range reaches past A's end.
    let p = overlap_case(T0 + 2000, T0 + 12_000).unwrap();
    assert_eq!(p.truncated(), Some(Truncation::ClockStep));
    assert!(p.copies().iter().all(|c| c.segment == 0));
    assert!(p.end_ms() >= p.start_ms());
    // The reviewer's probe: the range ends inside A, so B is not needed and nothing is truncated.
    let p = overlap_case(T0 + 2000, T0 + 9500).unwrap();
    assert_eq!(p.truncated(), None);
    assert!(p.copies().iter().all(|c| c.segment == 0));
    assert_eq!((p.start_ms(), p.end_ms()), (T0 + 8000, T0 + 10_000));
    // The range ends exactly where A's media ends: B would contribute nothing, so no truncation
    // is reported (and one ms later it is).
    let p = overlap_case(T0 + 2000, T0 + 10_000).unwrap();
    assert_eq!(p.truncated(), None);
    let p = overlap_case(T0 + 2000, T0 + 10_001).unwrap();
    assert_eq!(p.truncated(), Some(Truncation::ClockStep));
    // A step so large that B starts at or before A is OutOfOrder, not a truncation.
    assert_eq!(
        overlap_case(T0, T0 + 12_000),
        Err(ClipError::OutOfOrder { segment: 1 })
    );
}

/// Before the clip starts the segment's own start is used as it is: a start just below zero is
/// not placed at 0 by the overlap rule.
#[test]
fn a_negative_first_segment_start_is_refused_not_placed_at_zero() {
    let a = seg_bytes(AVCC_A, 2);
    let segs = [frag(&a, -1)];
    assert_eq!(plan(&segs, -10, 10), Err(ClipError::DurationTooLarge));
}

#[test]
fn a_gap_between_segments_is_kept() {
    let a_end = T0 + 10_000;
    for gap in [0, 1, 3000] {
        let p = overlap_case(a_end + gap, T0 + 20_000).unwrap();
        assert_eq!(p.segment_map()[1].wall_ms, a_end + gap, "gap {gap}");
        assert_eq!(p.segment_map()[1].media_offset_ms, 2000);
        assert_eq!(p.end_ms(), a_end + gap + 3000);
    }
}

#[test]
fn headers_never_go_backwards_over_a_pile_of_segments() {
    // Each 2 s segment starts 1 s after the previous one, but is placed at the previous end, so
    // segment i overlaps by i s: segment 5 is exactly at the tolerance, segment 6 past it, where
    // the clip ends. Wall times never go backwards.
    let one = seg_bytes(AVCC_A, 2);
    let segs: Vec<SegmentFragments> = (0..7).map(|i| frag(&one, T0 + i * 1000)).collect();
    let p = plan(&segs, T0, T0 + 20_000).unwrap();
    assert_eq!(p.truncated(), Some(Truncation::ClockStep));
    assert_eq!(p.segment_map().len(), 6);
    assert!(p.end_ms() >= p.start_ms());
    let walls: Vec<i64> = p.segment_map().iter().map(|e| e.wall_ms).collect();
    assert!(walls.windows(2).all(|w| w[0] <= w[1]), "{walls:?}");
    let offs: Vec<u64> = p.segment_map().iter().map(|e| e.media_offset_ms).collect();
    assert!(offs.windows(2).all(|w| w[0] <= w[1]), "{offs:?}");
}

#[test]
fn a_forward_gap_inside_a_segment_does_not_inflate_the_clip() {
    let a = seg_bytes(AVCC_A, 4);
    let mut s = frag(&a, T0);
    // Fragment 2 and 3 move 1 s later: a 1 s hole in the source timeline.
    s.table.fragments[2].tfdt += S;
    s.table.fragments[3].tfdt += S;
    let p = plan(&[s], T0, T0 + 5000).unwrap();
    // Each fragment abuts the one before it; the hole is dropped.
    assert_eq!(
        p.copies().iter().map(|c| c.new_tfdt).collect::<Vec<_>>(),
        vec![0, S, 2 * S, 3 * S]
    );
    assert_eq!(p.header().total_ticks, 4 * S);
    assert_eq!(
        p.copies()
            .iter()
            .map(|c| c.entry.duration_ticks)
            .sum::<u64>(),
        p.header().total_ticks
    );
}

#[test]
fn durations_that_do_not_fit_are_duration_too_large() {
    // The clip's total must fit the 32-bit mvhd duration (about 13.2 hours at 90 kHz). Only the
    // last fragment can be that long: every earlier one ends before the next starts.
    let max = u64::from(u32::MAX);
    let two = |first: u64, second: u64| {
        let mut s = declared(2, 100, 10);
        s.table.fragments[0].duration_ticks = first;
        s.table.fragments[1].tfdt = first;
        s.table.fragments[1].duration_ticks = second;
        s
    };
    let r = ClipRange {
        from_ms: T0,
        to_ms: T0 + 1000,
    };
    let l = ClipLimits::default();
    // 90 ticks (1 ms) then a fragment that ends exactly at u32::MAX: fits.
    assert_eq!(
        plan_clip(&[two(90, max - 90)], r, &l)
            .unwrap()
            .header()
            .total_ticks,
        max
    );
    // One tick more does not.
    assert_eq!(
        plan_clip(&[two(90, max - 89)], r, &l),
        Err(ClipError::DurationTooLarge)
    );
    // A single fragment is the same.
    let mut one = declared(1, 100, 10);
    one.table.fragments[0].duration_ticks = max;
    assert!(plan_clip(&[one.clone()], r, &l).is_ok());
    one.table.fragments[0].duration_ticks = max + 1;
    assert_eq!(plan_clip(&[one], r, &l), Err(ClipError::DurationTooLarge));
    // tfdt arithmetic that overflows u64.
    let mut o = declared(1, 100, 10);
    o.table.fragments[0].tfdt = u64::MAX;
    o.table.fragments[0].duration_ticks = 1;
    assert_eq!(plan(&[o], T0, T0 + 1000), Err(ClipError::DurationTooLarge));
}

#[test]
fn wall_time_arithmetic_table() {
    let ok = |s, t, ts, up| fragment_wall_ms(s, t, ts, up);
    // rounding: 1 tick at 90 kHz is 0.0111 ms.
    assert_eq!(ok(100, 1, 90_000, false), Ok(100));
    assert_eq!(ok(100, 1, 90_000, true), Ok(101));
    assert_eq!(ok(100, 90, 90_000, false), Ok(101));
    assert_eq!(ok(100, 90, 90_000, true), Ok(101));
    assert_eq!(ok(100, 91, 90_000, false), Ok(101));
    assert_eq!(ok(100, 91, 90_000, true), Ok(102));
    assert_eq!(ok(0, 0, 90_000, true), Ok(0));
    // a zero timescale
    assert_eq!(
        ok(0, 1, 0, false),
        Err(ClipError::BadTimescale { timescale: 0 })
    );
    // negative start in range after adding
    assert_eq!(ok(-1, 90, 90_000, false), Ok(0));
    assert_eq!(ok(-1, 89, 90_000, false), Err(ClipError::DurationTooLarge));
    assert_eq!(
        ok(i64::MIN, 0, 90_000, false),
        Err(ClipError::DurationTooLarge)
    );
    // upper bound
    assert_eq!(ok(i64::MAX, 0, 90_000, true), Ok(i64::MAX));
    assert_eq!(ok(i64::MAX - 1, 90, 90_000, false), Ok(i64::MAX));
    assert_eq!(
        ok(i64::MAX - 1, 91, 90_000, true),
        Err(ClipError::DurationTooLarge)
    );
    assert_eq!(ok(i64::MAX - 1, 91, 90_000, false), Ok(i64::MAX));
    // u64::MAX ticks: ~2.05e17 ms at 90 kHz; fits an i64 when the start is a real clock value.
    let real = 4_102_444_800_000i64; // year 2100
    assert!(ok(real, u64::MAX, 90_000, true).is_ok());
    assert_eq!(
        ok(i64::MAX, u64::MAX, 90_000, false),
        Err(ClipError::DurationTooLarge)
    );
    // a tiny timescale makes ticks * 1000 huge: u64::MAX * 1000 / 1
    assert_eq!(ok(0, u64::MAX, 1, false), Err(ClipError::DurationTooLarge));
    assert_eq!(ok(0, u64::MAX, 1, true), Err(ClipError::DurationTooLarge));
}

// --- Executor re-verification ---

#[test]
fn apply_reverifies_the_bytes_it_copies() {
    let a = seg_bytes(AVCC_A, 3);
    let segs = [frag(&a, T0)];
    let p = plan(&segs, T0, T0 + 3000).unwrap();
    let e1 = p.copies()[1].entry;
    let at = |off: u64| usize::try_from(off).unwrap();
    let changed = |what: &'static str| ClipError::Changed { segment: 0, what };

    // moof fourcc
    let mut b = a.clone();
    b[at(e1.offset) + 4] = b'x';
    assert_eq!(
        apply_plan(&p, &limits(), &[&b]),
        Err(changed("moof header"))
    );
    // moof size
    let mut b = a.clone();
    b[at(e1.offset) + 3] ^= 1;
    assert_eq!(
        apply_plan(&p, &limits(), &[&b]),
        Err(changed("moof header"))
    );
    // mdat fourcc and size
    let mdat = at(e1.offset + e1.moof_len);
    let mut b = a.clone();
    b[mdat + 4] = b'x';
    assert_eq!(
        apply_plan(&p, &limits(), &[&b]),
        Err(changed("mdat header"))
    );
    let mut b = a.clone();
    b[mdat + 3] ^= 1;
    assert_eq!(
        apply_plan(&p, &limits(), &[&b]),
        Err(changed("mdat header"))
    );
    // tfdt value
    let mut b = a.clone();
    b[at(e1.offset) + at(u64::from(e1.tfdt_offset)) + 7] ^= 1;
    assert_eq!(apply_plan(&p, &limits(), &[&b]), Err(changed("tfdt")));
    // A short read (the file shrank): the last fragment is cut by one byte.
    assert_eq!(
        apply_plan(&p, &limits(), &[&a[..a.len() - 1]]),
        Err(changed("fragment"))
    );
    // A short init.
    assert_eq!(
        apply_plan(&p, &limits(), &[&a[..5]]),
        Err(changed("init segment"))
    );
    // A segment that was not supplied.
    assert_eq!(
        apply_plan(&p, &limits(), &[]),
        Err(ClipError::MissingSegment { segment: 0 })
    );
    // The unmodified bytes pass.
    assert!(apply_plan(&p, &limits(), &[&a]).is_ok());
}

#[test]
fn apply_refuses_patch_offsets_outside_the_moof() {
    let a = seg_bytes(AVCC_A, 1);
    let segs = [frag(&a, T0)];
    let mut p = plan(&segs, T0, T0 + 1000).unwrap();
    let moof_len = u32::try_from(p.copies[0].entry.moof_len).unwrap();
    p.copies[0].entry.tfdt_offset = moof_len - 7; // an 8-byte field would cross the moof end
    assert_eq!(
        apply_plan(&p, &limits(), &[&a]),
        Err(ClipError::Changed {
            segment: 0,
            what: "patch offsets"
        })
    );
    let mut p = plan(&segs, T0, T0 + 1000).unwrap();
    p.copies[0].entry.seq_offset = moof_len - 3;
    assert!(apply_plan(&p, &limits(), &[&a]).is_err());
    let mut p = plan(&segs, T0, T0 + 1000).unwrap();
    p.copies[0].entry.tfdt_offset = u32::MAX;
    assert!(apply_plan(&p, &limits(), &[&a]).is_err());
}

#[test]
fn a_wrong_declared_length_is_caught_not_padded() {
    let a = seg_bytes(AVCC_A, 1);
    let segs = [frag(&a, T0)];
    let mut p = plan(&segs, T0, T0 + 1000).unwrap();
    p.output_len += 1; // the plan promises one byte more than the copies produce
    assert_eq!(
        apply_plan(&p, &limits(), &[&a]),
        Err(ClipError::Changed {
            segment: 0,
            what: "output length"
        })
    );
}

// --- patch_init_duration ---

#[test]
fn patch_init_duration_writes_both_fields_and_refuses_what_it_cannot() {
    let init = fixture::init(AVCC_A, 90_000, 90_000);
    let f = init_fields(&init).unwrap();
    let mut b = init.clone();
    patch_init_duration(&mut b, 0x0102_0304).unwrap();
    assert_eq!(
        b[f.mvhd_duration_offset..f.mvhd_duration_offset + 4],
        [1, 2, 3, 4]
    );
    let (m, _) = f.mehd_duration.unwrap();
    assert_eq!(b[m..m + 8], [0, 0, 0, 0, 1, 2, 3, 4]);
    // u32::MAX is the largest; one more is DurationTooLarge and writes nothing.
    let mut b = init.clone();
    assert_eq!(patch_init_duration(&mut b, u64::from(u32::MAX)), Ok(()));
    assert_eq!(
        b[f.mvhd_duration_offset..f.mvhd_duration_offset + 4],
        [0xff; 4]
    );
    let mut b = init.clone();
    assert_eq!(
        patch_init_duration(&mut b, u64::from(u32::MAX) + 1),
        Err(ClipError::DurationTooLarge)
    );
    assert_eq!(b, init);
    // A non-90 kHz movie timescale.
    let mut b = fixture::init(AVCC_A, 90_000, 1000);
    assert_eq!(
        patch_init_duration(&mut b, 1),
        Err(ClipError::BadTimescale { timescale: 1000 })
    );
    // Not an init segment at all.
    let mut b = vec![0u8; 64];
    assert!(matches!(
        patch_init_duration(&mut b, 1),
        Err(ClipError::BadInit(_))
    ));
    let mut b = Vec::new();
    assert_eq!(
        patch_init_duration(&mut b, 1),
        Err(ClipError::BadInit(Mp4BoxError::MissingBox("moov")))
    );
}

#[test]
fn patch_init_duration_without_a_mehd_patches_the_mvhd_only() {
    let init = fixture::init(AVCC_A, 90_000, 90_000);
    // Rename the mehd so the init has none.
    let mut b = init.clone();
    let at = b.windows(4).position(|w| w == b"mehd").unwrap();
    b[at..at + 4].copy_from_slice(b"free");
    patch_init_duration(&mut b, 7).unwrap();
    let f = init_fields(&b).unwrap();
    assert!(f.mehd_duration.is_none());
    assert_eq!(
        b[f.mvhd_duration_offset..f.mvhd_duration_offset + 4],
        [0, 0, 0, 7]
    );
}

#[test]
fn patch_init_duration_handles_version_one_mvhd_and_version_zero_mehd() {
    // Hand-built: mvhd v1 (64-bit times and duration) and mehd v0.
    let mut mvhd = vec![1u8, 0, 0, 0];
    mvhd.extend_from_slice(&[0; 16]);
    mvhd.extend_from_slice(&90_000u32.to_be_bytes());
    mvhd.extend_from_slice(&[0xee; 8]);
    mvhd.extend_from_slice(&[0; 80]);
    let mut mehd = vec![0u8, 0, 0, 0];
    mehd.extend_from_slice(&[0xee; 4]);
    let mut b = fixture::mk_box(
        b"moov",
        &[
            fixture::mk_box(b"mvhd", &mvhd),
            fixture::mk_box(b"mvex", &fixture::mk_box(b"mehd", &mehd)),
        ]
        .concat(),
    );
    // The 64-bit mvhd would hold more, but a clip's total is capped at u32::MAX ticks anyway.
    let before = b.clone();
    assert_eq!(
        patch_init_duration(&mut b, u64::from(u32::MAX) + 1),
        Err(ClipError::DurationTooLarge)
    );
    assert_eq!(b, before);
    patch_init_duration(&mut b, 0x0a0b_0c0d).unwrap();
    let f = init_fields(&b).unwrap();
    assert!(f.mvhd_duration_wide);
    assert_eq!(
        b[f.mvhd_duration_offset..f.mvhd_duration_offset + 8],
        [0, 0, 0, 0, 10, 11, 12, 13]
    );
    let (m, wide) = f.mehd_duration.unwrap();
    assert!(!wide);
    assert_eq!(b[m..m + 4], [10, 11, 12, 13]);
}

#[test]
fn every_clip_error_has_a_distinct_message_naming_its_cause() {
    let all = [
        ClipError::NoSegments,
        ClipError::EmptyRange {
            from_ms: 1,
            to_ms: 1,
        },
        ClipError::SpanTooLong {
            span_ms: 301_000,
            max_secs: 300,
        },
        ClipError::NoFragments,
        ClipError::NoSyncStart,
        ClipError::TfdtBackwards { segment: 3 },
        ClipError::OutOfOrder { segment: 4 },
        ClipError::TooManyFragments { max: 1000 },
        ClipError::TooLarge { bytes: 17, max: 16 },
        ClipError::BadTimescale { timescale: 48_000 },
        ClipError::DurationTooLarge,
        ClipError::BadInit(Mp4BoxError::MissingBox("mvhd")),
        ClipError::MissingSegment { segment: 2 },
        ClipError::Changed {
            segment: 1,
            what: "tfdt",
        },
    ];
    let msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    let mut unique = msgs.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), all.len(), "{msgs:?}");
    assert!(msgs[2].contains("301000") && msgs[2].contains("300"));
    assert!(msgs[8].contains("17") && msgs[8].contains("16"));
    assert!(msgs[11].contains("mvhd"));
}

// --- Property tests against a naive oracle (P11) ---

mod props {
    use super::*;
    use proptest::prelude::*;

    /// One model fragment: samples `(duration, size, sync)`; its start (ms) is derived by the
    /// oracle with plain integer arithmetic.
    #[derive(Debug, Clone)]
    struct ModelSeg {
        started_at_ms: i64,
        frags: Vec<Vec<Sample>>,
    }

    fn sample() -> impl Strategy<Value = Sample> {
        (1u32..=120_000, 1u32..=40, any::<bool>())
    }

    fn model_seg() -> impl Strategy<Value = (i64, Vec<Vec<Sample>>)> {
        // (gap before this segment in ms, fragments). A negative gap is arrival jitter, clock
        // drift or a clock step: the segment starts before the previous one's media ends. Up to
        // 7 s reaches both sides of the 5 s overlap tolerance.
        (
            prop_oneof![2 => -7_000i64..-4_900, 2 => -4_900i64..0, 3 => 0i64..20_000],
            prop::collection::vec(prop::collection::vec(sample(), 1..4), 1..6),
        )
    }

    fn build(segs: &[(i64, Vec<Vec<Sample>>)]) -> Vec<ModelSeg> {
        let mut at = T0;
        let mut prev_start = T0 - 1;
        let mut out = Vec::new();
        for (gap, frags) in segs {
            // Starts strictly increase (the planner's rule); the gap may still overlap the media.
            at = (at + gap).max(prev_start + 1);
            prev_start = at;
            out.push(ModelSeg {
                started_at_ms: at,
                frags: frags.clone(),
            });
            let ticks: u64 = frags.iter().flatten().map(|s| u64::from(s.0)).sum();
            at += i64::try_from(ticks.div_ceil(90)).unwrap();
        }
        out
    }

    fn bytes_of(m: &ModelSeg) -> Vec<u8> {
        let mut tfdt = 0u64;
        let frags: Vec<(u64, Vec<Sample>)> = m
            .frags
            .iter()
            .map(|f| {
                let r = (tfdt, f.clone());
                tfdt += f.iter().map(|s| u64::from(s.0)).sum::<u64>();
                r
            })
            .collect();
        fixture::segment(AVCC_A, &frags)
    }

    /// Every sample of every fragment in list order.
    fn all_samples(model: &[ModelSeg]) -> Vec<Sample> {
        model
            .iter()
            .flat_map(|m| m.frags.iter().flatten().copied())
            .collect()
    }

    /// The oracle, written from the documented rule with its own arithmetic: segments in list
    /// order; once the clip has started, the next segment is placed at its own start if that is
    /// at or after the previous fragment's end, at that end if it is up to 5000 ms earlier, and
    /// ends the clip if it is earlier still. The walk ends at the first fragment that starts at
    /// or after `to`; the clip starts at the first fragment that ends after `from` and begins with
    /// a sync sample, and holds everything up to the end of the walk. Returns the samples and the
    /// truncation, or why there is no clip.
    fn oracle(
        model: &[ModelSeg],
        from: i64,
        to: i64,
    ) -> Result<(Vec<Sample>, Option<Truncation>), ClipError> {
        let mut out: Vec<Sample> = Vec::new();
        let mut started = false;
        let mut saw_overlap = false;
        let mut prev_end = 0i64;
        let mut truncation = None;
        'segments: for m in model {
            let mut wall = m.started_at_ms;
            if started {
                if m.started_at_ms >= prev_end {
                    wall = m.started_at_ms;
                } else if m.started_at_ms >= prev_end - 5_000 {
                    wall = prev_end;
                } else {
                    if prev_end < to {
                        truncation = Some(Truncation::ClockStep);
                    }
                    break 'segments;
                }
            }
            let mut ticks = 0u64;
            for f in &m.frags {
                let d: u64 = f.iter().map(|s| u64::from(s.0)).sum();
                let start = wall + i64::try_from(ticks / 90).unwrap();
                let end = wall + i64::try_from((ticks + d).div_ceil(90)).unwrap();
                ticks += d;
                if start >= to {
                    break 'segments;
                }
                if !started {
                    if end <= from {
                        continue;
                    }
                    saw_overlap = true;
                    if !f[0].2 {
                        continue;
                    }
                    started = true;
                }
                out.extend(f.iter().copied());
                prev_end = end;
            }
        }
        if started {
            Ok((out, truncation))
        } else if saw_overlap {
            Err(ClipError::NoSyncStart)
        } else {
            Err(ClipError::NoFragments)
        }
    }

    /// Samples of a cut output, read without the code under test: the fixture layout is fixed.
    fn samples_of(out: &[u8], init_len: usize) -> Vec<Sample> {
        let mut at = init_len;
        let mut v = Vec::new();
        while at < out.len() {
            let moof =
                usize::try_from(u32::from_be_bytes(out[at..at + 4].try_into().unwrap())).unwrap();
            let trun = at + 76;
            let n = usize::try_from(u32::from_be_bytes(
                out[trun + 4..trun + 8].try_into().unwrap(),
            ))
            .unwrap();
            for k in 0..n {
                let e = trun + 12 + 12 * k;
                let d = u32::from_be_bytes(out[e..e + 4].try_into().unwrap());
                let sz = u32::from_be_bytes(out[e + 4..e + 8].try_into().unwrap());
                let fl = u32::from_be_bytes(out[e + 8..e + 12].try_into().unwrap());
                v.push((d, sz, fl == 0x0200_0000));
            }
            let mdat = usize::try_from(u32::from_be_bytes(
                out[at + moof..at + moof + 4].try_into().unwrap(),
            ))
            .unwrap();
            at += moof + mdat;
        }
        v
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]

        /// For any range: the output is the oracle's samples, a contiguous subsequence of the
        /// input, and its first sample is a sync sample; or the refusal is the oracle's.
        #[test]
        fn output_is_the_oracles_contiguous_run_starting_on_a_sync_sample(
            segs in prop::collection::vec(model_seg(), 1..4),
            a in -3_000i64..40_000,
            len in 1i64..30_000,
        ) {
            let model = build(&segs);
            let bytes: Vec<Vec<u8>> = model.iter().map(bytes_of).collect();
            let tables: Vec<SegmentFragments> = model
                .iter()
                .zip(&bytes)
                .map(|(m, b)| frag(b, m.started_at_ms))
                .collect();
            let (from, to) = (T0 + a, T0 + a + len);
            let expect = oracle(&model, from, to);
            let got = plan_clip(&tables, ClipRange { from_ms: from, to_ms: to }, &limits());
            match (expect, got) {
                (Err(e), Err(g)) => prop_assert_eq!(e, g),
                (Err(e), Ok(_)) => prop_assert!(false, "oracle says {e:?}, planner planned"),
                (Ok(_), Err(g)) => prop_assert!(false, "oracle found a clip, planner says {g:?}"),
                (Ok((want, want_truncation)), Ok(p)) => {
                    prop_assert_eq!(p.truncated(), want_truncation);
                    let refs: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
                    let out = apply_plan(&p, &limits(), &refs).unwrap();
                    let init_len = usize::try_from(p.header().init_len).unwrap();
                    let got = samples_of(&out, init_len);
                    prop_assert!(got.first().is_some_and(|s| s.2), "first sample is not sync");
                    prop_assert_eq!(&got, &want);
                    // Contiguous subsequence of the input, by position.
                    let all = all_samples(&model);
                    prop_assert!(all.windows(got.len()).any(|w| w == got.as_slice()));
                    // tfdt contiguous from 0 and sequence numbers 1..n.
                    let t = fragment_table(&mut SliceSource(&out), None).unwrap();
                    let mut expect_tfdt = 0u64;
                    for (i, f) in t.fragments.iter().enumerate() {
                        prop_assert_eq!(f.tfdt, expect_tfdt);
                        expect_tfdt += f.duration_ticks;
                        let at = usize::try_from(f.offset + u64::from(f.seq_offset)).unwrap();
                        prop_assert_eq!(
                            u32::from_be_bytes(out[at..at + 4].try_into().unwrap()),
                            u32::try_from(i + 1).unwrap()
                        );
                    }
                    prop_assert_eq!(expect_tfdt, p.header().total_ticks);
                    prop_assert_eq!(expect_tfdt, got.iter().map(|s| u64::from(s.0)).sum::<u64>());
                }
            }
        }

        /// Hostile table fields (any tfdt, duration, length, start time, sync flag): never a
        /// panic, and a plan that is returned obeys every invariant.
        #[test]
        fn hostile_tables_never_panic_and_plans_obey_the_invariants(
            started in prop::collection::vec(
                prop_oneof![4 => Just(T0), 1 => any::<i64>(), 1 => i64::MAX - 5_000_000_000..=i64::MAX],
                1..3,
            ),
            frags in prop::collection::vec(
                prop::collection::vec(
                    (
                        prop_oneof![8 => 0u64..1_000, 1 => any::<u64>()],
                        prop_oneof![6 => 1u32..200_000, 1 => any::<u32>()],
                        0u64..4_000_000,
                        0u64..40_000_000,
                        any::<bool>(),
                    ),
                    1..5,
                ),
                1..3,
            ),
            from_off in prop_oneof![4 => -2_000i64..20_000, 1 => any::<i64>()],
            span in 1i64..299_000,
            ts in prop_oneof![6 => Just(90_000u32), 1 => prop::sample::select(vec![0u32, 1, 48_000, u32::MAX])],
        ) {
            let segs: Vec<SegmentFragments> = frags
                .iter()
                .zip(started.iter().cycle())
                .map(|(fs, st)| {
                    let mut next = 0u64;
                    SegmentFragments {
                    started_at_ms: *st,
                    table: FragmentTable {
                        init_len: 100,
                        timescale: ts,
                        avcc: AVCC_A.to_vec(),
                        fragments: fs
                            .iter()
                            .map(|(gap, dur, moof, mdat, sync)| {
                                // `gap` ticks after the previous fragment ended (a hostile gap
                                // may be huge, which the planner must survive).
                                let tfdt = next.saturating_add(*gap);
                                next = tfdt.saturating_add(u64::from(*dur));
                                FragmentEntry {
                                offset: 100,
                                moof_len: *moof,
                                mdat_len: *mdat,
                                tfdt,
                                duration_ticks: u64::from(*dur),
                                sample_count: 1,
                                first_sample_sync: *sync,
                                seq_offset: 20,
                                tfdt_offset: 40,
                                tfdt_wide: true,
                            }})
                            .collect(),
                    },
                }})
                .collect();
            let from = if from_off.unsigned_abs() > 1 << 40 { from_off } else { T0 + from_off };
            let to = from.saturating_add(span);
            if let Ok(p) = plan_clip(&segs, ClipRange { from_ms: from, to_ms: to }, &limits()) {
                prop_assert!(p.output_len() <= limits().max_bytes());
                prop_assert!(p.copies().len() <= usize::try_from(limits().max_fragments()).unwrap());
                prop_assert!(u32::try_from(p.header().total_ticks).is_ok());
                prop_assert!(p.copies()[0].entry.first_sample_sync);
                prop_assert_eq!(p.copies()[0].new_tfdt, 0);
                let mut end = 0u64;
                for (i, c) in p.copies().iter().enumerate() {
                    prop_assert!(c.new_tfdt >= end, "overlap");
                    prop_assert_eq!(c.new_mfhd_seq, u32::try_from(i + 1).unwrap());
                    end = c.new_tfdt + c.entry.duration_ticks;
                }
                prop_assert_eq!(end, p.header().total_ticks);
                prop_assert!(p.start_ms() >= 0 && p.end_ms() >= p.start_ms());
                let walls: Vec<i64> = p.segment_map().iter().map(|e| e.wall_ms).collect();
                prop_assert!(walls.windows(2).all(|w| w[0] <= w[1]), "wall_ms went backwards");
                let offs: Vec<u64> = p.segment_map().iter().map(|e| e.media_offset_ms).collect();
                prop_assert!(offs.windows(2).all(|w| w[0] <= w[1]));
                let size: u64 = 100 + p.copies().iter().map(|c| c.entry.total_len().unwrap()).sum::<u64>();
                prop_assert_eq!(size, p.output_len());
            }
        }

        /// A segment with one corrupted byte: the table walk and the cutter never panic, and any
        /// clip they produce is walkable by the table parser again.
        #[test]
        fn a_corrupted_segment_never_panics(
            pos in any::<prop::sample::Index>(),
            val in any::<u8>(),
        ) {
            let a = seg_bytes(AVCC_A, 4);
            let mut b = a.clone();
            let i = pos.index(b.len());
            b[i] = val;
            if let Ok(t) = fragment_table(&mut SliceSource(&b), None) {
                let seg = SegmentFragments { started_at_ms: T0, table: t };
                if let Ok(p) = plan_clip(&[seg], ClipRange { from_ms: T0, to_ms: T0 + 4000 }, &limits())
                    && let Ok(out) = apply_plan(&p, &limits(), &[&b])
                {
                    prop_assert!(fragment_table(&mut SliceSource(&out), None).is_ok());
                }
            }
        }
    }
}

// --- rewrite_fragment: the per-fragment step a streaming caller runs (#308) ---

#[test]
fn rewrite_fragment_equals_the_matching_slice_of_apply_plan() {
    // Whatever apply_plan produces for fragment i, rewriting that fragment alone gives the same
    // bytes: the streaming route and the in-memory cutter cannot drift apart.
    let a = seg_bytes(AVCC_A, 4);
    let segs = [frag(&a, T0)];
    let p = plan(&segs, T0 + 1500, T0 + 3500).unwrap();
    let whole = cut(&p, &[&a]);
    let mut at = usize::try_from(p.header().init_len).unwrap();
    for step in p.copies() {
        let e = step.entry;
        let src = usize::try_from(e.offset).unwrap();
        let len = usize::try_from(e.total_len().unwrap()).unwrap();
        let mut one = a[src..src + len].to_vec();
        rewrite_fragment(step, &mut one).unwrap();
        assert_eq!(one, whole[at..at + len], "fragment at {src}");
        at += len;
    }
    assert_eq!(at, whole.len());
}

#[test]
fn rewrite_fragment_refuses_a_changed_or_wrong_sized_slice() {
    let a = seg_bytes(AVCC_A, 2);
    let segs = [frag(&a, T0)];
    let p = plan(&segs, T0, T0 + 2000).unwrap();
    let step = p.copies()[1];
    let e = step.entry;
    let src = usize::try_from(e.offset).unwrap();
    let len = usize::try_from(e.total_len().unwrap()).unwrap();
    let good = a[src..src + len].to_vec();
    let changed = |what: &'static str| ClipError::Changed { segment: 0, what };
    let mut v = good.clone();
    assert_eq!(rewrite_fragment(&step, &mut v), Ok(()));
    // One byte short, one byte long.
    let mut short = good[..len - 1].to_vec();
    assert_eq!(
        rewrite_fragment(&step, &mut short),
        Err(changed("fragment"))
    );
    let mut long = good.clone();
    long.push(0);
    assert_eq!(rewrite_fragment(&step, &mut long), Err(changed("fragment")));
    // moof fourcc, mdat fourcc, tfdt value.
    let mut v = good.clone();
    v[4] = b'x';
    assert_eq!(rewrite_fragment(&step, &mut v), Err(changed("moof header")));
    let mut v = good.clone();
    v[usize::try_from(e.moof_len).unwrap() + 4] = b'x';
    assert_eq!(rewrite_fragment(&step, &mut v), Err(changed("mdat header")));
    let mut v = good.clone();
    v[usize::try_from(e.tfdt_offset).unwrap() + 7] ^= 1;
    assert_eq!(rewrite_fragment(&step, &mut v), Err(changed("tfdt")));
    // A refused fragment is left as it was (nothing is written on a verification error).
    let seq = usize::try_from(e.seq_offset).unwrap();
    assert_eq!(v[seq..seq + 4], good[seq..seq + 4]);
}
