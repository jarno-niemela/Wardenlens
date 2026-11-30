//! Round-4 adversary tests for the live writer (PR #398, ticket #298): the `MAX_GAP_TICKS` loss
//! rule (ruling r4) against ADR 0008 section 1, and a consumer oracle that treats `StepTooLarge`
//! as a loss (drop the frame, no `end_epoch`).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::many_single_char_names,
    reason = "test code on synthetic data; panics are failures"
)]

use proptest::prelude::*;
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

fn init_count(out: &[LiveOutput]) -> usize {
    out.iter()
        .filter(|o| matches!(o, LiveOutput::Init(_)))
        .count()
}

/// ADR 0008 section 1 Loss: a loss in a 100 s GOP (under the 120 s bound) keeps the epoch, and
/// in All mode the last pre-loss frame spans the whole gap to the keyframe.
#[test]
fn a_loss_inside_a_long_gop_under_the_gap_bound_keeps_the_epoch_and_spans_the_gap() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        let mut out = w.push(&fr(&k, true, 500, None)).unwrap();
        out.extend(w.push(&fr(&p, false, 500 + T, None)).unwrap());
        // frames 2 .. dropped (loss); keyframe 100 s after the epoch start
        let key2 = 500 + 100 * 90_000;
        out.extend(w.push(&fr(&k, true, key2, None)).unwrap());
        out.extend(w.push(&fr(&p, false, key2 + T, None)).unwrap());
        out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
        assert_eq!(init_count(&out), 1, "{mode:?}");
        let f = frags(&out);
        if mode == LiveMode::All {
            assert_eq!(f.len(), 4);
            assert_eq!((f[1].tfdt, u64::from(f[1].duration)), (T, key2 - 500 - T));
            assert_eq!(f[2].tfdt, key2 - 500);
            assert!(f[2].is_sync);
            for w2 in f.windows(2) {
                assert_eq!(w2[1].tfdt, w2[0].tfdt + u64::from(w2[0].duration));
                assert_eq!(w2[1].sequence, w2[0].sequence + 1);
            }
        } else {
            assert_eq!(f.len(), 2);
            assert_eq!(
                (f[1].sequence, f[1].tfdt, f[1].duration),
                (2, key2 - 500, 450_000)
            );
        }
    }
}

/// The gap is measured from the last *accepted* frame, not from a refused one: after a refused
/// non-key frame, a keyframe close to the refused frame but beyond the gap from the last accepted
/// one starts a new epoch.
#[test]
fn the_gap_is_measured_from_the_last_accepted_frame() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&fr(&k, true, 0, None)).unwrap();
        w.push(&fr(&p, false, T, None)).unwrap();
        let far = T + MAX_GAP_TICKS + 1;
        for i in 0..5 {
            assert!(matches!(
                w.push(&fr(&p, false, far + i * T, None)),
                Err(Mp4Error::StepTooLarge { .. })
            ));
        }
        let out = w.push(&fr(&k, true, far + 5 * T, None)).unwrap();
        assert_eq!(init_count(&out), 1, "{mode:?}");
        let pos = out
            .iter()
            .position(|o| matches!(o, LiveOutput::Init(_)))
            .unwrap();
        for f in frags(&out[pos..]) {
            assert_eq!((f.sequence, f.tfdt), (1, 0));
        }
        // the new epoch's next keyframe measures from the restart keyframe, not the old epoch
        if mode == LiveMode::Keyframes {
            let f = frags(&w.push(&fr(&k, true, far + 5 * T + 60_000, None)).unwrap());
            assert_eq!(
                (f[0].sequence, f[0].tfdt, f[0].duration),
                (2, 60_000, 60_000)
            );
        }
    }
}

/// A non-key frame beyond the gap that carries *changed* params is a parameter change (epoch end,
/// params taken), not a `StepTooLarge`; the next keyframe starts the epoch with the new init.
#[test]
fn a_far_non_key_frame_with_new_params_ends_the_epoch_and_keeps_the_params() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (a, b) = (p1(), p2());
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&fr(&k, true, 0, None)).unwrap();
        let far = MAX_GAP_TICKS * 3;
        let out = w.push(&fr(&p, false, far, Some(&b))).unwrap();
        assert_eq!(init_count(&out), 0);
        let out = w.push(&fr(&k, true, far + T, None)).unwrap();
        let LiveOutput::Init(i) = out
            .iter()
            .find(|o| matches!(o, LiveOutput::Init(_)))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(i.bytes(), init_segment(&b).unwrap().bytes(), "{mode:?}");
    }
}

/// A keyframe beyond the gap that carries the *same* params is a gap restart with the same init.
#[test]
fn a_far_keyframe_with_unchanged_params_restarts_with_the_same_init() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let a = p1();
        let mut w = LiveWriter::new(&a, mode).unwrap();
        let k = avcc(0x65, 10);
        w.push(&fr(&k, true, 0, Some(&a))).unwrap();
        let out = w.push(&fr(&k, true, MAX_GAP_TICKS + 1, Some(&a))).unwrap();
        assert_eq!(init_count(&out), 1);
        let LiveOutput::Init(i) = out
            .iter()
            .find(|o| matches!(o, LiveOutput::Init(_)))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(i.bytes(), init_segment(&a).unwrap().bytes());
        // The old All-mode single-frame epoch flushes with the 3600 fallback, before the Init.
        if mode == LiveMode::All {
            assert!(matches!(&out[0], LiveOutput::Fragment(f)
                if (f.sequence, f.tfdt, f.duration) == (1, 0, 3600)));
            assert!(matches!(out[1], LiveOutput::Init(_)));
        }
    }
}

/// Repeated gap restarts: each one is a fresh epoch with seq 1 / tfdt 0 and no state leaks
/// (e.g. the previous epoch's last duration or keyframe time).
#[test]
fn repeated_gap_restarts_each_begin_clean() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        let mut base = 7u64;
        for n in 0..5u64 {
            let out = w.push(&fr(&k, true, base, None)).unwrap();
            assert_eq!(init_count(&out), 1, "{mode:?} restart {n}");
            let old = frags(
                &out[..out
                    .iter()
                    .position(|o| matches!(o, LiveOutput::Init(_)))
                    .unwrap()],
            );
            if n > 0 && mode == LiveMode::All {
                // last epoch's held P-frame, flushed with that epoch's last duration (2 * T)
                assert_eq!(old.len(), 1);
                assert_eq!((old[0].sequence, old[0].duration), (2, 7_200));
            } else {
                assert_eq!(old, Vec::new());
            }
            w.push(&fr(&p, false, base + 2 * T, None)).unwrap();
            base += 2 * T + MAX_GAP_TICKS + 1 + n;
        }
    }
}

/// The far keyframe at the top of the u64 range restarts, and the next frame is refused as not
/// increasing (no wrap, no panic).
#[test]
fn a_far_keyframe_at_u64_max_restarts_and_then_refuses_without_wrapping() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&p1(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&fr(&k, true, 0, None)).unwrap();
        let out = w.push(&fr(&k, true, u64::MAX, None)).unwrap();
        assert_eq!(init_count(&out), 1);
        assert!(matches!(
            w.push(&fr(&p, false, u64::MAX, None)),
            Err(Mp4Error::TimeNotIncreasing { .. })
        ));
        let f = w.end_epoch().unwrap();
        if mode == LiveMode::All {
            let f = f.unwrap();
            assert_eq!((f.sequence, f.tfdt), (1, 0));
        }
    }
}

#[derive(Debug, Clone)]
enum Op {
    Frame { key: bool, step: u64, pc: u8 },
    End,
}

fn ops() -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(
        prop_oneof![
            10 => (
                prop::bool::weighted(0.3),
                prop_oneof![
                    6 => 1u64..=10_000,
                    2 => MAX_GAP_TICKS - 5..=MAX_GAP_TICKS + 5,
                    1 => 1u64..=3 * MAX_GAP_TICKS,
                ],
                0u8..8,
            )
                .prop_map(|(key, step, pc)| Op::Frame { key, step, pc }),
            1 => Just(Op::End),
        ],
        1..100,
    )
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    /// Ruling r4 model: StepTooLarge only for a non-key frame beyond the gap in a running epoch
    /// with unchanged params; it is dropped (loss) with no `end_epoch`. A consumer resetting on
    /// every Init sees a consistent timeline; an Init comes exactly at each model epoch start.
    #[test]
    fn consumer_timeline_holds_with_gaps_treated_as_loss(ops in ops()) {
        for mode in [LiveMode::All, LiveMode::Keyframes] {
            let (a, b) = (p1(), p2());
            let mut w = LiveWriter::new(&a, mode).unwrap();
            let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
            let mut dts = 1_000u64;
            let mut out = Vec::new();
            let (mut running, mut cur, mut last) = (false, 0u8, 0u64);
            let mut model_inits = 0usize;
            for op in &ops {
                match op {
                    Op::Frame { key, step, pc } => {
                        dts += step;
                        let par = match pc { 0 => Some(&a), 1 => Some(&b), _ => None };
                        let changed = matches!(pc, 0 | 1) && *pc != cur;
                        let res = w.push(&fr(if *key { &k } else { &p }, *key, dts, par));
                        let big = dts - last > MAX_GAP_TICKS;
                        if running && !changed && big && !*key {
                            prop_assert!(matches!(res, Err(Mp4Error::StepTooLarge { .. })), "{:?}: {:?}", mode, res);
                            continue;
                        }
                        let o = res.unwrap();
                        let starts = *key && (!running || changed || big);
                        if changed { cur = *pc; running = false; }
                        if starts { running = true; model_inits += 1; }
                        prop_assert_eq!(init_count(&o), usize::from(starts), "{:?}", mode);
                        if running { last = dts; }
                        out.extend(o);
                    }
                    Op::End => {
                        out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
                        running = false;
                    }
                }
            }
            out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
            prop_assert_eq!(init_count(&out), model_inits, "{:?}", mode);
            let mut seen_init = false;
            let mut prev: Option<LiveFragment> = None;
            for o in &out {
                match o {
                    LiveOutput::Init(_) => { seen_init = true; prev = None; }
                    LiveOutput::Fragment(f) => {
                        prop_assert!(seen_init);
                        match &prev {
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
                        if mode == LiveMode::Keyframes {
                            prop_assert!(f.is_sync);
                            prop_assert!((45_000..=450_000).contains(&f.duration));
                        } else {
                            prop_assert!(u64::from(f.duration) <= MAX_GAP_TICKS);
                        }
                        prev = Some(f.clone());
                    }
                }
            }
        }
    }
}
