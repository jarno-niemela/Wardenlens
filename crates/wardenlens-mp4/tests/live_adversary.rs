//! Adversary tests for the live writer (PR #398, ticket #298).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    reason = "test code on synthetic data; panics are failures"
)]

use proptest::prelude::*;
use wardenlens_mp4::{
    H264Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, MAX_SAMPLE_LEN, Mp4Error,
};

const SPS: [u8; 24] = [
    0x67, 0x64, 0x00, 0x0c, 0xac, 0xb4, 0x0a, 0x0c, 0xfc, 0xf8, 0x08, 0x80, 0x00, 0x00, 0x03, 0x00,
    0x80, 0x00, 0x00, 0x19, 0x07, 0x8a, 0x15, 0x50,
];
const PPS: [u8; 5] = [0x68, 0xef, 0x06, 0x72, 0xc0];
const SPS2: [u8; 7] = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
const PPS2: [u8; 4] = [0x68, 0xce, 0x38, 0x80];
const T: u64 = 3600;

fn p1() -> H264Params {
    H264Params::new(&SPS, &PPS).unwrap()
}
fn p2() -> H264Params {
    H264Params::new(&SPS2, &PPS2).unwrap()
}

fn avcc(tag: u8, n: usize) -> Vec<u8> {
    let mut v = u32::try_from(n).unwrap().to_be_bytes().to_vec();
    v.push(tag);
    v.resize(4 + n, 0xaa);
    v
}

fn fr<'a>(data: &'a [u8], key: bool, dts: u64, params: Option<&'a H264Params>) -> LiveFrame<'a> {
    LiveFrame {
        data,
        is_sync: key,
        dts,
        params,
    }
}

fn frags(out: &[LiveOutput]) -> Vec<LiveFragment> {
    out.iter()
        .filter_map(|o| match o {
            LiveOutput::Fragment(f) => Some(f.clone()),
            LiveOutput::Init(_) => None,
        })
        .collect()
}

/// A consumer that appends every fragment to one MSE source buffer, resetting only on an
/// `Init` output (the only epoch signal the API gives for a parameter change): within one
/// init, `tfdt` must never go backwards and `mfhd` must keep increasing.
#[test]
fn params_flapping_back_never_restarts_the_timeline_without_an_init() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let k = avcc(0x65, 12);
        let p = avcc(0x41, 12);
        let mut out = Vec::new();
        out.extend(w.push(&fr(&k, true, 100 * T, None)).unwrap());
        for i in 101..110 {
            out.extend(w.push(&fr(&p, false, i * T, None)).unwrap());
        }
        out.extend(w.push(&fr(&k, true, 110 * T, None)).unwrap());
        // A non-keyframe carries B, then the next one carries A again (camera flaps).
        out.extend(w.push(&fr(&p, false, 111 * T, Some(&b))).unwrap());
        out.extend(w.push(&fr(&p, false, 112 * T, Some(&a))).unwrap());
        out.extend(w.push(&fr(&k, true, 113 * T, None)).unwrap());
        for i in 114..118 {
            out.extend(w.push(&fr(&p, false, i * T, None)).unwrap());
        }
        out.extend(w.push(&fr(&k, true, 118 * T, None)).unwrap());
        let mut last: Option<(u32, u64)> = None;
        for o in &out {
            match o {
                LiveOutput::Init(_) => last = None,
                LiveOutput::Fragment(f) => {
                    if let Some((seq, tfdt)) = last {
                        assert!(
                            f.sequence > seq && f.tfdt > tfdt,
                            "{mode:?}: fragment seq {} tfdt {} follows seq {seq} tfdt {tfdt} \
                             with no Init between: the epoch restarted silently",
                            f.sequence,
                            f.tfdt
                        );
                    }
                    last = Some((f.sequence, f.tfdt));
                }
            }
        }
    }
}

/// `init()` is documented as "the init segment of the current (or next, if none is running)
/// epoch". After a non-keyframe brings new parameters the epoch has ended, and the next one
/// will use those parameters.
#[test]
fn init_reports_the_next_epochs_segment_after_a_pending_change() {
    let (a, b) = (p1(), p2());
    let mut w = LiveWriter::new(&a, LiveMode::All).unwrap();
    let k = avcc(0x65, 12);
    let p = avcc(0x41, 12);
    w.push(&fr(&k, true, 0, None)).unwrap();
    w.push(&fr(&p, false, T, None)).unwrap();
    w.push(&fr(&p, false, 2 * T, Some(&b))).unwrap();
    let pending_view = w.init().clone();
    let out = w.push(&fr(&k, true, 3 * T, None)).unwrap();
    let new_init = out
        .iter()
        .find_map(|o| match o {
            LiveOutput::Init(i) => Some(i.clone()),
            LiveOutput::Fragment(_) => None,
        })
        .unwrap();
    assert_eq!(
        pending_view, new_init,
        "init() between the change and the keyframe must be the next epoch's"
    );
}

/// A single hostile timestamp jump of more than 2^32 ticks (13.25 h) must not wedge the
/// writer. Ruling: a non-key frame beyond `MAX_GAP_TICKS` is refused with `StepTooLarge` and no
/// state change (a keyframe there would start a new epoch); after `end_epoch` the next keyframe resumes.
#[test]
fn one_huge_dts_jump_does_not_wedge_all_mode_forever() {
    let mut w = LiveWriter::new(&p1(), LiveMode::All).unwrap();
    let k = avcc(0x65, 12);
    let p = avcc(0x41, 12);
    w.push(&fr(&k, true, 0, None)).unwrap();
    let far = u64::from(u32::MAX) + 10;
    assert!(matches!(
        w.push(&fr(&p, false, far, None)),
        Err(Mp4Error::StepTooLarge { .. })
    ));
    w.end_epoch().unwrap();
    // The source keeps going at the new time base; frames before the keyframe are dropped.
    for i in 1..50 {
        assert_eq!(
            w.push(&fr(&p, false, far + i * T, None)).unwrap(),
            Vec::new()
        );
    }
    // The keyframe at i = 50 starts the epoch: Init first, then the seq-1 fragment at tfdt 0.
    let out = w.push(&fr(&k, true, far + 50 * T, None)).unwrap();
    assert!(matches!(out.as_slice(), [LiveOutput::Init(_)]));
    let out = w.push(&fr(&p, false, far + 51 * T, None)).unwrap();
    let f = frags(&out);
    assert_eq!((f[0].sequence, f[0].tfdt), (1, 0));
}

#[test]
fn au_offset_points_at_the_access_unit_in_every_output_path() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let mut sent: Vec<Vec<u8>> = Vec::new();
        let mut got = Vec::new();
        for i in 0..20u64 {
            let key = i % 5 == 0;
            let d = avcc(
                if key { 0x65 } else { 0x41 },
                7 + usize::try_from(i).unwrap(),
            );
            let par = if i == 12 { Some(&b) } else { None };
            got.extend(frags(&w.push(&fr(&d, key, i * T, par)).unwrap()));
            sent.push(d);
        }
        got.extend(w.end_epoch().unwrap());
        assert_ne!(got.len(), 0);
        for f in &got {
            let au = &f.bytes[f.au_offset..];
            assert!(sent.iter().any(|s| s == au), "{mode:?}: au_offset wrong");
            assert_eq!(f.au_offset, 108, "{mode:?}: one-sample moof+mdat header");
        }
    }
}

#[test]
fn a_cap_sized_keyframe_fits_the_adr_outbound_bound_in_both_modes() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let big = avcc(0x65, MAX_SAMPLE_LEN - 4);
        let mut got = frags(&w.push(&fr(&big, true, 0, None)).unwrap());
        got.extend(w.end_epoch().unwrap());
        assert_eq!(got.len(), 1);
        assert!(got[0].bytes.len() <= MAX_SAMPLE_LEN + 4096);
        let over = avcc(0x65, MAX_SAMPLE_LEN - 3);
        assert!(matches!(
            w.push(&fr(&over, true, T, None)),
            Err(Mp4Error::SampleTooLarge { .. })
        ));
    }
}

#[test]
fn keyframes_clamp_boundaries_are_exact() {
    // Gaps up to MAX_GAP_TICKS keep the epoch and are clamped to 5 s.
    let k = avcc(0x65, 10);
    for (gap, want) in [
        (1u64, 45_000u32),
        (44_999, 45_000),
        (45_000, 45_000),
        (45_001, 45_001),
        (449_999, 449_999),
        (450_000, 450_000),
        (450_001, 450_000),
        (900_000, 450_000),
    ] {
        let mut w = LiveWriter::new(&p1(), LiveMode::Keyframes).unwrap();
        w.push(&fr(&k, true, 7, None)).unwrap();
        let f = frags(&w.push(&fr(&k, true, 7 + gap, None)).unwrap());
        assert_eq!(f[0].duration, want, "gap {gap}");
        assert_eq!(f[0].tfdt, gap);
    }
}

/// Oracle model of All mode for one epoch: frame i is emitted with duration dts[i+1]-dts[i],
/// tfdt dts[i]-dts[first key], sequence i+1; tfdt + duration is contiguous.
fn arb_frames() -> impl Strategy<Value = Vec<(bool, u64, u8)>> {
    prop::collection::vec((prop::bool::weighted(0.2), 1u64..20_000, 0u8..3), 1..60)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn all_mode_timeline_is_contiguous_and_sequence_dense(
        base in 0u64..(u64::MAX / 4),
        frames in arb_frames(),
    ) {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, LiveMode::All).unwrap();
        let mut dts = base;
        let mut out = Vec::new();
        for (key, step, pc) in &frames {
            dts += step;
            let d = avcc(if *key { 0x65 } else { 0x41 }, 9);
            let par = match pc { 1 => Some(&b), 2 => Some(&a), _ => None };
            out.extend(w.push(&fr(&d, *key, dts, par)).unwrap());
        }
        out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
        // Split into runs at each sequence == 1 (epoch start) and check each run.
        let fs = frags(&out);
        let mut prev: Option<&LiveFragment> = None;
        for f in &fs {
            if f.sequence == 1 {
                prop_assert_eq!(f.tfdt, 0);
                prop_assert!(f.is_sync, "epoch must start at a keyframe");
            } else {
                let p = prev.unwrap();
                prop_assert_eq!(f.sequence, p.sequence + 1);
                prop_assert_eq!(f.tfdt, p.tfdt + u64::from(p.duration));
            }
            prop_assert!(f.duration > 0);
            prev = Some(f);
        }
    }

    #[test]
    fn errors_leave_state_unchanged_against_a_twin(
        frames in arb_frames(),
        bad_at in 0usize..60,
        kind in 0u8..4,
    ) {
        for mode in [LiveMode::All, LiveMode::Keyframes] {
            let (a, b) = (p1(), p2());
            let mut w = LiveWriter::new(&a, mode).unwrap();
            let mut twin = LiveWriter::new(&a, mode).unwrap();
            let mut dts = 1_000u64;
            for (i, (key, step, pc)) in frames.iter().enumerate() {
                dts += step;
                let d = avcc(if *key { 0x65 } else { 0x41 }, 9);
                let par = match pc { 1 => Some(&b), 2 => Some(&a), _ => None };
                if i == bad_at {
                    let bad_data = [0u8, 0, 0, 9, 1];
                    let empty: [u8; 0] = [];
                    let bad = match kind {
                        0 => fr(&bad_data, *key, dts, par),
                        1 => fr(&empty, *key, dts, par),
                        2 => fr(&d, *key, 0, None),
                        _ => fr(&d, *key, dts - step, None),
                    };
                    if let Ok(o) = w.push(&bad) {
                        prop_assert_eq!(o, twin.push(&bad).unwrap());
                    }
                }
                let x = w.push(&fr(&d, *key, dts, par));
                let y = twin.push(&fr(&d, *key, dts, par));
                prop_assert_eq!(x.unwrap(), y.unwrap());
            }
            prop_assert_eq!(w.end_epoch().unwrap(), twin.end_epoch().unwrap());
        }
    }
}
