//! What the page of the false-alarm filter does with every answer of the server, and what its switch does.

#![expect(
    clippy::expect_used,
    reason = "test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use super::*;
use crate::api::client::TransportError;
use crate::api::types::{
    Cell, CountsDto, FilteredDto, LearnedDto, MaskMode, ModeProgressDto, ProgressDto,
};

const NOW: i64 = 1_768_478_400_000;

pub(super) fn mask() -> MotionMaskDto {
    let of = |learned_cells, moved_cells, most_hours| ModeProgressDto {
        learned_cells,
        moved_cells,
        most_hours,
    };
    MotionMaskDto {
        columns: 32,
        rows: 24,
        state: MaskState::Active,
        cause: None,
        mode: Some(MaskMode::Day),
        learned: LearnedDto {
            day: Vec::new(),
            infrared: Vec::new(),
        },
        revision: Some("4-7".to_owned()),
        view: Some("4".to_owned()),
        read_in_block: Some(3),
        filter: Some(true),
        added: Some(vec![Cell([0, 0]), Cell([31, 23])]),
        removed: Some(vec![Cell([5, 6])]),
        locked: Some(vec![Cell([7, 8])]),
        not_watched: Some(vec![Cell([9, 20]), Cell([10, 20])]),
        counts: CountsDto {
            since: Some(NOW),
            real: 1,
            none: 2_345,
            filtered: FilteredDto {
                usual_motion: 3,
                streak: 4,
                light_change: 5,
                not_watched: 6,
            },
        },
        progress: Some(ProgressDto {
            blocks: 3,
            hours: 7,
            slots: 11,
            day: of(12, 8, 4),
            infrared: of(0, 0, 0),
        }),
    }
}

/// The mask after a change that set the switch to `is_on`.
fn changed(is_on: bool) -> MotionMaskDto {
    MotionMaskDto {
        revision: Some("4-8".to_owned()),
        filter: Some(is_on),
        ..mask()
    }
}

/// Nothing that is stored is known.
fn unknown(state: MaskState) -> MotionMaskDto {
    MotionMaskDto {
        state,
        revision: None,
        view: None,
        read_in_block: None,
        filter: None,
        added: None,
        removed: None,
        locked: None,
        not_watched: None,
        progress: None,
        ..mask()
    }
}

fn failure(error: ApiError, code: Option<&str>) -> CallFailure {
    CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: None,
    }
}

fn read(page: &mut Page, answer: Result<MotionMaskDto, ReadFailure>) {
    let ticket = page.read_started().expect("no change is on its way");
    assert!(page.read_ended(ticket, answer, NOW), "it is the latest");
}

/// A page that shows [`mask`].
fn page() -> Page {
    let mut page = Page::default();
    assert!(page.is_loading());
    read(&mut page, Ok(mask()));
    assert!(!page.is_loading());
    page
}

/// The switch is on, was pressed, and the server answered so.
fn pressed(error: ApiError, code: Option<&str>) -> Page {
    let mut page = page();
    assert!(!page.press().expect("a request").filter);
    page.press_ended(Err(failure(error, code)), NOW);
    page
}

fn no_answer() -> Page {
    pressed(ApiError::Status(503), Some("not_known_yet"))
}

#[test]
fn every_failure_to_read_has_its_own_words() {
    let failures = [
        (ApiError::Status(404), ReadFailure::UnknownCamera, false),
        (ApiError::Status(400), ReadFailure::UnknownCamera, false),
        (
            ApiError::InvalidPathParam("id"),
            ReadFailure::UnknownCamera,
            false,
        ),
        (ApiError::Status(409), ReadFailure::NeedsRestart, false),
        (
            ApiError::Transport(TransportError::Network),
            ReadFailure::NoConnection,
            true,
        ),
        (ApiError::Status(503), ReadFailure::Unavailable, true),
        (ApiError::Status(500), ReadFailure::Unexpected, true),
        (ApiError::Decode, ReadFailure::Unexpected, true),
    ];
    let mut texts = std::collections::BTreeSet::new();
    for (error, failure, can_retry) in failures {
        assert_eq!(ReadFailure::from(&error), failure, "{error}");
        assert_eq!(failure.can_retry(), can_retry, "{error}");
        texts.insert(failure.text());
    }
    assert_eq!(texts.len(), 5);
    assert!(ReadFailure::UnknownCamera.text().contains("no camera"));
    assert!(ReadFailure::NoConnection.text().contains("No connection"));
}

#[test]
fn a_failed_read_keeps_what_was_shown_only_if_it_can_still_be_true() {
    let mut page = page();
    read(&mut page, Err(ReadFailure::NoConnection));
    assert_eq!(page.failure(), Some(ReadFailure::NoConnection));
    assert_eq!((page.mask(), page.is_on()), (Some(&mask()), Some(true)));
    assert!(page.can_press());
    read(&mut page, Ok(mask()));
    assert_eq!(page.failure(), None);
    for failure in [ReadFailure::UnknownCamera, ReadFailure::NeedsRestart] {
        read(&mut page, Err(failure));
        assert_eq!((page.mask(), page.is_on()), (None, None));
        assert_eq!((page.can_press(), page.next()), (false, Next::Nothing));
        assert!(!page.is_loading());
        read(&mut page, Ok(mask()));
    }
    let mut page = Page::default();
    read(&mut page, Err(ReadFailure::NoConnection));
    assert!(!page.is_loading());
    assert_eq!(page.next(), Next::Nothing, "the user decides");
}

#[test]
fn a_press_sends_the_other_position_and_everything_else_as_it_was_read() {
    let mut page = page();
    let expected = MotionMaskRequest {
        revision: "4-7".to_owned(),
        read_in_block: 3,
        filter: false,
        added: vec![Cell([0, 0]), Cell([31, 23])],
        removed: vec![Cell([5, 6])],
        locked: vec![Cell([7, 8])],
        not_watched: vec![Cell([9, 20]), Cell([10, 20])],
    };
    assert_eq!(page.press(), Some(expected.clone()));
    assert_eq!(
        serde_json::to_string(&expected).unwrap(),
        r#"{"revision":"4-7","read_in_block":3,"filter":false,"added":[[0,0],[31,23]],"removed":[[5,6]],"locked":[[7,8]],"not_watched":[[9,20],[10,20]]}"#
    );
    // On its way: the switch has not moved, and neither a press nor a read comes in between.
    assert_eq!((page.change_name(), page.is_on()), ("saving", Some(true)));
    assert_eq!(page.change_text(), "Switching off\u{2026}");
    assert_eq!((page.press(), page.can_press()), (None, false));
    assert_eq!((page.read_started(), page.next()), (None, Next::Nothing));

    page.press_ended(Ok(changed(false)), NOW + 1_000);
    assert_eq!((page.change_name(), page.is_on()), ("saved", Some(false)));
    assert_eq!(page.change_text(), "Saved: the filter is off.");
    assert!(!page.has_failed());
    assert_eq!(page.next(), Next::Nothing);
    let as_of = page.as_of(false);
    assert!(as_of.contains("12:00:01"), "{as_of}");

    let back = page.press().expect("the other way");
    assert_eq!((back.filter, back.revision.as_str()), (true, "4-8"));
    assert_eq!(page.change_text(), "Switching on\u{2026}");
    page.press_ended(Ok(changed(true)), NOW);
    assert_eq!(page.change_text(), "Saved: the filter is on.");

    // Saved, but the server cannot say more just now.
    let _ = page.press().expect("a request");
    page.press_ended(Ok(unknown(MaskState::Loading)), NOW);
    assert_eq!((page.change_name(), page.is_on()), ("saved", Some(false)));
}

#[test]
fn a_switch_that_is_not_known_cannot_be_pressed() {
    let missing: [fn(&mut MotionMaskDto); 7] = [
        |m| m.revision = None,
        |m| m.read_in_block = None,
        |m| m.filter = None,
        |m| m.added = None,
        |m| m.removed = None,
        |m| m.locked = None,
        |m| m.not_watched = None,
    ];
    for forget in missing {
        let mut answer = mask();
        forget(&mut answer);
        let mut page = Page::default();
        read(&mut page, Ok(answer));
        assert_eq!((page.press(), page.can_press()), (None, false));
        assert_eq!(page.change_name(), "none");
    }
    assert_eq!(Page::default().press(), None);
}

#[test]
fn a_refused_change_leaves_the_switch_and_says_why() {
    let again = "Not changed: the server cannot save it just now. Try again in a moment.";
    let refused = "Not changed: the server refused the request. Try again.";
    let other = "Not changed: the server did not accept the change.";
    let rows = [
        (503, Some("unavailable"), again),
        (
            403,
            Some("forbidden"),
            "Not changed: only an administrator can switch the filter.",
        ),
        (403, Some("csrf_failed"), refused),
        (403, None, refused),
        (
            400,
            None,
            "Not changed: the server did not accept the change. Reload the page and try again.",
        ),
        (413, None, other),
        (499, None, other),
    ];
    for (status, code, text) in rows {
        let mut page = pressed(ApiError::Status(status), code);
        assert_eq!(page.change_text(), text, "{status} {code:?}");
        assert_eq!((page.change_name(), page.has_failed()), ("refused", true));
        assert_eq!((page.is_on(), page.next()), (Some(true), Next::Nothing));
        assert!(page.press().is_some(), "it can be tried again");
    }
    let page = pressed(ApiError::Status(404), None);
    assert_eq!(page.failure(), Some(ReadFailure::UnknownCamera));
    assert_eq!((page.mask(), page.change_name()), (None, "none"));
}

#[test]
fn a_conflict_reads_the_newest_state_and_asks_again() {
    for code in ["outdated", "loading", "areas_unreadable", "other_view"] {
        let page = pressed(ApiError::Status(409), Some(code));
        assert_eq!((page.change_name(), page.next()), ("outdated", Next::Read));
        assert_eq!((page.is_on(), page.can_press()), (Some(true), false));
        assert!(page.change_text().starts_with("Not changed"));
    }
    let conflict = || pressed(ApiError::Status(409), Some("outdated"));

    // Somebody else changed an area: the question stands, with the new revision.
    let mut page = conflict();
    read(&mut page, Ok(changed(true)));
    assert_eq!(
        (page.change_name(), page.next()),
        ("ask-again", Next::Nothing)
    );
    assert_eq!(
        page.change_text(),
        "Not changed: this page was not up to date. It is now. Do you still want to switch the filter off? Then use the switch again."
    );
    let request = page.press().expect("the answer to the question");
    assert_eq!((request.filter, request.revision.as_str()), (false, "4-8"));

    // Somebody else switched it: there is nothing left to ask.
    let mut page = conflict();
    read(&mut page, Ok(changed(false)));
    assert_eq!(page.change_name(), "already-so");
    assert_eq!(
        page.change_text(),
        "The filter was switched off in the meantime."
    );

    // The server is not ready: it waits, and asks when it is. A lost connection does not end that either.
    let mut page = conflict();
    read(&mut page, Ok(unknown(MaskState::Loading)));
    assert_eq!(
        (page.change_name(), page.next()),
        ("outdated", Next::ReadLater)
    );
    assert_eq!(page.is_on(), Some(true), "as it was last known");
    read(&mut page, Err(ReadFailure::NoConnection));
    assert_eq!(
        (page.change_name(), page.next()),
        ("outdated", Next::ReadLater)
    );
    read(&mut page, Ok(mask()));
    assert_eq!(page.change_name(), "ask-again");

    // Without a connection it does not ask again and again without a pause.
    let mut page = conflict();
    read(&mut page, Err(ReadFailure::NoConnection));
    assert_eq!(
        (page.change_name(), page.next()),
        ("outdated", Next::ReadLater)
    );

    let mut page = conflict();
    read(&mut page, Ok(unknown(MaskState::AreasUnreadable)));
    assert_eq!(
        (page.change_name(), page.next()),
        ("no-effect", Next::Nothing)
    );

    let mut page = conflict();
    read(&mut page, Err(ReadFailure::NeedsRestart));
    assert_eq!((page.change_name(), page.next()), ("none", Next::Nothing));
}

/// The other direction has its own words.
#[test]
fn a_conflict_while_switching_on_asks_for_that() {
    let conflict = || {
        let mut page = Page::default();
        read(&mut page, Ok(changed(false)));
        assert!(page.press().expect("a request").filter);
        page.press_ended(Err(failure(ApiError::Status(409), Some("outdated"))), NOW);
        page
    };
    let mut page = conflict();
    read(&mut page, Ok(changed(false)));
    assert!(
        page.change_text()
            .contains("still want to switch the filter on?")
    );
    let mut page = conflict();
    read(&mut page, Ok(mask()));
    assert_eq!(
        page.change_text(),
        "The filter was switched on in the meantime."
    );
}

#[test]
fn a_change_without_an_answer_says_so_until_the_server_answers() {
    let unanswered = [
        (ApiError::Status(503), Some("not_known_yet")),
        (ApiError::Status(503), None),
        (ApiError::Status(500), None),
        (ApiError::Transport(TransportError::Network), None),
        (ApiError::Decode, None),
        (ApiError::TooLarge, None),
    ];
    for (error, code) in unanswered {
        let mut page = pressed(error.clone(), code);
        assert_eq!(page.change_name(), "unconfirmed", "{error}");
        assert!(page.change_text().contains("may still come"));
        assert_eq!((page.can_press(), page.has_failed()), (false, false));
        assert_eq!((page.is_on(), page.next()), (Some(true), Next::ReadLater));
        // The server waits for its store.
        for _ in 0..10 {
            read(&mut page, Ok(unknown(MaskState::Loading)));
            assert_eq!(
                (page.change_name(), page.next()),
                ("unconfirmed", Next::ReadLater)
            );
            assert_eq!(page.is_on(), Some(true), "as it was last known");
        }
        read(&mut page, Err(ReadFailure::NoConnection));
        assert_eq!(
            (page.change_name(), page.next()),
            ("unconfirmed", Next::ReadLater)
        );
        read(&mut page, Ok(changed(false)));
        assert_eq!((page.change_name(), page.is_on()), ("saved", Some(false)));
        assert_eq!(page.next(), Next::Nothing);
    }
}

/// The old state right after an unanswered change is no proof: the server may only begin with it. Later it is.
#[test]
fn a_change_had_no_effect_only_after_the_old_state_was_seen_for_long_enough() {
    let mut page = no_answer();
    for _ in 0..2 {
        read(&mut page, Ok(mask()));
        assert_eq!(
            (page.change_name(), page.next()),
            ("unconfirmed", Next::ReadLater)
        );
    }
    read(&mut page, Ok(mask()));
    assert_eq!((page.change_name(), page.has_failed()), ("no-effect", true));
    assert_eq!((page.next(), page.can_press()), (Next::Nothing, true));
    let waited = i64::from(POLL_MS) * i64::from(OLD_LOOKS);
    assert!(waited > 5_000, "longer than the server takes: {waited} ms");
    const {
        assert!(
            ANSWER_TIMEOUT_MS > 5_000,
            "and so is the wait for an answer"
        );
    };

    // Another revision with the old position: somebody has changed it since, so ours is over.
    let mut page = no_answer();
    read(&mut page, Ok(changed(true)));
    assert_eq!(page.change_name(), "no-effect");

    let mut page = no_answer();
    read(&mut page, Ok(unknown(MaskState::AreasUnreadable)));
    assert_eq!(
        (page.change_name(), page.next()),
        ("no-effect", Next::Nothing)
    );
}

#[test]
fn an_answer_that_was_asked_for_earlier_never_replaces_a_newer_one() {
    // A read before the press shows the old position after the change is saved.
    let mut page = page();
    let old = page.read_started().unwrap();
    let _ = page.press().unwrap();
    page.press_ended(Ok(changed(false)), NOW);
    assert!(!page.is_latest(old));
    assert!(!page.read_ended(old, Ok(mask()), NOW));
    assert_eq!((page.is_on(), page.change_name()), (Some(false), "saved"));
    // Nor does one that is overtaken by another read.
    let first = page.read_started().unwrap();
    let second = page.read_started().unwrap();
    assert!(page.is_latest(second));
    assert!(page.read_ended(second, Ok(changed(true)), NOW));
    assert!(!page.read_ended(first, Err(ReadFailure::UnknownCamera), NOW));
    assert_eq!((page.is_on(), page.failure()), (Some(true), None));
    // The answer of a press that is over is none.
    page.press_ended(Ok(changed(false)), NOW);
    assert_eq!(page.is_on(), Some(true));
}

#[test]
fn the_text_of_a_change_goes_when_the_switch_has_moved_since() {
    let saved = || {
        let mut page = page();
        let _ = page.press().unwrap();
        page.press_ended(Ok(changed(false)), NOW);
        page
    };
    let mut page = saved();
    read(&mut page, Ok(changed(false)));
    assert_eq!(page.change_name(), "saved");
    read(&mut page, Ok(unknown(MaskState::Loading)));
    assert_eq!(page.change_name(), "saved");
    read(&mut page, Ok(changed(true)));
    assert_eq!((page.change_name(), page.change_text()), ("none", ""));
}

#[test]
fn the_page_looks_again_only_while_something_is_under_way() {
    use MaskState as S;
    let states = [
        (S::Loading, None, true),
        (S::NotAnalysed, Some(NotAnalysed::WarmingUp), true),
        (S::NotAnalysed, Some(NotAnalysed::SourceDown), false),
        (S::AreasUnreadable, None, false),
        (S::Off, None, false),
        (S::TooLarge, None, false),
        (S::Learning, None, false),
        (S::Active, None, false),
    ];
    for (state, cause, looks_again) in states {
        let mut page = Page::default();
        assert_eq!(page.next(), Next::Nothing);
        read(
            &mut page,
            Ok(MotionMaskDto {
                state,
                cause,
                ..mask()
            }),
        );
        let (next, tells) = if looks_again {
            (Next::ReadLater, "This page updates by itself.")
        } else {
            (Next::Nothing, "Reload the page to update.")
        };
        assert_eq!(page.next(), next, "{state:?}");
        assert_eq!(
            page.as_of(false),
            format!("As of 2026-01-15 12:00:00 UTC. {tells}")
        );
    }
}

/// The page of a conflict: a slow read is under way, the press is refused, and the page reads again. Each answer that counts may
/// start one more read; the slow one does not count.
#[test]
fn two_reads_under_way_after_a_conflict_do_not_start_each_other_for_ever() {
    for slow_ends_first in [true, false] {
        let mut page = page();
        let slow = page.read_started().unwrap();
        let _ = page.press().unwrap();
        page.press_ended(Err(failure(ApiError::Status(409), Some("outdated"))), NOW);
        assert_eq!(page.next(), Next::Read);
        let newest = page.read_started().unwrap();
        let newer = MotionMaskDto {
            revision: Some("4-9".to_owned()),
            ..mask()
        };
        if slow_ends_first {
            assert!(!page.read_ended(slow, Ok(mask()), NOW), "nothing follows");
            assert_eq!(page.change_name(), "outdated");
        }
        assert!(page.is_latest(newest));
        assert!(page.read_ended(newest, Ok(newer), NOW));
        assert_eq!(
            (page.change_name(), page.next()),
            ("ask-again", Next::Nothing)
        );
        if !slow_ends_first {
            assert!(!page.read_ended(slow, Ok(mask()), NOW));
            assert_eq!(page.change_name(), "ask-again");
        }
    }
}

#[test]
fn a_hidden_page_does_not_look_again_and_looks_once_when_it_is_seen() {
    let mut page = page();
    assert!(!page.shown(), "no pause has ended");
    let wait = page.read_started().unwrap();
    assert!(page.wait_ended(wait, true));
    assert!(!page.shown());
    let wait = page.read_started().unwrap();
    assert!(!page.wait_ended(wait, false));
    assert!(page.shown());
    assert!(!page.shown(), "once");
    // What has begun since makes up for it already.
    let wait = page.read_started().unwrap();
    assert!(!page.wait_ended(wait, false));
    let newer = page.read_started().unwrap();
    assert!(!page.shown());
    assert!(!page.wait_ended(wait, true) && !page.wait_ended(wait, false));
    assert!(!page.shown());
    assert!(page.wait_ended(newer, true));
}

#[test]
fn a_retry_says_that_it_reads_until_it_has_ended() {
    let mut page = Page::default();
    let told = |page: &Page| (page.notice(), page.is_failure_told());
    let failed = ReadFailure::NoConnection;
    assert_eq!(told(&page), ("Loading\u{2026}", false));
    read(&mut page, Err(failed));
    assert_eq!(told(&page), (failed.text(), true));
    for (answer, then) in [
        (Err(failed), (failed.text(), true)),
        (Ok(mask()), ("", false)),
    ] {
        page.retry();
        assert_eq!(told(&page), ("Loading\u{2026}", false));
        assert_eq!(
            page.failure(),
            Some(failed),
            "the button stays, and the focus on it"
        );
        read(&mut page, answer);
        assert_eq!(told(&page), then);
    }
    // A press takes its place, and none begins while one is on its way.
    read(&mut page, Err(failed));
    page.retry();
    let _ = page.press().unwrap();
    assert_eq!(told(&page), (failed.text(), true));
    page.retry();
    assert_eq!(told(&page), (failed.text(), true));
}

#[test]
fn loading_that_lasts_says_what_to_do() {
    const LONG: i64 = 180_000;
    let mut page = Page::default();
    let mut at = |state, now| {
        let ticket = page.read_started().unwrap();
        page.read_ended(ticket, Ok(MotionMaskDto { state, ..mask() }), now);
        page.long_loading()
    };
    let loading = MaskState::Loading;
    assert_eq!(at(loading, NOW), None);
    assert_eq!(at(loading, NOW + LONG - 1), None);
    assert!(
        at(loading, NOW + LONG)
            .unwrap()
            .contains("restart the service")
    );
    assert_eq!(at(MaskState::Active, NOW + LONG), None);
    assert_eq!(at(loading, NOW + 2 * LONG), None, "it begins anew");
    assert_eq!(at(loading, NOW), None, "the clock was set back");
}

/// What was not looked at is not known to have gone on.
#[test]
fn the_time_in_which_the_page_was_hidden_or_offline_does_not_count_as_loading() {
    const LONG: i64 = 180_000;
    fn look(page: &mut Page, now: i64) -> bool {
        let ticket = page.read_started().unwrap();
        page.read_ended(ticket, Ok(unknown(MaskState::Loading)), now);
        page.long_loading().is_some()
    }
    let mut page = Page::default();
    assert!(!look(&mut page, NOW));
    let wait = page.read_started().unwrap();
    assert!(!page.wait_ended(wait, false));
    assert!(page.shown());
    assert!(!look(&mut page, NOW + LONG), "the first look since");
    assert!(!look(&mut page, NOW + 2 * LONG - 1));
    // Hidden and seen again within one pause: the page has looked all the time.
    assert!(!page.shown());
    assert!(look(&mut page, NOW + 2 * LONG));
    // Nor does the time without a connection.
    read(&mut page, Err(ReadFailure::NoConnection));
    assert_eq!(page.long_loading(), None);
    assert!(!look(&mut page, NOW + 3 * LONG));
    assert!(look(&mut page, NOW + 4 * LONG));
}

#[test]
fn only_an_admin_gets_the_switch() {
    assert!(may_switch("admin"));
    for role in ["viewer", "", "Admin", "admin ", "root"] {
        assert!(!may_switch(role), "{role:?}");
    }
}

/// Ruling 2 of #832: the areas belong to the live picture over which they lie, also after dusk.
#[test]
fn an_idle_page_reads_again_under_a_live_picture_and_when_it_is_seen_again() {
    const AGE: i64 = 180_000;
    let mut page = page();
    assert_eq!(page.read_at(), NOW);
    assert!(page.may_refresh());
    for (age, has_picture, is_visible, is_due) in [
        (AGE, true, true, true),
        (AGE - 1, true, true, false),
        (AGE, false, true, false),
        (AGE, true, false, false),
        // The clock was set back.
        (-AGE, true, true, true),
        (1 - AGE, true, true, false),
    ] {
        let is = page.is_due(NOW + age, has_picture, is_visible);
        assert_eq!(is, is_due, "{age} {has_picture} {is_visible}");
    }
    // A failure does not end it.
    read(&mut page, Err(ReadFailure::NoConnection));
    assert!(page.is_due(NOW + AGE, true, true));
    // What is under way goes on by itself.
    read(&mut page, Ok(unknown(MaskState::Loading)));
    assert!(!page.may_refresh() && !page.is_due(NOW + AGE, true, true));
    // Nothing is known, or there is no such camera.
    assert!(!Page::default().may_refresh());
    read(&mut page, Err(ReadFailure::UnknownCamera));
    assert!(!page.may_refresh() && !page.is_due(NOW + AGE, true, true));
}

mod areas {
    //! The editor in the page: what it stops, and what follows from each answer.

    use super::*;
    use crate::mask_areas::{CellSet, Mark};
    use crate::mask_edit::Editor;

    fn edited() -> Page {
        let mut page = page();
        page.edit_areas(CellSet::rectangle([1, 1], [2, 1]));
        page.change_areas(|e| e.mark(Some(Mark::Added)));
        assert!(page.has_unsaved_areas());
        page
    }

    fn refused(status: u16) -> CallFailure {
        CallFailure {
            error: ApiError::Status(status),
            code: None,
            retry_after: None,
        }
    }

    #[test]
    fn the_switch_and_the_editor_take_turns() {
        let mut page = page();
        assert!(page.can_edit_areas() && page.can_press());
        page.edit_areas(CellSet::default());
        assert!(!page.can_press() && page.press().is_none());
        assert!(!page.can_edit_areas());
        page.change_areas(Editor::toggle);
        page.edit_areas(CellSet::default());
        let selected = page.editor().map(|e| e.selection().len());
        assert_eq!(selected, Some(1), "it does not begin anew");
        page.close_editor();
        assert!(page.can_press() && page.editor().is_none());
        let _ = page.press().unwrap();
        assert!(!page.can_edit_areas());
        page.edit_areas(CellSet::default());
        assert!(page.editor().is_none());
        assert!(!Page::default().can_edit_areas());
    }

    /// Ruling 5: what the page reads by itself changes no mark.
    #[test]
    fn a_read_changes_nothing_of_what_is_edited() {
        let mut page = edited();
        let before = *page.editor().unwrap().areas().marks();
        assert!(page.may_refresh(), "it goes on reading");
        let mut newer = mask();
        newer.revision = Some("9-9".to_owned());
        newer.added = Some(Vec::new());
        read(&mut page, Ok(newer));
        assert_eq!(*page.editor().unwrap().areas().marks(), before);
        let (_, _, is_edited) = page.areas().unwrap();
        assert!(is_edited);
        read(&mut page, Ok(unknown(MaskState::Loading)));
        assert!(matches!(
            page.areas(),
            Some((View::Areas(_), MaskState::Loading, true))
        ));
        read(&mut page, Err(ReadFailure::NoConnection));
        assert!(page.has_unsaved_areas());
        // The camera is another one now.
        read(&mut page, Err(ReadFailure::NeedsRestart));
        assert!(page.editor().is_none() && !page.has_unsaved_areas());
    }

    #[test]
    fn a_save_overtakes_a_read_and_ends_the_editing() {
        let mut page = edited();
        let slow = page.read_started().unwrap();
        let sent = page.save_areas().unwrap();
        assert!(!page.read_ended(slow, Ok(mask()), NOW), "it is from before");
        assert_eq!(page.read_started(), None);
        page.retry();
        assert_eq!(page.notice(), "");
        assert_eq!(page.next(), Next::Nothing);
        page.close_editor();
        assert!(page.editor().is_some(), "it may still come");
        let mut stored = mask();
        (stored.added, stored.revision) = (Some(sent.added), Some("4-8".to_owned()));
        assert!(!page.has_saved_areas());
        page.areas_ended(Ok(stored.clone()), NOW + 1);
        assert!(page.editor().is_none() && page.has_saved_areas());
        assert_eq!((page.mask(), page.read_at()), (Some(&stored), NOW + 1));
        // An answer without a save means nothing.
        page.areas_ended(Err(refused(404)), NOW);
        assert!(page.mask().is_some());
        page.edit_areas(CellSet::default());
        assert!(!page.has_saved_areas());
        page.areas_ended(Err(refused(404)), NOW);
        assert!(page.editor().is_some());
    }

    #[test]
    fn a_conflict_is_read_at_once_and_a_lost_answer_after_a_pause() {
        let mut page = edited();
        let _ = page.save_areas().unwrap();
        page.areas_ended(Err(refused(409)), NOW);
        assert_eq!(page.next(), Next::Read);
        assert!(!page.may_refresh());
        read(&mut page, Err(ReadFailure::NoConnection));
        assert_eq!(page.next(), Next::ReadLater);
        read(&mut page, Ok(unknown(MaskState::Loading)));
        assert_eq!(page.next(), Next::ReadLater);
        let mut newer = mask();
        newer.revision = Some("9-9".to_owned());
        read(&mut page, Ok(newer));
        assert!(page.editor().unwrap().has_conflict());
        assert_eq!(page.next(), Next::Nothing);

        let mut page = edited();
        let sent = page.save_areas().unwrap();
        page.areas_ended(Err(refused(500)), NOW);
        assert_eq!(page.next(), Next::ReadLater);
        let mut stored = mask();
        (stored.added, stored.revision) = (Some(sent.added), Some("4-8".to_owned()));
        read(&mut page, Ok(stored));
        assert!(page.editor().is_none() && page.has_saved_areas());

        let mut page = edited();
        let _ = page.save_areas().unwrap();
        page.areas_ended(Err(refused(404)), NOW);
        assert_eq!(page.failure(), Some(ReadFailure::UnknownCamera));
        assert!(page.editor().is_none());
    }

    #[test]
    fn only_changes_are_kept_for_a_page_that_comes_back() {
        let mut page = page();
        page.edit_areas(CellSet::rectangle([1, 1], [1, 1]));
        assert_eq!(page.keep_editor(), None, "a selection is no change");
        let kept = edited().keep_editor().unwrap();
        let mut back = Page::default();
        back.resume_editor(kept);
        assert!(back.has_unsaved_areas());
        read(&mut back, Ok(mask()));
        assert!(back.has_unsaved_areas() && back.save_areas().is_some());
    }

    #[test]
    fn the_time_of_the_read_says_what_brings_something_newer() {
        let mut page = page();
        assert!(page.as_of(false).ends_with("Reload the page to update."));
        assert!(
            page.as_of(true)
                .ends_with("every few minutes while it shows the live picture.")
        );
        read(&mut page, Ok(unknown(MaskState::Loading)));
        assert!(page.as_of(true).ends_with("This page updates by itself."));
    }
}
