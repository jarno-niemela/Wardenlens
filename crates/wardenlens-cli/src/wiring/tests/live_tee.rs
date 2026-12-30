//! #412: the live tee on the recorder's own thread. Every frame reaches the recorder, the recorder path
//! buffers what it did before the tee, and a camera's frames reach its live hub through the real wiring.

use std::sync::mpsc as std_mpsc;

use wardenlens_core::connection::JitterSource;
use wardenlens_core::live::{LiveLimits, LiveLimitsInput};
use wardenlens_live::HubItem;
use wardenlens_recorder::{ChannelSource, FrameSource as RecorderSource};

use super::live::TeedSource;
use super::*;

struct Fixed0;
impl JitterSource for Fixed0 {
    fn next_u64(&mut self) -> u64 {
        0
    }
}

fn big(i: u32, len: usize) -> Frame {
    let mut f = frames(i, 1, now_ms()).remove(0);
    f.data = vec![0xaa; len];
    f
}

fn new_tee() -> (wardenlens_live::LiveTee, wardenlens_live::TeeReceiver) {
    wardenlens_live::tee(&LiveLimits::new(LiveLimitsInput::default()).unwrap())
}

/// With the tee off (`None`) every frame reaches the recorder, in order, unchanged.
#[test]
fn with_the_tee_off_every_frame_reaches_the_recorder_unchanged() {
    let sent = frames(0, 50, 0);
    let mut src = TeedSource::new(sent.clone().into_iter(), None);
    let mut got = Vec::new();
    while let Some(f) = RecorderSource::next_frame(&mut src) {
        got.push(f);
    }
    assert_eq!(got, sent);
}

/// A stalled viewer, a full window and a tee that is full (nobody runs the pump) neither delay nor drop one
/// recorder frame: 300 frames of 100 KiB (30 MiB, more than the 24 MiB tee budget) are all counted at the
/// recorder sink, in order, unmodified. `next_frame` is synchronous, so a wait on live would hang this test.
#[test]
fn a_full_tee_neither_delays_nor_drops_a_recorder_frame() {
    let (tee, _rx) = new_tee();
    let sent: Vec<Frame> = (0..300).map(|i| big(i, 100 * 1024)).collect();
    let mut src = TeedSource::new(sent.clone().into_iter(), Some(tee));
    let mut got = Vec::new();
    while let Some(f) = RecorderSource::next_frame(&mut src) {
        got.push(f);
    }
    assert_eq!(got.len(), 300);
    assert_eq!(
        got, sent,
        "the recorder's frames are the originals: no flag or params leak from the tee"
    );
}

/// The supervisor sends straight into the recorder's channel: it buffers `C` frames plus the one the recorder
/// holds, exactly as before #412, and drops from there on. When the recorder ends, the supervisor ends too
/// (it sees the closed channel) without being cancelled.
#[tokio::test]
async fn the_recorder_path_buffers_c_plus_one_frames_and_the_supervisor_sees_the_recorder_end() {
    const C: usize = 4;
    const N: u32 = 60;
    let (tx, rx) = mpsc::unbounded_channel();
    let mut config = SupervisorConfig::default();
    config.channel_capacity = C;
    let cancel = CancelToken::new();
    let (frames_rx, _state, dropped, supervisor) = Supervisor::spawn_joinable(
        Fake::Live(Some(rx)),
        InstantClock::new(),
        Backoff::DEFAULT,
        Fixed0,
        config,
        cancel.clone(),
    );
    let (tee, _tee_rx) = new_tee();
    let (took, took_rx) = std_mpsc::channel();
    let (gate, gate_rx) = std_mpsc::channel::<()>();
    let consumer = tokio::task::spawn_blocking(move || {
        let mut src = TeedSource::new(ChannelSource::new(frames_rx), Some(tee));
        let mut n = 0usize;
        while RecorderSource::next_frame(&mut src).is_some() {
            n += 1;
            if n == 1 {
                took.send(()).unwrap();
                gate_rx.recv().unwrap(); // the recorder is busy with its first frame
            }
        }
        n
    });
    let all = frames(0, N, now_ms());
    tx.send(all[0].clone()).unwrap();
    tokio::task::spawn_blocking(move || took_rx.recv().unwrap())
        .await
        .unwrap();
    for f in &all[1..] {
        tx.send(f.clone()).unwrap();
    }
    let want = u64::from(N) - 1 - u64::try_from(C).unwrap();
    eventually(
        "the supervisor dropped what the channel cannot hold",
        || async { dropped.get() == want },
    )
    .await;
    gate.send(()).unwrap();
    // Closing the supervisor's source side ends it; the consumer drains what it held.
    cancel.cancel();
    let n = tokio::time::timeout(Duration::from_secs(20), consumer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        n,
        1 + C,
        "the recorder got the frame in hand and the channel's C"
    );
    tokio::time::timeout(Duration::from_secs(20), supervisor)
        .await
        .unwrap()
        .unwrap();
}

/// The supervisor ends on its own when the recorder's source is dropped (the frame channel closes), without a
/// cancel: the shutdown contract the old forwarder hop hid.
#[tokio::test]
async fn the_supervisor_ends_when_the_recorder_source_is_dropped() {
    let (tx, rx) = mpsc::unbounded_channel();
    let (frames_rx, _state, _dropped, supervisor) = Supervisor::spawn_joinable(
        Fake::Live(Some(rx)),
        InstantClock::new(),
        Backoff::DEFAULT,
        Fixed0,
        SupervisorConfig::default(),
        CancelToken::new(),
    );
    let (tee, _tee_rx) = new_tee();
    let src = TeedSource::new(ChannelSource::new(frames_rx), Some(tee));
    drop(src);
    // The supervisor notices on its next send or poll; feed it a frame to make it try.
    tx.send(frames(0, 1, now_ms()).remove(0)).ok();
    tokio::time::timeout(Duration::from_secs(20), supervisor)
        .await
        .expect("the supervisor ends when its frame receiver is gone")
        .unwrap();
}

/// Through the real wiring: a camera's frames reach its live hub (a joiner is served a fragment). With the tee
/// wired as `None`, or the pump not running, this fails.
#[tokio::test]
async fn a_cameras_frames_reach_its_live_hub() {
    let site = Site::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let probe: super::super::LiveProbe = Arc::default();
    let mut tuning = quick();
    tuning.live_probe = Some(Arc::clone(&probe));
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Live(Some(rx)),
                sub: None,
            }],
            tuning,
        )
        .await;
    for f in frames(0, 8, now_ms() - 3_600_000) {
        tx.send(f).unwrap();
    }
    eventually("a joiner of the camera's hub gets a fragment", || async {
        let hub = probe.lock().unwrap().first().cloned();
        let Some(hub) = hub else { return false };
        let Ok(mut sub) = hub.subscribe() else {
            return false;
        };
        matches!(sub.try_next(), Some(HubItem::Fragment(_)))
    })
    .await;
    assert_eq!(probe.lock().unwrap().len(), 1);
    svc.shutdown().await.1.unwrap();
}

/// Past the deadline the pump and the ticker are aborted, not left running (#412 r3).
#[tokio::test(start_paused = true)]
async fn end_live_aborts_a_pump_that_overran_the_deadline() {
    let pump = tokio::spawn(std::future::pending::<()>());
    let ticks = tokio::spawn(std::future::pending::<()>());
    let (pump_probe, ticks_probe) = (pump.abort_handle(), ticks.abort_handle());
    let live = wardenlens_live::ProducerTasks { pump, ticks };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    assert!(!super::super::end_live(deadline, live).await, "it overran");
    tokio::task::yield_now().await;
    assert!(pump_probe.is_finished(), "the pump was aborted");
    assert!(ticks_probe.is_finished(), "the ticker was aborted");
}
