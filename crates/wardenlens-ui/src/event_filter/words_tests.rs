//! What the page says for every state, cause and number.

use super::*;
use crate::event_filter::tests::mask;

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
        let says_shown = ["very event", "very new event", "no event is hidden"]
            .iter()
            .any(|words| shown.text.contains(words));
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

/// What each of these sentences got wrong or left out before (review of #912).
#[test]
fn the_words_are_true_in_every_case_that_leads_to_a_state() {
    use MaskState as S;
    use NotAnalysed as N;
    let rows = [
        // Two causes: another format, and H.264 with B-frames.
        (
            S::NotAnalysed,
            Some(N::CodecUnsupported),
            "H.264 video without B-frames",
        ),
        (
            S::NotAnalysed,
            Some(N::CodecUnsupported),
            "is of another kind or has B-frames",
        ),
        // One comes back by itself, the other at the next start.
        (
            S::NotAnalysed,
            Some(N::DecoderFailed),
            "usually starts it again by itself",
        ),
        (
            S::NotAnalysed,
            Some(N::DecoderFailed),
            "restart the service",
        ),
        (
            S::AreasUnreadable,
            None,
            "The log of the service says why, and what to do.",
        ),
        // ADR 0017, residual risk 2; and 20 of a camera are kept.
        (
            S::Active,
            None,
            "In rare cases a person who stays in such a place can be hidden too.",
        ),
        (S::Active, None, "lists the latest"),
        // The other mode may have learned places, and so may this one if they are removed or locked.
        (S::Learning, None, "No such place is in use at the moment"),
        (S::Off, None, "What was hidden before stays hidden"),
    ];
    for (state, cause, words) in rows {
        let text = state_text(&MotionMaskDto {
            state,
            cause,
            ..mask()
        })
        .text;
        assert!(text.contains(words), "{words:?} is missing in {text:?}");
    }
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
        ("Hidden: only in an area you do not watch", "6"),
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

/// The page says it in every state, and never that it works when it does not.
#[test]
fn what_is_not_watched_is_told_with_what_follows_from_it() {
    use crate::api::types::Cell;
    let text = |state, cells: Option<u32>| {
        not_watched_text(&MotionMaskDto {
            state,
            not_watched: cells.map(|count| (0..count).map(|row| Cell([0, row])).collect()),
            ..mask()
        })
    };
    for state in [MaskState::Active, MaskState::Learning] {
        assert_eq!(
            text(state, Some(2)).unwrap(),
            "2 squares of the picture are not watched. Who moves only there is not reported, people neither."
        );
        assert_eq!((text(state, Some(0)), text(state, None)), (None, None));
    }
    assert_eq!(
        text(MaskState::TooLarge, Some(2)).unwrap(),
        "2 squares of the picture are not watched. That has no effect while the ignored areas are too large."
    );
    let off = text(MaskState::Off, Some(1)).unwrap();
    assert!(off.starts_with("1 square of the picture is not watched. That has no effect"));
    for state in [
        MaskState::NotAnalysed,
        MaskState::Loading,
        MaskState::AreasUnreadable,
    ] {
        let text = text(state, Some(3)).unwrap();
        assert!(text.contains("no effect while the video is not being checked"));
    }
}
