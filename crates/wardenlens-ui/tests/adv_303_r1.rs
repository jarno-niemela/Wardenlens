//! Adversary tests (#303, round 1) for the live grid: layout, tile state, order, the more count and the
//! preferences mapping. Synthetic data only.

#![expect(
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    reason = "test code: a failing helper must fail the test loudly"
)]

use wardenlens_ui::api::types::{
    CameraDto, ConnectionDto, ConnectionState, FailureKind, LastFailureDto, ModelDto, Preferences,
    StreamsDto,
};
use wardenlens_ui::layout::{
    DEFAULT_MIN_TILE, GAP_PX, Layout, MAX_TILES_CEILING, TileMin, Viewport, layout, more_count,
};
use wardenlens_ui::tiles::{GridPrefs, OfflineReason, TileState, order, tile_state};

fn conn(
    state: ConnectionState,
    attempts: u32,
    error_kind: Option<FailureKind>,
    last: Option<(FailureKind, i64)>,
) -> ConnectionDto {
    ConnectionDto {
        state,
        since: 1_000,
        attempts,
        error_kind,
        last_failure: last.map(|(kind, at)| LastFailureDto { kind, at }),
    }
}

fn cam(id: &str) -> CameraDto {
    CameraDto {
        id: id.to_owned(),
        display_name: format!("Synthetic {id}"),
        model: ModelDto {
            vendor: "acme".to_owned(),
            model: "m1".to_owned(),
        },
        host: "192.0.2.1".to_owned(),
        streams: StreamsDto {
            main: "rtsp://192.0.2.1/main".to_owned(),
            sub: None,
        },
        allow_basic_auth: false,
        event_source: wardenlens_ui::api::types::EventSourceState::None,
        connection: None,
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

// ---------------------------------------------------------------- tile state

/// The server's `degraded` is "the retry budget is spent; retries continue in the background"
/// (`crates/wardenlens-api/src/cameras.rs`, `LinkState::Degraded`): the longest outage there is. It is the only
/// state in which the server sends `error_kind`. A degraded camera must not show as idle.
#[test]
fn a_degraded_camera_is_offline_with_its_error_kind() {
    let c = conn(
        ConnectionState::Degraded,
        42,
        Some(FailureKind::Auth),
        Some((FailureKind::Auth, 9_000)),
    );
    assert_eq!(
        tile_state(Some(&c)),
        TileState::Offline {
            reason: OfflineReason::Auth,
            since_ms: 9_000,
        }
    );
}

/// A degraded camera's background retry cycles degraded -> connecting -> degraded (directory.rs, the `since`
/// rule). The tile must not flip between offline and idle across that cycle.
#[test]
fn the_degraded_retry_cycle_keeps_the_tile_offline() {
    let cycle = [
        conn(
            ConnectionState::Degraded,
            10,
            Some(FailureKind::Timeout),
            Some((FailureKind::Timeout, 5_000)),
        ),
        conn(
            ConnectionState::Connecting,
            10,
            None,
            Some((FailureKind::Timeout, 5_000)),
        ),
        conn(
            ConnectionState::Degraded,
            11,
            Some(FailureKind::Timeout),
            Some((FailureKind::Timeout, 6_000)),
        ),
    ];
    let states: Vec<&str> = cycle
        .iter()
        .map(|c| tile_state(Some(c)).attribute())
        .collect();
    assert_eq!(states, ["offline", "offline", "offline"]);
}

#[test]
fn every_state_and_missing_field_combination_never_panics_and_streaming_is_idle() {
    let kinds = [
        None,
        Some(FailureKind::Timeout),
        Some(FailureKind::Refused),
        Some(FailureKind::Auth),
        Some(FailureKind::Protocol),
        Some(FailureKind::Other),
    ];
    for state in [
        ConnectionState::Streaming,
        ConnectionState::Connecting,
        ConnectionState::Backoff,
        ConnectionState::Degraded,
    ] {
        for attempts in [0, 1, u32::MAX] {
            for ek in kinds {
                for lf in kinds {
                    for at in [i64::MIN, 0, i64::MAX] {
                        let c = conn(state, attempts, ek, lf.map(|k| (k, at)));
                        let s = tile_state(Some(&c));
                        if state == ConnectionState::Streaming {
                            assert_eq!(s, TileState::Idle);
                        }
                        if let TileState::Offline { since_ms, .. } = s {
                            assert_eq!(since_ms, if lf.is_some() { at } else { 1_000 });
                        }
                    }
                }
            }
        }
    }
    assert_eq!(tile_state(None), TileState::Idle);
}

#[test]
fn backoff_with_only_a_last_failure_uses_its_kind() {
    let c = conn(
        ConnectionState::Backoff,
        3,
        None,
        Some((FailureKind::Refused, 77)),
    );
    assert_eq!(
        tile_state(Some(&c)),
        TileState::Offline {
            reason: OfflineReason::Refused,
            since_ms: 77
        }
    );
}

// ---------------------------------------------------------------- layout

/// The layout's own 16:9 rule is `height = floor(width * 9 / 16)`: a 162 wide tile is 162x91. A viewport of exactly
/// 162x91 therefore holds a 162x91 tile, which meets a 162x91 minimum (inside the server's accepted ranges,
/// width 160..=1280, height 90..=720). The width cap `floor(cell_h * 16 / 9)` = 161 rejects it.
#[test]
fn a_viewport_exactly_the_minimum_tile_holds_it_for_a_non_exact_16_9_minimum() {
    let min = TileMin {
        width: 162,
        height: 91,
    };
    let l = layout(Viewport::new(162, 91), min, 8, 1);
    assert_eq!(
        (l.visible, l.tile_width, l.tile_height, l.below_minimum),
        (1, 162, 91, false),
        "{l:?}"
    );
}

/// The same rounding loses one pixel of tile against the cell: a 200x100 cell holds the 16:9 tile 178x100
/// (floor(178 * 9 / 16) = 100), but the layout returns 177x99.
#[test]
fn the_single_tile_uses_the_full_cell_height_when_the_16_9_rule_allows() {
    let one = TileMin {
        width: 1,
        height: 1,
    };
    let l = layout(Viewport::new(200, 100), one, 1, 1);
    assert_eq!((l.tile_width, l.tile_height), (178, 100), "{l:?}");
}

fn check_invariants(vp: Viewport, min: TileMin, max: u32, cameras: usize) {
    let l = layout(vp, min, max, cameras);
    let bound = max
        .min(MAX_TILES_CEILING)
        .min(u32::try_from(cameras).unwrap_or(u32::MAX));
    assert!(l.visible <= bound, "{vp:?} {min:?} {max} {cameras}: {l:?}");
    if l.visible == 0 {
        assert_eq!(l, Layout::EMPTY);
        return;
    }
    assert_eq!(l.rows, l.visible.div_ceil(l.columns));
    if l.below_minimum {
        assert_eq!(l.visible, 1);
    } else {
        assert!(l.tile_width >= min.width.max(1) && l.tile_height >= min.height.max(1));
    }
    let last = l.tile_rect(l.visible - 1).expect("last tile");
    let right = (0..l.visible)
        .filter_map(|i| l.tile_rect(i))
        .map(|r| u64::from(r.x) + u64::from(r.width))
        .max()
        .unwrap_or(0);
    assert!(right <= u64::from(vp.width), "{vp:?}: {l:?}");
    assert!(u64::from(last.y) + u64::from(last.height) <= u64::from(vp.height));
}

#[test]
fn extreme_inputs_keep_the_invariants() {
    let sizes = [
        0,
        1,
        8,
        9,
        16,
        17,
        179,
        180,
        181,
        319,
        320,
        321,
        32_767,
        32_768,
        u32::MAX,
    ];
    let mins = [
        TileMin {
            width: 0,
            height: 0,
        },
        DEFAULT_MIN_TILE,
        TileMin {
            width: 160,
            height: 720,
        },
        TileMin {
            width: 1280,
            height: 90,
        },
        TileMin {
            width: u32::MAX,
            height: 1,
        },
        TileMin {
            width: 1,
            height: u32::MAX,
        },
    ];
    for &w in &sizes {
        for &h in &sizes {
            for min in mins {
                for (max, cams) in [
                    (0, 0),
                    (1, 1),
                    (16, 100),
                    (u32::MAX, usize::MAX),
                    (MAX_TILES_CEILING + 1, 1000),
                ] {
                    check_invariants(Viewport::new(w, h), min, max, cams);
                }
            }
        }
    }
}

#[test]
fn a_huge_viewport_with_tiny_tiles_is_capped_at_the_ceiling_and_fills_it() {
    let one = TileMin {
        width: 1,
        height: 1,
    };
    let l = layout(Viewport::new(u32::MAX, u32::MAX), one, u32::MAX, usize::MAX);
    assert_eq!(l.visible, MAX_TILES_CEILING);
    assert!(l.columns * l.rows >= l.visible);
}

#[test]
fn the_gap_is_respected_between_columns_and_rows() {
    let l = layout(Viewport::new(1920, 1080), DEFAULT_MIN_TILE, 8, 8);
    let a = l.tile_rect(0).expect("tile 0");
    let b = l.tile_rect(1).expect("tile 1");
    let below = l.tile_rect(l.columns).expect("next row");
    assert_eq!(b.x - (a.x + a.width), GAP_PX);
    assert_eq!(below.y - (a.y + a.height), GAP_PX);
}

#[test]
fn css_rounding_never_rounds_a_size_up() {
    for (w, h) in [(0.999, 0.999), (319.999_999, 179.999_999), (1e-300, 5e-324)] {
        let v = Viewport::from_css(w, h).expect("finite non-negative");
        assert!(
            f64::from(v.width) <= w && f64::from(v.height) <= h,
            "{w} {h}"
        );
    }
    // A minimum exactly reached by a fractional size is not reached after the floor.
    let v = Viewport::from_css(319.9, 179.9).expect("size");
    assert!(layout(v, DEFAULT_MIN_TILE, 8, 1).below_minimum);
}

// ---------------------------------------------------------------- order

#[test]
fn order_is_a_permutation_for_overlapping_and_unknown_ids() {
    let cams: Vec<CameraDto> = ["a", "b", "c", "d"].iter().map(|s| cam(s)).collect();
    let got = order(
        &cams,
        &ids(&["d", "x", "d", ""]),
        &ids(&["d", "a", "a", "zz"]),
        &ids(&["a", "b", "c", "d", "b"]),
    );
    assert_eq!(got, [3, 0, 1, 2]);
    let empty_id: Vec<CameraDto> = vec![cam(""), cam("a")];
    assert_eq!(order(&empty_id, &[], &[], &ids(&["a", ""])), [1, 0]);
}

#[test]
fn order_is_stable_for_a_large_registry() {
    let names: Vec<String> = (0..5_000).map(|i| format!("cam-{i:05}")).collect();
    let cams: Vec<CameraDto> = names.iter().map(|s| cam(s)).collect();
    let pinned: Vec<String> = names.iter().rev().step_by(2).cloned().collect();
    let got = order(&cams, &[], &[], &pinned);
    let mut sorted = got.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..5_000).collect::<Vec<usize>>());
    assert_eq!(got[0], 4_999);
}

// ---------------------------------------------------------------- more count and preferences

#[test]
fn more_count_extremes() {
    assert_eq!(
        more_count(usize::MAX, u32::MAX),
        usize::MAX - usize::try_from(u32::MAX).expect("64-bit host")
    );
    assert_eq!(more_count(0, u32::MAX), 0);
    assert_eq!(more_count(1, 0), 1);
}

#[test]
fn preferences_huge_values_pass_through_and_layout_clamps_them() {
    let p = Preferences {
        grid_max: u32::MAX,
        recap_speed: 0,
        recent_motion_minutes: 0,
        tile_min_height: u32::MAX,
        tile_min_width: u32::MAX,
    };
    let g = GridPrefs::from_preferences(&p);
    let l = layout(Viewport::new(1920, 1080), g.min_tile, g.max_tiles, 50);
    assert_eq!((l.visible, l.below_minimum), (1, true));
    let zero_one = Preferences {
        grid_max: 0,
        tile_min_width: 0,
        tile_min_height: 1,
        ..p
    };
    let g = GridPrefs::from_preferences(&zero_one);
    assert_eq!(g.max_tiles, 8);
    assert_eq!((g.min_tile.width, g.min_tile.height), (320, 1));
}

#[test]
fn preferences_with_a_missing_field_do_not_parse_and_an_extra_field_is_ignored() {
    let missing =
        r#"{"grid_max":4,"recap_speed":2,"recent_motion_minutes":10,"tile_min_height":180}"#;
    assert!(serde_json::from_str::<Preferences>(missing).is_err());
    let extra = r#"{"grid_max":4,"recap_speed":2,"recent_motion_minutes":10,"tile_min_height":180,"tile_min_width":320,"pinned":["a"]}"#;
    let p: Preferences = serde_json::from_str(extra).expect("extra field ignored");
    assert_eq!(GridPrefs::from_preferences(&p).max_tiles, 4);
}
