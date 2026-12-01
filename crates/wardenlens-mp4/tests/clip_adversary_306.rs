//! Adversarial tests for the clip cutter over segments from the real writer (ticket #306):
//! a closed segment carries its own duration in `mvhd` and `mehd`; the clip must replace both.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; a panic is a failing test"
)]

use wardenlens_core::clip::{ClipRange, SegmentFragments, apply_plan, plan_clip};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{SliceSource, fragment_table, summarize};
use wardenlens_mp4::{Fragment, H264Params, Sample, init_segment};

const SPS: [u8; 24] = [
    0x67, 0x64, 0x00, 0x0c, 0xac, 0xb4, 0x0a, 0x0c, 0xfc, 0xf8, 0x08, 0x80, 0x00, 0x00, 0x03, 0x00,
    0x80, 0x00, 0x00, 0x19, 0x07, 0x8a, 0x15, 0x50,
];
const PPS: [u8; 5] = [0x68, 0xef, 0x06, 0x72, 0xc0];
const T0: i64 = 1_700_000_000_000;

fn nal(tag: u8) -> Vec<u8> {
    let mut v = 40u32.to_be_bytes().to_vec();
    v.push(tag);
    v.resize(44, 0xaa);
    v
}

/// A closed segment of `n` 1 s GOPs (25 frames of 3600 ticks), with the recorder's duration
/// patch applied; returns the bytes and the two patched offsets.
fn closed_segment(n: u32) -> (Vec<u8>, usize, usize) {
    let init = init_segment(&H264Params::new(&SPS, &PPS).unwrap()).unwrap();
    let mut file = init.bytes().to_vec();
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
    let patch = init.duration_patch(u64::from(n) * 90_000).unwrap();
    let mv = usize::try_from(patch.mvhd_offset).unwrap();
    let me = usize::try_from(patch.mehd_offset).unwrap();
    file[mv..mv + 4].copy_from_slice(&patch.mvhd_value);
    file[me..me + 8].copy_from_slice(&patch.mehd_value);
    (file, mv, me)
}

#[test]
fn a_clip_of_a_closed_segment_carries_the_clip_duration_not_the_segments() {
    let (a, mv, me) = closed_segment(6);
    let (b, _, _) = closed_segment(6);
    let segs = [
        SegmentFragments {
            started_at_ms: T0,
            table: fragment_table(&mut SliceSource(&a), None).unwrap(),
        },
        SegmentFragments {
            started_at_ms: T0 + 6000,
            table: fragment_table(&mut SliceSource(&b), None).unwrap(),
        },
    ];
    let limits = ClipLimits::default();
    // A#4, A#5, B#0: 3 s.
    let plan = plan_clip(
        &segs,
        ClipRange {
            from_ms: T0 + 4200,
            to_ms: T0 + 6100,
        },
        &limits,
    )
    .unwrap();
    let out = apply_plan(&plan, &limits, &[&a, &b]).unwrap();
    let mvhd = u32::from_be_bytes(out[mv..mv + 4].try_into().unwrap());
    let mehd = u64::from_be_bytes(out[me..me + 8].try_into().unwrap());
    assert_eq!(mvhd, 270_000);
    assert_eq!(mehd, 270_000);
    let s = summarize(&mut SliceSource(&out)).unwrap();
    assert_eq!((s.duration_ms, s.frame_count), (3000, 75));
    // The sample bytes are the source's: the first mdat payload of the clip is A#4's.
    let t = fragment_table(&mut SliceSource(&out), None).unwrap();
    let src = fragment_table(&mut SliceSource(&a), None).unwrap();
    let o = &t.fragments[0];
    let i = &src.fragments[4];
    let ob = usize::try_from(o.offset + o.moof_len).unwrap();
    let ib = usize::try_from(i.offset + i.moof_len).unwrap();
    let n = usize::try_from(i.mdat_len).unwrap();
    assert_eq!(out[ob..ob + n], a[ib..ib + n]);
}
