//! The player's pure decisions.

use super::*;
use crate::stream::capabilities::Capabilities;

#[test]
fn the_answer_table() {
    use Answer::{Refused, Retry, SessionEnded, Stream, UseWs};
    let r = |s| Retry { after_secs: s };
    // (status, code, Retry-After, expected)
    let table: [(u16, Option<&str>, Option<u32>, Answer); 26] = [
        (200, None, None, Stream),
        (200, Some("anything"), None, Stream),
        (401, None, None, SessionEnded),
        (401, Some("unauthenticated"), Some(3), SessionEnded),
        (403, Some("transport_not_allowed"), None, UseWs),
        (403, Some("csrf_failed"), None, Refused(Why::Forbidden)),
        (403, None, None, Refused(Why::Forbidden)),
        (503, Some("use_ws"), Some(5), UseWs),
        (503, Some("connection_busy"), Some(2), r(2)),
        (503, None, None, r(DEFAULT_RETRY_SECS)),
        (503, None, Some(0), r(1)),
        (503, None, Some(7), r(7)),
        (503, None, Some(100_000), r(MAX_RETRY_SECS)),
        (429, None, Some(4), r(4)),
        (429, None, None, r(DEFAULT_RETRY_SECS)),
        (404, None, None, Refused(Why::NotFound)),
        (
            422,
            Some("codec_unsupported"),
            None,
            Refused(Why::Unsupported),
        ),
        (
            422,
            Some("b_frames_unsupported"),
            None,
            Refused(Why::Unsupported),
        ),
        (400, None, None, Refused(Why::Rejected)),
        (408, None, None, r(DEFAULT_RETRY_SECS)),
        (408, Some("request_timeout"), Some(7), r(7)),
        (405, None, None, Refused(Why::Rejected)),
        (500, None, None, r(DEFAULT_RETRY_SECS)),
        (502, None, Some(9), r(9)),
        (204, None, None, r(DEFAULT_RETRY_SECS)),
        (302, None, None, r(DEFAULT_RETRY_SECS)),
    ];
    for (status, code, after, want) in table {
        assert_eq!(
            answer(status, code, after),
            want,
            "{status} {code:?} {after:?}"
        );
    }
}

#[test]
fn use_ws_needs_both_its_status_and_its_code() {
    // The same code on another status, or the status with another code, is not a request to switch.
    assert_ne!(answer(403, Some("use_ws"), None), Answer::UseWs);
    assert_ne!(
        answer(503, Some("transport_not_allowed"), None),
        Answer::UseWs
    );
    assert_ne!(answer(200, Some("use_ws"), None), Answer::UseWs);
}

#[test]
fn the_backoff_doubles_from_half_a_second_to_eight_with_jitter_inside_its_step() {
    let steps = [500_u32, 1000, 2000, 4000, 8000, 8000, 8000];
    // Full jitter value 1000 gives the whole step; 0 gives half of it.
    let mut whole = Backoff::new();
    let mut half = Backoff::new();
    let mut mid = Backoff::new();
    for step in steps {
        assert_eq!(whole.next_delay_ms(1000), step);
        assert_eq!(half.next_delay_ms(0), step / 2);
        let m = mid.next_delay_ms(500);
        assert_eq!(m, step / 2 + step / 4);
    }
    // A jitter above 1000 is clamped.
    assert_eq!(Backoff::new().next_delay_ms(u32::MAX), 500);
}

#[test]
fn the_backoff_never_leaves_its_bounds_however_many_failures() {
    let mut b = Backoff::new();
    for i in 0..10_000_u32 {
        let d = b.next_delay_ms(i % 1500);
        assert!(
            (BACKOFF_FIRST_MS / 2..=BACKOFF_MAX_MS).contains(&d),
            "{d} at {i}"
        );
    }
}

#[test]
fn the_backoff_resets_only_after_ten_seconds_of_media() {
    let mut b = Backoff::new();
    b.next_delay_ms(1000);
    b.next_delay_ms(1000);
    b.next_delay_ms(1000);
    // 9.999 s of media does not reset: the next delay is the fourth step.
    b.connection_ended(BACKOFF_RESET_MEDIA_MS - 1);
    assert_eq!(b.next_delay_ms(1000), 4000);
    // 10 s does.
    b.connection_ended(BACKOFF_RESET_MEDIA_MS);
    assert_eq!(b.next_delay_ms(1000), 500);
    // A connection that delivered nothing never resets.
    b.connection_ended(0);
    assert_eq!(b.next_delay_ms(1000), 1000);
}

const SUB_ALL: Profile = Profile {
    stream: Role::Sub,
    mode: Mode::All,
};
const MAIN_ALL: Profile = Profile {
    stream: Role::Main,
    mode: Mode::All,
};

fn run(start: Profile, ends: &[(EndReason, u64)]) -> (Profile, Vec<Option<Profile>>) {
    let mut e = Escalation::new(start);
    let changes = ends.iter().map(|&(r, t)| e.on_end(r, t)).collect();
    (e.profile(), changes)
}

#[test]
fn three_lagged_within_five_minutes_fall_back_to_sub_then_to_keyframes() {
    let l = EndReason::Lagged;
    // From main: the third lagged goes to sub, three more go to keyframes, then nothing is left.
    let ends = [
        (l, 0),
        (l, 1000),
        (l, 2000),
        (l, 3000),
        (l, 4000),
        (l, 5000),
        (l, 6000),
        (l, 7000),
        (l, 8000),
    ];
    let (end, changes) = run(MAIN_ALL, &ends);
    let sub = Profile {
        stream: Role::Sub,
        mode: Mode::All,
    };
    let keys = Profile {
        stream: Role::Sub,
        mode: Mode::Keyframes,
    };
    assert_eq!(
        changes,
        [
            None,
            None,
            Some(sub),
            None,
            None,
            Some(keys),
            None,
            None,
            None
        ]
    );
    assert_eq!(end, keys);
    // From sub: the third lagged goes to keyframes.
    let (end, _) = run(SUB_ALL, &ends[..3]);
    assert_eq!(end, keys);
}

#[test]
fn the_lagged_window_is_five_minutes_inclusive() {
    let l = EndReason::Lagged;
    // Third one exactly 300 s after the first: still within.
    assert_eq!(
        run(SUB_ALL, &[(l, 0), (l, 1), (l, LAG_WINDOW_MS)]).0.mode,
        Mode::Keyframes
    );
    // One millisecond later: the first has aged out, so only two count.
    assert_eq!(
        run(SUB_ALL, &[(l, 0), (l, 1), (l, LAG_WINDOW_MS + 1)])
            .0
            .mode,
        Mode::All
    );
    // Two lagged never fall back.
    assert_eq!(run(SUB_ALL, &[(l, 0), (l, 1)]).0, SUB_ALL);
}

#[test]
fn three_restarted_within_sixty_seconds_switch_to_keyframes() {
    let r = EndReason::Restarted;
    let (end, changes) = run(MAIN_ALL, &[(r, 0), (r, 100), (r, 200)]);
    assert_eq!(
        end,
        Profile {
            stream: Role::Main,
            mode: Mode::Keyframes
        }
    );
    assert_eq!(changes.last().copied().flatten(), Some(end));
    assert_eq!(
        run(MAIN_ALL, &[(r, 0), (r, 100), (r, RESTART_WINDOW_MS + 100)]).0,
        MAIN_ALL
    );
    assert_eq!(
        run(MAIN_ALL, &[(r, 0), (r, 100), (r, RESTART_WINDOW_MS)])
            .0
            .mode,
        Mode::Keyframes
    );
    // Already keyframes: no change to report.
    let keys = Profile {
        stream: Role::Sub,
        mode: Mode::Keyframes,
    };
    let (end, changes) = run(keys, &[(r, 0), (r, 1), (r, 2)]);
    assert_eq!(end, keys);
    assert_eq!(changes, [None, None, None]);
}

#[test]
fn other_ends_and_mixed_ends_do_not_count_toward_either_fallback() {
    use EndReason::{Auth, Lagged, Restarted, Shutdown, SourceLost};
    let ends = [
        (SourceLost, 0),
        (Auth, 1),
        (Shutdown, 2),
        (SourceLost, 3),
        (Lagged, 4),
        (Restarted, 5),
        (Lagged, 6),
        (Restarted, 7),
    ];
    assert_eq!(run(MAIN_ALL, &ends).0, MAIN_ALL);
}

#[test]
fn the_end_lists_stay_bounded() {
    let mut e = Escalation::new(SUB_ALL);
    for t in 0..10_000_u64 {
        // Spread wider than the window so nothing ever falls back, and the list is trimmed each time.
        e.on_end(EndReason::Lagged, t.saturating_mul(LAG_WINDOW_MS + 1));
        e.on_end(
            EndReason::Restarted,
            t.saturating_mul(RESTART_WINDOW_MS + 1),
        );
        assert!(e.lagged.len() <= LAG_LIMIT && e.restarted.len() <= RESTART_LIMIT);
    }
    assert_eq!(e.profile(), SUB_ALL);
}

#[test]
fn a_tile_streams_only_when_in_view_visible_and_uncovered() {
    for in_view in [false, true] {
        for visible in [false, true] {
            for covered in [false, true] {
                assert_eq!(
                    should_stream(in_view, visible, covered),
                    in_view && visible && !covered,
                    "{in_view} {visible} {covered}"
                );
            }
        }
    }
}

#[test]
fn the_swipe_down_table() {
    let table = [
        (0.0, 80.0, true),
        (0.0, 79.9, false),
        (10.0, 200.0, true),
        (-10.0, 200.0, true),
        (100.0, 200.0, false),
        (100.0, 200.1, true),
        (0.0, -200.0, false),
        (0.0, 0.0, false),
        (f64::NAN, 200.0, false),
        (0.0, f64::INFINITY, false),
    ];
    for (dx, dy, want) in table {
        assert_eq!(is_swipe_down(dx, dy), want, "{dx} {dy}");
    }
}

#[test]
fn the_websocket_url_follows_the_page_origin() {
    let ok = [
        ("https:", "wl.example", "/p?q=1", "wss://wl.example/p?q=1"),
        ("http:", "127.0.0.1:8080", "/p", "ws://127.0.0.1:8080/p"),
        ("http:", "[::1]:3000", "/p", "ws://[::1]:3000/p"),
    ];
    for (proto, host, path, want) in ok {
        assert_eq!(ws_url(proto, host, path).as_deref(), Some(want));
    }
    // Any host of the page's own origin gets its socket: underscores, the longest DNS name with a port.
    let longest = format!("{}:65535", "a".repeat(253));
    for host in ["nvr_1.lan", "wardenlens_api:8080", longest.as_str()] {
        assert_eq!(
            ws_url("http:", host, "/p").as_deref(),
            Some(format!("ws://{host}/p").as_str())
        );
    }
    let bad = [
        ("ftp:", "h", "/p"),
        ("", "h", "/p"),
        ("https", "h", "/p"),
        ("http:", "", "/p"),
        ("http:", "a/b", "/p"),
        ("http:", "a@b", "/p"),
        ("http:", "a b", "/p"),
        ("http:", "a\\b", "/p"),
        ("http:", "a?b", "/p"),
        ("http:", "a#b", "/p"),
        ("http:", "a%40b", "/p"),
        ("http:", "a\nb", "/p"),
        ("http:", "h", "p"),
        ("http:", "h", ""),
    ];
    for (proto, host, path) in bad {
        assert_eq!(
            ws_url(proto, host, path),
            None,
            "{proto:?} {host:?} {path:?}"
        );
    }
    // `//evil/p` begins with '/', and joined to the host it is still a path on that host.
    assert_eq!(
        ws_url("http:", "h", "//evil/p").as_deref(),
        Some("ws://h//evil/p")
    );
}

#[test]
fn a_retry_waits_for_the_longer_of_retry_after_and_the_backoff() {
    // (Retry-After seconds, backoff delay ms, wait ms)
    let table = [
        (1, 4_000, 4_000),
        (1, 1_000, 1_000),
        (5, 4_000, 5_000),
        (60, 8_000, 60_000),
        (0, 250, 250),
        (u32::MAX, 8_000, u32::MAX),
    ];
    for (secs, backoff, want) in table {
        assert_eq!(retry_wait_ms(secs, backoff), want, "{secs} {backoff}");
    }
}

#[test]
fn a_camera_without_a_sub_stream_never_falls_back_to_one() {
    // Main -> Sub would be a 404 forever for such a camera: it goes straight to keyframes of the main stream.
    let l = EndReason::Lagged;
    let lagged = |n: u64| (0..n).map(move |i| (l, i * 1000)).collect::<Vec<_>>();
    let mut e = Escalation::new(MAIN_ALL).without_sub();
    let changes: Vec<_> = lagged(9).iter().map(|&(r, t)| e.on_end(r, t)).collect();
    let main_keyframes = Profile {
        stream: Role::Main,
        mode: Mode::Keyframes,
    };
    assert_eq!(
        changes,
        [
            None,
            None,
            Some(main_keyframes),
            None,
            None,
            None,
            None,
            None,
            None
        ]
    );
    assert_eq!(e.profile(), main_keyframes);
    // The same tile with a sub stream still goes main -> sub first.
    let mut e = Escalation::new(MAIN_ALL);
    let changes: Vec<_> = lagged(3).iter().map(|&(r, t)| e.on_end(r, t)).collect();
    assert_eq!(changes, [None, None, Some(SUB_ALL)]);
}

#[test]
fn the_fallback_table_by_start_profile_and_sub_stream() {
    let keys = |stream| Profile {
        stream,
        mode: Mode::Keyframes,
    };
    // (start, has_sub, profile after three lagged ends, profile after six)
    let table = [
        (MAIN_ALL, true, SUB_ALL, keys(Role::Sub)),
        (MAIN_ALL, false, keys(Role::Main), keys(Role::Main)),
        (SUB_ALL, true, keys(Role::Sub), keys(Role::Sub)),
        (keys(Role::Main), false, keys(Role::Main), keys(Role::Main)),
        (keys(Role::Main), true, SUB_KEYS_FROM_MAIN, keys(Role::Sub)),
    ];
    for (start, has_sub, after3, after6) in table {
        let mut e = Escalation::new(start);
        if !has_sub {
            e = e.without_sub();
        }
        for i in 0..3 {
            e.on_end(EndReason::Lagged, i);
        }
        assert_eq!(e.profile(), after3, "{start:?} sub={has_sub}");
        for i in 3..6 {
            e.on_end(EndReason::Lagged, i);
        }
        assert_eq!(e.profile(), after6, "{start:?} sub={has_sub}");
    }
}

/// Main keyframes with a sub stream available: the first fallback is to the sub stream, in the same mode.
const SUB_KEYS_FROM_MAIN: Profile = Profile {
    stream: Role::Sub,
    mode: Mode::Keyframes,
};

#[test]
fn the_protocol_is_read_from_the_next_hop_string() {
    let table = [
        ("h2", Protocol::Multiplexed),
        ("h3", Protocol::Multiplexed),
        ("http/1.1", Protocol::Http1),
        ("http/1.0", Protocol::Http1),
        ("", Protocol::Unknown),
        ("H2", Protocol::Unknown),
        ("HTTP/1.1", Protocol::Unknown),
        ("h2c", Protocol::Unknown),
        ("h3-29", Protocol::Unknown),
        ("spdy/3.1", Protocol::Unknown),
        ("quic", Protocol::Unknown),
        (" h2", Protocol::Unknown),
        ("http/1.1 ", Protocol::Unknown),
    ];
    for (hop, want) in table {
        assert_eq!(Protocol::from_next_hop(hop), want, "{hop:?}");
    }
}

/// ADR 0008 section 8: HTTP only for a local client on a multiplexed connection and only up to the per-connection
/// budget; everything else (an HTTP/1.1 page, loopback included; a remote client) is a WebSocket.
#[test]
fn the_transport_table_by_protocol_class_and_open_http_tiles() {
    use Class::{Local, Remote};
    use Protocol::{Http1, Multiplexed, Unknown};
    use Transport::{Http, Ws};
    let last = LIVE_STREAMS_PER_CONNECTION - 1;
    let full = LIVE_STREAMS_PER_CONNECTION;
    let table = [
        (Multiplexed, Local, 0, Http),
        (Multiplexed, Local, last, Http),
        (Multiplexed, Local, full, Ws),
        (Multiplexed, Local, full + 1, Ws),
        (Multiplexed, Local, usize::MAX, Ws),
        (Multiplexed, Remote, 0, Ws),
        (Multiplexed, Remote, last, Ws),
        (Multiplexed, Remote, full, Ws),
        (Http1, Local, 0, Ws),
        (Http1, Local, last, Ws),
        (Http1, Local, full, Ws),
        (Http1, Remote, 0, Ws),
        (Http1, Remote, full, Ws),
        (Unknown, Local, 0, Ws),
        (Unknown, Local, full, Ws),
        (Unknown, Remote, 0, Ws),
    ];
    for (protocol, class, open, want) in table {
        assert_eq!(
            pick_transport(protocol, class, open),
            want,
            "{protocol:?} {class:?} {open}"
        );
    }
    assert_eq!(LIVE_STREAMS_PER_CONNECTION, 10);
}

/// #647 (TEST-9, one row per end reason): which ends of a stream end the page's session. Only the credential's own end
/// does: every other end is the stream's, and a tile that ended the session for it would sign the user out of a camera
/// that went away.
#[test]
fn only_an_auth_end_ends_the_session() {
    let table = [
        (EndReason::Restarted, false),
        (EndReason::Lagged, false),
        (EndReason::SourceLost, false),
        (EndReason::Auth, true),
        (EndReason::Shutdown, false),
    ];
    assert_eq!(table.len(), EndReason::ALL.len(), "a row per reason");
    for (reason, want) in table {
        assert_eq!(ends_session(reason), want, "{reason:?}");
    }
}

/// #647: a `401` is the one HTTP answer that ends the session, and every status that is not a `401` is not one.
#[test]
fn only_a_401_answer_is_the_session_ending_answer() {
    for status in 100_u16..=599 {
        let ends = matches!(answer(status, None, None), Answer::SessionEnded);
        assert_eq!(ends, status == 401, "status {status}");
        let ends = matches!(
            answer(status, Some("unauthenticated"), Some(3)),
            Answer::SessionEnded
        );
        assert_eq!(ends, status == 401, "status {status} with a code");
    }
}

/// #570: the transport with and without the server's advice, over every combination of what the page detects, what the
/// server advises, the page's class and the number of HTTP tiles open, with the budget at -1, exact and +1.
#[test]
fn the_server_advice_decides_when_it_is_given_and_detection_when_it_is_not() {
    let protocols = [Protocol::Multiplexed, Protocol::Http1, Protocol::Unknown];
    let classes = [Class::Local, Class::Remote];
    let advice = [None, Some(Transport::Http), Some(Transport::Ws)];
    let budgets = [None, Some(1_usize), Some(4), Some(10)];
    for protocol in protocols {
        for class in classes {
            for advised in advice {
                for budget in budgets {
                    let known = Capabilities {
                        recommended: advised,
                        live_streams_per_connection: budget,
                        recap_window_secs: None,
                    };
                    let cap = budget.unwrap_or(LIVE_STREAMS_PER_CONNECTION);
                    for open in [0, cap.saturating_sub(1), cap, cap + 1] {
                        // The expectation is spelled out, not computed by the code under test.
                        let multiplexed = match advised {
                            Some(Transport::Http) => protocol != Protocol::Http1,
                            Some(Transport::Ws) => false,
                            None => protocol == Protocol::Multiplexed,
                        };
                        let want = if multiplexed && class == Class::Local && open < cap {
                            Transport::Http
                        } else {
                            Transport::Ws
                        };
                        assert_eq!(
                            pick_transport_with(protocol, class, open, known),
                            want,
                            "{protocol:?} {class:?} advised {advised:?} budget {budget:?} open {open}"
                        );
                    }
                }
            }
        }
    }
}

/// Without any advice the new function is the old one, so a failed or invalid fetch changes nothing.
#[test]
fn no_advice_is_the_detection_of_before() {
    for protocol in [Protocol::Multiplexed, Protocol::Http1, Protocol::Unknown] {
        for class in [Class::Local, Class::Remote] {
            for open in 0..=LIVE_STREAMS_PER_CONNECTION + 1 {
                assert_eq!(
                    pick_transport_with(protocol, class, open, Capabilities::NONE),
                    pick_transport(protocol, class, open)
                );
            }
        }
    }
}

/// The precedence of the advice (ADR 0008 section 8, #570 round 2), one row per protocol and advice: `ws` always wins;
/// `http` applies unless the page positively read HTTP/1.x (behind a trusted proxy the server describes the proxy's hop,
/// not the browser's); with no advice the page's own reading decides, and an unknown reading is not multiplexed.
/// Round 1 pinned `(Http1, http) -> Http` here, which was the defect.
#[test]
fn the_advice_and_the_pages_own_reading_by_protocol() {
    use Protocol::{Http1, Multiplexed, Unknown};
    use Transport::{Http, Ws};
    let table = [
        (Multiplexed, None, Http),
        (Multiplexed, Some(Http), Http),
        (Multiplexed, Some(Ws), Ws),
        (Http1, None, Ws),
        (Http1, Some(Http), Ws),
        (Http1, Some(Ws), Ws),
        (Unknown, None, Ws),
        (Unknown, Some(Http), Http),
        (Unknown, Some(Ws), Ws),
    ];
    for (protocol, recommended, want) in table {
        let known = Capabilities {
            recommended,
            live_streams_per_connection: None,
            recap_window_secs: None,
        };
        assert_eq!(
            pick_transport_with(protocol, Class::Local, 0, known),
            want,
            "{protocol:?} advised {recommended:?}"
        );
        // A page that was refused HTTP stays on the WebSocket whatever the advice says.
        assert_eq!(
            pick_transport_with(protocol, Class::Remote, 0, known),
            Ws,
            "remote {protocol:?} advised {recommended:?}"
        );
    }
}
