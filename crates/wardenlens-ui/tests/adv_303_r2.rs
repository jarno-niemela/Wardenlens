//! Adversary tests (#303, round 2) for the live grid: layout monotonicity and cell maximality, the tile state over
//! the server's real status sequences, dedupe with order and the more count. Synthetic data only.
//!
//! Host only: proptest is a host-only dev-dependency of this crate.
#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code: bounded test arithmetic"
)]

use proptest::prelude::*;
use wardenlens_ui::api::types::{
    CameraDto, ConnectionDto, ConnectionState, FailureKind, LastFailureDto, ModelDto, StreamsDto,
};
use wardenlens_ui::layout::{
    DEFAULT_MIN_TILE, MAX_TILES_CEILING, TileMin, Viewport, layout, more_count,
};
use wardenlens_ui::tiles::{TileState, dedupe_by_id, offline_time_text, order, tile_state};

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

fn conn(
    state: ConnectionState,
    since: i64,
    attempts: u32,
    error_kind: Option<FailureKind>,
    last: Option<(FailureKind, i64)>,
) -> ConnectionDto {
    ConnectionDto {
        state,
        since,
        attempts,
        error_kind,
        last_failure: last.map(|(kind, at)| LastFailureDto { kind, at }),
    }
}

// ---------------------------------------------------------------- tile state over a real sequence

/// The status the CLI adapter really publishes (`wiring/status.rs`, `backoff_log.rs` and the ingest supervisor): the
/// failure counter rises on every entry into backoff or degraded and resets only when a stream is stable
/// (`Streaming { prior: None }`). A flapping camera (streaming, then dropping before it is stable) keeps its count.
/// Every state of an outage is offline; a stream is idle; the very first attempt is idle.
#[test]
fn the_tile_follows_a_full_outage_and_recovery_as_the_adapter_publishes_it() {
    use ConnectionState::{Backoff, Connecting, Degraded, Streaming};
    let t = FailureKind::Timeout;
    let seq = [
        (conn(Connecting, 0, 0, None, None), "idle"),
        (conn(Backoff, 10, 1, None, Some((t, 10))), "offline"),
        (conn(Connecting, 20, 1, None, Some((t, 10))), "offline"),
        (conn(Backoff, 30, 2, None, Some((t, 30))), "offline"),
        (conn(Degraded, 40, 3, Some(t), Some((t, 40))), "offline"),
        (conn(Connecting, 50, 3, None, Some((t, 40))), "offline"),
        (conn(Degraded, 60, 4, Some(t), Some((t, 60))), "offline"),
        // Up, but not stable yet: the counter is kept; the camera streams, so it is idle.
        (conn(Streaming, 70, 4, None, Some((t, 60))), "idle"),
        // A drop before stability continues the outage.
        (conn(Backoff, 80, 5, None, Some((t, 80))), "offline"),
        (conn(Connecting, 90, 5, None, Some((t, 80))), "offline"),
        (conn(Streaming, 100, 5, None, Some((t, 80))), "idle"),
        // Stable: the counter resets, the last failure stays on record.
        (conn(Streaming, 100, 0, None, Some((t, 80))), "idle"),
        // A fresh attempt after a stable stream that ended cleanly (no failure counted yet) is not an outage.
        (conn(Connecting, 200, 0, None, Some((t, 80))), "idle"),
    ];
    for (i, (c, want)) in seq.iter().enumerate() {
        assert_eq!(tile_state(Some(c)).attribute(), *want, "step {i}: {c:?}");
    }
}

#[test]
fn a_connecting_retry_reports_the_last_failure_time_and_wording() {
    let now = 50_000_000;
    let c = conn(
        ConnectionState::Connecting,
        now - 1_000,
        7,
        None,
        Some((FailureKind::Refused, now - 2 * 60 * 60_000)),
    );
    match tile_state(Some(&c)) {
        TileState::Offline { since_ms, .. } => assert_eq!(since_ms, now - 2 * 60 * 60_000),
        TileState::Idle => panic!("a retry after failures must be offline"),
    }
    assert_eq!(offline_time_text(&c, now), "last failed 2 h ago");
}

// ---------------------------------------------------------------- dedupe, order, more count

#[test]
fn dedupe_then_order_gives_unique_ids_and_a_consistent_more_count() {
    let raw: Vec<CameraDto> = ["b", "a", "b", "c", "a", "d", "d"]
        .iter()
        .map(|s| cam(s))
        .collect();
    let cams = dedupe_by_id(raw);
    let ids: Vec<&str> = cams.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["b", "a", "c", "d"]);
    let ordered = order(
        &cams,
        &["d".to_owned(), "d".to_owned()],
        &["a".to_owned()],
        &["zz".to_owned(), "c".to_owned()],
    );
    let shown: Vec<&str> = ordered.iter().map(|&i| cams[i].id.as_str()).collect();
    assert_eq!(shown, ["d", "a", "c", "b"]);
    let l = layout(Viewport::new(1920, 1080), DEFAULT_MIN_TILE, 2, cams.len());
    assert_eq!(l.visible, 2);
    assert_eq!(more_count(cams.len(), l.visible), 2);
}

// ---------------------------------------------------------------- layout

/// The tile is the widest that keeps the full cell height under the layout's own rule
/// (`height = floor(width * 9 / 16)`), nearest to 16:9: its height is the cell height whenever the cell is wide
/// enough, and no wider tile with the same height is chosen over a narrower one with the same height.
#[test]
fn a_single_tile_fills_the_cell_height_at_the_nearest_16_9_width() {
    let one = TileMin {
        width: 1,
        height: 1,
    };
    for h in 1..=400u32 {
        let l = layout(Viewport::new(4_000, h), one, 1, 1);
        if l.visible == 0 {
            continue;
        }
        assert_eq!(l.tile_height, h, "{h}");
        // The smallest width with that height.
        assert_eq!(u64::from(l.tile_width) * 9 / 16, u64::from(h));
        assert!(u64::from(l.tile_width - 1) * 9 / 16 < u64::from(h), "{h}");
    }
}

#[test]
fn layouts_at_the_ceiling_stay_inside_a_tiny_minimum() {
    let one = TileMin {
        width: 1,
        height: 1,
    };
    let l = layout(Viewport::new(32_768, 32_768), one, u32::MAX, usize::MAX);
    assert_eq!(l.visible, MAX_TILES_CEILING);
    let last = l.tile_rect(l.visible - 1).expect("last tile");
    assert!(u64::from(last.x) + u64::from(last.width) <= 32_768);
    assert!(u64::from(last.y) + u64::from(last.height) <= 32_768);
    assert_eq!(l.tile_rect(l.visible), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    /// A larger grid area never shows fewer tiles, and never smaller ones for the same count.
    #[test]
    fn growing_the_viewport_never_shows_fewer_tiles(
        w in 0u32..3000, h in 0u32..2000, dw in 0u32..400, dh in 0u32..400,
        min_w in 0u32..700, min_h in 0u32..400, max in 0u32..20, cameras in 0usize..24,
    ) {
        let min = TileMin { width: min_w, height: min_h };
        let small = layout(Viewport::new(w, h), min, max, cameras);
        let big = layout(Viewport::new(w + dw, h + dh), min, max, cameras);
        prop_assert!(big.visible >= small.visible, "{small:?} -> {big:?}");
        if big.visible == small.visible && !small.below_minimum && !big.below_minimum {
            prop_assert!(
                u64::from(big.tile_width) * u64::from(big.tile_height)
                    >= u64::from(small.tile_width) * u64::from(small.tile_height)
            );
        }
    }

    /// A larger minimum never shows more tiles; more cameras or a larger maximum never show fewer.
    #[test]
    fn the_count_is_monotone_in_the_minimum_the_maximum_and_the_cameras(
        w in 0u32..3000, h in 0u32..2000,
        min_w in 0u32..700, min_h in 0u32..400, grow in 0u32..300,
        max in 0u32..20, more_max in 0u32..20, cameras in 0usize..24, more_cams in 0usize..24,
    ) {
        let vp = Viewport::new(w, h);
        let min = TileMin { width: min_w, height: min_h };
        let bigger_min = TileMin { width: min_w + grow, height: min_h + grow };
        let base = layout(vp, min, max, cameras);
        prop_assert!(layout(vp, bigger_min, max, cameras).visible <= base.visible);
        prop_assert!(layout(vp, min, max + more_max, cameras).visible >= base.visible);
        prop_assert!(layout(vp, min, max, cameras + more_cams).visible >= base.visible);
        prop_assert_eq!(
            more_count(cameras, base.visible) + usize::try_from(base.visible).expect("small"),
            cameras
        );
    }

    /// `from_css` never rounds up and never makes a size larger than the input.
    #[test]
    fn css_sizes_round_down(w in 0.0f64..40_000.0, h in 0.0f64..40_000.0) {
        let v = Viewport::from_css(w, h).expect("finite and positive");
        prop_assert!(f64::from(v.width) <= w && f64::from(v.height) <= h);
        prop_assert!(w - f64::from(v.width) < 1.0 || v.width == 32_768);
    }
}
