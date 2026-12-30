//! #827: the learned mask over a restart of `serve`, from the index file and the listing of the cameras to the event
//! socket, with a fake decoder that draws what moves.

use std::num::NonZeroU16;

use tokio::sync::mpsc::UnboundedSender;
use wardenlens_core::camera::{ModelRef, RtspPath, StreamSet};
use wardenlens_index::{CameraRecord, Registration};

use super::super::super::events as event_service;
use super::super::super::judge::tests::{kept, learned};
use super::super::super::{Parts, analysis as service_of_analysis, storage_task};
use super::super::events_315::Slow;
use super::super::storage;
use super::*;
use crate::commands::camera::learn_again;
use crate::terminal::testing::Scripted as Typed;

/// 5 frames for each fragment: a still picture, or the plant once `moves` exists.
const DRAWS: &str = r#"while dd bs=65536 count=1 of="$dir/chunk.$$" 2>/dev/null && [ -s "$dir/chunk.$$" ]; do
  if grep -aq moof "$dir/chunk.$$"; then
    if [ -e "$dir/moves" ]; then cat "$dir/plant"; else cat "$dir/still"; fi
  fi
done"#;

/// 5 frames. The plant is that of the judge's tests: 3x3 cells of 10x10 pixels that swing by one cell.
fn video(moves: bool) -> Vec<u8> {
    let mut frames = Vec::new();
    for k in 0..5_usize {
        let left = 50 + 10 * (k / 2 % 2);
        for y in 0..240 {
            for x in 0..320 {
                let is_plant = moves && (left..left + 30).contains(&x) && (100..130).contains(&y);
                let ground = u8::try_from(60 + x / 4).unwrap();
                frames.push(if is_plant { 220 } else { ground });
            }
        }
        // Some colour, or it would be infrared.
        frames.extend(vec![160; 2 * 160 * 120]);
    }
    frames
}

fn registration(site: &Site) -> Registration {
    let index = Index::open(site.config.database_path()).unwrap();
    let id = CameraId::new("cam-ok").unwrap();
    let stored = index.get_camera(&id, &[]).unwrap().unwrap();
    stored.registration()
}

/// Waits on stopped time for what a child does. Short timers of the service run out meanwhile: at most 100 ms go by.
async fn wait<T>(what: impl Future<Output = T>) -> T {
    let mut what = std::pin::pin!(what);
    for tick in 0_u32.. {
        tokio::select! {
            biased;
            done = &mut what => return done,
            () = tokio::task::yield_now() => {}
        }
        if tick.is_multiple_of(20) && tick < 400 {
            tokio::time::advance(Duration::from_millis(5)).await;
        }
        std::thread::sleep(Duration::from_micros(250));
    }
    unreachable!()
}

/// One run of the service: the background is learned, then the plant moves. The verdict that the socket tells.
async fn first_verdict(site: &Site) -> String {
    let decoder = FakeDecoder::new(DRAWS);
    fs::write(decoder.path("still"), video(false)).unwrap();
    fs::write(decoder.path("plant"), video(true)).unwrap();
    let (main, rx) = mpsc::unbounded_channel();
    let (sub, sub_rx) = mpsc::unbounded_channel();
    let mut tuning = quick();
    tuning.analysis = decoder.tuning(Path::new("/bin/true"));
    let probe = views(&mut tuning);
    let input = CameraInput {
        registration: Some(registration(site)),
        camera: camera_with_sub("cam-ok"),
        source: Src::live(rx),
        sub: Some(Src::new(Script::Frames(Some(sub_rx))).0),
    };
    let (motion, source) = mpsc::unbounded_channel();
    let (wall, mono) = (Arc::new(AtomicI64::new(now_ms())), InstantClock::new());
    let events = events_of(mono, &wall, vec![("cam-ok", Scripted(source))]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = site.start_events(vec![input], events, tuning, listener, addr, StatvfsUsage);
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    ws.until("snapshot").await;
    let mut reader = probe.lock().unwrap()[0].1.reports.reader();
    let send = |n: u32, to: &UnboundedSender<Frame>| {
        to.send(frames(n, 1, base()).remove(0)).unwrap();
    };
    // Only this function moves the time from here on: paused time does not run by itself while a blocking task does.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = tokio::task::spawn_blocking(move || held.recv());
    tokio::time::pause();
    let verdict = {
        for to in [&main, &sub] {
            send(0, to);
        }
        // 5 s of warm-up, 3 s of a still picture, 2 s of the plant.
        for n in 1..=10 {
            if n == 9 {
                fs::write(decoder.path("moves"), "").unwrap();
                let at = wall.load(Ordering::SeqCst);
                motion.send(Ok(motion_starts("cam-ok", at, &mono))).unwrap();
                let opened = wait(ws.until("event")).await;
                assert_eq!(opened["event"]["verdict"], "pending");
            }
            for to in [&main, &sub] {
                send(n, to);
            }
            let next = Instant::now() + secs(1);
            for _ in 0..5 {
                assert!(matches!(wait(reader.next()).await, Some(Read::Report(_))));
            }
            tokio::time::advance(next - Instant::now()).await;
        }
        // `none` comes first when a frame is outside of the mask, and is not the last word.
        loop {
            let told = wait(ws.until("event")).await["event"]["verdict"].clone();
            if told != "none" {
                break told.as_str().unwrap().to_owned();
            }
        }
    };
    tokio::time::resume();
    drop(release);
    assert!(holder.await.unwrap().is_err());
    let (_, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    decoder.assert_reaped();
    verdict
}

#[test]
fn serve_filters_with_the_mask_of_the_last_run_until_it_is_told_to_learn_again() {
    guarded(false, || async {
        filters_until_it_is_told_to_learn_again().await;
    });
}

async fn filters_until_it_is_told_to_learn_again() {
    let log = ThreadLog::start();
    let site = site(true);
    let mut index = Index::open(site.config.database_path()).unwrap();
    let id = CameraId::new("cam-ok").unwrap();
    let path = |text| RtspPath::new(text).unwrap();
    let record = CameraRecord::new(
        id.clone(),
        ModelRef::new("acme", "c1").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(path("/one"), Some(path("/two"))),
    );
    let now = UnixMs::new(1_700_000_000_000).unwrap();
    index.upsert_camera(&record, &[], now).unwrap();
    drop(index);
    let of = registration(&site);
    let mut index = Index::open(site.config.database_path()).unwrap();
    index.save_learned_mask(&of, &learned().to_bytes()).unwrap();
    drop(index);
    assert_eq!(first_verdict(&site).await, "filtered");
    let known = |stored: &str| log.matching(&["known at the start", stored]).len();
    assert_eq!((known("is_stored=true"), known("is_stored=false")), (1, 0));

    // The camera was turned.
    let mut term = Typed::piped("");
    learn_again(&site.config, "cam-ok", &mut term).unwrap();
    assert_eq!(first_verdict(&site).await, "real");
    assert_eq!((known("is_stored=true"), known("is_stored=false")), (1, 1));
}

/// The masks are saved when the events are stored. If those take all the time there is, no mask is saved.
#[tokio::test]
async fn the_stop_saves_the_masks_after_the_events() {
    for (stalls, saves) in [(false, 1), (true, 0)] {
        let site = Site::new();
        let (snapshots, snapshot) =
            watch::channel(wardenlens_core::storage::StorageSnapshot::initial());
        let (wall, mono) = (Arc::new(AtomicI64::new(now_ms())), InstantClock::new());
        let (feed, source) = mpsc::unbounded_channel();
        let inputs = events_of(mono, &wall, vec![("cam-ok", Scripted(source))]);
        let hub = Arc::new(event_service::Hub::new());
        let mut watching = wardenlens_core::events::EventSubscribe::subscribe(&*hub);
        let store = Arc::new(Slow { stalls });
        let tuning = event_service::Tuning::default();
        let service = event_service::Service::start(store, hub, inputs, snapshot, tuning);
        let has_unwritten = service.has_unwritten();
        let at = wall.load(Ordering::SeqCst);
        feed.send(Ok(motion_starts("cam-ok", at, &mono))).unwrap();
        wardenlens_core::events::EventFeed::recv(&mut watching.feed)
            .await
            .unwrap();
        // This is what a save waits for while the service runs.
        assert!(has_unwritten() || !stalls);
        tokio::time::pause();
        let (judges, saved) = kept::unsaved().await;
        tokio::time::resume();
        let parts = Parts {
            running: Vec::new(),
            events: service,
            analysis: (service_of_analysis::Service::fake(false), judges),
            storage: storage_task::spawn(storage::looper(&site), secs(3600), snapshots, wall_now)
                .unwrap(),
            http: tokio::spawn(async {}),
            stop_http: CancelToken::new(),
            cancel: CancelToken::new(),
        };
        // The store that stalls uses all of its deadline, so that one is short.
        let limit = if stalls { secs(4) } else { GUARD };
        tokio::time::pause();
        let deadline = Instant::now() + limit;
        let stats = super::super::super::ConnectionStats::default();
        let stopped = super::super::super::shut_down(parts, deadline, limit, &stats).await;
        assert_eq!(stopped.is_ok(), !stalls);
        assert_eq!(saved(), saves, "{stalls}");
        assert!(stalls || !has_unwritten());
        tokio::time::resume();
    }
}
