//! Adversary round 2 of #637.
//!
//! - ADR 0011 must keep its own structure: round 2 rewrote the M46 paragraph and, with it, deleted the `## Consequences`,
//!   `## Owner actions (one-time)` and `## Open risks and follow-ups` sections and risks 1 to 10.
//! - `Fixture::nth_fragment` pairs the tracks of the first, last and own fragments by position, not by `track_ID`.
//! - `common::media_moved` after a `media_mark` taken while a picture had nothing buffered (`-1`) holds at the instant the
//!   picture starts playing: the mark is vacuous, so "the playhead moved on past the mark" is not shown. The matrix of
//!   `live_mask_637` takes its only evidence per cell from that wait, right after a resize that can mount a tile.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects,
    reason = "test code: a malformed box or a missing ADR section must fail the test loudly"
)]

mod common;

use std::path::Path;

fn adr() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/adr/0011-screenshot-and-browser-e2e-test-harness.md");
    std::fs::read_to_string(path).expect("ADR 0011")
}

/// The sections every ADR of this repository has after its measurements, and that ADR 0011 had before round 2.
#[test]
fn adr_0011_keeps_its_consequences_owner_actions_and_open_risks_sections() {
    let text = adr();
    for heading in [
        "\n## Consequences\n",
        "\n## Owner actions (one-time)\n",
        "\n## Open risks and follow-ups\n",
        "\n### Downstream tasks and what each takes from this ADR\n",
    ] {
        assert!(
            text.contains(heading),
            "ADR 0011 lost the section {heading:?}"
        );
    }
}

/// The open risks are numbered 1 to N without a gap, and risk 12 (the one #637 updates) sits under the risks heading, not
/// under the measurements.
#[test]
fn adr_0011_open_risks_are_numbered_from_one_without_a_gap() {
    let text = adr();
    let from = text
        .find("\n## Open risks and follow-ups\n")
        .expect("the risks heading");
    let to = from + 1 + text[from + 1..].find("\n## ").expect("a next section");
    let risks: Vec<u32> = text[from..to]
        .lines()
        .filter_map(|l| l.split_once(". **").and_then(|(n, _)| n.parse().ok()))
        .collect();
    let want: Vec<u32> = (1..=u32::try_from(risks.len()).unwrap()).collect();
    assert_eq!(risks, want, "the open risks are not numbered 1..N");
    assert!(
        risks.len() >= 13,
        "risks 1 to 13 must all be there: {risks:?}"
    );
    assert!(
        text[from..to].contains("1. **Chrome updates move pixels.**"),
        "risk 1 is gone"
    );
}

mod fragments {
    //! `nth_fragment` with tracks listed in a different order in different fragments (ISO BMFF does not fix the order of
    //! `traf`s in a `moof`).
    use wardenlens_e2e::VideoFixture as Fixture;

    fn mk(kind: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut v = u32::try_from(payload.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    /// One `traf` of track `id`: a `tfhd` (no optional fields), a 32-bit `tfdt` and a `trun` of `count` samples of
    /// `duration` ticks.
    fn traf(id: u32, time: u32, count: u32, duration: u32) -> Vec<u8> {
        let mut tfhd = vec![0, 0, 0, 0];
        tfhd.extend_from_slice(&id.to_be_bytes());
        let mut tfdt = vec![0, 0, 0, 0];
        tfdt.extend_from_slice(&time.to_be_bytes());
        let mut trun = vec![0, 0, 1, 0];
        trun.extend_from_slice(&count.to_be_bytes());
        for _ in 0..count {
            trun.extend_from_slice(&duration.to_be_bytes());
        }
        mk(
            b"traf",
            &[mk(b"tfhd", &tfhd), mk(b"tfdt", &tfdt), mk(b"trun", &trun)].concat(),
        )
    }

    fn fragment(trafs: &[Vec<u8>]) -> Vec<u8> {
        [mk(b"moof", &trafs.concat()), mk(b"mdat", b"d")].concat()
    }

    fn fixture_of(fragments: &[Vec<u8>]) -> Fixture {
        let head = [
            mk(b"ftyp", b"isom"),
            mk(b"moov", b"..avcC\x01\x42\xc0\x1e..."),
        ]
        .concat();
        Fixture::parse(&[head, fragments.concat()].concat()).unwrap()
    }

    /// (`track_ID`, `tfdt`) of every traf of a fragment, read by hand.
    fn times(fragment: &[u8]) -> Vec<(u32, u64)> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(p) = fragment[at..].windows(4).position(|w| w == b"tfhd") {
            let h = at + p;
            let id = u32::from_be_bytes(fragment[h + 8..h + 12].try_into().unwrap());
            let d = h + fragment[h..].windows(4).position(|w| w == b"tfdt").unwrap();
            let t = u32::from_be_bytes(fragment[d + 8..d + 12].try_into().unwrap());
            out.push((id, u64::from(t)));
            at = d + 4;
        }
        out
    }

    /// Track 1 (video, 90 000 per second) and track 2 (audio, 48 000 per second), one second per fragment. The second
    /// fragment lists track 2 first. Loop 1 of the first fragment must put track 1 at 180 000 and track 2 at 96 000; a
    /// period taken by position mixes the two timescales.
    #[test]
    fn each_track_is_moved_by_its_own_period_whatever_the_order_of_its_traf() {
        let f = fixture_of(&[
            fragment(&[traf(1, 0, 30, 3000), traf(2, 0, 48, 1000)]),
            fragment(&[traf(2, 48_000, 48, 1000), traf(1, 90_000, 30, 3000)]),
        ]);
        let moved = f.nth_fragment(2).expect("a moved fragment");
        let mut got = times(&moved);
        got.sort_unstable();
        assert_eq!(
            got,
            [(1, 180_000), (2, 96_000)],
            "the tracks were moved by each other's period"
        );
    }

    /// The same file with the order kept is the control: it passes today.
    #[test]
    fn each_track_is_moved_by_its_own_period_when_the_order_is_kept() {
        let f = fixture_of(&[
            fragment(&[traf(1, 0, 30, 3000), traf(2, 0, 48, 1000)]),
            fragment(&[traf(1, 90_000, 30, 3000), traf(2, 48_000, 48, 1000)]),
        ]);
        let mut got = times(&f.nth_fragment(2).unwrap());
        got.sort_unstable();
        assert_eq!(got, [(1, 180_000), (2, 96_000)]);
        let mut got = times(&f.nth_fragment(3).unwrap());
        got.sort_unstable();
        assert_eq!(got, [(1, 270_000), (2, 144_000)]);
    }

    /// Hostile boxes never panic and never move a fragment partly: truncations at every byte of the last fragment.
    #[test]
    fn a_truncated_last_fragment_never_panics() {
        let a = fragment(&[traf(1, 0, 30, 3000), traf(2, 0, 48, 1000)]);
        let b = fragment(&[traf(1, 90_000, 30, 3000), traf(2, 48_000, 48, 1000)]);
        let head = [
            mk(b"ftyp", b"isom"),
            mk(b"moov", b"..avcC\x01\x42\xc0\x1e..."),
        ]
        .concat();
        for cut in 0..b.len() {
            let file = [head.clone(), a.clone(), b[..cut].to_vec()].concat();
            if let Ok(f) = Fixture::parse(&file) {
                for n in [0, 1, 2, 3, u64::MAX] {
                    if let Some(bytes) = f.nth_fragment(n) {
                        let t = times(&bytes);
                        assert!(t.len() == 2, "cut {cut} n {n}: {t:?}");
                    }
                }
            }
        }
    }
}

mod browser {
    //! A mark taken while a picture has nothing buffered, then the picture starts.
    use super::common::{GUARD, media_mark, media_moved, media_state};
    use serde_json::json;
    use tokio::sync::watch;
    use wardenlens_api::{LiveSettings, ShutdownSignal};
    use wardenlens_core::camera::CameraId;
    use wardenlens_core::live::{
        LiveError, LiveInit, LiveItem, LiveLimits, LiveLimitsInput, LiveSource, LiveSubscription,
        Mode, Stream,
    };
    use wardenlens_core::user::Role;
    use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

    const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

    /// The plain hub, with the media of one camera held back until the gate opens (its init segment is sent at once).
    struct Gated {
        inner: LiveHub,
        camera: &'static str,
        gate: watch::Receiver<bool>,
    }

    struct GatedSub {
        sub: <LiveHub as LiveSource>::Subscription,
        gate: Option<watch::Receiver<bool>>,
    }

    impl LiveSubscription for GatedSub {
        fn init(&self) -> &LiveInit {
            self.sub.init()
        }

        async fn next(&mut self) -> LiveItem {
            if let Some(gate) = &mut self.gate {
                let _ = gate.wait_for(|open| *open).await;
            }
            self.sub.next().await
        }
    }

    impl LiveSource for Gated {
        type Subscription = GatedSub;

        fn subscribe(
            &self,
            camera: &CameraId,
            stream: Stream,
            mode: Mode,
        ) -> impl Future<Output = Result<GatedSub, LiveError>> + Send {
            let inner = self.inner.clone();
            let gate = (camera.as_str() == self.camera).then(|| self.gate.clone());
            let camera = camera.clone();
            async move {
                let sub = inner.subscribe(&camera, stream, mode).await?;
                Ok(GatedSub { sub, gate })
            }
        }
    }

    const MAIN: &str = ".live-tile[data-camera-id=\"cam-main\"] .tile-video";

    fn world() -> World {
        World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_camera("cam-main", "Garage")
            .unwrap()
    }

    /// A fixture over `cam-main`'s media held by a gate (the plain hub: 2 s, then silence), and the sender that opens it.
    async fn start_gated() -> (Fixture, watch::Sender<bool>) {
        let (open, gate) = watch::channel(false);
        let source = Gated {
            inner: LiveHub::new().unwrap(),
            camera: "cam-main",
            gate,
        };
        let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
        let live = LiveSettings::new(source, limits, ShutdownSignal::never());
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        (f, open)
    }

    async fn sign_in_and_open_live(f: &Fixture) {
        f.open("/login").await.unwrap();
        f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
        let body = json!({ "username": "viewer-1", "password": password() }).to_string();
        let status = f.page().evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        )).await.unwrap();
        assert_eq!(status, 200);
        f.open("/live").await.unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        f.set_view(1280, Theme::Light).await.unwrap();
    }

    /// Waits until `cam-main`'s held picture exists with nothing buffered, and marks it the way `media_advance` does.
    async fn mark_the_held_picture(f: &Fixture) {
        let page = f.page();
        page.wait_for(&format!("(() => {{ const v = document.querySelector({MAIN:?}); return !!v && v.buffered.length === 0 && v.readyState < 2; }})()")).await.unwrap();
        let mark = page.evaluate(&media_mark(MAIN)).await.unwrap();
        assert_eq!(
            mark,
            json!([-1]),
            "the mark of a picture with nothing buffered"
        );
    }

    /// `media_moved` claims "the playhead moved on past the mark". With the mark taken while the picture had nothing
    /// buffered (`media_mark` gives `-1`, which is what a tile that a resize just mounted gives), the condition must still
    /// not hold at the very instant the picture starts playing (the `playing` event: the playhead has not moved yet).
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn a_mark_taken_before_any_media_does_not_count_the_first_frame_as_moved_on() {
        tokio::time::timeout(GUARD, async {
            let (f, open) = start_gated().await;
            f.run(async |f| {
                sign_in_and_open_live(f).await;
                mark_the_held_picture(f).await;
                let page = f.page();
                // At the instant it starts playing, evaluate the very condition the harness waits on.
                let moved = media_moved(MAIN, 1);
                page.evaluate(&format!("(() => {{ const v = document.querySelector({MAIN:?}); v.addEventListener('playing', () => {{ window.__probe = {{ moved: {moved}, t: v.currentTime, ready: v.readyState, paused: v.paused }}; }}, {{ once: true }}); return true; }})()")).await.unwrap();
                open.send(true).unwrap();
                page.wait_for("window.__probe !== undefined").await.unwrap();
                let probe = page.evaluate("window.__probe").await.unwrap();
                assert_eq!(
                    probe["moved"], false,
                    "media_moved held at the instant the picture started (nothing has moved on yet): {probe}"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }

    /// The round-1 class again, through the new evidence: the stream delivers its 2 s and stalls (`waiting` fired, the
    /// playhead at the end of the buffer). A mark taken before the media arrived leaves `media_moved` holding on the stalled
    /// picture, so `media_advance` (mark, then wait) passes on a stream that has stopped.
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn a_mark_taken_before_any_media_does_not_hold_once_the_stream_stalled() {
        tokio::time::timeout(GUARD, async {
            let (f, open) = start_gated().await;
            f.run(async |f| {
                sign_in_and_open_live(f).await;
                mark_the_held_picture(f).await;
                let page = f.page();
                page.evaluate(&format!("(() => {{ window.__waited = 0; document.querySelector({MAIN:?}).addEventListener('waiting', () => {{ window.__waited += 1; }}); return true; }})()")).await.unwrap();
                open.send(true).unwrap();
                page.wait_for(&format!("(() => {{ const v = document.querySelector({MAIN:?}); return window.__waited >= 1 && v.buffered.length > 0 && v.buffered.end(v.buffered.length - 1) >= 1.9 && v.buffered.end(v.buffered.length - 1) - v.currentTime < 0.1; }})()")).await.unwrap();
                let state = page.evaluate(&media_state(MAIN)).await.unwrap();
                assert_eq!(
                    page.evaluate(&media_moved(MAIN, 1)).await.unwrap(),
                    false,
                    "media_moved holds on a stalled stream when the mark was taken before its media: {state}"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }

    /// Reachability: the matrix of `live_mask_637` goes 360 px (one tile and `+1 more`) then 768 px, and the 768 px cell's
    /// `media_advance` marks right after `set_view`. The second tile's `<video>` is a new element there (mounted by the
    /// resize), so whatever it has buffered at that instant is all the mark sees. Passes today; it documents the path.
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn the_matrix_resize_from_360_to_768_mounts_a_new_video_for_the_second_tile() {
        tokio::time::timeout(GUARD, async {
            let live = LiveHub::endless()
                .unwrap()
                .settings(wardenlens_core::live::ClientClass::Local)
                .unwrap();
            let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
                .await
                .unwrap();
            f.run(async |f| {
                sign_in_and_open_live(f).await;
                let page = f.page();
                page.wait_for(&format!("!!document.querySelector({MAIN:?})")).await.unwrap();
                page.evaluate(&format!("(() => {{ window.__old = document.querySelector({MAIN:?}); return true; }})()")).await.unwrap();
                f.set_view(360, Theme::Light).await.unwrap();
                let at360 = page.evaluate("document.querySelectorAll('.tile-video').length").await.unwrap();
                f.set_view(768, Theme::Light).await.unwrap();
                let fresh = page.evaluate(&format!("(() => {{ const v = document.querySelector({MAIN:?}); return {{ there: !!v, same: v === window.__old }}; }})()")).await.unwrap();
                assert_eq!(at360, json!(1), "one tile at 360 px");
                assert_eq!(fresh, json!({ "there": true, "same": false }), "the second tile's video at 768 px");
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }
}
