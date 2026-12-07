//! Tests of the box reader and the sync-sample test. Synthetic boxes; one test reads the committed ffmpeg fixture of the
//! browser tests, so the reader is also checked against bytes a real muxer wrote.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::assert_is_empty,
    clippy::trivially_copy_pass_by_ref,
    reason = "test code over small synthetic constants; a failing helper must fail the test loudly"
)]

use super::*;

fn mk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + HEADER)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

fn header(size: u32, kind: &[u8; 4]) -> Vec<u8> {
    let mut v = size.to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v
}

/// A `moof` whose first sample is a sync sample (`keyframe`) or not, written as the hub writes it: `trun` with
/// data offset, duration, size and sample flags (0x701).
fn moof(keyframe: bool) -> Vec<u8> {
    let sample_flags: u32 = if keyframe { 0x0200_0000 } else { 0x0101_0000 };
    let mut tfhd = vec![0, 0x02, 0, 0, 0, 0, 0, 1];
    tfhd.extend_from_slice(&[]);
    let mut trun = 0x0000_0701_u32.to_be_bytes().to_vec();
    trun.extend_from_slice(&1_u32.to_be_bytes());
    trun.extend_from_slice(&0_u32.to_be_bytes());
    trun.extend_from_slice(&3000_u32.to_be_bytes());
    trun.extend_from_slice(&4_u32.to_be_bytes());
    trun.extend_from_slice(&sample_flags.to_be_bytes());
    let traf = [mk(b"tfhd", &tfhd), mk(b"trun", &trun)].concat();
    mk(b"moof", &mk(b"traf", &traf))
}

fn frag(keyframe: bool) -> Vec<u8> {
    [moof(keyframe), mk(b"mdat", b"data")].concat()
}

fn init() -> Vec<u8> {
    [mk(b"ftyp", b"isom"), mk(b"moov", b"moov-body")].concat()
}

fn wlnd(code: u8) -> Vec<u8> {
    mk(b"wlnd", &[code])
}

fn body() -> Vec<u8> {
    [init(), frag(true), frag(false), wlnd(2)].concat()
}

fn read_all(chunks: &[&[u8]]) -> (Vec<Unit>, Option<Ended>, Ended) {
    let mut reader = BoxReader::new();
    let mut units = Vec::new();
    let mut ended = None;
    for chunk in chunks {
        let pushed = reader.push(chunk);
        units.extend(pushed.units);
        ended = ended.or(pushed.ended);
    }
    let fin = reader.finish();
    (units, ended, fin)
}

fn kinds(units: &[Unit]) -> Vec<UnitKind> {
    units.iter().map(|u| u.kind).collect()
}

#[test]
fn a_whole_body_gives_the_init_and_the_fragments_and_the_end_reason() {
    let data = body();
    let (units, ended, fin) = read_all(&[&data]);
    assert_eq!(
        kinds(&units),
        [
            UnitKind::Init,
            UnitKind::Fragment { keyframe: true },
            UnitKind::Fragment { keyframe: false }
        ]
    );
    assert_eq!(units.first().unwrap().bytes, init());
    assert_eq!(units.get(1).unwrap().bytes, frag(true));
    assert_eq!(ended, None);
    assert_eq!(
        fin,
        Ended {
            reason: EndReason::Lagged,
            cause: EndCause::EndBox
        }
    );
}

#[test]
fn every_chunk_size_gives_the_same_units() {
    // HTTP chunks and h2 DATA frames do not align with fragments (ADR 0008 section 4): sweep every size.
    let data = body();
    let (want, _, _) = read_all(&[&data]);
    for size in 1..=data.len() {
        let chunks: Vec<&[u8]> = data.chunks(size).collect();
        let (units, ended, fin) = read_all(&chunks);
        assert_eq!(units, want, "chunk size {size}");
        assert_eq!(ended, None, "chunk size {size}");
        assert_eq!(fin.reason, EndReason::Lagged, "chunk size {size}");
    }
}

#[test]
fn every_wlnd_code_is_reported_and_never_reaches_the_units() {
    for reason in EndReason::ALL {
        let data = [init(), frag(true), wlnd(reason.code())].concat();
        let (units, ended, fin) = read_all(&[&data]);
        assert_eq!(units.len(), 2);
        assert!(
            units
                .iter()
                .all(|u| !u.bytes.windows(4).any(|w| w == b"wlnd")),
            "wlnd reached MSE for {reason:?}"
        );
        assert_eq!(ended, None);
        assert_eq!(fin.reason, reason);
        assert_eq!(fin.cause, EndCause::EndBox);
    }
}

#[test]
fn a_body_with_no_end_box_is_source_lost() {
    let data = [init(), frag(true)].concat();
    let (units, ended, fin) = read_all(&[&data]);
    assert_eq!(units.len(), 2);
    assert_eq!(ended, None);
    assert_eq!(
        fin,
        Ended {
            reason: EndReason::SourceLost,
            cause: EndCause::NoEndBox
        }
    );
    // A body cut in the middle of a box is the same, and the half box yields no unit.
    let cut = &data[..data.len() - 3];
    let (units, _, fin) = read_all(&[cut]);
    assert_eq!(units.len(), 1);
    assert_eq!(fin.reason, EndReason::SourceLost);
    assert_eq!(fin.cause, EndCause::NoEndBox);
    // And an empty body.
    assert_eq!(read_all(&[]).2.reason, EndReason::SourceLost);
}

#[test]
fn every_box_size_below_the_header_is_refused_and_sizes_zero_and_one_by_name() {
    for size in 0_u32..8 {
        let data = [init(), header(size, b"free"), vec![0; 16]].concat();
        let (units, ended, fin) = read_all(&[&data]);
        let want = match size {
            0 => Refusal::ZeroSize,
            1 => Refusal::LargeSize,
            n => Refusal::ShortSize(n),
        };
        assert_eq!(units.len(), 1, "the init before it is kept, size {size}");
        let ended = ended.unwrap_or_else(|| panic!("size {size} was not refused"));
        assert_eq!(ended.reason, EndReason::SourceLost, "size {size}");
        assert_eq!(ended.cause, EndCause::Refused(want), "size {size}");
        assert_eq!(fin.cause, EndCause::Refused(want), "size {size}");
    }
}

#[test]
fn the_size_bound_is_exact() {
    let max = u32::try_from(MAX_BOX).unwrap();
    // At the bound the reader waits for the rest: not refused, nothing yet.
    let mut reader = BoxReader::new();
    let pushed = reader.push(&header(max, b"mdat"));
    assert_eq!(pushed, Pushed::default());
    // One byte over is refused from the header alone, before any body is buffered.
    let mut reader = BoxReader::new();
    let pushed = reader.push(&header(max + 1, b"mdat"));
    assert_eq!(
        pushed.ended.map(|e| e.cause),
        Some(EndCause::Refused(Refusal::TooBig(max + 1)))
    );
    for size in [u32::MAX, 0x8000_0000, max + 4096] {
        let mut reader = BoxReader::new();
        let pushed = reader.push(&header(size, b"free"));
        assert_eq!(
            pushed.ended.map(|e| e.cause),
            Some(EndCause::Refused(Refusal::TooBig(size))),
            "{size}"
        );
    }
}

#[test]
fn a_box_of_size_eight_is_an_empty_box_and_an_unknown_type_is_skipped() {
    for kind in [b"free", b"skip", b"uuid", b"mfra", b"styp", b"sidx"] {
        let data = [
            init(),
            mk(kind, b"zzzz"),
            header(8, kind),
            frag(true),
            wlnd(3),
        ]
        .concat();
        let (units, ended, fin) = read_all(&[&data]);
        assert_eq!(units.len(), 2, "{kind:?}");
        assert!(
            units.iter().all(|u| !u.bytes.windows(4).any(|w| w == kind)),
            "{kind:?} reached MSE"
        );
        assert_eq!(ended, None);
        assert_eq!(fin.reason, EndReason::SourceLost);
        assert_eq!(fin.cause, EndCause::EndBox);
    }
}

#[test]
fn a_wlnd_of_another_size_or_with_a_bad_code_is_refused() {
    for size in [8_u32, 10, 12, 16] {
        let mut data = init();
        data.extend_from_slice(&header(size, b"wlnd"));
        data.extend_from_slice(&vec![2; usize::try_from(size).unwrap() - HEADER]);
        let (_, ended, _) = read_all(&[&data]);
        assert_eq!(
            ended.map(|e| e.cause),
            Some(EndCause::Refused(Refusal::BadEndSize(size))),
            "size {size}"
        );
    }
    for code in [0_u8, 6, 7, 100, 255] {
        let data = [init(), wlnd(code)].concat();
        let (_, ended, fin) = read_all(&[&data]);
        assert_eq!(
            ended.map(|e| e.cause),
            Some(EndCause::Refused(Refusal::BadEndCode(code))),
            "code {code}"
        );
        assert_eq!(fin.reason, EndReason::SourceLost);
    }
}

#[test]
fn a_byte_after_the_end_box_is_source_lost_however_it_arrives() {
    let end = [init(), frag(true), wlnd(5)].concat();
    // In the same chunk: one byte, an unknown box, a whole fragment.
    for trailing in [vec![0_u8], mk(b"free", b"x"), frag(true), wlnd(5)] {
        let data = [end.clone(), trailing.clone()].concat();
        let (_, ended, fin) = read_all(&[&data]);
        assert_eq!(
            ended.map(|e| e.cause),
            Some(EndCause::Refused(Refusal::TrailingAfterEnd)),
            "{trailing:?}"
        );
        assert_eq!(fin.reason, EndReason::SourceLost);
    }
    // In a later chunk.
    let (_, ended, fin) = read_all(&[&end, &[0]]);
    assert_eq!(
        ended.map(|e| e.cause),
        Some(EndCause::Refused(Refusal::TrailingAfterEnd))
    );
    assert_eq!(fin.reason, EndReason::SourceLost);
    // An empty chunk after the end box is not a byte.
    let (_, ended, fin) = read_all(&[&end, &[]]);
    assert_eq!(ended, None);
    assert_eq!(fin.reason, EndReason::Shutdown);
}

#[test]
fn boxes_in_an_order_no_server_sends_are_refused() {
    let cases: [(&str, Vec<u8>); 6] = [
        ("a fragment before the init", frag(true)),
        ("a moof before the init", moof(true)),
        ("an mdat with no moof", [init(), mk(b"mdat", b"x")].concat()),
        ("two moofs", [init(), moof(true), moof(true)].concat()),
        (
            "an init in the middle of a fragment",
            [init(), moof(true), init()].concat(),
        ),
        ("two ftyps", [mk(b"ftyp", b"a"), mk(b"ftyp", b"b")].concat()),
    ];
    for (name, data) in cases {
        let (_, ended, fin) = read_all(&[&data]);
        assert_eq!(
            ended.map(|e| e.cause),
            Some(EndCause::Refused(Refusal::OutOfOrder)),
            "{name}"
        );
        assert_eq!(fin.reason, EndReason::SourceLost, "{name}");
    }
}

#[test]
fn a_refused_reader_stays_refused_and_gives_no_more_units() {
    let mut reader = BoxReader::new();
    let first = reader.push(&header(3, b"free"));
    assert!(first.ended.is_some());
    let again = reader.push(&[init(), frag(true)].concat());
    assert!(again.units.is_empty());
    assert_eq!(
        again.ended.map(|e| e.cause),
        Some(EndCause::Refused(Refusal::ShortSize(3)))
    );
}

#[test]
fn the_reader_does_not_buffer_a_refused_box_body() {
    // The refusal is decided on the header, so a hostile size never makes the reader wait for (and hold) its body.
    let mut reader = BoxReader::new();
    reader.push(&header(u32::MAX, b"mdat"));
    assert!(reader.buf.is_empty());
}

#[test]
fn the_committed_ffmpeg_fixture_reads_as_init_and_two_keyframe_fragments() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../wardenlens-e2e/fixtures/testpattern-320x180.mp4");
    let data = std::fs::read(path).expect("the fixture is committed");
    let (units, ended, fin) = read_all(&[&data]);
    assert_eq!(
        kinds(&units),
        [
            UnitKind::Init,
            UnitKind::Fragment { keyframe: true },
            UnitKind::Fragment { keyframe: true }
        ]
    );
    assert_eq!(ended, None);
    // The file ends with an `mfra`, not a `wlnd`: a stream that ends there has no end box.
    assert_eq!(fin.cause, EndCause::NoEndBox);
}

// ---- the sync-sample test ------------------------------------------------------------------------------------------

fn trun(flags: u32, tail: &[u8]) -> Vec<u8> {
    let mut v = flags.to_be_bytes().to_vec();
    v.extend_from_slice(&1_u32.to_be_bytes());
    v.extend_from_slice(tail);
    mk(b"trun", &v)
}

fn tfhd(flags: u32, tail: &[u8]) -> Vec<u8> {
    let mut v = flags.to_be_bytes().to_vec();
    v.extend_from_slice(&1_u32.to_be_bytes());
    v.extend_from_slice(tail);
    mk(b"tfhd", &v)
}

fn moof_of(parts: &[Vec<u8>]) -> Vec<u8> {
    mk(b"moof", &mk(b"traf", &parts.concat()))
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_be_bytes()).collect()
}

#[test]
fn the_sync_sample_table() {
    const SYNC: u32 = 0x0200_0000;
    const NON_SYNC_FLAGS: u32 = 0x0101_0000;
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        (
            "hub style: per-sample flags, sync",
            moof_of(&[tfhd(0x02_0000, &[]), trun(0x701, &words(&[0, 0, 0, SYNC]))]),
            true,
        ),
        (
            "hub style: per-sample flags, non-sync",
            moof_of(&[
                tfhd(0x02_0000, &[]),
                trun(0x701, &words(&[0, 0, 0, NON_SYNC_FLAGS])),
            ]),
            false,
        ),
        (
            "first-sample flags win over the default",
            moof_of(&[
                tfhd(0x02_0020, &words(&[NON_SYNC_FLAGS])),
                trun(0x05, &words(&[0, SYNC])),
            ]),
            true,
        ),
        (
            "first-sample flags non-sync over a sync default",
            moof_of(&[
                tfhd(0x02_0020, &words(&[SYNC])),
                trun(0x05, &words(&[0, NON_SYNC_FLAGS])),
            ]),
            false,
        ),
        (
            "the default flags apply when the trun says nothing: non-sync",
            moof_of(&[
                tfhd(0x02_0020, &words(&[NON_SYNC_FLAGS])),
                trun(0x01, &words(&[0])),
            ]),
            false,
        ),
        (
            "the default flags apply when the trun says nothing: sync",
            moof_of(&[tfhd(0x02_0020, &words(&[SYNC])), trun(0x01, &words(&[0]))]),
            true,
        ),
        (
            "no flags anywhere is flags 0, a sync sample",
            moof_of(&[tfhd(0x02_0000, &[]), trun(0x01, &words(&[0]))]),
            true,
        ),
        (
            "a tfhd with every optional field before the default flags",
            moof_of(&[
                tfhd(
                    0x01 | 0x02 | 0x08 | 0x10 | 0x20,
                    &words(&[0, 0, 0, 0, 0, NON_SYNC_FLAGS]),
                ),
                trun(0x01, &words(&[0])),
            ]),
            false,
        ),
        (
            "the sample record's own flags follow its duration and size",
            moof_of(&[
                tfhd(0x02_0000, &[]),
                trun(0x300 | 0x400, &words(&[0, 0, NON_SYNC_FLAGS])),
            ]),
            false,
        ),
        ("no traf", mk(b"moof", &mk(b"mfhd", &[0; 8])), false),
        ("no trun", moof_of(&[tfhd(0x02_0000, &[])]), false),
        ("not a box at all", vec![1, 2, 3], false),
        ("empty", Vec::new(), false),
    ];
    for (name, data, want) in cases {
        assert_eq!(fragment_is_keyframe(&data), want, "{name}");
        // The same answer when an mdat follows, as in a fragment.
        let with_mdat = [data.clone(), mk(b"mdat", b"d")].concat();
        assert_eq!(fragment_is_keyframe(&with_mdat), want, "{name} with mdat");
    }
}

#[test]
fn a_trun_cut_short_is_not_a_keyframe_whatever_the_default_says() {
    const SYNC: u32 = 0x0200_0000;
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        (
            "first-sample flags announced but the trun ends before them: not a keyframe, whatever the default says",
            moof_of(&[tfhd(0x02_0020, &words(&[SYNC])), trun(0x05, &words(&[0]))]),
            false,
        ),
        (
            "a sample record's flags announced but cut short: not a keyframe",
            moof_of(&[
                tfhd(0x02_0020, &words(&[SYNC])),
                trun(0x300 | 0x400, &words(&[0, 0])),
            ]),
            false,
        ),
        (
            "the hub's trun cut inside the flags word: not a keyframe",
            moof_of(&[tfhd(0x02_0000, &[]), trun(0x701, &words(&[0, 0, 0]))]),
            false,
        ),
        (
            "a trun of fewer than 8 bytes: not a keyframe",
            moof_of(&[tfhd(0x02_0020, &words(&[SYNC])), mk(b"trun", &[0, 0, 0, 0])]),
            false,
        ),
    ];
    for (name, data, want) in cases {
        assert_eq!(fragment_is_keyframe(&data), want, "{name}");
    }
}

#[test]
fn a_sweep_of_every_prefix_of_a_fragment_never_panics() {
    for keyframe in [true, false] {
        let data = frag(keyframe);
        for end in 0..=data.len() {
            let prefix = data.get(..end).unwrap();
            let got = fragment_is_keyframe(prefix);
            // Only the whole moof is a fragment that can say it is a keyframe.
            if end < moof(keyframe).len() {
                assert!(!got, "prefix {end}");
            }
        }
    }
}

#[test]
fn the_flag_bit_decides_not_the_whole_word() {
    // 0x0001_0000 is the only bit that matters; everything else in the word is dependency information.
    for word in [
        0_u32,
        0x0200_0000,
        0x0100_0000,
        0x00ff_0000 & !NON_SYNC,
        0xfffe_ffff,
    ] {
        let data = moof_of(&[
            tfhd(0x02_0020, &word.to_be_bytes()),
            trun(0x01, &0_u32.to_be_bytes()),
        ]);
        assert!(fragment_is_keyframe(&data), "{word:#x}");
    }
    for word in [NON_SYNC, 0x0101_0000, 0xffff_ffff] {
        let data = moof_of(&[
            tfhd(0x02_0020, &word.to_be_bytes()),
            trun(0x01, &0_u32.to_be_bytes()),
        ]);
        assert!(!fragment_is_keyframe(&data), "{word:#x}");
    }
}

// ---- bounds of a unit, and the cost of a chunk -----------------------------------------------------------------------

use crate::stream::queue::{AppendQueue, MAX_QUEUE_BYTES, Pushed as Queued};
use crate::stream::{MAX_BOX, MAX_UNIT};

#[test]
fn the_largest_units_the_reader_emits_fit_the_queue_beside_each_other() {
    // ftyp and moov at the box bound make the largest init; moof and mdat at the bound make the largest fragment.
    let big = MAX_BOX - HEADER;
    let mut reader = BoxReader::new();
    let mut units = reader.push(&mk(b"ftyp", &vec![0; big])).units;
    let pushed = reader.push(&mk(b"moov", &vec![0; big]));
    assert_eq!(pushed.ended, None);
    units.extend(pushed.units);
    // A fragment of two boxes at the bound: its moof is padded to the bound after a real traf.
    let mut moof_payload = mk(b"traf", &[]);
    moof_payload.resize(big, 0);
    let pushed = reader.push(&mk(b"moof", &moof_payload));
    assert_eq!(pushed.ended, None);
    units.extend(pushed.units);
    let pushed = reader.push(&mk(b"mdat", &vec![0; big]));
    assert_eq!(pushed.ended, None);
    units.extend(pushed.units);
    assert_eq!(units.len(), 2);
    let sizes: Vec<usize> = units.iter().map(|u| u.bytes.len()).collect();
    assert_eq!(sizes, [2 * MAX_BOX, 2 * MAX_BOX]);
    assert!(units.iter().all(|u| u.bytes.len() <= MAX_UNIT));
    let mut q = AppendQueue::new();
    let mut units = units.into_iter();
    assert_eq!(q.push(units.next().unwrap()), Queued::Queued);
    // The fragment is not a keyframe (its traf is empty): it is queued behind the init all the same.
    assert_eq!(q.push(units.next().unwrap()), Queued::Queued);
    assert!(q.bytes() <= MAX_QUEUE_BYTES);
}

#[test]
fn many_boxes_in_one_chunk_leave_only_the_partial_box_buffered() {
    // The reader consumes a chunk with a cursor: afterwards the buffer holds exactly the bytes of the incomplete box.
    let partial = &mk(b"free", &[7; 20])[..13];
    let mut chunk = [init(), frag(true)].concat();
    for _ in 0..1000 {
        chunk.extend_from_slice(&mk(b"free", &[1; 5]));
    }
    chunk.extend_from_slice(partial);
    let mut reader = BoxReader::new();
    let pushed = reader.push(&chunk);
    assert_eq!(pushed.ended, None);
    assert_eq!(pushed.units.len(), 2);
    assert_eq!(reader.buf, partial);
    // Completing it consumes it.
    let rest = &mk(b"free", &[7; 20])[13..];
    assert_eq!(reader.push(rest).ended, None);
    assert!(reader.buf.is_empty());
}
