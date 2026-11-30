//! Live writer tests (ADR 0008 sections 2 and 3): structure, modes, epochs, bounds.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "test code: helpers outside #[test] fns on synthetic data; panics are failures"
)]

use wardenlens_core::mp4box::{SliceSource, summarize};
use wardenlens_mp4::{
    H264Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, MAX_GAP_TICKS,
    MAX_SAMPLE_LEN, Mp4Error,
};

const SPS: [u8; 24] = [
    0x67, 0x64, 0x00, 0x0c, 0xac, 0xb4, 0x0a, 0x0c, 0xfc, 0xf8, 0x08, 0x80, 0x00, 0x00, 0x03, 0x00,
    0x80, 0x00, 0x00, 0x19, 0x07, 0x8a, 0x15, 0x50,
];
const PPS: [u8; 5] = [0x68, 0xef, 0x06, 0x72, 0xc0];
/// A 16x16 baseline SPS: a different stream from `SPS`.
const SPS2: [u8; 7] = [0x67, 0x42, 0xc0, 0x0a, 0xf8, 0x41, 0xa2];
const PPS2: [u8; 4] = [0x68, 0xce, 0x38, 0x80];
const T: u64 = 3600;

fn params() -> H264Params {
    H264Params::new(&SPS, &PPS).unwrap()
}
fn params2() -> H264Params {
    H264Params::new(&SPS2, &PPS2).unwrap()
}

/// One AVCC sample holding a single NAL of `n` bytes; the byte after the prefix is `tag`.
fn avcc(tag: u8, n: usize) -> Vec<u8> {
    let mut v = u32::try_from(n).unwrap().to_be_bytes().to_vec();
    v.push(tag);
    v.resize(4 + n, 0xaa);
    v
}

fn frame(data: &[u8], key: bool, dts: u64) -> LiveFrame<'_> {
    LiveFrame {
        data,
        is_sync: key,
        dts,
        params: None,
    }
}

fn fragments(out: Vec<LiveOutput>) -> Vec<LiveFragment> {
    out.into_iter()
        .filter_map(|o| match o {
            LiveOutput::Fragment(f) => Some(f),
            LiveOutput::Init(_) => None,
        })
        .collect()
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

/// Parsed fields of a one-sample fragment, checking the fixed ADR 0005 layout on the way.
struct Parsed {
    seq: u32,
    tfdt: u64,
    duration: u32,
    size: u32,
    flags: u32,
}

fn parse(f: &LiveFragment) -> Parsed {
    let b = &f.bytes;
    let moof_len = u32_at(b, 0) as usize;
    assert_eq!(&b[4..8], b"moof");
    assert_eq!(&b[12..16], b"mfhd");
    let seq = u32_at(b, 20);
    assert_eq!(&b[28..32], b"traf");
    assert_eq!(&b[36..40], b"tfhd");
    assert_eq!(u32_at(b, 40), 0x02_0000); // default-base-is-moof
    assert_eq!(&b[52..56], b"tfdt");
    assert_eq!(b[56], 1);
    let tfdt = u64_at(b, 60);
    assert_eq!(&b[72..76], b"trun");
    assert_eq!(u32_at(b, 76), 0x00_0701);
    assert_eq!(u32_at(b, 80), 1); // one sample
    assert_eq!(u32_at(b, 84) as usize, moof_len + 8); // data_offset
    assert_eq!(moof_len, 100); // ADR 0008: 100 B moof
    assert_eq!(&b[moof_len + 4..moof_len + 8], b"mdat");
    assert_eq!(u32_at(b, moof_len) as usize, b.len() - moof_len);
    assert_eq!(f.au_offset, moof_len + 8);
    Parsed {
        seq,
        tfdt,
        duration: u32_at(b, 88),
        size: u32_at(b, 92),
        flags: u32_at(b, 96),
    }
}

/// Push `n` frames (keyframe every `gop`) at 3600 ticks each; returns all fragments.
fn run(w: &mut LiveWriter, n: u64, gop: u64) -> Vec<LiveFragment> {
    let mut all = Vec::new();
    for i in 0..n {
        let data = avcc(
            if i % gop == 0 { 0x65 } else { 0x41 },
            20 + usize::try_from(i).unwrap(),
        );
        all.extend(fragments(
            w.push(&frame(&data, i % gop == 0, i * T)).unwrap(),
        ));
    }
    all
}

#[test]
fn all_mode_emits_one_golden_fragment_per_frame_held_back_by_one() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let frags = run(&mut w, 7, 3);
    assert_eq!(frags.len(), 6, "the last frame is still held");
    for (i, f) in frags.iter().enumerate() {
        let p = parse(f);
        assert_eq!(p.seq as usize, i + 1);
        assert_eq!(p.tfdt, i as u64 * T);
        assert_eq!(p.duration, 3600);
        assert_eq!(p.size as usize, 4 + 20 + i);
        assert_eq!(f.is_sync, i % 3 == 0);
        assert_eq!(p.flags, if i % 3 == 0 { 0x0200_0000 } else { 0x0101_0000 });
        assert_eq!(
            (f.sequence, f.tfdt, f.duration),
            (p.seq, p.tfdt, p.duration)
        );
        // the bare access unit is the sample bytes
        assert_eq!(
            f.bytes[f.au_offset + 4],
            if i % 3 == 0 { 0x65 } else { 0x41 }
        );
    }
    let tail = w.end_epoch().unwrap().unwrap();
    let p = parse(&tail);
    assert_eq!((p.seq, p.tfdt, p.duration), (7, 6 * T, 3600));
}

#[test]
fn init_and_fragments_parse_with_the_core_adoption_parser() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let mut file = w.init().bytes().to_vec();
    for f in run(&mut w, 11, 5) {
        file.extend_from_slice(&f.bytes);
    }
    file.extend_from_slice(&w.end_epoch().unwrap().unwrap().bytes);
    let s = summarize(&mut SliceSource(&file)).unwrap();
    assert_eq!(s.frame_count, 11);
    assert_eq!(s.duration_ms, 11 * 40);
}

#[test]
fn variable_intervals_become_durations_and_tfdt_follows_dts() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let d = avcc(0x65, 10);
    let mut got = Vec::new();
    for dts in [1_000_000u64, 1_003_000, 1_004_000, 1_010_000] {
        got.extend(fragments(w.push(&frame(&d, true, dts)).unwrap()));
    }
    let p: Vec<_> = got.iter().map(|f| (f.tfdt, f.duration)).collect();
    assert_eq!(p, [(0, 3000), (3000, 1000), (4000, 6000)]);
}

#[test]
fn all_mode_starts_at_a_keyframe() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let p = avcc(0x41, 10);
    assert_eq!(w.push(&frame(&p, false, 0)).unwrap(), Vec::new());
    assert_eq!(w.push(&frame(&p, false, T)).unwrap(), Vec::new());
    let k = avcc(0x65, 10);
    let first = w.push(&frame(&k, true, 2 * T)).unwrap();
    assert_eq!(first, vec![LiveOutput::Init(w.init().clone())]);
    let out = fragments(w.push(&frame(&p, false, 3 * T)).unwrap());
    assert_eq!((out[0].sequence, out[0].tfdt, out[0].is_sync), (1, 0, true));
}

#[test]
fn keyframes_mode_emits_only_idr_with_durations_spanning_skipped_frames() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    // 25 fps, keyframe every 50 frames = 2 s; interval 1: 100 frames of 3600 = 4 s.
    let mut frags = Vec::new();
    for i in 0..151u64 {
        let key = i == 0 || i == 50 || i == 150;
        let data = avcc(if key { 0x65 } else { 0x41 }, 30);
        frags.extend(fragments(w.push(&frame(&data, key, i * T)).unwrap()));
    }
    assert_eq!(frags.len(), 3);
    assert!(frags.iter().all(|f| f.is_sync));
    let got: Vec<_> = frags
        .iter()
        .map(|f| (f.sequence, f.tfdt, f.duration))
        .collect();
    // first: default 2 s; then the interval to the previous keyframe.
    assert_eq!(
        got,
        [(1, 0, 180_000), (2, 50 * T, 180_000), (3, 150 * T, 360_000)]
    );
    for f in &frags {
        assert_eq!(parse(f).flags, 0x0200_0000);
        assert_eq!(f.bytes[f.au_offset + 4], 0x65);
    }
    assert!(
        w.end_epoch().unwrap().is_none(),
        "nothing is held in keyframes mode"
    );
}

#[test]
fn keyframes_mode_clamps_the_interval_to_half_to_five_seconds() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let k = avcc(0x65, 10);
    let mut dts = 0;
    let mut durs = Vec::new();
    for gap in [0, 10_000, 45_000, 450_000, 450_001, 900_000] {
        dts += gap;
        durs.extend(
            fragments(w.push(&frame(&k, true, dts)).unwrap())
                .iter()
                .map(|f| f.duration),
        );
        if gap == 0 {
            dts += 1; // keep the time strictly increasing
        }
    }
    // gaps seen by the later frames: 10_000(+1 skew) -> clamp up; 45_000 -> exact; ...
    assert_eq!(durs[0], 180_000);
    assert_eq!(durs[1], 45_000);
    assert_eq!(durs[2], 45_000);
    assert_eq!(durs[3], 450_000);
    assert_eq!(durs[4], 450_000);
    assert_eq!(durs[5], 450_000);
}

#[test]
fn keyframes_mode_sequence_and_tfdt_increase() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let frags = run(&mut w, 40, 4);
    assert_eq!(frags.len(), 10);
    for pair in frags.windows(2) {
        assert_eq!(pair[1].sequence, pair[0].sequence + 1);
        assert!(pair[1].tfdt > pair[0].tfdt);
    }
}

#[test]
fn sps_change_flushes_drops_to_the_next_keyframe_and_makes_a_new_init() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let old_init = w.init().clone();
    let old = run(&mut w, 4, 4); // keyframe + 3 frames pushed; 3 emitted, last held
    assert_eq!(old.len(), 3);
    let p2 = params2();
    let d = avcc(0x41, 12);
    // A non-key frame carrying new params: the old epoch is flushed, the frame dropped.
    let out = w
        .push(&LiveFrame {
            data: &d,
            is_sync: false,
            dts: 4 * T,
            params: Some(&p2),
        })
        .unwrap();
    assert_eq!(out.len(), 1);
    let LiveOutput::Fragment(flushed) = &out[0] else {
        panic!("expected the flushed frame")
    };
    assert_eq!(
        (flushed.sequence, flushed.tfdt, flushed.duration),
        (4, 3 * T, 3600)
    );
    assert_eq!(w.push(&frame(&d, false, 5 * T)).unwrap(), Vec::new());
    // The keyframe starts a new epoch: Init first, tfdt 0, sequence 1.
    let k = avcc(0x65, 12);
    let out = w.push(&frame(&k, true, 6 * T)).unwrap();
    assert_eq!(out.len(), 1);
    let LiveOutput::Init(init) = &out[0] else {
        panic!("expected an init segment")
    };
    assert_ne!(init.bytes(), old_init.bytes());
    assert_eq!(init, w.init());
    let next = fragments(w.push(&frame(&d, false, 7 * T)).unwrap());
    let p = parse(&next[0]);
    assert_eq!(
        (p.seq, p.tfdt, p.duration, next[0].is_sync),
        (1, 0, 3600, true)
    );
}

#[test]
fn sps_change_on_a_keyframe_switches_at_once_and_unchanged_params_do_not() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let k = avcc(0x65, 12);
    let same = params();
    let out = w
        .push(&LiveFrame {
            data: &k,
            is_sync: true,
            dts: 0,
            params: Some(&same),
        })
        .unwrap();
    assert_eq!(
        out,
        vec![LiveOutput::Init(w.init().clone())],
        "identical params are not a change: only the first epoch's Init"
    );
    let p2 = params2();
    let out = w
        .push(&LiveFrame {
            data: &k,
            is_sync: true,
            dts: T,
            params: Some(&p2),
        })
        .unwrap();
    assert_eq!(out.len(), 2);
    assert!(matches!(&out[0], LiveOutput::Fragment(f) if f.tfdt == 0 && f.sequence == 1));
    assert!(matches!(&out[1], LiveOutput::Init(_)));
    let out = fragments(w.push(&frame(&k, true, 2 * T)).unwrap());
    assert_eq!((out[0].sequence, out[0].tfdt), (1, 0));
}

#[test]
fn params_flap_back_before_the_keyframe_still_announces_a_new_epoch_with_init() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        let d = avcc(0x41, 12);
        let (p1, p2) = (params(), params2());
        run(&mut w, 2, 2);
        w.push(&LiveFrame {
            data: &d,
            is_sync: false,
            dts: 2 * T,
            params: Some(&p2),
        })
        .unwrap();
        w.push(&LiveFrame {
            data: &d,
            is_sync: false,
            dts: 3 * T,
            params: Some(&p1),
        })
        .unwrap();
        let k = avcc(0x65, 12);
        let out = w.push(&frame(&k, true, 4 * T)).unwrap();
        let init_at = out
            .iter()
            .position(|o| matches!(o, LiveOutput::Init(_)))
            .unwrap_or_else(|| panic!("{mode:?}: no Init for the restarted epoch"));
        assert_eq!(init_at, 0);
        let LiveOutput::Init(i) = &out[0] else {
            panic!()
        };
        assert_eq!(i.bytes(), w.init().bytes());
        let next = fragments(w.push(&frame(&d, false, 5 * T)).unwrap());
        let key_frag = if mode == LiveMode::All {
            &next
        } else {
            &fragments(out)
        };
        assert_eq!((key_frag[0].sequence, key_frag[0].tfdt), (1, 0));
    }
}

#[test]
fn every_epoch_gets_an_init_even_with_unchanged_params() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        let k = avcc(0x65, 10);
        let out = w.push(&frame(&k, true, 0)).unwrap();
        assert!(
            matches!(out[0], LiveOutput::Init(_)),
            "{mode:?}: first epoch"
        );
        assert_eq!(
            out.iter()
                .filter(|o| matches!(o, LiveOutput::Init(_)))
                .count(),
            1
        );
        w.end_epoch().unwrap();
        let out = w.push(&frame(&k, true, 10 * T)).unwrap();
        assert!(matches!(out[0], LiveOutput::Init(_)), "{mode:?}");
    }
}

#[test]
fn init_is_the_pending_epochs_segment_while_a_change_waits_for_a_keyframe() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let before = w.init().bytes().to_vec();
    let (k, d) = (avcc(0x65, 10), avcc(0x41, 10));
    w.push(&frame(&k, true, 0)).unwrap();
    let p2 = params2();
    w.push(&LiveFrame {
        data: &d,
        is_sync: false,
        dts: T,
        params: Some(&p2),
    })
    .unwrap();
    assert_ne!(w.init().bytes(), before);
    assert_eq!(
        w.init().bytes(),
        wardenlens_mp4::init_segment(&p2).unwrap().bytes()
    );
}

#[test]
fn gap_rule_boundaries_in_both_modes() {
    let gap = MAX_GAP_TICKS;
    assert_eq!(gap, 10_800_000);
    let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        // A keyframe exactly MAX_GAP later keeps the epoch: no Init, seq 1 then 2.
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        w.push(&frame(&k, true, 0)).unwrap();
        let out = w.push(&frame(&k, true, gap)).unwrap();
        assert!(
            !out.iter().any(|o| matches!(o, LiveOutput::Init(_))),
            "{mode:?}"
        );
        let f = fragments(out);
        if mode == LiveMode::All {
            // the held frame spans the gap
            assert_eq!(
                (f[0].sequence, f[0].tfdt, u64::from(f[0].duration)),
                (1, 0, gap)
            );
        } else {
            assert_eq!((f[0].sequence, f[0].tfdt, f[0].duration), (2, gap, 450_000));
        }
        // A non-key frame exactly MAX_GAP later is accepted too.
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        w.push(&frame(&k, true, 0)).unwrap();
        w.push(&frame(&p, false, gap)).unwrap();
    }
}

#[test]
fn a_keyframe_beyond_the_gap_starts_a_new_epoch_with_init_and_no_error() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&frame(&k, true, 1000)).unwrap();
        w.push(&frame(&p, false, 1000 + T)).unwrap();
        let far = 1000 + T + MAX_GAP_TICKS + 1;
        let out = w.push(&frame(&k, true, far)).unwrap();
        let init_at = out
            .iter()
            .position(|o| matches!(o, LiveOutput::Init(_)))
            .unwrap();
        let before = fragments(out[..init_at].to_vec());
        let after = fragments(out[init_at..].to_vec());
        if mode == LiveMode::All {
            // old epoch flushed with the last duration, before the Init
            assert_eq!(before.len(), 1);
            assert_eq!(
                (before[0].sequence, before[0].tfdt, before[0].duration),
                (2, T, 3600)
            );
            assert!(after.is_empty(), "the new first frame is held");
            let f = w.end_epoch().unwrap().unwrap();
            assert_eq!((f.sequence, f.tfdt, f.duration), (1, 0, 3600));
        } else {
            assert_eq!(before, Vec::new());
            assert_eq!((after[0].sequence, after[0].tfdt), (1, 0));
        }
        // and the writer keeps working with no end_epoch in between
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        w.push(&frame(&k, true, 0)).unwrap();
        w.push(&frame(&k, true, MAX_GAP_TICKS + 1)).unwrap();
        w.push(&frame(&p, false, MAX_GAP_TICKS + 1 + T)).unwrap();
    }
}

#[test]
fn a_non_key_frame_beyond_the_gap_is_refused_without_state_change() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
        w.push(&frame(&k, true, 0)).unwrap();
        let far = MAX_GAP_TICKS + 1;
        for dts in [far, u64::MAX] {
            let e = w.push(&frame(&p, false, dts)).unwrap_err();
            assert!(matches!(e, Mp4Error::StepTooLarge { ticks, max }
                if ticks == dts && max == MAX_GAP_TICKS));
        }
        // the refusal left no trace: the epoch continues from the last accepted frame
        let f = fragments(w.push(&frame(&p, false, T)).unwrap());
        if mode == LiveMode::All {
            assert_eq!((f[0].sequence, f[0].tfdt, f[0].duration), (1, 0, 3600));
        } else {
            assert_eq!(f, Vec::new());
        }
        // a keyframe after the refused loss starts a new epoch with an Init
        let out = w.push(&frame(&k, true, far + T)).unwrap();
        assert!(out.iter().any(|o| matches!(o, LiveOutput::Init(_))));
    }
}

#[test]
fn keyframes_mode_keeps_the_epoch_over_a_long_loss_and_clamps_the_duration() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let k = avcc(0x65, 10);
    w.push(&frame(&k, true, 0)).unwrap();
    let f = fragments(w.push(&frame(&k, true, 15 * 90_000)).unwrap());
    assert_eq!(
        (f[0].sequence, f[0].tfdt, f[0].duration),
        (2, 15 * 90_000, 450_000)
    );
}

#[test]
fn a_new_epoch_forgets_the_previous_epochs_last_duration() {
    let k = avcc(0x65, 10);
    // after end_epoch
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    w.push(&frame(&k, true, 0)).unwrap();
    w.push(&frame(&k, true, 1000)).unwrap(); // emits duration 1000
    w.end_epoch().unwrap();
    w.push(&frame(&k, true, 5000)).unwrap();
    let f = w.end_epoch().unwrap().unwrap();
    assert_eq!((f.sequence, f.tfdt, f.duration), (1, 0, 3600));
    // after a parameter change
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    w.push(&frame(&k, true, 0)).unwrap();
    w.push(&frame(&k, true, 1000)).unwrap();
    let p2 = params2();
    w.push(&LiveFrame {
        data: &k,
        is_sync: true,
        dts: 2000,
        params: Some(&p2),
    })
    .unwrap();
    let f = w.end_epoch().unwrap().unwrap();
    assert_eq!((f.sequence, f.tfdt, f.duration), (1, 0, 3600));
}

#[test]
fn end_epoch_requires_a_new_keyframe_and_restarts_numbering() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    run(&mut w, 3, 3);
    assert!(w.end_epoch().unwrap().is_some());
    assert!(w.end_epoch().unwrap().is_none());
    let p = avcc(0x41, 10);
    assert_eq!(w.push(&frame(&p, false, 10 * T)).unwrap(), Vec::new());
    let k = avcc(0x65, 10);
    w.push(&frame(&k, true, 11 * T)).unwrap();
    let f = fragments(w.push(&frame(&p, false, 12 * T)).unwrap());
    assert_eq!((f[0].sequence, f[0].tfdt), (1, 0));
}

#[test]
fn a_gap_before_a_keyframe_is_spanned_by_the_last_frame() {
    // ADR 0008 loss rule: frames the caller never pushes leave the held frame spanning the gap.
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
    w.push(&frame(&k, true, 0)).unwrap();
    w.push(&frame(&p, false, T)).unwrap();
    let out = fragments(w.push(&frame(&k, true, 50 * T)).unwrap());
    assert_eq!(
        (out[0].tfdt, out[0].duration),
        (T, u32::try_from(49 * T).unwrap())
    );
}

// Error variants: one test each, and state is unchanged afterwards.

#[test]
fn time_not_increasing_is_rejected_and_leaves_state_intact() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let mut w = LiveWriter::new(&params(), mode).unwrap();
        let k = avcc(0x65, 10);
        w.push(&frame(&k, true, 100)).unwrap();
        for dts in [100, 99] {
            let e = w.push(&frame(&k, true, dts)).unwrap_err();
            assert!(matches!(e, Mp4Error::TimeNotIncreasing { previous: 100, dts: d } if d == dts));
        }
        let out = fragments(w.push(&frame(&k, true, 100 + T)).unwrap());
        if mode == LiveMode::All {
            assert_eq!((out[0].sequence, out[0].duration), (1, 3600));
        } else {
            assert_eq!(out[0].sequence, 2);
        }
    }
}

#[test]
fn non_key_frames_in_keyframes_mode_still_have_to_increase() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
    w.push(&frame(&k, true, 0)).unwrap();
    w.push(&frame(&p, false, T)).unwrap();
    assert!(matches!(
        w.push(&frame(&p, false, T)),
        Err(Mp4Error::TimeNotIncreasing { .. })
    ));
}

#[test]
fn bad_frames_are_rejected_before_any_state_change() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let e = w.push(&frame(&[], true, 0)).unwrap_err();
    assert!(matches!(e, Mp4Error::EmptySample));
    let e = w.push(&frame(&[0, 0, 0, 9, 0x65], true, 0)).unwrap_err();
    assert!(matches!(e, Mp4Error::InvalidAvcc));
    let big = avcc(0x65, MAX_SAMPLE_LEN);
    let e = w.push(&frame(&big, true, 0)).unwrap_err();
    assert!(matches!(e, Mp4Error::SampleTooLarge { .. }));
    // A bad frame carrying new params does not even record them.
    let p2 = params2();
    let _ = w.push(&LiveFrame {
        data: &[],
        is_sync: true,
        dts: 0,
        params: Some(&p2),
    });
    let k = avcc(0x65, 10);
    let out = w.push(&frame(&k, true, 0)).unwrap();
    assert_eq!(out.len(), 1);
    let LiveOutput::Init(init) = &out[0] else {
        panic!("expected the first epoch's Init")
    };
    assert_eq!(
        init.bytes(),
        wardenlens_mp4::init_segment(&params()).unwrap().bytes(),
        "the rejected frame's params were not recorded"
    );
    let next = fragments(w.push(&frame(&k, true, T)).unwrap());
    assert_eq!(next[0].sequence, 1);
}

#[test]
fn a_frame_of_exactly_the_cap_is_accepted() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let big = avcc(0x65, MAX_SAMPLE_LEN - 4);
    let f = fragments(w.push(&frame(&big, true, 0)).unwrap());
    assert_eq!(f[0].bytes.len(), 100 + 8 + MAX_SAMPLE_LEN);
}

#[test]
fn fragment_overhead_is_108_bytes() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let k = avcc(0x65, 50);
    let f = fragments(w.push(&frame(&k, true, 0)).unwrap());
    assert_eq!(f[0].bytes.len(), k.len() + 108);
}

#[test]
fn identical_params_mid_epoch_do_not_restart_it() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let k = avcc(0x65, 10);
    w.push(&frame(&k, true, 500)).unwrap();
    let same = params();
    let out = w
        .push(&LiveFrame {
            data: &k,
            is_sync: true,
            dts: 500 + T,
            params: Some(&same),
        })
        .unwrap();
    let f = fragments(out);
    assert_eq!(
        (f[0].sequence, f[0].tfdt),
        (1, 0),
        "epoch continues, no flush-and-restart"
    );
    let f = fragments(w.push(&frame(&k, true, 500 + 2 * T)).unwrap());
    assert_eq!((f[0].sequence, f[0].tfdt), (2, T));
}

#[test]
fn epochs_starting_at_a_large_dts_count_tfdt_from_their_first_frame() {
    let base = 7_000_000_000u64;
    let k = avcc(0x65, 10);
    // end_epoch flush of a single frame: tfdt 0 and the fallback duration.
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    w.push(&frame(&k, true, base)).unwrap();
    let f = w.end_epoch().unwrap().unwrap();
    assert_eq!((f.sequence, f.tfdt, f.duration), (1, 0, 3600));
    // parameter-change flush after two frames.
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    w.push(&frame(&k, true, base)).unwrap();
    w.push(&frame(&k, true, base + 1000)).unwrap();
    let p2 = params2();
    let out = w
        .push(&LiveFrame {
            data: &k,
            is_sync: false,
            dts: base + 2000,
            params: Some(&p2),
        })
        .unwrap();
    let LiveOutput::Fragment(f) = &out[0] else {
        panic!()
    };
    assert_eq!((f.tfdt, f.duration), (1000, 1000));
    // keyframes mode.
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    w.push(&frame(&k, true, base)).unwrap();
    let f = fragments(w.push(&frame(&k, true, base + 90_000)).unwrap());
    assert_eq!((f[0].tfdt, f[0].duration), (90_000, 90_000));
}

mod model {
    use super::*;
    use proptest::prelude::*;

    /// (key, step in ticks, params choice 0 none / 1 p1 / 2 p2, `end_epoch` before this frame)
    fn stream() -> impl Strategy<Value = Vec<(bool, u64, u8, bool)>> {
        prop::collection::vec(
            (
                prop::bool::weighted(0.25),
                prop_oneof![9 => 1u64..=900_000, 1 => 1u64..=MAX_GAP_TICKS + 900_000],
                0u8..3,
                prop::bool::weighted(0.05),
            ),
            1..80,
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

        #[test]
        fn per_epoch_invariants_hold_in_both_modes(
            frames in stream(),
            base in 0u64..1_000_000_000,
        ) {
            let (p1, p2) = (params(), params2());
            for mode in [LiveMode::All, LiveMode::Keyframes] {
                let mut w = LiveWriter::new(&p1, mode).unwrap();
                let mut out: Vec<LiveOutput> = Vec::new();
                let mut dts = base;
                // Model: running epoch, current and pending params (1 or 2), epochs begun.
                let (mut running, mut cur, mut pending, mut epochs) = (false, 1u8, None::<u8>, 0usize);
                let mut expected: Vec<u8> = Vec::new();
                let mut last: Option<u64> = None;
                for (key, step, pc, end) in &frames {
                    if *end {
                        out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
                        running = false;
                        last = None;
                    }
                    dts += step;
                    let d = avcc(if *key { 0x65 } else { 0x41 }, 9);
                    let par = match pc { 1 => Some(&p1), 2 => Some(&p2), _ => None };
                    let changed = *pc != 0 && *pc != pending.unwrap_or(cur);
                    let res = w.push(&LiveFrame { data: &d, is_sync: *key, dts, params: par });
                    let big = last.is_some_and(|l| dts - l > MAX_GAP_TICKS);
                    if running && !changed && big && !*key {
                        prop_assert!(matches!(res, Err(Mp4Error::StepTooLarge { ticks: _, max: _ })), "expected StepTooLarge");
                        continue;
                    }
                    out.extend(res.unwrap());
                    last = Some(dts);
                    if running && !changed && !(big && *key) {
                        continue;
                    }
                    running = false;
                    if changed {
                        pending = Some(*pc);
                    }
                    if *key {
                        cur = pending.take().unwrap_or(cur);
                        running = true;
                        epochs += 1;
                        expected.push(cur);
                    }
                }
                out.extend(w.end_epoch().unwrap().map(LiveOutput::Fragment));
                check_epochs(&out, mode, epochs)?;
                let got: Vec<Vec<u8>> = out
                    .iter()
                    .filter_map(|o| match o {
                        LiveOutput::Init(i) => Some(i.bytes().to_vec()),
                        LiveOutput::Fragment(_) => None,
                    })
                    .collect();
                let want: Vec<Vec<u8>> = expected
                    .iter()
                    .map(|c| wardenlens_mp4::init_segment(if *c == 1 { &p1 } else { &p2 }).unwrap().bytes().to_vec())
                    .collect();
                prop_assert_eq!(got, want, "{:?}: each Init is the epoch's params", mode);
            }
        }
    }

    /// Per epoch: sequence 1..n dense, first fragment a keyframe at tfdt 0, `tfdt` contiguous
    /// (All) or strictly increasing keyframes (Keyframes); an `Init` precedes every epoch and appears nowhere else.
    fn check_epochs(
        out: &[LiveOutput],
        mode: LiveMode,
        epochs: usize,
    ) -> Result<(), TestCaseError> {
        let mut prev: Option<&LiveFragment> = None;
        let (mut inits, mut firsts, mut init_since_first) = (0usize, 0usize, false);
        for o in out {
            match o {
                LiveOutput::Init(_) => {
                    inits += 1;
                    init_since_first = true;
                    prev = None;
                }
                LiveOutput::Fragment(f) => {
                    prop_assert!(f.duration > 0);
                    if f.sequence == 1 {
                        firsts += 1;
                        prop_assert_eq!(f.tfdt, 0);
                        prop_assert!(f.is_sync, "an epoch starts at a keyframe");
                        prop_assert!(init_since_first, "epoch {} has no Init", firsts);
                        init_since_first = false;
                    } else {
                        let p =
                            prev.ok_or_else(|| TestCaseError::fail("fragment outside an epoch"))?;
                        prop_assert_eq!(f.sequence, p.sequence + 1);
                        match mode {
                            LiveMode::All => {
                                prop_assert_eq!(f.tfdt, p.tfdt + u64::from(p.duration));
                            }
                            LiveMode::Keyframes => {
                                prop_assert!(f.tfdt > p.tfdt);
                                prop_assert!(f.is_sync);
                            }
                        }
                    }
                    prev = Some(f);
                }
            }
        }
        prop_assert_eq!(
            firsts,
            epochs,
            "{:?}: every model epoch yields a first fragment",
            mode
        );
        prop_assert_eq!(
            inits,
            epochs,
            "{:?}: one Init per epoch, the first included",
            mode
        );
        Ok(())
    }
}

#[test]
fn a_keyframe_interval_beyond_32_bits_still_clamps_to_five_seconds() {
    let mut w = LiveWriter::new(&params(), LiveMode::Keyframes).unwrap();
    let (k, p) = (avcc(0x65, 10), avcc(0x41, 10));
    w.push(&frame(&k, true, 0)).unwrap();
    // 4800 steps of the largest allowed size: 4.32e9 ticks, more than u32::MAX.
    for i in 1..=4800u64 {
        w.push(&frame(&p, false, i * 900_000)).unwrap();
    }
    let f = fragments(w.push(&frame(&k, true, 4801 * 900_000)).unwrap());
    assert_eq!(f[0].duration, 450_000);
}

#[test]
fn the_first_epoch_announces_the_params_of_its_keyframe_not_those_of_new() {
    for mode in [LiveMode::All, LiveMode::Keyframes] {
        let (p1, p2) = (params(), params2());
        let mut w = LiveWriter::new(&p1, mode).unwrap();
        let (k, d) = (avcc(0x65, 10), avcc(0x41, 10));
        let mut out = w
            .push(&LiveFrame {
                data: &k,
                is_sync: true,
                dts: 0,
                params: Some(&p2),
            })
            .unwrap();
        out.extend(w.push(&frame(&d, false, T)).unwrap());
        let LiveOutput::Init(init) = &out[0] else {
            panic!("{mode:?}: Init must come first")
        };
        assert_eq!(
            init.bytes(),
            wardenlens_mp4::init_segment(&p2).unwrap().bytes()
        );
        let LiveOutput::Fragment(frag) = &out[1] else {
            panic!("{mode:?}: fragment follows")
        };
        assert_eq!((frag.sequence, frag.tfdt), (1, 0));
    }
}
