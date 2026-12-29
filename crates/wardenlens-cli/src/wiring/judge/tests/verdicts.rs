//! What becomes of an event when everything works.

use super::*;

/// After 25 hours with the plant its next motion is told and stored as a false alarm, with the reason.
#[tokio::test(start_paused = true)]
async fn repeated_motion_in_one_place_is_filtered_on_the_socket_and_in_the_store() {
    let log = ThreadLog::start();
    let mut world = World::new().await;
    world.starts();
    world.play(&plant(10)).await;
    assert_eq!(
        world.told().await,
        [
            told("opened", 1, "pending", true),
            told("updated", 1, USUAL, true)
        ]
    );
    world.stops();
    world.play(&quiet(30)).await;
    assert_eq!(world.told().await, [told("closed", 1, USUAL, false)]);
    let row = world.stored(1).await;
    assert_eq!(
        row.verdict().filter_reason().unwrap().as_str(),
        "usual_motion"
    );
    assert!(!row.is_open());
    let lines = log.matching(&["INFO", "motion event judged"]);
    assert_eq!(lines.len(), 1, "once: {lines:?}");
    for part in [
        "camera=cam-a ",
        "event=1 ",
        "verdict=\"filtered\"",
        "reason=\"usual_motion\"",
        "mask=\"active\"",
        "analysis=\"analysing\"",
    ] {
        assert!(lines[0].contains(part), "{part}: {}", lines[0]);
    }
    // A stop in the first 30 s after the close would show it again.
    world.play(&quiet(160)).await;
    world.stop().await;
    let counts = log.matching(&["camera=cam-a ", "by verdict", "usual_motion=1 "]);
    assert_eq!(counts.len(), 1, "{}", log.text());
    assert!(counts[0].contains("real=0 unjudged=0 "));
}

/// The same motion with a judge that has learned nothing.
#[tokio::test(start_paused = true)]
async fn nothing_is_filtered_before_the_place_is_learned() {
    let log = ThreadLog::start();
    let empty = MotionMask::new();
    let mut world = World::with(&[("cam-a", empty)], EnginePolicy::default()).await;
    world.play(&quiet(20)).await;
    world.starts();
    world.play(&plant(10)).await;
    let expected = [
        told("opened", 1, "pending", true),
        // One frame is a doubt, and the third one a proof.
        told("updated", 1, "none", true),
        told("updated", 1, "real", true),
    ];
    assert_eq!(world.told().await, expected);
    let line = log.matching(&[
        "motion event judged",
        "\"moved_outside\"",
        "mask=\"learning\"",
    ]);
    assert_eq!(line.len(), 1, "{}", log.text());
}

/// Somebody comes into the picture while the plant moves: the same event becomes real, and stays so.
#[tokio::test(start_paused = true)]
async fn motion_from_outside_turns_the_filtered_event_real_on_the_socket() {
    let mut world = World::new().await;
    world.starts();
    world.play(&plant(10)).await;
    assert_eq!(
        world.told().await.last(),
        Some(&told("updated", 1, USUAL, true))
    );
    world.play(&plant_and_person(4)).await;
    let now = world.told().await;
    assert_eq!(
        now.last(),
        Some(&told("updated", 1, "real", true)),
        "{now:?}"
    );
    world.play(&plant(10)).await;
    world.stops();
    world.play(&quiet(30)).await;
    assert_eq!(world.told().await, [told("closed", 1, "real", false)]);
    assert_eq!(world.stored(1).await.verdict().as_str(), "real");
}

/// The first thing to hold before a verdict is ever sent (#815): the last frames of an event are judged after its close.
/// What they say changes the verdict and nothing else, on the socket, for a new client and in the store.
#[tokio::test(start_paused = true)]
async fn a_late_verdict_leaves_a_closed_event_closed() {
    let mut world = World::new().await;
    world.starts();
    world.play(&plant(2)).await;
    world.stops();
    world.play(&plant(20)).await;
    // The hold ends 5 s after the stop. The person comes after that.
    while world.told().await.last().is_none_or(|t| t.0 != "closed") {
        world.play(&plant(1)).await;
    }
    let end = world.stored(1).await.ended_at();
    world.play(&plant_and_person(2)).await;
    let late = world.told().await;
    assert_eq!(late.len(), 1, "{late:?}");
    assert_eq!((late[0].0.as_str(), late[0].3), ("updated", false));
    assert_ne!(late[0].2, USUAL);
    assert_eq!(world.open_for_a_new_client().await, 0);
    let row = world.stored(1).await;
    assert!(!row.is_open() && row.ended_at() == end);
    assert_eq!(row.verdict().as_str(), late[0].2);
}

/// Each camera has its own mask, judge and events.
#[tokio::test(start_paused = true)]
async fn two_cameras_are_judged_apart() {
    let cameras = [
        ("cam-a", learned()),
        ("cam-b", learned()),
        ("cam-c", MotionMask::new()),
    ];
    let mut world = World::with(&cameras, EnginePolicy::default()).await;
    let shots = |k: usize| {
        [
            plant(60)[k].clone(),
            plant_and_person(60)[k].clone(),
            plant(60)[k].clone(),
        ]
    };
    for k in 0..40 {
        if k == 20 {
            for camera in ["cam-a", "cam-b", "cam-c"] {
                world.signal(camera, EventKind::Motion, SignalState::Active);
            }
        }
        for (camera, shot) in shots(k).iter().enumerate() {
            world.show(
                camera,
                Some(if k < 20 { const { &Vec::new() } } else { shot }),
            );
        }
        world.nothing(200).await;
    }
    let mut last = std::collections::BTreeMap::new();
    for m in world.messages().await {
        last.insert(
            m["event"]["camera"].as_str().unwrap().to_owned(),
            m["event"]["verdict"].as_str().unwrap().to_owned(),
        );
    }
    let last: Vec<_> = last.iter().map(|(c, v)| (c.as_str(), v.as_str())).collect();
    assert_eq!(
        last,
        [("cam-a", "filtered"), ("cam-b", "real"), ("cam-c", "real")]
    );
}

/// Only motion is judged, whatever moves.
#[tokio::test(start_paused = true)]
async fn every_other_kind_is_never_filtered() {
    let log = ThreadLog::start();
    let mut world = World::new().await;
    let others = EventKind::ALL
        .into_iter()
        .filter(|kind| *kind != EventKind::Motion);
    for kind in others.clone() {
        world.signal("cam-a", kind, SignalState::Active);
    }
    world.play(&plant(60)).await;
    for kind in others {
        world.signal("cam-a", kind, SignalState::Inactive);
    }
    world.play(&plant(40)).await;
    let all = world.told().await;
    assert_eq!(all.len(), 14, "7 kinds, opened and closed: {all:?}");
    assert!(all.iter().all(|t| t.2 == "none"), "{all:?}");
    assert_eq!(log.matching(&["motion event judged"]), [""; 0]);
}

/// The plant never rests. At its maximum the filtered event ends, and the engine opens the next one by itself, without a
/// word of the camera. That one is judged for itself.
#[tokio::test(start_paused = true)]
async fn the_event_that_follows_a_filtered_one_is_judged_afresh() {
    let mut world = World::with(&[("cam-a", learned())], a_minute()).await;
    world.play(&quiet(20)).await;
    world.starts();
    world.play(&plant(290)).await;
    assert_eq!(world.told().await.len(), 2);
    world.play(&plant(20)).await;
    let next = [
        told("closed", 1, USUAL, false),
        told("opened", 2, "pending", true),
        told("updated", 2, USUAL, true),
    ];
    assert_eq!(world.told().await, next);
    world.play(&plant_and_person(4)).await;
    assert_eq!(
        world.told().await.last(),
        Some(&told("updated", 2, "real", true))
    );
    assert_eq!(world.stored(1).await.verdict().as_str(), "filtered");
}

/// The camera reports so often that the 11th event has to wait for its turn. It opens and closes in one step then, long
/// after its cause. Somebody who was there at its start is not overlooked, although only the plant moves when it opens.
#[tokio::test(start_paused = true)]
async fn an_event_that_had_to_wait_is_judged_from_its_first_activity() {
    let policy = EnginePolicy::new(DurationMs::from_secs(0), DurationMs::from_secs(60)).unwrap();
    for with_person in [false, true] {
        let mut world = World::with(&[("cam-a", learned())], policy).await;
        world.play(&quiet(20)).await;
        for _ in 0..10 {
            world.signal("cam-a", EventKind::Motion, SignalState::Pulse);
            world.play(&plant(2)).await;
        }
        world.play(&plant(20)).await;
        world.told().await;
        world.signal("cam-a", EventKind::Motion, SignalState::Pulse);
        let then = if with_person {
            plant_and_person(5)
        } else {
            plant(5)
        };
        world.play(&then).await;
        assert_eq!(world.told().await, []);
        world.play(&plant(40)).await;
        let all = world.told().await;
        assert_eq!(all[0], told("opened", 11, "pending", true), "{all:?}");
        let last = all.last().unwrap();
        assert_eq!((last.1, last.3), (11, false));
        assert_eq!(last.2 == USUAL, !with_person, "{all:?}");
    }
}
