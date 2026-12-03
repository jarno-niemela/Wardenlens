//! Unit tests of `report`.

use super::*;

fn blocked(url: &str) -> Violation {
    Violation::BlockedRequest {
        url: url.to_owned(),
        reason: "r".to_owned(),
    }
}

#[test]
fn an_empty_log_passes() {
    assert!(Report::new().check().is_ok());
}

#[test]
fn an_unexpected_entry_fails_and_every_entry_is_listed_not_only_the_first() {
    let r = Report::new();
    r.add(blocked("http://a/"));
    r.add(Violation::UnexpectedWebSocket {
        url: "ws://b/".to_owned(),
    });
    r.add(Violation::Csp {
        directive: "connect-src".to_owned(),
        blocked: "ws://c/".to_owned(),
    });
    let err = r.check().unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::Violations { .. }), "{msg}");
    for want in ["http://a/", "ws://b/", "connect-src", "ws://c/"] {
        assert!(msg.contains(want), "{want} missing: {msg}");
    }
}

#[test]
fn an_expected_entry_passes_once_and_a_second_occurrence_fails() {
    let r = Report::new();
    r.expect(blocked("http://a/"));
    r.add(blocked("http://a/"));
    assert!(r.check().is_ok());
    r.add(blocked("http://a/"));
    let msg = r.check().unwrap_err().to_string();
    assert!(msg.contains("http://a/"), "{msg}");
}

#[test]
fn an_expectation_that_never_came_fails_by_name() {
    let r = Report::new();
    r.expect(blocked("http://a/"));
    let err = r.check().unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("expected but never reported") && msg.contains("http://a/"),
        "{msg}"
    );
}

#[test]
fn an_expectation_matches_exactly_not_by_prefix() {
    let r = Report::new();
    r.expect(blocked("http://a/"));
    r.add(blocked("http://a/x"));
    let msg = r.check().unwrap_err().to_string();
    assert!(
        msg.contains("http://a/x") && msg.contains("never reported"),
        "{msg}"
    );
}

#[test]
fn clones_share_one_log() {
    let a = Report::new();
    let b = a.clone();
    b.add(blocked("http://a/"));
    assert_eq!(a.entries(), [blocked("http://a/")]);
}

#[test]
fn peer_text_is_escaped_and_cut() {
    assert_eq!(peer_text("a\u{1b}[2K\u{202e}b"), "a\\u{1b}[2K\\u{202e}b");
    let long = "x".repeat(TEXT_CAP + 5);
    let cut = peer_text(&long);
    assert_eq!(cut.len(), TEXT_CAP + 3);
    assert!(cut.ends_with("..."));
    assert_eq!(
        peer_text(&"x".repeat(TEXT_CAP)).len(),
        TEXT_CAP,
        "exactly the cap is not cut"
    );
}

#[test]
fn every_violation_has_its_own_message() {
    let all = [
        blocked("http://a/"),
        Violation::UnexpectedWebSocket { url: "u".into() },
        Violation::Csp {
            directive: "d".into(),
            blocked: "b".into(),
        },
        Violation::WindowOpen { url: "w".into() },
        Violation::SpeculativeLink {
            rel: "preconnect".into(),
            url: "u".into(),
        },
        Violation::UnexpectedTarget {
            kind: "page".into(),
            url: "p".into(),
        },
        Violation::DoubleAttach { target: "T".into() },
        Violation::WebRtc { detail: "x".into() },
        Violation::LayerSetup {
            kind: "page".into(),
            detail: "y".into(),
        },
        Violation::BadReport {
            payload: "z".into(),
        },
    ];
    let texts: std::collections::BTreeSet<String> = all.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), all.len());
}

#[test]
fn the_log_is_bounded_and_the_overflow_is_counted_in_the_failure() {
    let r = Report::new();
    for i in 0..MAX_ENTRIES {
        r.add(blocked(&format!("http://a/{i}")));
    }
    assert_eq!(r.entries().len(), MAX_ENTRIES);
    // At the cap exactly nothing is dropped.
    assert!(!r.check().unwrap_err().to_string().contains("more entries"));
    r.add(blocked("http://over/1"));
    r.add(blocked("http://over/2"));
    assert_eq!(r.entries().len(), MAX_ENTRIES, "the log did not grow");
    let msg = r.check().unwrap_err().to_string();
    assert!(msg.contains("2 more entries past the 1000 kept"), "{msg}");
    assert!(!msg.contains("http://over/1"));
}
