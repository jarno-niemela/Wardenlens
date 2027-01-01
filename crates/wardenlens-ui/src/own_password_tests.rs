//! Tests of [`super`] (task #881).

use super::*;
use crate::api::client::TransportError;

const CURRENT: &str = "synthetic-old-pass";
const NEW: &str = "synthetic-new-pass";

#[test]
fn the_form_has_the_rules_of_the_server_and_goes_to_the_field_that_is_wrong() {
    let long = "x".repeat(MAX_LEN + 1);
    let longest = "x".repeat(MAX_LEN);
    let ann = "ann-from-the-farm";
    for (current, new, repeat, want) in [
        (CURRENT, NEW, NEW, None),
        // Exactly the shortest and the longest.
        (CURRENT, "twelve-bytes", "twelve-bytes", None),
        (CURRENT, longest.as_str(), longest.as_str(), None),
        // Bytes, as on the server: eleven characters of twelve bytes.
        (CURRENT, "eleven-lon\u{e9}", "eleven-lon\u{e9}", None),
        // Spaces belong to a password.
        (CURRENT, " spaces around ", " spaces around ", None),
        (
            CURRENT,
            " spaces around ",
            "spaces around",
            Some((Problem::RepeatDiffers, Field::Repeat)),
        ),
        ("", NEW, NEW, Some((Problem::NoCurrent, Field::Current))),
        (
            CURRENT,
            "eleven-byte",
            "eleven-byte",
            Some((Problem::TooShort, Field::New)),
        ),
        (CURRENT, "", "", Some((Problem::TooShort, Field::New))),
        (
            CURRENT,
            long.as_str(),
            long.as_str(),
            Some((Problem::TooLong, Field::New)),
        ),
        (
            CURRENT,
            "has-a-\0-in-it",
            "has-a-\0-in-it",
            Some((Problem::BadCharacter, Field::New)),
        ),
        (CURRENT, ann, ann, Some((Problem::IsUsername, Field::New))),
        (
            CURRENT,
            CURRENT,
            CURRENT,
            Some((Problem::IsCurrent, Field::New)),
        ),
        (
            CURRENT,
            NEW,
            "",
            Some((Problem::RepeatDiffers, Field::Repeat)),
        ),
        (
            CURRENT,
            NEW,
            "synthetic-new-pasS",
            Some((Problem::RepeatDiffers, Field::Repeat)),
        ),
    ] {
        let got = check(ann, current, new, repeat).err();
        assert_eq!(got.map(|p| (p, p.field())), want, "{new:?} {repeat:?}");
    }
    assert!(
        Problem::TooShort
            .message()
            .contains(&format!(" {MIN_LEN} "))
    );
    assert!(Problem::TooLong.message().contains(&format!(" {MAX_LEN} ")));
}

fn failed(error: ApiError, code: Option<&str>, retry_after: Option<u32>) -> Refusal {
    Refusal::of(&CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after,
    })
}

#[test]
fn every_answer_has_its_meaning() {
    use ApiError::{Decode, Encode, Status, TooLarge, Transport, Unauthenticated};
    for (error, code, want) in [
        (Unauthenticated, Some("unauthorized"), Refusal::SessionEnded),
        (Status(403), Some("verification_failed"), Refusal::Wrong),
        (Status(403), Some("csrf_failed"), Refusal::Again),
        (Status(403), Some("origin_not_allowed"), Refusal::Address),
        (Status(403), Some("insecure_transport"), Refusal::Address),
        (Status(403), Some("forbidden"), Refusal::Other),
        (Status(403), None, Refusal::Other),
        (Status(400), Some("verification_failed"), Refusal::Other),
        (Status(407), None, Refusal::Other),
        (Status(408), Some("request_timeout"), Refusal::Unsure),
        (Status(409), None, Refusal::Other),
        (Status(413), None, Refusal::NewRefused),
        (Status(422), Some("invalid_password"), Refusal::NewRefused),
        (
            Status(429),
            Some("too_many_attempts"),
            Refusal::Throttled(Some(90)),
        ),
        (Status(499), None, Refusal::Other),
        (Status(500), None, Refusal::Unsure),
        (Status(503), Some("unavailable"), Refusal::Unsure),
        (Status(599), None, Refusal::Unsure),
        (Status(600), None, Refusal::Other),
        (Transport(TransportError::Network), None, Refusal::Unsure),
        (TooLarge, None, Refusal::Unsure),
        (Decode, None, Refusal::Unsure),
        (Encode, None, Refusal::Other),
    ] {
        assert_eq!(
            failed(error.clone(), code, Some(90)),
            want,
            "{error:?} {code:?}"
        );
    }
}

#[test]
fn every_refusal_but_an_ended_session_says_something_of_its_own() {
    let all = [
        Refusal::Wrong,
        Refusal::Throttled(None),
        Refusal::Address,
        Refusal::Again,
        Refusal::NewRefused,
        Refusal::Unsure,
        Refusal::Other,
    ];
    let mut texts: Vec<_> = all.iter().filter_map(|r| r.message()).collect();
    texts.sort();
    texts.dedup();
    assert_eq!(texts.len(), all.len());
    assert_eq!(Refusal::SessionEnded.message(), None);
}

/// A refusal says nothing about an earlier change that is in doubt, so each one points to the new password then.
#[test]
fn a_refusal_while_a_change_is_in_doubt_points_to_the_new_password() {
    for refusal in [
        Refusal::Wrong,
        Refusal::Throttled(Some(60)),
        Refusal::Address,
        Refusal::Again,
        Refusal::NewRefused,
        Refusal::Other,
    ] {
        let plain = refusal.message().unwrap();
        assert_eq!(refusal_text(refusal, false), Some(plain.clone()));
        let said = refusal_text(refusal, true).unwrap();
        assert!(said.ends_with(MAYBE_CHANGED_BEFORE), "{said}");
        // Only the old password is not to be tried again.
        assert_eq!(said.starts_with(&plain), refusal != Refusal::Wrong);
    }
    assert_eq!(
        refusal_text(Refusal::Wrong, true).unwrap(),
        "That is not your current password. The new password from your earlier try may already be the current one. If so, sign out and sign in with it."
    );
    assert_eq!(refusal_text(Refusal::SessionEnded, true), None);
    assert!(
        MAYBE_CHANGED.contains("may already be changed")
            && MAYBE_CHANGED.contains("try the new one first")
    );
}

#[test]
fn the_wait_is_rounded_up_to_minutes() {
    for (secs, want) in [
        (None, "in a few minutes"),
        (Some(0), "in 1 minute"),
        (Some(1), "in 1 minute"),
        (Some(60), "in 1 minute"),
        (Some(61), "in 2 minutes"),
        (Some(900), "in 15 minutes"),
        (Some(u32::MAX), "in 71582789 minutes"),
    ] {
        let text = format!("Too many wrong passwords. Try again {want}.");
        assert_eq!(wait_text(secs), text);
        assert_eq!(Refusal::Throttled(secs).message(), Some(text));
    }
}

fn item(name: &str, created: i64, used: Option<i64>) -> AccessItem {
    AccessItem {
        name: name.to_owned(),
        created_at_ms: created,
        last_used_at_ms: used,
    }
}

#[test]
fn a_passkey_and_a_key_say_when_they_were_added_and_used() {
    const DAY: i64 = 86_400_000;
    let (created, used) = (1_700_000_000_000, 1_700_000_000_000 + 40 * DAY);
    let access = Access::new(
        vec![
            item("phone", created, None),
            item("phone", created, Some(used)),
        ],
        vec![item("script", used, None)],
    );
    let (first, last) = (start_text(created), start_text(used));
    assert_ne!(first, last);
    let line = |name: &str, dates: String| AccessLine {
        name: name.to_owned(),
        dates,
    };
    // Two of the same name stay two.
    assert_eq!(
        access.passkeys,
        [
            line("phone", format!("Added {first}, never used")),
            line("phone", format!("Added {first}, last used {last}")),
        ]
    );
    assert_eq!(
        access.keys,
        [line("script", format!("Added {last}, never used"))]
    );
    assert!(!access.is_empty());
    assert!(Access::default().is_empty());
    assert!(!Access::new(vec![item("a", 0, None)], vec![]).is_empty());
    assert!(!Access::new(vec![], vec![item("a", 0, None)]).is_empty());
}
