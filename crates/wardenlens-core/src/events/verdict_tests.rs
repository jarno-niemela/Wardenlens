//! The stored codes and names of a verdict, and the table of allowed changes (ADR 0017 section 6).

use super::{FilterReason, Verdict};

const NONE: Verdict = Verdict::None;
const PENDING: Verdict = Verdict::Pending;
const REAL: Verdict = Verdict::Real;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const STREAK: Verdict = Verdict::Filtered(FilterReason::Streak);
const LIGHT: Verdict = Verdict::Filtered(FilterReason::LightChange);
const NOT_WATCHED: Verdict = Verdict::Filtered(FilterReason::NotWatched);

/// `(verdict, code, reason code, name, reason name)`.
type Row = (Verdict, u8, Option<u8>, &'static str, Option<&'static str>);

/// Every verdict with its stored code, stored reason and names. Append-only: a row never changes.
const TABLE: [Row; 7] = [
    (NONE, 0, None, "none", None),
    (PENDING, 1, None, "pending", None),
    (REAL, 2, None, "real", None),
    (USUAL, 3, Some(1), "filtered", Some("usual_motion")),
    (STREAK, 3, Some(2), "filtered", Some("streak")),
    (LIGHT, 3, Some(3), "filtered", Some("light_change")),
    (NOT_WATCHED, 3, Some(5), "filtered", Some("not_watched")),
];

#[test]
fn every_verdict_has_one_stored_code_and_one_name() {
    for (verdict, code, reason, name, reason_name) in TABLE {
        let filtered = verdict.filter_reason();
        assert_eq!(verdict.code(), code);
        assert_eq!(filtered.map(FilterReason::code), reason);
        assert_eq!(verdict.as_str(), name);
        assert_eq!(filtered.map(FilterReason::as_str), reason_name);
    }
    let reasons: Vec<_> = TABLE.iter().filter_map(|r| r.0.filter_reason()).collect();
    assert_eq!(reasons, FilterReason::ALL, "the table has every reason");
}

#[test]
fn only_the_stored_pairs_of_codes_are_read_back() {
    for code in 0..=u8::MAX {
        for reason in (0..=u8::MAX).map(Some).chain([None]) {
            let want = TABLE
                .iter()
                .find(|r| (r.1, r.2) == (code, reason))
                .map(|r| r.0);
            assert_eq!(Verdict::from_codes(code, reason), want, "{code} {reason:?}");
        }
    }
}

/// The allowed changes over all pairs: one row per verdict, one column per verdict it could become.
#[test]
fn the_allowed_changes_are_exactly_those_of_the_adr() {
    const Y: bool = true;
    const N: bool = false;
    let to = [NONE, PENDING, REAL, USUAL, STREAK, LIGHT, NOT_WATCHED];
    for (from, row) in [
        (NONE, [N, N, Y, N, N, N, N]),
        (PENDING, [Y, N, Y, Y, Y, Y, Y]),
        (REAL, [N, N, N, N, N, N, N]),
        (USUAL, [Y, N, Y, N, N, N, N]),
        (STREAK, [Y, N, Y, N, N, N, N]),
        (LIGHT, [Y, N, Y, N, N, N, N]),
        (NOT_WATCHED, [Y, N, Y, Y, N, N, N]),
    ] {
        for (to, want) in to.into_iter().zip(row) {
            assert_eq!(from.may_become(to), want, "{from:?} to {to:?}");
        }
    }
}

#[test]
fn only_an_event_without_a_verdict_or_a_real_one_has_a_recap() {
    for (verdict, want) in [
        (NONE, true),
        (PENDING, false),
        (REAL, true),
        (USUAL, false),
        (STREAK, false),
        (LIGHT, false),
        (NOT_WATCHED, false),
    ] {
        assert_eq!(verdict.recap_eligible(), want, "{verdict:?}");
    }
}
