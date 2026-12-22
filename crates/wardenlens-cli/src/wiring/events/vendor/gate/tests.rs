use std::sync::atomic::{AtomicUsize, Ordering};

use secrecy::SecretString;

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
    fn credential(&self, _: &CameraId) -> Result<Option<Credential>, Broken> {
        self.1.fetch_add(1, Ordering::SeqCst);
        match *self.0.lock().unwrap() {
            Ok(c) => Ok(c.map(|(u, p)| cred(u, p))),
            Err(()) => Err(Broken),
        }
    }
}

/// TEST-9: what the gate answers after ("u", "p") was refused, for each credential the vault can
/// then hold; and what it answers when ("u", "p") is back.
#[test]
fn after_a_refusal_only_another_credential_passes() {
    let refused = Some(GateError::Refused);
    let unreadable = Some(GateError::Unreadable);
    #[rustfmt::skip]
    let table: [(Answer, Option<GateError>, Option<GateError>); 6] = [
        (Ok(Some(("u", "p"))), refused,    refused),
        (Ok(None),             None,       refused),
        (Err(()),              unreadable, refused),
        // Tried, so the refusal of the old one is forgotten (ADR 0012 5.4: the row is deleted).
        (Ok(Some(("u", "q"))), None,       None),
        (Ok(Some(("v", "p"))), None,       None),
        (Ok(Some(("up", ""))), None,       None),
    ];
    for (answer, then, back) in table {
        let source = Source::new(Ok(Some(("u", "p"))));
        let gate = Gate::new(source.clone(), FingerprintKey::random().unwrap());
        assert!(gate.credential(&cam()).unwrap().is_some());
        // Not refused yet: the same credential passes again.
        assert!(gate.credential(&cam()).unwrap().is_some());
        gate.refuse();
        source.set(answer);
        let got = gate.credential(&cam());
        assert_eq!(got.as_ref().err().copied(), then, "{answer:?}");
        if let (Ok(got), Ok(want)) = (got, answer) {
            assert_eq!(got.map(|c| c.user), want.map(|(u, _)| u.to_owned()));
        }
        source.set(Ok(Some(("u", "p"))));
        assert_eq!(gate.credential(&cam()).err(), back, "{answer:?}, then back");
    }
}

#[test]
fn a_second_refusal_holds_the_second_credential_back() {
    let source = Source::new(Ok(Some(("u", "p"))));
    let gate = Gate::new(source.clone(), FingerprintKey::random().unwrap());
    for password in ["p", "q", "r"] {
        source.set(Ok(Some(("u", password))));
        assert!(gate.credential(&cam()).unwrap().is_some());
        gate.refuse();
        assert_eq!(gate.credential(&cam()).err(), Some(GateError::Refused));
    }
}

#[test]
fn a_credential_that_cannot_be_used_is_logged_once_until_one_is_read() {
    let log = ThreadLog::start();
    let source = Source::new(Err(()));
    let gate = Gate::new(source.clone(), FingerprintKey::random().unwrap());
    let ask = |answer: Answer| {
        source.set(answer);
        drop(gate.credential(&cam()));
        drop(gate.credential(&cam()));
    };
    ask(Err(()));
    assert_eq!(log.matching(&["WARN", "cam-a", "synthetic cause"]).len(), 1);
    ask(Ok(Some(("u-secret", "p-secret"))));
    ask(Ok(None));
    assert_eq!(
        log.matching(&["WARN", "cam-a", "no stored credential"])
            .len(),
        1
    );
    assert_eq!(source.1.load(Ordering::SeqCst), 6);
    assert_eq!(log.text().lines().count(), 2, "{}", log.text());
    assert!(!log.text().contains("secret"));
}
