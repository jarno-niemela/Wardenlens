//! The live grid layout (task #303): how many tiles fit, in how many columns, at what size.
//!
//! Pure integer arithmetic with no browser type, so the native tests (the plan's figures, the edge cases and a
//! property test against a brute-force oracle) run exactly the code the browser runs. The browser glue only measures
//! the grid area and feeds [`layout`]; floats from the DOM are validated once, in [`Viewport::from_css`].
//!
//! The rule of the plan's "Live grid": the grid shows `min(user maximum, what fits, cameras)` tiles. "What fits" is
//! the largest tile count for which some column count gives tiles of at least the minimum size; among the column
//! counts for that tile count the one with the largest 16:9 tile area wins (the fewer columns on a tie). The tiles
//! are all the same size, left to right and top to bottom.

/// The gap between tiles and rows in CSS pixels. `style/app.css` uses the same value for `.live-grid` (a test pins
/// that).
pub const GAP_PX: u32 = 8;

/// The default smallest tile, CSS pixels (the plan's 320x180). The user's preference replaces it.
pub const DEFAULT_MIN_TILE: TileMin = TileMin {
    width: 320,
    height: 180,
};

/// The default user maximum of tiles in the grid (`UiPreferences` of the server, `grid_max`). The user's preference
/// replaces it; it is the only built-in tile count (ARCH-7).
pub const DEFAULT_MAX_TILES: u32 = 8;

/// A bound on the work of [`layout`], not a product limit: the server accepts at most 16 as the user maximum, so a
/// larger value can only be a bug or hostile input and is clamped to this.
pub const MAX_TILES_CEILING: u32 = 64;

/// The largest viewport side taken into account, CSS pixels. A larger value is clamped, so no product below can
/// grow without bound.
pub const MAX_CSS_PX: u32 = 32_768;

/// The size of the grid area, CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl Viewport {
    /// A viewport from integer sizes, each clamped to [`MAX_CSS_PX`].
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width: if width > MAX_CSS_PX {
                MAX_CSS_PX
            } else {
                width
            },
            height: if height > MAX_CSS_PX {
                MAX_CSS_PX
            } else {
                height
            },
        }
    }

    /// A viewport from the floats a browser reports. `None` for NaN, an infinity or a negative size; a size above
    /// [`MAX_CSS_PX`] is clamped and a fraction is rounded down.
    pub fn from_css(width: f64, height: f64) -> Option<Self> {
        Some(Self {
            width: css_to_px(width)?,
            height: css_to_px(height)?,
        })
    }
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is finite, at least 0 and at most MAX_CSS_PX, so the cast is exact after the floor"
)]
fn css_to_px(value: f64) -> Option<u32> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(value.floor().min(f64::from(MAX_CSS_PX)) as u32)
}

/// The smallest tile, CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileMin {
    /// Width; 0 is read as 1.
    pub width: u32,
    /// Height; 0 is read as 1.
    pub height: u32,
}

/// The computed grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Columns; 0 only when nothing is shown.
    pub columns: u32,
    /// Rows; 0 only when nothing is shown.
    pub rows: u32,
    /// Tile width, CSS pixels.
    pub tile_width: u32,
    /// Tile height, CSS pixels.
    pub tile_height: u32,
    /// Tiles shown.
    pub visible: u32,
    /// `true` when not even one tile of the minimum size fits, so the single tile shown is smaller than the
    /// minimum (the largest 16:9 tile of the viewport).
    pub below_minimum: bool,
}

impl Layout {
    /// Nothing shown: no cameras, a zero maximum, or a viewport too small for a one-pixel tile.
    pub const EMPTY: Layout = Layout {
        columns: 0,
        rows: 0,
        tile_width: 0,
        tile_height: 0,
        visible: 0,
        below_minimum: false,
    };

    /// The position and size of tile `index` inside the viewport, `None` past the last tile.
    pub fn tile_rect(&self, index: u32) -> Option<Rect> {
        if index >= self.visible {
            return None;
        }
        let column = index.checked_rem(self.columns)?;
        let row = index.checked_div(self.columns)?;
        Some(Rect {
            x: column.saturating_mul(self.tile_width.saturating_add(GAP_PX)),
            y: row.saturating_mul(self.tile_height.saturating_add(GAP_PX)),
            width: self.tile_width,
            height: self.tile_height,
        })
    }
}

/// A rectangle, CSS pixels from the top left of the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// The cameras not shown, for the "+N more" strip.
pub fn more_count(cameras: usize, visible: u32) -> usize {
    cameras.saturating_sub(usize::try_from(visible).unwrap_or(usize::MAX))
}

/// The tile for `tiles` tiles in `columns` columns: the largest 16:9 tile that fits its cell. `None` when a cell
/// would be empty.
fn fit(viewport: Viewport, tiles: u32, columns: u32) -> Option<(u32, u32, u32)> {
    if columns == 0 || tiles == 0 {
        return None;
    }
    let rows = tiles.div_ceil(columns);
    let cell_w = cell(viewport.width, columns)?;
    let cell_h = cell(viewport.height, rows)?;
    // The smallest width whose derived height floor(width * 9 / 16) reaches the cell height: ceil(cell_h * 16 / 9).
    // Capped at the cell width, a tile at that width is exactly as high as the cell allows (floor would lose a pixel
    // and could miss a minimum such as 162x91, which is a valid 16:9 tile by this rule).
    let by_height = u64::from(cell_h)
        .saturating_mul(16)
        .saturating_add(8)
        .checked_div(9)
        .unwrap_or(0);
    let width = u64::from(cell_w).min(by_height);
    let height = width.saturating_mul(9).checked_div(16).unwrap_or(0);
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    (width > 0 && height > 0).then_some((rows, width, height))
}

/// The size of one cell of `count` along an axis of `total` pixels with the gaps between them.
fn cell(total: u32, count: u32) -> Option<u32> {
    let gaps = GAP_PX.saturating_mul(count.saturating_sub(1));
    total.checked_sub(gaps)?.checked_div(count)
}

fn area(width: u32, height: u32) -> u64 {
    u64::from(width).saturating_mul(u64::from(height))
}

/// The best column count for `tiles` tiles whose tile is at least `min`, with the largest tile area.
fn best_for(viewport: Viewport, min: TileMin, tiles: u32) -> Option<Layout> {
    let mut best: Option<Layout> = None;
    for columns in 1..=tiles {
        let Some((rows, tile_width, tile_height)) = fit(viewport, tiles, columns) else {
            continue;
        };
        if tile_width < min.width.max(1) || tile_height < min.height.max(1) {
            continue;
        }
        let better =
            best.is_none_or(|b| area(tile_width, tile_height) > area(b.tile_width, b.tile_height));
        if better {
            best = Some(Layout {
                columns,
                rows,
                tile_width,
                tile_height,
                visible: tiles,
                below_minimum: false,
            });
        }
    }
    best
}

/// Lays out the grid.
///
/// `max_tiles` is the user's maximum and `cameras` the number of cameras in the registry. The result shows
/// `min(max_tiles, what fits, cameras)` tiles. When not even one tile of at least `min` fits but there is something to
/// show, one tile is shown at the largest 16:9 size of the viewport and [`Layout::below_minimum`] is set. An
/// unusable viewport (a side too small for a one-pixel tile, such as 0) gives [`Layout::EMPTY`].
pub fn layout(viewport: Viewport, min: TileMin, max_tiles: u32, cameras: usize) -> Layout {
    let target = max_tiles
        .min(MAX_TILES_CEILING)
        .min(u32::try_from(cameras).unwrap_or(u32::MAX));
    for tiles in (1..=target).rev() {
        if let Some(found) = best_for(viewport, min, tiles) {
            return found;
        }
    }
    if target == 0 {
        return Layout::EMPTY;
    }
    match fit(viewport, 1, 1) {
        Some((rows, tile_width, tile_height)) => Layout {
            columns: 1,
            rows,
            tile_width,
            tile_height,
            visible: 1,
            below_minimum: true,
        },
        None => Layout::EMPTY,
    }
}

// Host only: the property test needs proptest, which is not a wasm32 dependency (see Cargo.toml).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values; the oracle is written as plainly as possible on purpose"
)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // The plan's figures. The plan text is not in the repository, so the viewport sizes are assumptions: the size of
    // the grid area (the screen minus the top bar, the rail or tab bar and the page padding) of typical devices.
    const DESKTOP: Viewport = Viewport::new(1920, 1080);
    const PHONE_PORTRAIT: Viewport = Viewport::new(390, 640);
    const PHONE_LANDSCAPE: Viewport = Viewport::new(844, 300);
    const TABLET_LANDSCAPE: Viewport = Viewport::new(1124, 740);

    fn shown(viewport: Viewport, max: u32, cameras: usize) -> Layout {
        layout(viewport, DEFAULT_MIN_TILE, max, cameras)
    }

    #[test]
    fn desktop_with_eight_cameras_is_three_by_three_with_eight_tiles() {
        let l = shown(DESKTOP, 8, 8);
        assert_eq!((l.columns, l.rows, l.visible), (3, 3, 8));
        assert!(!l.below_minimum);
        assert!(l.tile_width >= 320 && l.tile_height >= 180);
    }

    #[test]
    fn the_phone_and_tablet_figures() {
        assert_eq!(shown(PHONE_PORTRAIT, 8, 8).visible, 3);
        assert_eq!(shown(PHONE_LANDSCAPE, 8, 8).visible, 2);
        assert_eq!(shown(TABLET_LANDSCAPE, 8, 8).visible, 8);
    }

    #[test]
    fn empty_and_one_camera() {
        assert_eq!(shown(DESKTOP, 8, 0), Layout::EMPTY);
        let one = shown(DESKTOP, 8, 1);
        assert_eq!((one.columns, one.rows, one.visible), (1, 1, 1));
        // One tile fills the largest 16:9 area: the height of the viewport limits it.
        assert_eq!((one.tile_width, one.tile_height), (1920, 1080));
    }

    #[test]
    fn a_minimum_larger_than_the_viewport_gives_one_tile() {
        let l = layout(Viewport::new(300, 170), DEFAULT_MIN_TILE, 8, 8);
        assert_eq!((l.columns, l.rows, l.visible), (1, 1, 1));
        assert!(l.below_minimum);
        assert_eq!((l.tile_width, l.tile_height), (300, 168));
        // A single tile that is wide enough for the minimum but short of it in height is still below.
        let l = layout(Viewport::new(1000, 100), DEFAULT_MIN_TILE, 8, 8);
        assert!(l.below_minimum && l.visible == 1);
    }

    #[test]
    fn a_tile_exactly_the_minimum_is_not_below_it() {
        // Width and height each exactly at the minimum.
        let l = layout(Viewport::new(320, 180), DEFAULT_MIN_TILE, 8, 1);
        assert_eq!(
            (l.tile_width, l.tile_height, l.below_minimum),
            (320, 180, false)
        );
        // Wide viewport: the height is exactly the minimum, the width limited by 16:9.
        let l = layout(Viewport::new(1000, 180), DEFAULT_MIN_TILE, 8, 1);
        assert_eq!(
            (l.tile_width, l.tile_height, l.below_minimum),
            (320, 180, false)
        );
        // One pixel short in either side is below the minimum.
        assert!(layout(Viewport::new(319, 1000), DEFAULT_MIN_TILE, 8, 1).below_minimum);
        assert!(layout(Viewport::new(1000, 179), DEFAULT_MIN_TILE, 8, 1).below_minimum);
    }

    #[test]
    fn equal_areas_choose_the_fewer_columns() {
        // 136x80 holds two 64x36 tiles either stacked (1 column) or side by side (2 columns).
        let one = TileMin {
            width: 1,
            height: 1,
        };
        let l = layout(Viewport::new(136, 80), one, 2, 2);
        assert_eq!(
            (l.visible, l.columns, l.rows, l.tile_width, l.tile_height),
            (2, 1, 2, 64, 36)
        );
    }

    #[test]
    fn a_viewport_exactly_the_minimum_tile_holds_it_for_a_non_exact_16_9_minimum() {
        // floor(162 * 9 / 16) = 91: a 162x91 tile is the 16:9 tile of a 162x91 cell.
        let min = TileMin {
            width: 162,
            height: 91,
        };
        let l = layout(Viewport::new(162, 91), min, 8, 1);
        assert_eq!(
            (l.visible, l.tile_width, l.tile_height, l.below_minimum),
            (1, 162, 91, false)
        );
    }

    #[test]
    fn the_single_tile_uses_the_full_cell_height_when_the_16_9_rule_allows() {
        let one = TileMin {
            width: 1,
            height: 1,
        };
        let l = layout(Viewport::new(200, 100), one, 1, 1);
        assert_eq!((l.tile_width, l.tile_height), (178, 100));
    }

    #[test]
    fn the_user_maximum_and_the_camera_count_bound_the_tiles() {
        assert_eq!(shown(DESKTOP, 4, 8).visible, 4);
        assert_eq!(shown(DESKTOP, 8, 3).visible, 3);
        assert_eq!(shown(DESKTOP, 0, 8), Layout::EMPTY);
        // With no user bound the viewport decides: at 320x180 a 1920x1080 area holds 6 x 5 tiles at most.
        assert_eq!(shown(DESKTOP, u32::MAX, usize::MAX).visible, 25);
        assert!(
            shown(Viewport::new(32_768, 32_768), u32::MAX, usize::MAX).visible <= MAX_TILES_CEILING
        );
    }

    #[test]
    fn degenerate_viewports_show_nothing_without_panicking() {
        for (w, h) in [
            (0, 0),
            (0, 1080),
            (1920, 0),
            (1, 1),
            (2, 1),
            (3, 2),
            (15, 8),
            (16, 8),
        ] {
            let l = shown(Viewport::new(w, h), 8, 8);
            assert!(l.visible <= 1, "{w}x{h}: {l:?}");
            if l.visible == 0 {
                assert_eq!(l, Layout::EMPTY);
            }
        }
        // A tile needs a width and a height of at least one pixel: 1x1 and 1x1000 have no 16:9 tile, 2x1 and 3x2 do.
        assert_eq!(shown(Viewport::new(1, 1), 8, 8), Layout::EMPTY);
        assert_eq!(shown(Viewport::new(2, 1), 8, 8).tile_width, 2);
        assert_eq!(shown(Viewport::new(1, 1000), 8, 8), Layout::EMPTY);
        assert_eq!(shown(Viewport::new(3, 2), 8, 8).visible, 1);
        assert_eq!(shown(Viewport::new(1, 1000), 8, 8), Layout::EMPTY);
        // A zero minimum is read as one pixel.
        let zero = TileMin {
            width: 0,
            height: 0,
        };
        assert!(layout(DESKTOP, zero, 8, 8).visible >= 1);
        let huge = TileMin {
            width: u32::MAX,
            height: u32::MAX,
        };
        assert_eq!(layout(DESKTOP, huge, 8, 8).visible, 1);
    }

    #[test]
    fn css_sizes_reject_nan_infinity_and_negatives() {
        for (w, h) in [
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (f64::INFINITY, 1.0),
            (1.0, f64::NEG_INFINITY),
            (-1.0, 1.0),
            (1.0, -0.5),
        ] {
            assert_eq!(Viewport::from_css(w, h), None, "{w} {h}");
        }
        assert_eq!(Viewport::from_css(-0.0, 0.0), Some(Viewport::new(0, 0)));
        assert_eq!(
            Viewport::from_css(100.9, 50.2),
            Some(Viewport::new(100, 50))
        );
        assert_eq!(
            Viewport::from_css(1e300, f64::MAX),
            Some(Viewport::new(MAX_CSS_PX, MAX_CSS_PX))
        );
        assert_eq!(Viewport::new(u32::MAX, 5).width, MAX_CSS_PX);
    }

    #[test]
    fn more_count_saturates() {
        assert_eq!(more_count(12, 8), 4);
        assert_eq!(more_count(8, 8), 0);
        assert_eq!(more_count(3, 8), 0);
        assert_eq!(more_count(0, 0), 0);
    }

    #[test]
    fn the_rect_of_a_tile_and_past_the_end() {
        let l = shown(DESKTOP, 8, 8);
        assert_eq!(l.tile_rect(0).map(|r| (r.x, r.y)), Some((0, 0)));
        let second = l.tile_rect(1).expect("second tile");
        assert_eq!((second.x, second.y), (l.tile_width + GAP_PX, 0));
        let fourth = l.tile_rect(3).expect("fourth tile");
        assert_eq!((fourth.x, fourth.y), (0, l.tile_height + GAP_PX));
        assert_eq!(l.tile_rect(8), None);
        assert_eq!(Layout::EMPTY.tile_rect(0), None);
    }

    #[test]
    fn the_css_gap_equals_the_layout_gap() {
        let css = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/style/app.css"))
            .expect("stylesheet");
        assert!(
            css.contains(&format!("--live-gap: {GAP_PX}px")),
            "style/app.css must declare --live-gap: {GAP_PX}px"
        );
    }

    // --- the oracle: every column count, written independently of `fit` ---

    /// The 16:9 tile of `k` tiles in `c` columns by rational arithmetic, `None` when it does not exist.
    fn oracle_tile(vp: Viewport, tiles: u32, columns: u32) -> Option<(u32, u32)> {
        let rows = i128::from(tiles.div_ceil(columns));
        let columns = i128::from(columns);
        let gap = i128::from(GAP_PX);
        let cell_w = (i128::from(vp.width) - gap * (columns - 1)).div_euclid(columns);
        let cell_h = (i128::from(vp.height) - gap * (rows - 1)).div_euclid(rows);
        if cell_w <= 0 || cell_h <= 0 {
            return None;
        }
        // The smallest width (down from cell_w) whose height floor(9 * width / 16) still reaches cell_h, else cell_w.
        let mut width = cell_w;
        while width > 1 && (width - 1) * 9 / 16 >= cell_h {
            width -= 1;
        }
        let height = width * 9 / 16;
        (width > 0 && height > 0).then(|| {
            (
                u32::try_from(width).unwrap_or(0),
                u32::try_from(height).unwrap_or(0),
            )
        })
    }

    fn oracle(vp: Viewport, min: TileMin, max: u32, cameras: usize) -> (u32, u64) {
        let target = max
            .min(MAX_TILES_CEILING)
            .min(u32::try_from(cameras).unwrap_or(u32::MAX));
        for k in (1..=target).rev() {
            let best = (1..=k)
                .filter_map(|c| oracle_tile(vp, k, c))
                .filter(|&(w, h)| w >= min.width.max(1) && h >= min.height.max(1))
                .map(|(w, h)| u64::from(w) * u64::from(h))
                .max();
            if let Some(a) = best {
                return (k, a);
            }
        }
        match (target, oracle_tile(vp, 1, 1)) {
            (0, _) | (_, None) => (0, 0),
            (_, Some((w, h))) => (1, u64::from(w) * u64::from(h)),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn layout_properties(
            w in 0u32..4000,
            h in 0u32..3000,
            min_w in 0u32..800,
            min_h in 0u32..500,
            max in 0u32..80,
            cameras in 0usize..100,
        ) {
            let vp = Viewport::new(w, h);
            let min = TileMin { width: min_w, height: min_h };
            let l = layout(vp, min, max, cameras);

            // The count bound.
            let bound = max.min(MAX_TILES_CEILING).min(u32::try_from(cameras).unwrap_or(u32::MAX));
            prop_assert!(l.visible <= bound);

            // The oracle: the same tile count and the maximal area over all column counts.
            let (want_tiles, want_area) = oracle(vp, min, max, cameras);
            prop_assert_eq!(l.visible, want_tiles);
            prop_assert_eq!(area(l.tile_width, l.tile_height), want_area);

            if l.visible == 0 {
                prop_assert_eq!(l, Layout::EMPTY);
                return Ok(());
            }
            prop_assert!(l.columns >= 1 && l.columns <= l.visible);
            prop_assert_eq!(l.rows, l.visible.div_ceil(l.columns));

            // The minimum floor holds unless not even one tile fits (then exactly one is shown).
            if l.below_minimum {
                prop_assert_eq!(l.visible, 1);
            } else {
                prop_assert!(l.tile_width >= min.width.max(1) && l.tile_height >= min.height.max(1));
            }

            // 16:9 tiles that do not overflow.
            prop_assert!(u64::from(l.tile_height) <= u64::from(l.tile_width) * 9 / 16);
            let rects: Vec<Rect> = (0..l.visible).filter_map(|i| l.tile_rect(i)).collect();
            prop_assert_eq!(rects.len(), usize::try_from(l.visible).unwrap_or(0));
            prop_assert!(l.tile_rect(l.visible).is_none());

            // No tile leaves the viewport and no two overlap.
            for r in &rects {
                prop_assert!(u64::from(r.x) + u64::from(r.width) <= u64::from(vp.width));
                prop_assert!(u64::from(r.y) + u64::from(r.height) <= u64::from(vp.height));
            }
            for (i, a) in rects.iter().enumerate() {
                for b in rects.iter().skip(i + 1) {
                    let apart = u64::from(a.x) + u64::from(a.width) <= u64::from(b.x)
                        || u64::from(b.x) + u64::from(b.width) <= u64::from(a.x)
                        || u64::from(a.y) + u64::from(a.height) <= u64::from(b.y)
                        || u64::from(b.y) + u64::from(b.height) <= u64::from(a.y);
                    prop_assert!(apart, "{a:?} overlaps {b:?}");
                }
            }
        }
    }
}
