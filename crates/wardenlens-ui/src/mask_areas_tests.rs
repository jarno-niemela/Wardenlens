//! The kinds of cells, the ignored part and its words.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::panic,
    reason = "test code outside #[test] fns; clippy.toml's in-test allowances do not reach it"
)]

use super::*;
use crate::api::types::{CountsDto, FilteredDto, LearnedAreaDto, LearnedDto};
use proptest::prelude::*;

fn list(cells: &[[u32; 2]]) -> Vec<Cell> {
    cells.iter().copied().map(Cell).collect()
}

fn set(cells: &[[u32; 2]]) -> CellSet {
    CellSet::of(&list(cells)).unwrap()
}

fn block(columns: std::ops::Range<u32>, rows: std::ops::Range<u32>) -> Vec<[u32; 2]> {
    rows.flat_map(|row| columns.clone().map(move |column| [column, row]))
        .collect()
}

fn area(cells: &[[u32; 2]]) -> LearnedAreaDto {
    LearnedAreaDto {
        cells: list(cells),
        new: false,
    }
}

/// Learned by day at the left, in infrared at the right, and one mark of each kind.
fn answer() -> MotionMaskDto {
    MotionMaskDto {
        mode: Some(MaskMode::Day),
        learned: LearnedDto {
            day: vec![area(&[[2, 2], [3, 2]]), area(&[[2, 10]])],
            infrared: vec![area(&[[30, 20]])],
        },
        added: Some(list(&[[10, 10]])),
        removed: Some(list(&[[11, 10]])),
        locked: Some(list(&[[9, 9], [3, 2]])),
        not_watched: Some(Vec::new()),
        columns: 32,
        rows: 24,
        state: MaskState::Active,
        cause: None,
        revision: None,
        view: None,
        read_in_block: None,
        filter: Some(true),
        counts: CountsDto {
            since: None,
            real: 0,
            none: 0,
            filtered: FilteredDto {
                usual_motion: 0,
                streak: 0,
                light_change: 0,
                not_watched: 0,
            },
        },
        progress: None,
    }
}

fn areas(answer: &MotionMaskDto) -> Areas {
    match View::of(answer) {
        View::Areas(areas) => *areas,
        other => panic!("{other:?}"),
    }
}

#[test]
fn cells_grow_to_their_neighbours_inside_the_picture() {
    assert_eq!(set(&[[5, 5]]).grown(), set(&block(4..7, 4..7)));
    assert_eq!(set(&[[0, 0]]).grown(), set(&block(0..2, 0..2)));
    assert_eq!(set(&[[31, 23]]).grown(), set(&block(30..32, 22..24)));
    assert_eq!(set(&[[31, 0]]).grown(), set(&block(30..32, 0..2)));
    assert_eq!(set(&[[0, 23]]).grown(), set(&block(0..2, 22..24)));
    assert_eq!(CellSet::default().grown(), CellSet::default());
}

proptest! {
    /// Against the rule itself: a cell is in the grown set if it touches one.
    #[test]
    fn growing_is_the_rule_of_the_eight_neighbours(cells in prop::collection::vec((0..COLUMNS, 0..ROWS), 0..12)) {
        let cells: Vec<[u32; 2]> = cells.into_iter().map(|(x, y)| [x, y]).collect();
        let touches = |[x, y]: [u32; 2]| cells.iter().any(|[a, b]| x.abs_diff(*a) <= 1 && y.abs_diff(*b) <= 1);
        let expected: Vec<_> = block(0..COLUMNS, 0..ROWS).into_iter().filter(|cell| touches(*cell)).collect();
        prop_assert_eq!(set(&cells).grown(), set(&expected));
    }

    #[test]
    fn runs_hold_every_cell_once(cells in prop::collection::vec((0..COLUMNS, 0..ROWS), 0..60)) {
        let cells: Vec<[u32; 2]> = cells.into_iter().map(|(x, y)| [x, y]).collect();
        let cells = set(&cells);
        let runs = cells.runs();
        let back: Vec<_> = runs.iter().flat_map(|run| block(run.from..run.to, run.row..run.row + 1)).collect();
        prop_assert_eq!(u32::try_from(back.len()).unwrap(), cells.len());
        prop_assert_eq!(set(&back), cells);
        // The longest possible: two of one row never touch.
        prop_assert!(runs.windows(2).all(|two| two[0].row != two[1].row || two[0].to < two[1].from));
    }
}

#[test]
fn the_marks_of_the_user_win_over_what_is_learned() {
    let areas = areas(&answer());
    assert_eq!(areas.cells(Kind::Added), set(&[[10, 10]]));
    assert_eq!(areas.cells(Kind::Removed), set(&[[11, 10]]));
    assert_eq!(areas.cells(Kind::Locked), set(&[[9, 9], [3, 2]]));
    // The locked one was learned as well, and its neighbours are still ignored because of it.
    assert_eq!(areas.cells(Kind::Learned), set(&[[2, 2], [2, 10]]));
    let mut around = block(1..5, 1..4);
    around.extend(block(1..4, 9..12));
    around.extend(block(9..12, 9..12));
    let others = [[2, 2], [3, 2], [2, 10], [10, 10], [11, 10], [9, 9]];
    around.retain(|cell| !others.contains(cell));
    assert_eq!(areas.cells(Kind::Around), set(&around));

    let ignored = areas.ignored(MaskMode::Day);
    let of_kinds = [Kind::Learned, Kind::Around, Kind::Added].map(|kind| areas.cells(kind));
    let all = of_kinds
        .iter()
        .fold(CellSet::default(), |all, of| all.union(of));
    assert_eq!(ignored, all, "the ignored part is what is shown as such");
    let sum: u32 = Kind::ALL.iter().map(|kind| areas.cells(*kind).len()).sum();
    let distinct = all
        .union(&areas.marks.removed)
        .union(&areas.marks.locked)
        .len();
    assert_eq!(sum, distinct, "no cell has two kinds");
}

/// The formula of the ADR: what is not watched is never ignored, and what was learned there does not grow into what is watched.
/// An added area does, up to it.
#[test]
fn what_is_not_watched_is_a_kind_of_its_own() {
    let road = block(0..32, 1..4);
    let mut mask = MotionMaskDto {
        added: Some(list(&[[10, 4]])),
        removed: Some(Vec::new()),
        locked: Some(Vec::new()),
        not_watched: Some(list(&road)),
        ..answer()
    };
    mask.learned.day.truncate(1); // at [2, 2] and [3, 2], in the road
    mask.learned.day[0].cells.push(Cell([2, 3])); // and at its edge
    let areas = areas(&mask);
    assert_eq!(areas.cells(Kind::NotWatched), set(&road));
    assert_eq!(areas.cells(Kind::Learned), CellSet::default());
    assert_eq!(areas.ignored(MaskMode::Day), set(&block(9..12, 4..6)));
    assert_eq!(areas.kind_at([2, 2]), Some(Kind::NotWatched));
    assert_eq!(areas.marks().watched(), 768 - 96);
    let (kind, line) = areas.words().legend.remove(0);
    assert_eq!(
        (kind, line.as_str()),
        (
            Kind::NotWatched,
            "96 squares, at the top left, at the top and at the top right"
        )
    );
    assert!(kind.meaning().contains("people neither") && kind.meaning().contains("Recording"));
    mask.not_watched = Some(list(&[[32, 1]]));
    assert_eq!(View::of(&mask), View::CannotBeShown);
}

#[test]
fn the_learned_cells_of_the_mode_in_use_are_shown() {
    let learned = |mode| {
        let areas = areas(&MotionMaskDto { mode, ..answer() });
        (areas.mode(), areas.cells(Kind::Learned))
    };
    let day = set(&[[2, 2], [2, 10]]);
    assert_eq!(learned(None), (MaskMode::Day, day));
    assert_eq!(learned(Some(MaskMode::Day)), (MaskMode::Day, day));
    let night = (MaskMode::Infrared, set(&[[30, 20]]));
    assert_eq!(learned(Some(MaskMode::Infrared)), night);
    let texts = [None, Some(MaskMode::Day), Some(MaskMode::Infrared)]
        .map(|mode| areas(&MotionMaskDto { mode, ..answer() }).mode_text(1_768_478_400_000));
    assert!(
        texts
            .iter()
            .all(|t| t.starts_with("At 2026-01-15 12:00:00 UTC the camera"))
    );
    assert!(texts[0].contains("not sent"));
    assert!(texts[1].ends_with("learned by day is shown."));
    assert!(texts[2].ends_with("learned in infrared is shown."));
}

#[test]
fn a_grid_that_the_page_does_not_know_is_not_drawn() {
    type Change = fn(&mut MotionMaskDto);
    let strange: [(&str, Change); 11] = [
        ("wider", |m| m.columns = 33),
        ("narrower", |m| m.columns = 31),
        ("empty", |m| m.columns = 0),
        ("higher", |m| m.rows = 25),
        ("turned", |m| (m.columns, m.rows) = (24, 32)),
        ("huge", |m| m.rows = u32::MAX),
        ("a learned column", |m| {
            m.learned.day[0].cells.push(Cell([32, 0]));
        }),
        ("a learned row", |m| {
            m.learned.infrared[0].cells.push(Cell([0, 24]));
        }),
        ("an added one", |m| m.added = Some(list(&[[u32::MAX, 0]]))),
        ("a removed one", |m| {
            m.removed = Some(list(&[[0, u32::MAX]]));
        }),
        ("a locked one", |m| m.locked = Some(list(&[[32, 24]]))),
    ];
    for (name, change) in strange {
        let mut answer = answer();
        change(&mut answer);
        assert_eq!(View::of(&answer), View::CannotBeShown, "{name}");
    }
    assert!(
        View::CannotBeShown
            .text()
            .starts_with("The areas cannot be shown")
    );
}

#[test]
fn what_is_not_known_is_said_and_unreadable_marks_leave_what_is_learned() {
    let loading = MotionMaskDto {
        state: MaskState::Loading,
        ..answer()
    };
    assert_eq!(View::of(&loading), View::NotKnown);
    assert!(View::NotKnown.text().contains("still finding out"));
    let unreadable = MotionMaskDto {
        state: MaskState::AreasUnreadable,
        added: None,
        removed: None,
        locked: None,
        not_watched: None,
        ..answer()
    };
    let shown = areas(&unreadable);
    assert_eq!(shown.cells(Kind::Learned), set(&[[2, 2], [3, 2], [2, 10]]));
    for kind in [Kind::Added, Kind::Removed, Kind::Locked] {
        assert_eq!(
            (shown.cells(kind), shown.line(kind)),
            (CellSet::default(), None)
        );
    }
    assert_eq!(View::Areas(Box::new(shown)).text(), "");
}

#[test]
fn every_state_says_whether_the_areas_are_used() {
    use MaskState as S;
    let states = [
        S::AreasUnreadable,
        S::NotAnalysed,
        S::Off,
        S::TooLarge,
        S::Learning,
        S::Active,
    ];
    let texts: std::collections::BTreeSet<_> = states.map(use_text).into();
    assert_eq!(texts.len(), states.len());
    for state in states {
        let starts = match state {
            S::Active => "Used now",
            S::Learning => "Nothing is ignored at the moment",
            _ => "Not used now",
        };
        assert!(use_text(state).starts_with(starts), "{state:?}");
    }
    assert_eq!(use_text(S::Loading), "", "there is nothing to speak of");
}

/// Only the learned cells of `cells`, by day.
fn learned(cells: &[[u32; 2]]) -> Areas {
    areas(&MotionMaskDto {
        learned: LearnedDto {
            day: vec![area(cells)],
            infrared: Vec::new(),
        },
        added: Some(Vec::new()),
        removed: Some(Vec::new()),
        locked: Some(Vec::new()),
        ..answer()
    })
}

/// The summary of both modes.
fn both(areas: &Areas) -> [String; 2] {
    areas.words().summary.try_into().unwrap()
}

#[test]
fn the_summary_says_how_large_the_ignored_part_is_and_where() {
    let [day, night] = both(&areas(&answer()));
    // 11 + 9 + 7 cells of 768.
    assert_eq!(
        day,
        "By day: the ignored areas cover about 4 % of the picture, on the left and at the top left."
    );
    assert_eq!(
        night,
        "In infrared, at night: the ignored areas cover about 2 % of the picture, at the bottom right and on the left."
    );
    let [day, night] = both(&learned(&[[0, 0]]));
    assert_eq!(
        day,
        "By day: the ignored areas cover about 1 % of the picture, at the top left."
    );
    assert_eq!(night, "In infrared, at night: no ignored areas.");
}

#[test]
fn more_than_a_quarter_is_warned_of() {
    let warning = "so nothing is hidden as usual movement";
    // 16 x 12 cells after growing: exactly a quarter.
    let [day, _] = both(&learned(&block(0..15, 0..11)));
    assert!(
        day.contains("about 25 %") && !day.contains(warning),
        "{day}"
    );
    let mut cells = block(0..15, 0..11);
    cells.push([15, 0]);
    let [day, _] = both(&learned(&cells));
    assert!(
        day.contains("about 25 %") && day.ends_with("usual movement."),
        "{day}"
    );
    assert!(day.contains(warning), "{day}");
    // One cell more than a quarter, and then a quarter again.
    for (locked, is_too_large) in [(vec![[16, 0]], true), (vec![[16, 0], [16, 1]], false)] {
        let of_these = MotionMaskDto {
            learned: LearnedDto {
                day: vec![area(&cells)],
                infrared: Vec::new(),
            },
            added: None,
            removed: None,
            locked: Some(list(&locked)),
            ..answer()
        };
        let [day, _] = both(&areas(&of_these));
        assert_eq!(day.contains(warning), is_too_large, "{day}");
    }
}

#[test]
fn a_share_is_rounded_and_never_called_nothing() {
    let shares = [
        (1, "less than 1 %"),
        (3, "less than 1 %"),
        (4, "about 1 %"),
        (11, "about 1 %"),
        (12, "about 2 %"),
        (768, "about 100 %"),
    ];
    for (count, text) in shares {
        assert_eq!(share(count), text, "{count}");
    }
}

#[test]
fn the_nine_parts_of_the_picture_have_their_names() {
    let corners = [
        ([0, 0], "at the top left"),
        ([10, 7], "at the top left"),
        ([11, 7], "at the top"),
        ([21, 0], "at the top"),
        ([22, 0], "at the top right"),
        ([0, 8], "on the left"),
        ([16, 12], "in the middle"),
        ([31, 15], "on the right"),
        ([0, 16], "at the bottom left"),
        ([16, 23], "at the bottom"),
        ([31, 23], "at the bottom right"),
    ];
    for (cell, name) in corners {
        assert_eq!(place(&set(&[cell])), name, "{cell:?}");
    }
    assert_eq!(place(&CellSet::default()), "");
    let two = [[0, 0], [31, 23]];
    assert_eq!(place(&set(&two)), "at the top left and at the bottom right");
    let three = [[0, 0], [31, 23], [30, 23], [16, 12]];
    let text = "at the bottom right, at the top left and in the middle";
    assert_eq!(place(&set(&three)), text);
    let all = set(&block(0..COLUMNS, 0..ROWS));
    assert_eq!(place(&all), "in many places");
    // Four parts: three with over half of the cells, then with just half.
    let four = [[0, 0], [1, 0], [16, 0], [31, 0], [0, 12]];
    let text = "at the top left, at the top and at the top right";
    assert_eq!(place(&set(&four)), text, "a rest of a fifth");
    assert_eq!(place(&set(&four[1..])), format!("mostly {text}"));
    let five = [[0, 0], [16, 0], [31, 0], [0, 12], [16, 12]];
    assert_eq!(
        place(&set(&five)),
        format!("mostly {text}"),
        "three of five"
    );
    let half = [[0, 0], [16, 0], [31, 0], [0, 12], [16, 12], [31, 12]];
    assert_eq!(place(&set(&half)), "in many places");
    // A rest of a fifth is not named, a larger one is.
    assert_eq!(
        place(&set(&[[0, 0], [1, 0], [2, 0], [3, 0], [31, 23]])),
        "at the top left"
    );
    let text = "at the top left and at the bottom right";
    assert_eq!(place(&set(&[[0, 0], [1, 0], [2, 0], [31, 23]])), text);
}

#[test]
fn the_legend_names_the_kinds_that_there_are() {
    let shown = areas(&MotionMaskDto {
        not_watched: Some(list(&[[31, 23]])),
        ..answer()
    });
    let lines = Kind::ALL.map(|kind| shown.line(kind).unwrap());
    assert_eq!(lines[0], "1 square, at the bottom right");
    assert_eq!(lines[1], "2 squares, at the top left and on the left");
    assert_eq!(lines[3], "1 square, on the left");
    assert_eq!(lines[5], "2 squares, at the top left and on the left");
    for of in [Kind::name, Kind::label, Kind::meaning] {
        let words: std::collections::BTreeSet<_> = Kind::ALL.map(of).into();
        assert_eq!(words.len(), 6);
    }
    let empty = learned(&[]);
    assert!(Kind::ALL.iter().all(|kind| empty.line(*kind).is_none()));
}

/// Every combination of what can be there: "nothing" is said only of what is known to be nothing.
#[test]
fn nothing_is_said_to_be_missing_that_is_there_or_not_known() {
    const NOTHING: &str = "There are no areas yet: nothing is learned, and none was set by hand.";
    let modes = [None, Some(MaskMode::Day), Some(MaskMode::Infrared)];
    for case in 0..192_usize {
        let which = case / 48;
        let [day, night, marked, unreadable] = [1, 2, 4, 8].map(|bit| case & bit != 0);
        let mode = modes[(case >> 4) % 3];
        let marks =
            |is_there: bool| (!unreadable).then(|| list(if is_there { &[[20, 20]] } else { &[] }));
        let of = |is_there: bool, cell| Vec::from_iter(is_there.then(|| area(&[cell])));
        let words = areas(&MotionMaskDto {
            mode,
            state: if unreadable {
                MaskState::AreasUnreadable
            } else {
                MaskState::Learning
            },
            learned: LearnedDto {
                day: of(day, [2, 2]),
                infrared: of(night, [30, 20]),
            },
            added: marks(marked && which == 0),
            removed: marks(marked && which == 1),
            locked: marks(marked && which == 2),
            not_watched: marks(marked && which == 3),
            ..answer()
        })
        .words();
        let has_marks = marked && !unreadable;
        let is_infrared = mode == Some(MaskMode::Infrared);
        let is_shown = has_marks || if is_infrared { night } else { day };
        assert_eq!(words.legend.is_empty(), !is_shown, "{case}");
        let empty = match (is_shown, unreadable || day || night) {
            (true, _) => "",
            (false, false) => NOTHING,
            (false, true) if is_infrared => "Nothing is learned in infrared yet.",
            (false, true) => "Nothing is learned by day yet.",
        };
        assert_eq!(words.empty, empty, "{case}");
        if empty == NOTHING {
            assert_eq!(words.summary, [""; 0]);
            continue;
        }
        let [by_day, at_night] = words.summary.try_into().unwrap();
        for (line, name, is_learned) in [
            (by_day, "By day", day),
            (at_night, "In infrared, at night", night),
        ] {
            let is = match (unreadable, is_learned) {
                (false, _) if has_marks && which == 0 => ": the ignored areas cover about ",
                (false, false) => ": no ignored areas.",
                (false, true) => ": the ignored areas cover about 1 % of the picture, ",
                (true, false) => ": nothing is learned yet.",
                (true, true) => {
                    ": what is learned covers, with what lies around it, about 1 % of the picture, "
                }
            };
            assert!(line.starts_with(&format!("{name}{is}")), "{case}: {line}");
        }
    }
}

/// A door that was locked may lie inside: whether it is too large to be used is not known then.
#[test]
fn an_unreadable_mask_is_not_called_too_large() {
    let large = MotionMaskDto {
        learned: LearnedDto {
            day: vec![area(&block(0..20, 0..20))],
            infrared: Vec::new(),
        },
        added: None,
        removed: None,
        locked: None,
        not_watched: None,
        state: MaskState::AreasUnreadable,
        ..answer()
    };
    let [day, _] = both(&areas(&large));
    assert!(!day.contains("quarter"), "{day}");
}

#[test]
fn a_rectangle_has_any_two_corners_and_ends_at_the_edge() {
    let all = CellSet::rectangle([2, 5], [4, 6]);
    assert_eq!(all, set(&block(2..5, 5..7)));
    assert_eq!(CellSet::rectangle([4, 5], [2, 6]), all);
    assert_eq!(CellSet::rectangle([2, 6], [4, 5]), all);
    assert_eq!(
        CellSet::rectangle([30, 22], [99, 99]),
        set(&block(30..32, 22..24))
    );
    assert!(all.contains([2, 5]) && !all.contains([1, 5]) && !all.contains([2, 4]));
    assert!(!all.contains([99, 5]) && !all.contains([2, 99]));
    assert_eq!(all.intersection(&set(&[[2, 5], [9, 9]])), set(&[[2, 5]]));
    assert_eq!(all.list(), list(&block(2..5, 5..7)));
}

#[test]
fn a_cell_is_told_as_it_is_drawn() {
    let shown = areas(&answer());
    for (cell, kind) in [
        ([2, 2], Some(Kind::Learned)),
        ([1, 1], Some(Kind::Around)),
        ([10, 10], Some(Kind::Added)),
        ([11, 10], Some(Kind::Removed)),
        ([3, 2], Some(Kind::Locked)),
        ([20, 2], None),
    ] {
        assert_eq!(shown.kind_at(cell), kind, "{cell:?}");
    }
    assert_eq!(place_of([0, 0]), "at the top left");
    assert_eq!(place_of([31, 23]), "at the bottom right");
}
