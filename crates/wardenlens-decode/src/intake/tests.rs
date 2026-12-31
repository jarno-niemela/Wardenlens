//! Every limit from both sides, with set times.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code on set times; an overflow is a failing test"
)]

use super::*;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The length of a fragment.
const LENGTH: Duration = ms(200);

struct Bench {
    meter: Meter,
    told: watch::Receiver<Intake>,
    now: Instant,
    /// What the decoder normally holds.
    normal: u64,
}

impl Bench {
    /// Ten frames came out, and a fragment was written just now.
    fn new(normal: u64) -> Self {
        let (sender, told) = watch::channel(Intake::default());
        let mut bench = Self {
            meter: Meter::new(sender),
            told,
            now: Instant::now(),
            normal,
        };
        bench.fragment(0, 0);
        for _ in 0..10 {
            bench.frame(0);
        }
        bench
    }

    const fn held(&self, now: u64) -> Held {
        Held {
            now: ms(now),
            normal: ms(self.normal),
        }
    }

    /// A fragment after a wait of so long, with which the decoder holds so much.
    fn fragment(&mut self, wait: u64, holds: u64) {
        self.write(wait, 0, holds);
    }

    fn write(&mut self, wait: u64, takes: u64, holds: u64) {
        self.now += ms(wait);
        self.meter.write_started(self.held(holds), LENGTH, self.now);
        self.now += ms(takes);
        self.meter.write_done(self.held(holds), self.now);
    }

    fn frame(&mut self, holds: u64) {
        self.lost_frame(holds, false);
    }

    fn lost_frame(&mut self, holds: u64, is_lost: bool) {
        self.meter.frame_read(self.held(holds), is_lost, self.now);
        self.meter.frame_queued();
    }

    fn intake(&self) -> Intake {
        *self.told.borrow()
    }

    fn unseen(&self) -> Option<u64> {
        self.intake().unseen_after
    }
}

#[test]
fn the_decoder_counts_as_empty_up_to_its_normal_delay() {
    for normal in [0, 600, 1800] {
        let mut bench = Bench::new(normal);
        bench.fragment(100, normal);
        assert!(!bench.intake().holds, "{normal}");
        bench.fragment(100, normal + 1);
        assert!(bench.intake().holds, "{normal}");
        bench.frame(normal);
        assert!(!bench.intake().holds, "{normal}");
        assert_eq!(bench.unseen(), None);
    }
}

/// However little it is: the pipe is full, so the child takes nothing.
#[test]
fn a_write_under_way_is_held() {
    let mut bench = Bench::new(600);
    bench.meter.write_started(bench.held(0), LENGTH, bench.now);
    assert!(bench.intake().holds);
    bench.frame(0);
    assert!(bench.intake().holds, "a frame does not end the write");
    bench.meter.write_done(bench.held(0), bench.now);
    assert!(!bench.intake().holds);
}

#[test]
fn video_without_a_frame_goes_unseen_after_the_normal_delay_and_one_frame() {
    for (normal, last, want) in [(600, 200, None), (600, 201, Some(10)), (0, 1, Some(10))] {
        let mut bench = Bench::new(normal);
        for _ in 0..normal / 200 {
            bench.fragment(200, 0);
        }
        if normal == 0 {
            bench.fragment(200, 0);
        }
        assert_eq!(bench.unseen(), None);
        bench.fragment(last, 0);
        assert_eq!(bench.unseen(), want, "{normal} {last}");
        // The next frame does not take it back, and starts the count again.
        bench.frame(0);
        assert_eq!((bench.unseen(), bench.intake().frames), (want, 11));
        bench.fragment(200, 0);
        assert_eq!(bench.unseen(), want);
    }
}

/// A slow write counts, whether it ends, a frame comes first or the session does.
#[test]
fn the_time_of_a_write_counts() {
    for takes in [800, 801] {
        let want = (takes == 801).then_some(10);
        let mut bench = Bench::new(600);
        bench.write(0, takes, 0);
        assert_eq!(bench.unseen(), want);

        let mut bench = Bench::new(600);
        bench.meter.write_started(bench.held(0), LENGTH, bench.now);
        bench.now += ms(takes);
        bench.frame(0);
        assert_eq!((bench.unseen(), bench.intake().frames), (want, 11));
        // What was counted once is not counted again.
        bench.now += ms(800);
        bench.meter.write_done(bench.held(0), bench.now);
        assert_eq!(bench.unseen(), want);
    }
}

#[test]
fn a_silence_is_no_video() {
    for (wait, want) in [(1000, Some(10)), (1001, None), (60_000, None)] {
        let mut bench = Bench::new(600);
        bench.fragment(wait, 0);
        assert_eq!(bench.unseen(), want, "{wait}");
        assert_eq!(bench.intake().newest, Some(bench.now));
    }
}

#[test]
fn only_the_end_of_the_video_leaves_nothing_unseen() {
    let end = |reason| Some(DecodeEnd::InputEnded(reason));
    for (cause, is_empty, want) in [
        (end(LiveEndReason::SourceLost), true, None),
        (end(LiveEndReason::SourceLost), false, Some(10)),
        (Some(DecodeEnd::SilentVideo), true, None),
        (Some(DecodeEnd::SilentVideo), false, Some(10)),
        (end(LiveEndReason::Restarted), true, Some(10)),
        (end(LiveEndReason::Lagged), true, Some(10)),
        (end(LiveEndReason::Auth), true, Some(10)),
        (end(LiveEndReason::Shutdown), true, Some(10)),
        (Some(DecodeEnd::Stalled), true, Some(10)),
        (Some(DecodeEnd::Exited(1)), true, Some(10)),
        (None, true, Some(10)),
    ] {
        let mut bench = Bench::new(600);
        bench.fragment(0, 601);
        bench.meter.ended(is_empty, cause.as_ref());
        assert_eq!(bench.unseen(), want, "{cause:?} {is_empty}");
        assert!(!bench.intake().holds, "the next session starts empty");
    }
}

/// The frames of the camera are counted over all its sessions.
#[test]
fn a_new_session_goes_on_with_the_count() {
    let bench = Bench::new(600);
    let mut next = Meter::new(bench.meter.intake.clone());
    next.write_started(bench.held(0), LENGTH, bench.now);
    next.write_done(bench.held(0), bench.now);
    next.frame_read(bench.held(0), false, bench.now);
    assert_eq!((bench.intake().frames, bench.unseen()), (11, None));
}

/// Five pictures at a time. In a pause over 1 s the decoder could have shown all that came before it.
#[test]
fn bursts_count_by_the_length_of_their_video() {
    for pause in [1000, 1001, 1200, 60_000] {
        for (bursts, want) in [(1, None), (2, Some(10))] {
            let mut bench = Bench::new(900);
            for _ in 0..bursts {
                (0..5).for_each(|_| bench.fragment(0, 0));
                // The first picture of the next burst is not in the count yet.
                bench.now += ms(pause);
            }
            bench.fragment(0, 0);
            assert_eq!(bench.unseen(), want, "{pause} {bursts}");
        }
    }
}

/// A pause does not make less of the time that was counted before it.
#[test]
fn a_slow_write_before_a_pause_still_counts() {
    for (last, want) in [(100, None), (101, Some(10))] {
        let mut bench = Bench::new(600);
        bench.write(0, 700, 0);
        bench.fragment(1001, 0);
        assert_eq!(bench.unseen(), None);
        bench.fragment(last, 0);
        assert_eq!(bench.unseen(), want, "{last}");
    }
}

#[test]
fn a_lost_frame_went_unseen_itself_and_the_next_one_did_not() {
    let mut bench = Bench::new(600);
    bench.lost_frame(0, true);
    assert_eq!((bench.unseen(), bench.intake().frames), (Some(10), 11));
    bench.frame(0);
    assert_eq!((bench.unseen(), bench.intake().frames), (Some(10), 12));
}

#[test]
fn a_frame_that_still_waits_at_the_end_is_not_counted() {
    let end = DecodeEnd::InputEnded(LiveEndReason::SourceLost);
    let mut bench = Bench::new(600);
    bench.meter.frame_read(bench.held(0), false, bench.now);
    assert_eq!((bench.unseen(), bench.intake().frames), (None, 11));
    bench.meter.ended(true, Some(&end));
    assert_eq!((bench.unseen(), bench.intake().frames), (Some(10), 10));
}
