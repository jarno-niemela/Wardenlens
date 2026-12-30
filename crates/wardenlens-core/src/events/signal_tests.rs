//! Tests of the signal types and a fake `SignalSource` proving the port is implementable with a
//! `Send` future (ARCH-3).

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use super::*;
use crate::camera::CameraId;
use crate::time::{MonoMs, UnixMs};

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

fn at(ms: i64) -> Arrival {
    Arrival {
        wall: UnixMs::new(946_684_800_000 + ms).unwrap(),
        mono: MonoMs::from_millis(u64::try_from(ms).unwrap()),
    }
}

struct Script(VecDeque<Result<SourceItem, SourceError>>);

impl SignalSource for Script {
    fn next(&mut self) -> impl Future<Output = Result<SourceItem, SourceError>> + Send {
        let item = self.0.pop_front().unwrap_or(Err(SourceError::Closed));
        async move { item }
    }
}

#[test]
fn fake_source_yields_items_in_order_then_a_permanent_error() {
    let cam = CameraId::new("cam-a").unwrap();
    let sig = RawSignal::new(
        cam.clone(),
        EventKind::Person,
        EventSource::Baichuan,
        SignalState::Active,
        at(10),
    );
    let mut src = Script(VecDeque::from([
        Ok(SourceItem::Connected {
            camera: cam.clone(),
            source: EventSource::Baichuan,
            at: at(1),
        }),
        Ok(SourceItem::Signal(sig.clone())),
        Ok(SourceItem::Lost {
            camera: cam,
            source: EventSource::Baichuan,
            at: at(20),
        }),
        Err(SourceError::CredentialsRefused),
    ]));
    assert!(matches!(
        block_on(is_send(src.next())),
        Ok(SourceItem::Connected { .. })
    ));
    assert_eq!(block_on(src.next()), Ok(SourceItem::Signal(sig)));
    assert!(matches!(block_on(src.next()), Ok(SourceItem::Lost { .. })));
    assert_eq!(block_on(src.next()), Err(SourceError::CredentialsRefused));
    assert_eq!(block_on(src.next()), Err(SourceError::Closed));
}

#[test]
fn source_error_messages_name_the_cause_and_carry_no_detail() {
    for (e, text) in [
        (
            SourceError::CredentialsRefused,
            "source credentials were refused",
        ),
        (
            SourceError::NotSupported,
            "source channel is not supported by the camera",
        ),
        (
            SourceError::EgressDenied,
            "source connection is denied by the egress policy",
        ),
        (SourceError::Closed, "source was closed"),
    ] {
        assert_eq!(e.to_string(), text);
    }
}

#[test]
fn raw_signal_may_carry_client_disconnect_so_the_engine_can_count_the_drop() {
    // ADR 0007 section 1: the engine rejects it with a counted drop; the type must permit it.
    let s = RawSignal::new(
        CameraId::new("cam-a").unwrap(),
        EventKind::ClientDisconnect,
        EventSource::Cgi,
        SignalState::Pulse,
        at(1),
    );
    assert!(!s.kind.is_event_kind());
}

#[test]
fn an_earlier_arrival_keeps_both_clocks_together() {
    let (min, max) = (UnixMs::MIN.as_i64(), UnixMs::MAX.as_i64());
    let t0 = 1_700_000_000_000;
    for (wall, mono, want_wall) in [
        (t0, 5_000, t0),
        (t0, 4_999, t0 - 1),
        (t0, 0, t0 - 5_000),
        // Later: that has not happened yet.
        (t0, 5_001, t0),
        (min + 10, 0, min),
        // A broken clock is not turned into a time.
        (min, 0, min),
        (max, 0, max),
        (max - 1, 4_999, max - 2),
    ] {
        let now = Arrival {
            wall: UnixMs::new(wall).unwrap(),
            mono: MonoMs::from_millis(5_000),
        };
        let at = now.at(MonoMs::from_millis(mono));
        assert_eq!(at.wall.as_i64(), want_wall, "{wall} {mono}");
        assert_eq!(at.mono.as_millis(), mono.min(5_000));
    }
}
