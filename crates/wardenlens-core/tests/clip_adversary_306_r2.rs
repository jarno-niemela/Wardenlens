//! Adversarial tests for the clip cutter, round 2 (ticket #306, ADR 0008 section 10).
//!
//! Byte builders are written from the ISO BMFF layout, not from `core::mp4box` (TEST-8). The
//! segment start times in the boundary tests come from the real `Segmenter`, so they are what the
//! index will hold: the wall-clock **arrival** of a segment's first frame.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    reason = "integration-test helpers over synthetic data; a panic is a failing test"
)]

use wardenlens_core::clip::{ClipError, ClipRange, SegmentFragments, plan_clip};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{Mp4BoxError, SliceSource, fragment_table};
use wardenlens_core::recording::{Decision, FrameMeta, SegmentConfig, Segmenter};
use wardenlens_core::time::UnixMs;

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

// ---------------------------------------------------------------- real segment start times

/// Feed `frames` frames of 3600 ticks (25 fps), a keyframe every 25 frames, to the real
/// segmenter; `arrival(i)` is frame `i`'s wall-clock arrival. Returns the `started_at_ms` of every
/// segment and the frame index each one starts at.
fn segment_starts(target_secs: u32, frames: u32, arrival: impl Fn(u32) -> i64) -> Vec<(i64, u32)> {
    let mut s = Segmenter::new(
        "cam".parse().unwrap(),
        SegmentConfig::new(target_secs, 1 << 30).unwrap(),
    );
    let mut starts = Vec::new();
    for i in 0..frames {
        let f = FrameMeta::new(
            i % 25 == 0,
            i.wrapping_mul(3600),
            UnixMs::new(arrival(i)).unwrap(),
            1000,
        );
        let p = s.push(f);
        if p.decision == Decision::StartNew {
            starts.push((arrival(i), i));
        }
        if let Some(rec) = p.closed {
            // The record holds exactly the arrival the segment started at.
            assert_eq!(rec.started_at_ms.as_i64(), starts[starts.len() - 2].0);
        }
    }
    starts
}

/// Two back-to-back segments with one-GOP (25 frames, 1 s) fragments, cut where the segmenter
/// cut them; returns the bytes and the plan inputs.
fn two_real_segments(starts: &[(i64, u32)]) -> (Vec<Vec<u8>>, Vec<SegmentFragments>) {
    let (a_at, a_first) = starts[0];
    let (b_at, b_first) = starts[1];
    let gops_a = (b_first - a_first) / 25;
    let a = segment(0, &vec![90_000; usize::try_from(gops_a).unwrap()]);
    let b = segment(u64::from(b_first) * 3600, &[90_000; 5]);
    let segs = vec![table(&a, a_at), table(&b, b_at)];
    (vec![a, b], segs)
}

/// The keyframe that opened segment A was delayed 30 ms by the network (a keyframe is the largest
/// frame of the GOP); the one that opened B arrived on time. The media is contiguous: B's first
/// sample starts exactly where A's last one ends. The ms-floored overlap check sees A's media end
/// (A's arrival + media length) 30 ms after B's arrival and refuses the clip.
#[test]
fn a_clip_across_a_segment_boundary_survives_first_frame_arrival_jitter() {
    let starts = segment_starts(10, 26 * 25, |i| {
        T0 + i64::from(i) * 40 + if i == 0 { 30 } else { 0 }
    });
    assert!(starts.len() >= 2, "the segmenter cut no second segment");
    let (_, segs) = two_real_segments(&starts);
    let boundary = starts[1].0;
    let plan = plan_clip(
        &segs,
        ClipRange {
            from_ms: boundary - 1500,
            to_ms: boundary + 1500,
        },
        &ClipLimits::default(),
    );
    let plan = plan.unwrap_or_else(|e| {
        panic!("contiguous recording across a segment boundary refused: {e:?} ({e})")
    });
    assert_eq!(plan.segment_map().len(), 2);
}

/// No jitter at all, but the camera's 90 kHz clock runs 100 ppm fast against the host clock (a
/// common crystal tolerance): over a 60 s segment the media is 6 ms longer than the wall time it
/// took to arrive, so every segment boundary looks like a 6 ms overlap.
#[test]
fn a_clip_across_a_segment_boundary_survives_100_ppm_camera_clock_drift() {
    // Wall ms of frame i: 40 ms per frame on the camera clock, 0.01 % faster in wall terms.
    let starts = segment_starts(60, 62 * 25, |i| {
        T0 + i64::from(i) * 40 - i64::from(i) * 40 / 10_000
    });
    assert!(starts.len() >= 2, "the segmenter cut no second segment");
    let (_, segs) = two_real_segments(&starts);
    let boundary = starts[1].0;
    let plan = plan_clip(
        &segs,
        ClipRange {
            from_ms: boundary - 1500,
            to_ms: boundary + 1500,
        },
        &ClipLimits::default(),
    );
    let plan = plan.unwrap_or_else(|e| {
        panic!("contiguous recording across a segment boundary refused: {e:?} ({e})")
    });
    assert_eq!(plan.segment_map().len(), 2);
}

/// The same, with the drift the other way (the host clock is fast): a 6 ms gap, which must be
/// accepted. This one passes; it pins that the failure above is the direction of the drift.
#[test]
fn a_clip_across_a_segment_boundary_with_a_slow_camera_clock_is_cut() {
    let starts = segment_starts(60, 62 * 25, |i| {
        T0 + i64::from(i) * 40 + i64::from(i) * 40 / 10_000
    });
    let (bytes, segs) = two_real_segments(&starts);
    let boundary = starts[1].0;
    let limits = ClipLimits::default();
    let plan = plan_clip(
        &segs,
        ClipRange {
            from_ms: boundary - 1500,
            to_ms: boundary + 1500,
        },
        &limits,
    )
    .unwrap();
    assert_eq!(plan.segment_map().len(), 2);
    let refs: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
    let out = wardenlens_core::clip::apply_plan(&plan, &limits, &refs).unwrap();
    assert!(walk(&out).is_ok());
}

// ---------------------------------------------------------------- the order check's tolerance

/// A segment whose only fragment is shorter than 1 ms (89 ticks), listed twice. The second copy
/// starts in the same millisecond the first ended, so the floored check lets it through and the
/// clip holds the same media twice.
#[test]
fn a_sub_millisecond_segment_listed_twice_is_not_duplicated() {
    let a = segment(0, &[89]);
    let segs = [table(&a, T0), table(&a, T0)];
    let got = plan_clip(
        &segs,
        ClipRange {
            from_ms: T0,
            to_ms: T0 + 10,
        },
        &ClipLimits::default(),
    );
    match got {
        Err(ClipError::OutOfOrder { segment: 1 }) => {}
        Ok(p) => panic!(
            "duplicate accepted: {} copies from segments {:?}",
            p.copies().len(),
            p.copies().iter().map(|c| c.segment).collect::<Vec<_>>()
        ),
        Err(e) => panic!("unexpected {e:?}"),
    }
}

// ---------------------------------------------------------------- the mdat-extent check

/// ISO 14496-12 8.8.8: a run with no data offset that is the first run of its track fragment
/// starts at the base data offset, which with `default-base-is-moof` is the first byte of the
/// `moof`. Its samples therefore lie in the `moof`, not in the `mdat`.
#[test]
fn a_first_run_without_a_data_offset_starts_at_the_moof_and_is_outside_the_mdat() {
    let run = Run {
        offset: None,
        samples: vec![(90_000, 16, true)],
    };
    let bytes = [init(), fragment_raw(1, 0, &[run], &[], 16)].concat();
    assert_eq!(walk(&bytes), Err(Mp4BoxError::SampleDataOutsideMdat));
}

/// A box between the `moof` and its `mdat`: refused (the copy takes `moof` + `mdat` only).
#[test]
fn a_box_between_moof_and_mdat_is_refused() {
    let run = Run {
        offset: Some(8),
        samples: vec![(90_000, 16, true)],
    };
    let free = bx(b"free", &[0; 0]);
    let bytes = [init(), fragment_raw(1, 0, &[run], &free, 16)].concat();
    assert!(walk(&bytes).is_err());
}

/// Two runs: the second has an explicit offset before the mdat payload, or past it.
#[test]
fn a_later_run_with_an_explicit_offset_is_checked_too() {
    let mk = |second: i64, size: u32| {
        let runs = [
            Run {
                offset: Some(0),
                samples: vec![(45_000, 8, true)],
            },
            Run {
                offset: Some(second),
                samples: vec![(45_000, size, false)],
            },
        ];
        walk(&[init(), fragment_raw(1, 0, &runs, &[], 16)].concat())
    };
    assert!(mk(8, 8).is_ok());
    assert_eq!(mk(-1, 8), Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(mk(-9, 1), Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(mk(9, 8), Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(mk(16, 0), Ok(()));
    assert_eq!(mk(17, 0), Err(Mp4BoxError::SampleDataOutsideMdat));
}

/// Several runs with no data offset continue one after the other; the last byte is the limit.
#[test]
fn runs_without_offsets_after_the_first_continue_from_the_cursor() {
    let mk = |sizes: &[u32]| {
        let mut runs = vec![Run {
            offset: Some(0),
            samples: vec![(1, 0, true)],
        }];
        for s in sizes {
            runs.push(Run {
                offset: None,
                samples: vec![(1, *s, false)],
            });
        }
        walk(&[init(), fragment_raw(1, 0, &runs, &[], 16)].concat())
    };
    assert!(mk(&[5, 5, 6]).is_ok());
    assert_eq!(mk(&[5, 5, 7]), Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(
        mk(&[u32::MAX, u32::MAX]),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
}
