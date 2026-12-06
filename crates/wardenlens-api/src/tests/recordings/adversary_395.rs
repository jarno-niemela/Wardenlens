//! Adversarial tests of #395 in the crate: concurrent admission on real threads, and a revoke
//! that lands between two floor windows. Synthetic data only.

use super::*;
use crate::connection::{ConnectionControl, connection_control};
use crate::tests::transfer_support::{Conn, until};

async fn dl(e: &Env, auth: &str, control: &ConnectionControl) -> Response<Body> {
    let mut req = Request::builder()
        .uri("/api/v1/recordings/1/file")
        .header(header::AUTHORIZATION, auth)
        .body(Body::empty())
        .unwrap();
    req.extensions_mut().insert(control.clone());
    e.app.clone().oneshot(req).await.unwrap()
}

/// Many requests from two principals race on OS threads (each with its own runtime, released
/// together by a barrier) for one connection: the global cap (4) is below the budget (5) and
/// above the per-principal cap (3). Every round admits exactly 4, at most 3 per principal, and
/// once every response is dropped every count is back to zero.
#[test]
fn concurrent_admission_on_threads_respects_every_cap_and_leaks_nothing() {
    const N: usize = 24;
    let e = Arc::new(env_with(
        FakeLister::default(),
        Limits {
            download_idle: Duration::from_secs(3600),
            max_downloads: 4,
            max_downloads_per_principal: 3,
            max_media_streams_per_connection: 5,
            ..LIMITS
        },
    ));
    e.files.put(1, Tier::Hot, &pattern(500_000));
    let second = {
        let token = Token::generate().unwrap();
        e.store.add(&token, false);
        format!("Bearer {}", token.expose())
    };
    for round in 0..40 {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (control, end) = rt.block_on(async { connection_control(Duration::from_secs(120)) });
        let barrier = Arc::new(std::sync::Barrier::new(N));
        let (status_tx, status_rx) = std::sync::mpsc::channel();
        let mut releases = Vec::new();
        let mut threads = Vec::new();
        for i in 0..N {
            let (e, control, barrier, status_tx) = (
                Arc::clone(&e),
                control.clone(),
                Arc::clone(&barrier),
                status_tx.clone(),
            );
            let auth = if i % 2 == 0 {
                e.auth.clone()
            } else {
                second.clone()
            };
            let (rel_tx, rel_rx) = std::sync::mpsc::channel::<()>();
            releases.push(rel_tx);
            threads.push(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                barrier.wait();
                let resp = rt.block_on(dl(&e, &auth, &control));
                status_tx.send((i % 2, resp.status())).unwrap();
                // Hang guard only.
                let _ = rel_rx.recv_timeout(Duration::from_secs(60));
                drop(resp);
                drop(rt);
            }));
        }
        let mut ok = [0usize; 2];
        for _ in 0..N {
            let (who, s) = status_rx.recv_timeout(Duration::from_secs(60)).unwrap();
            assert!(
                s == StatusCode::OK
                    || s == StatusCode::TOO_MANY_REQUESTS
                    || s == StatusCode::SERVICE_UNAVAILABLE,
                "round {round}: {s}"
            );
            if s == StatusCode::OK {
                ok[who] += 1;
            }
        }
        assert_eq!(ok[0] + ok[1], 4, "round {round}: {ok:?}");
        assert!(ok[0] <= 3 && ok[1] <= 3, "round {round}: {ok:?}");
        assert_eq!(control.media().counts(), (0, 4), "round {round}");
        drop(releases);
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(e.files.open_handles(), 0, "round {round}: a handle leaked");
        assert_eq!(control.media().counts(), (0, 0), "round {round}");
        drop((end, rt));
    }
}

/// A reader comfortably above the floor (one frame every 2 s) whose token is revoked at 40 s,
/// between the floor windows of 30 s and 60 s: the body is truncated at the next period (60 s),
/// the connection is not aborted (a revoke is not a floor or stall cut), and the slot is back.
#[tokio::test(start_paused = true)]
async fn a_revoke_between_floor_windows_truncates_without_an_abort() {
    let e = env_with(
        FakeLister::default(),
        Limits {
            download_idle: Duration::from_secs(30),
            ..LIMITS
        },
    );
    let data = pattern(8 * 1024 * 1024);
    e.files.put(1, Tier::Hot, &data);
    let conn = Conn::new();
    let mut resp = dl(&e, &e.auth, &conn.control).await;
    let started = tokio::time::Instant::now();
    let mut got = 0usize;
    let mut failed = false;
    let mut revoked = false;
    while let Some(frame) = resp.body_mut().frame().await {
        let Ok(f) = frame else {
            failed = true;
            break;
        };
        got += f.into_data().unwrap().len();
        tokio::time::advance(Duration::from_secs(2)).await;
        if !revoked && started.elapsed() >= Duration::from_secs(40) {
            e.store.revoke_all();
            revoked = true;
        }
    }
    let at = started.elapsed();
    assert!(failed, "a revoked download ended cleanly");
    assert!(got < data.len());
    assert!(
        at >= Duration::from_secs(60) && at < Duration::from_secs(70),
        "{at:?}"
    );
    until(|| e.files.open_handles() == 0).await;
    assert!(!conn.was_aborted(), "a revoke aborted the connection");
}

/// A reader that stops reading once its credential is revoked (a user who logs out with a
/// download open and leaves the h2 stream window at zero). Under R9 hyper no longer polls a body
/// that waits for stream capacity, so ending the pump cannot end this stream: only a connection
/// abort can. The stall path keeps its slot and aborts; the revoke path must not leave the stalled
/// body (its media guard, its pinned chunk and the connection permit) with no deadline at all
/// while handing its class slot back. Production idle (30 s). The reader keeps up until 25 s,
/// the revoke lands on the 30 s tick, then the reader stalls for ten minutes.
#[tokio::test(start_paused = true)]
async fn a_revoked_download_whose_reader_stalls_still_has_a_deadline() {
    let e = env_with(
        FakeLister::default(),
        Limits {
            download_idle: Duration::from_secs(30),
            ..LIMITS
        },
    );
    e.files.put(1, Tier::Hot, &pattern(8 * 1024 * 1024));
    let conn = Conn::new();
    let mut resp = dl(&e, &e.auth, &conn.control).await;
    let started = tokio::time::Instant::now();
    // Above the floor until 25 s.
    while started.elapsed() < Duration::from_secs(25) {
        let f = resp.body_mut().frame().await.unwrap().unwrap();
        drop(f);
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    e.store.revoke_all();
    // The reader stalls: the body is held, never polled again.
    for _ in 0..600 {
        tokio::time::advance(Duration::from_secs(1)).await;
        crate::tests::transfer_support::settle().await;
        if conn.was_aborted() {
            break;
        }
    }
    let slot_free = e.files.open_handles() == 0;
    let guard_held = conn.control.media().counts() == (0, 1);
    assert!(
        conn.was_aborted(),
        "ten minutes after the revoke the stalled body still holds the connection \
         (class slot released: {slot_free}, media guard still held: {guard_held})"
    );
    drop(resp);
}

/// The ticket's slow-reader residual: "either apply a floor or show that the per-principal cap
/// bounds this". A reader that takes every frame but the last and then stalls (h2 stream window
/// at zero) is past the pump: the pump has put the last chunk in the channel and ended, so
/// neither the stall deadline nor the floor watches the body any more, and its class slot is
/// back. Ten minutes later it must be bounded somehow: either the connection was aborted (R9),
/// or the stalled body still counts against the per-principal cap (here 1), so the same
/// principal cannot open another on a second connection. Repeated over connections, nothing
/// else bounds how many connection permits one principal holds.
#[tokio::test(start_paused = true)]
async fn a_reader_that_stalls_before_the_last_chunk_is_still_bounded() {
    let e = env_with(
        FakeLister::default(),
        Limits {
            download_idle: Duration::from_secs(30),
            max_downloads_per_principal: 1,
            ..LIMITS
        },
    );
    e.files.put(1, Tier::Hot, &pattern(4 * 64 * 1024));
    let a = Conn::new();
    let mut resp = dl(&e, &e.auth, &a.control).await;
    for _ in 0..3 {
        let _ = resp.body_mut().frame().await.unwrap().unwrap();
    }
    for _ in 0..600 {
        tokio::time::advance(Duration::from_secs(1)).await;
        crate::tests::transfer_support::settle().await;
        if a.was_aborted() {
            break;
        }
    }
    let b = Conn::new();
    let second = dl(&e, &e.auth, &b.control).await;
    assert!(
        a.was_aborted() || second.status() == StatusCode::TOO_MANY_REQUESTS,
        "ten minutes on, the stalled body on connection A is not aborted (guard held: {}) and \
         the principal at a cap of 1 opened another download: {}",
        a.control.media().counts() == (0, 1),
        second.status()
    );
    drop((resp, second));
}
