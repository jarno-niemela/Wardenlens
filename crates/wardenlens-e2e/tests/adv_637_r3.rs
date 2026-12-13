//! Adversary round 3 of #637.
//!
//! - `Fixture::nth_fragment` against a naive oracle: generated contiguous files (1 to 3 tracks with their own IDs and
//!   timescales, `traf`s in any order, 32- and 64-bit `tfdt`, durations from the `trun`, the `tfhd` default or the `trex`
//!   default, a first `tfdt` that is not zero) must give an endless sequence that is contiguous on every track, across loops.
//! - `common::media_moved` is "new media and a playhead **through** it". The player's live-edge tick seeks a playhead that
//!   lags more than a second to the edge, so a picture whose own clock does not run (playback rate 0, not paused) but whose
//!   stream keeps coming must not count as moving on: its playhead only hops there by seeks.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: a malformed box must fail the test loudly"
)]

mod common;

mod fragments {
    #![expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::too_many_lines,
        clippy::single_match_else,
        clippy::needless_range_loop,
        reason = "a generated table test: small counts, one long loop"
    )]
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

    /// A small deterministic generator (no proptest in this crate).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// How a track's durations are written.
    #[derive(Clone, Copy, Debug)]
    enum Dur {
        PerSample,
        TfhdDefault,
        TrexDefault,
    }

    #[derive(Clone, Debug)]
    struct Track {
        id: u32,
        wide: bool,
        dur: Dur,
        sample: u32,
        start: u64,
    }

    fn traf(t: &Track, time: u64, count: u32) -> Vec<u8> {
        let mut tfhd = Vec::new();
        match t.dur {
            Dur::TfhdDefault => {
                tfhd.extend_from_slice(&[0, 0, 0, 0x08]);
                tfhd.extend_from_slice(&t.id.to_be_bytes());
                tfhd.extend_from_slice(&t.sample.to_be_bytes());
            }
            _ => {
                tfhd.extend_from_slice(&[0, 0, 0, 0]);
                tfhd.extend_from_slice(&t.id.to_be_bytes());
            }
        }
        let tfdt = if t.wide {
            [&[1, 0, 0, 0][..], &time.to_be_bytes()].concat()
        } else {
            [
                &[0, 0, 0, 0][..],
                &u32::try_from(time).unwrap().to_be_bytes(),
            ]
            .concat()
        };
        let mut trun = match t.dur {
            Dur::PerSample => vec![0, 0, 1, 0],
            _ => vec![0, 0, 0, 0],
        };
        trun.extend_from_slice(&count.to_be_bytes());
        if let Dur::PerSample = t.dur {
            for _ in 0..count {
                trun.extend_from_slice(&t.sample.to_be_bytes());
            }
        }
        mk(
            b"traf",
            &[mk(b"tfhd", &tfhd), mk(b"tfdt", &tfdt), mk(b"trun", &trun)].concat(),
        )
    }

    /// Reads (`track_ID`, `tfdt`) of every traf by hand.
    fn times(fragment: &[u8]) -> Vec<(u32, u64)> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(p) = fragment[at..].windows(4).position(|w| w == b"tfhd") {
            let h = at + p;
            let id = u32::from_be_bytes(fragment[h + 8..h + 12].try_into().unwrap());
            let d = h + fragment[h..].windows(4).position(|w| w == b"tfdt").unwrap();
            let t = if fragment[d + 4] == 1 {
                u64::from_be_bytes(fragment[d + 8..d + 16].try_into().unwrap())
            } else {
                u64::from(u32::from_be_bytes(
                    fragment[d + 8..d + 12].try_into().unwrap(),
                ))
            };
            out.push((id, t));
            at = d + 4;
        }
        out.sort_unstable();
        out
    }

    /// 300 generated contiguous files: the endless sequence continues each track exactly where it ended, loop after loop,
    /// and a fragment keeps the length of its source.
    #[test]
    fn the_endless_sequence_of_any_contiguous_file_is_contiguous_on_every_track() {
        let mut rng = Lcg(0x637_0003);
        for case in 0..300 {
            let ntracks = 1 + rng.below(3) as usize;
            let nfrags = 2 + rng.below(4) as usize;
            let mut ids: Vec<u32> = Vec::new();
            while ids.len() < ntracks {
                let id = 1 + u32::try_from(rng.below(9)).unwrap();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let tracks: Vec<Track> = ids
                .iter()
                .map(|&id| Track {
                    id,
                    wide: rng.below(2) == 1,
                    dur: match rng.below(3) {
                        0 => Dur::PerSample,
                        1 => Dur::TfhdDefault,
                        _ => Dur::TrexDefault,
                    },
                    sample: 1 + u32::try_from(rng.below(5000)).unwrap(),
                    start: rng.below(1_000_000),
                })
                .collect();
            // counts[f][k]: samples of track k in fragment f (at least one).
            let counts: Vec<Vec<u32>> = (0..nfrags)
                .map(|_| {
                    (0..ntracks)
                        .map(|_| 1 + u32::try_from(rng.below(40)).unwrap())
                        .collect()
                })
                .collect();
            let mut cursor: Vec<u64> = tracks.iter().map(|t| t.start).collect();
            let mut fragments = Vec::new();
            let mut durs: Vec<Vec<(u32, u64)>> = Vec::new();
            for f in 0..nfrags {
                let mut trafs: Vec<Vec<u8>> = Vec::new();
                let mut d = Vec::new();
                for (k, t) in tracks.iter().enumerate() {
                    trafs.push(traf(t, cursor[k], counts[f][k]));
                    let len = u64::from(counts[f][k]) * u64::from(t.sample);
                    d.push((t.id, len));
                    cursor[k] += len;
                }
                // Any order of the trafs.
                let rot = rng.below(ntracks as u64) as usize;
                trafs.rotate_left(rot);
                if rng.below(2) == 1 {
                    trafs.reverse();
                }
                fragments.push([mk(b"moof", &trafs.concat()), mk(b"mdat", b"d")].concat());
                d.sort_unstable();
                durs.push(d);
            }
            let trex: Vec<u8> = tracks
                .iter()
                .flat_map(|t| {
                    let mut p = vec![0, 0, 0, 0];
                    p.extend_from_slice(&t.id.to_be_bytes());
                    p.extend_from_slice(&1_u32.to_be_bytes());
                    p.extend_from_slice(&t.sample.to_be_bytes());
                    p.extend_from_slice(&[0; 8]);
                    mk(b"trex", &p)
                })
                .collect();
            let moov = mk(
                b"moov",
                &[mk(b"free", b"avcC\x01\x42\xc0\x1e...."), mk(b"mvex", &trex)].concat(),
            );
            let file = [mk(b"ftyp", b"isom"), moov, fragments.concat()].concat();
            let fixture = Fixture::parse(&file).unwrap();
            let mut prev: Option<Vec<(u32, u64)>> = None;
            for n in 0..(3 * nfrags) {
                let got = fixture
                    .nth_fragment(n as u64)
                    .unwrap_or_else(|| panic!("case {case}: fragment {n} is None for {tracks:?}"));
                let src = &fragments[n % nfrags];
                assert_eq!(got.len(), src.len(), "case {case}: length changed");
                let now = times(&got);
                if let Some(p) = prev {
                    let d = &durs[(n - 1) % nfrags];
                    for ((id, t), ((pid, pt), (did, dl))) in now.iter().zip(p.iter().zip(d)) {
                        assert_eq!((id, pid), (did, did));
                        assert_eq!(
                            *t,
                            pt + dl,
                            "case {case}: track {id} is not contiguous at fragment {n}: {tracks:?} {counts:?}"
                        );
                    }
                }
                prev = Some(now);
            }
        }
    }
}

mod browser {
    #![expect(clippy::unwrap_used, reason = "test helpers")]

    use super::common::{GUARD, media_advance, media_state};
    use serde_json::json;
    use wardenlens_core::live::ClientClass;
    use wardenlens_core::user::Role;
    use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

    const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

    async fn start() -> Fixture {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_camera("cam-main", "Garage")
            .unwrap();
        let live = LiveHub::endless()
            .unwrap()
            .settings(ClientClass::Local)
            .unwrap();
        Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap()
    }

    async fn open(f: &Fixture) {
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

    /// Stops each tile's own media clock (the native playback rate 0: not paused, `readyState` stays high) and hides that
    /// from the player (its rate reads 1 and its writes are dropped), so only the player's live-edge seeks move the playhead.
    /// Counts seeks and native rate changes.
    const FREEZE: &str = r"(() => {
  const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'playbackRate');
  window.__seeks = 0; window.__rates = 0;
  for (const v of document.querySelectorAll('.tile-video')) {
    d.set.call(v, 0);
    v.addEventListener('seeking', () => { window.__seeks += 1; });
    v.addEventListener('ratechange', () => { window.__rates += 1; });
    Object.defineProperty(v, 'playbackRate', { configurable: true, get() { return 1; }, set(_) {} });
  }
  return true;
})()";

    const NATIVE: &str = "(() => { const d = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'playbackRate'); return { rates: [...document.querySelectorAll('.tile-video')].map((v) => d.get.call(v)), seeks: window.__seeks, changes: window.__rates }; })()";

    /// With the pictures' own clocks stopped, the stream still coming and the player hopping the playhead to the live edge,
    /// `media_advance` (the evidence of every shot of `live_mask_637`) must refuse: nothing plays through the new media.
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn a_picture_whose_clock_is_stopped_does_not_count_as_moving_on() {
        tokio::time::timeout(GUARD, async {
            let f = start().await;
            f.run(async |f| {
                open(f).await;
                let page = f.page();
                media_advance(&page, ".tile-video", 2).await.unwrap();
                page.evaluate(FREEZE).await.unwrap();
                let before = page.evaluate(&media_state(".tile-video")).await.unwrap();
                let verdict = media_advance(&page, ".tile-video", 2).await;
                let after = page.evaluate(&media_state(".tile-video")).await.unwrap();
                let native = page.evaluate(NATIVE).await.unwrap();
                assert!(
                    native["rates"].as_array().unwrap().iter().all(|r| r.as_f64() == Some(0.0)),
                    "the freeze did not hold (the attack is void): {native}"
                );
                assert!(
                    verdict.is_err(),
                    "media_advance passed on pictures whose clock never ran (native rate 0, {native}): the playhead only hopped to the live edge by seeks. {before} then {after}"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }
}

mod playback_page {
    //! ADR 0011 section 5 item 7: "**Masking is not used on the playback page**" (a recorded clip in the full-screen view,
    //! `/live/<id>?t=..`): there a `<video>` is paused and seeked to a fixed time, and the shot must show that frame (M14, M45,
    //! `playback_309::a_paused_seeked_clip...`). #637 puts `data-wl-live` on `.live-full-media` whatever the view plays, so a
    //! recorded clip is masked too: two shots of the clip paused at two different frames are the same black box, and the
    //! playback-page rule is no longer measured by anything.
    #![expect(clippy::unwrap_used, reason = "test helpers")]

    use super::common::GUARD;
    use serde_json::json;
    use wardenlens_core::live::ClientClass;
    use wardenlens_core::user::Role;
    use wardenlens_e2e::{Fixture, LiveHub, Run, START_UNIX_MS, Theme, World, dist, password};

    const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
    const A_START: i64 = START_UNIX_MS - 1_800_000;

    /// `playback_309::plays("#live-full-video")`: the clip played (its `currentTime` advanced by playing).
    const PLAYS: &str = r"(() => {
  const v = document.querySelector('#live-full-video');
  if (!v) return false;
  const st = (window.__p ??= { last: null, advanced: false, maxReady: 0, hooked: false });
  if (!st.hooked) { st.hooked = true; v.addEventListener('seeking', () => { st.last = null; }); v.addEventListener('seeked', () => { st.last = null; }); }
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) { if (st.last === null) st.last = v.currentTime; else if (v.currentTime > st.last + 0.02) st.advanced = true; }
  return st.maxReady >= 2 && st.advanced;
})()";

    async fn start() -> Fixture {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_camera("cam-main", "Garage")
            .unwrap()
            .with_recordings(
                "cam-sub",
                &[Run {
                    ago_ms: 1_800_000,
                    segments: 30,
                }],
            )
            .unwrap();
        let live = LiveHub::new()
            .unwrap()
            .settings(ClientClass::Local)
            .unwrap();
        Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap()
    }

    /// Pauses the clip, seeks it to `t` and waits for `seeked` and the presented frame (the item 7 rule).
    fn seek_to(t: f64) -> String {
        format!(
            "(async () => {{ const v = document.querySelector('#live-full-video'); v.pause(); const seeked = new Promise((r) => v.addEventListener('seeked', r, {{ once: true }})); const frame = new Promise((r) => v.requestVideoFrameCallback((_n, m) => r(m.mediaTime))); v.currentTime = {t}; await seeked; const mediaTime = await frame; return {{ time: v.currentTime, paused: v.paused, mediaTime }}; }})()"
        )
    }

    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn the_recorded_clip_on_the_playback_page_is_not_masked() {
        tokio::time::timeout(GUARD, async {
            let f = start().await;
            f.run(async |f| {
                f.open("/login").await.unwrap();
                f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
                let body = json!({ "username": "viewer-1", "password": password() }).to_string();
                let status = f.page().evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
                )).await.unwrap();
                assert_eq!(status, 200);
                f.open(&format!("/live/cam-sub?t={}", A_START + 30_000)).await.unwrap();
                f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
                f.wait_for("document.querySelector('#live-timeline')?.dataset.recordings === 'ready'").await.unwrap();
                f.set_view(1280, Theme::Light).await.unwrap();
                let page = f.page();
                page.wait_for(PLAYS).await.unwrap();
                // Everything but the picture (and the boxes that hold it) is hidden through the CSSOM, so the bar's clock, which moves
                // with the seek, cannot make the shots differ: only the picture can.
                page.evaluate("(() => { const v = document.querySelector('#live-full-video'); for (const e of document.body.querySelectorAll('*')) { if (e !== v && !e.contains(v)) e.style.setProperty('visibility', 'hidden', 'important'); } return true; })()").await.unwrap();
                let a = page.evaluate_awaited(&seek_to(0.5)).await.unwrap();
                let first = f.shoot().await.unwrap();
                let b = page.evaluate_awaited(&seek_to(1.5)).await.unwrap();
                let second = f.shoot().await.unwrap();
                let masked = page
                    .evaluate("!!document.querySelector('#live-full-video').closest('[data-wl-live]')")
                    .await
                    .unwrap();
                // The control: with the attribute taken off, the same two frames do give two shots (the picture reaches a
                // shot), so an equality above is the mask's doing.
                page.evaluate("(() => { for (const e of document.querySelectorAll('[data-wl-live]')) e.removeAttribute('data-wl-live'); return true; })()").await.unwrap();
                page.evaluate_awaited(&seek_to(0.5)).await.unwrap();
                let bare_first = f.shoot().await.unwrap();
                page.evaluate_awaited(&seek_to(1.5)).await.unwrap();
                let bare_second = f.shoot().await.unwrap();
                assert!(bare_first != bare_second, "control: without the mask the two frames shoot the same (the attack is void)");
                assert!(
                    first != second,
                    "two shots of the recorded clip paused at two different frames ({a} and {b}) are identical: the playback page's picture is masked (closest [data-wl-live]: {masked}), so ADR 0011 item 7's seek rule is not measured"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }
}
