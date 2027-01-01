//! Who sees "Not a false alarm", and what the card says.

use super::*;

fn event(verdict: Option<&str>, reason: Option<&str>) -> EventDto {
    EventDto {
        id: 1,
        camera: "cam-1".to_owned(),
        kind: "motion".to_owned(),
        sources: vec!["onvif".to_owned()],
        started_at: 0,
        ended_at: None,
        end_reason: None,
        truncated: false,
        verdict: verdict.map(str::to_owned),
        filter_reason: reason.map(str::to_owned),
    }
}

#[test]
fn only_an_admin_is_offered_it_and_only_on_a_false_alarm() {
    let filtered = event(Some("filtered"), Some("streak"));
    assert!(is_offered("admin", &filtered));
    for role in ["viewer", "", "Admin", "admin "] {
        assert!(!is_offered(role, &filtered), "{role:?}");
    }
    for verdict in [None, Some("none"), Some("pending"), Some("real")] {
        assert!(!is_offered("admin", &event(verdict, None)), "{verdict:?}");
    }
    // Shown as an ordinary event, because this page does not know the reason.
    assert!(!is_offered("admin", &event(Some("filtered"), Some("new"))));
}

#[test]
fn a_failure_says_what_can_be_done_and_success_says_so() {
    let after = |e: ApiError| Correction::after::<()>(&Err(e));
    let texts = [
        (
            ApiError::Status(404),
            "Not saved: the event is no longer stored.",
        ),
        (
            ApiError::Status(409),
            "Not saved: events of this kind are not judged.",
        ),
        (
            ApiError::Status(403),
            "Not saved: the server refused it. Try again, or ask an administrator.",
        ),
        (
            ApiError::Status(503),
            "No confirmation that it was saved. Try again.",
        ),
        (
            ApiError::Status(500),
            "No confirmation that it was saved. Try again.",
        ),
        (
            ApiError::Decode,
            "No confirmation that it was saved. Try again.",
        ),
    ];
    for (error, text) in texts {
        let state = after(error);
        assert_eq!((state.text(), state.name()), (text, "failed"));
    }
    let saved = Correction::after(&Ok(()));
    assert_eq!(
        (saved.text(), saved.name()),
        ("Saved: not a false alarm.", "saved")
    );
    assert_eq!(
        (Correction::default().text(), Correction::default().name()),
        ("", "idle")
    );
    assert_eq!(
        (Correction::Saving.text(), Correction::Saving.name()),
        ("Saving\u{2026}", "saving")
    );
}

#[test]
fn the_link_goes_to_the_filter_page_of_the_camera_of_the_event() {
    assert_eq!(mask_link("cam-1").as_deref(), Some("/cameras/cam-1/filter"));
    assert_eq!(mask_link("../cam-1"), None, "never a link to elsewhere");
}

/// The socket can tell that it was stored after the request had failed, and before.
#[test]
fn a_failure_is_forgotten_once_the_event_is_real() {
    let failed = Correction::Failed("why");
    assert_eq!(failed.shown(true), Correction::Saved);
    assert_eq!(failed.shown(false), failed);
    for state in [Correction::Idle, Correction::Saving, Correction::Saved] {
        assert_eq!((state.shown(true), state.shown(false)), (state, state));
    }
}

/// Saying that it is no false alarm changes nothing for the next one if an area is the cause.
#[test]
fn an_event_hidden_by_an_area_of_the_user_tells_the_area_as_the_cause() {
    let event = |reason| event(Some("filtered"), Some(reason));
    let (text, link) = cause_text(&event("not_watched")).unwrap();
    assert!(
        text.contains("not watched") && text.contains("The next event like this is hidden too")
    );
    assert_eq!(link, "Change the area");
    assert!(is_offered("admin", &event("not_watched")));
    for other in ["usual_motion", "streak", "light_change", "x"] {
        assert_eq!(cause_text(&event(other)), None, "{other}");
    }
}
