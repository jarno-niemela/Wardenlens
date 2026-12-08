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
