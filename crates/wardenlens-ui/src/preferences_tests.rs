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
    use SaveFailure::{Other, Refused, Unavailable, Unconfirmed, Values};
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
    let texts = [Values, Refused, Unavailable, Unconfirmed, Other].map(SaveFailure::text);
    for (at, text) in texts.iter().enumerate() {
        assert_eq!(texts.iter().position(|t| t == text), Some(at), "{text}");
    }
    // Only the unconfirmed one does not claim that nothing was saved.
    assert!(!Unconfirmed.text().starts_with("Not saved"));
}
