//! The recap keys of the serve config (#598): `recap.max_secs` and `recap.window_secs` reach the
//! route, and the defaults are what the route did before the keys existed.

use super::*;

fn recap_env(max_secs: u32, window_secs: u32) -> Env {
    let limits = ClipLimits::default()
        .with_recap(max_secs, window_secs)
        .unwrap();
    env_with(
        Limits {
            download_idle: IDLE,
            ..LIMITS
        },
        limits,
        true,
    )
}

/// A 60 s event: with `recap.max_secs` of 10 the recap runs from 2 s before the start for 10 s and
/// says `max_secs`; with 120 it is not cut.
#[tokio::test]
async fn recap_max_secs_cuts_the_end_at_the_configured_value() {
    for (max_secs, cut, frags) in [(10, true, 11), (30, true, 31), (120, false, 63)] {
        let e = recap_env(max_secs, 600);
        e.put(1, Tier::Hot, T0, seg(AVCC_A, 80), 80_000);
        e.closed(
            1,
            EventKind::Person,
            T0 + 4_200,
            T0 + 64_200,
            EndReason::MaxDuration,
        );
        // The clip span (300 s) is above every recap cap here, so the recap cap decides.
        let resp = e.recap().await;
        assert_eq!(resp.status(), StatusCode::OK, "{max_secs}");
        assert_eq!(
            hdr(resp.headers(), "wardenlens-clip-truncated"),
            cut.then_some("max_secs"),
            "{max_secs}"
        );
        assert_eq!(
            parse(&bytes_of(resp).await).frags.len(),
            frags,
            "{max_secs}"
        );
    }
}

/// `recap.window_secs` of 60: an event that ended 61 s ago is not eligible, one that ended 60 s
/// ago is; the listing is asked from `now - window`.
#[tokio::test]
async fn recap_window_secs_is_the_configured_window() {
    let e = recap_env(30, 60);
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 20), 20_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 5_000,
        T0 + 6_000,
        EndReason::Stopped,
    );
    e.now.store(T0 + 6_000 + 61_000, Ordering::SeqCst);
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
    e.now.store(T0 + 6_000 + 60_000, Ordering::SeqCst);
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = bytes_of(resp).await;
    let calls = e.events.calls.lock().unwrap().clone();
    assert_eq!(
        calls.last().map(|c| c.2),
        Some(Some(T0 + 6_000 + 60_000 - 60_000))
    );
}
