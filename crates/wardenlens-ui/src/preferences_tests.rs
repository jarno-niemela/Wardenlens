//! Tests of the preferences' limits, of the shared copy and of the form.

use super::*;
use crate::api::client::TransportError;

fn prefs(grid_max: u32, recap_speed: u32) -> Preferences {
    Preferences {
        grid_max,
        recap_speed,
        recent_motion_minutes: 10,
        tile_min_height: 180,
        tile_min_width: 320,
    }
}

fn form(saved: &Preferences) -> Form {
    let mut form = Form::default();
    form.rebase(saved);
    form
}

/// The limits are the server's: read from the source of `wardenlens_core::preferences`, which this crate may not depend on.
#[test]
fn the_limits_are_the_ones_the_server_enforces() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../wardenlens-core/src/preferences.rs");
    let source = std::fs::read_to_string(path).expect("the core's source");
    for field in Field::ALL {
        let name = format!("pub const {}_RANGE: ", field.name().to_uppercase());
        let line = source
            .lines()
            .find(|line| line.starts_with(&name))
            .unwrap_or_else(|| panic!("no {name} in the core"));
        let (low, high) = field.range();
        assert!(line.ends_with(&format!(" = ({low}, {high});")), "{line}");
    }
    // No field of the server is missing here.
    assert_eq!(source.matches("_RANGE: (").count(), Field::ALL.len());
}

#[test]
fn a_value_is_accepted_exactly_inside_its_range() {
    for field in Field::ALL {
        let (low, high) = field.range();
        for (value, good) in [
            (low - 1, false),
            (low, true),
            (high, true),
            (high + 1, false),
        ] {
            assert_eq!(
                field.parse(&value.to_string()),
                good.then_some(value),
                "{field:?} {value}"
            );
        }
        assert!(field.hint().ends_with(&format!(" {low} to {high}.")));
    }
}

#[test]
fn only_plain_decimal_digits_are_a_number() {
    for bad in [
        "",
        " ",
        "+4",
        "-4",
        "4.0",
        "4 5",
        "4e0",
        "0x4",
        "four",
        "\u{664}",
        "4294967300",
        "99999999999999999999",
    ] {
        assert_eq!(Field::GridMax.parse(bad), None, "{bad:?}");
    }
    for good in ["4", " 4 ", "04"] {
        assert_eq!(Field::GridMax.parse(good), Some(4), "{good:?}");
    }
}

#[test]
fn each_field_reads_and_writes_its_own_value() {
    let saved = Preferences {
        grid_max: 1,
        tile_min_width: 200,
        tile_min_height: 100,
        recent_motion_minutes: 5,
        recap_speed: 3,
    };
    let mut form = form(&saved);
    let shown: Vec<&str> = Field::ALL.iter().map(|f| form.text(*f)).collect();
    assert_eq!(shown, ["1", "200", "100", "5", "3"]);
    assert_eq!(form.values(), Some(saved));
    for (field, text) in Field::ALL.into_iter().zip(["2", "300", "150", "6", "4"]) {
        form.edit(field, text.to_owned());
    }
    assert_eq!(
        form.values(),
        Some(Preferences {
            grid_max: 2,
            tile_min_width: 300,
            tile_min_height: 150,
            recent_motion_minutes: 6,
            recap_speed: 4,
        })
    );
}

#[test]
fn one_wrong_field_is_named_and_stops_the_save() {
    for field in Field::ALL {
        let mut form = form(&prefs(8, 2));
        form.edit(field, "0".to_owned());
        assert_eq!(form.values(), None, "{field:?}");
        for other in Field::ALL {
            assert_eq!(form.error(other).is_some(), other == field, "{other:?}");
        }
    }
    let mut form = form(&prefs(8, 2));
    form.edit(Field::GridMax, "17".to_owned());
    assert_eq!(
        form.error(Field::GridMax).as_deref(),
        Some("Enter a whole number from 1 to 16.")
    );
}

#[test]
fn a_read_from_before_a_save_never_replaces_what_was_saved() {
    let mut shared = Shared::default();
    let before = shared.read_started();
    shared.read_answered(before, prefs(8, 2));
    assert_eq!(shared.saved(), Some(&prefs(8, 2)));

    let old = shared.read_started();
    assert!(shared.save_started());
    let during = shared.read_started();
    // Answers while the save is on its way: the read is older than the save.
    shared.read_answered(old, prefs(7, 2));
    assert_eq!(shared.saved(), Some(&prefs(8, 2)));
    shared.save_ended(Some(prefs(4, 2)));
    assert_eq!(shared.saved(), Some(&prefs(4, 2)));
    // Started during the save, so it may have read the old values.
    shared.read_answered(during, prefs(8, 2));
    assert_eq!(shared.saved(), Some(&prefs(4, 2)));

    let after = shared.read_started();
    shared.read_answered(after, prefs(5, 2));
    assert_eq!(shared.saved(), Some(&prefs(5, 2)));
}

#[test]
fn one_save_runs_at_a_time_and_a_failed_one_changes_nothing() {
    let mut shared = Shared::default();
    let ticket = shared.read_started();
    shared.read_answered(ticket, prefs(8, 2));
    assert!(!shared.saving());
    assert!(shared.save_started());
    assert!(shared.saving());
    assert!(!shared.save_started(), "a second save while one runs");
    shared.save_ended(None);
    assert!(!shared.saving());
    assert_eq!(shared.saved(), Some(&prefs(8, 2)));
    assert!(shared.save_started(), "a retry after a failure");
}

#[test]
fn new_saved_values_reach_the_untouched_fields_only() {
    let mut form = form(&prefs(8, 2));
    form.edit(Field::GridMax, "3".to_owned());
    form.rebase(&prefs(6, 5));
    assert_eq!(form.text(Field::GridMax), "3", "typed, so kept");
    assert_eq!(form.text(Field::RecapSpeed), "5", "untouched, so follows");
    // The base moved too: a field that matches the new saved value counts as untouched again.
    form.edit(Field::GridMax, "6".to_owned());
    form.rebase(&prefs(9, 5));
    assert_eq!(form.text(Field::GridMax), "9");
}

#[test]
fn the_status_tells_saving_saved_and_failed_apart() {
    let mut form = form(&prefs(8, 2));
    assert_eq!(form.status(false).attribute, "none");
    assert_eq!(form.status(true).attribute, "saving");
    form.edit(Field::GridMax, "4".to_owned());
    form.save_ended(&prefs(4, 2), Ok(()));
    assert_eq!(form.status(false).text, "Saved.");
    form.edit(Field::GridMax, "5".to_owned());
    assert_eq!(form.status(false).attribute, "none", "changed since");
    // The save of 5 ends after the user typed 6.
    form.edit(Field::GridMax, "6".to_owned());
    form.save_ended(&prefs(5, 2), Ok(()));
    let status = form.status(false);
    assert_eq!(status.attribute, "saved");
    assert!(status.text.contains("without the changes"), "{status:?}");
    form.save_ended(&prefs(6, 2), Err(SaveFailure::Unavailable));
    assert_eq!(form.status(false).attribute, "failed");
    assert_eq!(form.text(Field::GridMax), "6", "a failed save keeps it");
}

#[test]
fn a_failed_save_names_what_was_observed() {
    use SaveFailure::{NotStored, Other, Refused, Unavailable, Unconfirmed, Values};
    for (error, want) in [
        (ApiError::Status(422), Values),
        (ApiError::Status(403), Refused),
        (ApiError::Status(503), Unavailable),
        (ApiError::Transport(TransportError::Network), Unconfirmed),
        (ApiError::Decode, Unconfirmed),
        (ApiError::TooLarge, Unconfirmed),
        (ApiError::Status(500), Other),
        (ApiError::Encode, Other),
    ] {
        assert_eq!(SaveFailure::from_error(&error), want, "{error:?}");
    }
    let texts =
        [Values, Refused, Unavailable, Unconfirmed, NotStored, Other].map(SaveFailure::text);
    for (at, text) in texts.iter().enumerate() {
        assert_eq!(texts.iter().position(|t| t == text), Some(at), "{text}");
    }
    // Only the unconfirmed one does not claim that nothing was saved.
    assert!(!Unconfirmed.text().starts_with("Not saved"));
}

/// The user saves 5 over 8 and types the 8 back before the answer: whichever of the new saved values and the end of the save
/// reaches the form first, the 8 stays, the status is true and the untouched field follows.
#[test]
fn a_value_typed_back_during_its_save_stays_in_either_order() {
    let mut shared = known(&prefs(8, 2));
    let mut form = Form::default();
    form.follow(&shared);
    form.edit(Field::GridMax, "5".to_owned());
    let sent = form.values().expect("valid");
    assert!(shared.save_started());
    form.follow(&shared);
    form.edit(Field::GridMax, "8".to_owned());

    let mut rebased_first = form.clone();
    rebased_first.rebase(&sent);
    rebased_first.save_ended(&sent, Ok(()));
    let mut ended_first = form.clone();
    ended_first.save_ended(&sent, Ok(()));
    ended_first.rebase(&sent);
    shared.save_ended(Some(sent));
    form.follow(&shared);
    for (order, mut form) in [
        ("rebased first", rebased_first),
        ("ended first", ended_first),
        ("followed", form),
    ] {
        assert_eq!(form.text(Field::GridMax), "8", "{order}");
        assert!(
            form.status(false).text.contains("Save again to keep them"),
            "{order}"
        );
        assert_eq!(form.values(), Some(prefs(8, 2)), "{order}");
        form.rebase(&prefs(5, 7));
        assert_eq!(form.text(Field::GridMax), "8", "{order}");
        assert_eq!(form.text(Field::RecapSpeed), "7", "{order}: untouched");
    }
}

/// The same when no answer came and a read then finds the values stored after all.
#[test]
fn a_value_typed_back_during_an_unconfirmed_save_stays_when_a_read_finds_the_save() {
    let (mut shared, mut form) = saving(5);
    form.edit(Field::GridMax, "8".to_owned());
    shared.save_failed(prefs(5, 2), SaveFailure::Unconfirmed);
    form.follow(&shared);
    // Also when the read reaches the form without the result.
    let mut rebased = form.clone();
    rebased.rebase(&prefs(5, 2));
    assert_eq!(rebased.text(Field::GridMax), "8");
    read(&mut shared, &prefs(5, 2));
    form.follow(&shared);
    assert_eq!(form.text(Field::GridMax), "8");
    assert!(form.status(false).text.contains("Save again to keep them"));
}

fn read(shared: &mut Shared, answer: &Preferences) {
    let ticket = shared.read_started();
    shared.read_answered(ticket, answer.clone());
}

fn known(saved: &Preferences) -> Shared {
    let mut shared = Shared::default();
    read(&mut shared, saved);
    shared
}

/// 8 is saved, and the form has sent `grid_max` in its place.
fn saving(grid_max: u32) -> (Shared, Form) {
    let mut shared = known(&prefs(8, 2));
    let mut form = Form::default();
    form.follow(&shared);
    form.edit(Field::GridMax, grid_max.to_string());
    assert!(shared.save_started());
    form.follow(&shared);
    (shared, form)
}

/// The user left the page during the save and came back to a new form, before or after the save failed.
#[test]
fn a_form_made_after_the_save_started_reports_its_failure_and_offers_its_values() {
    for back_before_the_end in [true, false] {
        let (mut shared, _left) = saving(6);
        let mut form = Form::default();
        if back_before_the_end {
            form.follow(&shared);
            assert_eq!(form.text(Field::GridMax), "8", "nothing to offer yet");
            form.edit(Field::RecapSpeed, "7".to_owned());
        }
        shared.save_failed(prefs(6, 2), SaveFailure::Unavailable);
        form.follow(&shared);
        let status = form.status(false);
        assert_eq!(
            (status.attribute, status.text.as_str()),
            ("failed", SaveFailure::Unavailable.text())
        );
        assert_eq!(form.text(Field::GridMax), "6", "offered again");
        let speed = if back_before_the_end { 7 } else { 2 };
        assert_eq!(form.values(), Some(prefs(6, speed)), "typed since: kept");
        // Another look at the same state changes nothing: an edit since then is not undone and the failure is not repeated.
        form.edit(Field::GridMax, "8".to_owned());
        form.follow(&shared);
        assert_eq!(form.text(Field::GridMax), "8");
        assert_eq!(form.status(false).attribute, "none");
        // The next save clears it, for this form and for a later one.
        assert!(shared.save_started());
        let mut later = Form::default();
        later.follow(&shared);
        assert_eq!(later.status(false).attribute, "none");
        assert_eq!(later.text(Field::GridMax), "8");
        shared.save_ended(Some(prefs(8, speed)));
        let mut last = Form::default();
        last.follow(&shared);
        assert_eq!(last.status(false).attribute, "none", "nothing to report");
    }
}

/// Only what the user had changed is offered: another browser's change of another field, read since, is not undone.
#[test]
fn a_failed_save_offers_only_what_the_user_had_changed() {
    let (mut shared, _left) = saving(6);
    shared.save_failed(prefs(6, 2), SaveFailure::Unavailable);
    read(&mut shared, &prefs(8, 5));
    let mut form = Form::default();
    form.follow(&shared);
    assert_eq!(form.values(), Some(prefs(6, 5)));
}

#[test]
fn a_form_that_was_there_during_the_save_says_saved() {
    let (mut shared, mut form) = saving(6);
    let mut back = Form::default();
    back.follow(&shared);
    shared.save_ended(Some(prefs(6, 2)));
    for form in [&mut form, &mut back] {
        form.follow(&shared);
        assert_eq!(form.status(false).text, "Saved.");
        assert_eq!(form.text(Field::GridMax), "6");
    }
}

/// While a save runs the form says nothing about the one before it.
#[test]
fn a_new_save_takes_the_old_outcome_away() {
    let (mut shared, mut form) = saving(6);
    shared.save_ended(Some(prefs(6, 2)));
    form.follow(&shared);
    assert!(shared.save_started());
    form.follow(&shared);
    assert_eq!(form.status(false).attribute, "none");
}

/// A save without an answer is settled by the next read: stored after all, or not.
#[test]
fn a_read_settles_an_unconfirmed_save() {
    for (stored, attribute, text) in [
        (prefs(6, 2), "saved", "Saved."),
        (
            prefs(8, 2),
            "failed",
            "The server's answer did not arrive, and it has other values stored. Save again. Stored now: Most cameras in the \
             grid 8.",
        ),
    ] {
        let (mut shared, mut form) = saving(6);
        let during = shared.read_started();
        shared.save_failed(prefs(6, 2), SaveFailure::Unconfirmed);
        form.follow(&shared);
        assert_eq!(form.status(false).text, SaveFailure::Unconfirmed.text());
        // Asked before the save was given up, so it may not have seen it.
        shared.read_answered(during, prefs(8, 2));
        form.follow(&shared);
        assert_eq!(form.status(false).text, SaveFailure::Unconfirmed.text());
        read(&mut shared, &stored);
        form.follow(&shared);
        let status = form.status(false);
        assert_eq!((status.attribute, status.text.as_str()), (attribute, text));
        assert_eq!(form.text(Field::GridMax), "6");
        // The same answer again says nothing new; the save turning up later does.
        form.edit(Field::RecapSpeed, "3".to_owned());
        read(&mut shared, &stored);
        form.follow(&shared);
        assert_eq!(form.status(false).attribute, "none");
        read(&mut shared, &prefs(6, 2));
        form.follow(&shared);
        let late = if attribute == "saved" {
            "none"
        } else {
            "saved"
        };
        assert_eq!(form.status(false).attribute, late);
        assert!(shared.save_started(), "later saves work");
    }
    // With nothing left that differs there is no list.
    let (mut shared, mut form) = saving(6);
    form.edit(Field::GridMax, "8".to_owned());
    shared.save_failed(prefs(6, 2), SaveFailure::Unconfirmed);
    read(&mut shared, &prefs(8, 2));
    form.follow(&shared);
    assert_eq!(form.status(false).text, SaveFailure::NotStored.text());
}

/// A failure the server did answer is not judged again by a read; a read that ran beside that save is as good as any, as the
/// save changed nothing.
#[test]
fn a_read_does_not_change_a_definite_failure() {
    let (mut shared, mut form) = saving(6);
    let during = shared.read_started();
    shared.save_failed(prefs(6, 2), SaveFailure::Unavailable);
    shared.read_answered(during, prefs(9, 2));
    assert_eq!(shared.saved(), Some(&prefs(9, 2)));
    form.follow(&shared);
    assert_eq!(form.status(false).text, SaveFailure::Unavailable.text());
}

#[test]
fn a_field_follows_the_saved_value_however_its_number_was_written() {
    for text in ["04", " 4 ", "4"] {
        let mut shared = known(&prefs(8, 2));
        let mut form = Form::default();
        form.follow(&shared);
        form.edit(Field::GridMax, text.to_owned());
        assert!(shared.save_started());
        form.follow(&shared);
        shared.save_ended(Some(prefs(4, 2)));
        form.follow(&shared);
        assert_eq!(form.status(false).text, "Saved.", "{text:?}");
        read(&mut shared, &prefs(9, 2));
        form.follow(&shared);
        assert_eq!(form.text(Field::GridMax), "9", "{text:?}");
        // Typed without a save it is no change either.
        form.edit(Field::GridMax, format!("0{}", 9));
        read(&mut shared, &prefs(3, 2));
        form.follow(&shared);
        assert_eq!(form.text(Field::GridMax), "3", "{text:?}");
    }
}

/// A saved field is as before again: a later save of another field without an answer does not freeze it.
#[test]
fn a_saved_field_is_untouched_during_the_next_save() {
    let (mut shared, mut form) = saving(6);
    shared.save_ended(Some(prefs(6, 2)));
    form.follow(&shared);
    form.edit(Field::RecapSpeed, "3".to_owned());
    assert!(shared.save_started());
    form.follow(&shared);
    shared.save_failed(prefs(6, 3), SaveFailure::Unconfirmed);
    read(&mut shared, &prefs(9, 2));
    form.follow(&shared);
    assert_eq!(form.text(Field::GridMax), "9", "another browser's");
    assert_eq!(form.text(Field::RecapSpeed), "3", "typed");
}

#[test]
fn an_older_read_never_replaces_a_newer_one() {
    let mut shared = Shared::default();
    let slow = shared.read_started();
    let middle = shared.read_started();
    let fast = shared.read_started();
    shared.read_answered(middle, prefs(7, 2));
    assert_eq!(shared.saved(), Some(&prefs(7, 2)));
    shared.read_answered(slow, prefs(8, 2));
    assert_eq!(shared.saved(), Some(&prefs(7, 2)), "older");
    shared.read_answered(fast, prefs(6, 2));
    assert_eq!(shared.saved(), Some(&prefs(6, 2)), "newer");
    shared.read_answered(middle, prefs(7, 2));
    shared.read_answered(fast, prefs(5, 2));
    assert_eq!(shared.saved(), Some(&prefs(6, 2)), "each answers once");
}
