//! Tests for `fragment_table` and `init_fields`: structure, bounds, hostile input (P4).

#![expect(
    clippy::similar_names,
    reason = "test code over synthetic data; a panic is a failing test"
)]

use super::fixture::{Sample, fragment, init, mfhd, mk_box, moof, segment, tfdt, tfhd, trun};
use super::*;

const AVCC: &[u8] = &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0xaa, 0xbb];
const KEY: Sample = (3000, 10, true);
const P: Sample = (3000, 10, false);

fn table(bytes: &[u8], stop: Option<u64>) -> Result<FragmentTable, Mp4BoxError> {
    fragment_table(&mut SliceSource(bytes), stop)
}

fn three() -> Vec<u8> {
    segment(
        AVCC,
        &[(0, vec![KEY, P]), (6000, vec![P, P, P]), (15000, vec![KEY])],
    )
}

#[test]
fn lists_every_fragment_with_exact_fields() {
    let bytes = three();
    let t = table(&bytes, None).unwrap();
    assert_eq!(t.timescale, 90_000);
    assert_eq!(t.avcc, AVCC);
    assert_eq!(
        t.init_len,
        u64::try_from(init(AVCC, 90_000, 90_000).len()).unwrap()
    );
    assert_eq!(t.fragments.len(), 3);
    let f = &t.fragments;
    assert_eq!((f[0].tfdt, f[1].tfdt, f[2].tfdt), (0, 6000, 15000));
    assert_eq!(
        (
            f[0].duration_ticks,
            f[1].duration_ticks,
            f[2].duration_ticks
        ),
        (6000, 9000, 3000)
    );
    assert_eq!(
        (f[0].sample_count, f[1].sample_count, f[2].sample_count),
        (2, 3, 1)
    );
    assert_eq!(
        (
            f[0].first_sample_sync,
            f[1].first_sample_sync,
            f[2].first_sample_sync
        ),
        (true, false, true)
    );
    // Fragments abut: each starts where the previous moof + mdat ended.
    assert_eq!(f[0].offset, t.init_len);
    assert_eq!(f[1].offset, f[0].offset + f[0].total_len().unwrap());
    assert_eq!(f[2].offset, f[1].offset + f[1].total_len().unwrap());
    assert_eq!(f[0].mdat_len, 8 + 20);
    assert!(f.iter().all(|e| e.tfdt_wide));
}

#[test]
fn patch_offsets_point_at_the_fields() {
    let bytes = three();
    let t = table(&bytes, None).unwrap();
    for (i, e) in t.fragments.iter().enumerate() {
        let at = usize::try_from(e.offset).unwrap();
        let seq = at + usize::try_from(e.seq_offset).unwrap();
        assert_eq!(
            u32::from_be_bytes(bytes[seq..seq + 4].try_into().unwrap()),
            u32::try_from(i + 1).unwrap()
        );
        let td = at + usize::try_from(e.tfdt_offset).unwrap();
        assert_eq!(
            u64::from_be_bytes(bytes[td..td + 8].try_into().unwrap()),
            e.tfdt
        );
    }
}

#[test]
fn stop_at_ticks_stops_at_the_first_fragment_starting_at_or_after() {
    let bytes = three();
    let n = |stop| table(&bytes, Some(stop)).unwrap().fragments.len();
    assert_eq!(n(6001), 2); // fragment at 6000 starts before the stop
    assert_eq!(n(6000), 1); // exactly at the stop: not included
    assert_eq!(n(1), 1);
    assert_eq!(n(0), 1, "the first fragment is always recorded");
    assert_eq!(n(15001), 3);
    assert_eq!(table(&bytes, None).unwrap().fragments.len(), 3);
}

#[test]
fn stop_does_not_read_past_the_stop() {
    // A malformed fragment after the stop is never reached.
    let mut bytes = segment(AVCC, &[(0, vec![KEY]), (3000, vec![KEY])]);
    bytes.extend_from_slice(&moof(3, &[tfhd(0x02_0000)])); // no tfdt, no mdat
    assert!(table(&bytes, None).is_err());
    assert_eq!(table(&bytes, Some(3000)).unwrap().fragments.len(), 1);
}

#[test]
fn tfdt_version_zero_is_read_and_flagged_narrow() {
    let mut bytes = init(AVCC, 90_000, 90_000);
    let m = moof(1, &[tfhd(0x02_0000), tfdt(false, 777), trun(&[KEY])]);
    bytes.extend_from_slice(&m);
    bytes.extend_from_slice(&mk_box(b"mdat", &[0; 10]));
    let t = table(&bytes, None).unwrap();
    assert_eq!(t.fragments[0].tfdt, 777);
    assert!(!t.fragments[0].tfdt_wide);
}

fn single(first: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = init(AVCC, 90_000, 90_000);
    bytes.extend_from_slice(&moof(1, first));
    bytes.extend_from_slice(&mk_box(b"mdat", &[0; 10]));
    bytes
}

fn trun_raw(flags: u32, count: u32, rest: &[u8]) -> Vec<u8> {
    let mut p = flags.to_be_bytes().to_vec();
    p.extend_from_slice(&count.to_be_bytes());
    p.extend_from_slice(rest);
    mk_box(b"trun", &p)
}

fn sync_of(bytes: &[u8]) -> bool {
    table(bytes, None).unwrap().fragments[0].first_sample_sync
}

#[test]
fn sync_flag_sources_and_the_unknown_case() {
    let dur = 3000u32.to_be_bytes();
    let sync_flags = 0x0200_0000u32.to_be_bytes();
    let non_sync = 0x0101_0000u32.to_be_bytes();
    // trun first-sample-flags (0x4), data_offset (0x1), per-sample duration (0x100).
    let first = |f: [u8; 4]| {
        let rest = [&0u32.to_be_bytes()[..], &f[..], &dur[..]].concat();
        single(&[tfhd(0x02_0000), tfdt(true, 0), trun_raw(0x105, 1, &rest)])
    };
    assert!(sync_of(&first(sync_flags)));
    assert!(!sync_of(&first(non_sync)));
    // per-sample flags (0x400) with duration and size: the first sample's own flags.
    let per = |f: [u8; 4]| {
        let rest = [&dur[..], &10u32.to_be_bytes()[..], &f[..]].concat();
        single(&[tfhd(0x02_0000), tfdt(true, 0), trun_raw(0x700, 1, &rest)])
    };
    assert!(sync_of(&per(sync_flags)));
    assert!(!sync_of(&per(non_sync)));
    // tfhd default_sample_flags (0x20) when the trun has none.
    let with_default = |f: [u8; 4]| {
        let mut p = (0x02_0000u32 | 0x20 | 0x08).to_be_bytes().to_vec();
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(&dur); // default duration
        p.extend_from_slice(&f); // default flags
        single(&[mk_box(b"tfhd", &p), tfdt(true, 0), trun_raw(0, 1, &[])])
    };
    assert!(sync_of(&with_default(sync_flags)));
    assert!(!sync_of(&with_default(non_sync)));
    // No flags anywhere: undeterminable, so not sync (a clip must never start on a guess).
    let none = single(&[tfhd(0x02_0000 | 0x08), tfdt(true, 0), trun_raw(0, 1, &[])]);
    // tfhd above sets 0x08 without a default duration field: build a correct one.
    let mut p = (0x02_0000u32 | 0x08).to_be_bytes().to_vec();
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&dur);
    let none_ok = single(&[mk_box(b"tfhd", &p), tfdt(true, 0), trun_raw(0, 1, &[])]);
    assert!(table(&none, None).is_err(), "truncated tfhd is refused");
    assert!(!sync_of(&none_ok));
}

#[test]
fn a_tfhd_base_data_offset_is_refused() {
    let bytes = single(&[tfhd(0x01), tfdt(true, 0), trun(&[KEY])]);
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::InvalidField("tfhd")));
}

#[test]
fn structure_errors_one_per_variant() {
    let ok_traf = || vec![tfhd(0x02_0000), tfdt(true, 0), trun(&[KEY])];
    // Duplicate and missing boxes inside the moof.
    let dup_tfdt = single(&[tfhd(0x02_0000), tfdt(true, 0), tfdt(true, 0), trun(&[KEY])]);
    assert_eq!(
        table(&dup_tfdt, None),
        Err(Mp4BoxError::DuplicateBox("tfdt"))
    );
    let dup_tfhd = single(&[
        tfhd(0x02_0000),
        tfhd(0x02_0000),
        tfdt(true, 0),
        trun(&[KEY]),
    ]);
    assert_eq!(
        table(&dup_tfhd, None),
        Err(Mp4BoxError::DuplicateBox("tfhd"))
    );
    let no_tfdt = single(&[tfhd(0x02_0000), trun(&[KEY])]);
    assert_eq!(table(&no_tfdt, None), Err(Mp4BoxError::MissingBox("tfdt")));
    let no_tfhd = single(&[tfdt(true, 0), trun(&[KEY])]);
    assert_eq!(table(&no_tfhd, None), Err(Mp4BoxError::MissingBox("tfhd")));
    let bad_tfdt = single(&[
        tfhd(0x02_0000),
        mk_box(b"tfdt", &[2, 0, 0, 0, 0, 0, 0, 0]),
        trun(&[KEY]),
    ]);
    assert_eq!(
        table(&bad_tfdt, None),
        Err(Mp4BoxError::InvalidField("tfdt"))
    );
    // Two trafs, two mfhd, no traf, no mfhd.
    let two_traf = {
        let t = mk_box(b"traf", &ok_traf().concat());
        let m = mk_box(b"moof", &[mfhd(1), t.clone(), t].concat());
        [init(AVCC, 90_000, 90_000), m, mk_box(b"mdat", &[0; 10])].concat()
    };
    assert_eq!(
        table(&two_traf, None),
        Err(Mp4BoxError::DuplicateBox("traf"))
    );
    let two_mfhd = {
        let m = mk_box(
            b"moof",
            &[mfhd(1), mfhd(2), mk_box(b"traf", &ok_traf().concat())].concat(),
        );
        [init(AVCC, 90_000, 90_000), m, mk_box(b"mdat", &[0; 10])].concat()
    };
    assert_eq!(
        table(&two_mfhd, None),
        Err(Mp4BoxError::DuplicateBox("mfhd"))
    );
    let no_traf = [
        init(AVCC, 90_000, 90_000),
        mk_box(b"moof", &mfhd(1)),
        mk_box(b"mdat", &[0; 10]),
    ]
    .concat();
    assert_eq!(table(&no_traf, None), Err(Mp4BoxError::MissingBox("traf")));
    let no_mfhd = [
        init(AVCC, 90_000, 90_000),
        mk_box(b"moof", &mk_box(b"traf", &ok_traf().concat())),
        mk_box(b"mdat", &[0; 10]),
    ]
    .concat();
    assert_eq!(table(&no_mfhd, None), Err(Mp4BoxError::MissingBox("mfhd")));
}

#[test]
fn file_level_errors() {
    let frag = fragment(1, 0, &[KEY], 1);
    let ini = init(AVCC, 90_000, 90_000);
    // No ftyp first.
    assert_eq!(table(&frag, None), Err(Mp4BoxError::MissingBox("ftyp")));
    assert_eq!(table(&[], None), Err(Mp4BoxError::MissingBox("ftyp")));
    // moof before moov.
    let ftyp = ini[..20].to_vec(); // 8-byte header + 12-byte ftyp payload
    assert_eq!(
        table(&[ftyp.clone(), frag.clone()].concat(), None),
        Err(Mp4BoxError::FragmentBeforeMoov)
    );
    // Duplicate ftyp and moov.
    assert_eq!(
        table(&[ini.clone(), ftyp.clone(), frag.clone()].concat(), None),
        Err(Mp4BoxError::DuplicateBox("ftyp"))
    );
    let moov_only = ini[ftyp.len()..].to_vec();
    assert_eq!(
        table(&[ini.clone(), moov_only, frag.clone()].concat(), None),
        Err(Mp4BoxError::DuplicateBox("moov"))
    );
    // No fragments at all, no moov at all.
    assert_eq!(table(&ini, None), Err(Mp4BoxError::MissingBox("moof+mdat")));
    assert_eq!(table(&ftyp, None), Err(Mp4BoxError::MissingBox("moov")));
    // An mdat with no moof before it.
    assert_eq!(
        table(&[ini.clone(), mk_box(b"mdat", &[0; 4])].concat(), None),
        Err(Mp4BoxError::MisplacedBox("mdat"))
    );
    // A moof not followed by an mdat, and a moof at the end of the file.
    let moof_alone = moof(1, &[tfhd(0x02_0000), tfdt(true, 0), trun(&[KEY])]);
    assert_eq!(
        table(&[ini.clone(), moof_alone.clone()].concat(), None),
        Err(Mp4BoxError::IncompleteFragment)
    );
    assert_eq!(
        table(
            &[ini.clone(), moof_alone.clone(), mk_box(b"free", &[0; 4])].concat(),
            None
        ),
        Err(Mp4BoxError::IncompleteFragment)
    );
    // A trailing partial header after a fragment.
    assert_eq!(
        table(&[ini, frag, vec![0, 0, 0]].concat(), None),
        Err(Mp4BoxError::TrailingPartialBox)
    );
}

#[test]
fn init_without_avcc_or_with_a_second_trak_is_refused() {
    // Replace the avcC fourcc: nothing named avcC inside avc1.
    let mut bytes = three();
    let at = bytes.windows(4).position(|w| w == b"avcC").unwrap();
    bytes[at..at + 4].copy_from_slice(b"avcX");
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::MissingBox("avcC")));
    // An hvc1 entry instead of avc1.
    let mut bytes = three();
    let at = bytes.windows(4).position(|w| w == b"avc1").unwrap();
    bytes[at..at + 4].copy_from_slice(b"hvc1");
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::MissingBox("avcC")));
}

#[test]
fn init_len_is_bounded_by_the_payload_cap() {
    let mut bytes = init(AVCC, 90_000, 90_000);
    // A big free box between moov and the first moof pushes the init past the cap.
    let pad = usize::try_from(MAX_PAYLOAD_LEN).unwrap();
    bytes.extend_from_slice(&mk_box(b"free", &vec![0; pad]));
    bytes.extend_from_slice(&fragment(1, 0, &[KEY], 1));
    assert!(matches!(
        table(&bytes, None),
        Err(Mp4BoxError::PayloadTooLarge { .. })
    ));
}

#[test]
fn init_len_boundary_is_exactly_the_payload_cap() {
    let base = init(AVCC, 90_000, 90_000);
    let cap = usize::try_from(MAX_PAYLOAD_LEN).unwrap();
    let with_pad = |init_len: usize| {
        let mut bytes = base.clone();
        bytes.extend_from_slice(&mk_box(b"free", &vec![0; init_len - base.len() - 8]));
        assert_eq!(bytes.len(), init_len);
        bytes.extend_from_slice(&fragment(1, 0, &[KEY], 1));
        bytes
    };
    assert_eq!(
        table(&with_pad(cap), None).unwrap().init_len,
        MAX_PAYLOAD_LEN
    );
    assert_eq!(
        table(&with_pad(cap + 1), None),
        Err(Mp4BoxError::PayloadTooLarge {
            len: MAX_PAYLOAD_LEN + 1
        })
    );
}

#[test]
fn a_moof_over_the_payload_cap_is_refused_without_reading_it() {
    let mut bytes = init(AVCC, 90_000, 90_000);
    let big = usize::try_from(MAX_PAYLOAD_LEN).unwrap() + 1;
    bytes.extend_from_slice(&mk_box(b"moof", &vec![0; big]));
    bytes.extend_from_slice(&mk_box(b"mdat", &[0; 4]));
    assert!(matches!(
        table(&bytes, None),
        Err(Mp4BoxError::PayloadTooLarge { .. })
    ));
}

#[test]
fn fragment_count_is_capped_at_the_parser_cap() {
    let frag = |seq: u32| {
        [
            moof(seq, &[tfhd(0x02_0000), tfdt(true, 0), trun(&[KEY])]),
            mk_box(b"mdat", &[0; 1]),
        ]
        .concat()
    };
    let one = frag(1);
    let mut bytes = init(AVCC, 90_000, 90_000);
    let max = usize::try_from(MAX_FRAGMENTS).unwrap();
    for _ in 0..max {
        bytes.extend_from_slice(&one);
    }
    assert_eq!(table(&bytes, None).unwrap().fragments.len(), max);
    bytes.extend_from_slice(&one);
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::TooManyFragments));
}

#[test]
fn a_file_over_the_length_cap_is_refused() {
    struct Big;
    impl ByteSource for Big {
        fn byte_len(&self) -> u64 {
            MAX_FILE_LEN + 1
        }
        fn read_exact_at(&mut self, _: u64, _: &mut [u8]) -> Result<(), SourceError> {
            Err(SourceError)
        }
    }
    assert_eq!(
        fragment_table(&mut Big, None),
        Err(Mp4BoxError::FileTooLarge {
            len: MAX_FILE_LEN + 1
        })
    );
}

#[test]
fn a_failing_source_is_reported_as_a_source_error() {
    struct Failing(u64);
    impl ByteSource for Failing {
        fn byte_len(&self) -> u64 {
            self.0
        }
        fn read_exact_at(&mut self, _: u64, _: &mut [u8]) -> Result<(), SourceError> {
            Err(SourceError)
        }
    }
    assert_eq!(
        fragment_table(&mut Failing(100), None),
        Err(Mp4BoxError::Source(SourceError))
    );
}

#[test]
fn every_prefix_of_a_segment_is_refused_or_walked_without_panic() {
    let bytes = three();
    let full = table(&bytes, None).unwrap().fragments.len();
    for len in 0..bytes.len() {
        // Either an error or a shorter table; never a panic.
        if let Ok(t) = table(&bytes[..len], None) {
            assert!(t.fragments.len() < full, "prefix {len} walked fully");
        }
    }
}

#[test]
fn every_single_byte_corruption_is_refused_or_walked_without_panic() {
    let bytes = three();
    for i in 0..bytes.len() {
        for v in [0u8, 0xff, 0x80] {
            let mut b = bytes.clone();
            b[i] = v;
            let _ = table(&b, None);
            let _ = table(&b, Some(1));
        }
    }
}

#[test]
fn init_fields_locates_both_duration_fields() {
    let ini = init(AVCC, 90_000, 48_000);
    let f = init_fields(&ini).unwrap();
    assert_eq!(f.mvhd_timescale, 48_000);
    assert!(!f.mvhd_duration_wide);
    assert_eq!(
        ini[f.mvhd_duration_offset..f.mvhd_duration_offset + 4],
        [0xee; 4]
    );
    let (at, wide) = f.mehd_duration.unwrap();
    assert!(wide);
    assert_eq!(ini[at..at + 8], [0xee; 8]);
}

#[test]
fn init_fields_errors() {
    let ini = init(AVCC, 90_000, 90_000);
    assert_eq!(init_fields(&[]), Err(Mp4BoxError::MissingBox("moov")));
    assert_eq!(
        init_fields(&[ini.clone(), ini[20..].to_vec()].concat()),
        Err(Mp4BoxError::DuplicateBox("moov"))
    );
    let no_mvhd = mk_box(b"moov", &mk_box(b"trak", &[]));
    assert_eq!(init_fields(&no_mvhd), Err(Mp4BoxError::MissingBox("mvhd")));
    let mvhd = |version: u8, len: usize| {
        let mut p = vec![version, 0, 0, 0];
        p.resize(len, 0);
        mk_box(b"mvhd", &p)
    };
    assert_eq!(
        init_fields(&mk_box(b"moov", &mvhd(2, 100))),
        Err(Mp4BoxError::InvalidField("mvhd"))
    );
    assert_eq!(
        init_fields(&mk_box(b"moov", &mvhd(0, 19))),
        Err(Mp4BoxError::TruncatedBox("mvhd"))
    );
    assert!(init_fields(&mk_box(b"moov", &mvhd(0, 20))).is_ok());
    assert_eq!(
        init_fields(&mk_box(b"moov", &[mvhd(0, 100), mvhd(0, 100)].concat())),
        Err(Mp4BoxError::DuplicateBox("mvhd"))
    );
    let mehd = |version: u8, len: usize| {
        let mut p = vec![version, 0, 0, 0];
        p.resize(len, 0);
        mk_box(b"mvex", &mk_box(b"mehd", &p))
    };
    let with = |m: Vec<u8>| mk_box(b"moov", &[mvhd(0, 100), m].concat());
    assert_eq!(
        init_fields(&with(mehd(2, 12))),
        Err(Mp4BoxError::InvalidField("mehd"))
    );
    assert_eq!(
        init_fields(&with(mehd(1, 11))),
        Err(Mp4BoxError::TruncatedBox("mehd"))
    );
    assert_eq!(
        init_fields(&with(mehd(0, 7))),
        Err(Mp4BoxError::TruncatedBox("mehd"))
    );
    assert_eq!(
        init_fields(&with(mehd(0, 8)))
            .unwrap()
            .mehd_duration
            .map(|m| m.1),
        Some(false)
    );
    assert_eq!(
        init_fields(&with([mehd(0, 8), mehd(0, 8)].concat())),
        Err(Mp4BoxError::DuplicateBox("mehd"))
    );
}
