//! Tests of what a verdict means to a page (#823).

use super::*;

fn event(verdict: Option<&str>, reason: Option<&str>) -> EventDto {
    EventDto {
        id: 1,
        camera: "cam-1".to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: 1_000,
        ended_at: None,
        end_reason: None,
        truncated: false,
        verdict: verdict.map(str::to_owned),
        filter_reason: reason.map(str::to_owned),
    }
}

/// Every wire form: what the page makes of it, and the words on the card. Only a false alarm with a reason the page knows is one.
#[test]
fn only_a_known_false_alarm_is_filtered_and_everything_unclear_is_shown() {
    type Row = (
        Option<&'static str>,
        Option<&'static str>,
        Verdict,
        Option<&'static str>,
    );
    let table: [Row; 15] = [
        (None, None, Verdict::None, None),
        (None, Some("streak"), Verdict::None, None),
        (Some("none"), None, Verdict::None, None),
        (Some("none"), Some("streak"), Verdict::None, None),
        (Some("real"), None, Verdict::Real, None),
        (Some("pending"), None, Verdict::Pending, Some("checking")),
        (
            Some("filtered"),
            Some("usual_motion"),
            Verdict::Filtered(FilterReason::UsualMotion),
            Some("Filtered: movement that is usual here"),
        ),
        (
            Some("filtered"),
            Some("streak"),
            Verdict::Filtered(FilterReason::Streak),
            Some("Filtered: probably an insect or rain close to the camera"),
        ),
        (
            Some("filtered"),
            Some("light_change"),
            Verdict::Filtered(FilterReason::LightChange),
            Some("Filtered: only the light changed"),
        ),
        (
            Some("filtered"),
            Some("not_watched"),
            Verdict::Filtered(FilterReason::NotWatched),
            Some("Filtered: only in an area you do not watch"),
        ),
        (Some("filtered"), None, Verdict::None, None),
        (Some("filtered"), Some("other"), Verdict::None, None),
        (Some("Filtered"), Some("streak"), Verdict::None, None),
        (Some(""), Some(""), Verdict::None, None),
        (Some("<b>x</b>"), Some("<b>x</b>"), Verdict::None, None),
    ];
    for (verdict, reason, want, text) in table {
        let e = event(verdict, reason);
        assert_eq!(Verdict::of(&e), want, "{verdict:?} {reason:?}");
        assert_eq!(mark_text(&e).as_deref(), text, "{verdict:?} {reason:?}");
        assert_eq!(
            want.is_filtered(),
            text.is_some_and(|t| t.starts_with("Filtered")),
            "{verdict:?} {reason:?}"
        );
    }
}

/// The changes the server allows (ADR 0017 section 6): whichever copy the page has first, the later verdict stays.
#[test]
fn of_two_copies_the_later_verdict_stays_in_either_order() {
    let pending = event(Some("pending"), None);
    let filtered = event(Some("filtered"), Some("streak"));
    let not_watched = event(Some("filtered"), Some("not_watched"));
    let usual = event(Some("filtered"), Some("usual_motion"));
    let none = event(Some("none"), None);
    let real = event(Some("real"), None);
    for (earlier, later) in [
        (&pending, &filtered),
        (&pending, &not_watched),
        (&not_watched, &usual),
        (&not_watched, &none),
        (&pending, &none),
        (&pending, &real),
        (&none, &real),
        (&filtered, &real),
        (&filtered, &none),
    ] {
        let mut held = earlier.clone();
        take_later_verdict(&mut held, later);
        assert_eq!(&held, later);
        let mut held = later.clone();
        take_later_verdict(&mut held, earlier);
        assert_eq!(&held, later);
    }
    // A copy without a readable verdict, held or told, leaves the event shown.
    for unclear in [event(None, None), event(Some("new"), None)] {
        let mut held = filtered.clone();
        take_later_verdict(&mut held, &unclear);
        assert!(!Verdict::of(&held).is_filtered());
        let mut held = unclear.clone();
        take_later_verdict(&mut held, &filtered);
        assert!(!Verdict::of(&held).is_filtered());
    }
}

#[test]
fn a_false_alarm_and_what_is_being_judged_have_no_recap() {
    assert!(Verdict::None.recap_eligible() && Verdict::Real.recap_eligible());
    assert!(!Verdict::Pending.recap_eligible());
    for (_, reason) in FilterReason::ALL {
        assert!(!Verdict::Filtered(reason).recap_eligible());
    }
}
