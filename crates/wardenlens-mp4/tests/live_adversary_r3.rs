//! Round-3 adversary tests for the live writer (PR #398, ticket #298): Init at every epoch, the
//! ADR 0008 loss rule against the `StepTooLarge` bound, and a consumer oracle with errors.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    reason = "test code on synthetic data; panics are failures"
)]

use proptest::prelude::*;
use wardenlens_core::recording::{MAX_STEP_TICKS, MediaClock};
use wardenlens_mp4::{
    H264Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, MAX_SAMPLE_LEN,
    Mp4Error, init_segment,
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

/// ADR 0008 section 1, *Loss*: "a frame the tee could not charge, an oversize frame: the hub
/// drops frames until the next keyframe and **keeps the epoch**. The last frame published before
/// the loss spans the gap ... no reconnect." The live clock keeps counting media time through
/// the loss, so each clock step is at most 10 s but the gap between two *pushed* frames is up to
/// one GOP. A camera with a 15 s GOP (smart-codec / low night frame rate, common on NVR cameras)
/// that loses one P-frame early in the GOP leaves a 15 s gap. Here the loss is the writer's own
/// `SampleTooLarge` refusal of an oversize P-frame, which ADR 0008 lists as a loss.
#[test]
fn a_loss_spanning_a_long_gop_keeps_the_epoch_as_adr_0008_requires() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let mut clock = MediaClock::default();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        let huge = avcc(0x41, MAX_SAMPLE_LEN + 1);
        // 25 fps, GOP of 375 frames (15 s). Every clock step is 3600 ticks.
        let gop = 375u32;
        let mut pushed_last = 0u64;
        let mut out = Vec::new();
        let mut in_loss = false;
        for i in 0..=gop {
            let dts = clock.push(i * 3600);
            let key = i % gop == 0;
            let data: &[u8] = if i == 2 {
                &huge
            } else if key {
                &k
            } else {
                &p
            };
            if in_loss && !key {
                continue; // dropped until the next keyframe (ADR 0008 loss rule)
            }
            match w.push(&fr(data, key, dts, None)) {
                Ok(o) => {
                    in_loss = false;
                    pushed_last = dts;
                    out.extend(o);
                }
                Err(Mp4Error::SampleTooLarge { .. }) if i == 2 => in_loss = true,
                Err(e) => panic!(
                    "{mode:?}: frame {i} (dts {dts}, {} s after the last pushed frame) refused: {e:?}; \
                     the epoch must survive a loss (ADR 0008 section 1), MAX_STEP_TICKS = {MAX_STEP_TICKS}",
                    (dts - pushed_last) / 90_000
                ),
            }
        }
        let inits = out
            .iter()
            .filter(|o| matches!(o, LiveOutput::Init(_)))
            .count();
        assert_eq!(inits, 1, "{mode:?}: a loss is not an epoch end");
        if mode == LiveMode::All {
            // The frame before the loss spans the gap to the keyframe.
            let f = frags(&out);
            let last = f.last().unwrap();
            assert_eq!(last.tfdt + u64::from(last.duration), u64::from(gop) * T);
        }
    }
}

/// Same rule, minimal form: a 10 s + 1 tick gap left by dropped frames is a loss, not a time
/// error. (At exactly 10 s it is accepted, so the bound, not the loss rule, decides.)
#[test]
fn a_dropped_interval_just_over_ten_seconds_does_not_end_the_epoch() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&fr(&k, true, 0, None)).unwrap();
        w.push(&fr(&p, false, T, None)).unwrap();
        // Frames T+3600 .. were dropped by the hub (tee could not charge them).
        let r = w.push(&fr(&k, true, T + MAX_STEP_TICKS + 1, None));
        assert!(r.is_ok(), "{mode:?}: keyframe ending a loss refused: {r:?}");
    }
}

/// Init is emitted exactly once per epoch, first in its push, and the bytes are those of the
/// params in force at the keyframe; idle `end_epoch` and non-key frames never emit one.
#[test]
fn init_order_and_content_across_a_flapping_sequence() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        let ia = init_segment(&a).unwrap().bytes().to_vec();
        let ib = init_segment(&b).unwrap().bytes().to_vec();
        // params on every keyframe alternate b, a, b, a; each is a new epoch.
        let mut dts = 0;
        for (n, par) in [&b, &a, &b, &a].into_iter().enumerate() {
            let out = w.push(&fr(&k, true, dts, Some(par))).unwrap();
            dts += T;
            let pos: Vec<usize> = out
                .iter()
                .enumerate()
                .filter(|(_, o)| matches!(o, LiveOutput::Init(_)))
                .map(|(i, _)| i)
                .collect();
            assert_eq!(pos.len(), 1, "{mode:?} epoch {n}");
            let LiveOutput::Init(i) = &out[pos[0]] else {
                unreachable!()
            };
            let want = if n % 2 == 0 { &ib } else { &ia };
            assert_eq!(i.bytes(), want.as_slice(), "{mode:?} epoch {n}");
            // Everything after the Init belongs to the new epoch (seq 1, tfdt 0).
            for f in frags(&out[pos[0]..]) {
                assert_eq!((f.sequence, f.tfdt), (1, 0), "{mode:?} epoch {n}");
            }
            // Old-epoch flush (All mode: the held P-frame) comes before the Init.
            for f in frags(&out[..pos[0]]) {
                assert_eq!(
                    (f.sequence, f.tfdt, f.duration, f.is_sync),
                    (2, T, 3600, false)
                );
            }
            let out = w.push(&fr(&p, false, dts, None)).unwrap();
            dts += T;
            assert!(!out.iter().any(|o| matches!(o, LiveOutput::Init(_))));
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Frame { key: bool, step: u64, pc: u8 },
    Bad,
    Back,
    End,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(
        prop_oneof![
            8 => (prop::bool::weighted(0.25), 1u64..=MAX_STEP_TICKS + 5, 0u8..6)
                .prop_map(|(key, step, pc)| Op::Frame { key, step, pc }),
            1 => Just(Op::Bad),
            1 => Just(Op::Back),
            1 => Just(Op::End),
        ],
        1..120,
    )
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    /// A consumer that follows only the output stream (resetting on every Init) always sees:
    /// an Init before any fragment, per-Init sequence 1..n dense, first fragment a keyframe at
    /// tfdt 0, and tfdt strictly increasing; whatever errors occur, with `end_epoch` as the
    /// documented recovery after a time error.
    #[test]
    fn a_stream_consumer_never_sees_an_inconsistent_timeline(ops in ops()) {
        for mode in [LiveMode::All, LiveMode::Keyframes] {
            let (a, b) = (p1(), p2());
            let mut w = LiveWriter::new(&a, mode).unwrap();
            let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
            let bad = [0u8, 0, 0, 9, 0x65];
            let mut dts = 1_000_000u64;
            let mut out = Vec::new();
            for op in &ops {
                match op {
                    Op::Frame { key, step, pc } => {
                        dts += step;
                        let par = match pc { 0 => Some(&a), 1 => Some(&b), _ => None };
                        let d = if *key { &k } else { &p };
                        match w.push(&fr(d, *key, dts, par)) {
                            Ok(o) => out.extend(o),
                            Err(Mp4Error::StepTooLarge { .. }) => {
                                out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
                            }
                            Err(e) => prop_assert!(false, "{:?}: {:?}", mode, e),
                        }
                    }
                    Op::Bad => prop_assert!(w.push(&fr(&bad, true, dts + 1, Some(&b))).is_err()),
                    Op::Back => {
                        match w.push(&fr(&k, true, dts, None)) {
                            Ok(o) => out.extend(o),
                            Err(Mp4Error::TimeNotIncreasing { .. }) => {
                                out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
                            }
                            Err(e) => prop_assert!(false, "{:?}: {:?}", mode, e),
                        }
                        // Accepted when no epoch runs (a keyframe starts one); either is fine.
                        dts += 1;
                    }
                    Op::End => out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment)),
                }
            }
            out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
            let mut seen_init = false;
            let mut last: Option<LiveFragment> = None;
            for o in &out {
                match o {
                    LiveOutput::Init(_) => { seen_init = true; last = None; }
                    LiveOutput::Fragment(f) => {
                        prop_assert!(seen_init, "{:?}: fragment before any Init", mode);
                        match &last {
                            None => {
                                prop_assert_eq!((f.sequence, f.tfdt), (1, 0));
                                prop_assert!(f.is_sync);
                            }
                            Some(l) => {
                                prop_assert_eq!(f.sequence, l.sequence + 1);
                                prop_assert!(f.tfdt > l.tfdt);
                                if mode == LiveMode::All {
                                    prop_assert_eq!(f.tfdt, l.tfdt + u64::from(l.duration));
                                }
                            }
                        }
                        prop_assert_eq!(&f.bytes[f.au_offset..f.au_offset + 4], &[0, 0, 0, 10][..]);
                        last = Some(f.clone());
                    }
                }
            }
        }
    }
}
