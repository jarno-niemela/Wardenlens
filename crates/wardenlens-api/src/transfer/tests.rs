//! Tests of the shared transfer mechanism (#395): the floor arithmetic, the order and cost of
//! refusals, the permit classes and the lifetime of an outflow.
#![expect(clippy::arithmetic_side_effects, reason = "test code")]

use super::*;

fn at(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs)
}

/// The floor over every `(total, taken in the window, window over?)`: a window that is not
/// over never fails; one that is over fails exactly when fewer than `min(total, floor)` were
/// taken, and a met window starts the next with `min(remaining, floor)` to take.
#[tokio::test(start_paused = true)]
async fn the_floor_is_met_exactly_at_min_of_total_and_floor_bytes() {
    let totals = [
        0,
        1,
        FLOOR_BYTES - 1,
        FLOOR_BYTES,
        FLOOR_BYTES + 1,
        u64::MAX,
    ];
    for total in totals {
        let need = total.min(FLOOR_BYTES);
        for taken in [0, need.saturating_sub(1), need, need.saturating_add(1)] {
            let mut floor = Floor::new(total, Instant::now());
            floor.taken(taken.min(total));
            let got = taken.min(total);
            assert!(
                floor.met(Instant::now()),
                "an open window never fails ({total}, {taken})"
            );
            assert_eq!(
                floor.met(at(30)),
                got >= need,
                "total {total}, taken {taken}"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_met_window_starts_the_next_with_what_is_left() {
    let total = FLOOR_BYTES + 10;
    let mut floor = Floor::new(total, Instant::now());
    floor.taken(FLOOR_BYTES);
    assert!(floor.met(at(30)));
    // 10 bytes are left: the next window needs those 10, no more.
    assert_eq!(floor.need, 10);
    assert!(!floor.met(at(60)), "nothing taken in the second window");
    floor.taken(10);
    assert!(floor.met(at(60)));
}

use axum::body::to_bytes;
use wardenlens_core::user::Role;

use crate::connection::connection_control;
use crate::revalidation::{BoxFuture, CheckError, Credential, Verdict};

struct AlwaysValid;

impl Revalidate for AlwaysValid {
    fn check(
        self: Arc<Self>,
        _credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
        Box::pin(std::future::ready(Ok(Verdict::Valid)))
    }
}

fn caller(n: u8) -> Caller {
    Caller::Token {
        role: Role::Viewer,
        id: format!("t{n}"),
    }
}

fn conn(control: Option<&ConnectionControl>) -> Conn {
    Conn {
        control: control.cloned(),
        checker: Some(Arc::new(AlwaysValid)),
        lookup_start: Some(LookupStart(Instant::now())),
        live: None,
    }
}

const CAPS: Caps = Caps {
    downloads: 3,
    downloads_per_principal: 1,
    clips: 2,
    clips_per_principal: 1,
    media_budget: 1,
    max_transfer: MAX_TRANSFER,
};

async fn answer(resp: Response) -> (StatusCode, Option<String>, String) {
    let status = resp.status();
    let retry = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = to_bytes(resp.into_body(), 1024).await.unwrap();
    (status, retry, String::from_utf8(body.to_vec()).unwrap())
}

/// The order of refusals of ADR 0008 section 6 rule 4 over every combination of the three
/// limits being reached: the connection budget first, then the per-principal cap, then the
/// global cap; a refusal changes no count of any kind.
#[tokio::test(start_paused = true)]
async fn refusals_come_in_the_adr_order_and_hold_nothing() {
    for class in [Class::Download, Class::Clip] {
        let (total, _) = match class {
            Class::Download => (CAPS.downloads, 0),
            Class::Clip => (CAPS.clips, 0),
        };
        for (budget_full, per_full, global_full) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, true, false),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            let t = Transfers::new(CAPS);
            let (control, _end) = connection_control(Duration::from_secs(120));
            let mut held = Vec::new();
            if budget_full {
                held.push(control.media().try_other(CAPS.media_budget).unwrap());
            }
            let mut slots = Vec::new();
            if per_full {
                slots.push(t.admit(class, &conn(None), &caller(0)).ok().unwrap());
            }
            let mut other = 1;
            while global_full && slots.len() < total {
                slots.push(t.admit(class, &conn(None), &caller(other)).ok().unwrap());
                other += 1;
            }
            let (open, counts) = (t.open(class), control.media().counts());
            let got = t.admit(class, &conn(Some(&control)), &caller(0));
            let label =
                format!("{class:?} budget {budget_full} per {per_full} global {global_full}");
            let want = if budget_full {
                Some((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "5",
                    r#"{"error":"connection_busy"}"#,
                ))
            } else if per_full {
                Some((StatusCode::TOO_MANY_REQUESTS, "5", ""))
            } else if global_full {
                Some((StatusCode::SERVICE_UNAVAILABLE, "5", ""))
            } else {
                None
            };
            match (got, want) {
                (Ok(_), None) => {}
                (Err(resp), Some((status, retry, body))) => {
                    let (s, r, b) = answer(*resp).await;
                    assert_eq!((s, r.as_deref()), (status, Some(retry)), "{label}");
                    if !body.is_empty() {
                        assert_eq!(b, body, "{label}");
                    }
                    assert_eq!(t.open(class), open, "{label}: a refusal took a slot");
                    assert_eq!(
                        control.media().counts(),
                        counts,
                        "{label}: a refusal took a place"
                    );
                }
                (Ok(_), Some(_)) => panic!("{label}: admitted"),
                (Err(_), None) => panic!("{label}: refused"),
            }
        }
    }
}

/// Downloads and clips are two permit classes: a full class never refuses the other.
#[tokio::test(start_paused = true)]
async fn a_full_class_does_not_refuse_the_other() {
    let caps = Caps {
        downloads_per_principal: 8,
        clips_per_principal: 8,
        ..CAPS
    };
    for (full, other) in [
        (Class::Clip, Class::Download),
        (Class::Download, Class::Clip),
    ] {
        let t = Transfers::new(caps);
        let total = if full == Class::Clip {
            caps.clips
        } else {
            caps.downloads
        };
        let held: Vec<_> = (0..total)
            .map(|_| t.admit(full, &conn(None), &caller(0)).ok().unwrap())
            .collect();
        assert!(
            t.admit(full, &conn(None), &caller(0)).is_err(),
            "{full:?} is full"
        );
        assert!(
            t.admit(other, &conn(None), &caller(0)).is_ok(),
            "{other:?} was refused"
        );
        drop(held);
        assert_eq!(t.open(full), 0);
    }
}

/// With no way to re-validate the request is `503` before anything is taken: no checker, no
/// `LookupStart`, or neither.
#[tokio::test(start_paused = true)]
async fn a_request_that_cannot_be_revalidated_is_refused_and_holds_nothing() {
    let t = Transfers::new(CAPS);
    let (control, _end) = connection_control(Duration::from_secs(120));
    for (checker, start) in [(false, true), (true, false), (false, false)] {
        let checker: Option<Arc<dyn Revalidate>> = if checker {
            Some(Arc::new(AlwaysValid))
        } else {
            None
        };
        let c = Conn {
            control: Some(control.clone()),
            checker,
            lookup_start: start.then(|| LookupStart(Instant::now())),
            live: None,
        };
        let resp = t.admit(Class::Download, &c, &caller(0)).err().unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(t.open(Class::Download), 0);
        assert_eq!(control.media().counts(), (0, 0));
    }
}

/// A request with no connection handle takes no place of any budget, and the principal is the
/// credential's own: another principal is not counted against it.
#[tokio::test(start_paused = true)]
async fn no_connection_handle_means_no_budget_guard() {
    let t = Transfers::new(CAPS);
    let a = t
        .admit(Class::Download, &conn(None), &caller(0))
        .ok()
        .unwrap();
    assert!(a.media.is_none());
    assert!(t.admit(Class::Download, &conn(None), &caller(1)).is_ok());
}

/// One budget source: the defaults a router without live settings uses are the `LiveLimits`
/// defaults, field for field, and a router with live settings uses those limits instead.
#[test]
fn the_default_caps_are_the_live_limits_defaults() {
    use wardenlens_core::live::LiveLimitsInput;
    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    assert_eq!(Caps::from_limits(&limits), DEFAULT_CAPS);
    assert_eq!(DEFAULT_CAPS.max_transfer, Duration::from_secs(3600));
}

#[tokio::test(start_paused = true)]
async fn live_limits_replace_the_defaults_for_every_cap() {
    use wardenlens_core::live::LiveLimitsInput;
    let limits = LiveLimits::new(LiveLimitsInput {
        max_downloads: 3,
        max_downloads_per_principal: 2,
        clip_max_concurrent: 2,
        clip_max_concurrent_per_principal: 1,
        max_media_streams_per_connection: 4,
        ..LiveLimitsInput::default()
    })
    .unwrap();
    let t = Transfers::new(DEFAULT_CAPS);
    let mut c = conn(None);
    c.live = Some(limits);
    let mut held = Vec::new();
    for _ in 0..2 {
        held.push(t.admit(Class::Download, &c, &caller(0)).ok().unwrap());
    }
    assert_eq!(
        t.admit(Class::Download, &c, &caller(0))
            .err()
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    held.push(t.admit(Class::Download, &c, &caller(1)).ok().unwrap());
    assert_eq!(
        t.admit(Class::Download, &c, &caller(2))
            .err()
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    held.push(t.admit(Class::Clip, &c, &caller(0)).ok().unwrap());
    assert_eq!(
        t.admit(Class::Clip, &c, &caller(0)).err().unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    // The budget: 4 places on a connection.
    let (control, _end) = connection_control(Duration::from_secs(120));
    let mut with = conn(Some(&control));
    with.live = Some(limits);
    let guards: Vec<_> = (0..4)
        .map(|_| control.media().try_other(4).unwrap())
        .collect();
    let refused = t.admit(Class::Clip, &with, &caller(9)).err().unwrap();
    assert_eq!(answer(*refused).await.2, r#"{"error":"connection_busy"}"#);
    drop(guards);
}

/// The serve config of #598: a configured budget of `n` is one budget for live, downloads, clips
/// and recaps on one connection, so the `n + 1`th media request is refused whichever kind it is.
/// For every legal budget: a live stream (taken as the live route takes it), then admitted
/// downloads and clips until `n` places are held, then each kind is refused, and a place freed
/// is a place again (neither off by one nor sticky).
#[tokio::test(start_paused = true)]
async fn a_configured_budget_of_n_refuses_the_n_plus_first_media_request() {
    use wardenlens_core::config::Config;
    for n in 3..=12_u32 {
        let text = format!(
            "[api]\nlisten = \"127.0.0.1:8080\"\n[storage]\nhot_root = \"/srv/wardenlens/hot\"\n\
             archive_root = \"/srv/wardenlens/archive\"\n[recording]\n[database]\n\
             path = \"/srv/wardenlens/state/index.db\"\n[secrets]\n\
             key_file = \"/srv/wardenlens/state/secrets.key\"\n\
             [live]\nmax_media_streams_per_connection = {n}\n"
        );
        let limits = Config::from_toml_str(&text).unwrap().live_limits();
        assert_eq!(limits.max_media_streams_per_connection(), n);
        let t = Transfers::new(DEFAULT_CAPS);
        let (control, _end) = connection_control(Duration::from_secs(120));
        let mut c = conn(Some(&control));
        c.live = Some(limits);
        let live = |control: &ConnectionControl| {
            control.media().try_live(
                limits.max_media_streams_per_connection(),
                limits.max_live_streams_per_connection(),
            )
        };
        let mut held = vec![live(&control).ok().unwrap()];
        let mut others = Vec::new();
        for i in 1..n {
            // A principal of its own each time: only the connection budget can refuse.
            let class = if i % 3 == 0 {
                Class::Clip
            } else {
                Class::Download
            };
            let who = caller(u8::try_from(i).unwrap());
            others.push(
                t.admit(class, &c, &who)
                    .ok()
                    .unwrap_or_else(|| panic!("n={n}: request {i} is within the budget")),
            );
        }
        for class in [Class::Download, Class::Clip] {
            let refused = t.admit(class, &c, &caller(200)).err().unwrap();
            assert_eq!(
                answer(*refused).await,
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some("5".to_owned()),
                    r#"{"error":"connection_busy"}"#.to_owned()
                ),
                "n={n} {class:?}"
            );
        }
        assert!(live(&control).is_err(), "n={n}: live is refused too");
        // A refusal holds nothing, and a freed place is available again.
        others.pop();
        assert!(t.admit(Class::Download, &c, &caller(201)).is_ok(), "n={n}");
        held.clear();
    }
}

/// `api.max_transfer_secs` reaches the pump: a router with live settings cuts at the configured
/// duration, a router without them at the default.
#[test]
fn the_transfer_duration_comes_from_the_limits() {
    use wardenlens_core::live::LiveLimitsInput;
    let limits = LiveLimits::new(LiveLimitsInput {
        max_transfer_secs: 60,
        ..LiveLimitsInput::default()
    })
    .unwrap();
    assert_eq!(
        Caps::from_limits(&limits).max_transfer,
        Duration::from_secs(60)
    );
}
