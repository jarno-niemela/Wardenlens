//! #647 round 1 adversary: a `401` (HTTP) or an auth end (WebSocket) on a live stream tile ends the session at once,
//! under the token the tile's connection was opened under.
//!
//! The tile glue (`player::session_loop`) is wasm only. These rows drive what it drives on the host: the stream's own
//! decisions (`stream::plan::answer`, `stream::plan::ends_session`, `stream::socket::Session::on_close`/`on_text`) and
//! what `end_session_from` applies (`SessionState::after_unauthenticated_from(opened_under)`).

#![expect(
    clippy::expect_used,
    reason = "test code: a fixture that does not parse must fail the test loudly"
)]

use wardenlens_ui::api::types::Bootstrap;
use wardenlens_ui::event_stream::{Recheck, TileAuth, TileAuthEnd, TileNext};
use wardenlens_ui::session::{SessionState, guard};
use wardenlens_ui::stream::EndReason;
use wardenlens_ui::stream::plan::{Answer, answer, ends_session};
use wardenlens_ui::stream::socket::{CLOSE_AUTH, Session};

fn boot(user: &str, token: &str) -> Bootstrap {
    serde_json::from_str(&format!(
        r#"{{"user":{{"name":"{user}","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2,"ui_bundle":null}}"#
    ))
    .expect("bootstrap")
}

fn active(user: &str, token: &str) -> SessionState {
    SessionState::from_bootstrap(Ok(boot(user, token)))
}

/// What the tile leaves the page's session at, when its connection opened under `opened_under` ends the session.
fn tile_ends(now: &SessionState, opened_under: Option<&str>) -> SessionState {
    now.after_unauthenticated_from(opened_under)
}

/// Every state the page can hold, crossed with every token a tile can have opened under (the current one, another one,
/// none, the empty string, a prefix and an extension of the current one).
#[test]
fn a_tile_ends_only_the_session_its_connection_was_opened_under() {
    let now = active("viewer-1", "TOKEN-A");
    let rows: &[(Option<&str>, bool)] = &[
        (Some("TOKEN-A"), true),
        (Some("TOKEN-B"), false),
        (None, false),
        (Some(""), false),
        (Some("TOKEN-"), false),
        (Some("TOKEN-AA"), false),
        (Some("token-a"), false),
        (Some("TOKEN-A "), false),
    ];
    for (opened_under, ends) in rows {
        let after = tile_ends(&now, *opened_under);
        if *ends {
            assert_eq!(after, SessionState::Anonymous, "{opened_under:?}");
        } else {
            assert_eq!(after, now, "{opened_under:?}");
        }
    }
    // A state that is not signed in ends as `after_error(Unauthenticated)` says, whatever the tile's token.
    for state in [
        SessionState::Anonymous,
        SessionState::Unavailable,
        SessionState::Failed,
    ] {
        for opened_under in [None, Some("TOKEN-A")] {
            let after = tile_ends(&state, opened_under);
            assert!(
                after == state || after == SessionState::Anonymous,
                "{state:?} {opened_under:?} -> {after:?}"
            );
        }
    }
}

/// Two tiles of one page meet the `401` together: the first ends the session, the second finds it ended. The second end is
/// a no-op, and the route guard's answer at the login page is a fixed point (no second navigation, `next` kept).
#[test]
fn two_tiles_ending_the_same_session_end_it_once_and_the_guard_settles() {
    let now = active("viewer-1", "T1");
    let first = tile_ends(&now, Some("T1"));
    assert_eq!(first, SessionState::Anonymous);
    let second = tile_ends(&first, Some("T1"));
    assert_eq!(second, SessionState::Anonymous);
    let target = guard(&second, "/live", None).expect("Live goes to login");
    assert_eq!(target, "/login?next=%2Flive");
    assert_eq!(guard(&second, "/login", Some("/live")), None);
}

/// Order of tiles across a sign-out and a new sign-in: the old tile's late `401` (T1) after the new sign-in (T2) ends
/// nothing; the new tile's own `401` (T2) ends the new session; then the old one is a no-op again.
#[test]
fn an_old_tiles_late_end_in_any_order_never_ends_a_newer_sign_in() {
    let t1 = active("viewer-1", "T1");
    let gone = tile_ends(&t1, Some("T1"));
    let t2 = active("viewer-1", "T2");
    assert_eq!(gone, SessionState::Anonymous);
    assert_eq!(tile_ends(&t2, Some("T1")), t2);
    // Another user signed in on the same page: the old user's tile ends nothing either.
    let other = active("viewer-2", "T3");
    assert_eq!(tile_ends(&other, Some("T1")), other);
    assert_eq!(tile_ends(&other, Some("T2")), other);
    assert_eq!(tile_ends(&t2, Some("T2")), SessionState::Anonymous);
}

/// Only a `401` is the session-ending HTTP answer, whatever body `code` and `Retry-After` come with: the codes a server
/// may put on other statuses (`unauthenticated`, `csrf_failed`, `use_ws`, `transport_not_allowed`) never turn a `403`,
/// `407`, `419`, `440`, `498`, `499`, a `5xx` or a status out of range into a session end, and a `401` with any of them is
/// one.
#[test]
fn only_a_401_ends_the_session_whatever_the_code_and_retry_after() {
    let codes = [
        None,
        Some("unauthenticated"),
        Some("csrf_failed"),
        Some("use_ws"),
        Some("transport_not_allowed"),
        Some("session_expired"),
        Some(""),
    ];
    let statuses = [
        0_u16,
        1,
        99,
        400,
        401,
        402,
        403,
        407,
        419,
        440,
        498,
        499,
        500,
        503,
        511,
        600,
        4401,
        u16::MAX,
    ];
    for status in statuses {
        for code in codes {
            for retry in [None, Some(0), Some(u32::MAX)] {
                let ends = matches!(answer(status, code, retry), Answer::SessionEnded);
                assert_eq!(ends, status == 401, "{status} {code:?} {retry:?}");
            }
        }
    }
}

/// A browser reports a refused upgrade (any HTTP status, the `401` of a revoked session included) as close `1006`, and a
/// network drop as `1006` or `1001`: none of them is an auth end. Only `4401`, or an `end` `auth` message before the
/// close, ends the session; every other close code of the whole `u16` range is not one.
#[test]
fn only_the_4401_close_or_an_auth_end_message_ends_the_session_over_every_close_code() {
    for code in 0..=u16::MAX {
        let ended = Session::new().on_close(code);
        assert_eq!(
            ends_session(ended.reason),
            code == CLOSE_AUTH,
            "close {code} -> {:?}",
            ended.reason
        );
    }
    assert_eq!(CLOSE_AUTH, 4401);
    // An `end` `auth` before the close makes any later close an auth end, `1006` and `1000` included; an `end` with any
    // other reason makes even `4401` not one (the end message decides).
    for reason in EndReason::ALL {
        let mut session = Session::new();
        let _ = session.on_text(&format!(
            r#"{{"v":1,"type":"end","reason":"{}"}}"#,
            reason.name()
        ));
        for code in [1000_u16, 1001, 1006, 1011, 4401] {
            let ended = session.on_close(code);
            assert_eq!(
                ends_session(ended.reason),
                reason == EndReason::Auth,
                "end {reason:?} then close {code}"
            );
        }
    }
}

/// ADR 0009 section 3.2: `auth rotate-csrf-key` changes the session's CSRF token while the cookie session stays. The page's
/// next unsafe call gets `403 csrf_failed` and re-fetches the bootstrap (`after_refresh`, same user: the Live view and its
/// tiles are kept). A tile WebSocket opened before the rotation keeps the old token as `opened_under`. When that session is
/// then revoked, the server closes the tile's socket with `4401` (the cookie it was opened under is the page's own cookie),
/// and the tile stops for good (`Status::Failed`, no retry). The ticket: an auth close on the WebSocket stream ends the
/// session at once. The event socket met the same case in #653 and re-checks the session (`Revoke::Recheck`); the tile
/// did not (fixed in #662: the tile re-checks the session through `TileAuthEnd`).
#[test]
fn a_tile_socket_opened_before_a_csrf_rotation_ends_the_revoked_session_at_its_auth_close() {
    let before = active("viewer-1", "T-BEFORE-ROTATION");
    let opened_under = before.csrf_token();
    // The rotation: same cookie session, same user, a new token; the view (and the tile) is kept.
    let after_rotation = before.after_refresh(Some(&boot("viewer-1", "T-AFTER-ROTATION")));
    assert_eq!(
        after_rotation.view_key(),
        before.view_key(),
        "the view and its tiles are kept"
    );
    // The session is revoked; the tile's socket closes 4401.
    let mut socket = Session::new();
    let _ = socket.on_text(r#"{"v":1,"type":"end","reason":"auth"}"#);
    let ended = socket.on_close(4401);
    assert!(ends_session(ended.reason));
    // #662: the tile cannot tell the revoked session from a newer sign-in of the same user (both move the page's token), so
    // it re-checks the session as the event socket does (`TileAuthEnd` over `Identity`), and a `401` of the re-check ends it.
    let now = after_rotation.csrf_token();
    let (mut end, first) = TileAuthEnd::begin(opened_under.as_deref(), now.as_deref());
    assert_eq!(first, TileAuth::Recheck);
    assert_eq!(
        end.on_recheck(Recheck::Unauthenticated, now.as_deref()),
        TileNext::Over,
        "the re-check found the session gone: the hooked client ended it and the tile stops"
    );
    // What the hooked client applied: the `401` of the re-check was made under the page's token at that time.
    assert_eq!(
        tile_ends(&after_rotation, now.as_deref()),
        SessionState::Anonymous
    );
}

/// The code of `src` without line comments and whitespace (as `wiring_647.rs` squashes it).
fn squashed_code(src: &str) -> String {
    src.lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// `tests/wiring_647.rs` pins `session_loop`, `refused` and `run_http`, but not the two places the WebSocket path turns
/// the server's auth end into `Outcome::Ended { reason: Auth }`: `run_ws`'s close handler (a bare `4401`) and
/// `handle_socket_event` (the `end` `auth` message). A mutant that reports either as another reason (for example
/// `EndReason::SourceLost`) makes the tile retry instead of ending the session, and passes every host test; the close
/// handler mutant passes the Chrome row too (the server sends `end` `auth` before `4401`, so the message decides there).
#[test]
fn the_websocket_paths_carry_the_servers_end_reason_into_the_outcome() {
    let player = squashed_code(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/player.rs"),
        )
        .expect("player.rs"),
    );
    for want in [
        "letended=shared.session.borrow().on_close(event.code());letmedia_ms=shared.media.borrow().elapsed(monotonic_ms());shared.finish(Outcome::Ended{reason:ended.reason,media_ms,});",
        "Event::Ended(ended)=>Some(Outcome::Ended{reason:ended.reason,media_ms:shared.media.borrow().elapsed(monotonic_ms()),}),",
    ] {
        assert_eq!(
            player.matches(want).count(),
            1,
            "player.rs no longer reads: {want}"
        );
    }
}
