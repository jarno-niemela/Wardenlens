//! Adversarial tests for the clip cutter, round 3 (ticket #306, ADR 0008 section 10).
//!
//! Byte builders are written from the ISO BMFF layout, not from `core::mp4box` (TEST-8). The
//! segment start times in the boundary tests come from the real `Segmenter`, so they are what the
//! index will hold: the wall-clock **arrival** of a segment's first frame.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    reason = "integration-test helpers over synthetic data; a panic is a failing test"
)]

use wardenlens_core::clip::{ClipError, ClipRange, SegmentFragments, plan_clip};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{Mp4BoxError, SliceSource, fragment_table};

const T0: i64 = 1_700_000_000_000;
const AVCC: &[u8] = &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0x0a];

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

fn init() -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0; 8]);
    mvhd.extend_from_slice(&90_000u32.to_be_bytes());
    mvhd.extend_from_slice(&[0; 4]);
    mvhd.extend_from_slice(&[0; 80]);
    let mut mdhd = vec![0u8; 12];
    mdhd.extend_from_slice(&90_000u32.to_be_bytes());
    mdhd.extend_from_slice(&[0; 8]);
    let mut avc1 = vec![0u8; 78];
    avc1.extend_from_slice(&bx(b"avcC", AVCC));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend_from_slice(&bx(b"avc1", &avc1));
    let stbl = bx(b"stbl", &bx(b"stsd", &stsd));
    let trak = bx(
        b"trak",
        &bx(b"mdia", &[bx(b"mdhd", &mdhd), bx(b"minf", &stbl)].concat()),
    );
    let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), trak].concat());
    [bx(b"ftyp", b"isom\0\0\0\0isom"), moov].concat()
}

/// One `trun`: `Some(rel)` writes a data offset of `moof_len + 8 + rel` (relative to the mdat
/// payload start), `None` writes no data offset. Samples are `(duration, size, sync)`.
struct Run {
    offset: Option<i64>,
    samples: Vec<(u32, u32, bool)>,
}

fn trun_payload(run: &Run, moof_len: usize) -> Vec<u8> {
    // duration, size, flags per sample; 0x1 data offset when present.
    let flags: u32 = 0x0000_0700 | u32::from(run.offset.is_some());
    let mut p = flags.to_be_bytes().to_vec();
    p.extend_from_slice(&u32::try_from(run.samples.len()).unwrap().to_be_bytes());
    if let Some(rel) = run.offset {
        let abs = i32::try_from(i64::try_from(moof_len).unwrap() + 8 + rel).unwrap();
        p.extend_from_slice(&abs.to_be_bytes());
    }
    for (d, n, sync) in &run.samples {
        p.extend_from_slice(&d.to_be_bytes());
        p.extend_from_slice(&n.to_be_bytes());
        let f: u32 = if *sync { 0x0200_0000 } else { 0x0101_0000 };
        p.extend_from_slice(&f.to_be_bytes());
    }
    p
}

/// moof(mfhd, traf(tfhd default-base-is-moof, tfdt v1, runs...)).
fn moof(seq: u32, tfdt: u64, runs: &[Run], moof_len: usize) -> Vec<u8> {
    let mut mfhd = vec![0u8; 4];
    mfhd.extend_from_slice(&seq.to_be_bytes());
    let mut tfhd = 0x0002_0000u32.to_be_bytes().to_vec();
    tfhd.extend_from_slice(&1u32.to_be_bytes());
    let mut tfdt_p = vec![1u8, 0, 0, 0];
    tfdt_p.extend_from_slice(&tfdt.to_be_bytes());
    let mut traf = [bx(b"tfhd", &tfhd), bx(b"tfdt", &tfdt_p)].concat();
    for r in runs {
        traf.extend_from_slice(&bx(b"trun", &trun_payload(r, moof_len)));
    }
    bx(b"moof", &[bx(b"mfhd", &mfhd), bx(b"traf", &traf)].concat())
}

/// moof + `between` + mdat of `mdat_payload` bytes.
fn fragment_raw(seq: u32, tfdt: u64, runs: &[Run], between: &[u8], mdat_payload: usize) -> Vec<u8> {
    let len = moof(seq, tfdt, runs, 0).len();
    let m = moof(seq, tfdt, runs, len);
    assert_eq!(m.len(), len);
    [m, between.to_vec(), bx(b"mdat", &vec![0xab; mdat_payload])].concat()
}

/// One fragment of one sync sample of `ticks`, 16 bytes of sample data.
fn fragment(seq: u32, tfdt: u64, ticks: u32) -> Vec<u8> {
    let run = Run {
        offset: Some(0),
        samples: vec![(ticks, 16, true)],
    };
    fragment_raw(seq, tfdt, &[run], &[], 16)
}

/// A segment of fragments with the given durations, contiguous `tfdt` from `tfdt0`.
fn segment(tfdt0: u64, durations: &[u32]) -> Vec<u8> {
    let mut out = init();
    let mut t = tfdt0;
    for (i, d) in durations.iter().enumerate() {
        out.extend_from_slice(&fragment(u32::try_from(i).unwrap() + 1, t, *d));
        t += u64::from(*d);
    }
    out
}

fn table(bytes: &[u8], at: i64) -> SegmentFragments {
    SegmentFragments {
        started_at_ms: at,
        table: fragment_table(&mut SliceSource(bytes), None).unwrap(),
    }
}

fn walk(bytes: &[u8]) -> Result<(), Mp4BoxError> {
    fragment_table(&mut SliceSource(bytes), None).map(|_| ())
}

fn limits() -> ClipLimits {
    ClipLimits::default()
}

fn range(from_ms: i64, to_ms: i64) -> ClipRange {
    ClipRange { from_ms, to_ms }
}

/// The tfdt of every fragment of a cut clip, and their durations.
fn timeline(out: &[u8]) -> Vec<(u64, u64)> {
    fragment_table(&mut SliceSource(out), None)
        .unwrap()
        .fragments
        .iter()
        .map(|f| (f.tfdt, f.duration_ticks))
        .collect()
}

// ---------------------------------------------------------------- segment-start ties

/// Two distinct segments (different media) with the same `started_at_ms`. The recorder's key
/// allocator never hands out a key twice per camera, so a tie is a caller bug (a segment listed
/// twice); it must be refused, never duplicated or reordered.
#[test]
fn two_distinct_segments_with_the_same_start_are_refused() {
    let a = segment(0, &[90_000, 90_000]);
    let b = segment(180_000, &[90_000, 90_000]);
    let segs = [table(&a, T0), table(&b, T0)];
    assert_eq!(
        plan_clip(&segs, range(T0, T0 + 3_500), &limits()),
        Err(ClipError::OutOfOrder { segment: 1 })
    );
    // One millisecond later is a valid (heavily overlapping) order.
    let segs = [table(&a, T0), table(&b, T0 + 1)];
    let p = plan_clip(&segs, range(T0, T0 + 3_500), &limits()).unwrap();
    assert_eq!(p.segment_map().len(), 2);
}

/// A tie between segments that are not both included is not compared: the first segment ends
/// before the range, so only the second contributes.
#[test]
fn a_start_tie_with_a_segment_outside_the_range_is_not_an_error() {
    let a = segment(0, &[90]); // 1 ms long, ends before the range
    let b = segment(0, &[90_000, 90_000]);
    let segs = [table(&a, T0), table(&b, T0)];
    let p = plan_clip(&segs, range(T0 + 500, T0 + 1_500), &limits()).unwrap();
    assert!(p.copies().iter().all(|c| c.segment == 1));
}

// ---------------------------------------------------------------- wall clock steps back

/// The host clock steps back 3 ms between two contiguous segments: B "starts" 3 ms before A's
/// computed end. Accepted, and the output timeline is contiguous with the exact total duration.
#[test]
fn a_clock_step_back_of_a_few_ms_between_segments_is_cut_contiguously() {
    let a = segment(0, &[90_000, 90_000, 90_000]);
    let b = segment(270_000, &[90_000, 90_000]);
    let a_end = T0 + 3_000;
    for step in [1i64, 3, 999, 2_999] {
        let segs = [table(&a, T0), table(&b, a_end - step)];
        let lim = limits();
        let p = plan_clip(&segs, range(T0 + 1_500, a_end + 1_500), &lim)
            .unwrap_or_else(|e| panic!("step {step}: {e:?}"));
        assert_eq!(p.segment_map().len(), 2, "step {step}");
        let out = wardenlens_core::clip::apply_plan(&p, &lim, &[&a, &b]).unwrap();
        let t = timeline(&out);
        let mut at = 0;
        for (tfdt, d) in &t {
            assert_eq!(*tfdt, at, "step {step}: tfdt not contiguous");
            at += d;
        }
        assert_eq!(at, p.header().total_ticks);
        assert!(p.end_ms() >= p.start_ms(), "step {step}");
        // The segment map's media offsets never go backwards.
        let map = p.segment_map();
        assert!(map[1].media_offset_ms >= map[0].media_offset_ms);
    }
}

/// A step back to at or before the previous segment's start cannot be told from a reversed
/// listing; it is refused by name rather than spliced backwards.
#[test]
fn a_clock_step_back_past_the_previous_start_is_refused() {
    let a = segment(0, &[90_000, 90_000, 90_000]);
    let b = segment(270_000, &[90_000, 90_000]);
    for b_at in [T0, T0 - 1, T0 - 60_000] {
        let segs = [table(&a, T0), table(&b, b_at)];
        // A range that both segments overlap in wall time.
        let got = plan_clip(&segs, range(T0 - 60_000, T0 + 60_000), &limits());
        assert_eq!(
            got,
            Err(ClipError::OutOfOrder { segment: 1 }),
            "b at {b_at}"
        );
    }
}

// ---------------------------------------------------------------- the zero-sample run skip

/// A zero-sample first run with no offset holds nothing: the next run (with an offset) is placed
/// normally, and a next run with no offset still starts at the moof (outside the mdat).
#[test]
fn a_leading_empty_run_does_not_move_the_cursor() {
    let empty = || Run {
        offset: None,
        samples: vec![],
    };
    let with_offset = [
        empty(),
        Run {
            offset: Some(0),
            samples: vec![(90_000, 16, true)],
        },
    ];
    let t = fragment_table(
        &mut SliceSource(&[init(), fragment_raw(1, 0, &with_offset, &[], 16)].concat()),
        None,
    )
    .unwrap();
    assert!(
        t.fragments[0].first_sample_sync,
        "sync from the first non-empty run"
    );
    assert_eq!(t.fragments[0].sample_count, 1);
    let without = [
        empty(),
        Run {
            offset: None,
            samples: vec![(90_000, 16, true)],
        },
    ];
    assert_eq!(
        walk(&[init(), fragment_raw(1, 0, &without, &[], 16)].concat()),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
}

/// An empty run with no offset in the middle: the cursor stays at the end of the run before it,
/// so the run after it is bounded by exactly the remaining mdat bytes.
#[test]
fn an_empty_run_between_runs_keeps_the_cursor() {
    let mk = |last: u32| {
        let runs = [
            Run {
                offset: Some(0),
                samples: vec![(45_000, 10, true)],
            },
            Run {
                offset: None,
                samples: vec![],
            },
            Run {
                offset: None,
                samples: vec![(45_000, last, false)],
            },
        ];
        walk(&[init(), fragment_raw(1, 0, &runs, &[], 16)].concat())
    };
    assert_eq!(mk(6), Ok(()));
    assert_eq!(mk(7), Err(Mp4BoxError::SampleDataOutsideMdat));
}

/// A first run with samples of zero bytes and no offset places nothing; its samples still count
/// (frames and ticks) and the next run is checked from the moof start (cursor unmoved).
#[test]
fn a_leading_run_of_zero_byte_samples_counts_but_places_nothing() {
    let runs = [
        Run {
            offset: None,
            samples: vec![(1_000, 0, true)],
        },
        Run {
            offset: Some(0),
            samples: vec![(89_000, 16, false)],
        },
    ];
    let t = fragment_table(
        &mut SliceSource(&[init(), fragment_raw(1, 0, &runs, &[], 16)].concat()),
        None,
    )
    .unwrap();
    let f = t.fragments[0];
    assert_eq!((f.sample_count, f.duration_ticks), (2, 90_000));
    assert!(f.first_sample_sync);
    let runs = [
        Run {
            offset: None,
            samples: vec![(1_000, 0, true)],
        },
        Run {
            offset: None,
            samples: vec![(89_000, 1, false)],
        },
    ];
    assert_eq!(
        walk(&[init(), fragment_raw(1, 0, &runs, &[], 16)].concat()),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
}

// ---------------------------------------------------------------- selection under overlap

/// B overlaps A by 5 ms of wall time. A range that starts inside the overlap but after A's last
/// fragment's floored start still begins at A's last fragment (it overlaps `from`), and the clip
/// carries every fragment of both, once each.
#[test]
fn a_range_starting_inside_a_boundary_overlap_takes_each_fragment_once() {
    let a = segment(0, &[90_000, 90_000]);
    let b = segment(180_000, &[90_000, 90_000]);
    let segs = [table(&a, T0), table(&b, T0 + 1_995)];
    // Controller ruling #306 r4: an overlap inside the tolerance places B at A's end (T0+2000),
    // so B's second fragment starts at T0+3000; `to` is T0+3001 to keep it in the range.
    let p = plan_clip(&segs, range(T0 + 1_997, T0 + 3_001), &limits()).unwrap();
    let picked: Vec<(usize, u64)> = p
        .copies()
        .iter()
        .map(|c| (c.segment, c.entry.offset))
        .collect();
    let mut dedup = picked.clone();
    dedup.dedup();
    assert_eq!(picked, dedup);
    assert_eq!(p.copies()[0].segment, 0);
    assert_eq!(p.copies().len(), 3);
    assert_eq!(p.header().total_ticks, 270_000);
}

/// The host clock steps back 2.5 s between two contiguous segments (the recorder records such a
/// key with `stepped_back`). The clip is cut, but its wall-time headers must still describe a
/// non-negative interval: `Wardenlens-Clip-End-Ms` before `Wardenlens-Clip-Start-Ms` is not a
/// range a client can use.
#[test]
fn a_seconds_long_clock_step_back_never_gives_an_end_before_the_start() {
    let a = segment(0, &[90_000, 90_000, 90_000]);
    let b = segment(270_000, &[90_000]);
    // A spans T0..T0+3000; B really follows it but is stamped 2.5 s early.
    let segs = [table(&a, T0), table(&b, T0 + 500)];
    let p = plan_clip(&segs, range(T0 + 2_500, T0 + 2_600), &limits()).unwrap();
    assert!(
        p.end_ms() >= p.start_ms(),
        "start {} end {} ({} ms long clip)",
        p.start_ms() - T0,
        p.end_ms() - T0,
        p.header().total_ticks / 90
    );
}
