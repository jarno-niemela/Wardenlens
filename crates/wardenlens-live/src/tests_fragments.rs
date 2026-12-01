//! ADR 0008 sections 1-3 and ticket #411: fragments in the window, the key view, the ports, B-slice
//! stickiness and the periodic tick. Same fixtures as `tests.rs`; fake clocks only (TEST-5).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::many_single_char_names,
    reason = "test fixtures: short names for hubs, clocks and readers, and counters as indices"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveItem, LiveSource, LiveSubscription, Mode, Stream,
};
use wardenlens_core::time::{MonoMs, MonotonicClock, Timestamp};
use wardenlens_core::video::Frame;
use wardenlens_mp4::{Fragment, H264Params as Mp4Params, Sample, init_segment};

use crate::tests::Hub;
use crate::tests::{
    FakeClock, MIB, MS, at, avcc, bare, drain, frame, hub, hub_with, key, limits, params, pf, seen,
    show, tfdts,
};
use crate::{HubError, HubItem, LiveHub, Subscription, run_ticks};

fn mp4_params() -> Mp4Params {
    let p = params(1);
    Mp4Params::new(&p.sps, &p.pps).unwrap()
}

fn fragments(items: &[HubItem]) -> Vec<Arc<crate::HubFragment>> {
    items
        .iter()
        .filter_map(|i| match i {
            HubItem::Fragment(f) => Some(Arc::clone(f)),
            _ => None,
        })
        .collect()
}

/// A frame with a B slice (`slice_type` 1): the first two `ue(v)` of its header are `1` and `010`.
fn b_frame(rtp: u32) -> Frame {
    let mut data = avcc(false, 100);
    data[5] = 0xa0;
    Frame::new(
        data,
        false,
        rtp,
        Timestamp::from_unix_millis(0),
        Some(params(1)),
        false,
    )
}

// ---- golden fragments through the window (ADR 0008 sections 1 and 2) ----

/// The window hands out exactly the bytes the muxer's `Fragment::write` produces for each access unit, with
/// the epoch's media time as `tfdt`, the next frame's distance as the duration, `au()` the bare access unit,
/// and the init segment of the stream's parameters.
#[test]
fn the_window_holds_golden_fragments_and_the_epochs_init_segment() {
    let (h, c) = hub();
    let units: Vec<(bool, u32, Vec<u8>)> = vec![
        (true, 1000, avcc(true, 120)),
        (false, 4600, avcc(false, 80)),
        (false, 9000, avcc(false, 64)),
        (false, 12_600, avcc(false, 64)),
    ];
    let mut s = None;
    for (n, (k, rtp, data)) in units.iter().enumerate() {
        let f = Frame::new(
            data.clone(),
            *k,
            *rtp,
            Timestamp::from_unix_millis(0),
            Some(params(1)),
            false,
        );
        at(&h, &c, n as u64 * 40, f);
        if n == 0 {
            s = Some(h.subscribe().unwrap());
        }
    }
    let mut s = s.unwrap();
    let got = fragments(&drain(&mut s));
    assert_eq!(got.len(), 3, "the last frame is held back");
    let times = [(0u64, 3600u32), (3600, 4400), (8000, 3600)];
    for (i, f) in got.iter().enumerate() {
        let (tfdt, dur) = times[i];
        let mut want = Vec::new();
        Fragment::write(
            u32::try_from(i + 1).unwrap(),
            tfdt,
            &[Sample {
                data: &units[i].2,
                duration: dur,
                is_sync: units[i].0,
            }],
            &mut want,
        )
        .unwrap();
        assert_eq!(f.bytes().as_ref(), want.as_slice(), "fragment {i}");
        assert_eq!(
            (f.seq(), f.tfdt(), f.duration(), f.is_sync()),
            (i as u64 + 1, tfdt, dur, i == 0)
        );
        assert_eq!(
            f.au().as_ref(),
            units[i].2.as_slice(),
            "bare access unit {i}"
        );
    }
    assert_eq!(
        s.init().init_segment.as_ref(),
        init_segment(&mp4_params()).unwrap().bytes()
    );
    assert_eq!(
        (s.init().width, s.init().height),
        (mp4_params().width(), mp4_params().height())
    );
}

// ---- the key view (ADR 0008 section 3) ----

/// A keyframes subscriber has its own sequence space and its own tfdt; the duration is the interval to the
/// previous keyframe clamped to 0.5-5 s. Views are built only while such a subscriber exists.
#[test]
fn the_key_view_has_its_own_sequence_and_follows_the_measured_interval() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    assert_eq!(
        h.retained_views(),
        0,
        "no keyframes subscriber: no view is built"
    );
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut a = h.subscribe().unwrap();
    // Keys at 0 (before the subscriber), 3 s, 3.2 s (0.2 s after: clamped up) and 12 s (clamped down).
    let plan = [
        (40u64, false, 9_000u32),
        (3000, true, 270_000),
        (3200, true, 288_000),
        (12_000, true, 1_080_000),
    ];
    for (ms, is_key, rtp) in plan {
        at(&h, &c, ms, frame(is_key, rtp, 100, None, false));
    }
    let views = fragments(&drain(&mut k));
    let got: Vec<(u64, u64, u32)> = views
        .iter()
        .map(|f| (f.seq(), f.tfdt(), f.duration()))
        .collect();
    assert_eq!(
        got,
        [(1, 0, 180_000), (2, 18_000, 45_000), (3, 810_000, 450_000)]
    );
    assert!(views.iter().all(|f| f.is_sync()));
    // The all-frames space is independent of the key view's.
    let all = fragments(&drain(&mut a));
    assert_eq!(
        all.first().map(|f| (f.seq(), f.tfdt())),
        Some((1, 0)),
        "its own space, from the first keyframe"
    );
    assert_eq!(h.retained_views(), 3);
    // The last keyframes subscriber leaving frees the views.
    drop(k);
    assert_eq!(h.retained_views(), 0);
    at(&h, &c, 12_040, pf(1_083_600));
    assert_eq!(h.retained_views(), 0, "no subscriber: not built again");
}

/// ADR 0008 section 1: a GOP overrun ends only the all-frames cursors; the key view and its sequence go on
/// (here across three oversize GOPs), and the bytes stay within `W`.
#[test]
fn a_keyframes_subscriber_stays_connected_across_three_oversize_gops() {
    let (h, c) = hub();
    let five = 5 * MIB;
    at(&h, &c, 0, frame(true, 0, five, None, false));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut seqs = Vec::new();
    for g in 1..=3u32 {
        let mut a = h.subscribe().unwrap();
        let (t, rtp) = (u64::from(g) * 1000, g * 90_000);
        at(&h, &c, t, frame(true, rtp, five, None, false));
        // A keyframes reader that keeps up reads the view as it appears.
        for item in drain(&mut k) {
            match item {
                HubItem::Fragment(f) => seqs.push((f.seq(), f.tfdt())),
                HubItem::End(r) => panic!("the key view ended: {r:?}"),
            }
        }
        for n in 1..=3u32 {
            at(
                &h,
                &c,
                t + u64::from(n) * 40,
                frame(false, rtp + n * 3600, five, None, false),
            );
            assert!(h.retained_bytes() <= crate::tests::W);
        }
        assert_eq!(h.epoch(), 0, "an overrun is not an epoch end");
        assert_eq!(
            seen(&mut a).last().map(String::as_str),
            Some("E:restarted"),
            "GOP {g}"
        );
    }
    let s: Vec<u64> = seqs.iter().map(|x| x.0).collect();
    assert_eq!(s, [1, 2, 3], "its own mfhd starts at 1 and goes on");
    assert!(seqs.windows(2).all(|w| w[0].1 < w[1].1), "tfdt rises");
}

/// A key view that does not fit is not built and never evicts the current GOP.
#[test]
fn a_key_view_that_does_not_fit_is_not_built_and_never_evicts_the_current_gop() {
    let (h, c) = hub();
    let four = 4 * MIB;
    at(&h, &c, 0, frame(true, 0, four, None, false));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    at(&h, &c, 40, frame(false, 3600, four, None, false));
    at(&h, &c, 80, frame(false, 7200, four, None, false));
    // The current GOP: three fragments (12 MiB) and the next keyframe held (4 MiB); its 4 MiB view would
    // break `W`, and the only way to fit it is to evict the current GOP.
    at(&h, &c, 120, frame(true, 10_800, four, None, false));
    assert_eq!((h.retained_entries(), h.retained_views()), (3, 0));
    assert!(h.retained_bytes() <= crate::tests::W);
    assert_eq!(h.epoch(), 0);
    assert!(k.try_next().is_none(), "no view to read yet");
}

/// The current GOP takes precedence over the key views: when only the bytes of an old view stand between a
/// push and an overrun, the view goes (the reader that kept up has read it) and the all-frames cursors stay.
#[test]
fn the_oldest_key_view_makes_room_for_the_current_gop_before_an_overrun() {
    let (h, c) = hub();
    let four = 4 * MIB;
    at(&h, &c, 0, frame(true, 0, four, None, false));
    let mut a = h.subscribe().unwrap();
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    at(&h, &c, 40, frame(true, 3600, four, None, false)); // view 1 (4 MiB) is built
    assert_eq!(h.retained_views(), 1);
    let mut a_seen = drain(&mut a);
    for (ms, rtp) in [(80u64, 7200u32), (120, 10_800), (160, 14_400)] {
        at(&h, &c, ms, frame(false, rtp, four, None, false));
        a_seen.extend(drain(&mut a)); // the all-frames reader keeps up
    }
    // Fragments 2 x 4 MiB + the held frame + the view = 16 MiB; the last push needed 4 MiB more.
    assert_eq!(h.epoch(), 0);
    assert_eq!(h.retained_views(), 0, "the view made room");
    assert_eq!(h.retained_entries(), 3, "and no overrun happened");
    assert!(h.retained_bytes() <= crate::tests::W);
    assert!(
        !a_seen.iter().any(|i| matches!(i, HubItem::End(_))),
        "the all-frames cursor stays"
    );
    assert_eq!(show(&a_seen), ["K1", "K2", "d3", "d4"]);
    assert_eq!(
        seen(&mut k),
        ["E:lagged"],
        "a key reader that did not keep up lost its view"
    );
}

// ---- B slices are sticky (ADR 0008 section 1) ----

#[test]
fn a_b_slice_ends_the_epoch_and_the_hub_refuses_everything_until_restart() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 80, b_frame(7200));
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut s), ["E:restarted"]);
    assert_eq!(h.subscribe().err(), Some(HubError::BFrames));
    // Sticky: later keyframes, with parameters, are ignored; nothing is published or retained.
    let published = h.published();
    at(&h, &c, 120, key(10_800));
    at(&h, &c, 160, pf(14_400));
    assert_eq!(h.published(), published);
    assert_eq!(h.retained_entries(), 0);
    assert_eq!(
        h.retained_bytes(),
        12 + 256,
        "only the parameter sets are kept"
    );
    assert_eq!(h.subscribe().err(), Some(HubError::BFrames));
}

/// A B slice is evidence wherever it is seen: also in a frame the hub drops (waiting for a keyframe) and
/// before the first init segment.
#[test]
fn a_b_slice_in_a_dropped_frame_is_still_sticky() {
    let (h, c) = hub();
    at(&h, &c, 0, bare(false, 0, 100, None, false)); // refused: no params yet
    at(&h, &c, 40, b_frame(3600));
    assert_eq!(h.subscribe().err(), Some(HubError::BFrames));

    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, frame(false, 3600, 100, None, true)); // a loss: dropped from here
    at(&h, &c, 80, b_frame(7200));
    assert_eq!(h.subscribe().err(), Some(HubError::BFrames));
}

// ---- the ports (ADR 0008 section 1, #402) ----

fn cam() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

#[tokio::test]
async fn the_source_refuses_another_camera_and_another_stream() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let src = h.handle();
    let other = CameraId::new("cam-b").unwrap();
    assert_eq!(
        LiveSource::subscribe(&src, &other, Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::NoSuchCamera)
    );
    // The hub of `hub()` serves the sub stream.
    assert_eq!(
        LiveSource::subscribe(&src, &cam(), Stream::Main, Mode::All)
            .await
            .err(),
        Some(LiveError::NoSuchStream)
    );
    assert!(
        LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
            .await
            .is_ok()
    );
}

/// With no init segment yet the call waits for the first keyframe, and is cancel-safe.
#[tokio::test]
async fn the_source_waits_for_the_first_init_and_dropping_the_wait_leaks_nothing() {
    let (h, c) = hub();
    let src = h.handle();
    {
        let id = cam();
        let mut wait = Box::pin(LiveSource::subscribe(&src, &id, Stream::Sub, Mode::All));
        assert!(
            futures_poll(&mut wait).await.is_none(),
            "pending: no epoch yet"
        );
    } // dropped
    assert_eq!(h.subscriber_count(), 0);
    let src2 = src.clone();
    let task =
        tokio::spawn(
            async move { LiveSource::subscribe(&src2, &cam(), Stream::Sub, Mode::All).await },
        );
    tokio::task::yield_now().await;
    at(&h, &c, 0, key(0));
    let mut sub = task.await.unwrap().unwrap();
    at(&h, &c, 40, pf(3600));
    let LiveItem::Fragment(f) = LiveSubscription::next(&mut sub).await else {
        panic!("a fragment")
    };
    assert_eq!((f.seq, f.tfdt, f.duration, f.is_sync), (1, 0, 3600, true));
    assert_eq!(&LiveSubscription::init(&sub).init_segment[4..8], b"ftyp");
}

/// Polls a future once; `Some` when it completed.
async fn futures_poll<F: std::future::Future + Unpin>(f: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *f).poll(cx) {
        std::task::Poll::Ready(v) => std::task::Poll::Ready(Some(v)),
        std::task::Poll::Pending => std::task::Poll::Ready(None),
    })
    .await
}

#[tokio::test]
async fn the_source_maps_every_refusal_to_its_live_error() {
    // B frames: not retryable.
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, b_frame(3600));
    let src = h.handle();
    assert_eq!(
        LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::BFramesUnsupported)
    );
    // Shutdown closes with `Shutdown`, a vanished source with `SourceLost`.
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let src = h.handle();
    h.close();
    assert_eq!(
        LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::ShuttingDown)
    );
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let src = h.handle();
    drop(h);
    assert_eq!(
        LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::SourceUnavailable)
    );
    // The per-hub bound: try later.
    let (h, c) = hub_with(limits(|i| i.max_streams = 1));
    at(&h, &c, 0, key(0));
    let src = h.handle();
    let _first = LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
        .await
        .unwrap();
    assert_eq!(
        LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::SourceUnavailable)
    );
}

#[tokio::test]
async fn the_subscription_yields_fragments_then_the_end_reason() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let src = h.handle();
    let mut sub = LiveSource::subscribe(&src, &cam(), Stream::Sub, Mode::Keyframes)
        .await
        .unwrap();
    at(&h, &c, 40, pf(3600));
    at(&h, &c, 3000, key(270_000));
    let LiveItem::Fragment(f) = LiveSubscription::next(&mut sub).await else {
        panic!("a key view")
    };
    assert_eq!((f.seq, f.tfdt, f.is_sync), (1, 0, true));
    h.close();
    assert_eq!(
        LiveSubscription::next(&mut sub).await,
        LiveItem::End(LiveEndReason::Shutdown)
    );
}

// ---- the periodic tick (#411, #415 security review) ----

/// A reader of a source that stopped publishing: only the ticker can end the epoch. Not at 10 s, at 11 s.
#[tokio::test(start_paused = true)]
async fn the_ticker_ends_a_source_that_stopped_publishing_as_source_lost() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    at(&h, &c, 40, pf(3600));
    let mut s = h.subscribe().unwrap();
    let _ = drain(&mut s);
    let task = tokio::spawn(run_ticks(h.handle()));
    for secs in 1..=10u64 {
        c.set(secs * 1000);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(
        h.epoch(),
        0,
        "10.000 s since the last frame is within the stall bound... "
    );
    c.set(11_000);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.epoch(),
        1,
        "...and one second later the ticker ended the epoch"
    );
    assert!(matches!(
        s.next().await,
        HubItem::End(LiveEndReason::SourceLost)
    ));
    h.close();
    tokio::time::advance(Duration::from_secs(1)).await;
    // The ticker stops with the hub (a ticker that did not would run for ever: the virtual timeout fires).
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

/// The join burst bound fires from the ticker alone: a joiner that never reads is within the bound at 10 s
/// and lagged a second later, with nothing published in between.
#[tokio::test(start_paused = true)]
async fn the_ticker_ends_a_stuck_joiner_as_lagged_for_a_quiet_source() {
    for (secs, lagged) in [(10u64, false), (11, true)] {
        let (h, c) = hub_with(limits(|i| {
            i.source_stall_secs = 60;
            i.window_max_age_secs = 120;
        }));
        at(&h, &c, 0, key(0));
        at(&h, &c, 40, pf(3600));
        let mut s = h.subscribe().unwrap(); // joined at 40 ms, burst: K1, never read
        let _task = tokio::spawn(run_ticks(h.handle()));
        for t in 1..=secs {
            c.set(t * 1000);
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
        }
        let last = seen(&mut s).pop();
        assert_eq!(
            last.as_deref() == Some("E:lagged"),
            lagged,
            "at {secs} s: {last:?}"
        );
    }
}

struct CountClock(Arc<FakeClock>, Arc<AtomicUsize>);

impl MonotonicClock for CountClock {
    fn now(&self) -> MonoMs {
        self.1.fetch_add(1, Ordering::SeqCst);
        MonoMs::from_millis(self.0.0.load(Ordering::SeqCst))
    }
}

/// At most one tick a second: 100 steps of 100 ms read the clock about once per second.
#[tokio::test(start_paused = true)]
async fn the_ticker_runs_at_most_once_a_second() {
    let fake = Arc::new(FakeClock::default());
    let reads = Arc::new(AtomicUsize::new(0));
    let h = LiveHub::new(
        cam(),
        wardenlens_core::catalogue::StreamRole::Sub,
        limits(|_| {}),
        CountClock(Arc::clone(&fake), Arc::clone(&reads)),
    );
    let _task = tokio::spawn(run_ticks(h.handle()));
    tokio::task::yield_now().await;
    reads.store(0, Ordering::SeqCst);
    for _ in 0..100 {
        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
    }
    let n = reads.load(Ordering::SeqCst);
    assert!((9..=11).contains(&n), "{n} reads in 10 s");
}

// ---- more of the window rules over fragments (mutation checks) ----

/// A keyframe beyond the writer's gap bound (120 s of media after a long loss) restarts the writers on their
/// own with a new init segment: the hub must end the old epoch for every reader and serve the new one.
#[test]
fn a_keyframe_beyond_the_gap_bound_ends_the_epoch_and_starts_a_new_one() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut s = h.subscribe().unwrap();
    // A loss, then dropped deltas whose RTP time advances 9 s each: 14 of them are 126 s of media.
    at(&h, &c, 40, frame(false, 9 * 90_000, 100, None, true));
    for n in 2..=14u32 {
        at(&h, &c, u64::from(n) * 40, pf(n * 9 * 90_000));
    }
    assert_eq!(h.epoch(), 0);
    at(&h, &c, 600, key(15 * 9 * 90_000));
    assert_eq!(h.epoch(), 1);
    assert_eq!(seen(&mut s).last().map(String::as_str), Some("E:restarted"));
    let mut t = h.subscribe().unwrap();
    at(&h, &c, 640, pf(16 * 9 * 90_000 + 3600));
    let got = fragments(&drain(&mut t));
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].seq(), got[0].tfdt(), got[0].is_sync()),
        (1, 0, true)
    );
    // The clock ran on across the restart: the keyframe is time 0, the delta after it its real distance later.
    at(&h, &c, 680, pf(16 * 9 * 90_000 + 7200));
    assert_eq!(tfdts(&mut t), [9 * 90_000 + 3600]);
}

/// A writer error handled directly: a loss keeps the epoch and waits for a keyframe, any other ends it.
#[test]
fn a_writer_error_is_a_loss_or_an_epoch_end_in_the_window() {
    use crate::limits::Caps;
    use crate::window::State;
    use wardenlens_mp4::Mp4Error as E;
    let caps = Caps::new(&limits(|_| {}));
    let started = || {
        let mut st = State::new();
        st.publish(key(0), MonoMs::from_millis(0), &caps);
        st.publish(pf(3600), MonoMs::from_millis(40), &caps);
        assert_eq!((st.epoch(), st.retained_entries()), (0, 1));
        st
    };
    for e in [E::StepTooLarge { ticks: 9, max: 8 }, E::EmptySample] {
        let mut st = started();
        st.on_writer_error(&e);
        assert_eq!((st.epoch(), st.retained_entries()), (0, 1), "{e}");
        // Waiting for a keyframe: a delta is dropped, a keyframe resumes.
        st.publish(pf(7200), MonoMs::from_millis(80), &caps);
        assert_eq!(st.retained_entries(), 1, "{e}");
        st.publish(key(10_800), MonoMs::from_millis(120), &caps);
        assert_eq!(
            st.retained_entries(),
            2,
            "{e}: the held delta spans the loss"
        );
    }
    for e in [
        E::SequenceExhausted,
        E::TimeNotIncreasing {
            previous: 2,
            dts: 1,
        },
    ] {
        let mut st = started();
        st.on_writer_error(&e);
        assert_eq!((st.epoch(), st.retained_entries()), (1, 0), "{e}");
    }
}

/// Key views age out like entries (strictly older than `window_max_age_secs`), on a publish and on a tick.
#[test]
fn key_views_are_evicted_by_age_on_a_publish_and_on_a_tick() {
    let l = limits(|i| {
        i.window_max_age_secs = 5;
        i.window_min_ms = 1000;
        i.source_stall_secs = 3;
    });
    for (age, by_tick, gone) in [
        (5000u64, false, false),
        (5001, false, true),
        (5000, true, false),
        (5001, true, true),
    ] {
        let (h, c) = hub_with(l);
        at(&h, &c, 0, key(0));
        let _k = h.subscribe_mode(Mode::Keyframes).unwrap();
        at(&h, &c, 2000, key(2000 * MS)); // its view enters the window at 2000 ms
        for t in [4000u64, 6000, 7000] {
            at(&h, &c, t, pf(u32::try_from(t).unwrap() * MS));
        }
        assert_eq!(h.retained_views(), 1);
        let now = 2000 + age;
        if by_tick {
            c.set(now);
            h.tick();
        } else {
            at(&h, &c, now, pf(u32::try_from(now).unwrap() * MS));
        }
        assert_eq!(
            h.retained_views() == 0,
            gone,
            "age {age} ms, tick {by_tick}"
        );
    }
}

/// The key deque is bounded by `window_max_entries` too (oldest first).
#[test]
fn the_key_views_are_bounded_by_the_entry_bound() {
    let (h, c) = hub_with(limits(|i| i.window_max_entries = 256));
    at(&h, &c, 0, key(0));
    let _k = h.subscribe_mode(Mode::Keyframes).unwrap();
    for n in 1..=300u32 {
        at(&h, &c, u64::from(n), key(n * 3600));
    }
    assert_eq!(h.retained_views(), 256);
}

/// A key view makes room by evicting the oldest older GOP of the all-frames window (never the current one).
#[test]
fn a_key_view_evicts_an_older_gop_when_that_is_what_lets_it_fit() {
    let (h, c) = hub();
    let (six, four) = (6 * MIB, 4 * MIB);
    at(&h, &c, 0, frame(true, 0, six, None, false));
    let _k = h.subscribe_mode(Mode::Keyframes).unwrap();
    at(&h, &c, 40, frame(true, 3600, six, None, false));
    assert_eq!(
        h.retained_views(),
        0,
        "6 + 6 + 6 MiB: the view does not fit and nothing may go"
    );
    at(&h, &c, 80, frame(true, 7200, four, None, false));
    assert_eq!(
        (h.retained_entries(), h.retained_views()),
        (1, 1),
        "the first GOP went, the view of the new keyframe is built"
    );
    assert!(h.retained_bytes() <= crate::tests::W);
}

/// Lag rule (b) holds for the key view too: a key reader that never reads is ended `lag_persist_secs`
/// after its trail passed `max(3 s, GOP)` of key-view time.
#[test]
fn the_persistence_rule_applies_to_a_keyframes_reader() {
    for (check_ms, lagged) in [(7999u64, false), (8000, true)] {
        let (h, c) = hub_with(limits(|i| i.window_min_ms = 10_000));
        at(&h, &c, 0, key(0));
        let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
        for n in 1..=7u32 {
            at(&h, &c, u64::from(n) * 1000, key(n * 90_000));
        }
        c.set(check_ms);
        h.tick();
        let last = seen(&mut k).pop();
        // Views at 1 s..7 s: the cursor sits at 1 s; the head passes 4 s of trail at 5 s (5 - 1 > 3), so the
        // persistence clock starts at 5000 ms and is met at 8000 ms.
        assert_eq!(
            last.as_deref() == Some("E:lagged"),
            lagged,
            "at {check_ms} ms: {last:?}"
        );
    }
}

/// A keyframes joiner takes the latest existing view, not the oldest.
#[test]
fn a_keyframes_joiner_starts_at_the_latest_view() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let _first = h.subscribe_mode(Mode::Keyframes).unwrap();
    for n in 1..=3u32 {
        at(&h, &c, u64::from(n) * 1000, key(n * 90_000));
    }
    let mut late = h.subscribe_mode(Mode::Keyframes).unwrap();
    assert_eq!(seen(&mut late), ["K3"]);
}

/// `W` stays a hard cap even if the window cannot hold the fragment and the frame the writer holds (not
/// reachable with limits validated by core: a window is at least 18 MiB and a sample at most 8 MiB, so this
/// builds a hand-made small cap): the push is an overrun, never an excess.
#[test]
fn a_fragment_and_held_frame_that_cannot_fit_even_an_empty_window_are_an_overrun() {
    use crate::limits::Caps;
    use crate::window::State;
    let caps = Caps {
        window_bytes: 2000,
        ..Caps::new(&limits(|_| {}))
    };
    let mut st = State::new();
    st.publish(
        frame(true, 0, 600, None, false),
        MonoMs::from_millis(0),
        &caps,
    );
    assert!(st.used_bytes() <= 2000);
    st.publish(
        frame(false, 3600, 600, None, false),
        MonoMs::from_millis(40),
        &caps,
    );
    assert_eq!(st.retained_entries(), 0, "the fragment was not stored");
    assert!(st.used_bytes() <= 2000, "{}", st.used_bytes());
    assert_eq!(st.epoch(), 0);
}

// ---- W is a hard cap after EVERY push, under key-view pressure (round 2) ----

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33).checked_rem(n).unwrap_or(0)
    }
}

/// `retained_bytes() <= W` after every publish, with a keyframes reader that keeps up, one that ended
/// `lagged` and was not dropped, and none; views that hold most of `W` (20 one-second GOPs of a 1 MiB
/// keyframe), then, at the entry bound (256) and with an empty window after an overrun, large keyframes and
/// deltas (up to 8 MiB) in random order. The current GOP takes precedence over the key views (ADR 0008
/// section 1): views make room before an overrun, and an overrun never leaves the held frame on top of views
/// over `W`.
#[test]
fn retained_bytes_never_exceed_w_after_any_publish_under_key_view_pressure() {
    for seed in 1..=8u64 {
        for reader in 0..3u8 {
            let (h, c) = hub_with(limits(|i| i.window_max_entries = 256));
            let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            at(&h, &c, 1000, frame(true, 0, 1024, None, false));
            // 0: keeps up, 1: never reads (ends lagged, stays undropped), 2: none.
            let mut k = (reader < 2).then(|| h.subscribe_mode(Mode::Keyframes).unwrap());
            let mut rtp = 0u32;
            let mut step = |h: &Hub, key: bool, len: usize, k: &mut Option<Subscription>| {
                rtp = rtp.wrapping_add(9000);
                at(h, &c, 1000, frame(key, rtp, len, None, false));
                if let (0, Some(k)) = (reader, k.as_mut()) {
                    let _ = drain(k);
                }
            };
            for _ in 0..20u32 {
                step(&h, true, MIB, &mut k);
                for _ in 1..10 {
                    step(&h, false, 1024, &mut k);
                }
            }
            for round in 0..6u32 {
                // A run of small deltas up to (and sometimes just past) the entry bound, then large frames.
                let run = 245 + usize::try_from(rng.below(25)).unwrap();
                step(&h, round % 2 == 0, 1024, &mut k);
                for _ in 0..run {
                    step(&h, false, 1024, &mut k);
                }
                for _ in 0..6 {
                    let key = rng.below(3) == 0;
                    let len = 4 * MIB + usize::try_from(rng.below(4 * MIB as u64 - 4096)).unwrap();
                    step(&h, key, len, &mut k);
                    assert!(
                        h.retained_bytes() <= crate::tests::W,
                        "seed {seed} reader {reader} round {round}: {} bytes (views {}, entries {})",
                        h.retained_bytes(),
                        h.retained_views(),
                        h.retained_entries()
                    );
                }
            }
        }
    }
}

/// A keyframes subscription that ended (`lagged`) but was not dropped no longer wants views: they are freed at
/// the next publish, not held against `W` until the server drops it.
#[test]
fn the_views_of_an_ended_keyframes_subscription_are_freed_at_the_next_publish() {
    let (h, c) = hub_with(limits(|i| i.window_max_entries = 256));
    at(&h, &c, 0, key(0));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    for n in 1..=300u32 {
        at(&h, &c, u64::from(n), key(n * 3600));
    }
    assert!(h.retained_views() > 0);
    assert_eq!(seen(&mut k).last().map(String::as_str), Some("E:lagged"));
    at(&h, &c, 400, pf(301 * 3600));
    assert_eq!(h.retained_views(), 0);
    assert_eq!(h.subscriber_count(), 1, "still not dropped");
}

// ---- the key writer's reset (round 3) ----

/// 25 fps, 2 s GOPs, default limits. A keyframes session (dropped, or ended `lagged` and not dropped) ends,
/// 160 s pass with no keyframes subscriber, then a new session joins **mid-GOP**. The key writer must have been
/// reset: otherwise its stale last time makes the first delta it is fed a `StepTooLarge` (more than 120 s), which
/// is a loss for the whole stream, and every all-frames reader loses frames until the next keyframe.
fn key_session_after_a_long_gap(drop_first_session: bool) {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut first = Some(h.subscribe_mode(Mode::Keyframes).unwrap());
    let mut all = h.subscribe().unwrap();
    let mut frames = 1u32;
    let mut got = 0u32;
    let mut second = None;
    let pull = |all: &mut Subscription, got: &mut u32| {
        for item in drain(all) {
            match item {
                HubItem::Fragment(_) => *got += 1,
                HubItem::End(r) => panic!("the all-frames reader ended: {r:?}"),
            }
        }
    };
    // Four GOPs with the first session (read promptly), then 160 s without a keyframes subscriber.
    let total = 100 + 4000 + 25 + 150;
    while frames < total {
        let n = frames;
        let k = n.is_multiple_of(50);
        at(
            &h,
            &c,
            u64::from(n) * 40,
            frame(k, n * 3600, 1000, None, false),
        );
        frames += 1;
        if n == 100 {
            if drop_first_session {
                drop(first.take());
            } // else: it never reads again and ends `lagged`, undropped
        } else if n < 100
            && let Some(f) = first.as_mut()
        {
            let _ = drain(f);
        }
        if n == 100 + 4000 + 25 {
            // Mid-GOP (25 frames after a keyframe).
            second = Some(h.subscribe_mode(Mode::Keyframes).unwrap());
        }
        pull(&mut all, &mut got);
    }
    assert_eq!(
        got,
        frames - 1,
        "the all-frames reader got every frame (the last is held back)"
    );
    let views = fragments(&drain(&mut second.unwrap()));
    assert_eq!(
        views.first().map(|f| (f.seq(), f.tfdt(), f.is_sync())),
        Some((1, 0, true)),
        "the second session starts at K1 @ 0"
    );
    drop(first);
}

#[test]
fn a_keyframes_join_mid_gop_after_the_first_session_was_dropped_costs_no_frame() {
    key_session_after_a_long_gap(true);
}

#[test]
fn a_keyframes_join_mid_gop_after_the_first_session_ended_undropped_costs_no_frame() {
    key_session_after_a_long_gap(false);
}

/// Minor 3: when the overrun is unavoidable even without views, it is declared first and the views survive it
/// (ADR 0008 section 1: the key view continues across an overrun); they only give way for what the held frame
/// needs.
#[test]
fn an_unavoidable_overrun_keeps_the_key_views() {
    let (h, c) = hub();
    at(&h, &c, 0, key(0));
    let mut k = h.subscribe_mode(Mode::Keyframes).unwrap();
    let mut a = h.subscribe().unwrap();
    for g in 1..=6u32 {
        at(
            &h,
            &c,
            u64::from(g) * 1000,
            frame(true, g * 90_000, 1024, None, false),
        );
        let _ = drain(&mut k);
    }
    let rtp = 7 * 90_000;
    at(&h, &c, 7000, frame(true, rtp, MIB, None, false));
    at(&h, &c, 7040, frame(false, rtp + 3600, 6 * MIB, None, false));
    at(&h, &c, 7080, frame(false, rtp + 7200, 6 * MIB, None, false));
    let views = h.retained_views();
    assert_eq!(views, 7);
    assert!(h.retained_entries() > 0);
    // 1 + 6 + 6 MiB of fragments and a 6 MiB held frame cannot fit `W`, views or not.
    at(
        &h,
        &c,
        7120,
        frame(false, rtp + 10_800, 6 * MIB, None, false),
    );
    assert_eq!(h.retained_entries(), 0, "an overrun");
    assert_eq!(h.retained_views(), views, "the views survived it");
    assert!(h.retained_bytes() <= crate::tests::W);
    assert_eq!(seen(&mut a).last().map(String::as_str), Some("E:restarted"));
    assert_eq!(end_of_keys(&mut k), None, "the keyframes reader stays");
}

fn end_of_keys(k: &mut Subscription) -> Option<LiveEndReason> {
    drain(k).iter().find_map(|i| match i {
        HubItem::End(r) => Some(*r),
        _ => None,
    })
}
