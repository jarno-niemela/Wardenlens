//! Attacks on round 2 of #858: the last video before a loss, which is still inside the decoder when the judge says
//! that the evidence is complete.

use super::*;

/// The decoder still holds up to 1.8 s. Its session then ends so that this video never comes out (a crash, a kill, an
/// exit with an error): the supervisor says that video went unseen. The camera does not come back.
#[tokio::test(start_paused = true)]
async fn video_that_dies_with_the_decoder_after_the_loss_shows_the_event() {
    let mut desk = Desk::decoding().await;
    tokio::time::sleep(ms(10_000)).await;
    assert_eq!(desk.words(), [COMPLETE]);
    // `Meter::ended` with any cause but the end of the video.
    desk.decoder(|video| video.unseen_after = Some(video.frames));
    tokio::time::sleep(ms(60_000)).await;
    assert_eq!(desk.words(), [SHOWN]);
}

/// The last video before the loss is damaged, less of it than the normal delay. The decoder gives copies for it when
/// its input ends, and the analysis makes warm-ups of them. This is not the warm-up of a camera that is back: it is
/// video that arrived and that nobody saw.
#[tokio::test(start_paused = true)]
async fn damaged_last_frames_of_the_decoder_show_the_event() {
    let mut desk = Desk::decoding().await;
    let at = desk.now();
    tokio::time::sleep(ms(10_000)).await;
    assert_eq!(desk.words(), [COMPLETE]);
    for n in 1..=5 {
        desk.decoder(|video| video.frames += 1);
        let (at, report) = (
            MonoMs::from_millis(at.as_millis() + n * 200),
            desk.film.report(None),
        );
        desk.writer.push(Arrived { at, report });
    }
    tokio::time::sleep(ms(60_000)).await;
    assert_eq!(desk.words(), [SHOWN]);
}

/// The control: a warm-up of new video right after the loss is what the ADR accepts.
#[tokio::test(start_paused = true)]
async fn a_warm_up_of_new_video_is_still_no_doubt() {
    let mut desk = Desk::decoding().await;
    tokio::time::sleep(ms(10_000)).await;
    assert_eq!(desk.words(), [COMPLETE]);
    for _ in 0..5 {
        desk.show(None).await;
        tokio::time::sleep(FRAME).await;
    }
    assert_eq!(desk.words(), []);
}
