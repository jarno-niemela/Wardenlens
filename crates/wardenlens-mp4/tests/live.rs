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
    H264Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, MAX_SAMPLE_LEN, Mp4Error,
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
    assert_eq!(w.push(&frame(&k, true, 2 * T)).unwrap(), Vec::new());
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
    for gap in [0, 10_000, 45_000, 450_000, 450_001, 2_000_000] {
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
    assert!(out.is_empty(), "identical params are not a change");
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
fn params_changed_back_before_the_keyframe_make_no_new_init() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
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
    assert_eq!(w.push(&frame(&k, true, 4 * T)).unwrap(), Vec::new());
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
fn interval_over_32_bits_is_rejected_without_state_change() {
    let mut w = LiveWriter::new(&params(), LiveMode::All).unwrap();
    let k = avcc(0x65, 10);
    w.push(&frame(&k, true, 0)).unwrap();
    let far = u64::from(u32::MAX) + 1;
    let e = w.push(&frame(&k, true, far)).unwrap_err();
    assert!(matches!(e, Mp4Error::IntervalTooLarge { ticks } if ticks == far));
    let out = fragments(w.push(&frame(&k, true, T)).unwrap());
    assert_eq!((out[0].sequence, out[0].duration), (1, 3600));
    // The largest representable interval is accepted.
    let out = fragments(w.push(&frame(&k, true, T + u64::from(u32::MAX))).unwrap());
    assert_eq!(out[0].duration, u32::MAX);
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
    assert!(
        w.push(&frame(&k, true, 0)).unwrap().is_empty(),
        "no init: params unchanged"
    );
    let f = fragments(w.push(&frame(&k, true, T)).unwrap());
    assert_eq!(f[0].sequence, 1);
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
