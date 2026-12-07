//! The live video socket's credential re-validation (ADR 0008 section 6, ticket #522) over a real
//! accept loop on loopback and the production verifier over a token store that answers as
//! scripted. The runtime's clock is paused, so the 30 s periods pass as the runtime idles; every
//! wait is on a frame or on a condition. The session loop's own timing is tested over a fake wire
//! in `live::ws::tests::revalidation`.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Extension, Request};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use tokio::time::Instant;
use wardenlens_core::user::Role;

use super::*;
use crate::auth::{AuthRevalidator, Caller};
use crate::cameras::CameraPorts;
use crate::revalidation::{LookupStart, Revalidate};
use crate::tests::live::revalidation::{Reply as Lookup, Scripted, long_idle, released, scripted};
use crate::token::Token;

/// The next frame that is not a ping; each ping met on the way is answered (a client that does
/// not is closed `1001` after 10 s, long before the periods these tests wait for).
async fn data(client: &mut Client) -> Option<(u8, Vec<u8>)> {
    loop {
        match client.frame().await {
            Some((9, payload)) => client.send(10, &payload).await,
            other => return other,
        }
    }
}

/// The frames the server has sent so far, read without waiting on the socket: pings are answered
/// and left out. While a test steps the paused clock it must never wait on real IO (an idle
/// runtime would jump the clock to the next timer, past the frames still in flight), so it
/// yields until the server's tasks have nothing more to do and then reads what arrived.
async fn arrived(client: &mut Client) -> Vec<(u8, Vec<u8>)> {
    let mut frames = Vec::new();
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
    while let Some((opcode, payload)) = client.try_frame() {
        if opcode == 9 {
            client.send(10, &payload).await;
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
        } else {
            frames.push((opcode, payload));
        }
    }
    frames
}

/// A revoked token: `end` `auth`, then `4401`, and the slot and the subscription are released.
#[tokio::test(start_paused = true)]
async fn a_revoked_token_gets_end_auth_then_4401_and_releases_everything() {
    let (rig, _store) = scripted(&[Lookup::Revoked], long_idle(), ShutdownSignal::never());
    let addr = served(&rig).await;
    let t0 = Instant::now();
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.status, 101, "{}", r.head);
    assert_eq!(r.client.text().await, init_text("sub", "all"));
    assert_eq!(r.client.binary().await, init_segment());
    assert_eq!((rig.fake.open(), rig.settings.open_streams()), (1, 1));
    let Some((1, end)) = data(&mut r.client).await else {
        panic!("expected the end message");
    };
    assert_eq!(
        serde_json::from_slice::<Value>(&end).unwrap(),
        json!({"v":1,"type":"end","reason":"auth"})
    );
    let Some((8, close)) = data(&mut r.client).await else {
        panic!("expected the close");
    };
    assert_eq!(u16::from_be_bytes([close[0], close[1]]), 4401);
    assert!(
        Instant::now().duration_since(t0) >= Duration::from_secs(30),
        "ended before the first period"
    );
    r.client.send(8, &close).await;
    until("released", || released(&rig)).await;
}

/// The first period is due 30 s after `L`, the start of the request's own credential lookup, not
/// 30 s after the upgrade (a subscribe that takes 10 s does not push it), and it asks through the
/// authenticated share.
#[tokio::test(start_paused = true)]
async fn the_first_check_counts_from_l_not_from_the_upgrade() {
    let (rig, store) = scripted(
        &[Lookup::Revoked],
        limits(|l| {
            l.idle_media_secs = 300;
            l.sub_start_secs = 15;
        }),
        ShutdownSignal::never(),
    );
    *rig.fake.0.delay.lock().unwrap() = Duration::from_secs(10);
    let addr = served(&rig).await;
    let t0 = Instant::now();
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.status, 101, "{}", r.head);
    assert_eq!(
        Instant::now().duration_since(t0),
        Duration::from_secs(10),
        "the stream starts late"
    );
    let Some((1, _)) = data(&mut r.client).await else {
        panic!("expected the init message");
    };
    let Some((2, _)) = data(&mut r.client).await else {
        panic!("expected the init segment");
    };
    let Some((1, end)) = data(&mut r.client).await else {
        panic!("expected the end message");
    };
    assert_eq!(
        serde_json::from_slice::<Value>(&end).unwrap()["reason"],
        "auth"
    );
    assert_eq!(
        store.rechecks_since(t0),
        vec![Duration::from_secs(30)],
        "one check, at L + 30 s, through the authenticated share"
    );
    assert_eq!(store.finds.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// Three consecutive failed periods: `1011` with no `end` message, and everything released.
#[tokio::test(start_paused = true)]
async fn the_third_failed_period_closes_1011_and_releases_everything() {
    let (rig, _store) = scripted(&[Lookup::Fail], long_idle(), ShutdownSignal::never());
    let addr = served(&rig).await;
    let t0 = Instant::now();
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.status, 101, "{}", r.head);
    r.client.text().await;
    r.client.binary().await;
    // Nothing but pings, which are answered, and then the close: no `end` message before it.
    let Some((8, close)) = data(&mut r.client).await else {
        panic!("expected the close 1011");
    };
    assert_eq!(u16::from_be_bytes([close[0], close[1]]), 1011);
    r.client.send(8, &close).await;
    assert!(
        Instant::now().duration_since(t0) >= Duration::from_secs(90),
        "closed before the third period"
    );
    until("released", || released(&rig)).await;
}

/// Media is not held up by a checker that never answers: each fragment is on the wire in the
/// instant it is pushed (the clock is stepped a second at a time and the socket is read without
/// waiting), until the third period closes the stream `1011`.
#[tokio::test(start_paused = true)]
async fn fragments_keep_arriving_while_the_checker_hangs() {
    let (rig, _store) = scripted(&[Lookup::Hang], long_idle(), ShutdownSignal::never());
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.status, 101, "{}", r.head);
    r.client.text().await;
    r.client.binary().await;
    let mut seq = 0;
    for second in 1..=89u32 {
        tokio::time::advance(Duration::from_secs(1)).await;
        // A fragment every 7 s, from the 3rd.
        let push = second % 7 == 3;
        if push {
            seq += 1;
            rig.fake.fragment(0, seq);
        }
        let frames = arrived(&mut r.client).await;
        if push {
            assert_eq!(
                frames,
                vec![(2, live_fragment(seq).bytes.to_vec())],
                "second {second}: fragment {seq} waited"
            );
        } else {
            assert!(frames.is_empty(), "second {second}: {frames:?}");
        }
    }
    assert_eq!(
        rig.settings.open_streams(),
        1,
        "closed before the third period"
    );
    // The hung lookup of the first period never answered: the third period (90 s) fails it.
    tokio::time::advance(Duration::from_secs(1)).await;
    let frames = arrived(&mut r.client).await;
    let [(8, close)] = frames.as_slice() else {
        panic!("expected the close 1011, got {frames:?}");
    };
    assert_eq!(u16::from_be_bytes([close[0], close[1]]), 1011);
    r.client.send(8, close).await;
    until("released", || released(&rig)).await;
}

/// A router that gives the handler no way to re-validate, or no `L`, refuses the upgrade (`503`,
/// fail closed) before anything is held: no slot, no subscription. With both it upgrades.
#[tokio::test(start_paused = true)]
async fn without_a_checker_or_the_lookup_start_the_upgrade_is_refused_and_holds_nothing() {
    async fn stand_in(mut req: Request, next: Next) -> Response {
        let omit = req
            .headers()
            .get("x-test-omit")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let tokens = Token::generate().unwrap();
        if omit != "start" {
            req.extensions_mut().insert(LookupStart(Instant::now()));
        }
        if omit != "checker" {
            let checker: Arc<dyn Revalidate> = Arc::new(AuthRevalidator::new(
                Arc::new(Scripted::new(&[tokens], &[])),
                None,
            ));
            req.extensions_mut().insert(checker);
        }
        req.extensions_mut().insert(Caller::Token {
            role: Role::Viewer,
            id: "stand-in".to_owned(),
        });
        next.run(req).await
    }
    let fake = crate::tests::live::Fake::default();
    let settings = LiveSettings::new(fake.clone(), long_idle(), ShutdownSignal::never());
    let dir = crate::tests::FakeDirectory {
        cameras: vec![crate::tests::live::camera("cam-a", Some("/sub"))],
        ..crate::tests::FakeDirectory::default()
    };
    let ports = Arc::new(CameraPorts {
        directory: dir,
        status: crate::tests::FakeStatus::default(),
    });
    let app: Router = with_live(
        Router::new()
            .route(
                "/api/v1/cameras/{id}/live/ws",
                get(crate::live::ws::live_ws::<
                    crate::tests::FakeDirectory,
                    crate::tests::FakeStatus,
                >),
            )
            .with_state(ports)
            .layer(middleware::from_fn(stand_in))
            .layer(Extension(settings.clone())),
        settings.clone(),
    );
    let addr = serve(app).await;
    for (omit, status) in [("checker", 503), ("start", 503), ("", 101)] {
        let opts = Opts {
            protocol: Some("wardenlens.v1"),
            extra: vec![("x-test-omit", omit)],
            ..Opts::default()
        };
        let r = upgrade(addr, WS, &opts).await;
        assert_eq!(r.status, status, "omit {omit:?}: {}", r.head);
        if status != 101 {
            assert_eq!(settings.open_streams(), 0, "omit {omit:?}: a slot is held");
            assert!(fake.calls().is_empty(), "omit {omit:?}: subscribed");
        }
    }
}
