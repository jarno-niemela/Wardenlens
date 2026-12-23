//! Vendor cameras whose logins cannot be read, because the lookup is held.

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::events::{EndReason, EventFeed, EventSource, EventSubscribe};
use wardenlens_core::storage::StorageSnapshot;

use super::super::super::tests::{FakeStore, Scripted, T0, scripted, signal};
use super::super::super::{CameraEvents, EventInput, EventInputs, Hub, Service, Tuning};
use super::super::{BlockingLookup, OneAtATime};
use super::both::Vendor;
use super::*;
use crate::test_support::held_lookup::{Held, held};

const DEADLINE: Duration = Duration::from_secs(10);

/// The lookup behind the held one.
struct Login;

impl BlockingLookup for Login {
    type Error = std::convert::Infallible;

    fn lookup(&self, _: &CameraId) -> Result<Option<Credential>, Self::Error> {
        Ok(Some(Credential::new(
            USER,
            SecretString::from(PASSWORD.to_owned()),
        )))
    }
}

type Logins = OneAtATime<Held<Login>>;

type Mixed = CameraEvents<
    Scripted,
    BaichuanEvents<Net, Logins, Wall, InstantClock>,
    DahuaEvents<Net, Logins, Wall, InstantClock>,
>;

/// The stop is clean, waits for no lookup and closes the open event of another camera, however many
/// cameras of both vendors wait for a lookup that does not end.
#[test]
fn a_held_lookup_does_not_hold_the_stop() {
    for cameras in [1, 2, 3, 8] {
        guarded(true, move || stop_with(cameras));
    }
}

async fn stop_with(cameras: usize) {
    let (lookup, mut holder) = held(Login);
    let credentials = OneAtATime::new(lookup);
    let (net, _theirs) = net(false);
    let dials = Arc::clone(&net.dials);
    let (feed, moving) = scripted();
    let mut sources = vec![EventInput {
        camera: CameraId::new("cam-other").unwrap(),
        channel: EventSource::Onvif,
        source: Mixed::Onvif(moving),
    }];
    for i in 0..cameras {
        let id = format!("cam-{i}");
        let (net, logins) = (net.clone(), credentials.clone());
        let (channel, source) = if i % 2 == 0 {
            let source = source(&id, baichuan(&id), net, logins);
            (EventSource::Baichuan, Mixed::Baichuan(Box::new(source)))
        } else {
            let source = source(&id, dahua::target(&id), net, logins);
            (EventSource::Cgi, Mixed::Dahua(Box::new(source)))
        };
        sources.push(EventInput {
            camera: CameraId::new(&id).unwrap(),
            channel,
            source,
        });
    }
    let store = FakeStore::with(|_| {});
    let hub = Arc::new(Hub::new());
    let (_storage, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        EventInputs::new(InstantClock::new(), sources),
        storage,
        Tuning::default(),
    );
    let mut events = hub.subscribe();
    feed.send(Ok(SourceItem::Signal(signal(
        "cam-other",
        SignalState::Active,
        T0,
        0,
    ))))
    .unwrap();
    events.feed.recv().await.unwrap();
    holder.begun.recv().await.unwrap();
    settle().await;

    let at = Instant::now();
    // Tokio does not move a paused clock by itself while a blocking lookup runs, so this does, for
    // the timers of the writer and up to the deadline.
    let mut stop = pin!(service.stop(at.checked_add(DEADLINE).unwrap()));
    let clean = loop {
        tokio::select! {
            biased;
            clean = &mut stop => break clean,
            () = settle() => tokio::time::advance(Duration::from_millis(10)).await,
        }
    };
    assert!(clean, "{cameras} cameras: {:?}", at.elapsed());
    assert!(
        at.elapsed() < Duration::from_secs(1),
        "{cameras} cameras: {:?}",
        at.elapsed()
    );
    let event = store.row(1).unwrap();
    assert_eq!(event.end_reason(), Some(EndReason::Restart), "{cameras}");
    assert!(holder.begun.try_recv().is_err(), "one lookup, still held");
    assert_eq!(dials.load(Ordering::SeqCst), 0);
}

/// When the runtime ends, the task that waits for a lookup is dropped while the lookup still runs:
/// nothing is left that could go on when it returns.
#[test]
fn an_abandoned_lookup_resumes_nothing_after_the_runtime_has_ended() {
    /// Fails instead of hanging (TEST-5 (a)).
    const GUARD: Duration = Duration::from_secs(60);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (lookup, mut holder) = held(Login);
    let (net, _theirs) = net(false);
    let mut source = source("cam-a", baichuan("cam-a"), net, OneAtATime::new(lookup));
    let (alive, ended) = std::sync::mpsc::channel::<()>();
    runtime.spawn(async move {
        let _alive = alive;
        let _ = source.next().await;
    });
    holder.begun.blocking_recv().unwrap();
    runtime.shutdown_background();
    assert_eq!(
        ended.recv_timeout(GUARD),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
        "the task is gone before the lookup is released"
    );
}

/// A busy lookup is a failure like any other: the backoff, no connection, no refusal. The login is
/// sent once it can be read.
#[test]
fn a_busy_lookup_is_retried_and_sends_nothing() {
    guarded(true, || async {
        busy(Vendor::Baichuan, baichuan("cam-a")).await;
        busy(Vendor::Dahua, dahua::target("cam-a")).await;
    });
}

async fn busy<T>(vendor: Vendor, target: T)
where
    T: Send + Sync + 'static,
    RigRecipe<T, Logins>: Build,
    <RigRecipe<T, Logins> as Build>::Driver: Sync + 'static,
{
    let log = ThreadLog::start();
    let (lookup, mut holder) = held(Login);
    let (net, mut theirs) = net(false);
    let dials = Arc::clone(&net.dials);
    let mut source = source("cam-a", target, net, OneAtATime::new(lookup));
    let task = tokio::spawn(async move { source.next().await });
    holder.begun.recv().await.unwrap();
    for _ in 0..10 {
        tokio::time::advance(Duration::from_secs(30)).await;
        settle().await;
    }
    assert_eq!(dials.load(Ordering::SeqCst), 0);
    assert_eq!(log.matching(&["WARN", "camera=cam-a", "busy"]).len(), 1);
    assert!(!task.is_finished());
    drop(holder);
    let wire = theirs.recv().await.unwrap();
    let mut camera = vendor.first_login(wire, PASSWORD).await.unwrap();
    camera.accept().await;
    assert!(matches!(
        task.await.unwrap(),
        Ok(SourceItem::Connected { .. })
    ));
    assert_eq!(dials.load(Ordering::SeqCst), 1);
    assert!(log.matching(&["ERROR"]).is_empty(), "{}", log.text());
}
