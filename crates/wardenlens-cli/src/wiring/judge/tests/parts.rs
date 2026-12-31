//! The judge by itself: the lease, the log, the queues and the stop.

use super::super::log::{MOST_LINES, PERIOD};
use super::*;

/// The frames that renew the lease, of frames that arrive at these times.
fn renewals(arrivals: impl IntoIterator<Item = (u64, bool)>) -> Vec<u64> {
    let mut judge = lone_judge(MotionMask::new());
    let (mut film, mut out) = (Film::default(), Vec::new());
    let shot = Shot::new();
    for (at, is_valid) in arrivals {
        let report = film.report(is_valid.then_some(&shot));
        let at = MonoMs::from_millis(at);
        judge.observe(&Arrived { at, report }, &mut out);
    }
    let of = |m: &FromJudge| match m {
        FromJudge::Analysed { frame, .. } => Some(frame.as_millis()),
        _ => None,
    };
    out.iter().filter_map(of).collect()
}

/// Every second at the latest, however the video arrives, and never with a frame that shows nothing.
#[test]
fn the_lease_is_renewed_every_second_while_valid_frames_arrive() {
    let valid = |at| (at, true);
    assert_eq!(
        renewals((0..16).map(|n| valid(n * 200))),
        [0, 800, 1600, 2400]
    );
    // One second of video at a time, 5 frames each, a little early.
    let bursts = (0..4).flat_map(|n| [valid(n * 999); 5]);
    assert_eq!(renewals(bursts), [0, 999, 1998, 2997]);
    assert_eq!(renewals((0..50).map(|n| (n * 200, false))), [0; 0]);
    // The first valid one after a warm-up counts at once.
    let after = [
        (0, true),
        (200, false),
        (900, false),
        (1100, true),
        (1300, true),
    ];
    assert_eq!(renewals(after), [0, 1100]);
}

#[test]
fn a_light_step_keeps_the_lease() {
    let mut judge = lone_judge(MotionMask::new());
    let (at, report) = (MonoMs::from_millis(5), Film::default().light_step());
    let mut out = Vec::new();
    judge.observe(&Arrived { at, report }, &mut out);
    assert!(matches!(out[..], [FromJudge::Analysed { .. }]), "{out:?}");
}

/// A place is announced once, when it is learned, with what the mask is good for from then on.
fn assert_one_line(gust: &[Shot], mask: &str) {
    let log = ThreadLog::start();
    let cells = learn(gust).area(Mode::Day).len();
    let lines = log.matching(&[
        "INFO",
        "camera=cam-a ",
        "a place with usual motion was learned",
    ]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains(&format!("learned_cells={cells} mask=\"{mask}\"")),
        "{lines:?}"
    );
}

#[test]
fn a_learned_place_is_logged_once() {
    assert_one_line(&plant(20), "active");
}

/// Seven plants together cover more than a quarter of the picture with their borders. A mask of that size hides nothing.
#[test]
fn a_learned_place_that_makes_the_mask_too_large_is_logged_as_that() {
    let seven = |k: u8| {
        (0..7_u8).map(move |n| {
            let cells = area(2 + 7 * (n % 4) + k / 2 % 2, 1 + 7 * (n / 4), 3, 3);
            (cells, u64::from(n))
        })
    };
    let garden: Vec<Shot> = (0..12).map(|k| seven(k).collect()).collect();
    assert_one_line(&garden, "too_large");
}

/// A camera that reports motion all day long: each judgement has its line, but only some are at `info`.
#[tokio::test(start_paused = true)]
async fn the_log_of_a_restless_camera_is_bounded_and_loses_no_judgement() {
    let log = ThreadLog::start();
    let mut lines = super::super::log::Lines::default();
    let events = 24 * 360;
    for n in 1..=events {
        let judgement = Judgement {
            event: EventId::new(n).unwrap(),
            finding: wardenlens_core::motion::Finding::UsualMotion,
            is_complete: false,
        };
        lines.judged(&cam("cam-a"), judgement, ("active", "analysing"));
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    let (told, quiet) = (
        log.matching(&["INFO", "motion event judged"]),
        log.matching(&["DEBUG", "motion event judged"]),
    );
    assert_eq!(u64::try_from(told.len() + quiet.len()).unwrap(), events);
    let periods = 24 * 3600 / PERIOD.as_secs();
    assert_eq!(
        told.len(),
        usize::try_from(periods * u64::from(MOST_LINES)).unwrap()
    );
    // 180 events in half an hour.
    let most = usize::try_from(MOST_LINES).unwrap();
    assert!(
        told[most - 1].contains("held_back=0 "),
        "{}",
        told[most - 1]
    );
    assert!(told[most].contains("held_back=150 "), "{}", told[most]);
    assert!(told[most + 1].contains("held_back=0 "));
}

/// The queue to the engine is full: the judge waits, and loses neither a verdict nor its order.
#[tokio::test(start_paused = true)]
async fn a_judge_waits_for_a_full_queue_and_drops_nothing() {
    let (engine, mut inbox) = mpsc::channel(1);
    let (writer, reports) = Writer::new();
    let (_state, state) = watch::channel(State::Analysing);
    let input = Input {
        camera: cam("cam-a"),
        view: View { state, reports },
        mask: learned(),
        home: None,
    };
    let _judges = start([input], &engine, &CancelToken::new());
    let Some(FromJudge::Join { notices, .. }) = inbox.recv().await else {
        panic!("it joins first");
    };
    let mut film = Film::default();
    let mut push = |shots: &[Shot]| {
        for shot in shots {
            let at = MonoMs::from_millis(film.next * 200);
            let report = film.report(Some(shot));
            writer.push(Arrived { at, report });
        }
    };
    push(&quiet(20));
    tokio::time::sleep(FRAME).await;
    let at = MonoMs::from_millis(4000);
    let times = wardenlens_core::events::OpenTimes {
        started: at,
        opened: at,
    };
    let sources = wardenlens_core::events::EventSources::of(EventSource::Onvif);
    let id = EventId::new(7).unwrap();
    // The inbox is full of leases while all this happens.
    push(&plant(10));
    tokio::time::sleep(FRAME).await;
    notices
        .try_send(Notice::Opened { id, times, sources })
        .unwrap();
    push(&plant_and_person(10));
    let mut verdicts = Vec::new();
    while let Ok(Some(message)) = tokio::time::timeout(FRAME, inbox.recv()).await {
        if let FromJudge::Judged { judgement, .. } = message {
            verdicts.push((judgement.event.get(), judgement.verdict().as_str()));
        }
    }
    assert_eq!(verdicts.last(), Some(&(7, "real")), "{verdicts:?}");
}

/// A judge that is behind hears of every event before it renews the lease, or the engine would trust a judge that does not
/// know what it has to judge.
#[tokio::test(start_paused = true)]
async fn a_judge_that_is_behind_reads_its_notices_before_the_frames() {
    let (engine, mut inbox) = mpsc::channel(64);
    let (writer, reports) = Writer::new();
    let (_state, state) = watch::channel(State::Analysing);
    let input = Input {
        camera: cam("cam-a"),
        view: View { state, reports },
        mask: learned(),
        home: None,
    };
    let _judges = start([input], &engine, &CancelToken::new());
    let Some(FromJudge::Join { notices, .. }) = inbox.recv().await else {
        panic!("it joins first");
    };
    // The look-back has a hole, so every event is `none` as soon as the judge hears of it.
    let mut film = Film::default();
    let mut push = |shot: Option<&Shot>| {
        let at = MonoMs::from_millis(film.next * 200);
        let report = film.report(shot);
        writer.push(Arrived { at, report });
    };
    let still = Shot::new();
    push(None);
    (0..5).for_each(|_| push(Some(&still)));
    tokio::time::sleep(FRAME).await;
    while inbox.try_recv().is_ok() {}
    let at = MonoMs::from_millis(1000);
    let times = wardenlens_core::events::OpenTimes {
        started: at,
        opened: at,
    };
    let sources = wardenlens_core::events::EventSources::of(EventSource::Onvif);
    for id in 1..=10 {
        let id = EventId::new(id).unwrap();
        notices
            .try_send(Notice::Opened { id, times, sources })
            .unwrap();
        push(Some(&still));
    }
    tokio::time::sleep(FRAME).await;
    let messages: Vec<_> = std::iter::from_fn(|| inbox.try_recv().ok()).collect();
    let is_verdict = |m: &FromJudge| matches!(m, FromJudge::Judged { .. });
    let first = messages.iter().take_while(|m| is_verdict(m)).count();
    assert!(first == 10 && messages.len() > 10, "{messages:?}");
}

#[tokio::test(start_paused = true)]
async fn the_judges_end_with_the_reports_or_with_the_engine() {
    for reports_end in [false, true] {
        let world = World::new().await;
        if reports_end {
            world.stop().await;
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        assert!(world.service.stop(deadline).await);
        world.cameras[0].state.send_replace(State::Analysing);
        assert!(world.judges.stop(deadline).await, "the engine is gone");
    }
}

/// A judge that ends while the service runs is reported once, with its camera; one that ends with the service is not.
#[tokio::test(start_paused = true)]
async fn a_judge_that_ends_too_early_is_reported_once() {
    for (panics, stopping, lines, text) in [
        (false, false, 1, "is_panic=false"),
        (true, false, 1, "is_panic=true"),
        (true, true, 1, "is_panic=true"),
        (false, true, 0, ""),
    ] {
        let log = ThreadLog::start();
        let stop = CancelToken::new();
        if stopping {
            stop.cancel();
        }
        let work = async move {
            assert!(!panics, "synthetic");
            Kept::new(cam("cam-a"), MotionMask::new(), None)
        };
        watched(cam("cam-a"), work, stop).await;
        let told = log.matching(&[
            "WARN",
            "camera=cam-a ",
            "judge of the motion events has ended",
            text,
        ]);
        assert_eq!(told.len(), lines, "{panics} {stopping}: {}", log.text());
    }
}

/// The same with a real judge, whose reports end.
#[tokio::test(start_paused = true)]
async fn a_judge_whose_analysis_ended_is_reported() {
    for stopping in [false, true] {
        let log = ThreadLog::start();
        let (writer, reports) = Writer::new();
        let (_state, state) = watch::channel(State::Analysing);
        let input = Input {
            camera: cam("cam-a"),
            view: View { state, reports },
            mask: MotionMask::new(),
            home: None,
        };
        let (engine, _inbox) = mpsc::channel(8);
        let stop = CancelToken::new();
        let judges = start([input], &engine, &stop);
        tokio::time::sleep(FRAME).await;
        assert_eq!(log.matching(&["has ended"]), [""; 0]);
        if stopping {
            stop.cancel();
        }
        drop(writer);
        assert!(judges.stop(Instant::now() + FRAME).await);
        assert_eq!(log.matching(&["has ended"]).len(), usize::from(!stopping));
    }
}

#[tokio::test(start_paused = true)]
async fn a_judge_that_overruns_the_stop_is_aborted_and_reported() {
    let service = Service::fake(true);
    let probe = service.tasks[0].1.abort_handle();
    assert!(!service.stop(Instant::now() + Duration::from_secs(5)).await);
    tokio::task::yield_now().await;
    assert!(probe.is_finished());
}

/// The task that is aborted takes the judge with it.
#[tokio::test(start_paused = true)]
async fn an_aborted_judge_does_no_more_work() {
    let (held, mut gone) = mpsc::channel::<()>(1);
    let work = async move {
        let _held = held;
        std::future::pending().await
    };
    let task = tokio::spawn(watched(cam("cam-a"), work, CancelToken::new()));
    tokio::time::sleep(FRAME).await;
    let service = Service {
        tasks: vec![(cam("cam-a"), task)],
        ..Service::default()
    };
    assert!(!service.stop(Instant::now() + FRAME).await);
    assert_eq!(gone.recv().await, None);
}
