//! The place of the grid and of its cells, for pictures and boxes of every shape.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use super::*;
use crate::api::types::Cell;

fn set(cells: &[[u32; 2]]) -> CellSet {
    let cells: Vec<Cell> = cells.iter().copied().map(Cell).collect();
    CellSet::of(&cells).unwrap()
}

fn place(left: u32, top: u32, width: u32, height: u32) -> Place {
    Place {
        left,
        top,
        width,
        height,
    }
}

#[test]
fn the_grid_lies_on_the_picture_and_not_on_the_bars() {
    let rows = [
        // The same shape, larger and smaller.
        ([640, 360], [1920, 1080], place(0, 0, 640, 360)),
        ([1280, 720], [320, 180], place(0, 0, 1280, 720)),
        // Bars left and right.
        ([640, 360], [640, 480], place(80, 0, 480, 360)),
        ([640, 360], [1080, 1920], place(218, 0, 203, 360)),
        // Bars above and below.
        ([640, 480], [1920, 1080], place(0, 60, 640, 360)),
        ([312, 176], [2560, 720], place(0, 44, 312, 88)),
        // An odd rest.
        ([101, 50], [2, 1], place(0, 0, 100, 50)),
        // Very small, very large, extreme.
        ([1, 1], [1920, 1080], place(0, 0, 1, 1)),
        ([16, 9], [4, 3], place(2, 0, 12, 9)),
        (
            [16_384, 16_384],
            [u32::MAX, u32::MAX],
            place(0, 0, 16_384, 16_384),
        ),
        ([100, 100], [u32::MAX, 1], place(0, 50, 100, 0)),
        ([100, 100], [1, u32::MAX], place(50, 0, 0, 100)),
        ([0, 0], [1920, 1080], place(0, 0, 0, 0)),
        // The size of the picture is not known yet, or half of it.
        ([640, 360], [0, 0], place(0, 0, 640, 360)),
        ([640, 360], [0, 480], place(0, 0, 640, 360)),
        ([640, 360], [640, 0], place(0, 0, 640, 360)),
    ];
    for ([width, height], picture, expected) in rows {
        let found = place_in(Viewport::new(width, height), picture);
        assert_eq!(found, expected, "{picture:?} in {width}x{height}");
    }
}

/// The corners of the grid are the corners of the picture, the cells share their edges, and none is further than half a pixel
/// from its place, at every size.
#[test]
fn the_cells_cover_the_picture_without_gaps_or_overlaps() {
    for length in (1..=400).chain([719, 1_080, 1_921, 16_384]) {
        for count in [COLUMNS, ROWS] {
            let spans: Vec<_> = (0..count).map(|n| span(n, n + 1, count, length)).collect();
            assert!(
                spans
                    .iter()
                    .all(|[begin, end]| begin < end && *end <= length)
            );
            assert_eq!((spans[0][0], spans.last().unwrap()[1]), (0, length));
            if length < count {
                continue;
            }
            assert!(spans.windows(2).all(|two| two[0][1] == two[1][0]));
            for (index, [begin, _]) in (0..count).zip(spans) {
                let off = (begin * count).abs_diff(index * length);
                assert!(2 * off <= count, "{index} of {count} on {length}");
            }
        }
    }
}

#[test]
fn a_path_draws_each_run_of_cells_once() {
    let at = place(80, 60, 320, 240);
    assert_eq!(path(&CellSet::default(), at), "");
    assert_eq!(path(&set(&[[0, 0]]), at), "M0 0H10V10H0Z");
    assert_eq!(path(&set(&[[31, 23]]), at), "M310 230H320V240H310Z");
    assert_eq!(
        path(&set(&[[3, 1], [4, 1], [6, 1], [3, 2]]), at),
        "M30 10H50V20H30ZM60 10H70V20H60ZM30 20H40V30H30Z"
    );
    // As small as a stamp a cell is still one pixel.
    assert_eq!(
        path(&set(&[[31, 23]]), place(0, 0, 10, 10)),
        "M9 9H10V10H9Z"
    );
    for nothing in [place(0, 0, 0, 10), place(0, 0, 10, 0)] {
        assert_eq!(path(&set(&[[1, 1]]), nothing), "");
    }
}

#[test]
fn the_patterns_are_larger_where_a_cell_has_room_for_them() {
    let rows = [
        (0, "scale(1)"),
        (156, "scale(1)"),
        (215, "scale(1)"),
        (216, "scale(1.5)"),
        (540, "scale(1.5)"),
    ];
    for (height, scale) in rows {
        assert_eq!(pattern_scale(place(0, 0, 278, height)), scale, "{height}");
    }
}

#[test]
fn the_picture_is_told_until_it_is_there() {
    use Status as S;
    let waiting = Picture::default();
    assert_eq!(waiting, Picture::Waiting);
    let rows = [
        (waiting, S::Connecting, Picture::Waiting),
        (waiting, S::Playing, Picture::Shown),
        (waiting, S::Retrying, Picture::Lost),
        (waiting, S::Failed, Picture::Refused),
        // The text does not flicker with every attempt.
        (Picture::Lost, S::Connecting, Picture::Lost),
        (Picture::Lost, S::Playing, Picture::Shown),
        (Picture::Shown, S::Connecting, Picture::Waiting),
        (Picture::Shown, S::Retrying, Picture::Lost),
        (Picture::Shown, S::Stopped, Picture::Waiting),
        (Picture::Lost, S::Stopped, Picture::Waiting),
        (Picture::NotKnown, S::Stopped, Picture::Waiting),
    ];
    for (before, status, after) in rows {
        for sub in [
            SubStream::NotRead,
            SubStream::Known(false),
            SubStream::Known(true),
        ] {
            assert_eq!(before.after(sub, status), after, "{before:?} {status:?}");
        }
        let is = before.after(SubStream::NotKnown, status);
        assert_eq!(is, Picture::NotKnown, "{before:?} {status:?}");
    }
    let all = [
        Picture::Waiting,
        Picture::Shown,
        Picture::Lost,
        Picture::Refused,
        Picture::NotKnown,
    ];
    let texts: std::collections::BTreeSet<_> = all.map(Picture::text).into();
    let names: std::collections::BTreeSet<_> = all.map(Picture::name).into();
    assert_eq!((texts.len(), names.len()), (5, 5));
    assert_eq!(Picture::Shown.text(), "");
}

/// No answer is not the answer that there is no smaller stream.
#[test]
fn a_camera_that_was_not_read_gets_no_stream() {
    assert_eq!(SubStream::default().known(), None);
    assert_eq!(SubStream::of(None).known(), None);
    assert_ne!(SubStream::of(None), SubStream::default());
    for has_sub in [true, false] {
        assert_eq!(SubStream::of(Some(has_sub)).known(), Some(has_sub));
    }
}

/// Each pixel of a cell leads back to it, so what one points at is what is drawn there.
#[test]
fn a_pixel_leads_to_the_cell_that_is_drawn_there() {
    for (width, height) in [(278, 156), (734, 413), (33, 24), (160, 90)] {
        let place = place(7, 3, width, height);
        for cell in [[0, 0], [31, 23], [13, 10], [1, 22]] {
            let [left, right] = span(cell[0], cell[0] + 1, COLUMNS, width);
            let [top, bottom] = span(cell[1], cell[1] + 1, ROWS, height);
            for [x, y] in [[left, top], [right - 1, bottom - 1]] {
                let pixel = [i32::try_from(x + 7).unwrap(), i32::try_from(y + 3).unwrap()];
                for is_dragging in [false, true] {
                    assert_eq!(
                        cell_at(place, pixel, is_dragging),
                        Some(cell),
                        "{width} {pixel:?}"
                    );
                }
            }
        }
        // In a bar: nothing begins there, and what goes on there is at the edge.
        let (right, bottom) = (
            i32::try_from(7 + width).unwrap(),
            i32::try_from(3 + height).unwrap(),
        );
        for (pixel, nearest) in [
            ([6, 3], [0, 0]),
            ([7, 2], [0, 0]),
            ([right, 3], [31, 0]),
            ([7, bottom], [0, 23]),
            ([i32::MAX, i32::MAX], [31, 23]),
            ([i32::MIN, i32::MIN], [0, 0]),
        ] {
            assert_eq!(cell_at(place, pixel, false), None, "{pixel:?}");
            assert_eq!(cell_at(place, pixel, true), Some(nearest), "{pixel:?}");
        }
    }
    for none in [place(0, 0, 0, 90), place(0, 0, 160, 0)] {
        assert_eq!(cell_at(none, [0, 0], true), None);
    }
}
