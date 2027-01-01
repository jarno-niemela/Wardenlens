//! Attacks on #858: what happens to complete evidence when the camera is back and nobody judges its frames, and
//! what a judge says over a long time of video that comes and goes.

use super::*;

const OURS: EventSource = EventSource::Analysis;

/// An event of the analysis alone, filtered with complete evidence, still open 2 s after the last frame: its end
/// waits, as the limit per hour demands (ADR 0019 section 3).
async fn complete() -> World {
    let mut world = World::new().await;
    world.signal_of(OURS, "cam-a", EventKind::Motion, SignalState::Active);
    world.play(&plant(20)).await;
    world.nothing(2_000).await;
    world
}

async fn verdict(world: &World) -> String {
    let event = world.stored(1).await;
    assert_eq!(event.end_reason(), None, "it is still open");
    event.verdict().as_str().to_owned()
}

/// "A judge that hangs or crashes while frames arrive leaves the event to become `none` as before" (ADR 0019 section
/// 4). The judge ends in the silence, the camera is back, and somebody walks through the picture.
#[tokio::test(start_paused = true)]
async fn a_judge_that_ends_after_lost_video_shows_the_event() {
    let mut world = complete().await;
    world.judges.tasks[0].1.abort();
    for _ in 0..25 {
        world.show(0, None);
        tokio::time::sleep(FRAME).await;
    }
    world.play(&plant_and_person(50)).await;
    assert_eq!(verdict(&world).await, "none");
}

/// The camera is back, and the analysis never finishes its first frame.
#[tokio::test(start_paused = true)]
async fn an_analysis_that_hangs_on_the_first_frame_after_lost_video_shows_the_event() {
    let mut world = complete().await;
    world.cameras[0].reports.as_ref().unwrap().expect();
    world.nothing(20_000).await;
    assert_eq!(verdict(&world).await, "none");
}

/// The same frame makes it fail: the analysis is off until the next start, and the judge ends with it.
#[tokio::test(start_paused = true)]
async fn an_analysis_that_fails_on_the_first_frame_after_lost_video_shows_the_event() {
    let mut world = complete().await;
    world.cameras[0].reports.as_ref().unwrap().expect();
    world.cameras[0].reports = None;
    world.nothing(20_000).await;
    assert_eq!(verdict(&world).await, "none");
}

/// The control: with a judge, the same person is seen.
#[tokio::test(start_paused = true)]
async fn a_person_after_lost_video_is_real_with_a_judge() {
    let mut world = complete().await;
    for _ in 0..25 {
        world.show(0, None);
        tokio::time::sleep(FRAME).await;
    }
    world.play(&plant_and_person(50)).await;
    assert_eq!(verdict(&world).await, "real");
}

/// Ten times lost and back in one open event. Only the plant: hidden all the time. Somebody after any of the
/// returns: shown.
#[tokio::test(start_paused = true)]
async fn an_event_through_many_losses_hides_the_plant_and_never_a_person() {
    for person in [None, Some(0), Some(4), Some(9)] {
        let mut world = complete().await;
        for round in 0..10_u64 {
            world.nothing(round * 1_700).await;
            for _ in 0..25 {
                world.show(0, None);
                tokio::time::sleep(FRAME).await;
            }
            if person == Some(round) {
                world.play(&plant_and_person(5)).await;
            }
            world.play(&plant(26)).await;
            world.nothing(2_000).await;
        }
        let expected = if person.is_some() { "real" } else { "filtered" };
        assert_eq!(verdict(&world).await, expected, "{person:?}");
    }
}

/// The ADR lets nobody see the 5 s of the warm-up. Here damage begins it anew again and again, so frames arrive for a
/// minute and none is judged.
#[tokio::test(start_paused = true)]
async fn a_warm_up_that_never_ends_after_lost_video_shows_the_event() {
    let mut world = complete().await;
    for _ in 0..300 {
        world.show(0, None);
        tokio::time::sleep(FRAME).await;
    }
    assert_eq!(verdict(&world).await, "none");
}
