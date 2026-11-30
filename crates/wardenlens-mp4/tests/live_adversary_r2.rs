//! Round-2 adversary tests for the live writer (PR #398, ticket #298): the params-vs-time check
//! ordering, the first-epoch `Init`, and the writer fed by the real `MediaClock`.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    clippy::assert_is_empty,
    reason = "test code on synthetic data; panics are failures"
)]

use proptest::prelude::*;
use wardenlens_core::recording::MediaClock;
use wardenlens_mp4::{
    H264Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, MAX_GAP_TICKS, Mp4Error,
    init_segment,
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

fn inits(out: &[LiveOutput]) -> Vec<Vec<u8>> {
    out.iter()
        .filter_map(|o| match o {
            LiveOutput::Init(i) => Some(i.bytes().to_vec()),
            LiveOutput::Fragment(_) => None,
        })
        .collect()
}

/// A keyframe carrying new params skips the step checks; it must start a clean epoch (Init,
/// seq 1, tfdt 0) whatever its dts, and the next frame is step-checked against the new base.
#[test]
fn a_params_keyframe_with_hostile_dts_starts_a_clean_epoch_and_rebases_the_step_check() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        for hostile in [0u64, 5, u64::MAX - 10, 1 << 50] {
            let (a, b) = (p1(), p2());
            let mut w = LiveWriter::new(&a, mode).unwrap();
            let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
            w.push(&fr(&k, true, 1000 * T, None)).unwrap();
            w.push(&fr(&p, false, 1001 * T, None)).unwrap();
            let out = w.push(&fr(&k, true, hostile, Some(&b))).unwrap();
            let ins = inits(&out);
            assert_eq!(ins.len(), 1, "{mode:?} {hostile}: one Init");
            assert_eq!(ins[0], init_segment(&b).unwrap().bytes());
            // Init comes after any old-epoch flush.
            assert!(
                matches!(out.last(), Some(o) if matches!(o, LiveOutput::Init(_)) || mode == LiveMode::Keyframes)
            );
            // The step check now uses the hostile base.
            if hostile < u64::MAX - MAX_GAP_TICKS {
                let e = w
                    .push(&fr(&p, false, hostile + MAX_GAP_TICKS + 1, None))
                    .unwrap_err();
                assert!(
                    matches!(e, Mp4Error::StepTooLarge { .. }),
                    "{mode:?} {hostile}"
                );
                let ok = w.push(&fr(&p, false, hostile + 1, None)).unwrap();
                let mut got = frags(&out);
                got.extend(frags(&ok));
                got.extend(w.end_epoch().unwrap());
                let first_new = got.iter().find(|f| f.sequence == 1 && f.tfdt == 0).unwrap();
                assert!(first_new.is_sync);
            } else {
                // No forward room: anything at or below is refused, not wrapped.
                assert!(matches!(
                    w.push(&fr(&p, false, hostile, None)),
                    Err(Mp4Error::TimeNotIncreasing { .. })
                ));
            }
        }
    }
}

/// A non-keyframe carrying new params with a backward dts ends the epoch (no time error), and
/// the following keyframe, at a time before the old epoch, starts a new one with an Init.
#[test]
fn a_params_non_keyframe_with_backward_dts_ends_the_epoch_without_a_time_error() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&fr(&k, true, 100 * T, None)).unwrap();
        w.push(&fr(&p, false, 101 * T, None)).unwrap();
        let out = w.push(&fr(&p, false, 3, Some(&b))).unwrap();
        assert!(
            inits(&out).is_empty(),
            "{mode:?}: no Init before the keyframe"
        );
        assert_eq!(w.init().bytes(), init_segment(&b).unwrap().bytes());
        let out = w.push(&fr(&k, true, 7, None)).unwrap();
        assert_eq!(inits(&out).len(), 1, "{mode:?}");
        if mode == LiveMode::Keyframes {
            let f = frags(&out);
            assert_eq!((f[0].sequence, f[0].tfdt), (1, 0));
        } else {
            let f = w.end_epoch().unwrap().unwrap();
            assert_eq!((f.sequence, f.tfdt, f.duration), (1, 0, 3600));
        }
    }
}

/// A frame rejected for bad data must not take its params (nothing changes on error).
#[test]
fn a_rejected_frame_does_not_apply_its_params() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let k = avcc(0x65, 10);
        w.push(&fr(&k, true, 0, None)).unwrap();
        let bad = [0u8, 0, 0, 9, 0x65];
        assert!(w.push(&fr(&bad, true, T, Some(&b))).is_err());
        assert_eq!(w.init().bytes(), init_segment(&a).unwrap().bytes());
        // The epoch is still running: no Init, sequence continues.
        let out = w.push(&fr(&k, true, 2 * T, None)).unwrap();
        assert!(inits(&out).is_empty(), "{mode:?}");
        let f = frags(&out);
        assert_eq!(f[0].sequence, if mode == LiveMode::All { 1 } else { 2 });
    }
}

/// Before any epoch ran, a change is reflected by `init()`, and the first epoch announces
/// itself with an Init output carrying the changed params (ruling r3: every epoch, the first
/// included).
#[test]
fn params_before_the_first_keyframe_update_init_and_emit_init_output_for_the_first_epoch() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        assert!(w.push(&fr(&p, false, 0, Some(&b))).unwrap().is_empty());
        assert_eq!(w.init().bytes(), init_segment(&b).unwrap().bytes());
        let out = w.push(&fr(&k, true, T, None)).unwrap();
        assert_eq!(
            inits(&out),
            vec![init_segment(&b).unwrap().bytes().to_vec()],
            "{mode:?}: first epoch announces Init(p2)"
        );
        assert!(
            matches!(out.first(), Some(LiveOutput::Init(_))),
            "{mode:?}: Init comes before the epoch's fragments"
        );
        assert_eq!(w.init().bytes(), init_segment(&b).unwrap().bytes());
        // A second end/start does announce itself.
        w.end_epoch().unwrap();
        let out = w.push(&fr(&k, true, 2 * T, None)).unwrap();
        assert_eq!(
            inits(&out),
            vec![init_segment(&b).unwrap().bytes().to_vec()]
        );
    }
}

/// An `end_epoch` with nothing running, repeated, must not produce extra Inits or fragments.
#[test]
fn repeated_end_epoch_on_an_idle_writer_is_inert() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        for _ in 0..3 {
            assert!(w.end_epoch().unwrap().is_none());
        }
        let k = avcc(0x65, 10);
        let out = w.push(&fr(&k, true, 0, None)).unwrap();
        // Ruling r3: the first epoch announces itself too.
        assert_eq!(inits(&out).len(), 1, "{mode:?}: first epoch's Init");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    /// The documented contract: dts comes from `MediaClock`. Fed by the real clock from
    /// arbitrary RTP timestamps (wraps, jumps, repeats, backward steps), the writer never
    /// returns a time error, and each epoch's All-mode timeline is contiguous.
    #[test]
    fn the_writer_never_refuses_dts_from_the_real_media_clock(
        start in any::<u32>(),
        steps in prop::collection::vec(
            (prop_oneof![
                4 => 0u32..10_000,
                1 => any::<u32>(),
                1 => (u32::MAX - 200_000)..=u32::MAX,
            ], prop::bool::weighted(0.2)),
            1..120,
        ),
    ) {
        for mode in [LiveMode::All, LiveMode::Keyframes] {
            let mut w = LiveWriter::new(&p1(), mode).unwrap();
            let mut clock = MediaClock::default();
            let mut rtp = start;
            let mut out = Vec::new();
            for (step, key) in &steps {
                rtp = rtp.wrapping_add(*step);
                let dts = clock.push(rtp);
                let d = avcc(if *key { 0x65 } else { 0x41 }, 9);
                match w.push(&fr(&d, *key, dts, None)) {
                    Ok(o) => out.extend(o),
                    Err(e) => prop_assert!(false, "{:?}: clock dts {} refused: {:?}", mode, dts, e),
                }
            }
            out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
            let fs = frags(&out);
            for pair in fs.windows(2) {
                prop_assert_eq!(pair[1].sequence, pair[0].sequence + 1);
                if mode == LiveMode::All {
                    prop_assert_eq!(pair[1].tfdt, pair[0].tfdt + u64::from(pair[0].duration));
                } else {
                    prop_assert!(pair[1].tfdt > pair[0].tfdt);
                }
            }
        }
    }
}
