//! Tests of the pure Archive page module (task #310). Host only.

use super::*;

/// 2026-01-15T12:00:00Z.
const NOON: i64 = 1_768_478_400_000;

fn seg(start: i64, end: i64, tier: StorageTier) -> Listed {
    Listed {
        recorded: Recorded {
            start_ms: start,
            end_ms: end,
        },
        tier,
    }
}

// ---- spans by tier ------------------------------------------------------------------------------------------------

#[test]
fn segments_of_one_tier_join_into_spans_and_the_tiers_stay_apart() {
    let segments = [
        seg(NOON, 2_000 + NOON, StorageTier::Hot),
        seg(2_000 + NOON, 4_000 + NOON, StorageTier::Hot),
        // Right after the hot ones but on the archive volume: its own span, not joined.
        seg(4_000 + NOON, 6_000 + NOON, StorageTier::Archive),
        seg(6_000 + NOON, 8_000 + NOON, StorageTier::Archive),
        // A gap over the merge limit: a new span of the same tier.
        seg(NOON + 60_000, NOON + 62_000, StorageTier::Hot),
    ];
    let got = tier_spans(&segments);
    let flat: Vec<(i64, i64, StorageTier)> = got
        .iter()
        .map(|t| (t.span.start_ms - NOON, t.span.end_ms - NOON, t.tier))
        .collect();
    assert_eq!(
        flat,
        [
            (0, 4_000, StorageTier::Hot),
            (4_000, 8_000, StorageTier::Archive),
            (60_000, 62_000, StorageTier::Hot),
        ]
    );
}

#[test]
fn every_tier_gets_its_own_spans_and_the_result_is_in_time_order() {
    // TEST-9: every tier, in an order that is not time order.
    for tiers in [
        [StorageTier::Hot, StorageTier::Archive, StorageTier::Other],
        [StorageTier::Other, StorageTier::Hot, StorageTier::Archive],
        [StorageTier::Archive, StorageTier::Other, StorageTier::Hot],
    ] {
        let segments: Vec<Listed> = tiers
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                let start = NOON + i64::try_from(i).unwrap() * 100_000;
                seg(start, start + 2_000, t)
            })
            .collect();
        let mut reversed = segments.clone();
        reversed.reverse();
        let got = tier_spans(&reversed);
        assert_eq!(got.len(), 3, "{tiers:?}");
        assert!(
            got.windows(2)
                .all(|w| w[0].span.start_ms < w[1].span.start_ms)
        );
        assert_eq!(got.iter().map(|t| t.tier).collect::<Vec<_>>(), tiers);
    }
    assert_eq!(tier_spans(&[]).len(), 0);
}

#[test]
fn a_backwards_segment_is_dropped_as_in_the_timeline() {
    let got = tier_spans(&[seg(NOON + 10, NOON, StorageTier::Archive)]);
    assert_eq!(got.len(), 0);
}

#[test]
fn the_tier_attribute_and_the_badge_are_for_the_archive_only() {
    assert_eq!(tier_attribute(StorageTier::Hot), "hot");
    assert_eq!(tier_attribute(StorageTier::Archive), "archive");
    assert_eq!(tier_attribute(StorageTier::Other), "other");
    assert_eq!(tier_badge(StorageTier::Archive), Some("Archive"));
    assert_eq!(tier_badge(StorageTier::Hot), None);
    assert_eq!(tier_badge(StorageTier::Other), None);
}

#[test]
fn the_archive_check_of_an_export_reads_only_archive_spans() {
    let spans = tier_spans(&[
        seg(NOON, NOON + 10_000, StorageTier::Hot),
        seg(NOON + 100_000, NOON + 110_000, StorageTier::Archive),
    ]);
    for (name, from, to, want) in [
        ("hot only", NOON, NOON + 10_000, false),
        ("archive only", NOON + 100_000, NOON + 110_000, true),
        ("across both", NOON, NOON + 120_000, true),
        ("the gap", NOON + 20_000, NOON + 90_000, false),
        (
            "touching the archive's end",
            NOON + 110_000,
            NOON + 120_000,
            false,
        ),
    ] {
        assert_eq!(touches_archive(&spans, from, to), want, "{name}");
    }
    assert!(!touches_archive(&[], NOON, NOON + 1000));
}

// ---- readiness ----------------------------------------------------------------------------------------------------

#[test]
fn the_page_is_ready_when_the_cameras_answered_and_the_day_it_shows_has_been_read() {
    // TEST-9: every combination.
    for cameras in [Load::Loading, Load::Ready, Load::Failed] {
        for has_camera in [false, true] {
            for listing in [Load::Loading, Load::Ready, Load::Failed] {
                let want = cameras != Load::Loading && (!has_camera || listing != Load::Loading);
                assert_eq!(
                    archive_data_ready(cameras, has_camera, listing),
                    want,
                    "{cameras:?} {has_camera} {listing:?}"
                );
            }
        }
    }
    // A failed read is an answer the page shows.
    assert!(archive_data_ready(Load::Ready, true, Load::Failed));
    // No camera: nothing to list.
    assert!(archive_data_ready(Load::Ready, false, Load::Loading));
    assert!(!archive_data_ready(Load::Loading, false, Load::Ready));
}

// ---- texts --------------------------------------------------------------------------------------------------------

#[test]
fn durations_are_read_aloud_in_the_largest_whole_units() {
    for (ms, want) in [
        (0, "0 s"),
        (999, "1 s"),
        (1_000, "1 s"),
        (45_000, "45 s"),
        (59_499, "59 s"),
        (60_000, "1 min"),
        (90_000, "1 min 30 s"),
        (300_000, "5 min"),
        (301_000, "5 min 1 s"),
        (3_600_000, "60 min"),
        (-5, "0 s"),
    ] {
        assert_eq!(duration_text(ms), want, "{ms}");
    }
}

#[test]
fn the_selection_is_described_in_the_zones_clock() {
    let utc = |_t: i64| 0;
    let plus_two = |_t: i64| 2 * 3_600_000;
    let picked = Picked {
        from_ms: NOON - 900_000,
        to_ms: NOON - 600_000,
        capped: false,
    };
    assert_eq!(
        selection_text(&utc, &picked).unwrap(),
        "11:45:00 to 11:50:00 (5 min)"
    );
    assert_eq!(
        selection_text(&plus_two, &picked).unwrap(),
        "13:45:00 to 13:50:00 (5 min)"
    );
    let outside = Picked {
        from_ms: 0,
        to_ms: 1000,
        capped: false,
    };
    assert_eq!(selection_text(&utc, &outside), None);
}

#[test]
fn the_export_file_name_is_the_camera_and_the_utc_range_and_nothing_hostile() {
    assert_eq!(
        export_file_name("cam-sub", NOON - 900_000, NOON - 600_000).unwrap(),
        "cam-sub-20260115T114500Z-20260115T115000Z.mp4"
    );
    // A camera id may hold characters a file name should not.
    let name = export_file_name("a:b+c~d", NOON, NOON + 1000).unwrap();
    assert!(name.starts_with("a_b_c_d-"), "{name}");
    for hostile in ["../x", "a/b", "a\\b", "a b", "\u{e9}", ".."] {
        let name = export_file_name(hostile, NOON, NOON + 1000).unwrap();
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "{hostile:?} -> {name}"
        );
        assert!(
            !name.contains('/') && !name.contains('\\') && !name.starts_with('.'),
            "{name}"
        );
    }
    // A long id is cut, so the name cannot grow without bound.
    let long = "c".repeat(500);
    let name = export_file_name(&long, NOON, NOON + 1000).unwrap();
    assert_eq!(
        name.len(),
        64 + "-20260115T120000Z-20260115T120001Z.mp4".len(),
        "{name}"
    );
    assert_eq!(
        export_file_name("cam", 0, 1000),
        None,
        "a time outside the range"
    );
    assert_eq!(
        export_file_name("", NOON, NOON + 1000).unwrap(),
        "clip-20260115T120000Z-20260115T120001Z.mp4"
    );
}

#[test]
fn only_so_many_spans_are_listed_and_the_rest_are_counted() {
    for (total, shown, more) in [
        (0, 0, 0),
        (1, 1, 0),
        (MAX_LISTED_SPANS, MAX_LISTED_SPANS, 0),
        (MAX_LISTED_SPANS + 1, MAX_LISTED_SPANS, 1),
        (MAX_LISTED_SPANS * 3, MAX_LISTED_SPANS, MAX_LISTED_SPANS * 2),
    ] {
        assert_eq!(listed_spans(total), (shown, more), "{total}");
    }
}

#[test]
fn the_page_notice_for_every_state_of_the_page() {
    // TEST-9: every combination, against an oracle written the other way round (the first problem in reading order).
    let loads = [Load::Loading, Load::Ready, Load::Failed];
    let mut seen = std::collections::BTreeSet::new();
    for cameras in loads {
        for has_camera in [false, true] {
            for has_day in [false, true] {
                for listing in loads {
                    for (spans, partial) in [(0, false), (3, false), (0, true), (3, true)] {
                        let got =
                            page_notice(cameras, has_camera, has_day, listing, spans, partial);
                        let want = if cameras == Load::Loading {
                            PageNotice::Loading
                        } else if cameras == Load::Failed {
                            PageNotice::CamerasFailed
                        } else if !has_camera {
                            PageNotice::NoCamera
                        } else if !has_day {
                            PageNotice::NoDay
                        } else if listing == Load::Loading {
                            PageNotice::Loading
                        } else if listing == Load::Failed {
                            PageNotice::Failed
                        } else if partial {
                            PageNotice::Partial
                        } else if spans == 0 {
                            PageNotice::Empty
                        } else {
                            PageNotice::None
                        };
                        assert_eq!(
                            got, want,
                            "{cameras:?} {has_camera} {has_day} {listing:?} {spans} {partial}"
                        );
                        seen.insert(got.attribute());
                    }
                }
            }
        }
    }
    // Every notice is reachable and has its own attribute; the text is there exactly when something is to be said.
    assert_eq!(seen.len(), 8, "{seen:?}");
    for n in [
        PageNotice::None,
        PageNotice::Loading,
        PageNotice::NoCamera,
        PageNotice::CamerasFailed,
        PageNotice::Failed,
        PageNotice::Empty,
        PageNotice::Partial,
        PageNotice::NoDay,
    ] {
        assert_eq!(n.text().is_none(), n == PageNotice::None, "{n:?}");
    }
}

// ---- #597: a cut listing and the export notice ---------------------------------------------------------------------

#[test]
fn a_cut_listing_may_hold_archive_past_the_start_of_the_last_segment_read() {
    // One hot segment read, starting at NOON and ending 10 s later; an unread one starts at or after NOON (server order is
    // started_at, id; segments may overlap by a few seconds).
    let read = [seg(NOON, NOON + 10_000, StorageTier::Hot)];
    let spans = tier_spans(&read);
    // (partial, from, to, expected).
    let table = [
        (true, NOON - 2_000, NOON, false),
        (true, NOON - 2_000, NOON + 1, true),
        (true, NOON + 1_000, NOON + 2_000, true),
        (true, NOON + 9_000, NOON + 10_001, true),
        (true, NOON + 20_000, NOON + 21_000, true),
        (false, NOON + 20_000, NOON + 21_000, false),
        (false, NOON + 9_000, NOON + 10_001, false),
    ];
    for (partial, from, to, want) in table {
        assert_eq!(
            may_touch_archive_in(&spans, cut_after(&read, partial), from, to),
            want,
            "partial {partial} {from}..{to}"
        );
    }
    // Nothing read from a cut listing: any range may be in the unread part.
    assert!(may_touch_archive_in(
        &[],
        cut_after(&[], true),
        NOON,
        NOON + 1_000
    ));
    assert!(may_touch_archive_in(
        &[],
        cut_after(&[], true),
        i64::MIN,
        i64::MIN + 1
    ));
    assert!(!may_touch_archive_in(
        &[],
        cut_after(&[], false),
        NOON,
        NOON + 1_000
    ));
    // A listed archive span counts, cut or not.
    let archive = tier_spans(&[seg(NOON, NOON + 10_000, StorageTier::Archive)]);
    assert!(may_touch_archive_in(
        &archive,
        None,
        NOON + 1_000,
        NOON + 2_000
    ));
}

#[test]
fn the_last_read_start_is_the_latest_start_whatever_the_order_and_not_a_merged_span_start() {
    let a = seg(NOON, NOON + 10_000, StorageTier::Hot);
    let b = seg(NOON + 10_000, NOON + 20_000, StorageTier::Hot);
    // Both merge into one span starting at NOON; the last segment starts 10 s later.
    assert_eq!(cut_after(&[b, a], true), Some(NOON + 10_000));
    assert_eq!(cut_after(&[a, b], true), Some(NOON + 10_000));
    assert_eq!(cut_after(&[a, b], false), None);
    assert_eq!(cut_after(&[], true), Some(i64::MIN));
    // So a range inside the first segment is not flagged by the precise rule, and is by the spans-only one.
    let spans = tier_spans(&[a, b]);
    assert!(!may_touch_archive_in(
        &spans,
        cut_after(&[a, b], true),
        NOON + 1,
        NOON + 9_000
    ));
    assert!(may_touch_archive(&spans, true, NOON + 9_000, NOON + 9_500));
}

#[test]
fn a_new_selection_clears_the_export_notice_unless_an_export_is_in_flight() {
    let all = [
        Notice::None,
        Notice::Loading,
        Notice::Failed,
        Notice::ArchiveUnavailable,
    ];
    for notice in all {
        assert_eq!(notice_on_new_selection(notice, false), Notice::None);
        assert_eq!(notice_on_new_selection(notice, true), notice);
    }
}

#[test]
fn tiers_interleaved_out_of_order_still_split_per_run() {
    // Given out of order; hot between two archive stretches that are closer than the merge gap.
    let spans = tier_spans(&[
        seg(NOON + 64_000, NOON + 120_000, StorageTier::Archive),
        seg(NOON + 60_000, NOON + 62_000, StorageTier::Hot),
        seg(NOON, NOON + 60_000, StorageTier::Archive),
    ]);
    let tiers: Vec<StorageTier> = spans.iter().map(|t| t.tier).collect();
    assert_eq!(
        tiers,
        [StorageTier::Archive, StorageTier::Hot, StorageTier::Archive]
    );
}
