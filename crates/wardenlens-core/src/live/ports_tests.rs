//! Tests of the live ports: the end-reason table, one message per error variant, and an in-memory
//! fake that proves the traits are implementable with `Send` futures (ARCH-3).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use bytes::Bytes;

use super::*;
use crate::camera::CameraId;

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

fn is_send<T: Send>(t: T) -> T {
    t
}

#[test]
fn end_reason_table_matches_the_adr() {
    let table = [
        (LiveEndReason::Restarted, 1, "restarted"),
        (LiveEndReason::Lagged, 2, "lagged"),
        (LiveEndReason::SourceLost, 3, "source_lost"),
        (LiveEndReason::Auth, 4, "auth"),
        (LiveEndReason::Shutdown, 5, "shutdown"),
    ];
    for (reason, code, text) in table {
        assert_eq!(reason.code(), code);
        assert_eq!(reason.as_str(), text);
        assert_eq!(LiveEndReason::from_code(code), Some(reason));
    }
    for bad in [0_u8, 6, 7, 255] {
        assert_eq!(LiveEndReason::from_code(bad), None, "{bad}");
    }
}

#[test]
fn enum_spellings() {
    assert_eq!(Stream::Main.as_str(), "main");
    assert_eq!(Stream::Sub.as_str(), "sub");
    assert_eq!(Mode::All.as_str(), "all");
    assert_eq!(Mode::Keyframes.as_str(), "keyframes");
    assert_eq!(Mode::default(), Mode::All);
    assert_eq!(ClientClass::Local.as_str(), "local");
    assert_eq!(ClientClass::Remote.as_str(), "remote");
}

#[test]
fn every_live_error_variant_has_its_own_message() {
    let live = [
        (LiveError::NoSuchCamera, "no such camera"),
        (LiveError::NoSuchStream, "the camera has no such stream"),
        (
            LiveError::CodecUnsupported,
            "the stream codec is not supported for live video",
        ),
        (
            LiveError::BFramesUnsupported,
            "the stream contains b frames, which live video does not support",
        ),
        (
            LiveError::SourceUnavailable,
            "the live source is unavailable",
        ),
        (LiveError::ShuttingDown, "the service is shutting down"),
    ];
    for (e, msg) in live {
        assert_eq!(e.to_string(), msg);
    }
    let sub = [
        (
            SubSessionError::NotConfigured,
            "the camera has no sub stream configured",
        ),
        (
            SubSessionError::Unavailable,
            "the sub stream session is unavailable",
        ),
        (
            SubSessionError::ShuttingDown,
            "the service is shutting down",
        ),
    ];
    for (e, msg) in sub {
        assert_eq!(e.to_string(), msg);
    }
}

struct FakeSub {
    init: LiveInit,
    items: VecDeque<LiveItem>,
}

impl LiveSubscription for FakeSub {
    fn init(&self) -> &LiveInit {
        &self.init
    }
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "an in-memory fake of an async port"
    )]
    async fn next(&mut self) -> LiveItem {
        self.items
            .pop_front()
            .unwrap_or(LiveItem::End(LiveEndReason::Shutdown))
    }
}

struct FakeSource;

impl LiveSource for FakeSource {
    type Subscription = FakeSub;
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "an in-memory fake of an async port"
    )]
    async fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> Result<FakeSub, LiveError> {
        match (camera.as_str(), stream, mode) {
            ("gone", ..) => Err(LiveError::NoSuchCamera),
            (_, Stream::Sub, _) => Err(LiveError::NoSuchStream),
            (_, _, Mode::Keyframes) => Err(LiveError::SourceUnavailable),
            _ => Ok(FakeSub {
                init: LiveInit::new("video/mp4".into(), Bytes::from_static(b"ftyp"), 640, 360),
                items: VecDeque::from([
                    LiveItem::Fragment(LiveFragment::new(
                        1,
                        0,
                        3000,
                        true,
                        Bytes::from_static(b"moof"),
                    )),
                    LiveItem::End(LiveEndReason::Lagged),
                ]),
            }),
        }
    }
}

struct FakeControl;

struct Lease;

impl SubSessionControl for FakeControl {
    type SubLease = Lease;
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "an in-memory fake of an async port"
    )]
    async fn acquire(&self, camera: &CameraId) -> Result<Lease, SubSessionError> {
        match camera.as_str() {
            "plain" => Err(SubSessionError::NotConfigured),
            _ => Ok(Lease),
        }
    }
}

#[test]
fn the_ports_are_implementable_and_their_futures_are_send() {
    let id = |s: &str| CameraId::new(s).expect("id");
    let src = FakeSource;
    assert_eq!(
        block_on(is_send(src.subscribe(&id("gone"), Stream::Main, Mode::All))).err(),
        Some(LiveError::NoSuchCamera)
    );
    assert_eq!(
        block_on(src.subscribe(&id("c1"), Stream::Sub, Mode::All)).err(),
        Some(LiveError::NoSuchStream)
    );
    let mut sub = block_on(src.subscribe(&id("c1"), Stream::Main, Mode::All)).expect("subscribe");
    assert_eq!(sub.init().width, 640);
    let LiveItem::Fragment(f) = block_on(is_send(sub.next())) else {
        panic!("expected a fragment");
    };
    assert_eq!((f.seq, f.duration, f.is_sync), (1, 3000, true));
    assert_eq!(block_on(sub.next()), LiveItem::End(LiveEndReason::Lagged));

    let ctl = FakeControl;
    assert!(block_on(is_send(ctl.acquire(&id("c1")))).is_ok());
    assert_eq!(
        block_on(ctl.acquire(&id("plain"))).err(),
        Some(SubSessionError::NotConfigured)
    );
}
