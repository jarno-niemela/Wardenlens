//! `epoch_ms`: the calendar of a camera time, row by row (TEST-9). Expected values were computed
//! with an independent implementation (Python's `datetime`), not with the code under test.

use crate::pullpoint_lifetime::epoch_ms;

#[test]
fn camera_times_have_exact_epoch_values() {
    let rows: [(&str, i64); 9] = [
        ("1970-01-01T00:00:00Z", 0),
        ("2001-02-03T04:05:06Z", 981_173_106_000),
        ("2000-02-29T00:00:00Z", 951_782_400_000),
        ("2024-02-29T12:00:00Z", 1_709_208_000_000),
        ("2099-12-31T23:59:59Z", 4_102_444_799_000),
        ("2001-02-03T04:05:06.5Z", 981_173_106_500),
        ("2001-02-03T04:05:06.123456789Z", 981_173_106_123),
        ("2001-02-03T04:05:06.0009Z", 981_173_106_000),
        ("2001-02-03T04:05:06.999Z", 981_173_106_999),
    ];
    for (text, ms) in rows {
        assert_eq!(epoch_ms(text), Some(ms), "{text}");
    }
}

#[test]
fn malformed_or_impossible_times_are_refused() {
    let rows = [
        "",
        "soon",
        "2001-02-03T04:05:06",
        "2001-02-03T04:05:06z",
        "2001-02-03t04:05:06Z",
        "2001-02-03 04:05:06Z",
        "2001-02-03T04:05:06+00:00",
        "2001-02-03T04:05:06.Z",
        "2001-02-03T04:05:06.1234567890Z",
        "2001-02-03T04:05:06.12aZ",
        "2001-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2001-00-03T00:00:00Z",
        "2001-13-03T00:00:00Z",
        "2001-04-31T00:00:00Z",
        "2001-02-00T00:00:00Z",
        "2001-02-03T24:00:00Z",
        "2001-02-03T04:60:00Z",
        "2001-02-03T04:05:60Z",
        "2001-02-03T04:05:0\u{e4}Z",
        "+001-02-03T04:05:06Z",
        "2001-02-03T04:05:06Z ",
    ];
    for text in rows {
        assert_eq!(epoch_ms(text), None, "{text:?}");
    }
}

#[test]
fn a_century_year_is_a_leap_year_only_every_four_hundred() {
    assert!(epoch_ms("2000-02-29T00:00:00Z").is_some());
    assert!(epoch_ms("2100-02-29T00:00:00Z").is_none());
    assert!(epoch_ms("2004-02-29T00:00:00Z").is_some());
}

#[test]
fn a_grant_is_believed_only_between_zero_and_twenty_four_hours() {
    use crate::pullpoint_lifetime::{MAX_GRANT_MS, granted_lifetime};
    let reply = |current: &str, termination: &str| {
        format!(
            "<env:Envelope xmlns:env=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:wsnt=\"http://docs.oasis-open.org/wsn/b-2\"><env:Body><wsnt:RenewResponse><wsnt:TerminationTime>{termination}</wsnt:TerminationTime><wsnt:CurrentTime>{current}</wsnt:CurrentTime></wsnt:RenewResponse></env:Body></env:Envelope>"
        )
    };
    let grant = |c: &str, t: &str| {
        granted_lifetime(reply(c, t).as_bytes(), "RenewResponse")
            .map(wardenlens_core::time::DurationMs::as_millis)
    };
    assert_eq!(MAX_GRANT_MS, 86_400_000);
    let base = "2001-02-03T04:05:06Z";
    assert_eq!(grant(base, "2001-02-03T04:05:06.001Z"), Some(1));
    assert_eq!(grant(base, "2001-02-03T04:05:06Z"), None);
    assert_eq!(grant("2001-02-03T04:05:06.001Z", base), None);
    assert_eq!(grant(base, "2001-02-04T04:05:06Z"), Some(MAX_GRANT_MS));
    assert_eq!(grant(base, "2001-02-04T04:05:06.001Z"), None);
    // Only the right response element is read.
    assert_eq!(
        granted_lifetime(
            reply(base, "2001-02-03T04:05:16Z").as_bytes(),
            "OtherResponse"
        ),
        None
    );
}
