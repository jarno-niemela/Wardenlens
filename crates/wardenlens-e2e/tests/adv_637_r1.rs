//! Adversary round 1 of #637: the endless hub's fragment re-timing (`VideoFixture::nth_fragment`), attacked with an
//! independent MP4 box reader (not the code under test). Host-only, no Chrome, no clock.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::trivially_copy_pass_by_ref,
    reason = "test helpers outside #[test] fns; a malformed box must fail the test loudly"
)]

mod common;

use wardenlens_e2e::{FIXTURE_MP4, VideoFixture};

fn be32(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(d[at..at + 4].try_into().unwrap())
}

/// The boxes in `d[from..to]`: (kind, payload start, end).
fn boxes(d: &[u8], from: usize, to: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    while at + 8 <= to {
        let size = be32(d, at) as usize;
        assert!(size >= 8 && at + size <= to, "a bad box at {at}");
        out.push((d[at + 4..at + 8].try_into().unwrap(), at + 8, at + size));
        at += size;
    }
    out
}

fn find(d: &[u8], from: usize, to: usize, kind: &[u8; 4]) -> Option<(usize, usize)> {
    boxes(d, from, to)
        .into_iter()
        .find(|(k, _, _)| k == kind)
        .map(|(_, a, b)| (a, b))
}

fn all(d: &[u8], from: usize, to: usize, kind: &[u8; 4]) -> Vec<(usize, usize)> {
    boxes(d, from, to)
        .into_iter()
        .filter(|(k, _, _)| k == kind)
        .map(|(_, a, b)| (a, b))
        .collect()
}

/// The `trex` default sample duration of the init segment (track 1), if any.
fn trex_default(init: &[u8]) -> Option<u32> {
    let (mf, mt) = find(init, 0, init.len(), b"moov")?;
    let (xf, xt) = find(init, mf, mt, b"mvex")?;
    let (tf, _) = find(init, xf, xt, b"trex")?;
    // version/flags 4, track_ID 4, default_sample_description_index 4, default_sample_duration 4.
    Some(be32(init, tf + 12))
}

/// (tfdt, duration in timescale ticks) of every `traf` of a fragment, read from `tfdt`, `tfhd` and `trun`.
fn trafs(fragment: &[u8], trex: Option<u32>) -> Vec<(u64, u64)> {
    let (mf, mt) = find(fragment, 0, fragment.len(), b"moof").expect("a moof");
    let mut out = Vec::new();
    for (tf, tt) in all(fragment, mf, mt, b"traf") {
        let (df, _) = find(fragment, tf, tt, b"tfdt").expect("a tfdt");
        let time = if fragment[df] == 1 {
            u64::from_be_bytes(fragment[df + 4..df + 12].try_into().unwrap())
        } else {
            u64::from(be32(fragment, df + 4))
        };
        let (hf, _) = find(fragment, tf, tt, b"tfhd").expect("a tfhd");
        let hflags = be32(fragment, hf) & 0x00ff_ffff;
        let mut p = hf + 8; // version/flags, track_ID
        if hflags & 0x01 != 0 {
            p += 8;
        }
        if hflags & 0x02 != 0 {
            p += 4;
        }
        let default = if hflags & 0x08 != 0 {
            Some(be32(fragment, p))
        } else {
            trex
        };
        let mut duration = 0_u64;
        for (rf, _) in all(fragment, tf, tt, b"trun") {
            let flags = be32(fragment, rf) & 0x00ff_ffff;
            let count = be32(fragment, rf + 4) as usize;
            let mut q = rf + 8;
            if flags & 0x01 != 0 {
                q += 4;
            }
            if flags & 0x04 != 0 {
                q += 4;
            }
            for _ in 0..count {
                if flags & 0x100 != 0 {
                    duration += u64::from(be32(fragment, q));
                    q += 4;
                } else {
                    duration += u64::from(default.expect("a sample duration"));
                }
                for bit in [0x200, 0x400, 0x800] {
                    if flags & bit != 0 {
                        q += 4;
                    }
                }
            }
        }
        out.push((time, duration));
    }
    out
}

/// The endless sequence has no hole and no overlap on the media timeline: fragment `n + 1` starts exactly where fragment
/// `n` ends (its `tfdt` plus the sum of its sample durations). A hole stalls `MediaSource` playback at the gap; an overlap
/// replaces pictures already buffered.
#[test]
fn the_endless_sequence_is_contiguous_on_the_media_timeline() {
    let fixture = VideoFixture::parse(FIXTURE_MP4).unwrap();
    let trex = trex_default(&fixture.init);
    let mut prev_end: Option<u64> = None;
    for n in 0..40_u64 {
        let frag = fixture
            .nth_fragment(n)
            .expect("the fixture's fragments can be moved");
        let t = trafs(&frag, trex);
        assert_eq!(t.len(), 1, "the fixture has one track");
        let (start, duration) = t[0];
        assert!(duration > 0, "fragment {n} has no duration");
        if let Some(end) = prev_end {
            assert_eq!(
                start, end,
                "fragment {n} starts at {start}, the previous one ended at {end}"
            );
        }
        prev_end = Some(start + duration);
    }
}

fn mk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

fn tfdt_box(version: u8, t: u64) -> Vec<u8> {
    if version == 1 {
        mk(b"tfdt", &[&[1, 0, 0, 0][..], &t.to_be_bytes()].concat())
    } else {
        mk(
            b"tfdt",
            &[&[0, 0, 0, 0][..], &u32::try_from(t).unwrap().to_be_bytes()].concat(),
        )
    }
}

/// The `tfhd` of track `id` (mandatory in a `traf`; fragments of different loops pair their tracks by it).
fn tfhd_box(id: u32) -> Vec<u8> {
    mk(b"tfhd", &[&[0, 0, 0, 0][..], &id.to_be_bytes()].concat())
}

fn head() -> Vec<u8> {
    [
        mk(b"ftyp", b"isom"),
        mk(b"moov", b"..avcC\x01\x42\xc0\x1e..."),
    ]
    .concat()
}

/// The `tfdt` of every `traf` of a fragment (any version), by the independent reader.
fn tfdts(fragment: &[u8]) -> Vec<u64> {
    let (mf, mt) = find(fragment, 0, fragment.len(), b"moof").unwrap();
    all(fragment, mf, mt, b"traf")
        .into_iter()
        .map(|(tf, tt)| {
            let (df, _) = find(fragment, tf, tt, b"tfdt").unwrap();
            if fragment[df] == 1 {
                u64::from_be_bytes(fragment[df + 4..df + 12].try_into().unwrap())
            } else {
                u64::from(be32(fragment, df + 4))
            }
        })
        .collect()
}

/// The 64-bit form (version 1) is moved by whole periods too.
#[test]
fn a_64_bit_decode_time_is_moved_by_whole_periods() {
    let frag = |t: u64| {
        [
            mk(
                b"moof",
                &mk(b"traf", &[tfhd_box(1), tfdt_box(1, t)].concat()),
            ),
            mk(b"mdat", b"d"),
        ]
        .concat()
    };
    let f = VideoFixture::parse(&[head(), frag(0), frag(1 << 33)].concat()).unwrap();
    // period = 2 * 2^33
    assert_eq!(tfdts(&f.nth_fragment(2).unwrap()), [1 << 34]);
    assert_eq!(
        tfdts(&f.nth_fragment(5).unwrap()),
        [(1 << 33) + 2 * (1 << 34)]
    );
}

/// Extreme indices are `None` or a value, never a panic, and a 64-bit time that would overflow is refused.
#[test]
fn extreme_indices_do_not_panic() {
    let fixture = VideoFixture::parse(FIXTURE_MP4).unwrap();
    for n in [u64::MAX, u64::MAX - 1, u64::MAX / 2, 1 << 40] {
        let _ = fixture.nth_fragment(n);
    }
    let frag = |t: u64| {
        [
            mk(
                b"moof",
                &mk(b"traf", &[tfhd_box(1), tfdt_box(1, t)].concat()),
            ),
            mk(b"mdat", b"d"),
        ]
        .concat()
    };
    let f = VideoFixture::parse(&[head(), frag(0), frag(u64::MAX / 2)].concat()).unwrap();
    assert_eq!(
        f.nth_fragment(4),
        None,
        "a 64-bit time that overflows is refused"
    );
}

/// A fragment with two tracks (video and audio, each its own `traf`): every track's decode time must move by the same
/// period, or the tracks fall out of step and `MediaSource` stalls on the one that did not move.
#[test]
fn every_track_of_a_fragment_is_moved_not_only_the_first() {
    let frag = |t: u64| {
        let moof = mk(
            b"moof",
            &[
                mk(b"traf", &[tfhd_box(1), tfdt_box(0, t)].concat()),
                mk(b"traf", &[tfhd_box(2), tfdt_box(0, t)].concat()),
            ]
            .concat(),
        );
        [moof, mk(b"mdat", b"d")].concat()
    };
    let f = VideoFixture::parse(&[head(), frag(0), frag(90_000)].concat()).unwrap();
    let got = tfdts(&f.nth_fragment(2).expect("movable"));
    assert_eq!(
        got,
        [180_000, 180_000],
        "the second track's tfdt was not moved"
    );
}

/// A fixture whose fragments have different lengths (the last one shorter, as a last GOP often is): the period must be the
/// file's real span, so the next loop starts where the file ends. The period is guessed from the last two `tfdt`s.
#[test]
fn a_shorter_last_fragment_leaves_no_hole_between_loops() {
    // trun with sample durations (flags 0x100): `count` samples of `dur` ticks each.
    let trun = |count: u32, dur: u32| {
        let mut p = vec![0, 0, 1, 0];
        p.extend_from_slice(&count.to_be_bytes());
        for _ in 0..count {
            p.extend_from_slice(&dur.to_be_bytes());
        }
        mk(b"trun", &p)
    };
    let tfhd = mk(b"tfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
    let frag = |t: u64, count: u32| {
        let traf = mk(
            b"traf",
            &[tfhd.clone(), tfdt_box(0, t), trun(count, 3000)].concat(),
        );
        [mk(b"moof", &traf), mk(b"mdat", b"d")].concat()
    };
    // 30 + 30 + 10 samples of 3000 ticks: 90 000, 90 000, 30 000 ticks; the file spans 210 000.
    let f =
        VideoFixture::parse(&[head(), frag(0, 30), frag(90_000, 30), frag(180_000, 10)].concat())
            .unwrap();
    let starts: Vec<u64> = (0..6)
        .map(|n| tfdts(&f.nth_fragment(n).unwrap())[0])
        .collect();
    assert_eq!(
        starts[3], 210_000,
        "the second loop starts at {} not where the file ends: {starts:?}",
        starts[3]
    );
}

mod browser {
    //! Browser attacks (need Chrome and `scripts/ui-build`): the three-shot test must not be vacuous. With the mask OFF the
    //! playing tiles must give different shots (the picture really reaches a screenshot), so the identical shots with the
    //! mask ON are the mask's doing and not a black, stalled or unpainted video.
    #![expect(clippy::unwrap_used, reason = "test helpers")]

    use super::common::{GUARD, media_advance, media_mark, media_moved, media_state};
    use serde_json::json;
    use wardenlens_core::live::ClientClass;
    use wardenlens_core::user::Role;
    use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

    const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

    async fn start() -> Fixture {
        start_with(LiveHub::endless().unwrap()).await
    }

    async fn start_with(hub: LiveHub) -> Fixture {
        let world = World::new()
            .with_user("viewer-1", Role::Viewer)
            .unwrap()
            .with_camera_and_sub("cam-sub", "Front door")
            .unwrap()
            .with_camera("cam-main", "Garage")
            .unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        Fixture::start_live(world, dist::load_default().unwrap(), live)
            .await
            .unwrap()
    }

    async fn open(f: &Fixture, path: &str) {
        f.open("/login").await.unwrap();
        f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
        let body = json!({ "username": "viewer-1", "password": password() }).to_string();
        let status = f.page().evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        )).await.unwrap();
        assert_eq!(status, 200);
        f.open(path).await.unwrap();
        f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
        f.set_view(1280, Theme::Light).await.unwrap();
    }

    const OFF: &str = "(() => { for (const e of document.querySelectorAll('[data-wl-live]')) { e.setAttribute('data-wl-was-live', ''); e.removeAttribute('data-wl-live'); } return true; })()";
    const ON: &str = "(() => { for (const e of document.querySelectorAll('[data-wl-was-live]')) { e.setAttribute('data-wl-live', ''); e.removeAttribute('data-wl-was-live'); } return true; })()";

    async fn attack(path: &str, sel: &str, min: usize) {
        let f = start().await;
        f.run(async |f| {
            open(f, path).await;
            let page = f.page();
            media_advance(&page, sel, min).await.unwrap();
            // Mask off: the moving picture must reach the screenshot, so `shoot` (which takes two captures and requires
            // them equal) refuses the page as not static. Up to ten tries, each after a fresh `media_advance` (new media
            // and a playhead through it, not the frame counter), so a loaded host that shoots one still frame once does not
            // fail the test: it fails only if every try shoots static. (Robustness edit of a kept round-1 test, #637 r3.)
            page.evaluate(OFF).await.unwrap();
            let mut refused = 0;
            for _ in 0..10 {
                media_advance(&page, sel, min).await.unwrap();
                if let Err(wardenlens_e2e::error::Error::PageNotStatic { .. }) = f.shoot().await {
                    refused += 1;
                    break;
                }
            }
            assert!(
                refused >= 1,
                "{path}: with the mask off the playing picture shoots as static, so the masked shots prove nothing"
            );
            // Mask on: identical.
            page.evaluate(ON).await.unwrap();
            let mut on = Vec::new();
            for _ in 0..3 {
                media_advance(&page, sel, min).await.unwrap();
                on.push(f.shoot().await.unwrap());
            }
            assert!(on[0] == on[1] && on[1] == on[2], "{path}: masked shots differ");
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn unmasked_playing_tiles_do_show_a_moving_picture_in_shots() {
        tokio::time::timeout(GUARD, attack("/live", ".tile-video", 2))
            .await
            .expect("the test hung");
    }

    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn unmasked_full_screen_view_does_show_a_moving_picture_in_shots() {
        tokio::time::timeout(GUARD, attack("/live/cam-sub", "#live-full-video", 1))
            .await
            .expect("the test hung");
    }

    /// Waits until both tiles of a plain-hub page have run dry: the hub served its 2 s and the playhead is within 0.1 s of the
    /// end of what is buffered (before it, or past it: `end - t < 0.1` also holds for a playhead past the end, so callers that
    /// need it at the end check `t <= end` themselves). (#685, measured: the policy no longer seeks a stalled playhead back.
    /// With nothing watching the video's frames Chrome lets the playhead run on past the end at 1 s/s with no `waiting` event;
    /// the page of `media_mark` watches them, see below.)
    async fn stall(f: &Fixture) {
        let page = f.page();
        // The frame callback goes in first, once both tiles exist: without it the playhead runs on past the end at 1 s/s and
        // the callers' `t <= end` would depend on how soon they look (the tracker installs once per element; a later
        // `media_mark` only resets the mark).
        page.wait_for("document.querySelectorAll('.tile-video').length === 2")
            .await
            .unwrap();
        page.evaluate(&media_mark(".tile-video")).await.unwrap();
        page.wait_for("(() => { const v = [...document.querySelectorAll('.tile-video')]; return v.length === 2 && v.every((e) => e.buffered.length > 0 && e.buffered.end(e.buffered.length - 1) >= 1.9 && e.buffered.end(e.buffered.length - 1) - e.currentTime < 0.1); })()").await.unwrap();
    }

    /// `live_mask_637` and ADR 0011 risk 12 take **new media and a playhead that moved on through it** (`common::media_moved`) as
    /// proof that a tile's picture plays; the frame counter was dropped because the player's live-edge tick used to re-seek a
    /// stalled playhead and each seek re-decoded a frame (before #685). On a stream that ran dry (no media after 2.0 s) the
    /// evidence must not rise: 120 animation frames later the buffer has not grown, the playhead has not passed the old end,
    /// and the condition does not hold.
    ///
    /// Why `t <= end + 0.001` holds here (measured, Chrome 158): `media_mark` registers a `requestVideoFrameCallback` on each
    /// video, and with one pending Chrome holds the playhead 0.03 s before the end of the media (`readyState` 2, one `waiting`
    /// event, no `stalled`). On the production page, where nothing watches the frames, the playhead runs on past the end at
    /// 1 s/s; the assertion would not hold there, and it says nothing about it. (Renamed from `the_frame_count_does_not_rise_while_the_stream_is_stalled`, which
    /// asserted the frame counter stays flat: it does not, and that is the reason it is no longer the evidence.)
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn the_media_evidence_does_not_rise_while_the_stream_is_stalled() {
        tokio::time::timeout(GUARD, async {
            let f = start_with(LiveHub::new().unwrap()).await;
            f.run(async |f| {
                open(f, "/live").await;
                stall(f).await;
                let page = f.page();
                page.evaluate(&media_mark(".tile-video")).await.unwrap();
                let before = page.evaluate(&media_state(".tile-video")).await.unwrap();
                // The setup proves "at the end", not just "near it": `end - t < 0.1` is also true of a playhead past the end.
                for i in 0..2 {
                    let (t, end) = (before[i]["t"].as_f64().unwrap(), before[i]["end"].as_f64().unwrap());
                    assert!(t <= end && end - t < 0.1, "tile {i}: the playhead is not at the end of the media: {before}");
                }
                page.evaluate_awaited("new Promise((r) => { let n = 120; const f = () => { n -= 1; if (n <= 0) r(true); else requestAnimationFrame(f); }; requestAnimationFrame(f); })").await.unwrap();
                let after = page.evaluate(&media_state(".tile-video")).await.unwrap();
                for i in 0..2 {
                    assert_eq!(before[i]["end"], after[i]["end"], "new media arrived: {before} {after}");
                    assert!(after[i]["t"].as_f64().unwrap() <= after[i]["end"].as_f64().unwrap() + 0.001, "the playhead passed the end of the media: {after}");
                }
                assert_eq!(
                    page.evaluate(&media_moved(".tile-video", 2)).await.unwrap(),
                    false,
                    "the evidence holds on a stalled stream: {before} then {after}"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }

    /// The very bracket of `live_mask_637`'s playing test (`media_advance`, shot, `media_advance`), three rounds, on a page whose
    /// streams ran dry. A sound bracket refuses the first round (its wait times out under the harness guard); if any round
    /// passes, the test's "the video really plays" proves nothing. The refusal is the pass.
    #[tokio::test]
    #[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
    async fn the_three_shot_bracket_refuses_a_stalled_stream() {
        tokio::time::timeout(GUARD, async {
            let f = start_with(LiveHub::new().unwrap()).await;
            f.run(async |f| {
                open(f, "/live").await;
                stall(f).await;
                let page = f.page();
                let state_before = page.evaluate(&media_state(".tile-video")).await.unwrap();
                let mut passed = 0;
                for _ in 0..3 {
                    if media_advance(&page, ".tile-video", 2).await.is_err() {
                        break;
                    }
                    f.shoot().await.unwrap();
                    if media_advance(&page, ".tile-video", 2).await.is_err() {
                        break;
                    }
                    passed += 1;
                }
                let state_after = page.evaluate(&media_state(".tile-video")).await.unwrap();
                assert_eq!(
                    passed, 0,
                    "a round of the 'really plays' bracket passed on stalled streams (no media after 2 s): {state_before} then {state_after}"
                );
            })
            .await
            .unwrap();
        })
        .await
        .expect("the test hung");
    }
}
