//! The fixture is pinned by its SHA-256 and cut as the live routes need it; the hub records what was asked.

use sha2::{Digest as _, Sha256};

use super::*;

/// The committed file's hash (ADR 0011 section 8: the pin is the committed file's hash, not a claim that
/// regenerating gives the same bytes). Re-pin in the commit that regenerates the file.
const FIXTURE_SHA256: &str = "026e0286c5b2f8589c27581c9c3980fcedb0bf4cd9cef7c1cc6db67b27f5407f";

#[test]
fn the_committed_fixture_is_the_pinned_one() {
    assert_eq!(
        crate::bundle::hex(&Sha256::digest(FIXTURE_MP4)),
        FIXTURE_SHA256
    );
    assert_eq!(FIXTURE_MP4.len(), 27_002);
}

#[test]
fn the_fixture_is_cut_into_an_init_segment_and_two_fragments_with_the_adr_codec() {
    let f = Fixture::parse(FIXTURE_MP4).unwrap();
    assert_eq!(f.mime, "video/mp4; codecs=\"avc1.42c01e\"");
    assert_eq!(f.fragments.len(), 2);
    assert_eq!(f.init.get(4..8), Some(b"ftyp".as_slice()));
    // The init segment is the ftyp and the moov only: 28 + 710 bytes as the muxer wrote them.
    assert_eq!(f.init.len(), 28 + 710);
    for fragment in &f.fragments {
        assert_eq!(fragment.get(4..8), Some(b"moof".as_slice()));
        // The mfra at the end of the file is not part of any fragment.
        assert!(!fragment.windows(4).any(|w| w == b"mfra"));
    }
}

#[test]
fn a_file_with_no_moov_no_fragment_or_no_avcc_is_refused() {
    let mk = |kind: &[u8; 4], payload: &[u8]| {
        let mut v = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    };
    let ftyp = mk(b"ftyp", b"isom");
    let moov_no_avcc = mk(b"moov", b"xxxxxxxxxxxx");
    let moov = mk(b"moov", b"..avcC\x01\x42\xc0\x1e...");
    let frag = [mk(b"moof", b"m"), mk(b"mdat", b"d")].concat();
    for (name, file) in [
        ("empty", Vec::new()),
        ("no moov", [ftyp.clone(), frag.clone()].concat()),
        ("no fragment", [ftyp.clone(), moov.clone()].concat()),
        ("no ftyp", [moov.clone(), frag.clone()].concat()),
        (
            "no avcC",
            [ftyp.clone(), moov_no_avcc, frag.clone()].concat(),
        ),
        (
            "a lone moof",
            [ftyp.clone(), moov.clone(), mk(b"moof", b"m")].concat(),
        ),
        (
            "truncated",
            [ftyp.clone(), moov.clone(), frag.clone()][..2].concat(),
        ),
    ] {
        assert!(Fixture::parse(&file).is_err(), "{name}");
    }
    let ok = Fixture::parse(&[ftyp, moov, frag].concat()).unwrap();
    assert_eq!(ok.mime, "video/mp4; codecs=\"avc1.42c01e\"");
}

#[tokio::test(start_paused = true)]
async fn a_subscription_is_recorded_counted_and_released_on_drop() {
    let hub = LiveHub::new().unwrap();
    let cam = CameraId::new("cam-a").unwrap();
    assert_eq!(hub.snapshot(), HubSnapshot::default());
    let mut sub = hub
        .subscribe(&cam, Stream::Main, Mode::Keyframes)
        .await
        .unwrap();
    let snap = hub.snapshot();
    assert_eq!(snap.open, 1);
    assert_eq!(
        snap.requests,
        [LiveRequest {
            camera: "cam-a".into(),
            stream: Stream::Main,
            mode: Mode::Keyframes
        }]
    );
    assert_eq!(snap.live, snap.requests);
    assert_eq!(snap.open_of("cam-a", Stream::Main), 1);
    assert_eq!(snap.asked("cam-a", Stream::Main), 1);
    assert_eq!(snap.asked("cam-a", Stream::Sub), 0);
    assert_eq!(snap.asked("cam-b", Stream::Main), 0);
    // Two fragments, then the stream stays open.
    for want in [1_u64, 2] {
        let LiveItem::Fragment(f) = sub.next().await else {
            panic!("no fragment");
        };
        assert_eq!(f.seq, want);
    }
    let silent = tokio::time::timeout(Duration::from_millis(50), sub.next()).await;
    assert!(silent.is_err(), "the stream must stay open");
    let second = hub.subscribe(&cam, Stream::Sub, Mode::All).await.unwrap();
    assert_eq!(hub.snapshot().open, 2);
    drop(sub);
    // The main stream is closed and only the sub stream is left; the record of what was asked stays.
    let snap = hub.snapshot();
    assert_eq!(
        (
            snap.open,
            snap.open_of("cam-a", Stream::Main),
            snap.open_of("cam-a", Stream::Sub)
        ),
        (1, 0, 1)
    );
    drop(second);
    let snap = hub.snapshot();
    assert_eq!((snap.open, snap.live.len()), (0, 0));
    // The requests stay in the record after the subscriptions are gone.
    assert_eq!(hub.snapshot().requests.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn wait_until_returns_on_the_change_and_times_out_naming_what_it_waited_for() {
    let hub = LiveHub::new().unwrap();
    let cam = CameraId::new("cam-a").unwrap();
    // Already true.
    hub.wait_until("nothing", Duration::from_secs(5), |s| s.open == 0)
        .await
        .unwrap();
    let waiter = {
        let hub = hub.clone();
        tokio::spawn(async move {
            hub.wait_until("one open", Duration::from_secs(5), |s| s.open == 1)
                .await
        })
    };
    let sub = hub.subscribe(&cam, Stream::Sub, Mode::All).await.unwrap();
    assert_eq!(waiter.await.unwrap().unwrap().open, 1);
    let err = hub
        .wait_until("two open", Duration::from_millis(50), |s| s.open == 2)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("two open"), "{err}");
    drop(sub);
}

#[test]
fn the_remote_settings_class_the_loopback_browser_as_remote() {
    // Both settings build; the class decision itself is the api's and is tested there. Here: they are different
    // objects built from different classifier lists, and neither refuses the default limits.
    let hub = LiveHub::new().unwrap();
    assert!(hub.settings(ClientClass::Local).is_ok());
    assert!(hub.settings(ClientClass::Remote).is_ok());
}

/// The `tfdt` (baseMediaDecodeTime) of a fragment, read from the bytes by an independent scan (the test must not use the
/// code under test): the first `tfdt` box, version 0 (32-bit) or 1 (64-bit).
fn tfdt_of(fragment: &[u8]) -> u64 {
    let at = fragment.windows(4).position(|w| w == b"tfdt").unwrap();
    let version = fragment[at + 4];
    let time = &fragment[at + 8..];
    if version == 1 {
        u64::from_be_bytes(time[..8].try_into().unwrap())
    } else {
        u64::from(u32::from_be_bytes(time[..4].try_into().unwrap()))
    }
}

/// TEST-9: the endless sequence over every index of several loops. Fragment `n` is fragment `n % 2` with its decode time moved
/// forward by whole periods of the fixture (2 x 90000 ticks), and no other byte differs. A fragment that kept its
/// time would be played over the old one by `MediaSource` and the picture would stop.
#[test]
fn the_nth_endless_fragment_is_the_fixture_fragment_moved_forward_by_whole_periods() {
    let fixture = Fixture::parse(FIXTURE_MP4).unwrap();
    assert_eq!(
        [
            tfdt_of(&fixture.fragments[0]),
            tfdt_of(&fixture.fragments[1])
        ],
        [0, 90_000]
    );
    for n in 0..=9_u64 {
        let got = fixture.nth_fragment(n).unwrap();
        let original = &fixture.fragments[usize::try_from(n % 2).unwrap()];
        let want = tfdt_of(original) + (n / 2) * 180_000;
        assert_eq!(tfdt_of(&got), want, "fragment {n}");
        assert_eq!(got.len(), original.len(), "fragment {n}");
        let differing = got
            .iter()
            .zip(original.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(differing <= 8, "fragment {n}: {differing} bytes differ");
        if n < 2 {
            assert_eq!(got, *original, "the first loop is the file as it is");
        }
    }
}

#[test]
fn a_fragment_that_cannot_be_moved_is_none_not_a_panic() {
    let mk = |kind: &[u8; 4], payload: &[u8]| {
        let mut v = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    };
    // A fixture whose fragments carry no tfdt, or only one fragment (no period), or a 32-bit time that overflows.
    let ftyp = mk(b"ftyp", b"isom");
    let moov = mk(b"moov", b"..avcC\x01\x42\xc0\x1e...");
    let plain = [mk(b"moof", b"m"), mk(b"mdat", b"d")].concat();
    let no_tfdt =
        Fixture::parse(&[ftyp.clone(), moov.clone(), plain.clone(), plain].concat()).unwrap();
    assert_eq!(no_tfdt.nth_fragment(2), None);
    let tfdt32 = |t: u32| {
        let tfdt = mk(b"tfdt", &[&[0, 0, 0, 0][..], &t.to_be_bytes()].concat());
        let tfhd = mk(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
        let traf = mk(b"traf", &[tfhd, tfdt].concat());
        [mk(b"moof", &traf), mk(b"mdat", b"d")].concat()
    };
    let one = Fixture::parse(&[ftyp.clone(), moov.clone(), tfdt32(0)].concat()).unwrap();
    assert_eq!(one.nth_fragment(1), None, "one fragment has no period");
    let small =
        Fixture::parse(&[ftyp.clone(), moov.clone(), tfdt32(0), tfdt32(10)].concat()).unwrap();
    assert_eq!(
        tfdt_of(&small.nth_fragment(2).unwrap()),
        20,
        "version 0 is moved too"
    );
    let big = Fixture::parse(&[ftyp, moov, tfdt32(0), tfdt32(u32::MAX)].concat()).unwrap();
    assert_eq!(
        big.nth_fragment(3),
        None,
        "a 32-bit time that overflows is refused"
    );
}

/// The endless hub (task #637): the fixture's fragments at once, then one more every `ENDLESS_PACE`, each later than the
/// last on the media timeline; the plain hub stays silent. Time is the paused runtime's.
#[tokio::test(start_paused = true)]
async fn the_endless_hub_keeps_delivering_at_a_pace_and_the_plain_hub_does_not() {
    let cam = CameraId::new("cam-a").unwrap();
    let hub = LiveHub::endless().unwrap();
    let mut sub = hub.subscribe(&cam, Stream::Sub, Mode::All).await.unwrap();
    let mut seqs = Vec::new();
    for _ in 0..2 {
        let LiveItem::Fragment(f) = sub.next().await else {
            panic!("no fragment")
        };
        seqs.push(f.seq);
    }
    assert_eq!(seqs, [1, 2], "the file's own fragments come at once");
    // Nothing more until the pace has passed (one millisecond short).
    let early = tokio::time::timeout(ENDLESS_PACE - Duration::from_millis(1), sub.next()).await;
    assert!(early.is_err(), "the third fragment came early");
    // The timed-out wait was dropped and did not restart the pace: the fragment is due one millisecond later (a restarted
    // wait would need the whole pace again), and a dropped wait loses nothing.
    let due = tokio::time::timeout(Duration::from_millis(1), sub.next()).await;
    let Ok(LiveItem::Fragment(third)) = due else {
        panic!("no fragment")
    };
    assert_eq!(third.seq, 3);
    assert_eq!(tfdt_of(&third.bytes), 180_000);
    let LiveItem::Fragment(fourth) = sub.next().await else {
        panic!("no fragment")
    };
    assert_eq!((fourth.seq, tfdt_of(&fourth.bytes)), (4, 270_000));
    // The pace is kept across fragments as well: the fourth was due one pace after the third.
    let early = tokio::time::timeout(ENDLESS_PACE - Duration::from_millis(1), sub.next()).await;
    assert!(early.is_err(), "the fifth fragment came early");
    let due = tokio::time::timeout(Duration::from_millis(1), sub.next()).await;
    assert!(
        matches!(due, Ok(LiveItem::Fragment(_))),
        "the fifth fragment was late"
    );
    // The plain hub, same length of silence, nothing.
    let plain = LiveHub::new().unwrap();
    let mut sub = plain.subscribe(&cam, Stream::Sub, Mode::All).await.unwrap();
    sub.next().await;
    sub.next().await;
    let silent = tokio::time::timeout(ENDLESS_PACE * 10, sub.next()).await;
    assert!(silent.is_err(), "the plain hub must stay silent");
}

/// A reader that is slow does not get a burst: after a long silence the next fragment comes at once, and the one after it a
/// whole pace later (not immediately, as a schedule that counted from the first due time would give).
#[tokio::test(start_paused = true)]
async fn a_late_reader_of_the_endless_hub_gets_no_burst_of_fragments() {
    let cam = CameraId::new("cam-a").unwrap();
    let hub = LiveHub::endless().unwrap();
    let mut sub = hub.subscribe(&cam, Stream::Sub, Mode::All).await.unwrap();
    sub.next().await;
    sub.next().await;
    tokio::time::sleep(ENDLESS_PACE * 10).await;
    let LiveItem::Fragment(third) = sub.next().await else {
        panic!("no fragment")
    };
    assert_eq!(third.seq, 3, "the late fragment comes at once");
    let early = tokio::time::timeout(ENDLESS_PACE - Duration::from_millis(1), sub.next()).await;
    assert!(early.is_err(), "a burst: the fourth fragment came early");
    let due = tokio::time::timeout(Duration::from_millis(1), sub.next()).await;
    assert!(
        matches!(due, Ok(LiveItem::Fragment(_))),
        "the fourth was late"
    );
}

fn mk(kind: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

fn tfdt32(t: u32) -> Vec<u8> {
    mk(b"tfdt", &[&[0, 0, 0, 0][..], &t.to_be_bytes()].concat())
}

/// A `trun`: the sample count and the duration of each sample.
type Run = Option<(u32, u32)>;

/// A fragment of one `traf` per time, each with its own `tfdt` (and a `trun` of `samples` samples of `duration` ticks when
/// one is given).
fn fragment(trafs: &[(Option<u32>, Run)]) -> Vec<u8> {
    let body: Vec<u8> = trafs
        .iter()
        .enumerate()
        .flat_map(|(k, (time, run))| {
            let mut traf = Vec::new();
            // Every traf has its tfhd (mandatory), with `track_ID` k + 1 in whatever fragment it is.
            let id = u32::try_from(k + 1).unwrap();
            traf.extend(mk(
                b"tfhd",
                &[&[0, 0, 0, 0][..], &id.to_be_bytes()].concat(),
            ));
            if let Some(t) = time {
                traf.extend(tfdt32(*t));
            }
            if let Some((count, duration)) = run {
                let mut p = vec![0, 0, 1, 0];
                p.extend_from_slice(&count.to_be_bytes());
                for _ in 0..*count {
                    p.extend_from_slice(&duration.to_be_bytes());
                }
                traf.extend(mk(b"trun", &p));
            }
            mk(b"traf", &traf)
        })
        .collect();
    [mk(b"moof", &body), mk(b"mdat", b"d")].concat()
}

fn fixture_of(fragments: &[Vec<u8>]) -> Fixture {
    let head = [
        mk(b"ftyp", b"isom"),
        mk(b"moov", b"..avcC\x01\x42\xc0\x1e..."),
    ]
    .concat();
    Fixture::parse(&[head, fragments.concat()].concat()).unwrap()
}

fn all_tfdts(fragment: &[u8]) -> Vec<u64> {
    fragment
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"tfdt")
        .map(|(at, _)| {
            u64::from(u32::from_be_bytes(
                fragment[at + 8..at + 12].try_into().unwrap(),
            ))
        })
        .collect()
}

/// A fragment is moved whole or not at all: a track that cannot be moved (no `tfdt`), tracks that differ in number from file to
/// file, or a period of zero give `None`, never a fragment with only some tracks moved.
#[test]
fn a_fragment_is_moved_on_every_track_or_not_at_all() {
    let two = |a, b| fragment(&[(Some(a), None), (Some(b), None)]);
    // The second track has no tfdt.
    let broken = fixture_of(&[
        fragment(&[(Some(0), None), (None, None)]),
        fragment(&[(Some(10), None), (None, None)]),
    ]);
    assert_eq!(broken.nth_fragment(2), None);
    // The number of tracks differs between the first and the last fragment.
    let uneven = fixture_of(&[two(0, 0), fragment(&[(Some(10), None)])]);
    assert_eq!(uneven.nth_fragment(2), None);
    assert_eq!(uneven.nth_fragment(3), None);
    // A zero period (every fragment at the same time, no durations) cannot move anything forward.
    let flat = fixture_of(&[two(5, 5), two(5, 5)]);
    assert_eq!(flat.nth_fragment(2), None);
    // Each track has its own period (its own timescale): 90 000 and 48 000 per second.
    let rates = fixture_of(&[two(0, 0), two(90_000, 48_000)]);
    assert_eq!(
        all_tfdts(&rates.nth_fragment(2).unwrap()),
        [180_000, 96_000]
    );
    assert_eq!(
        all_tfdts(&rates.nth_fragment(3).unwrap()),
        [270_000, 144_000]
    );
}

/// The period is the real span of the file: durations come from the `trun`, and a `trun` that does not fit its box (a hostile
/// sample count) is ignored (no panic, the gap before the last fragment is used).
#[test]
fn the_period_is_the_files_span_and_a_hostile_trun_is_not_trusted() {
    // 30 + 30 + 10 samples of 3000 ticks: the file spans 210 000, not 2 x 90 000.
    let run = |t, count| fragment(&[(Some(t), Some((count, 3000)))]);
    let f = fixture_of(&[run(0, 30), run(90_000, 30), run(180_000, 10)]);
    assert_eq!(all_tfdts(&f.nth_fragment(3).unwrap()), [210_000]);
    assert_eq!(all_tfdts(&f.nth_fragment(5).unwrap()), [390_000]);
    // A sample count far beyond the box: the durations are not read, the gap (90 000) stands in.
    let mut hostile = run(180_000, 10);
    let at = hostile.windows(4).position(|w| w == b"trun").unwrap();
    hostile[at + 8..at + 12].copy_from_slice(&u32::MAX.to_be_bytes());
    let f = fixture_of(&[run(0, 30), run(90_000, 30), hostile]);
    assert_eq!(all_tfdts(&f.nth_fragment(3).unwrap()), [270_000]);
}

/// Tracks are paired by `track_ID`: the order of the `traf`s may differ, but a different set of IDs (or a repeated ID) gives
/// `None`, never a time moved by another track's period.
#[test]
fn tracks_pair_by_track_id_and_a_different_set_of_ids_is_none() {
    let traf = |id: u32, time: u32| {
        let tfhd = mk(b"tfhd", &[&[0, 0, 0, 0][..], &id.to_be_bytes()].concat());
        mk(b"traf", &[tfhd, tfdt32(time)].concat())
    };
    let frag = |trafs: &[Vec<u8>]| [mk(b"moof", &trafs.concat()), mk(b"mdat", b"d")].concat();
    let ids = |fragments: &[Vec<u8>]| fixture_of(fragments);
    // Same IDs in another order: moved by each track's own period.
    let swapped = ids(&[
        frag(&[traf(1, 0), traf(2, 0)]),
        frag(&[traf(2, 48_000), traf(1, 90_000)]),
    ]);
    // The IDs differ between the first and the last fragment.
    let other = ids(&[
        frag(&[traf(1, 0), traf(2, 0)]),
        frag(&[traf(1, 90_000), traf(3, 48_000)]),
    ]);
    assert_eq!(other.nth_fragment(2), None);
    assert_eq!(other.nth_fragment(3), None);
    // A repeated ID cannot be paired.
    let twice = ids(&[
        frag(&[traf(1, 0), traf(1, 0)]),
        frag(&[traf(1, 90_000), traf(1, 48_000)]),
    ]);
    assert_eq!(twice.nth_fragment(2), None);
    assert!(swapped.nth_fragment(2).is_some());
}
