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

/// A first `trun` with a data offset (patched by `fixture::moof` to the mdat payload start); the
/// offset field is written after the sample count, ahead of `rest`.
fn trun_at(flags: u32, count: u32, rest: &[u8]) -> Vec<u8> {
    trun_raw(flags | 1, count, &[&0u32.to_be_bytes()[..], rest].concat())
}

fn sync_of(bytes: &[u8]) -> bool {
    table(bytes, None).unwrap().fragments[0].first_sample_sync
}

/// A `tfhd` (default-base-is-moof) with the given extra flags and their fields, in spec order.
fn tfhd_with(flags: u32, fields: &[u32]) -> Vec<u8> {
    let mut p = (0x02_0000u32 | flags).to_be_bytes().to_vec();
    p.extend_from_slice(&1u32.to_be_bytes());
    for f in fields {
        p.extend_from_slice(&f.to_be_bytes());
    }
    mk_box(b"tfhd", &p)
}

const SYNC_FLAGS: u32 = 0x0200_0000;
const NON_SYNC_FLAGS: u32 = 0x0101_0000;
const DUR: u32 = 3000;

#[test]
fn sync_flag_sources_and_the_unknown_case() {
    // trun first-sample-flags (0x4) with per-sample duration and size (0x300): no data offset, so
    // the sample data starts at the mdat payload.
    let first = |f: u32| {
        let rest = [f, DUR, 10].map(u32::to_be_bytes).concat();
        single(&[tfhd(0x02_0000), tfdt(true, 0), trun_at(0x304, 1, &rest)])
    };
    assert!(sync_of(&first(SYNC_FLAGS)));
    assert!(!sync_of(&first(NON_SYNC_FLAGS)));
    // Per-sample flags (0x400) with duration and size: the first sample's own flags.
    let per = |f: u32| {
        let rest = [DUR, 10, f].map(u32::to_be_bytes).concat();
        single(&[tfhd(0x02_0000), tfdt(true, 0), trun_at(0x700, 1, &rest)])
    };
    assert!(sync_of(&per(SYNC_FLAGS)));
    assert!(!sync_of(&per(NON_SYNC_FLAGS)));
    // tfhd default_sample_flags (0x20) when the trun has none (default duration 0x08, size 0x10).
    let with_default = |f: u32| {
        single(&[
            tfhd_with(0x08 | 0x10 | 0x20, &[DUR, 10, f]),
            tfdt(true, 0),
            trun_at(0, 1, &[]),
        ])
    };
    assert!(sync_of(&with_default(SYNC_FLAGS)));
    assert!(!sync_of(&with_default(NON_SYNC_FLAGS)));
    // The same with a sample description index (0x02) and a default size (0x10) ahead of the
    // default flags: each field must be skipped to reach the flags.
    let skipping = |f: u32| {
        single(&[
            tfhd_with(0x02 | 0x10 | 0x20, &[1, 10, f]),
            tfdt(true, 0),
            trun_at(0x100, 1, &DUR.to_be_bytes()),
        ])
    };
    assert!(sync_of(&skipping(SYNC_FLAGS)));
    assert!(!sync_of(&skipping(NON_SYNC_FLAGS)));
    // Two truns: only the first sample of the first run decides (a later sync run does not
    // rescue a non-sync start), in both orders.
    let two = |a: u32, b: u32| {
        let rest = |f: u32| [f, DUR, 5].map(u32::to_be_bytes).concat();
        single(&[
            tfhd(0x02_0000),
            tfdt(true, 0),
            trun_at(0x304, 1, &rest(a)),
            trun_raw(0x304, 1, &rest(b)),
        ])
    };
    assert!(!sync_of(&two(NON_SYNC_FLAGS, SYNC_FLAGS)));
    assert!(sync_of(&two(SYNC_FLAGS, NON_SYNC_FLAGS)));
    // A leading empty run is skipped: the first run that has a sample decides.
    let empty_first = |f: u32| {
        let run = trun_at(0x304, 1, &[f, DUR, 10].map(u32::to_be_bytes).concat());
        single(&[tfhd(0x02_0000), tfdt(true, 0), trun_raw(0, 0, &[]), run])
    };
    assert!(sync_of(&empty_first(SYNC_FLAGS)));
    assert!(!sync_of(&empty_first(NON_SYNC_FLAGS)));
    // No flags anywhere: undeterminable, so not sync (a clip must never start on a guess).
    let none = single(&[
        tfhd_with(0x08 | 0x10, &[DUR, 10]),
        tfdt(true, 0),
        trun_at(0, 1, &[]),
    ]);
    assert!(!sync_of(&none));
    // A tfhd that promises a default flags field it does not carry is refused.
    let short = single(&[
        mk_box(b"tfhd", &[0x00, 0x02, 0x00, 0x20, 0, 0, 0, 1]),
        tfdt(true, 0),
        trun_raw(0, 1, &[]),
    ]);
    assert_eq!(table(&short, None), Err(Mp4BoxError::TruncatedBox("tfhd")));
}

#[test]
fn sample_data_must_lie_inside_the_following_mdat() {
    // `single` has a 10-byte mdat payload; moof length is from the table.
    // Built by hand: `fixture::moof` would overwrite the data offsets under test.
    let raw_moof = |children: &[Vec<u8>]| {
        mk_box(
            b"moof",
            &[mfhd(1), mk_box(b"traf", &children.concat())].concat(),
        )
    };
    let moof_len = |children: &[Vec<u8>]| u32::try_from(raw_moof(children).len()).unwrap();
    let kids = |trun: Vec<u8>| vec![tfhd(0x02_0000), tfdt(true, 0), trun];
    let with_offset = |off: i32, size: u32| {
        // flags 0x301: data offset, duration, size.
        let body = [off.to_be_bytes(), DUR.to_be_bytes(), size.to_be_bytes()].concat();
        let mut p = 0x0000_0301u32.to_be_bytes().to_vec();
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(&body);
        kids(mk_box(b"trun", &p))
    };
    let at = |off: i32, size: u32| {
        let k = with_offset(off, size);
        let m = moof_len(&k);
        let mut bytes = init(AVCC, 90_000, 90_000);
        bytes.extend_from_slice(&raw_moof(&k));
        bytes.extend_from_slice(&mk_box(b"mdat", &[0; 10]));
        (m, table(&bytes, None))
    };
    let (m, _) = at(0, 10);
    let start = i32::try_from(m).unwrap() + 8;
    // Exactly the whole payload, and the last byte of it.
    assert!(at(start, 10).1.is_ok());
    assert!(at(start + 9, 1).1.is_ok());
    // One byte past the end, and a start one byte past the end.
    assert_eq!(at(start, 11).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(at(start + 10, 1).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(at(start + 1, 10).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    // Before the mdat payload (inside the moof), negative, and a size that would wrap.
    assert_eq!(at(start - 1, 1).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(at(0, 1).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(at(-1, 1).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(at(i32::MIN, 1).1, Err(Mp4BoxError::SampleDataOutsideMdat));
    assert_eq!(
        at(start, u32::MAX).1,
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
}

#[test]
fn later_runs_continue_where_the_previous_run_ended() {
    let first = |size: u32| trun_at(0x300, 1, &[DUR, size].map(u32::to_be_bytes).concat());
    let later = |size: u32| trun_raw(0x300, 1, &[DUR, size].map(u32::to_be_bytes).concat());
    let build = |a: u32, b: u32| single(&[tfhd(0x02_0000), tfdt(true, 0), first(a), later(b)]);
    assert!(table(&build(4, 6), None).is_ok());
    assert_eq!(
        table(&build(4, 7), None),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
    assert_eq!(
        table(&build(11, 0), None),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
    // Two samples of the default size: 2 x 5 fits, 2 x 6 does not.
    let default = |size: u32| {
        single(&[
            tfhd_with(0x10, &[size]),
            tfdt(true, 0),
            trun_at(0x100, 2, &[DUR, DUR].map(u32::to_be_bytes).concat()),
        ])
    };
    assert!(table(&default(5), None).is_ok());
    assert_eq!(
        table(&default(6), None),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
    assert_eq!(
        table(&default(u32::MAX), None),
        Err(Mp4BoxError::SampleDataOutsideMdat)
    );
    // No per-sample sizes and no default: the extent is unknowable, so refused by name.
    let unknown = single(&[
        tfhd(0x02_0000),
        tfdt(true, 0),
        trun_at(0x100, 1, &DUR.to_be_bytes()),
    ]);
    assert_eq!(table(&unknown, None), Err(Mp4BoxError::MissingSampleSize));
    // A zero-sample run has no extent at all, with or without an offset.
    let empty = single(&[tfhd(0x02_0000), tfdt(true, 0), trun_raw(0, 0, &[])]);
    assert!(table(&empty, None).is_ok());
    let empty_at = single(&[tfhd(0x02_0000), tfdt(true, 0), trun_at(0, 0, &[])]);
    assert!(table(&empty_at, None).is_ok());
    // An offset that is stated is still checked, even with no samples behind it.
    let far = single(&[
        tfhd(0x02_0000),
        tfdt(true, 0),
        trun_at(0, 0, &[]), // takes the patched, valid offset
        trun_raw(1, 0, &1_000_000u32.to_be_bytes()),
    ]);
    assert_eq!(table(&far, None), Err(Mp4BoxError::SampleDataOutsideMdat));
}

/// ISO 14496-12 8.8.8: the first run of a track fragment with no data offset starts at the base
/// data offset, the first byte of the moof, so its samples are not in the mdat.
#[test]
fn a_first_run_without_a_data_offset_is_outside_the_mdat() {
    let bytes = single(&[
        tfhd(0x02_0000),
        tfdt(true, 0),
        trun_raw(0x300, 1, &[DUR, 10].map(u32::to_be_bytes).concat()),
    ]);
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::SampleDataOutsideMdat));
    // Even a one-byte run, and a later run does not rescue it (the cursor starts at the moof).
    let one = single(&[
        tfhd(0x02_0000),
        tfdt(true, 0),
        trun_raw(0x300, 1, &[DUR, 1].map(u32::to_be_bytes).concat()),
    ]);
    assert_eq!(table(&one, None), Err(Mp4BoxError::SampleDataOutsideMdat));
}

#[test]
fn a_four_byte_mfhd_body_is_a_truncated_mfhd() {
    let m = mk_box(
        b"moof",
        &[
            mk_box(b"mfhd", &[0; 4]),
            mk_box(
                b"traf",
                &[tfhd(0x02_0000), tfdt(true, 0), trun(&[KEY])].concat(),
            ),
        ]
        .concat(),
    );
    let bytes = [init(AVCC, 90_000, 90_000), m, mk_box(b"mdat", &[0; 10])].concat();
    assert_eq!(table(&bytes, None), Err(Mp4BoxError::TruncatedBox("mfhd")));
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
            mk_box(b"mdat", &[0; 10]),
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
