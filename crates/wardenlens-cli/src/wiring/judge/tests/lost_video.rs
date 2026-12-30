//! Lost video (ADR 0019 section 4): an event that only the analysis reported stays filtered, if the judge has seen
//! everything there was. In every other case it is shown, as before.

use wardenlens_core::events::{EventSources, OpenTimes, Verdict};

use super::*;

mod adversary_858_r2;

const OURS: EventSource = EventSource::Analysis;

impl World {
    /// The sources report motion.
    pub(in crate::wiring) fn moves(&self, sources: &[EventSource]) {
        for source in sources {
            self.signal_of(*source, "cam-a", EventKind::Motion, SignalState::Active);
        }
    }

    /// The analysis has no video any more. Its rules say so 2 s after the last frame.
    fn loses(&self) {
        let (camera, source, at) = (cam("cam-a"), OURS, self.arrival());
        self.signals
            .send(SourceItem::Lost { camera, source, at })
            .unwrap();
    }

    /// The last verdict on event `id` that the socket told; the store has the same.
    pub(in crate::wiring) async fn verdict(&mut self, id: u64) -> String {
        let told = self.told().await;
        let last = told.into_iter().rfind(|t| t.1 == id).unwrap();
        let stored = self.stored(id).await.verdict();
        assert_eq!(stored.as_str(), last.2.split(' ').next().unwrap());
        last.2
    }
}

/// An event of `sources`, filtered, with 20 frames since its start.
async fn filtered(sources: &[EventSource]) -> World {
    let mut world = World::new().await;
    world.moves(sources);
    world.play(&plant(20)).await;
    world
}

#[tokio::test(start_paused = true)]
async fn an_event_of_the_analysis_stays_filtered_when_video_is_lost() {
    for (sources, expected) in [
        (&[OURS][..], USUAL),
        (&[EventSource::Onvif], "none"),
        (&[EventSource::Onvif, OURS], "none"),
        (&[OURS, EventSource::Onvif], "none"),
    ] {
        // It ends 2 s after the last frame, or has to wait for that (ADR 0019 section 3), or does not end.
        for lost_after in [2_000, 60_000, 0] {
            let mut world = filtered(sources).await;
            if lost_after > 0 {
                world.nothing(lost_after - 200).await;
                world.loses();
            }
            world.nothing(70_000 - lost_after).await;
            assert_eq!(world.verdict(1).await, expected, "{sources:?} {lost_after}");
        }
    }
    let world = filtered(&[OURS]).await;
    assert_eq!(world.stored(1).await.sources(), EventSources::of(OURS));
}

/// Whatever the judge has not seen, or not understood, shows the event.
#[tokio::test(start_paused = true)]
async fn an_event_of_the_analysis_is_shown_when_the_evidence_is_not_complete() {
    let bird = |mut shots: Vec<Shot>| {
        shots[0].push((area(20, 4, 1, 1), 2));
        shots
    };
    for what in [
        "analysis hangs",
        "lost reports",
        "bird",
        "judge ends",
        "short",
        "nothing",
    ] {
        let mut world = World::new().await;
        world.moves(&[OURS]);
        world
            .play(&plant(if what == "short" { 8 } else { 20 }))
            .await;
        match what {
            "analysis hangs" => world.cameras[0].reports.as_ref().unwrap().expect(),
            "lost reports" => {
                for shot in plant(51) {
                    world.show(0, Some(&shot));
                }
            }
            "bird" => world.play(&bird(plant(10))).await,
            "judge ends" => world.judges.0[0].1.abort(),
            _ => {}
        }
        world.nothing(1_800).await;
        world.loses();
        world.nothing(10_000).await;
        let expected = if what == "nothing" { USUAL } else { "none" };
        assert_eq!(world.verdict(1).await, expected, "{what}");
    }
}

/// The camera is away for a while, and the event had to wait for its end.
#[tokio::test(start_paused = true)]
async fn a_camera_that_comes_back_does_not_show_the_event_but_a_person_does() {
    for away in [2_000, 10_000] {
        for person in [false, true] {
            let mut world = filtered(&[OURS]).await;
            world.nothing(away).await;
            for _ in 0..25 {
                world.show(0, None);
                world.nothing(200).await;
            }
            let shots = if person {
                plant_and_person(30)
            } else {
                plant(30)
            };
            world.play(&shots).await;
            let expected = if person { "real" } else { USUAL };
            assert_eq!(world.verdict(1).await, expected, "{away} {person}");
            // The lease runs again, and the judge has seen 30 new frames: it can lose the video once more.
            world.nothing(20_000).await;
            assert_eq!(
                world.stored(1).await.verdict().as_str(),
                expected.split(' ').next().unwrap()
            );
        }
    }
}

/// A camera reports the event as well, after the video is lost.
#[tokio::test(start_paused = true)]
async fn a_camera_that_joins_after_lost_video_shows_the_event() {
    for after in [1_600, 4_000, 20_000] {
        let mut world = filtered(&[OURS]).await;
        world.nothing(after).await;
        world.moves(&[EventSource::Onvif]);
        world.nothing(6_000).await;
        assert_eq!(world.verdict(1).await, "none", "{after}");
    }
}

// ---- the judge by itself ----

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What the judge of one camera tells the engine, with the time of each message.
struct Desk {
    writer: Writer,
    film: Film,
    inbox: mpsc::Receiver<FromJudge>,
    notices: mpsc::Sender<Notice>,
    zero: Instant,
    /// The video of a decoder that the test plays; `None`: as in `Writer::new`.
    video: Option<watch::Sender<Intake>>,
    _state: watch::Sender<State>,
    _judges: Service,
}

impl Desk {
    /// Event 7 of the analysis is filtered, after 40 frames of which the last 20 are its own.
    async fn new() -> Self {
        Self::with(Writer::new(), None, OURS).await
    }

    /// The same with a decoder that the test plays.
    async fn decoding() -> Self {
        Self::decoding_for(OURS).await
    }

    /// The same for an event of this source.
    async fn decoding_for(source: EventSource) -> Self {
        let (sender, video) = watch::channel(Intake::default());
        Self::with(Writer::new_of(video), Some(sender), source).await
    }

    async fn with(
        (writer, reports): (Writer, Reports),
        video: Option<watch::Sender<Intake>>,
        source: EventSource,
    ) -> Self {
        let (engine, mut inbox) = mpsc::channel(256);
        let (state, seen) = watch::channel(State::Analysing);
        let input = Input {
            camera: cam("cam-a"),
            view: View {
                state: seen,
                reports,
            },
            mask: learned(),
            home: None,
        };
        let judges = start([input], &engine, &CancelToken::new());
        let Some(FromJudge::Join { notices, .. }) = inbox.recv().await else {
            panic!("it joins first");
        };
        let mut desk = Self {
            writer,
            film: Film::default(),
            inbox,
            notices,
            zero: Instant::now(),
            video,
            _state: state,
            _judges: judges,
        };
        desk.play(&quiet(20)).await;
        let at = desk.now();
        let times = OpenTimes {
            started: at,
            opened: at,
        };
        let (id, sources) = (EventId::new(7).unwrap(), EventSources::of(source));
        let opened = Notice::Opened { id, times, sources };
        desk.notices.try_send(opened).unwrap();
        desk.play(&plant(20)).await;
        let last = desk.told().pop();
        assert!(matches!(last, Some(FromJudge::Analysed { .. })));
        desk
    }

    fn now(&self) -> MonoMs {
        MonoMs::from_millis(u64::try_from(self.zero.elapsed().as_millis()).unwrap())
    }

    /// Ends right after the last frame was read.
    async fn play(&mut self, shots: &[Shot]) {
        for shot in shots {
            tokio::time::sleep(FRAME).await;
            self.show(Some(shot)).await;
        }
    }

    async fn show(&mut self, shot: Option<&Shot>) {
        if self.video.is_some() {
            self.decoder(|video| {
                video.newest = Some(Instant::now());
                video.frames += 1;
            });
        }
        let (at, report) = (self.now(), self.film.report(shot));
        self.writer.push(Arrived { at, report });
        tokio::time::sleep(Duration::ZERO).await;
    }

    fn decoder(&self, change: impl FnOnce(&mut Intake)) {
        self.video.as_ref().unwrap().send_modify(change);
    }

    /// The verdicts it gives, and whether the evidence is complete.
    fn words(&mut self) -> Vec<(&'static str, bool)> {
        let told = self.told().into_iter();
        let words = told.filter_map(|message| match message {
            FromJudge::Judged {
                verdict,
                is_complete,
                ..
            } => Some((verdict.as_str(), is_complete)),
            _ => None,
        });
        words.collect()
    }

    /// What the judge says.
    fn told(&mut self) -> Vec<FromJudge> {
        let mut told = self.heard();
        told.retain(|message| !matches!(message, FromJudge::VideoArrives { .. }));
        told
    }

    /// The same, and what is said beside it.
    fn heard(&mut self) -> Vec<FromJudge> {
        std::iter::from_fn(|| self.inbox.try_recv().ok()).collect()
    }

    /// How often it has said since the last call that the evidence of event 7 is complete. It says nothing else.
    fn complete(&mut self) -> usize {
        let told = self.told();
        for message in &told {
            let FromJudge::Judged {
                id,
                verdict,
                is_complete,
                ..
            } = message
            else {
                panic!("{message:?}");
            };
            assert!(*is_complete && id.get() == 7);
            assert!(matches!(verdict, Verdict::Filtered(_)));
        }
        told.len()
    }
}

/// 1.5 s after the last report: before the rules of the analysis end the event, at 2 s.
#[tokio::test(start_paused = true)]
async fn the_judge_says_once_that_the_evidence_is_complete_when_no_report_comes() {
    let mut desk = Desk::new().await;
    // Paused time has steps of 1 ms, and each frame was read within one.
    tokio::time::sleep(ms(1_490)).await;
    assert_eq!(desk.complete(), 0);
    tokio::time::sleep(ms(20)).await;
    assert_eq!(desk.complete(), 1);
    tokio::time::sleep(ms(60_000)).await;
    assert_eq!(desk.complete(), 0, "once");
    // After a warm-up that breaks off again it says it once more: the engine may not have heard it in time.
    desk.show(None).await;
    tokio::time::sleep(ms(1_510)).await;
    assert_eq!(desk.complete(), 1);
}

/// Something that happens to an event does not put the end of the silence off.
#[tokio::test(start_paused = true)]
async fn only_a_report_ends_the_silence() {
    let mut desk = Desk::new().await;
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    let (id, at) = (EventId::new(9).unwrap(), desk.now());
    desk.notices.try_send(Notice::Closed { id, at }).unwrap();
    tokio::time::sleep(Duration::from_millis(510)).await;
    assert_eq!(desk.complete(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_judge_says_nothing_while_a_frame_has_no_report() {
    let mut desk = Desk::new().await;
    desk.writer.expect();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(desk.complete(), 0);
}

/// Otherwise the engine would go on with evidence that is no longer complete.
#[tokio::test(start_paused = true)]
async fn the_first_valid_frame_after_lost_video_renews_the_lease_however_soon_it_arrived() {
    // The last frame renewed it or one of the 3 before; one that is only read late follows it by 200 ms.
    for more in 0..4 {
        let mut desk = Desk::new().await;
        desk.play(&plant(more)).await;
        tokio::time::sleep(Duration::from_millis(1)).await;
        desk.told();
        let at = MonoMs::from_millis(desk.now().as_millis() + 200);
        tokio::time::sleep(Duration::from_millis(1_600)).await;
        assert_eq!(desk.complete(), 1);
        let report = desk.film.report(Some(&plant(1)[0]));
        desk.writer.push(Arrived { at, report });
        tokio::time::sleep(FRAME).await;
        let told = desk.told();
        assert!(
            matches!(told[..], [FromJudge::Analysed { frame, .. }] if frame == at),
            "{more}: {told:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_line_of_a_judgement_says_whether_the_evidence_is_complete() {
    let log = ThreadLog::start();
    let mut world = filtered(&[OURS]).await;
    world.nothing(1_600).await;
    let line = |text| log.matching(&["motion event judged", "verdict=\"filtered\"", text]);
    assert_eq!(line("complete=true").len(), 1, "{}", log.text());
    assert_eq!(line("complete=false").len(), 1);
    assert_eq!(world.told().await.len(), 2, "nothing new for a client");
}

// ---- the judge and the decoder ----

const COMPLETE: (&str, bool) = ("filtered", true);
const SHOWN: (&str, bool) = ("none", false);

/// Video that arrives, or arrived, and that nobody has seen. Each of these is a moment to walk through the picture.
#[tokio::test(start_paused = true)]
async fn the_judge_says_nothing_while_the_decoder_has_video_that_it_has_not_shown() {
    type Change = fn(&mut Intake);
    let cases: [(&str, Change, usize); 5] = [
        ("silent", |_| {}, 1),
        ("holds more than usual", |video| video.holds = true, 0),
        (
            "gave nothing for a while",
            |video| video.unseen_after = Some(video.frames),
            0,
        ),
        (
            "did so before the last frame",
            |video| video.unseen_after = Some(video.frames - 1),
            1,
        ),
        ("has a frame under way", |video| video.frames += 1, 0),
    ];
    for (name, change, expected) in cases {
        let mut desk = Desk::decoding().await;
        desk.decoder(change);
        tokio::time::sleep(ms(60_000)).await;
        assert_eq!(desk.complete(), expected, "{name}");
    }
}

/// 3 s of video that arrives on time and that the decoder cannot decode, and then the camera is silent.
#[tokio::test(start_paused = true)]
async fn video_that_cannot_be_decoded_is_no_lost_video() {
    let mut desk = Desk::decoding().await;
    for n in 0..15 {
        tokio::time::sleep(FRAME).await;
        desk.decoder(|video| {
            video.newest = Some(Instant::now());
            // As the decoder counts: 0.8 s with a normal delay of 0.6 s.
            video.holds = n >= 3;
            if n >= 4 {
                video.unseen_after = Some(video.frames);
            }
        });
    }
    tokio::time::sleep(ms(60_000)).await;
    assert_eq!(desk.complete(), 0);
}

/// A second without video, and 1.5 s without a report: whichever ends last.
#[tokio::test(start_paused = true)]
async fn the_judge_waits_until_no_video_has_come_for_a_second() {
    for (last, at) in [(400, 1_500), (700, 1_700), (1_400, 2_400)] {
        let mut desk = Desk::decoding().await;
        tokio::time::sleep(ms(last)).await;
        desk.decoder(|video| video.newest = Some(Instant::now()));
        tokio::time::sleep(ms(at - last - 10)).await;
        assert_eq!(desk.complete(), 0, "{last}");
        tokio::time::sleep(ms(20)).await;
        assert_eq!(desk.complete(), 1, "{last}");
    }
}

/// The camera is back, but the first of its video went unseen.
#[tokio::test(start_paused = true)]
async fn the_judge_takes_it_back_when_video_goes_unseen_after_the_loss() {
    for went_unseen in [false, true] {
        for breaks_off in [false, true] {
            let mut desk = Desk::decoding().await;
            tokio::time::sleep(ms(5_000)).await;
            assert_eq!(desk.words(), [COMPLETE]);
            if went_unseen {
                desk.decoder(|video| video.unseen_after = Some(video.frames));
            }
            desk.show(None).await;
            tokio::time::sleep(ms(1)).await;
            let expected = if went_unseen { vec![SHOWN] } else { vec![] };
            assert_eq!(desk.words(), expected, "at the first report");
            if breaks_off {
                tokio::time::sleep(ms(5_000)).await;
                let expected = if went_unseen { vec![] } else { vec![COMPLETE] };
                assert_eq!(desk.words(), expected);
            }
        }
    }
    // A warm-up came, and then the decoder gave no more frames.
    let mut desk = Desk::decoding().await;
    tokio::time::sleep(ms(5_000)).await;
    desk.show(None).await;
    // The judge has read it before video goes unseen.
    tokio::time::sleep(ms(1)).await;
    assert_eq!(desk.words(), [COMPLETE]);
    desk.decoder(|video| video.unseen_after = Some(video.frames));
    tokio::time::sleep(ms(5_000)).await;
    assert_eq!(desk.words(), [SHOWN]);
}

/// The decoder gives its last second when its input ends, which is long after the loss. That is no new video.
#[tokio::test(start_paused = true)]
async fn the_last_frames_of_the_decoder_are_judged_and_renew_no_lease() {
    let mut bird = plant(1).remove(0);
    bird.push((area(20, 4, 1, 1), 2));
    let usual = plant(1).remove(0);
    for (last, expected) in [(usual.clone(), COMPLETE), (bird, SHOWN)] {
        let mut desk = Desk::decoding().await;
        let at = desk.now();
        tokio::time::sleep(ms(10_000)).await;
        assert_eq!(desk.words(), [COMPLETE]);
        for n in 1..=3 {
            desk.decoder(|video| video.frames += 1);
            let (at, report) = (
                MonoMs::from_millis(at.as_millis() + n * 200),
                desk.film.report(Some(if n == 3 { &last } else { &usual })),
            );
            desk.writer.push(Arrived { at, report });
        }
        tokio::time::sleep(ms(1_400)).await;
        let told = desk.told();
        assert!(told.is_empty(), "no lease, and no word yet: {told:?}");
        tokio::time::sleep(ms(200)).await;
        assert_eq!(desk.words(), [expected]);
    }
}

/// The engine hears it from somebody else than the judge, who may hang.
#[tokio::test(start_paused = true)]
async fn the_engine_hears_that_video_arrives_after_a_second_of_silence() {
    for (wait, expected) in [(999, 0), (1_000, 1), (30_000, 1)] {
        let mut desk = Desk::decoding().await;
        tokio::time::sleep(ms(wait)).await;
        for _ in 0..3 {
            desk.decoder(|video| video.newest = Some(Instant::now()));
            tokio::time::sleep(FRAME).await;
        }
        let told = desk.heard();
        let heard = told.iter().filter(|message| {
            matches!(message, FromJudge::VideoArrives { camera } if *camera == cam("cam-a"))
        });
        assert_eq!(heard.count(), expected, "{wait}");
    }
}

/// A closed event is named for 30 s, though no frame says that time goes on.
#[tokio::test(start_paused = true)]
async fn a_closed_event_is_not_named_when_the_engine_has_forgotten_it() {
    for (away, expected) in [(20_000, 1), (32_000, 0)] {
        let mut desk = Desk::decoding().await;
        let (id, at) = (EventId::new(7).unwrap(), desk.now());
        desk.notices.try_send(Notice::Closed { id, at }).unwrap();
        desk.play(&plant(3)).await;
        desk.told();
        // The decoder is slow to say that nothing is left.
        for _ in 0..away / 500 {
            desk.decoder(|video| video.newest = Some(Instant::now()));
            tokio::time::sleep(ms(500)).await;
        }
        tokio::time::sleep(ms(1_500)).await;
        assert_eq!(desk.complete(), expected, "{away}");
    }
}

/// An event that has closed is judged to its end, but the engine can still show it for 30 s.
#[tokio::test(start_paused = true)]
async fn a_closed_event_is_shown_too_when_video_dies_with_the_decoder() {
    for (wait, expected) in [(10_000, vec![SHOWN]), (31_000, vec![])] {
        let mut desk = Desk::decoding().await;
        let (id, at) = (EventId::new(7).unwrap(), desk.now());
        desk.notices.try_send(Notice::Closed { id, at }).unwrap();
        desk.play(&plant(3)).await;
        tokio::time::sleep(ms(wait)).await;
        assert_eq!(desk.words(), [COMPLETE]);
        desk.decoder(|video| video.unseen_after = Some(video.frames));
        tokio::time::sleep(ms(1)).await;
        assert_eq!(desk.words(), expected, "{wait}");
    }
}

/// Before #858 the last frames of the decoder renewed the lease. They still do for an event of the camera, and
/// once the event is shown because video went unseen.
#[tokio::test(start_paused = true)]
async fn the_last_frames_of_the_decoder_renew_the_lease_for_a_camera_with_its_own_detection() {
    for (source, unseen, expected) in [
        (EventSource::Onvif, false, 1),
        (OURS, false, 0),
        (OURS, true, 1),
    ] {
        let mut desk = Desk::decoding_for(source).await;
        let at = desk.now().as_millis();
        tokio::time::sleep(ms(10_000)).await;
        if unseen {
            desk.decoder(|video| video.unseen_after = Some(video.frames));
            tokio::time::sleep(ms(1)).await;
        }
        desk.told();
        // A second of video: one of its frames is due.
        for n in 1..=4 {
            desk.decoder(|video| video.frames += 1);
            let report = desk.film.report(Some(&plant(1)[0]));
            let at = MonoMs::from_millis(at + n * 200);
            desk.writer.push(Arrived { at, report });
        }
        tokio::time::sleep(ms(1)).await;
        let told = desk.told();
        let leases = told
            .iter()
            .filter(|m| matches!(m, FromJudge::Analysed { .. }));
        assert_eq!(leases.count(), expected, "{source:?} {unseen}: {told:?}");
    }
}

/// The loss is over with the first valid frame. What the decoder misses later says nothing of a closed event from before it.
#[tokio::test(start_paused = true)]
async fn video_that_goes_unseen_after_the_return_is_no_doubt_about_the_loss() {
    for is_back in [false, true] {
        let mut desk = Desk::decoding().await;
        let (id, at) = (EventId::new(7).unwrap(), desk.now());
        desk.notices.try_send(Notice::Closed { id, at }).unwrap();
        desk.play(&plant(3)).await;
        tokio::time::sleep(ms(5_000)).await;
        assert_eq!(desk.words(), [COMPLETE]);
        if is_back {
            desk.play(&plant(1)).await;
            // The judge has read it before video goes unseen.
            tokio::time::sleep(ms(1)).await;
        }
        desk.decoder(|video| video.unseen_after = Some(video.frames));
        tokio::time::sleep(ms(1)).await;
        let expected = if is_back { vec![] } else { vec![SHOWN] };
        assert_eq!(desk.words(), expected, "{is_back}");
    }
}
