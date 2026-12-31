//! What the page of the false-alarm filter says for every answer of the server, and what its switch does.

#![expect(
    clippy::expect_used,
    reason = "test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use super::*;
use crate::api::client::TransportError;
use crate::api::types::{Cell, FilteredDto};

const NOW: i64 = 1_768_478_400_000;

fn mask() -> MotionMaskDto {
    let of = |learned_cells, moved_cells, most_hours| ModeProgressDto {
        learned_cells,
        moved_cells,
        most_hours,
    };
    MotionMaskDto {
        state: MaskState::Active,
        cause: None,
        revision: Some("4-7".to_owned()),
        read_in_block: Some(3),
        filter: Some(true),
        added: Some(vec![Cell([0, 0]), Cell([31, 23])]),
        removed: Some(vec![Cell([5, 6])]),
        locked: Some(vec![Cell([7, 8])]),
        counts: CountsDto {
            since: Some(NOW),
            real: 1,
            none: 2_345,
            filtered: FilteredDto {
                usual_motion: 3,
                streak: 4,
                light_change: 5,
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
        read_in_block: None,
        filter: None,
        added: None,
        removed: None,
        locked: None,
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
    page.read_ended(ticket, answer, NOW);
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
fn every_state_and_every_cause_has_its_own_words() {
    use MaskState as S;
    use NotAnalysed as N;
    let mut seen = std::collections::BTreeSet::new();
    let causes = [
        (N::Disabled, "disabled", "Not working"),
        (N::NoSubStream, "no_sub_stream", "Not working"),
        (N::CodecUnsupported, "codec_unsupported", "Not working"),
        (N::SourceDown, "source_down", "Not working"),
        (N::DecoderMissing, "decoder_missing", "Not working"),
        (N::SandboxUnavailable, "sandbox_unavailable", "Not working"),
        (N::DecoderFailed, "decoder_failed", "Not working"),
        (N::WarmingUp, "warming_up", "Starting"),
    ];
    assert_eq!(causes.map(|(_, name, _)| name), NotAnalysed::VALUES);
    let states = [
        (S::Loading, "loading", "Getting ready"),
        (S::AreasUnreadable, "areas_unreadable", "Not working"),
        (S::NotAnalysed, "not_analysed", "Not working"),
        (S::Off, "off", "Off"),
        (S::TooLarge, "too_large", "Not filtering"),
        (S::Learning, "learning", "Learning"),
        (S::Active, "active", "Active"),
    ];
    assert_eq!(states.map(|(_, name, _)| name), MaskState::VALUES);
    let of_states = states.map(|(state, name, title)| (state, None, name, title));
    let of_causes = causes.map(|(cause, name, title)| (S::NotAnalysed, Some(cause), name, title));
    for (state, cause, name, title) in of_states.into_iter().chain(of_causes) {
        let shown = state_text(&MotionMaskDto {
            state,
            cause,
            ..mask()
        });
        assert_eq!((shown.name, shown.title), (name, title));
        assert!(seen.insert(shown.text), "{name} has a text of its own");
        // Only an active filter hides usual movement; every other text says that events are shown or not hidden.
        let says_shown =
            shown.text.contains("very event") || shown.text.contains("no event is hidden");
        assert_eq!(says_shown, state != S::Active, "{name}: {}", shown.text);
        // The words of the ADR are not those of the user, and no time is promised.
        let text = shown.text.to_lowercase();
        for word in [
            "mask",
            "cell",
            "decoder",
            "sandbox",
            "sub stream",
            "codec",
            "analys",
            "soon",
            "minute",
            "hour",
            "day",
        ] {
            assert!(!text.contains(word), "{name} says {word:?}");
        }
    }
    assert_eq!(seen.len(), 15);
}

#[test]
fn a_switch_that_is_off_is_told_beside_another_state() {
    let with = |state, filter| {
        also_off(&MotionMaskDto {
            state,
            filter,
            ..mask()
        })
    };
    let told = Some("The filter is also switched off.");
    assert_eq!(with(MaskState::NotAnalysed, Some(false)), told);
    assert_eq!(with(MaskState::NotAnalysed, Some(true)), None);
    assert_eq!(with(MaskState::NotAnalysed, None), None);
    assert_eq!(with(MaskState::Off, Some(false)), None, "said already");
}

fn progress(blocks: u32, hours: u32, slots: u32, day: [u32; 3]) -> ProgressDto {
    let of = |[learned_cells, moved_cells, most_hours]: [u32; 3]| ModeProgressDto {
        learned_cells,
        moved_cells,
        most_hours,
    };
    ProgressDto {
        blocks,
        hours,
        slots,
        day: of(day),
        infrared: of([0; 3]),
    }
}

#[test]
fn the_learning_is_told_in_the_sentences_of_the_design() {
    let first = "A place can be learned after 24 hours of video at the earliest.";
    let night =
        "In infrared, at night: nothing learned yet. Nothing else has moved often enough to count.";
    assert_eq!(
        progress_lines(None),
        ["It is not known how far the learning is."]
    );
    let watched = [
        ((0, 0, 0), "0 minutes of video watched.", true),
        ((0, 0, 11), "55 minutes of video watched.", true),
        ((0, 1, 11), "1 hour of video watched.", true),
        ((2, 7, 11), "23 hours of video watched.", true),
        ((3, 0, 0), "24 hours of video watched.", false),
        ((3, 7, 0), "31 hours of video watched.", false),
        ((125, 0, 0), "1,000 hours of video watched.", false),
        (
            (u32::MAX, u32::MAX, 0),
            "38,654,705,655 hours of video watched.",
            false,
        ),
    ];
    for ((blocks, hours, slots), text, is_early) in watched {
        let lines = progress_lines(Some(&progress(blocks, hours, slots, [0; 3])));
        assert_eq!(lines[0], text);
        assert_eq!(lines.contains(&first.to_owned()), is_early, "{text}");
        assert_eq!(lines.last().map(String::as_str), Some(night));
    }
    let by_day = [
        (
            [0, 0, 0],
            "By day: nothing learned yet. Nothing else has moved often enough to count.",
        ),
        (
            [1, 1, 1],
            "By day: 1 square learned. 1 more square has moved. The furthest has 1 of the 6 hours it needs.",
        ),
        (
            [12, 8, 5],
            "By day: 12 squares learned. 8 more squares have moved. The furthest has 5 of the 6 hours it needs.",
        ),
        (
            [0, 2, 6],
            "By day: nothing learned yet. 2 more squares have moved. The furthest has enough hours. It is learned with another hour of motion, if its first one is then about a day of video back.",
        ),
        (
            [0, 768, 336],
            "By day: nothing learned yet. 768 more squares have moved. The furthest has enough hours. It is learned with another hour of motion, if its first one is then about a day of video back.",
        ),
    ];
    for (numbers, text) in by_day {
        let lines = progress_lines(Some(&progress(3, 0, 0, numbers)));
        assert_eq!(lines, ["24 hours of video watched.", text, night]);
    }
}

/// Six hours in block 0 and a quiet block 3: the place is not learned by waiting, and one more hour does it. The numbers are
/// those of `six_hours_and_more_are_told_until_the_place_is_learned` in the core.
#[test]
fn enough_hours_are_not_called_learned_before_the_place_is_hit_again() {
    let enough = "The furthest has enough hours. It is learned with another hour of motion";
    for (blocks, hours) in [(0, 6), (3, 0), (3, 7)] {
        let lines = progress_lines(Some(&progress(blocks, hours, 0, [0, 1, 6])));
        let day = lines
            .iter()
            .find(|line| line.starts_with("By day"))
            .unwrap();
        assert!(
            day.contains("nothing learned yet") && day.contains(enough),
            "{day}"
        );
    }
    let lines = progress_lines(Some(&progress(4, 0, 0, [1, 0, 0])));
    assert_eq!(
        lines[1],
        "By day: 1 square learned. Nothing else has moved often enough to count."
    );
}

#[test]
fn the_counts_name_what_was_shown_and_why_the_others_were_hidden() {
    let facts: Vec<_> = count_facts(&mask().counts)
        .into_iter()
        .map(|fact| (fact.label, fact.value))
        .collect();
    let expected = [
        ("Shown: no false alarm", "1"),
        ("Hidden: movement that is usual here", "3"),
        (
            "Hidden: probably an insect or rain close to the camera",
            "4",
        ),
        ("Hidden: only the light changed", "5"),
        ("Shown: not judged, or in doubt", "2,345"),
    ];
    assert_eq!(facts, expected.map(|(label, n)| (label, n.to_owned())));
    // The same words as on a card of the Recent page.
    for (_, reason) in FilterReason::ALL {
        assert_eq!(hidden_label(reason), format!("Hidden: {}", reason.text()));
    }
    assert_eq!(
        since_text(&mask().counts),
        "Since the service started, 2026-01-15 12:00:00 UTC. An event is counted when it has ended."
    );
    let counts = CountsDto {
        since: None,
        ..mask().counts
    };
    assert_eq!(
        since_text(&counts),
        "Since the service started. An event is counted when it has ended."
    );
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
    };
    assert_eq!(page.press(), Some(expected.clone()));
    assert_eq!(
        serde_json::to_string(&expected).unwrap(),
        r#"{"revision":"4-7","read_in_block":3,"filter":false,"added":[[0,0],[31,23]],"removed":[[5,6]],"locked":[[7,8]]}"#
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
    assert!(page.as_of().contains("12:00:01"), "{}", page.as_of());

    let back = page.press().expect("the other way");
    assert_eq!((back.filter, back.revision.as_str()), (true, "4-8"));
    assert_eq!(page.change_text(), "Switching on\u{2026}");
    page.press_ended(Ok(changed(true)), NOW);
    assert_eq!(page.change_text(), "Saved: the filter is on.");
}

#[test]
fn a_switch_that_is_not_known_cannot_be_pressed() {
    let missing: [fn(&mut MotionMaskDto); 6] = [
        |m| m.revision = None,
        |m| m.read_in_block = None,
        |m| m.filter = None,
        |m| m.added = None,
        |m| m.removed = None,
        |m| m.locked = None,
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
        (400, None, other),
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
    page.read_ended(old, Ok(mask()), NOW);
    assert_eq!((page.is_on(), page.change_name()), (Some(false), "saved"));
    // Nor does one that is overtaken by another read.
    let first = page.read_started().unwrap();
    let second = page.read_started().unwrap();
    assert!(page.is_latest(second));
    page.read_ended(second, Ok(changed(true)), NOW);
    page.read_ended(first, Err(ReadFailure::UnknownCamera), NOW);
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
            page.as_of(),
            format!("As of 2026-01-15 12:00:00 UTC. {tells}")
        );
    }
}

#[test]
fn only_an_admin_gets_the_switch() {
    assert!(may_switch("admin"));
    for role in ["viewer", "", "Admin", "admin ", "root"] {
        assert!(!may_switch(role), "{role:?}");
    }
}
