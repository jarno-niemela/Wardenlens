//! #662: a live tile's `401` (HTTP) or auth end (`wlnd` byte, `end` `auth`, close `4401`) on a connection opened under another
//! token than the page has now re-checks the session, as the event socket does (#653). The tile's glue (`player::auth_ended`)
//! is wasm only; this file drives what it drives, `event_stream::TileAuthEnd`, over the whole input space, and
//! `tests/wiring_647.rs` pins that the glue reads as reviewed.

use wardenlens_ui::event_stream::{Recheck, TileAuth, TileAuthEnd, TileNext};

/// Every token a tile can have opened under and the page can hold now: equal, different, absent, empty, a prefix, an
/// extension, another case, a trailing blank.
const TOKENS: &[Option<&str>] = &[
    Some("TOKEN-A"),
    Some("TOKEN-B"),
    None,
    Some(""),
    Some("TOKEN-"),
    Some("TOKEN-AA"),
    Some("token-a"),
    Some("TOKEN-A "),
];

const RESULTS: [Recheck; 3] = [Recheck::Active, Recheck::Unauthenticated, Recheck::Failed];

/// The end is immediate only when the page has no token or still holds the one the connection was opened under; any other
/// pair (including `None` opened under a page with a token) is re-checked.
#[test]
fn the_end_is_immediate_only_under_the_pages_current_token() {
    for opened_under in TOKENS {
        for now in TOKENS {
            let (_, first) = TileAuthEnd::begin(*opened_under, *now);
            let want = if now.is_none() || opened_under == now {
                TileAuth::EndSession
            } else {
                TileAuth::Recheck
            };
            assert_eq!(first, want, "opened under {opened_under:?}, page {now:?}");
        }
    }
}

/// A re-check that answers: valid reconnects (any token the page holds), `401` ends unless the page's token moved since the
/// re-check started (a newer sign-in that `401` did not end), a failure runs it again.
#[test]
fn a_recheck_answer_decides_over_every_token_pair() {
    let started = Some("TOKEN-B");
    for now in TOKENS {
        for result in RESULTS {
            let (mut end, first) = TileAuthEnd::begin(Some("TOKEN-A"), started);
            assert_eq!(first, TileAuth::Recheck);
            let got = end.on_recheck(result, *now);
            let want = match result {
                Recheck::Active => TileNext::Reconnect,
                Recheck::Failed => TileNext::Again,
                Recheck::Unauthenticated if now.is_some() && *now != started => TileNext::Reconnect,
                Recheck::Unauthenticated => TileNext::Over,
            };
            assert_eq!(got, want, "page {now:?} result {result:?}");
        }
    }
}

/// A failed re-check is run again (any number of times) under the token the page has when it starts again; the answer that
/// gets through decides, against the token of that start.
#[test]
fn a_failed_recheck_is_run_again_and_the_later_answer_decides() {
    let (mut end, first) = TileAuthEnd::begin(Some("T1"), Some("T2"));
    assert_eq!(first, TileAuth::Recheck);
    for _ in 0..5 {
        assert_eq!(end.on_recheck(Recheck::Failed, Some("T2")), TileNext::Again);
        end.recheck_again(Some("T2"));
    }
    assert_eq!(
        end.on_recheck(Recheck::Unauthenticated, Some("T2")),
        TileNext::Over
    );
    // The token moved while the tile waited to try again: the later re-check started under T3, so a `401` under T3 ends.
    let (mut end, _) = TileAuthEnd::begin(Some("T1"), Some("T2"));
    assert_eq!(end.on_recheck(Recheck::Failed, Some("T2")), TileNext::Again);
    end.recheck_again(Some("T3"));
    assert_eq!(
        end.on_recheck(Recheck::Unauthenticated, Some("T3")),
        TileNext::Over
    );
    // And moved again after that re-check started: a newer sign-in, not ended by that `401`.
    let (mut end, _) = TileAuthEnd::begin(Some("T1"), Some("T2"));
    assert_eq!(
        end.on_recheck(Recheck::Unauthenticated, Some("T4")),
        TileNext::Reconnect
    );
}

/// After a valid re-check the tile reconnects under the page's token, and the auth end of that connection is immediate: the
/// re-check cannot loop.
#[test]
fn after_a_valid_recheck_the_next_auth_end_is_immediate() {
    let (mut end, first) = TileAuthEnd::begin(Some("T1"), Some("T2"));
    assert_eq!(first, TileAuth::Recheck);
    assert_eq!(
        end.on_recheck(Recheck::Active, Some("T2")),
        TileNext::Reconnect
    );
    let (_, again) = TileAuthEnd::begin(Some("T2"), Some("T2"));
    assert_eq!(again, TileAuth::EndSession);
}
