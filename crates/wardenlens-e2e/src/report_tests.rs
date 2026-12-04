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
        Violation::ForbiddenApi {
            name: "WebTransport".into(),
        },
        Violation::WebTransport {
            url: "https://x/".into(),
        },
        Violation::CspIssue {
            directive: "d".into(),
            blocked: "b".into(),
        },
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

// ---- the browser-side CSP signal (round 3) ----

fn csp(d: &str) -> Violation {
    Violation::Csp {
        directive: d.to_owned(),
        blocked: "b".to_owned(),
    }
}

fn issue(d: &str) -> Violation {
    Violation::CspIssue {
        directive: d.to_owned(),
        blocked: "x".to_owned(),
    }
}

/// A browser-side issue is covered by one page-side report of the same directive, and only one.
#[test]
fn a_browser_issue_is_covered_by_a_page_report_of_the_same_directive_once() {
    let r = Report::new();
    r.expect(csp("connect-src"));
    r.add(csp("connect-src"));
    r.add(issue("connect-src"));
    assert!(r.check().is_ok(), "{:?}", r.check());

    // Two issues, one page report: the second one was hidden.
    let r = Report::new();
    r.expect(csp("connect-src"));
    r.add(csp("connect-src"));
    r.add(issue("connect-src"));
    r.add(issue("connect-src"));
    let msg = r.check().unwrap_err().to_string();
    assert!(
        msg.contains("seen by the browser") && msg.contains("connect-src"),
        "{msg}"
    );
}

#[test]
fn a_browser_issue_with_no_page_report_fails_the_test_whatever_is_expected() {
    for expected in [false, true] {
        let r = Report::new();
        if expected {
            r.expect(csp("img-src"));
        }
        r.add(issue("img-src"));
        let msg = r.check().unwrap_err().to_string();
        assert!(
            msg.contains("the page's own report is missing or was hidden"),
            "{msg}"
        );
    }
}

#[test]
fn a_page_report_of_another_directive_does_not_cover_an_issue() {
    let r = Report::new();
    r.expect(csp("script-src"));
    r.add(csp("script-src"));
    r.add(issue("img-src"));
    assert!(r.check().unwrap_err().to_string().contains("img-src"));
}

/// The order of the entries does not matter: the issue may come before the page's report.
#[test]
fn an_issue_before_its_page_report_is_covered_too() {
    let r = Report::new();
    r.expect(csp("img-src"));
    r.add(issue("img-src"));
    r.add(csp("img-src"));
    assert!(r.check().is_ok());
}

/// An unexpected page report still fails even though its issue is covered by it.
#[test]
fn a_covered_issue_does_not_excuse_an_unexpected_page_report() {
    let r = Report::new();
    r.add(csp("img-src"));
    r.add(issue("img-src"));
    let msg = r.check().unwrap_err().to_string();
    assert!(msg.contains("CSP violation img-src: blocked b"), "{msg}");
    assert!(!msg.contains("seen by the browser"), "{msg}");
}

#[path = "report_adv470_r3_tests.rs"]
mod adv470_r3;
