//! Tests for [`LiveLimits`]. Every expected number is typed from ADR 0008 (not read back from the
//! code), so a changed default or bound fails here (TEST-8).

use super::*;

const MIB: u64 = 1024 * 1024;

fn ok(input: LiveLimitsInput) -> LiveLimits {
    LiveLimits::new(input).expect("valid limits")
}

fn err(input: LiveLimitsInput) -> LimitsError {
    LiveLimits::new(input).expect_err("refused limits")
}

#[test]
fn defaults_are_the_adr_values() {
    let l = ok(LiveLimitsInput::default());
    assert_eq!(l.tee_bytes(), 24 * MIB);
    assert_eq!(l.window_bytes(), 24 * MIB);
    assert_eq!(l.window_max_entries(), 4096);
    assert_eq!(l.window_max_age_secs(), 30);
    assert_eq!(l.window_min_ms(), 3000);
    assert_eq!(l.source_stall_secs(), 10);
    assert_eq!(l.sub_linger_secs(), 30);
    assert_eq!(l.sub_start_secs(), 8);
    assert_eq!(l.lag_persist_secs(), 3);
    assert_eq!(l.join_burst_secs(), 10);
    assert_eq!(l.write_timeout_secs(), 5);
    assert_eq!(l.idle_media_secs(), 60);
    assert_eq!(l.slot_wait_secs(), 10);
    assert_eq!(l.max_streams(), 32);
    assert_eq!(l.max_streams_per_principal(), 16);
    assert_eq!(l.remote_streams(), 8);
    assert_eq!(l.remote_streams_per_principal(), 4);
    assert_eq!(l.event_ws_max_connections(), 16);
    assert_eq!(l.clip_max_concurrent(), 4);
    assert_eq!(l.clip_max_concurrent_per_principal(), 2);
    assert_eq!(l.max_downloads(), 8);
    assert_eq!(l.max_downloads_per_principal(), 4);
    assert_eq!(l.max_media_streams_per_connection(), 12);
    assert_eq!(l.max_live_streams_per_connection(), 10);
    assert_eq!(l.max_transfer_secs(), 3600);
    assert_eq!(l.cap_sum(), 32 + 16 + 4 + 8);
}

/// `(key, min, max, setter)`: every ranged key with the ADR range typed in.
type Setter = fn(&mut LiveLimitsInput, u64);
fn ranges() -> Vec<(&'static str, u64, u64, Setter)> {
    // Narrowing is checked: every value passed is within u32 for the u32 fields.
    macro_rules! s32 {
        ($f:ident) => {
            |i: &mut LiveLimitsInput, v: u64| i.$f = u32::try_from(v).unwrap_or(u32::MAX)
        };
    }
    vec![
        ("live.tee_bytes", 18 * MIB, 128 * MIB, |i, v| {
            i.tee_bytes = v;
        }),
        ("live.window_bytes", 18 * MIB, 128 * MIB, |i, v| {
            i.window_bytes = v;
        }),
        (
            "live.window_max_entries",
            256,
            65536,
            s32!(window_max_entries),
        ),
        (
            "live.window_max_age_secs",
            5,
            120,
            s32!(window_max_age_secs),
        ),
        ("live.window_min_ms", 1000, 10000, s32!(window_min_ms)),
        ("live.source_stall_secs", 3, 60, s32!(source_stall_secs)),
        ("live.sub_linger_secs", 5, 600, s32!(sub_linger_secs)),
        ("live.sub_start_secs", 2, 30, s32!(sub_start_secs)),
        ("live.lag_persist_secs", 1, 10, s32!(lag_persist_secs)),
        ("live.join_burst_secs", 2, 30, s32!(join_burst_secs)),
        ("live.write_timeout_secs", 1, 30, s32!(write_timeout_secs)),
        ("live.idle_media_secs", 20, 300, s32!(idle_media_secs)),
        ("api.slot_wait_secs", 1, 60, s32!(slot_wait_secs)),
        ("live.max_streams", 1, 64, s32!(max_streams)),
        (
            "live.max_streams_per_principal",
            1,
            32,
            s32!(max_streams_per_principal),
        ),
        ("live.remote_streams", 0, 32, s32!(remote_streams)),
        (
            "live.remote_streams_per_principal",
            0,
            16,
            s32!(remote_streams_per_principal),
        ),
        ("clip.max_concurrent", 1, 8, s32!(clip_max_concurrent)),
        (
            "clip.max_concurrent_per_principal",
            1,
            4,
            s32!(clip_max_concurrent_per_principal),
        ),
        ("api.max_downloads", 1, 32, s32!(max_downloads)),
        (
            "api.max_downloads_per_principal",
            1,
            16,
            s32!(max_downloads_per_principal),
        ),
        (
            "live.max_media_streams_per_connection",
            3,
            12,
            s32!(max_media_streams_per_connection),
        ),
        ("api.max_transfer_secs", 60, 3600, s32!(max_transfer_secs)),
    ]
}

/// A base input where raising or lowering one key to its range edge trips no other rule.
fn roomy() -> LiveLimitsInput {
    LiveLimitsInput {
        // Far above the coherence floors so the extreme window values are legal on their own.
        window_max_age_secs: 61,
        // Keep the cap sum low and every per-principal value below its total.
        max_streams: 32,
        max_streams_per_principal: 1,
        remote_streams: 32,
        remote_streams_per_principal: 0,
        clip_max_concurrent: 4,
        clip_max_concurrent_per_principal: 1,
        max_downloads: 16,
        max_downloads_per_principal: 1,
        max_media_streams_per_connection: 12,
        max_live_streams_per_connection: Some(1),
        event_ws_max_connections: 1,
        ..LiveLimitsInput::default()
    }
}

#[test]
fn every_range_accepts_min_and_max_and_refuses_one_outside() {
    for (key, min, max, set) in ranges() {
        for v in [min, max] {
            let mut i = roomy();
            set(&mut i, v);
            // A total that is also a per-principal's total moves with it, keep the pairs legal.
            if key == "live.max_streams" {
                i.remote_streams = 0;
            }
            if key == "live.remote_streams" {
                i.remote_streams = v.min(32).try_into().unwrap_or(0);
            }
            if key == "live.max_media_streams_per_connection" {
                i.max_live_streams_per_connection = Some(1);
            }
            if key == "live.window_max_age_secs" {
                i.window_min_ms = 1000;
                i.source_stall_secs = 3;
            }
            assert!(LiveLimits::new(i).is_ok(), "{key}={v} must be accepted");
        }
        let mut i = roomy();
        set(&mut i, max + 1);
        assert_eq!(
            err(i),
            LimitsError::OutOfRange {
                key,
                value: max + 1,
                min,
                max
            },
            "{key} above max"
        );
        if let Some(below) = min.checked_sub(1) {
            let mut i = roomy();
            set(&mut i, below);
            assert_eq!(
                err(i),
                LimitsError::OutOfRange {
                    key,
                    value: below,
                    min,
                    max
                },
                "{key} below min"
            );
        }
    }
}

#[test]
fn event_bound_is_one_to_sixty_four_and_has_its_own_error() {
    for v in [1, 64] {
        let i = LiveLimitsInput {
            event_ws_max_connections: v,
            ..roomy()
        };
        assert!(LiveLimits::new(i).is_ok(), "event bound {v}");
    }
    for v in [0, 65, u32::MAX] {
        let i = LiveLimitsInput {
            event_ws_max_connections: v,
            ..roomy()
        };
        assert_eq!(err(i), LimitsError::EventBound { value: v });
    }
}

#[test]
fn sub_cap_default_is_min_ten_budget_minus_two() {
    for (budget, want) in [(3, 1), (4, 2), (11, 9), (12, 10)] {
        let i = LiveLimitsInput {
            max_media_streams_per_connection: budget,
            max_live_streams_per_connection: None,
            ..LiveLimitsInput::default()
        };
        assert_eq!(
            ok(i).max_live_streams_per_connection(),
            want,
            "budget {budget}"
        );
    }
}

#[test]
fn sub_cap_range_is_one_to_ten() {
    for v in [1, 10] {
        let i = LiveLimitsInput {
            max_live_streams_per_connection: Some(v),
            ..LiveLimitsInput::default()
        };
        assert_eq!(ok(i).max_live_streams_per_connection(), v);
    }
    for v in [0, 11] {
        let i = LiveLimitsInput {
            max_live_streams_per_connection: Some(v),
            ..LiveLimitsInput::default()
        };
        assert_eq!(
            err(i),
            LimitsError::OutOfRange {
                key: "live.max_live_streams_per_connection",
                value: u64::from(v),
                min: 1,
                max: 10
            }
        );
    }
}

#[test]
fn sub_cap_above_budget_minus_two_is_refused_naming_both_keys() {
    // budget 11 allows 9, refuses 10.
    let mk = |sub| LiveLimitsInput {
        max_media_streams_per_connection: 11,
        max_live_streams_per_connection: Some(sub),
        ..LiveLimitsInput::default()
    };
    assert!(LiveLimits::new(mk(9)).is_ok());
    let e = err(mk(10));
    assert_eq!(
        e,
        LimitsError::SubCapAboveBudget {
            sub_cap: 10,
            budget: 11
        }
    );
    let msg = e.to_string();
    assert!(
        msg.contains("live.max_live_streams_per_connection"),
        "{msg}"
    );
    assert!(
        msg.contains("live.max_media_streams_per_connection"),
        "{msg}"
    );
    // The minimum budget leaves room for one live tile only.
    let i = LiveLimitsInput {
        max_media_streams_per_connection: 3,
        max_live_streams_per_connection: Some(2),
        ..LiveLimitsInput::default()
    };
    assert_eq!(
        err(i),
        LimitsError::SubCapAboveBudget {
            sub_cap: 2,
            budget: 3
        }
    );
}

#[test]
fn a_per_principal_value_above_its_total_is_refused() {
    type Case = (
        &'static str,
        &'static str,
        fn(&mut LiveLimitsInput, u32, u32),
    );
    let cases: [Case; 4] = [
        (
            "live.max_streams_per_principal",
            "live.max_streams",
            |i, pp, t| {
                i.max_streams = t;
                i.max_streams_per_principal = pp;
                i.remote_streams = 0;
                i.remote_streams_per_principal = 0;
            },
        ),
        (
            "clip.max_concurrent_per_principal",
            "clip.max_concurrent",
            |i, pp, t| {
                i.clip_max_concurrent = t;
                i.clip_max_concurrent_per_principal = pp;
            },
        ),
        (
            "api.max_downloads_per_principal",
            "api.max_downloads",
            |i, pp, t| {
                i.max_downloads = t;
                i.max_downloads_per_principal = pp;
            },
        ),
        (
            "live.remote_streams_per_principal",
            "live.remote_streams",
            |i, pp, t| {
                i.remote_streams = t;
                i.remote_streams_per_principal = pp;
            },
        ),
    ];
    for (key, total_key, set) in cases {
        let mut at = LiveLimitsInput::default();
        set(&mut at, 3, 3);
        assert!(LiveLimits::new(at).is_ok(), "{key} equal to total is legal");
        let mut over = LiveLimitsInput::default();
        set(&mut over, 4, 3);
        assert_eq!(
            err(over),
            LimitsError::AboveTotal {
                key,
                value: 4,
                total_key,
                total: 3
            },
            "{key}"
        );
    }
}

#[test]
fn remote_streams_above_the_live_total_is_refused() {
    let mk = |remote| LiveLimitsInput {
        max_streams: 8,
        max_streams_per_principal: 4,
        remote_streams: remote,
        remote_streams_per_principal: 0,
        ..LiveLimitsInput::default()
    };
    assert!(LiveLimits::new(mk(8)).is_ok());
    assert_eq!(
        err(mk(9)),
        LimitsError::AboveTotal {
            key: "live.remote_streams",
            value: 9,
            total_key: "live.max_streams",
            total: 8
        }
    );
}

#[test]
fn window_age_must_exceed_min_plus_three_and_a_half_seconds() {
    let mk = |age, min_ms| LiveLimitsInput {
        window_max_age_secs: age,
        window_min_ms: min_ms,
        source_stall_secs: 3,
        ..LiveLimitsInput::default()
    };
    // 2500 ms + 3.5 s = 6.0 s: 6 is not above it, 7 is.
    assert!(LiveLimits::new(mk(7, 2500)).is_ok());
    assert_eq!(
        err(mk(6, 2500)),
        LimitsError::WindowAgeNotAboveMin {
            age_secs: 6,
            min_ms: 2500
        }
    );
    // 2501 ms + 3.5 s = 6.001 s: 6 fails (a whole-second truncation would let it through).
    assert_eq!(
        err(mk(6, 2501)),
        LimitsError::WindowAgeNotAboveMin {
            age_secs: 6,
            min_ms: 2501
        }
    );
    // The widest legal min needs 14 s.
    assert!(LiveLimits::new(mk(14, 10000)).is_ok());
    assert!(matches!(
        err(mk(13, 10000)),
        LimitsError::WindowAgeNotAboveMin { .. }
    ));
}

#[test]
fn window_age_must_exceed_source_stall() {
    let mk = |age, stall| LiveLimitsInput {
        window_max_age_secs: age,
        source_stall_secs: stall,
        window_min_ms: 1000,
        ..LiveLimitsInput::default()
    };
    assert!(LiveLimits::new(mk(11, 10)).is_ok());
    assert_eq!(
        err(mk(10, 10)),
        LimitsError::WindowAgeNotAboveStall {
            age_secs: 10,
            stall_secs: 10
        }
    );
    assert!(LiveLimits::new(mk(61, 60)).is_ok());
    assert!(matches!(
        err(mk(60, 60)),
        LimitsError::WindowAgeNotAboveStall { .. }
    ));
}

#[test]
fn cap_sum_is_at_most_128() {
    let mk = |streams, events, clips, downloads| LiveLimitsInput {
        max_streams: streams,
        max_streams_per_principal: 1,
        remote_streams: 0,
        remote_streams_per_principal: 0,
        event_ws_max_connections: events,
        clip_max_concurrent: clips,
        clip_max_concurrent_per_principal: 1,
        max_downloads: downloads,
        max_downloads_per_principal: 1,
        ..LiveLimitsInput::default()
    };
    // Exactly 128.
    assert_eq!(ok(mk(64, 56, 4, 4)).cap_sum(), 128);
    // 129.
    assert_eq!(
        err(mk(64, 57, 4, 4)),
        LimitsError::CapSumTooLarge { sum: 129, max: 128 }
    );
    // Each term counts (a dropped term would let one of these through).
    assert!(matches!(
        err(mk(65 - 1, 64, 4, 4)),
        LimitsError::CapSumTooLarge { sum: 136, .. }
    ));
    assert!(matches!(
        err(mk(64, 40, 8, 17)),
        LimitsError::CapSumTooLarge { sum: 129, .. }
    ));
    assert!(matches!(
        err(mk(64, 40, 9 - 1, 17)),
        LimitsError::CapSumTooLarge { .. }
    ));
    // The ADR's worked example: 32 + 64 + 4 + 8 = 108.
    assert_eq!(ok(mk(32, 64, 4, 8)).cap_sum(), 108);
}

#[test]
fn check_cap_sum_is_the_one_function() {
    assert_eq!(check_cap_sum(32, 64, 4, 8), Ok(108));
    assert_eq!(check_cap_sum(64, 32, 8, 24), Ok(128));
    assert_eq!(
        check_cap_sum(64, 32, 8, 25),
        Err(LimitsError::CapSumTooLarge { sum: 129, max: 128 })
    );
    // No wrap on the largest inputs (SEC-3).
    assert_eq!(
        check_cap_sum(u32::MAX, u32::MAX, u32::MAX, u32::MAX),
        Err(LimitsError::CapSumTooLarge {
            sum: u32::MAX,
            max: 128
        })
    );
}

#[test]
fn every_error_variant_has_a_distinct_lowercase_message() {
    let all = [
        LimitsError::OutOfRange {
            key: "k",
            value: 1,
            min: 2,
            max: 3,
        },
        LimitsError::EventBound { value: 0 },
        LimitsError::AboveTotal {
            key: "a",
            value: 2,
            total_key: "b",
            total: 1,
        },
        LimitsError::SubCapAboveBudget {
            sub_cap: 3,
            budget: 4,
        },
        LimitsError::WindowAgeNotAboveMin {
            age_secs: 1,
            min_ms: 2,
        },
        LimitsError::WindowAgeNotAboveStall {
            age_secs: 1,
            stall_secs: 2,
        },
        LimitsError::CapSumTooLarge { sum: 200, max: 128 },
    ];
    let msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    for m in &msgs {
        assert!(m.chars().next().is_some_and(char::is_lowercase), "{m}");
        assert!(!m.ends_with('.'), "{m}");
    }
    let mut dedup = msgs.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(dedup.len(), msgs.len());
}
