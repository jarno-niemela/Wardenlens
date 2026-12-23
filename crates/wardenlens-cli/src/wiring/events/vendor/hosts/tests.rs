use secrecy::SecretString;

use super::*;
use crate::test_support::guarded;

const LIMITS: Limits = Limits {
    quick: 2,
    wait: Duration::from_mins(15),
    metered: true,
};

fn seat(camera: &str, guard: &Arc<Guard>) -> Seat {
    Seat::new(CameraId::new(camera).unwrap(), Arc::clone(guard), LIMITS)
}

fn guard() -> Arc<Guard> {
    hosts().guard(&Host::new("192.0.2.77").unwrap(), NonZeroU16::MIN)
}

fn hosts() -> Hosts {
    Hosts::new(FingerprintKey::random().unwrap())
}

fn password(password: &str) -> Credential {
    Credential::new("u", SecretString::from(password.to_owned()))
}

/// One guard per host, in whatever spelling core takes for the same one, and port.
#[test]
fn a_guard_is_shared_by_host_and_port() {
    let hosts = hosts();
    let guard = |host: &str, port: u16| {
        hosts.guard(&Host::new(host).unwrap(), NonZeroU16::new(port).unwrap())
    };
    let nvr = guard("nvr.example.invalid", 80);
    for (host, port, same) in [
        ("nvr.example.invalid", 80, true),
        ("NVR.example.invalid", 80, true),
        ("nvr.example.invalid", 81, false),
        ("nvr2.example.invalid", 80, false),
        ("192.0.2.77", 80, false),
    ] {
        assert_eq!(Arc::ptr_eq(&nvr, &guard(host, port)), same, "{host}:{port}");
    }
}

/// How many requests a metered driver may begin: one without a credential, and as many with one as
/// the host has left, at least one.
#[test]
fn an_attempt_may_send_what_the_host_has_left() {
    guarded(true, || async {
        for (unconfirmed, logins) in [(0, 2), (1, 1), (2, 1), (5, 1)] {
            let guard = guard();
            let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
            for _ in 0..unconfirmed {
                a.take_turn().await;
                a.offer(&password("p")).unwrap();
                a.settle(Outcome::Unconfirmed(1));
            }
            for round in 0..2 {
                b.take_turn().await;
                b.offer(&password("p")).unwrap();
                let asked = (0..5).filter(|_| b.may_ask()).count();
                assert_eq!(asked, 1 + logins, "after {unconfirmed}, attempt {round}");
                b.settle(Outcome::Unconfirmed(0));
            }
            // The driver counts the one that was stopped too; the host does not.
            b.take_turn().await;
            b.offer(&password("p")).unwrap();
            let count = b.settle(Outcome::Unconfirmed(2));
            assert_eq!(count, unconfirmed + u32::try_from(logins).unwrap());
        }
    });
}

/// An attempt that is abandoned counts as the logins it had begun, at least one once it had the
/// credential, and as none before.
#[test]
fn an_abandoned_attempt_counts_what_it_may_have_sent() {
    guarded(true, || async {
        for (given, asked, count) in [(false, 0, 0), (true, 0, 1), (true, 2, 1), (true, 3, 2)] {
            let a = seat("cam-a", &guard());
            // An attempt before this one does not count again.
            a.take_turn().await;
            a.offer(&password("p")).unwrap();
            a.settle(Outcome::Unconfirmed(0));
            a.take_turn().await;
            if given {
                a.offer(&password("p")).unwrap();
            }
            for _ in 0..asked {
                assert!(a.may_ask());
            }
            a.abandon();
            a.abandon();
            assert_eq!(a.settle(Outcome::Unconfirmed(0)), count, "{given} {asked}");
        }
    });
}

/// A refusal ends the count of the camera that was refused, whose credential is not sent again, and
/// not that of the others.
#[test]
fn a_refusal_ends_the_count_of_its_own_camera() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("p")).unwrap();
    a.settle(Outcome::Unconfirmed(1));
    b.offer(&password("q")).unwrap();
    assert_eq!(b.settle(Outcome::Unconfirmed(1)), 2);
    assert_eq!(b.settle(Outcome::Refused), 1);
    assert_eq!(a.settle(Outcome::Connected), 1, "no login was asked for");
    assert_eq!(a.settle(Outcome::LoggedIn), 0);
}

/// Who may send what after "p" was refused for camera a: nobody, until the host has accepted another
/// login of that same camera, or "p" itself.
#[test]
fn a_refusal_holds_each_camera_until_its_own_login_is_accepted() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    let accepted = |seat: &Seat, credential: &Credential| {
        seat.offer(credential).unwrap();
        assert!(seat.may_ask() && seat.may_ask());
        seat.settle(Outcome::Connected);
        lock(&seat.attempt).asked = 0;
    };
    let (p, q) = (password("p"), password("q"));
    accepted(&b, &q);
    a.offer(&p).unwrap();
    a.settle(Outcome::Refused);
    assert_eq!((a.offer(&p), b.offer(&p)), (Err(Refused), Err(Refused)));
    accepted(&a, &q);
    assert_eq!(b.offer(&p), Err(Refused), "its own login came before");
    // Free for camera a, and then proven right.
    accepted(&a, &p);
    assert_eq!(b.offer(&p), Ok(()));
}

/// Eight refusals are kept per camera: those of one do not push out those of another.
#[test]
fn the_refusals_of_one_camera_do_not_push_out_those_of_another() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("a")).unwrap();
    a.settle(Outcome::Refused);
    for n in 0..20 {
        b.offer(&password(&n.to_string())).unwrap();
        b.settle(Outcome::Refused);
    }
    assert_eq!(b.offer(&password("a")), Err(Refused));
    assert_eq!(lock(&guard.record).refused.len(), 1 + MAX_REFUSED);
}

/// A camera whose login another one was refused with says so once, that the login changed once, and
/// nothing about a change after that; and it says so again when it is held back again.
#[test]
fn a_held_back_camera_logs_each_change_once() {
    let log = crate::test_support::ThreadLog::start();
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("p")).unwrap();
    a.settle(Outcome::Refused);
    let lines = || {
        let held = log.matching(&["WARN", "camera=cam-b", "refused_for=cam-a"]);
        let changed = log.matching(&["INFO", "camera=cam-b", "changed"]);
        (held.len(), changed.len())
    };
    for (stored, given, want) in [
        ("p", false, (1, 0)),
        ("p", false, (1, 0)),
        ("q", true, (1, 1)),
        ("q", true, (1, 1)),
        ("r", true, (1, 1)),
        ("p", false, (2, 1)),
    ] {
        assert_eq!(b.offer(&password(stored)).is_ok(), given, "{stored}");
        assert_eq!(lines(), want, "{stored}: {}", log.text());
    }
}
