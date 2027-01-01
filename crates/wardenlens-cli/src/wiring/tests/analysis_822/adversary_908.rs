//! Adversary round 1 for #908: paused time that stands still, and the limits of the tests that use it, to the millisecond.

use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Waits for a child that works for `text` seconds of the host. Nothing of tokio can run meanwhile.
async fn a_child_works(text: &'static str) {
    let (done, ended) = tokio::sync::oneshot::channel();
    // A thread that tokio does not know of, as with a child whose pipe is read.
    std::thread::spawn(move || {
        let status = Command::new("/bin/sleep").arg(text).status();
        let _ = done.send(status.unwrap().success());
    });
    assert!(ended.await.unwrap());
}

/// The whole of #908 for these tests: no time passes while a child works, and one of two holders is enough. Without a
/// holder the time goes on with the next timer, however long that is.
#[test]
fn paused_time_stands_still_while_a_child_works_and_goes_on_afterwards() {
    guarded(true, || async {
        let begin = Instant::now();
        let timer = tokio::spawn(tokio::time::sleep(secs(3600)));
        let (first, second) = (StandStill::new(), StandStill::new());
        a_child_works("0.3").await;
        assert_eq!(begin.elapsed(), Duration::ZERO);
        drop(first);
        a_child_works("0.3").await;
        assert_eq!(begin.elapsed(), Duration::ZERO);
        assert!(!timer.is_finished());
        tokio::time::advance(ms(250)).await;
        assert_eq!(begin.elapsed(), ms(250));
        drop(second);
        timer.await.unwrap();
        assert!(begin.elapsed() >= secs(3600));
    });
}

/// The minute of a warm-up that does not end is a minute: not a millisecond less.
#[test]
fn a_long_warm_up_is_logged_at_a_minute_and_not_a_millisecond_before() {
    guarded(true, || async {
        let _still = StandStill::new();
        let log = ThreadLog::start();
        let body = LOCKSTEP.replace("then head", "then echo damaged >&2; head");
        let decoder = FakeDecoder::new(&body);
        let mut camera = Lockstep::new(&decoder);
        let lines = || log.matching(&["WARN", "\"warming_up\"", "damage in the video"]);
        assert_eq!(camera.second().await, [false; 5]);
        for _ in 0..11 {
            tokio::time::advance(secs(5)).await;
            assert_eq!(camera.second().await, [false; 5]);
        }
        tokio::time::advance(ms(4999)).await;
        assert_eq!(camera.second().await, [false; 5]);
        assert_eq!(lines().len(), 0, "{}", log.text());
        tokio::time::advance(ms(1)).await;
        assert_eq!(camera.second().await, [false; 5]);
        assert_eq!(lines().len(), 1, "{}", log.text());
        camera.bench.stop().await;
    });
}
