use serde_json::json;
use wardenlens_core::motion::Finding;

use super::super::event::Unjudged;
use super::super::labels::Label;
use super::super::reader::Cause;
use super::super::score::{Fate, Outcome, Score};

/// Only usual motion hides an event. Whatever stands in the way of a verdict is no filtered event.
#[test]
fn a_finding_is_filtered_or_shown_and_the_rest_is_unjudged() {
    for (result, expected) in [
        (Ok(Finding::UsualMotion), Fate::Filtered("usual_motion")),
        (Ok(Finding::MovedOutside), Fate::Shown("moved_outside")),
        (Ok(Finding::MuchLarger), Fate::Shown("much_larger")),
        (Ok(Finding::LightChange), Fate::Shown("light_change")),
        (Ok(Finding::NoEvidence), Fate::Shown("no_evidence")),
        (Err(Unjudged::Stopped), Fate::Unjudged("stopped")),
        (Err(Unjudged::NoVideo), Fate::Unjudged("no_video")),
        (
            Err(Unjudged::MissingFrames),
            Fate::Unjudged("missing_frames"),
        ),
        (
            Err(Unjudged::Lost(Cause::MissingFile)),
            Fate::Unjudged("missing_file"),
        ),
        (
            Err(Unjudged::Lost(Cause::DecoderFailed)),
            Fate::Unjudged("decoder_failed"),
        ),
    ] {
        assert_eq!(Fate::from(result), expected);
    }
}

#[test]
fn events_are_counted_by_label_and_by_what_became_of_them() {
    let mut score = Score::default();
    let usual = Fate::Filtered("usual_motion");
    let outside = Fate::Shown("moved_outside");
    for (count, label, fate) in [
        (3, Some(Label::Wind), usual),
        (1, Some(Label::Wind), Fate::Filtered("streak")),
        (1, Some(Label::Wind), outside),
        (1, Some(Label::Wind), Fate::Unjudged("missing_file")),
        (1, Some(Label::Streak), Fate::Filtered("streak")),
        (1, Some(Label::Nothing), usual),
        (1, Some(Label::ClothAndStreak), usual),
        (2, Some(Label::Light), Fate::Shown("light_change")),
        (1, Some(Label::Light), usual),
        (2, Some(Label::Real), outside),
        (1, Some(Label::Real), usual),
        (2, None, Fate::Unjudged("bad_label")),
    ] {
        for _ in 0..count {
            let id = "1".to_owned();
            // That of the wind event that is shown, and those of the light.
            let is_empty = matches!(fate, Fate::Shown(_)) && label != Some(Label::Real);
            let is_judged = !matches!(fate, Fate::Unjudged(_));
            let mask_cells = is_judged.then_some(u32::from(!is_empty));
            score.add(&Outcome {
                id,
                label,
                fate,
                mask_cells,
            });
        }
    }
    let row = |events, filtered, shown, unjudged| json!({"events": events, "filtered": filtered, "shown": shown, "unjudged": unjudged, "judged_with_empty_mask": 0});
    let none = json!({});
    let mut by_label = json!({
        "real": row(3, json!({"usual_motion": 1}), json!({"moved_outside": 2}), none.clone()),
        "wind": row(6, json!({"usual_motion": 3, "streak": 1}), json!({"moved_outside": 1}), json!({"missing_file": 1})),
        "streak": row(1, json!({"streak": 1}), none.clone(), none.clone()),
        "nothing": row(1, json!({"usual_motion": 1}), none.clone(), none.clone()),
        "cloth+streak": row(1, json!({"usual_motion": 1}), none.clone(), none.clone()),
        "light": row(3, json!({"usual_motion": 1}), json!({"light_change": 2}), none.clone()),
        "bad_entry": row(2, none.clone(), none, json!({"bad_label": 2})),
    });
    by_label["wind"]["judged_with_empty_mask"] = json!(1);
    by_label["light"]["judged_with_empty_mask"] = json!(2);
    let sum = |[events, filtered, left, unjudged, empty]: [u64; 5], share: f64, of_judged: f64| {
        json!({
            "events": events, "filtered": filtered, "left": left, "unjudged": unjudged,
            "judged_with_empty_mask": empty,
            "filtered_share": share, "filtered_share_of_judged": of_judged,
        })
    };
    let expected = json!({
        "by_label": by_label,
        "real": sum([3, 1, 2, 0, 0], 0.333, 0.333),
        // An event that was not judged counts as not filtered.
        "false_alarms": sum([12, 8, 3, 1, 3], 0.667, 0.727),
        "false_alarms_without_light": sum([9, 7, 1, 1, 1], 0.778, 0.875),
    });
    assert_eq!(score.json(), expected);
}

#[test]
fn an_event_is_told_with_its_result() {
    for (label, fate, mask_cells, expected) in [
        (
            Some(Label::Wind),
            Fate::Filtered("streak"),
            Some(16),
            json!({"event": "7", "label": "wind", "result": "filtered", "why": "streak", "mask_cells": 16}),
        ),
        (
            Some(Label::Real),
            Fate::Shown("wide_change"),
            Some(0),
            json!({"event": "7", "label": "real", "result": "shown", "why": "wide_change", "mask_cells": 0}),
        ),
        (
            None,
            Fate::Unjudged("bad_time"),
            None,
            json!({"event": "7", "label": null, "result": "unjudged", "why": "bad_time", "mask_cells": null}),
        ),
    ] {
        let id = "7".to_owned();
        let outcome = Outcome {
            id,
            label,
            fate,
            mask_cells,
        };
        assert_eq!(outcome.json(), expected);
    }
}
