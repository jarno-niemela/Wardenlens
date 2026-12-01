//! The clip cutter over segments written by the real writer (`init_segment` + `Fragment::write`):
//! the fixtures in core's tests are hand-built, so this proves the two agree (ADR 0008 section 10).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; a panic is a failing test"
)]

use wardenlens_core::clip::{ClipRange, SegmentFragments, Truncation, apply_plan, plan_clip};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{SliceSource, fragment_table, summarize};
use wardenlens_mp4::{Fragment, H264Params, Sample, init_segment};

const SPS: [u8; 24] = [
    0x67, 0x64, 0x00, 0x0c, 0xac, 0xb4, 0x0a, 0x0c, 0xfc, 0xf8, 0x08, 0x80, 0x00, 0x00, 0x03, 0x00,
    0x80, 0x00, 0x00, 0x19, 0x07, 0x8a, 0x15, 0x50,
];
const PPS: [u8; 5] = [0x68, 0xef, 0x06, 0x72, 0xc0];
const SPS2: [u8; 7] = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
const PPS2: [u8; 4] = [0x68, 0xce, 0x38, 0x80];
const T0: i64 = 1_700_000_000_000;

/// One AVCC sample: a single NAL of 40 bytes whose first byte is `tag`.
fn nal(tag: u8) -> Vec<u8> {
    let mut v = 40u32.to_be_bytes().to_vec();
    v.push(tag);
    v.resize(44, 0xaa);
    v
}

/// A segment of `n` one-second GOPs of 25 frames (first frame sync), 3600-tick frames.
fn segment(sps: &[u8], pps: &[u8], n: u32) -> Vec<u8> {
    let mut file = init_segment(&H264Params::new(sps, pps).unwrap())
        .unwrap()
        .bytes()
        .to_vec();
    let sync = nal(0x65);
    let delta = nal(0x41);
    for g in 0..n {
        let samples: Vec<Sample<'_>> = (0..25)
            .map(|i| Sample {
                data: if i == 0 { &sync } else { &delta },
                duration: 3600,
                is_sync: i == 0,
            })
            .collect();
        Fragment::write(g + 1, u64::from(g) * 90_000, &samples, &mut file).unwrap();
    }
    file
}

fn table(bytes: &[u8], at: i64) -> SegmentFragments {
    SegmentFragments {
        started_at_ms: at,
        table: fragment_table(&mut SliceSource(bytes), None).unwrap(),
    }
}

#[test]
fn a_clip_over_two_written_segments_parses_and_matches() {
    let first = segment(&SPS, &PPS, 5);
    let second = segment(&SPS, &PPS, 5);
    let segs = [table(&first, T0), table(&second, T0 + 5000)];
    let limits = ClipLimits::default();
    // 3.5 s into A through 1.5 s into B: A#3, A#4, B#0, B#1.
    let range = ClipRange {
        from_ms: T0 + 3500,
        to_ms: T0 + 6500,
    };
    let plan = plan_clip(&segs, range, &limits).unwrap();
    assert_eq!(plan.copies().len(), 4);
    assert_eq!(plan.truncated(), None);
    let out = apply_plan(&plan, &limits, &[&first, &second]).unwrap();
    let summary = summarize(&mut SliceSource(&out)).unwrap();
    assert_eq!(summary.frame_count, 100);
    assert_eq!(summary.duration_ms, 4000);
    let parsed = fragment_table(&mut SliceSource(&out), None).unwrap();
    let tfdts: Vec<u64> = parsed.fragments.iter().map(|f| f.tfdt).collect();
    assert_eq!(tfdts, vec![0, 90_000, 180_000, 270_000]);
    assert!(parsed.fragments.iter().all(|f| f.first_sample_sync));
    assert_eq!(parsed.timescale, 90_000);
}

#[test]
fn a_different_sps_pps_ends_the_clip_at_the_change() {
    let a = segment(&SPS, &PPS, 2);
    let b = segment(&SPS2, &PPS2, 2);
    let segs = [table(&a, T0), table(&b, T0 + 2000)];
    let limits = ClipLimits::default();
    let plan = plan_clip(
        &segs,
        ClipRange {
            from_ms: T0,
            to_ms: T0 + 4000,
        },
        &limits,
    )
    .unwrap();
    assert_eq!(plan.copies().len(), 2);
    assert_eq!(plan.truncated(), Some(Truncation::CodecChange));
    assert!(plan.copies().iter().all(|c| c.segment == 0));
}
