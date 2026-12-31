//! Whatever fails, comes late or gets lost: the event is shown.

use super::*;

/// The event of `world` is filtered, and the plant still moves.
async fn filtered(world: &mut World) {
    world.starts();
    world.play(&plant(10)).await;
    assert_eq!(
        world.told().await.last(),
        Some(&told("updated", 1, USUAL, true))
    );
}

/// What the event ends as, from the socket and the store, which must agree. The motion goes on for `ms`, then stops.
async fn end_of(world: &mut World, ms: u64) -> String {
    world.nothing(ms).await;
    world.stops();
    world.nothing(40_000).await;
    let last = world.told().await.pop().unwrap();
    assert!(!last.3, "it is closed");
    assert_eq!(
        world.stored(last.1).await.verdict().as_str(),
        last.2.split(' ').next().unwrap()
    );
    last.2
}

/// A camera without analysis, or whose analysis has not begun, has the events it always had.
#[tokio::test(start_paused = true)]
async fn without_a_frame_the_event_is_never_pending() {
    for cameras in [vec![], vec![("cam-a", learned())]] {
        let mut world = World::with(&cameras, EnginePolicy::default()).await;
        world.starts();
        world.nothing(1_000).await;
        assert_eq!(world.told().await, [told("opened", 1, "none", true)]);
        assert_eq!(end_of(&mut world, 0).await, "none");
    }
}

/// The frames stop while the event is filtered: it is shown 5 s after the last one.
#[tokio::test(start_paused = true)]
async fn an_analysis_that_stalls_shows_the_open_event_again() {
    let mut world = World::new().await;
    filtered(&mut world).await;
    world.nothing(4_000).await;
    assert_eq!(world.told().await, []);
    world.nothing(1_300).await;
    assert_eq!(world.told().await, [told("updated", 1, "none", true)]);
    assert_eq!(end_of(&mut world, 0).await, "none");
}

/// They stop just before or after its close. Nobody saw what came then.
#[tokio::test(start_paused = true)]
async fn an_analysis_that_stalls_around_the_close_shows_the_closed_event_again() {
    // Frames of the 5 s between the end of the motion and the close, and a few after it.
    for frames in [5, 13, 18, 24, 26, 30, 60] {
        let mut world = World::new().await;
        filtered(&mut world).await;
        world.stops();
        world.play(&quiet(frames)).await;
        world.nothing(10_000).await;
        let last = world.told().await.pop().unwrap();
        assert_eq!(
            last,
            (last.0.clone(), 1, "none".to_owned(), false),
            "{frames}"
        );
        assert_eq!(world.stored(1).await.verdict().as_str(), "none", "{frames}");
    }
}

/// Doubt of every kind, in the middle of a filtered event.
#[tokio::test(start_paused = true)]
async fn a_warm_up_a_lost_report_or_a_light_step_shows_the_event() {
    for (what, reason) in [
        ("warm-up", "missing_frames"),
        ("lost", "missing_frames"),
        ("light", "light_change"),
    ] {
        let log = ThreadLog::start();
        let mut world = World::new().await;
        filtered(&mut world).await;
        match what {
            "warm-up" => world.show(0, None),
            "lost" => {
                // The judge does not run between them, and the ring keeps 50.
                for shot in plant(51) {
                    world.show(0, Some(&shot));
                }
            }
            _ => {
                let report = world.cameras[0].film.light_step();
                world.push(0, report);
            }
        }
        world.play(&plant(5)).await;
        assert_eq!(
            world.told().await,
            [told("updated", 1, "none", true)],
            "{what}"
        );
        let line = log.matching(&["motion event judged", "verdict=\"none\"", reason]);
        assert_eq!(line.len(), 1, "{what}: {}", log.text());
        world.stops();
        world.play(&plant(40)).await;
        assert_eq!(
            world.told().await,
            [told("closed", 1, "none", false)],
            "{what}"
        );
    }
}

/// Nothing moves for the 10 s in which a verdict may come, and then the plant does.
#[tokio::test(start_paused = true)]
async fn a_verdict_after_the_deadline_changes_nothing() {
    let mut world = World::new().await;
    world.starts();
    world.play(&quiet(55)).await;
    let expected = [
        told("opened", 1, "pending", true),
        told("updated", 1, "none", true),
    ];
    assert_eq!(world.told().await, expected);
    world.play(&plant(20)).await;
    assert_eq!(world.told().await, []);
    // A person is still heeded.
    world.play(&plant_and_person(5)).await;
    assert_eq!(world.told().await, [told("updated", 1, "real", true)]);
}

/// A judge that says "usual" when the time is over, or long after the close, is not heard, even if the engine has not
/// noticed the time yet.
#[tokio::test(start_paused = true)]
async fn a_verdict_that_waited_too_long_is_refused() {
    let filtered = wardenlens_core::events::Verdict::Filtered(
        wardenlens_core::events::FilterReason::UsualMotion,
    );
    let mut world = World::new().await;
    let engine = world.service.judges().clone();
    world.starts();
    for wait in [10_001, 60_000] {
        for _ in 0..wait / 200 {
            world.play(&quiet(1)).await;
        }
        let message = FromJudge::Judged {
            camera: cam("cam-a"),
            id: EventId::new(1).unwrap(),
            verdict: filtered,
            is_complete: false,
        };
        engine.send(message).await.unwrap();
        world.nothing(1).await;
        assert!(world.told().await.iter().all(|t| t.2 != USUAL), "{wait}");
    }
}

/// The analysis gives up its lease and comes back while the event is still open. The motion from before and after the
/// gap together would be enough to filter it.
#[tokio::test(start_paused = true)]
async fn an_analysis_that_comes_back_does_not_hide_what_it_missed() {
    for gap in [1_500, 6_000, 60_000] {
        let mut world = World::new().await;
        filtered(&mut world).await;
        world.cameras[0].state.send_replace(State::SourceDown);
        world.nothing(gap).await;
        for _ in 0..25 {
            world.show(0, None);
            world.nothing(200).await;
        }
        world.cameras[0].state.send_replace(State::Analysing);
        world.play(&plant(30)).await;
        assert_eq!(
            world.told().await,
            [told("updated", 1, "none", true)],
            "{gap}"
        );
        // An event that opens now is judged again.
        world.stops();
        world.play(&quiet(40)).await;
        world.starts();
        world.play(&plant(5)).await;
        assert_eq!(
            world.told().await.last(),
            Some(&told("updated", 2, USUAL, true)),
            "{gap}"
        );
    }
}

/// An event that opens in the first 3 s after a warm-up has no complete look-back.
#[tokio::test(start_paused = true)]
async fn an_event_right_after_a_warm_up_is_shown() {
    // The first frame of the plant arrives before the signal of the camera, and belongs to the look-back too.
    for (frames, verdict) in [(13, "none"), (14, USUAL)] {
        let mut world = World::with(&[("cam-a", learned())], EnginePolicy::default()).await;
        world.show(0, None);
        world.play(&quiet(frames)).await;
        world.starts();
        world.play(&plant(10)).await;
        let expected = [
            told("opened", 1, "pending", true),
            told("updated", 1, verdict, true),
        ];
        assert_eq!(world.told().await, expected);
    }
}

/// ADR 0007 section 10: the socket has the event within 500 ms of its arrival, while the analysis and the judge hang. The
/// judge here is one that has joined, holds a lease and never reads what it is told.
#[tokio::test(start_paused = true)]
async fn a_judge_that_hangs_delays_no_event() {
    let mut world = World::with(&[], EnginePolicy::default()).await;
    let (notices, _never_read) = mpsc::channel(1);
    let engine = world.service.judges().clone();
    let camera = cam("cam-a");
    let join = FromJudge::Join {
        camera: camera.clone(),
        notices,
    };
    engine.send(join).await.unwrap();
    let frame = world.mono.now();
    engine
        .send(FromJudge::Analysed { camera, frame })
        .await
        .unwrap();
    for id in 1..=5 {
        let sent = Instant::now();
        world.starts();
        let message = world.heard.recv().await.unwrap();
        assert_eq!(message["change"], "opened");
        assert!(
            sent.elapsed() < Duration::from_millis(500),
            "{:?}",
            sent.elapsed()
        );
        assert_eq!(world.stored(id).await.id().get(), id);
        world.stops();
        world.nothing(6_000).await;
        let last = world.told().await.pop().unwrap();
        assert_eq!(last, told(&last.0.clone(), id, "none", false));
    }
}

/// The same signals with a decoder that fails all the time and without any analysis: a client hears the same.
#[tokio::test(start_paused = true)]
async fn events_are_unchanged_while_the_decoder_fails() {
    let mut heard = Vec::new();
    for fails in [false, true] {
        let cameras = [("cam-a", learned())];
        let cameras = if fails { &cameras[..] } else { &[] };
        let mut world = World::with(cameras, a_minute()).await;
        if fails {
            world.cameras[0].state.send_replace(State::DecoderFailed);
        }
        for second in 0..100 {
            match second % 20 {
                3 => world.starts(),
                9 => world.stops(),
                12 => world.signal("cam-a", EventKind::Person, SignalState::Pulse),
                _ => {}
            }
            // It starts again and again, and never gets past its warm-up.
            for _ in 0..5 {
                if fails && second % 7 < 3 {
                    world.show(0, None);
                }
                world.nothing(200).await;
            }
        }
        heard.push(world.messages().await);
    }
    assert_eq!(heard[0].len(), 20);
    assert_eq!(heard[0], heard[1]);
}

/// The wall clock steps by a day while the plant moves: verdicts go on, and an event of after the step has its time.
#[tokio::test(start_paused = true)]
async fn a_step_of_the_wall_clock_does_not_disturb_the_verdict() {
    for step in [-86_400_000, 86_400_000] {
        let mut world = World::with(&[("cam-a", learned())], a_minute()).await;
        world.play(&quiet(20)).await;
        world.starts();
        world.play(&plant(100)).await;
        world.step.store(step, std::sync::atomic::Ordering::SeqCst);
        world.play(&plant(210)).await;
        let all = world.told().await;
        assert_eq!(
            all.last(),
            Some(&told("updated", 2, USUAL, true)),
            "{all:?}"
        );
        let start = world.stored(2).await.started_at().as_i64();
        assert!((start - (T0 + 64_000 + step)).abs() < 500, "{start}");
    }
}
