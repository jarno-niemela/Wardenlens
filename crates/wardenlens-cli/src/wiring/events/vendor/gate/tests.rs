use std::num::NonZeroU16;
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use secrecy::SecretString;
use wardenlens_core::camera::Host;

use super::super::hosts::{Hosts, Limits, Outcome};
use super::*;
use crate::test_support::ThreadLog;

fn cred(user: &str, password: &str) -> Credential {
    Credential::new(user, SecretString::from(password.to_owned()))
}

fn cam() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

/// The expected values were computed with Python's `hmac` and `struct` from the formula of
/// ADR 0012 5.4, with the key bytes 0 to 31.
#[test]
fn the_fingerprint_is_the_one_of_the_adr() {
    let bytes: Vec<u8> = (0..32).collect();
    let key = FingerprintKey(hmac::Key::new(hmac::HMAC_SHA256, &bytes));
    for (user, password, want) in VECTORS {
        let got = key.fingerprint(&cred(user, password));
        let hex: String = got.0.as_ref().iter().fold(String::new(), |mut s, b| {
            use std::fmt::Write;
            write!(s, "{b:02x}").unwrap();
            s
        });
        assert_eq!(hex, want, "{user:?} {password:?}");
    }
}

const VECTORS: [(&str, &str, &str); 3] = [
    (
        "wl-user",
        "correct horse",
        "5115c24dd20c7f2560ceefbc8080565976670f1eb7fc222ef82231c46d07721d",
    ),
    (
        "wl-user",
        "",
        "7e935770e300daea2bc1e1cd17dc17f4113c45afd40f21bb00b29905dd7b0cf3",
    ),
    (
        "wl-userc",
        "orrect horse",
        "0b52f1d9ac9012ce27df7fb464aac20cd3930381e6467fd326b7f30ff9b21cc1",
    ),
];

#[test]
fn a_random_key_differs_from_the_next_one() {
    let (a, b) = (
        FingerprintKey::random().unwrap(),
        FingerprintKey::random().unwrap(),
    );
    let c = cred("u", "p");
    assert!(a.fingerprint(&c).same(&a.fingerprint(&c)));
    assert!(!a.fingerprint(&c).same(&b.fingerprint(&c)));
}

#[derive(Debug, thiserror::Error)]
#[error("synthetic cause")]
struct Broken;

/// What the source behind the gate answers.
type Answer = Result<Option<(&'static str, &'static str)>, ()>;

#[derive(Clone)]
struct Source(Arc<Mutex<Answer>>, Arc<AtomicUsize>);

impl Source {
    fn new(answer: Answer) -> Self {
        Self(Arc::new(Mutex::new(answer)), Arc::default())
    }

    fn set(&self, answer: Answer) {
        *self.0.lock().unwrap() = answer;
    }
}

impl CredentialSource for Source {
    type Error = Broken;
    fn credential(
        &self,
        _: &CameraId,
    ) -> impl Future<Output = Result<Option<Credential>, Broken>> + Send {
        self.1.fetch_add(1, Ordering::SeqCst);
        std::future::ready(match *self.0.lock().unwrap() {
            Ok(c) => Ok(c.map(|(u, p)| cred(u, p))),
            Err(()) => Err(Broken),
        })
    }
}

/// The gate of a source that is alone on its host.
fn gate(source: Source) -> Gate<Source> {
    let hosts = Hosts::new(FingerprintKey::random().unwrap());
    let host = Host::new("192.0.2.77").unwrap();
    let limits = Limits {
        quick: 3,
        wait: Duration::from_mins(15),
        metered: false,
    };
    let guard = hosts.guard(&host, NonZeroU16::MIN);
    Gate::new(source, Arc::new(Seat::new(cam(), guard, limits)))
}

/// The gate's answer to an attempt that then ends without a login; the source behind it never waits.
fn ask(gate: &Gate<Source>) -> Result<Option<Credential>, GateError> {
    let camera = cam();
    let answer = pin!(gate.credential(&camera)).poll(&mut Context::from_waker(Waker::noop()));
    let Poll::Ready(answer) = answer else {
        panic!("the source answers at once");
    };
    gate.0.seat.settle(Outcome::Unconfirmed(0));
    answer
}

/// TEST-9: what the gate answers after ("u", "p") was refused, for each credential the vault can
/// then hold; that ("u", "p") is still refused when it is back, although the other one was given
/// to the driver; and that it passes once the camera has accepted the other one.
#[test]
fn after_a_refusal_only_another_credential_passes() {
    let refused = Some(GateError::Refused);
    let unreadable = Some(GateError::Unreadable);
    #[rustfmt::skip]
    let table: [(Answer, Option<GateError>); 6] = [
        (Ok(Some(("u", "p"))), refused),
        (Ok(None),             None),
        (Err(()),              unreadable),
        (Ok(Some(("u", "q"))), None),
        (Ok(Some(("v", "p"))), None),
        (Ok(Some(("up", ""))), None),
    ];
    for (answer, then) in table {
        let source = Source::new(Ok(Some(("u", "p"))));
        let gate = gate(source.clone());
        assert!(ask(&gate).unwrap().is_some());
        // Not refused yet: the same credential passes again.
        assert!(ask(&gate).unwrap().is_some());
        gate.0.seat.settle(Outcome::Refused);
        source.set(answer);
        let got = ask(&gate);
        assert_eq!(got.as_ref().err().copied(), then, "{answer:?}");
        let given = matches!(got, Ok(Some(_)));
        if let (Ok(got), Ok(want)) = (got, answer) {
            assert_eq!(got.map(|c| c.user), want.map(|(u, _)| u.to_owned()));
        }
        source.set(Ok(Some(("u", "p"))));
        assert_eq!(ask(&gate).err(), refused, "{answer:?}, then back");
        if given {
            source.set(answer);
            assert!(ask(&gate).unwrap().is_some());
            gate.0.seat.settle(Outcome::Connected);
            source.set(Ok(Some(("u", "p"))));
            assert_eq!(ask(&gate).err(), None, "{answer:?} accepted, then back");
        }
    }
}

/// The latest eight refused credentials are held back; the ninth pushes out the oldest.
#[test]
fn eight_refused_credentials_are_remembered() {
    const PASSWORDS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
    for count in 1..=PASSWORDS.len() {
        let source = Source::new(Ok(None));
        let gate = gate(source.clone());
        for password in &PASSWORDS[..count] {
            source.set(Ok(Some(("u", password))));
            assert!(ask(&gate).unwrap().is_some());
            gate.0.seat.settle(Outcome::Refused);
            // Without another attempt a second call adds nothing.
            gate.0.seat.settle(Outcome::Refused);
        }
        for (i, password) in PASSWORDS[..count].iter().enumerate() {
            source.set(Ok(Some(("u", password))));
            let want = (count < 9 || i > 0).then_some(GateError::Refused);
            assert_eq!(ask(&gate).err(), want, "{password} of {count}");
        }
    }
}

/// A changed credential is announced once, not at every attempt with it.
#[test]
fn a_changed_credential_is_logged_once() {
    let log = ThreadLog::start();
    let source = Source::new(Ok(Some(("u", "p"))));
    let gate = gate(source.clone());
    ask(&gate).unwrap();
    gate.0.seat.settle(Outcome::Refused);
    source.set(Ok(Some(("u", "q"))));
    for _ in 0..3 {
        ask(&gate).unwrap();
    }
    assert_eq!(log.matching(&["INFO", "cam-a", "changed"]).len(), 1);
}

#[test]
fn a_credential_that_cannot_be_used_is_logged_once_until_one_is_read() {
    let log = ThreadLog::start();
    let source = Source::new(Err(()));
    let gate = gate(source.clone());
    let twice = |answer: Answer| {
        source.set(answer);
        drop(ask(&gate));
        drop(ask(&gate));
    };
    twice(Err(()));
    assert_eq!(log.matching(&["WARN", "cam-a", "synthetic cause"]).len(), 1);
    twice(Ok(Some(("u-secret", "p-secret"))));
    twice(Ok(None));
    assert_eq!(
        log.matching(&["WARN", "cam-a", "no stored credential"])
            .len(),
        1
    );
    assert_eq!(source.1.load(Ordering::SeqCst), 6);
    assert_eq!(log.text().lines().count(), 2, "{}", log.text());
    assert!(!log.text().contains("secret"));
}
