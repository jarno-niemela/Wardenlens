//! #640 rule: a `401` from any API call ends the session; no page may drop it or turn it into a default.
//!
//! The rule is structural (SEC-10, one choke point): `api::client::Client` runs a hook on every `401` answer, and pages
//! build their client only through `session::authed_client`, which builds the `SessionClient` of the one session-aware entry
//! (#542: it reads the CSRF token when each call starts, sends it on every call including a `GET`, recovers a `GET` from
//! `403 csrf_failed` once, and ends the session on a `401`). So no page call can drop a `401` or skip the header, however
//! it is spelled (`get`, `call`, with or without a turbofish).
//!
//! What is left to guard is who may reach the network without that hook. This scan reads the page sources (the
//! wasm-only pages are not compiled on the host, so the text is all there is) and counts the guarded words
//! ([`GUARDED`]: the client, the browser transport, the unhooked helpers, raw `fetch_with*`) per function. Every
//! occurrence outside [`ALLOWED`] is a failure, and an allowed function must have exactly the counted occurrences, so
//! a second call added to an exempt function fails too. Each allowed entry names its file and function, why it is
//! exempt, and a token that proves it handles a `401` itself. Comments, strings and `#[cfg(test)]` items are removed
//! first (properly tokenised, not cut at the first marker), `use` statements are read for aliases and then dropped, and
//! the scanner is tested on fabricated sources so it cannot silently pass.
//!
//! Every function of a pinned name must hold the proof (the counts are summed over same-named functions). A pin
//! with no proof is a type only: its guarded word is never followed by `::` or `(`. A file is left out only when every
//! `mod` that includes it (by `#[path]` or by the default module path) sits under exactly `#[cfg(test)]` or
//! `#[cfg(all(test, ..))]`.
//!
//! A type-only pin may not name its guarded word as the self type of a qualified path, so `-> <WebSocket as X>::Out` or
//! `x: <WebSocket as X>::Out` in one is reported although it only names a type: the scan cannot tell it from the call
//! `<WebSocket as X>::mk()`, and a report fails safe. Such a type goes through a local `type` alias declared outside
//! the pinned function, or the pin gets a proof and an exact count.
//!
//! The scan reads text, so it fails closed on what it cannot read exactly (#744 r4): any non-ASCII character in code
//! (outside comments and literals) is reported; the only `#[path]` accepted is `#[cfg(test)]` (or `cfg(all(test, ..))`)
//! directly followed by `#[path = "<stem>_tests.rs"]` and `mod tests;`, and any other attribute that names `path` (a
//! `cfg_attr` too, in any file the scan reads, `api/` included) is reported; a `mod` whose name or form cannot be read is
//! reported; `rustfmt::skip` is reported in every spelling. Text is dropped as a `use` statement only when it is one up
//! to its `;` ([`is_use_tree`]); any other `use` (a Leptos `use:` directive, an SVG `<use>`, the word in a view's text)
//! stays in the code that every rule reads (#744 r5). The client module's `transport` field is private and read only in
//! the pinned functions ([`API_TRANSPORT_READS`]), and no page reads a `.transport` but the player's own field
//! ([`PAGE_TRANSPORT_READS`]), so no accessor hands the raw transport out.
//!
//! Residual risk of that last rule (named, not scanned): a client-module function that gets the transport without the
//! text `.transport` (a destructuring `let Self { transport, .. } = self;`) is not reported; `api/` is the choke point
//! itself and review watches it.
//!
//! Residual risk (named, not scanned): a page could reach the network through a path made of none of the guarded or
//! forbidden words, for example `js_sys::Function::new_with_args` with a body string, or a `wasm_bindgen` import that
//! needs neither `extern` nor `js_name`. The words that spell the usual routes (`js_name`, `Reflect`, `extern`,
//! `include`, `eval`, `macro_rules`) are guarded or forbidden; the rest is left to review and to the CSP
//! (`connect-src 'self'`).

#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code: the scanner walks this crate's own source text with indices it has just checked, and a failing helper must fail the test loudly"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};

/// Words a page may not use outside [`ALLOWED`]. `fetch_with*` (any web-sys raw fetch) is matched by prefix.
const GUARDED: &[&str] = &[
    "Client",
    // The session-aware entry (#542): built only by `session::authed_client`, so a page cannot make one over a transport
    // of its own.
    "SessionClient",
    // The recovery of a raw media fetch that was refused `403 csrf_failed` (#666): one bootstrap re-fetch through the
    // session's client, whose `401` ends the session. A page that called it elsewhere would re-fetch the session for a
    // request the scan has not checked, so it has exactly two callers, each next to the fetch it recovers.
    "recover_csrf",
    "FetchTransport",
    // The same transport tied to an `AbortSignal` (#717): sending through it directly skips the `401` hook and the CSRF
    // header just as `FetchTransport` would, so it is guarded the same way.
    "AbortableFetchTransport",
    // The private helper both transports' `send` call to run the raw fetch (#717): a new caller in `web.rs` would send
    // with neither the `401` hook nor the CSRF header, and its name carries no other guarded word.
    "send_fetch",
    "fetch_bootstrap",
    "call_with_csrf_refresh",
    "XmlHttpRequest",
    "WebSocket",
    // The hook itself: a page that calls it on its own client replaces the session hook.
    "with_unauthenticated",
    // A raw network call spelled without any other guarded word: a `wasm_bindgen` import of `fetch`
    // (`js_name = fetch`), or `fetch` read off the window by name (`Reflect::get`).
    "js_name",
    "Reflect",
    // The API URL builder. `build_url` and `Op::path` are visible only inside `crate::api` (#649), so a page cannot
    // spell them at all and the compiler is the guard; the word stays here as a second line, with no allowed use. The
    // URLs a page may hand to the browser come from the typed functions of `api::urls`, each for one operation.
    "build_url",
    // The typed URL functions of `api::urls`, one per operation a page hands to the browser itself. Each has one allowed
    // call site (below), whose own code deals with the `401` of what it fetches or opens.
    "clip_url",
    "recap_url",
    "live_stream_url",
    "event_socket_url",
    // `player.rs::live_url` wraps `live_stream_url` and fetches nothing, so it is guarded by its callers: exactly
    // `run_http` and `run_ws` may use it, and each deals with a refusal itself.
    "live_url",
    // A server-sent-events source is a raw request the hooked client never sees, like a socket or a fetch.
    "EventSource",
];

/// Prefixes of guarded words.
const GUARDED_PREFIXES: &[&str] = &["fetch_with"];

/// Words that must not appear in a page at all: a macro could build a client the scan cannot see.
/// `include!` reads another file's code, `extern` is a `wasm_bindgen` import block (which binds the global `fetch` by
/// its Rust name), and `eval` runs a string: none can be seen by the scan.
const FORBIDDEN: &[&str] = &["macro_rules", "include", "extern", "eval"];

struct Allowed {
    file: &'static str,
    function: &'static str,
    /// The guarded word and how many times the function uses it, exactly.
    uses: &'static [(&'static str, usize)],
    /// The token the function's own code must contain: its own handling of a `401`.
    proof: &'static str,
    reason: &'static str,
}

const ALLOWED: &[Allowed] = &[
    Allowed {
        file: "session.rs",
        function: "authed_client",
        uses: &[("SessionClient", 2), ("FetchTransport", 2)],
        proof: "SessionClient::new(",
        reason: "the one constructor pages use: its client sends the session's CSRF token on every call, recovers a GET from \
                 csrf_failed once, and ends the session on a 401 (`api::resilience::SessionClient`, tested in \
                 `tests/session_client_542.rs`)",
    },
    Allowed {
        file: "session.rs",
        function: "authed_client_abortable",
        uses: &[("SessionClient", 2), ("AbortableFetchTransport", 2)],
        proof: "SessionClient::new(",
        reason: "the same session-aware entry as `authed_client` over a transport that a caller's `AbortController` can end (#717: \
                 the capabilities fetch aborted on its timeout); it differs only in the transport, so the CSRF token, the \
                 `csrf_failed` recovery and the `401` hook are the same code",
    },
    Allowed {
        file: "app.rs",
        function: "fetch_session",
        uses: &[("fetch_bootstrap", 1), ("AbortableFetchTransport", 1)],
        proof: "from_bootstrap(",
        reason: "the bootstrap is the session: `SessionState::from_bootstrap` maps a 401 to Anonymous",
    },
    Allowed {
        file: "app.rs",
        function: "LoginPage",
        uses: &[("Client", 1), ("AbortableFetchTransport", 1)],
        proof: "LoginFailure::from_error",
        reason: "a 401 on the login call means wrong credentials, shown on the form, not a lost session",
    },
    Allowed {
        file: "recorded.rs",
        function: "fetch_media",
        uses: &[("fetch_with_str_and_init", 1)],
        proof: "end_session_from(",
        reason: "a raw media fetch (the clip and recap bodies are streamed): it ends the session itself on a 401, \
                 under the token the request sent",
    },
    Allowed {
        file: "recorded.rs",
        function: "recover_media_token",
        uses: &[("recover_csrf", 1)],
        proof: "Recovery::SessionEnded",
        reason: "the one bootstrap re-fetch of a media request refused `403 csrf_failed` (#666), through the session's \
                 client: a 401 of it ends the session the request was made under (`SessionClient::recover_csrf`, \
                 `tests/media_csrf_666.rs`) and `fetch_media` repeats once at most (`tests/wiring_666.rs` pins it)",
    },
    Allowed {
        file: "recorded.rs",
        function: "fetch_clip",
        uses: &[("clip_url", 1)],
        proof: "fetch_media(",
        reason: "the clip URL goes only to `fetch_media`, which ends the session itself on a 401",
    },
    Allowed {
        file: "recorded.rs",
        function: "fetch_recap",
        uses: &[("recap_url", 1)],
        proof: "fetch_media(",
        reason: "the recap URL goes only to `fetch_media`, which ends the session itself on a 401",
    },
    Allowed {
        file: "player.rs",
        function: "live_url",
        // The second use is the function's own name in its declaration.
        uses: &[("live_stream_url", 1), ("live_url", 1)],
        proof: "live_stream_url(",
        reason: "builds the tile's stream URL and fetches nothing. Its proof is only that it makes the URL: the pin that no \
                 page function hands the URL to the browser is the guard on `live_url` itself, with exactly two allowed \
                 callers, `run_http` and `run_ws`, each handling a refusal itself (see their rows)",
    },
    Allowed {
        file: "event_link.rs",
        function: "open",
        uses: &[("event_socket_url", 1)],
        proof: "on_closed(",
        reason: "the event socket's URL: a refused open is a close with 1006 (`on_closed`). A 4401 ends the session through \
                 `on_signed_out` with the token of the connection, also when the page holds no token; it waits while a \
                 session re-check is running, and re-checks instead once the token moved since the socket connected",
    },
    Allowed {
        file: "player.rs",
        function: "run_http",
        uses: &[("fetch_with_str_and_init", 1), ("live_url", 1)],
        proof: "refused(",
        reason: "a tile's stream: a 401 is `Answer::SessionEnded`, which `refused` makes `Outcome::SessionEnded` and \
                 `session_loop` hands to `auth_ended`: `end_session_from` under the token read when the connection opened, or, when the \
                 page's token moved since, the session re-check through the hooked client (#647, #662; `tests/wiring_647.rs` pins \
                 that chain as a whole, `session_loop`, `auth_ended` and `recheck_timed` each)",
    },
    Allowed {
        file: "player.rs",
        function: "recover_tile_token",
        uses: &[("recover_csrf", 1)],
        proof: "authed_client(",
        reason: "the one bootstrap re-fetch of a tile whose HTTP stream was refused `403 csrf_failed` (#666), through the \
                 session's authed client (`authed_client(`), whose hook ends the session the connection was opened under on a \
                 401; `session_loop` connects again once at most, under the token it returns (#672) (`tests/media_csrf_666.rs`, `tests/wiring_647.rs`, `tests/wiring_666.rs`)",
    },
    Allowed {
        file: "player.rs",
        function: "run_ws",
        uses: &[("WebSocket", 1), ("live_url", 1)],
        proof: "lost(",
        reason: "a tile's WebSocket stream: the browser reports a refused upgrade as close code 1006, never as a 401, \
                 so the tile retries; an auth close (4401, `EndReason::Auth`) ends the session in `session_loop` through `auth_ended`, under the \
                 token read when the connection opened or after a re-check of the session (#647, #662; `tests/wiring_647.rs`)",
    },
    Allowed {
        file: "player.rs",
        function: "publish_count",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "the type of the tile's socket slot (`Inner::socket`, declared after this function): no connection is opened",
    },
    Allowed {
        file: "player.rs",
        function: "release_slots",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "a parameter type: it closes a socket `run_ws` opened, and opens none",
    },
    Allowed {
        file: "player.rs",
        function: "page_protocol",
        uses: &[("Reflect", 1)],
        proof: "from_next_hop(",
        reason: "reads `nextHopProtocol` off the navigation timing entry: a property read, no request",
    },
    Allowed {
        file: "player.rs",
        function: "read_result",
        uses: &[("Reflect", 2)],
        proof: "Uint8Array",
        reason: "reads `done` and `value` off a stream reader's result: property reads, no request",
    },
    Allowed {
        file: "web.rs",
        function: "open",
        uses: &[("WebSocket", 1)],
        proof: "set_onclose(",
        reason: "the event socket's open (`EventSocket`): the browser reports a refused upgrade as a plain close, not as a \
                 401, so this function ends nothing itself. `event_link` on a 4401 ends the session while the token is \
                 still the one the socket connected under or the page holds no token (`LinkState::SignedOut`), waits \
                 during a re-check, and re-checks the session once the token moved. After `REFUSED_RECHECK_AFTER` (two) \
                 closes in a row with 1006 and no frame (which can include the first attempt) it re-checks the session \
                 through the hooked client (#657): a 401 from that re-check ends that session, and the link stops unless \
                 the page's token moved since (`Identity::moved_since_recheck`), in which case it reconnects under the \
                 newer token",
    },
    Allowed {
        file: "shared_socket/js.rs",
        function: "locks",
        uses: &[("Reflect", 2)],
        proof: "then_some(",
        reason: "reads `navigator` and `navigator.locks` (Web Locks, which web-sys has only behind an unstable cfg): two property \
                 reads, no request (#626)",
    },
    Allowed {
        file: "shared_socket/js.rs",
        function: "has_global",
        uses: &[("Reflect", 1)],
        proof: "Reflect::has(",
        reason: "asks whether the global scope has `BroadcastChannel`: a property test, no request (#626)",
    },
    Allowed {
        file: "shared_socket/js.rs",
        function: "set_option",
        uses: &[("Reflect", 1)],
        proof: "Reflect::set(",
        reason: "sets `ifAvailable` or `signal` on the options object of a lock request: a property write on a plain object, no \
                 request (#626)",
    },
    Allowed {
        file: "shared_socket/js.rs",
        function: "request_lock",
        uses: &[("Reflect", 1)],
        proof: "call3(",
        reason: "reads `navigator.locks.request` to call it: a lock request is not a network request, and the event socket \
                 it guards is opened by `EventSocket` under the 401 rules of `event_link` (#626)",
    },
    Allowed {
        file: "web.rs",
        function: "page_origin",
        uses: &[("WebSocket", 1)],
        proof: "",
        reason: "the type of `EventSocket::socket` (declared after this function): no connection is opened",
    },
    Allowed {
        file: "web.rs",
        function: "send_fetch",
        uses: &[("fetch_with_str_and_init", 1), ("send_fetch", 1)],
        proof: "TransportError::Network",
        reason: "the browser transport itself (`FetchTransport::send` and `AbortableFetchTransport::send` both call it, #717): it \
                 reports the status, the client decides. Its own header is the one `send_fetch` use here; the helper is guarded, \
                 so a new caller anywhere else in `web.rs` is reported",
    },
    Allowed {
        file: "web.rs",
        function: "",
        uses: &[("FetchTransport", 2)],
        proof: "",
        reason: "the transport's own declaration and impl",
    },
    // `AbortableFetchTransport` (#717): the scan books its uses under the function above each item, not under the file
    // level. `impl Transport for AbortableFetchTransport` follows `new`, so `new` holds it; the struct and its inherent
    // impl follow `FetchTransport`'s `send`, so `send` holds them. The counts are exact, so a further use anywhere in
    // `web.rs` fails; the trait impl is allowed under `new` in `MAY_IMPLEMENT_FOR`.
    Allowed {
        file: "web.rs",
        function: "new",
        uses: &[("AbortableFetchTransport", 1)],
        proof: "",
        reason: "the `impl Transport for AbortableFetchTransport` (declared after the constructor, which only \
                 `session::authed_client_abortable` calls)",
    },
    // Both transports' `send` (every function of the name needs the proof): each is one call of the guarded `send_fetch`,
    // so a third `send`, or a second call in either, changes the count of 2 and is reported. The struct and the inherent
    // impl of `AbortableFetchTransport` are booked here too (the two uses of it).
    // Every `fn send` in `web.rs` is summed into this pin and must hold `send_fetch(` itself, so a future, unrelated
    // `fn send` in `web.rs` (one that sends nothing) is reported: it must be renamed or moved out of `web.rs`, not added
    // to the count (#744).
    Allowed {
        file: "web.rs",
        function: "send",
        uses: &[("AbortableFetchTransport", 2), ("send_fetch", 2)],
        proof: "send_fetch(",
        reason: "the two transports' `send`, each running `send_fetch`; plus the abortable transport's struct and inherent impl, \
                 which follow `FetchTransport`'s `send`",
    },
];

/// The type-only pins that may implement a trait for their guarded word, as `(file, function, word, trait)`: the
/// transport's own `impl Transport for FetchTransport`, the one place that type is given behaviour. The trait is named
/// (#744): only `Transport` may be implemented, so a `Default` or `From` impl that builds the type from a page is
/// reported.
const MAY_IMPLEMENT_FOR: &[(&str, &str, &str, &str)] = &[
    ("web.rs", "", "FetchTransport", "Transport"),
    ("web.rs", "new", "AbortableFetchTransport", "Transport"),
];

/// The only types `Transport` may be implemented for in a page (#744). Any other `impl .. Transport for X`, including a
/// blanket `impl<T: Marker> Transport for T`, hands a page a way to send that the scan's guarded words do not name.
const TRANSPORT_IMPLEMENTORS: &[&str] = &["FetchTransport", "AbortableFetchTransport"];

/// Where the two transport names may stand, as `(word, file, tokens before, tokens after)` (#744). The pins book a use
/// under the function above it and count it, so a newtype `struct Plain(AbortableFetchTransport)` (or
/// `struct Plain(FetchTransport)`) that replaces another use keeps every count, and a use freed by `Default::default()`
/// has somewhere to go. Naming the surroundings pins each use by the item that holds it: for the abortable transport,
/// the struct, its constructor block, `impl Transport`, the two spots in `session::authed_client_abortable`, and its one use
/// in each of `app.rs`'s `fetch_bootstrap(&..` and `Client::new(..)`, both with the time limit (#881); for
/// `FetchTransport`, the struct, `impl Transport` and the two spots in `session::authed_client`. A path prefix (`crate::web::`) is not part of the tokens.
const TRANSPORT_CONTEXTS: &[(&str, &str, &[&str], &[&str])] = &[
    ("AbortableFetchTransport", "web.rs", &["struct"], &["{"]),
    ("AbortableFetchTransport", "web.rs", &["impl"], &["{"]),
    (
        "AbortableFetchTransport",
        "web.rs",
        &["Transport", "for"],
        &["{"],
    ),
    (
        "AbortableFetchTransport",
        "session.rs",
        &["SessionClient", "<"],
        &[","],
    ),
    (
        "AbortableFetchTransport",
        "session.rs",
        &["SessionClient", ":", ":", "new", "("],
        &[":", ":", "new", "("],
    ),
    ("FetchTransport", "web.rs", &["struct"], &[";"]),
    ("FetchTransport", "web.rs", &["Transport", "for"], &["{"]),
    (
        "FetchTransport",
        "session.rs",
        &["SessionClient", "<"],
        &[","],
    ),
    (
        "FetchTransport",
        "session.rs",
        &["SessionClient", ":", ":", "new", "("],
        &[","],
    ),
    (
        "AbortableFetchTransport",
        "app.rs",
        &["fetch_bootstrap", "(", "&"],
        &[":", ":", "new", "(", "answer_limit"],
    ),
    (
        "AbortableFetchTransport",
        "app.rs",
        &["Client", ":", ":", "new", "("],
        &[":", ":", "new", "(", "answer_limit"],
    ),
];

// ---- reading the source --------------------------------------------------------------------------------------------

/// An identifier character: any Unicode letter or digit or `_`, so a non-ASCII neighbour of a keyword (`éuse`, `useé`)
/// makes a longer identifier, never a keyword. (The scan also reports any non-ASCII code, [`non_ascii_problems`].)
fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The source with comments and the insides of string and char literals blanked (newlines kept), so a word in a
/// comment or a string is not code. Raw strings, nested block comments, escapes, and lifetimes (`'a`) are handled.
fn blank_non_code(source: &str) -> String {
    let c: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let blank = |ch: char| if ch == '\n' { '\n' } else { ' ' };
    while i < c.len() {
        let rest = &c[i..];
        if rest.starts_with(&['/', '/']) {
            while i < c.len() && c[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if rest.starts_with(&['/', '*']) {
            let mut depth = 0;
            while i < c.len() {
                if c[i..].starts_with(&['/', '*']) {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if c[i..].starts_with(&['*', '/']) {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(c[i]));
                    i += 1;
                }
            }
        } else if let Some(hashes) = raw_string_start(rest) {
            // r#"..."#: blank up to the closing quote and the same number of hashes.
            let open = 2 + hashes;
            let mut close = vec!['"'];
            close.extend(std::iter::repeat_n('#', hashes));
            out.extend(std::iter::repeat_n(' ', open));
            i += open;
            while i < c.len() && !c[i..].starts_with(&close) {
                out.push(blank(c[i]));
                i += 1;
            }
            let n = close.len().min(c.len() - i);
            out.extend(std::iter::repeat_n(' ', n));
            i += n;
        } else if c[i] == '"' {
            out.push(' ');
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    out.push(' ');
                    i += 1;
                }
                out.push(blank(c[i]));
                i += 1;
            }
            out.push(' ');
            i += 1;
        } else if c[i] == '\'' {
            // A char literal ('x', '\n', '"') or a lifetime ('a): a literal closes within a few characters. After a
            // backslash the escaped character is skipped first, so `'\''` and `'\\'` close at their own quote.
            let literal_end = if c.get(i + 1) == Some(&'\\') {
                c.get(i + 3..)
                    .and_then(|after| after.iter().position(|&x| x == '\'').map(|p| i + 3 + p))
            } else if c.get(i + 2) == Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(end) = literal_end {
                out.extend(std::iter::repeat_n(' ', end - i + 1));
                i = end + 1;
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// The number of hashes when `rest` starts a raw string (`r"`, `r#"`, `br#"`), else `None`. The preceding character
/// must not be part of an identifier, which the caller cannot see, so a word ending in `r` before a `"` is read as a
/// raw string only when its `r` begins the token: checked by the caller's position being a token start.
fn raw_string_start(rest: &[char]) -> Option<usize> {
    if rest.first() != Some(&'r') {
        return None;
    }
    let hashes = rest[1..].iter().take_while(|&&x| x == '#').count();
    (rest.get(1 + hashes) == Some(&'"')).then_some(hashes)
}

/// Words that start an item, once the attributes and the qualifiers are behind us.
const ITEM_KEYWORDS: &[&str] = &[
    "mod", "fn", "impl", "use", "struct", "enum", "type", "trait",
];

/// Items that end at their `;`, whatever braces their initialiser holds.
const SEMICOLON_ITEMS: &[&str] = &["use", "const", "static", "type"];

fn skip_space(c: &[char], mut j: usize) -> usize {
    while c.get(j).is_some_and(|x| x.is_whitespace()) {
        j += 1;
    }
    j
}

/// The index after the balanced group that opens at `c[j]` (`(`, `[` or `{`), or `None` when it never closes.
fn skip_group(c: &[char], j: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (k, ch) in c.iter().enumerate().skip(j) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The end (exclusive) of the item that starts at `c[start]` with the keyword `keyword`: its `;` at depth zero, or for
/// an item with a body, the brace that closes the first top-level `{`. `None` when it never ends.
fn item_end(c: &[char], start: usize, keyword: &str) -> Option<usize> {
    let ends_at_semicolon = SEMICOLON_ITEMS.contains(&keyword);
    let mut depth = 0_usize;
    for (k, ch) in c.iter().enumerate().skip(start) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' => depth = depth.checked_sub(1)?,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && !ends_at_semicolon {
                    return Some(k + 1);
                }
            }
            ';' if depth == 0 => return Some(k + 1),
            _ => {}
        }
    }
    None
}

/// The identifier word at `c[j..]` (empty when none starts there).
fn word_at(c: &[char], j: usize) -> String {
    c.get(j..)
        .unwrap_or_default()
        .iter()
        .take_while(|&&x| is_ident(x))
        .collect()
}

/// Whether a single `:` (not `::`) follows `c[j..]` after whitespace: the mark of `const NAME: T` and `static NAME: T`.
fn colon_follows(c: &[char], j: usize) -> bool {
    let j = skip_space(c, j);
    c.get(j) == Some(&':') && c.get(j + 1) != Some(&':')
}

/// Whether the `const NAME: T` whose name ends at `c[from]` is an item, which ends in `= ..;`, and not a const generic
/// parameter (`<const N: usize>`, `<const N: usize, T>`), which ends at the `>` or `,` that closes its type. Angle
/// brackets, parentheses, brackets and braces are tracked, so the commas and `>` inside the type do not count, and the
/// `>` of `->` is no closer.
fn const_item_has_initialiser(c: &[char], from: usize) -> bool {
    let (mut angle, mut depth) = (0_usize, 0_usize);
    let mut prev = ' ';
    for &ch in c.iter().skip(from) {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return false,
            },
            '<' if depth == 0 => angle += 1,
            '>' if depth == 0 && prev != '-' => match angle.checked_sub(1) {
                Some(a) => angle = a,
                None => return false,
            },
            ',' if depth == 0 && angle == 0 => return false,
            '=' if depth == 0 && angle == 0 => return true,
            ';' if depth == 0 => return true,
            _ => {}
        }
        prev = ch;
    }
    false
}

/// The index of the opening `"` of the string literal whose closing `"` is at `close`, reading backwards, or `None` when it
/// cannot be found. A `"` preceded by an odd number of backslashes is escaped. A raw string (`r#"..."#`) ends in `"` too; its
/// content is read the same way, which is exact for any raw string without a `"` inside, and an attribute that has one
/// is reported by the other readers of this file (a raw literal in an attribute is rare and fails safe: `None` stops the walk).
fn string_start(c: &[char], close: usize) -> Option<usize> {
    let mut k = close;
    while k > 0 {
        k -= 1;
        if c[k] == '"' {
            let slashes = c[..k].iter().rev().take_while(|&&x| x == '\\').count();
            if slashes % 2 == 0 {
                return Some(k);
            }
        }
    }
    None
}

/// Whether the code before `at` ends in `<` or `,` once the attributes before `at` (`#[allow(..)] #[cfg(test)] const ..`,
/// the parameter's own attributes) are skipped back over: the position of a generic parameter, where no item starts.
fn previous_is_generic_punctuation(c: &[char], at: usize) -> bool {
    let mut end = at;
    loop {
        let Some(last) = c[..end].iter().rposition(|x| !x.is_whitespace()) else {
            return false;
        };
        if c[last] != ']' {
            return c[last] == '<' || c[last] == ',';
        }
        // Back to the `[` of this attribute (brackets nest, and a bracket inside a string literal counts for nothing), then to
        // its `#`.
        let mut depth = 0_usize;
        let mut open = None;
        let mut k = last + 1;
        while k > 0 {
            k -= 1;
            match c[k] {
                '"' => match string_start(c, k) {
                    Some(start) => k = start,
                    // An unterminated literal: the walk cannot tell where the attribute starts. The fail-safe answer is "a
                    // generic position" (not an item), which keeps the text for the scan instead of hiding it.
                    None => return true,
                },
                ']' => depth += 1,
                '[' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        open = Some(k);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(hash) = open
            .and_then(|k| c[..k].iter().rposition(|x| !x.is_whitespace()))
            .filter(|&h| c[h] == '#')
        else {
            return false;
        };
        end = hash;
    }
}

/// The end of the item behind the `#[cfg(test)]` that ends at `after_marker`, when what follows is a whole item (more
/// attributes, then qualifiers, then an item keyword), else `None`. A field, a variant, a parameter, a match arm, a
/// struct-expression field, an inline `const { .. }` block, an `unsafe { .. }` or `async { .. }` block or a `let`
/// behind the attribute is not an item; its text stays, because dropping it up to the next brace or semicolon would
/// hide live code. Each qualifier counts only when what follows makes an item of it: `const NAME:` / `const _:` (to the
/// `;`), `const fn`, `static NAME:` / `static mut NAME:`, and `unsafe` / `async` / `default` / `extern` only when an item
/// keyword finally follows them.
fn test_item(c: &[char], marker_start: usize, after_marker: usize) -> Option<usize> {
    // A `const` right after `<` or `,` is a const generic parameter (`struct S<#[cfg(test)] const N: usize = 3>`), whose
    // `=` is a default and ends nothing: no item starts after those two (an item follows `;`, `}`, `{` or an attribute).
    let in_generics = previous_is_generic_punctuation(c, marker_start);
    let mut j = skip_space(c, after_marker);
    while c.get(j) == Some(&'#') && c.get(skip_space(c, j + 1)) == Some(&'[') {
        j = skip_group(c, skip_space(c, j + 1))?;
        j = skip_space(c, j);
    }
    let start = j;
    loop {
        let word = word_at(c, j);
        if word.is_empty() || c.get(j + word.chars().count()) == Some(&'#') {
            return None;
        }
        let after = skip_space(c, j + word.chars().count());
        let next = word_at(c, after);
        let after_next = after + next.chars().count();
        match word.as_str() {
            "pub" => {
                j = if c.get(after) == Some(&'(') {
                    skip_space(c, skip_group(c, after)?)
                } else {
                    after
                };
            }
            // `unsafe`, `async` and `default` before anything but `fn`, `impl`, `trait` or `extern` end at the
            // keyword check below (`unsafe { .. }`, `async move { .. }`, a variable `default`): not an item.
            "extern" | "unsafe" | "async" | "default" => j = after,
            "const" if ["fn", "unsafe", "async", "extern"].contains(&next.as_str()) => j = after,
            // `const NAME: T = ..;` and `const _: T = ..;`; `const { .. }` is an expression.
            "const"
                if !in_generics
                    && !next.is_empty()
                    && colon_follows(c, after_next)
                    && const_item_has_initialiser(c, after_next) =>
            {
                return item_end(c, start, "const");
            }
            "static" => {
                let (name, name_end) = if next == "mut" {
                    let name = word_at(c, skip_space(c, after_next));
                    let end = skip_space(c, after_next) + name.chars().count();
                    (name, end)
                } else {
                    (next, after_next)
                };
                return (!name.is_empty() && colon_follows(c, name_end))
                    .then(|| item_end(c, start, "static"))
                    .flatten();
            }
            other => {
                return ITEM_KEYWORDS
                    .contains(&other)
                    .then(|| item_end(c, start, other))
                    .flatten();
            }
        }
    }
}

/// Blanks every item behind a `#[cfg(test)]` (see [`test_item`]); the attribute of anything else is left as it is.
fn drop_test_items(code: &str) -> String {
    let mut c: Vec<char> = code.chars().collect();
    let marker: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut i = 0;
    while i + marker.len() <= c.len() {
        if c[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        let Some(end) = test_item(&c, i, i + marker.len()) else {
            i += marker.len();
            continue;
        };
        for ch in &mut c[i..end] {
            if *ch != '\n' {
                *ch = ' ';
            }
        }
        i = end;
    }
    c.into_iter().collect()
}

fn words(text: &str) -> Vec<&str> {
    text.split(|ch: char| !is_ident(ch))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Removes the `use` statements (returning their text so aliases can be read) and the code without them.
fn split_uses(code: &str) -> (Vec<String>, String) {
    let mut uses = Vec::new();
    let mut kept = String::new();
    let mut rest = code;
    while let Some(at) = find_use(rest) {
        kept.push_str(&rest[..at]);
        let tail = &rest[at..];
        // `find_use` found the `;` that ends the statement.
        let end = tail.find(';').map_or(tail.len(), |e| e + 1);
        uses.push(tail[..end].to_owned());
        rest = &tail[end..];
    }
    kept.push_str(rest);
    (uses, kept)
}

/// Whether `after`, the text behind a `use` keyword, is the rest of a `use` statement: up to its `;` it holds only what a
/// use tree can hold (identifier characters, whitespace, `{ } : , * #`, and the `$` of a macro's `$crate`), and it does
/// not start with a single `:` (`use:focus` is a Leptos directive, `use::a` a statement). View markup and expressions
/// hold a `<`, `=`, `(`, `.`, `/` or `|` first.
fn is_use_tree(after: &str) -> bool {
    let start = after.trim_start();
    let directive = start.starts_with(':') && !start.starts_with("::");
    !directive
        && after.split_once(';').is_some_and(|(tree, _)| {
            tree.chars()
                .all(|x| is_ident(x) || x.is_whitespace() || "{}:,*#$".contains(x))
        })
}

/// The index of the next `use` keyword that starts a statement: not part of a longer word, not the raw identifier
/// `r#use`, not an element name (`<use ..>`, `</use>`), and followed by a use tree ([`is_use_tree`]). Any other `use`
/// (a directive, an element, the English word in a view's text, precise capturing) is left in the code, where every
/// rule reads it: what is cut here is seen by the rename rules only (#744 r5).
fn find_use(code: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(p) = code[from..].find("use") {
        let at = from + p;
        // Characters, not bytes: a UTF-8 byte of `é` is not an identifier byte, but `éuse` is one identifier.
        let before_ok = code[..at]
            .chars()
            .next_back()
            .is_none_or(|x| !(is_ident(x) || x == '#'));
        let after = &code[at + 3..];
        // `use{..}` and `use::a` are statements too.
        let whole_word = !after.starts_with(is_ident);
        let element = code[..at].trim_end().ends_with(['<', '/']);
        if before_ok && whole_word && !element && is_use_tree(after) {
            return Some(at);
        }
        from = at + 3;
    }
    None
}

/// One function's code (name `""` for what comes before the first `fn`).
struct Func {
    name: String,
    text: String,
}

fn functions(code: &str) -> Vec<Func> {
    let mut starts: Vec<(usize, String)> = Vec::new();
    let mut from = 0;
    while let Some(p) = code[from..].find("fn") {
        let at = from + p;
        from = at + 2;
        let before_ok = code[..at]
            .chars()
            .next_back()
            .is_none_or(|x| !(is_ident(x) || x == '#'));
        if !before_ok || !code[at + 2..].starts_with(char::is_whitespace) {
            continue;
        }
        let name: String = code[at + 2..]
            .trim_start()
            .chars()
            .take_while(|&ch| is_ident(ch))
            .collect();
        if !name.is_empty() {
            starts.push((at, name));
        }
    }
    let mut out = vec![Func {
        name: String::new(),
        text: code[..starts.first().map_or(code.len(), |(at, _)| *at)].to_owned(),
    }];
    for (n, (at, name)) in starts.iter().enumerate() {
        let end = starts.get(n + 1).map_or(code.len(), |(next, _)| *next);
        out.push(Func {
            name: name.clone(),
            text: code[*at..end].to_owned(),
        });
    }
    out
}

fn guarded(word: &str) -> bool {
    GUARDED.contains(&word) || GUARDED_PREFIXES.iter().any(|p| word.starts_with(p))
}

/// What one file uses: `(function, guarded word) -> count`, the function texts, and problems found on the way.
struct Scan {
    uses: BTreeMap<(String, String), usize>,
    functions: Vec<Func>,
    problems: Vec<String>,
    /// The file's live code without comments, literals, test items and `use` statements.
    code: String,
}

/// Whether `code` (comments and strings blanked) holds the path `rustfmt::skip` (whitespace allowed around `::`).
fn has_rustfmt_skip(code: &str) -> bool {
    // `rustfmt::r#skip` and `r#rustfmt::skip` are the same attribute; `rustfmt_skip` is its deprecated spelling.
    let squashed: String = strip_raw(code)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    squashed.contains("rustfmt::skip") || squashed.contains("rustfmt_skip")
}

/// Any non-ASCII character in the code of `blanked` (comments and literals already blank). The scan reads words by
/// character class, and a non-ASCII letter can join or split a keyword the compiler reads differently (`éuse`,
/// `fn<U+200E>name`), so a file with non-ASCII code is not trusted at all. The real tree has non-ASCII only in comments
/// and strings.
fn non_ascii_problems(file: &str, blanked: &str) -> Vec<String> {
    blanked
        .chars()
        .find(|ch| !ch.is_ascii())
        .map(|ch| {
            format!(
                "{file}: non-ASCII `{ch}` (U+{:04X}) in code, which the scan reads as ASCII",
                u32::from(ch)
            )
        })
        .into_iter()
        .collect()
}

/// Every attribute (`#[..]`, `#![..]`) of `blanked`, as `(start, end)` indices (the end is exclusive), in order. `None`
/// when one never closes.
fn attribute_spans(blanked: &[char]) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut k = 0;
    while k < blanked.len() {
        if blanked[k] == '#' {
            let mut open = skip_space(blanked, k + 1);
            if blanked.get(open) == Some(&'!') {
                open = skip_space(blanked, open + 1);
            }
            if blanked.get(open) == Some(&'[') {
                let end = skip_group(blanked, open)?;
                out.push((k, end));
                k = end;
                continue;
            }
        }
        k += 1;
    }
    Some(out)
}

/// Every `#[path]` of `source` that is not the one form the real tree uses: `#[cfg(test)]` (or `cfg(all(test, ..))`)
/// immediately followed by `#[path = "<stem>_tests.rs"]` and `mod tests;`, where `<stem>` is the declaring file's stem
/// and the `mod` is not inside an inline module. Any other attribute that mentions `path` (a `cfg_attr` too, a raw
/// `r#path`, any position, any file the scan reads) is reported, so no `mod` reads a file the scan does not.
fn path_attribute_problems(file: &str, source: &str) -> Vec<String> {
    let blanked: Vec<char> = blank_non_code(source).chars().collect();
    let original: Vec<char> = source.chars().collect();
    let Some(spans) = attribute_spans(&blanked) else {
        return vec![format!("{file}: an attribute never closes")];
    };
    let stem = file
        .rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(".rs"))
        .unwrap_or_default();
    let allowed_path = format!("{stem}_tests.rs");
    let mut out = Vec::new();
    for (n, &(start, end)) in spans.iter().enumerate() {
        let shape: String = blanked[start..end].iter().collect();
        if !words(&shape).contains(&"path") {
            continue;
        }
        let text: String = original[start..end].iter().collect();
        let after = skip_space(&blanked, end);
        let after_mod = skip_space(&blanked, after + 3);
        let after_name = skip_space(&blanked, after_mod + 5);
        let test_form = path_attributes(&text) == [(allowed_path.clone(), false)]
            && n > 0
            && spans[n - 1].1 <= start
            && blanked[spans[n - 1].1..start]
                .iter()
                .all(|x| x.is_whitespace())
            && is_test_only_attribute(
                &original[spans[n - 1].0..spans[n - 1].1]
                    .iter()
                    .collect::<String>(),
            )
            && word_at(&blanked, after) == "mod"
            && word_at(&blanked, after_mod) == "tests"
            && blanked.get(after_name) == Some(&';')
            && enclosing_inline_modules(&blanked, start).is_empty();
        if !test_form {
            out.push(format!(
                "{file}: a `#[path]` other than `#[cfg(test)] #[path = \"{allowed_path}\"] mod tests;` (any other attribute that names `path` is refused, as an argument too): {}",
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
    }
    out
}

/// Every `mod` keyword of `blanked` whose name cannot be read or that is neither `mod name;` nor `mod name {`: the scan
/// cannot tell which file it includes, so it is reported (fail closed). A raw name (`mod r#net;`) is read as `net`.
fn unreadable_module_problems(file: &str, blanked: &[char]) -> Vec<String> {
    let mut out = Vec::new();
    for at in 0..blanked.len() {
        let before = at.checked_sub(1).and_then(|p| blanked.get(p)).copied();
        if word_at(blanked, at) != "mod" || before.is_some_and(|x| is_ident(x) || x == '#') {
            continue;
        }
        let (name, end) = module_name_at(blanked, skip_space(blanked, at + 3));
        let next = blanked.get(skip_space(blanked, end)).copied();
        if name.is_empty() || !matches!(next, Some(';' | '{')) {
            out.push(format!(
                "{file}: a `mod` whose name or form the scan cannot read"
            ));
        }
    }
    out
}

/// The module name at `c[j..]`, with the `r#` of a raw identifier dropped, and the index after it.
fn module_name_at(c: &[char], j: usize) -> (String, usize) {
    let raw = c.get(j..j + 2) == Some(&['r', '#'][..]);
    let start = if raw { j + 2 } else { j };
    let name = word_at(c, start);
    let end = start + name.chars().count();
    (name, end)
}

/// Every problem with the `mod` declarations of `file`: a `#[path]` that is not the test-module form
/// ([`path_attribute_problems`]), a name the scan cannot read, and an included file the scan never reads (outside
/// `src/`, not `*.rs`, or a page reaching into the client module). Shared by the page scan and the client-module scan.
fn module_problems(file: &str, source: &str) -> Vec<String> {
    let mut problems = path_attribute_problems(file, source);
    let blanked: Vec<char> = blank_non_code(source).chars().collect();
    problems.extend(unreadable_module_problems(file, &blanked));
    for (target, test_only) in module_inclusions(file, source) {
        if test_only {
            continue;
        }
        if target.starts_with("../") || target.starts_with('/') {
            problems.push(format!(
                "{file}: a `mod` reads `{target}`, outside `src/`, which the scan never reads"
            ));
        } else if Path::new(&target).extension().is_none_or(|e| e != "rs") {
            // The walk reads `*.rs` files only: a module read from `net.txt`, `net` or `net.inc` is never scanned.
            problems.push(format!(
                "{file}: a `mod` reads `{target}`, which is not a `.rs` file, so the scan never reads it"
            ));
        } else if !file.starts_with("api/") && target.starts_with("api/") && target != "api/mod.rs"
        {
            // A page's `#[path = "api/net.rs"]` puts a file in the client module's name space, where the page scan
            // does not look. Only `lib.rs`'s own `mod api;` (-> `api/mod.rs`) reaches it.
            problems.push(format!(
                "{file}: a `mod` reads `{target}`, a file of the client module, which the page scan leaves out"
            ));
        }
    }
    problems
}

fn scan(file: &str, source: &str) -> Scan {
    let code = drop_test_items(&blank_non_code(source));
    let (uses, code) = split_uses(&code);
    let mut problems = Vec::new();
    for statement in &uses {
        let w = words(statement);
        if w.contains(&"as") && w.iter().any(|x| guarded(x)) {
            problems.push(format!(
                "{file}: a `use` renames a guarded name: {}",
                statement.trim()
            ));
        }
    }
    // `#[rustfmt::skip]` keeps a form (`use{..}`, an odd spacing) that `cargo fmt --check` would rewrite into one the
    // scan reads, so a page may not carry it (the real tree has none).
    if has_rustfmt_skip(&code) {
        problems.push(format!(
            "{file}: `rustfmt::skip` keeps a hand-formatted form that the scan reads as formatted text"
        ));
    }
    if !file.starts_with("api/") {
        problems.extend(transport_name_problems(file, &uses, &code));
    }
    for word in words(&code) {
        if FORBIDDEN.contains(&word) {
            problems.push(format!("{file}: `{word}` is not allowed in a page"));
        }
    }
    problems.extend(module_problems(file, source));
    let functions = functions(&code);
    let mut counted = BTreeMap::new();
    for f in &functions {
        for word in words(&f.text).into_iter().filter(|w| guarded(w)) {
            *counted
                .entry((f.name.clone(), word.to_owned()))
                .or_insert(0) += 1;
        }
    }
    Scan {
        uses: counted,
        functions,
        problems,
        code,
    }
}

/// Whether `word` is followed by `::` or `(` (whitespace between allowed) anywhere in `text`: a path, a call or a
/// constructor, not a type in a signature or a field.
fn used_as_a_value(text: &str, word: &str) -> bool {
    let c: Vec<char> = text.chars().collect();
    let w: Vec<char> = word.chars().collect();
    (0..c.len()).any(|at| {
        c[at..].starts_with(&w)
            && at.checked_sub(1).is_none_or(|p| !is_ident(c[p]))
            && !c.get(at + w.len()).is_some_and(|&x| is_ident(x))
            && {
                let next = skip_space(&c, at + w.len());
                c.get(next) == Some(&'(')
                    || c[next.min(c.len())..].starts_with(&[':', ':'])
                    || qualified_path_start(&c, at, next)
            }
    })
}

/// The index where the identifier at `c[at..]` starts, counting a raw identifier's `r#` prefix (`r#WebSocket` names
/// `WebSocket`): `at` itself for any other.
fn raw_identifier_start(c: &[char], at: usize) -> usize {
    if at >= 2 && c[at - 1] == '#' && c[at - 2] == 'r' && (at < 3 || !is_ident(c[at - 3])) {
        at - 2
    } else {
        at
    }
}

/// Keywords after which a `<` starts a qualified path, not generic arguments: `return <W>::new()`, `break <W>::new()`,
/// `for x in <W>::all()`, `else <W>::new()`.
const KEYWORDS_BEFORE_A_PATH: &[&str] = &[
    "return", "break", "in", "else", "if", "match", "while", "move", "yield", "await", "mut",
];

/// Whether the word at `c[at..]` is the self type of a qualified path, `<W>::..` or `<W as X>::..`: a `<` that starts
/// a path comes before it, and `>` or `as` follows it (`next` is the index after the whitespace behind the word). A
/// `<` is generic arguments only after an identifier (a type or function name), `::` or the `>` that closes other
/// arguments; after a keyword of [`KEYWORDS_BEFORE_A_PATH`], after `=>` or `->`, or after anything else, it starts a
/// path.
fn qualified_path_start(c: &[char], at: usize, next: usize) -> bool {
    let at = raw_identifier_start(c, at);
    let before = c[..at].iter().rposition(|x| !x.is_whitespace());
    let Some(open) = before.filter(|&p| c[p] == '<') else {
        return false;
    };
    let Some(prev) = c[..open].iter().rposition(|x| !x.is_whitespace()) else {
        return c.get(next) == Some(&'>') || word_at(c, next) == "as";
    };
    let generic = match c[prev] {
        // `::<` is a turbofish; a single `:` (a struct-literal field, a binding's type) is followed by an expression.
        ':' => prev > 0 && c[prev - 1] == ':',
        // Arguments never follow the `>` that closes others, so a `>` before `<` is a comparison, a shift, `=>` or `->`.
        '>' => false,
        x if is_ident(x) => {
            let start = c[..=prev]
                .iter()
                .rposition(|&y| !is_ident(y))
                .map_or(0, |p| p + 1);
            let word: String = c[start..=prev].iter().collect();
            !KEYWORDS_BEFORE_A_PATH.contains(&word.as_str())
        }
        _ => false,
    };
    !generic && (c.get(next) == Some(&'>') || word_at(c, next) == "as")
}

/// Whether `text` implements a trait for the guarded `word`: `word` follows `for` (a `&`, a lifetime, `mut` or a path
/// prefix in between), which only an `impl .. for Type` header has before a type (a `for` loop has `in` after its pattern).
fn implemented_for(text: &str, word: &str) -> bool {
    let c: Vec<char> = text.chars().collect();
    let w: Vec<char> = word.chars().collect();
    (0..c.len()).any(|at| {
        if !c[at..].starts_with(&w)
            || at.checked_sub(1).is_some_and(|p| is_ident(c[p]))
            || c.get(at + w.len()).is_some_and(|&x| is_ident(x))
        {
            return false;
        }
        // Back over a path prefix (`web_sys::`), `&`, `mut`, lifetimes and `dyn`, to the word before.
        let head: String = c[..raw_identifier_start(&c, at)].iter().collect();
        let mut rest = head.trim_end();
        loop {
            let trimmed = rest
                .strip_suffix("::")
                .map(|r| r.trim_end_matches(is_ident))
                .or_else(|| rest.strip_suffix('&'))
                .or_else(|| rest.strip_suffix("mut").filter(|r| !r.ends_with(is_ident)))
                .or_else(|| {
                    let lt = rest.trim_end_matches(is_ident);
                    lt.strip_suffix('\'').filter(|_| lt.len() < rest.len())
                });
            match trimmed {
                Some(r) => rest = r.trim_end(),
                None => break,
            }
        }
        rest.strip_suffix("for")
            .is_some_and(|r| !r.ends_with(is_ident))
    })
}

/// The token starting at `c[at..]` (an identifier run or one other character), and where it ends.
fn token_at(c: &[char], at: usize) -> (String, usize) {
    let mut end = at;
    while c.get(end).is_some_and(|&x| is_ident(x)) {
        end += 1;
    }
    if end == at {
        end = at + 1;
    }
    (c[at..end].iter().collect(), end)
}

/// The `n` tokens before `c[at]` (nearest last), with a path prefix (`crate::web::`) and a raw identifier's `r#` skipped.
fn tokens_before(c: &[char], at: usize, n: usize) -> Vec<String> {
    let mut p = raw_identifier_start(c, at);
    // Back over `ident ::` pairs.
    loop {
        let mut q = p;
        while q > 0 && c[q - 1].is_whitespace() {
            q -= 1;
        }
        if q >= 2 && c[q - 1] == ':' && c[q - 2] == ':' {
            q -= 2;
            while q > 0 && c[q - 1].is_whitespace() {
                q -= 1;
            }
            let end = q;
            while q > 0 && is_ident(c[q - 1]) {
                q -= 1;
            }
            let segment: String = c[q..end].iter().collect();
            if q == end
                || KEYWORDS_BEFORE_A_PATH.contains(&segment.as_str())
                || ["for", "dyn", "as", "impl", "struct"].contains(&segment.as_str())
            {
                // A leading `::` (after a keyword such as `for`, not a path segment).
                p = end;
                break;
            }
            p = raw_identifier_start(c, q);
        } else {
            break;
        }
    }
    let mut out = Vec::new();
    while out.len() < n {
        while p > 0 && c[p - 1].is_whitespace() {
            p -= 1;
        }
        if p == 0 {
            break;
        }
        let end = p;
        if is_ident(c[p - 1]) {
            while p > 0 && is_ident(c[p - 1]) {
                p -= 1;
            }
        } else {
            p -= 1;
        }
        out.push(c[p..end].iter().collect());
    }
    out.reverse();
    out
}

/// The `n` tokens from `c[from..]` on, whitespace skipped.
fn tokens_after(c: &[char], from: usize, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut p = from;
    while out.len() < n {
        p = skip_space(c, p);
        if p >= c.len() {
            break;
        }
        let (t, end) = token_at(c, p);
        out.push(t);
        p = end;
    }
    out
}

/// Every place the whole word `word` stands in `c`.
fn word_positions(c: &[char], word: &str) -> Vec<usize> {
    let w: Vec<char> = word.chars().collect();
    (0..c.len())
        .filter(|&at| {
            c[at..].starts_with(&w)
                && !at.checked_sub(1).is_some_and(|p| is_ident(c[p]))
                && !c.get(at + w.len()).is_some_and(|&x| is_ident(x))
        })
        .collect()
}

/// The uses of either transport name in `code` that are not in one of [`TRANSPORT_CONTEXTS`] for `file`.
fn transport_context_problems(file: &str, code: &str) -> Vec<String> {
    let c: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    for word in ["AbortableFetchTransport", "FetchTransport"] {
        for at in word_positions(&c, word) {
            let before = tokens_before(&c, at, 5);
            let after = tokens_after(&c, at + word.len(), 5);
            let ok = TRANSPORT_CONTEXTS.iter().any(|(w, f, b, a)| {
                *w == word
                    && *f == file
                    && before.len() >= b.len()
                    && before[before.len() - b.len()..].iter().eq(b.iter())
                    && after.len() >= a.len()
                    && after[..a.len()].iter().eq(a.iter())
            });
            if !ok {
                out.push(format!(
                    "{file}: `{word}` is used outside its own items (before `{}`, after `{}`)",
                    before.join(" "),
                    after.join(" ")
                ));
            }
        }
    }
    out
}

/// The two spellings of the `Transport` trait in a page: bare (imported by the one `use` of `web.rs`) or by its full
/// path. A trait with any other path is not the real one, even when its last segment is `Transport` (#744).
const TRANSPORT_PATHS: &[&str] = &["Transport", "crate::api::client::Transport"];

/// One `impl` header: the implemented trait (`None`: an inherent impl) as `Transport` when it is the real one and as its
/// path without generic arguments and `r#` otherwise, the text of the type it is for (whitespace removed), the names of
/// the impl's own generic parameters, and the whole impl block, whitespace removed (empty when it has no body).
struct ImplHeader {
    trait_name: Option<String>,
    self_type: String,
    generics: Vec<String>,
    block: String,
}

/// Skips a balanced `<..>` that starts at `c[at]`; the index after it. A `->` inside does not close it, and a braced
/// const generic argument (`Same<{ 1 > 0 }>`) is skipped whole: a `<` or `>` in it is an operator (#744).
fn skip_angles(c: &[char], at: usize) -> usize {
    let (mut depth, mut brace) = (0usize, 0usize);
    let mut k = at;
    while k < c.len() {
        match c[k] {
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            _ if brace > 0 => {}
            '<' => depth += 1,
            '>' if k > 0 && c[k - 1] == '-' => {}
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return k + 1;
                }
            }
            _ => {}
        }
        k += 1;
    }
    c.len()
}

/// The names of the generic parameters in the `<..>` group `c[open..end]` (`end` as [`skip_angles`] returns it):
/// lifetimes left out, `const N: usize` giving `N`, raw identifiers read as the identifier.
fn generic_names(c: &[char], open: usize, end: usize) -> Vec<String> {
    let inner = c.get(open + 1..end.saturating_sub(1)).unwrap_or_default();
    let mut segments: Vec<String> = vec![String::new()];
    let (mut depth, mut brace) = (0usize, 0usize);
    for (k, &ch) in inner.iter().enumerate() {
        match ch {
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            _ if brace > 0 => {}
            '<' | '(' | '[' => depth += 1,
            '>' if k > 0 && inner[k - 1] == '-' => {}
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                segments.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = segments.last_mut() {
            last.push(ch);
        }
    }
    segments
        .iter()
        .filter_map(|segment| {
            let segment = strip_raw(segment);
            let segment = segment.trim();
            if segment.starts_with('\'') {
                return None;
            }
            let w = words(segment);
            let name = if w.first() == Some(&"const") {
                w.get(1)
            } else {
                w.first()
            };
            name.map(|n| (*n).to_owned())
        })
        .collect()
}

/// `text` with every raw identifier's `r#` removed (`r#Transport` is `Transport`), where the `r` starts a token.
fn strip_raw(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut k = 0;
    while k < c.len() {
        let starts_token = k == 0 || !is_ident(c[k - 1]);
        if starts_token
            && c[k] == 'r'
            && c.get(k + 1) == Some(&'#')
            && c.get(k + 2).is_some_and(|&x| is_ident(x))
        {
            k += 2;
            continue;
        }
        out.push(c[k]);
        k += 1;
    }
    out
}

/// `chars` without whitespace.
fn squashed(chars: &[char]) -> String {
    chars.iter().filter(|x| !x.is_whitespace()).collect()
}

/// The trait of an impl header from its whitespace-free text before `for`: `Transport` for either spelling of the real
/// one, otherwise its path without `r#`, a leading `!` and generic arguments.
fn trait_identity(text: &str) -> String {
    let t = strip_raw(text);
    let t = t
        .split('<')
        .next()
        .unwrap_or_default()
        .trim_start_matches('!');
    if TRANSPORT_PATHS.contains(&t) {
        "Transport".to_owned()
    } else {
        t.to_owned()
    }
}

/// The whole impl block that starts with the `impl` at `all[at]` and whose header ended at `all[from]`, whitespace
/// removed: up to the brace that closes the first `{` after the header (a `;` first, or no group, means no body: empty).
fn impl_block(all: &[char], at: usize, from: usize) -> String {
    (from..all.len())
        .find(|&i| matches!(all[i], '{' | ';'))
        .filter(|&i| all[i] == '{')
        .and_then(|open| skip_group(all, open))
        .map_or_else(String::new, |end| squashed(&all[at..end]))
}

/// Every `impl` header in `code`, read up to its `{`, `;` or `where`.
fn impl_headers(code: &str) -> Vec<ImplHeader> {
    let all: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    for at in word_positions(&all, "impl") {
        if at > 0 && all[at - 1] == '#' {
            continue;
        }
        let mut j = skip_space(&all, at + 4);
        let mut generics = Vec::new();
        if all.get(j) == Some(&'<') {
            let end = skip_angles(&all, j);
            generics = generic_names(&all, j, end);
            j = end;
        }
        // The header text, up to the end of the header, and where its top-level `for` stands.
        let mut header = String::new();
        let mut for_at = None;
        let (mut angle, mut paren, mut brace) = (0usize, 0usize, 0usize);
        let mut k = j;
        while k < all.len() {
            let ch = all[k];
            if angle == 0 && paren == 0 {
                if matches!(ch, '{' | ';' | ')' | ',' | '=')
                    && !(ch == '=' && all.get(k + 1) == Some(&'>'))
                {
                    break;
                }
                if is_ident(ch) && !is_ident_before(&all, k) {
                    let w = word_at(&all, k);
                    if w == "where" {
                        break;
                    }
                    // `for<'a>` opens a higher-ranked bound; `for <Foo as Bar>::X` is the type after the trait.
                    let hrtb = all.get(k + 3) == Some(&'<') && all.get(k + 4) == Some(&'\'');
                    if w == "for" && !hrtb && for_at.is_none() {
                        for_at = Some(header.chars().count());
                    }
                }
            }
            match ch {
                // A braced const generic argument: its `<` and `>` are operators.
                '{' if angle > 0 => brace += 1,
                '}' if brace > 0 => brace -= 1,
                _ if brace > 0 => {}
                '<' => angle += 1,
                '>' if k > 0 && all[k - 1] == '-' => {}
                '>' => angle = angle.saturating_sub(1),
                '(' => paren += 1,
                ')' => paren = paren.saturating_sub(1),
                _ => {}
            }
            header.push(ch);
            k += 1;
        }
        let chars: Vec<char> = header.chars().collect();
        let block = impl_block(&all, at, k);
        let header_impl = match for_at {
            Some(f) => ImplHeader {
                trait_name: Some(trait_identity(&squashed(&chars[..f]))),
                self_type: strip_raw(&squashed(&chars[(f + 3).min(chars.len())..])),
                generics,
                block,
            },
            None => ImplHeader {
                trait_name: None,
                self_type: strip_raw(&squashed(&chars)),
                generics,
                block,
            },
        };
        out.push(header_impl);
    }
    out
}

fn is_ident_before(c: &[char], k: usize) -> bool {
    k > 0 && is_ident(c[k - 1])
}

/// The traits that `text` implements for a type naming `word`.
fn traits_implemented_for(text: &str, word: &str) -> Vec<String> {
    impl_headers(text)
        .into_iter()
        .filter(|h| words(&h.self_type).contains(&word))
        .filter_map(|h| h.trait_name)
        .collect()
}

/// Whether every trait that `text` implements for `word` is one `MAY_IMPLEMENT_FOR` allows for the pin `a`; false when
/// no trait can be read (the scan fails closed).
fn implements_only_allowed_traits(a: &Allowed, text: &str, word: &str) -> bool {
    let traits = traits_implemented_for(text, word);
    !traits.is_empty()
        && traits
            .iter()
            .all(|t| MAY_IMPLEMENT_FOR.contains(&(a.file, a.function, word, t.as_str())))
}

/// `text` without balanced outer parentheses: `(T)` is the type `T`, `(T,)` (a tuple) and `(A)(B)` are not.
fn unparenthesised(text: &str) -> &str {
    let mut t = text;
    while let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        let mut depth = 0usize;
        let mut balanced = !inner.is_empty();
        for ch in inner.chars() {
            match ch {
                '(' => depth += 1,
                ')' => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => balanced = false,
                },
                ',' if depth == 0 => balanced = false,
                _ => {}
            }
        }
        if !balanced || depth != 0 {
            break;
        }
        t = inner;
    }
    t
}

/// The `impl` headers of `code` that give a page a way to send (#744): `Transport` implemented for anything but the two
/// browser transports (a blanket `impl<T: Marker> Transport for T`, or one for a sleeper); a trait that only ends in
/// `Transport` (`mk::Transport`: a local marker, not the real trait); and in `web.rs`, any impl for one of its own
/// generic parameters (`impl<FetchTransport: Copy> Transport for FetchTransport`), whatever the trait. The other traits
/// implemented for the transports (`Default`, `From`) are the table's and the contexts' business.
fn impl_header_problems(file: &str, code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for h in impl_headers(code) {
        if file == "web.rs"
            && h.trait_name.is_some()
            && h.generics
                .iter()
                .any(|g| g == unparenthesised(&h.self_type))
        {
            out.push(format!(
                "{file}: `impl<{}> .. for {}` is implemented for its own generic parameter: a blanket impl reaches every type",
                h.generics.join(", "),
                h.self_type
            ));
        }
        let Some(t) = &h.trait_name else { continue };
        if t == "Transport" {
            let last = h.self_type.rsplit(':').next().unwrap_or_default();
            if !TRANSPORT_IMPLEMENTORS.contains(&last) || h.self_type.contains(['<', '&']) {
                out.push(format!(
                    "{file}: `impl Transport for {}`: only the two browser transports may implement `Transport` in a page",
                    h.self_type
                ));
            }
        } else if t.rsplit("::").next() == Some("Transport") {
            out.push(format!(
                "{file}: `impl {t} for {}`: only `Transport` or `crate::api::client::Transport` is the transport trait, not a path that ends in `Transport`",
                h.self_type
            ));
        }
    }
    out
}

/// The items a page may not declare under the name `Transport` (#744): a local trait, module, struct or alias named like
/// the real trait is read as it by every textual check. An `enum` is left out: it cannot be implemented like a trait
/// (`stream::plan::Transport` is one).
const TRANSPORT_DECLARATIONS: &[&str] = &[
    "trait", "mod", "struct", "union", "type", "fn", "const", "static",
];

/// The problems of the name `Transport` in a page (#744): an item that declares it, and a `use` that renames it or
/// renames anything to it (both hide which trait an `impl` header names).
fn transport_name_problems(file: &str, uses: &[String], code: &str) -> Vec<String> {
    let mut out = transport_rename_problems(file, uses);
    let code = strip_raw(code);
    for p in words(&code).windows(2) {
        if p[1] == "Transport" && TRANSPORT_DECLARATIONS.contains(&p[0]) {
            out.push(format!(
                "{file}: declares an item named `Transport` (`{} Transport`): a page may not shadow the transport trait",
                p[0]
            ));
        }
    }
    out
}

/// The `use` statements that rename `Transport` or rename anything to it.
fn transport_rename_problems(file: &str, uses: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for statement in uses {
        let statement = strip_raw(statement);
        let w = words(&statement);
        if w.windows(2)
            .any(|p| (p[0] == "Transport" && p[1] == "as") || (p[0] == "as" && p[1] == "Transport"))
        {
            out.push(format!(
                "{file}: a `use` renames `Transport` or renames a name to it: {}",
                statement.trim()
            ));
        }
    }
    out
}

/// The three impl blocks of the two browser transports in `web.rs`, whitespace removed (#744): `impl Transport for
/// FetchTransport`, and the abortable transport's inherent impl and its `impl Transport`. They are allowed contexts for the type's name, so anything inside them passes the contexts, and `Self`
/// there names the type without the guarded word (a `static` sender built with `Self::new(None)` in `new`, read by a
/// page, sends without the `401` hook). Each block is pinned whole, and a change must be reviewed and the pin updated;
/// an exact pin is simpler to keep right than a count of `Self`, which would have to follow every spelling of it
/// (`Self`, `Self::new`, `<Self>`, `Self { .. }`, a type alias of it).
const TRANSPORT_BLOCKS: &[&str] = &[
    "implAbortableFetchTransport{#[must_use]pub(crate)fnnew(signal:Option<web_sys::AbortSignal>)->Self{Self{signal}}}",
    "implTransportforFetchTransport{asyncfnsend(&self,req:Request)->Result<Response,TransportError>{send_fetch(req,None).await}}",
    "implTransportforAbortableFetchTransport{asyncfnsend(&self,req:Request)->Result<Response,TransportError>{send_fetch(req,self.signal.as_ref()).await}}",
];

/// The index of the `[` that matches the `]` at `c[close]`, going backwards.
fn open_bracket_before(c: &[char], close: usize) -> Option<usize> {
    let mut depth = 0usize;
    for k in (0..=close).rev() {
        match c[k] {
            ']' => depth += 1,
            '[' => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// The index just after the last non-space character before `c[..at]`, as the end of the text that precedes `at`.
fn trim_back(c: &[char], mut at: usize) -> usize {
    while at > 0 && c[at - 1].is_whitespace() {
        at -= 1;
    }
    at
}

/// The attributes written before the item that starts at `c[start]` (its keyword, after any visibility), outermost
/// last, as the text inside each `#[..]`, whitespace removed.
fn attributes_before(c: &[char], start: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut q = trim_back(c, start);
    // A visibility: `pub` or `pub(..)`.
    if q > 0 && c[q - 1] == ')' {
        let open = (0..q).rev().find(|&k| c[k] == '(');
        if let Some(open) = open {
            q = trim_back(c, open);
        }
    }
    if q >= 3
        && c[q - 3..q].iter().collect::<String>() == "pub"
        && !q.checked_sub(4).is_some_and(|p| is_ident(c[p]))
    {
        q = trim_back(c, q - 3);
    }
    while q > 0 && c[q - 1] == ']' {
        let Some(open) = open_bracket_before(c, q - 1) else {
            break;
        };
        let text: String = c[open + 1..q - 1]
            .iter()
            .filter(|x| !x.is_whitespace())
            .collect();
        let hash = trim_back(c, open);
        if hash == 0 || c[hash - 1] != '#' {
            break;
        }
        out.push(text);
        q = trim_back(c, hash - 1);
    }
    out
}

/// What `web.rs` may give `AbortableFetchTransport` (#744): the struct derives exactly `Debug` and `Clone` and carries no
/// other attribute (a derive is an impl, `#[derive(Default)]` builds it from a page), and each impl block that names
/// it is one of [`TRANSPORT_BLOCKS`], and each of those is present.
fn abortable_shape_problems(file: &str, code: &str) -> Vec<String> {
    let mut out = Vec::new();
    if file != "web.rs" {
        return out;
    }
    let c: Vec<char> = code.chars().collect();
    let word = "AbortableFetchTransport";
    for at in word_positions(&c, word) {
        if tokens_before(&c, at, 1) != ["struct"] {
            continue;
        }
        let keyword = trim_back(&c, raw_identifier_start(&c, at)) - "struct".len();
        let attributes = attributes_before(&c, keyword);
        let mut derived: Vec<String> = Vec::new();
        for attribute in &attributes {
            match attribute
                .strip_prefix("derive(")
                .and_then(|a| a.strip_suffix(')'))
            {
                Some(list) => derived.extend(list.split(',').filter(|d| !d.is_empty()).map(str::to_owned)),
                None => out.push(format!(
                    "{file}: `struct {word}` carries the attribute `#[{attribute}]`; only `#[derive(Debug, Clone)]` is pinned"
                )),
            }
        }
        derived.sort();
        if derived != ["Clone", "Debug"] {
            out.push(format!(
                "{file}: `struct {word}` derives {derived:?}; the derive list is pinned to exactly `Debug` and `Clone` (a derived `Default` builds it from a page)"
            ));
        }
    }
    let headers = impl_headers(code);
    for h in headers.iter().filter(|h| {
        let w = words(&h.self_type);
        w.contains(&word) || w.contains(&"FetchTransport")
    }) {
        if !TRANSPORT_BLOCKS.contains(&h.block.as_str()) {
            out.push(format!(
                "{file}: an impl block for `{}` is not one of the pinned blocks (`{}`): review it and update `TRANSPORT_BLOCKS`",
                h.self_type,
                h.block
            ));
        }
    }
    for pinned in TRANSPORT_BLOCKS {
        let n = headers.iter().filter(|h| h.block == *pinned).count();
        if n != 1 {
            out.push(format!(
                "{file}: the pinned block `{pinned}` stands {n} time(s), not once"
            ));
        }
    }
    out
}

/// The guarded words that a local `type NAME = ..;` in `text` aliases: the alias hides later uses of the word.
fn aliased_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(p) = rest.find("type") {
        let before_ok = rest[..p]
            .chars()
            .next_back()
            .is_none_or(|x| !is_ident(x) && x != '#');
        let tail = &rest[p + 4..];
        rest = tail;
        if !before_ok || !tail.starts_with(char::is_whitespace) {
            continue;
        }
        let statement = &tail[..tail.find(';').unwrap_or(tail.len())];
        out.extend(
            words(statement)
                .into_iter()
                .filter(|w| guarded(w))
                .map(str::to_owned),
        );
    }
    out
}

/// Whether `text` holds `token` as a whole name: the character before it is not an identifier character
/// (`skip_after_error(` is not `after_error(`), and when the token ends in an identifier character the one after it
/// is not one either (`TransportError::NetworkX` is not `TransportError::Network`).
fn has_token(text: &str, token: &str) -> bool {
    let first_is_ident = token.chars().next().is_some_and(is_ident);
    let last_is_ident = token.chars().next_back().is_some_and(is_ident);
    text.match_indices(token).any(|(at, _)| {
        (!first_is_ident || text[..at].chars().next_back().is_none_or(|p| !is_ident(p)))
            && (!last_is_ident
                || text[at + token.len()..]
                    .chars()
                    .next()
                    .is_none_or(|n| !is_ident(n)))
    })
}

/// What a pin without a proof (a type only) may not do with its guarded words: call or build one (`X::new(..)`,
/// `X(..)`), or implement a trait for one (which builds one through `Self::new`), so that it cannot open anything.
fn type_only_problems(a: &Allowed, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in words(text).into_iter().filter(|w| guarded(w)) {
        if used_as_a_value(text, word) {
            out.push(format!(
                "{}::{} is pinned as a type only, but calls `{word}`",
                a.file, a.function
            ));
        }
        if implemented_for(text, word) && !implements_only_allowed_traits(a, text, word) {
            out.push(format!(
                "{}::{} is pinned as a type only, but implements a trait for `{word}`",
                a.file, a.function
            ));
        }
    }
    out
}

/// One value per file of the real tree, keyed by its name and its exact source.
type PerRealFile<T> = BTreeMap<(String, String), OnceLock<T>>;

/// The files below `src/` as they are on disk, read once.
static REAL_FILES: LazyLock<Vec<(String, String)>> = LazyLock::new(read_all_files);
/// The scan of each unchanged real page ([`page_scan`]).
static REAL_PAGE_SCANS: LazyLock<PerRealFile<Arc<Scan>>> = LazyLock::new(per_real_file);
/// The problems of each unchanged real file of the client module ([`api_file_problems`]).
static REAL_API_PROBLEMS: LazyLock<PerRealFile<Vec<String>>> = LazyLock::new(per_real_file);

fn per_real_file<T>() -> PerRealFile<T> {
    REAL_FILES
        .iter()
        .map(|file| (file.clone(), OnceLock::new()))
        .collect()
}

/// `compute`, run once per file of the real tree: most tests change one real file and scan all of them, and the scan of
/// the others is the same each time. A file whose name or source differs in any byte is computed afresh.
fn once_per_real_file<T: Clone>(
    results: &PerRealFile<T>,
    file: &str,
    source: &str,
    compute: impl FnOnce() -> T,
) -> T {
    match results.get(&(file.to_owned(), source.to_owned())) {
        Some(result) => result.get_or_init(compute).clone(),
        None => compute(),
    }
}

/// The scan of a page with every problem that the file has by itself, whatever the table of allowed uses says.
fn page_scan(file: &str, source: &str) -> Scan {
    let mut s = scan(file, source);
    // Here and not in `scan`: `scan` still reads non-ASCII text without cutting it, the pipeline refuses it.
    s.problems
        .extend(non_ascii_problems(file, &blank_non_code(source)));
    s.problems.extend(transport_context_problems(file, &s.code));
    s.problems.extend(impl_header_problems(file, &s.code));
    s.problems.extend(abortable_shape_problems(file, &s.code));
    s.problems
        .extend(page_transport_read_problems(file, &s.code));
    s
}

/// Every problem of `files` against `allowed`: a guarded word outside the table, a count that is not the pinned one,
/// a pinned function that is gone or lost its proof.
fn problems(files: &[(String, String)], allowed: &[Allowed]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    for (file, source) in files {
        let s = once_per_real_file(&REAL_PAGE_SCANS, file, source, || {
            Arc::new(page_scan(file, source))
        });
        out.extend(s.problems.iter().cloned());
        for ((function, word), n) in &s.uses {
            let entry = allowed
                .iter()
                .find(|a| a.file == file && a.function == function);
            let pinned = entry
                .and_then(|a| a.uses.iter().find(|(w, _)| w == word))
                .map(|(_, count)| *count);
            if pinned != Some(*n) {
                out.push(format!(
                    "{file}::{function} uses `{word}` {n} time(s); allowed: {pinned:?}"
                ));
            }
        }
        for a in allowed.iter().filter(|a| a.file == file) {
            seen.insert((a.file, a.function), true);
            let same_named: Vec<&Func> = s
                .functions
                .iter()
                .filter(|f| f.name == a.function)
                .collect();
            if same_named.is_empty() {
                out.push(format!("{file}::{} is gone", a.function));
                continue;
            }
            // Every function of the name needs the proof: the counts are summed over them, so one proof must not
            // cover a second function that holds the call.
            for func in &same_named {
                if !has_token(&func.text, a.proof) {
                    out.push(format!("{file}::{} lost `{}`", a.function, a.proof));
                }
                for word in aliased_words(&func.text) {
                    out.push(format!(
                        "{file}::{} aliases `{word}` with a local `type`",
                        a.function
                    ));
                }
                // A pin without a proof is a type only.
                if a.proof.is_empty() {
                    out.extend(type_only_problems(a, &func.text));
                }
            }
            for (word, count) in a.uses {
                let actual = s
                    .uses
                    .get(&(a.function.to_owned(), (*word).to_owned()))
                    .copied()
                    .unwrap_or(0);
                if actual != *count {
                    out.push(format!(
                        "{file}::{} uses `{word}` {actual} time(s), pinned {count}",
                        a.function
                    ));
                }
            }
        }
    }
    for a in allowed {
        if !seen.contains_key(&(a.file, a.function)) {
            out.push(format!("{} is not scanned", a.file));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Words the client module (`src/api/`) may not use outside comments, so it can never hand out an unhooked browser
/// client: the browser transport, the `web` module that holds it, the raw browser bindings, and `include!`.
const API_FORBIDDEN: &[&str] = &[
    "FetchTransport",
    "AbortableFetchTransport",
    "web",
    "web_sys",
    "js_sys",
    "wasm_bindgen",
    // A browser window by name (`leptos::prelude::window()` re-exports it without `web_sys`): `fetch_with_*` on it is a
    // raw fetch the hooked client never sees. The prefix `fetch_with` is matched below.
    "window",
    // `include!` reads a file the walk never scans, as in a page ([`FORBIDDEN`]). `macro_rules` stays allowed here:
    // `api/types.rs` defines its types with two macros.
    "include",
];

/// Prefixes of the words the client module may not use: `fetch_with_str`, `fetch_with_request`, ... (a raw browser fetch).
const API_FORBIDDEN_PREFIXES: &[&str] = &["fetch_with"];

/// The reads of the `transport` field the client module may hold: `(file, function, count)`. The authed client and the
/// plain client keep their transport in a private field, so no accessor may hand it out; a read in any other function (a
/// `pub fn raw(&self) -> &T { &self.transport }`) or a changed count is reported.
const API_TRANSPORT_READS: &[(&str, &str, usize)] = &[
    ("api/client.rs", "send_detailed", 1),
    ("api/resilience.rs", "call_detailed", 1),
    ("api/resilience.rs", "change", 1),
    ("api/resilience.rs", "recover_csrf", 1),
];

/// The one `.transport` read a page may hold, `(file, function, exact text)`: the live player's own field of that name,
/// a `Cell` with the kind of stream (`ws` or `http`), not a client's transport.
const PAGE_TRANSPORT_READS: &[(&str, &str, &str)] = &[(
    "player.rs",
    "set_transport",
    "self.transport.set(transport);",
)];

/// Every `.transport` read in a page outside [`PAGE_TRANSPORT_READS`]: a client's transport read there sends without the
/// `401` hook (#744 r5).
fn page_transport_read_problems(file: &str, code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for f in functions(code) {
        let pinned = PAGE_TRANSPORT_READS
            .iter()
            .find(|(page, func, _)| *page == file && *func == f.name)
            .map(|(_, _, text)| *text);
        let rest = pinned.map_or_else(|| f.text.clone(), |text| f.text.replacen(text, "", 1));
        if transport_field_reads(&rest) > 0 {
            out.push(format!(
                "{file}::{} reads `.transport`: a page may not reach a client's transport",
                f.name
            ));
        }
    }
    out
}

/// Every `transport` field that `code` declares with a visibility (`pub`, `pub(crate)`, `pub(in ..)`): the client module
/// keeps it private, or a page could read the transport off the authed client (#744 r5).
fn visible_transport_field_problems(file: &str, code: &str) -> Vec<String> {
    let c: Vec<char> = strip_raw(code).chars().collect();
    word_positions(&c, "pub")
        .into_iter()
        .filter_map(|at| {
            let mut j = skip_space(&c, at + "pub".len());
            if c.get(j) == Some(&'(') {
                j = skip_space(&c, skip_group(&c, j)?);
            }
            (word_at(&c, j) == "transport" && colon_follows(&c, j + "transport".len())).then(|| {
                let field: String = c[at..j].iter().collect();
                format!(
                    "{file}: a `transport` field is declared `{}`: the client module keeps its transport private",
                    field.trim_end()
                )
            })
        })
        .collect()
}

/// The number of `.transport` field reads in `text` (whitespace allowed after the dot, `.r#transport` counted too).
fn transport_field_reads(text: &str) -> usize {
    let c: Vec<char> = strip_raw(text).chars().collect();
    (0..c.len())
        .filter(|&at| {
            c[at] == '.'
                && word_at(&c, skip_space(&c, at + 1)) == "transport"
                && at.checked_sub(1).is_none_or(|p| c[p] != '.')
        })
        .count()
}

/// A `.transport` read outside [`API_TRANSPORT_READS`], or a pinned one with another count, in the client module.
fn api_transport_read_problems(file: &str, code: &str) -> Vec<String> {
    let mut counted: BTreeMap<String, usize> = BTreeMap::new();
    for f in functions(code) {
        *counted.entry(f.name).or_insert(0) += transport_field_reads(&f.text);
    }
    let mut out = Vec::new();
    for (name, n) in &counted {
        let pinned = API_TRANSPORT_READS
            .iter()
            .find(|(f, func, _)| *f == file && func == name)
            .map_or(0, |(_, _, count)| *count);
        if *n != pinned {
            out.push(format!(
                "{file}::{name} reads `.transport` {n} time(s), pinned {pinned}: the client module may not hand out its transport"
            ));
        }
    }
    for (f, func, count) in API_TRANSPORT_READS {
        if *f == file && *count > 0 && !counted.contains_key(*func) {
            out.push(format!(
                "{file}::{func} is gone, pinned {count} `.transport` read(s)"
            ));
        }
    }
    out
}

/// Every problem of one client-module file: a word of [`API_FORBIDDEN`] used as code, a transport handed out, a renamed
/// trait, a module the scan cannot read, and code it cannot read exactly.
fn api_file_problems(file: &str, source: &str) -> Vec<String> {
    let blanked = blank_non_code(source);
    let code = drop_test_items(&blanked);
    let (uses, _) = split_uses(&code);
    let mut out = non_ascii_problems(file, &blanked);
    out.extend(module_problems(file, source));
    out.extend(api_transport_read_problems(file, &code));
    out.extend(visible_transport_field_problems(file, &code));
    // The client module may not give the real trait another name either (`pub use self::client::Transport as
    // Carrier`): an `impl` header in a page would then not read as an impl of `Transport`.
    out.extend(transport_rename_problems(file, &uses));
    if has_rustfmt_skip(&code) {
        out.push(format!("{file}: the client module carries `rustfmt::skip`"));
    }
    for word in words(&code) {
        if API_FORBIDDEN.contains(&word)
            || API_FORBIDDEN_PREFIXES.iter().any(|p| word.starts_with(p))
        {
            out.push(format!("{file}: the client module uses `{word}`"));
        }
    }
    out
}

/// Every problem of the client module's `files` ([`api_file_problems`]).
fn api_problems(files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (file, source) in files {
        out.extend(once_per_real_file(&REAL_API_PROBLEMS, file, source, || {
            api_file_problems(file, source)
        }));
    }
    out.sort();
    out.dedup();
    out
}

/// Whether one attribute (`#[..]`, blanks and newlines removed) makes the item behind it test-only: exactly
/// `#[cfg(test)]`, or `#[cfg(all(test, ..))]`. `cfg_attr(.., cfg(test))`, `cfg(any(test, ..))` and `cfg(not(test))` do
/// not (the first may never apply, the others hold in a normal build).
fn is_test_only_attribute(attribute: &str) -> bool {
    let a: String = attribute.chars().filter(|x| !x.is_whitespace()).collect();
    a == "#[cfg(test)]" || a.starts_with("#[cfg(all(test,")
}

/// The string literal at the start of `text` (after whitespace): `"..."` or a raw `r"..."`, `r#"..."#`. Returns it and
/// the text after it. Escapes are not interpreted, but a `\"` does not end the literal (the text is returned with its
/// backslashes, and [`path_attributes`] refuses any path that has one).
fn string_literal(text: &str) -> Option<(String, &str)> {
    let t = text.trim_start();
    if let Some(rest) = t.strip_prefix('"') {
        let mut end = None;
        let mut chars = rest.char_indices();
        while let Some((at, x)) = chars.next() {
            match x {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    end = Some(at);
                    break;
                }
                _ => {}
            }
        }
        let end = end?;
        return Some((rest[..end].to_owned(), &rest[end + 1..]));
    }
    let rest = t.strip_prefix('r')?;
    let hashes = rest.chars().take_while(|&x| x == '#').count();
    let body = rest[hashes..].strip_prefix('"')?;
    let close = format!("\"{}", "#".repeat(hashes));
    let end = body.find(&close)?;
    Some((body[..end].to_owned(), &body[end + close.len()..]))
}

/// The path of `meta` when it is `path = <literal>` exactly.
fn path_meta(meta: &str) -> Option<String> {
    let rest = meta.trim_start().strip_prefix("path")?;
    if rest.chars().next().is_some_and(is_ident) {
        return None;
    }
    let (value, after) = string_literal(rest.trim_start().strip_prefix('=')?)?;
    after.trim().is_empty().then_some(value)
}

/// Splits `text` at the commas outside parentheses, brackets, braces and string literals (raw ones too).
fn split_top_level(text: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut from, mut i) = (Vec::new(), 0_usize, 0, 0);
    while i < text.len() {
        let tail = &text[i..];
        if (tail.starts_with('"') || tail.starts_with("r\"") || tail.starts_with("r#"))
            && let Some((_, after)) = string_literal(tail)
        {
            i = text.len() - after.len();
            continue;
        }
        match tail.chars().next() {
            Some('(' | '[' | '{') => depth += 1,
            Some(')' | ']' | '}') => depth = depth.saturating_sub(1),
            Some(',') if depth == 0 => {
                parts.push(&text[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        i += tail.chars().next().map_or(1, char::len_utf8);
    }
    parts.push(&text[from..]);
    parts
}

/// What a `#[path]` literal with a backslash resolves to: a path outside `src/`, which the scan reports. Rust processes
/// escapes in a string (`"\x2e\x2e/net.rs"` is `../net.rs`), the scan does not, so any backslash is refused.
const UNRESOLVABLE_PATH: &str = "../<a #[path] with a backslash cannot be resolved>";

/// The paths of one attribute meta (`path = ".."`, or `cfg_attr(cond, meta, ..)` to any depth), each with whether it
/// applies only under a condition (inside a `cfg_attr`).
fn meta_paths(meta: &str, conditional: bool) -> Vec<(String, bool)> {
    if let Some(p) = path_meta(meta) {
        let p = if p.contains('\\') {
            UNRESOLVABLE_PATH.to_owned()
        } else {
            p
        };
        return vec![(p, conditional)];
    }
    let Some(args) = meta
        .trim()
        .strip_prefix("cfg_attr")
        .map(str::trim_start)
        .and_then(|r| r.strip_prefix('('))
        .and_then(|r| r.strip_suffix(')'))
    else {
        return Vec::new();
    };
    split_top_level(args)
        .into_iter()
        .skip(1)
        .flat_map(|inner| meta_paths(inner, true))
        .collect()
}

/// The paths a `#[path = ..]` or `#[cfg_attr(.., path = ..)]` attribute names (a `cfg_attr` may nest), each with whether
/// it applies only under a condition. The literal may be raw, and the path may be absolute.
fn path_attributes(attribute: &str) -> Vec<(String, bool)> {
    let Some(a) = attribute.trim().strip_prefix("#[") else {
        return Vec::new();
    };
    let a = a.trim_start();
    meta_paths(
        a.trim_end().strip_suffix(']').unwrap_or(a).trim_end(),
        false,
    )
}

/// `path` with its `.` segments dropped and its `..` segments applied; a `..` that leaves the root stays, so the result
/// then starts with `../` (a path outside `src/`).
fn normalise(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." if parts.last().is_some_and(|&p| p != "..") => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// The names of the inline modules (`mod a { .. }`) that enclose `blanked[at]`, outermost first.
fn enclosing_inline_modules(blanked: &[char], at: usize) -> Vec<String> {
    let mut stack: Vec<Option<String>> = Vec::new();
    for (k, &ch) in blanked.iter().enumerate().take(at) {
        match ch {
            '{' => {
                let head: String = blanked[..k].iter().collect();
                let head = head.trim_end();
                let name: String = head
                    .chars()
                    .rev()
                    .take_while(|&x| is_ident(x))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let keyword = head[..head.len() - name.len()].trim_end();
                let is_mod = !name.is_empty()
                    && keyword.ends_with("mod")
                    && keyword[..keyword.len() - 3]
                        .chars()
                        .next_back()
                        .is_none_or(|x| !is_ident(x) && x != '#');
                stack.push(is_mod.then_some(name));
            }
            '}' => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack.into_iter().flatten().collect()
}

/// Every file a `mod name;` declaration of `file` includes, with whether that declaration is test-only: by its
/// `#[path = ".."]`, or by the default module path (`dir/name.rs`, `dir/name/mod.rs`; below `dir/stem/` for a file that
/// is not a crate root or a `mod.rs`).
fn module_inclusions(file: &str, source: &str) -> Vec<(String, bool)> {
    let dir = file.rfind('/').map_or("", |at| &file[..=at]);
    let stem = file[dir.len()..].strip_suffix(".rs").unwrap_or_default();
    let base = if ["lib", "main", "mod"].contains(&stem) {
        dir.to_owned()
    } else {
        format!("{dir}{stem}/")
    };
    // The blanked text locates the `mod` keywords (a comment or a string cannot fake one) and has the length of the
    // source, so the same indices read the attributes with their strings.
    let blanked: Vec<char> = blank_non_code(source).chars().collect();
    let original: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    for (at, _) in blanked.iter().enumerate() {
        let before = at.checked_sub(1).and_then(|p| blanked.get(p)).copied();
        if word_at(&blanked, at) != "mod" || before.is_some_and(|x| is_ident(x) || x == '#') {
            continue;
        }
        let (name, name_end) = module_name_at(&blanked, skip_space(&blanked, at + 3));
        if name.is_empty() || blanked.get(skip_space(&blanked, name_end)) != Some(&';') {
            continue;
        }
        // The attributes and the visibility of this `mod`: back to the previous statement, item or block start.
        let from = blanked[..at]
            .iter()
            .rposition(|x| matches!(x, ';' | '}' | '{'))
            .map_or(0, |p| p + 1);
        let (mut test_only, mut paths) = (false, Vec::new());
        let mut k = from;
        while k < at {
            if blanked[k] == '#' && blanked.get(skip_space(&blanked, k + 1)) == Some(&'[') {
                let open = skip_space(&blanked, k + 1);
                let Some(end) = skip_group(&blanked, open) else {
                    break;
                };
                let attribute: String = original[k..end].iter().collect();
                test_only |= is_test_only_attribute(&attribute);
                paths.extend(path_attributes(&attribute));
                k = end;
            } else {
                k += 1;
            }
        }
        let mut inline = enclosing_inline_modules(&blanked, at).join("/");
        if !inline.is_empty() {
            inline.push('/');
        }
        // A `#[path]` is relative to the file's directory, or below the inline modules' directories inside them. An
        // absolute one is kept as it is. A path under a `cfg_attr` applies in some builds only, so the default path
        // counts too, unless a plain `#[path]` names the file.
        let resolve = |p: &str| {
            if p.starts_with('/') {
                p.to_owned()
            } else if inline.is_empty() {
                normalise(&format!("{dir}{p}"))
            } else {
                normalise(&format!("{base}{inline}{p}"))
            }
        };
        let plain = paths.iter().any(|(_, conditional)| !conditional);
        for (p, _) in &paths {
            out.push((resolve(p), test_only));
        }
        if !plain {
            out.push((normalise(&format!("{base}{inline}{name}.rs")), test_only));
            out.push((
                normalise(&format!("{base}{inline}{name}/mod.rs")),
                test_only,
            ));
        }
    }
    out
}

/// The files (named by path below `src/`) that only a test build includes: every `mod` that includes the file (by
/// `#[path]` or by the default module path) is under a test-only `cfg` ([`is_test_only_attribute`]). A file also
/// reached by one live `mod`, a file under any other `cfg`, a file with a test-like name and a file nobody includes
/// are not in the set and are scanned.
fn test_only_files(files: &[(String, String)]) -> Vec<String> {
    let mut included: BTreeMap<String, Vec<bool>> = BTreeMap::new();
    for (name, source) in files {
        for (target, test_only) in module_inclusions(name, source) {
            included.entry(target).or_default().push(test_only);
        }
    }
    let mut out: Vec<String> = included
        .into_iter()
        .filter(|(target, all)| all.iter().all(|&t| t) && files.iter().any(|(n, _)| n == target))
        .map(|(target, _)| target)
        .collect();
    out.sort();
    out
}

/// Every source of the crate, named by its path below `src/`, without the files only a test build includes.
fn all_sources() -> Vec<(String, String)> {
    static SHIPPED: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
        let test_only = test_only_files(&REAL_FILES);
        REAL_FILES
            .iter()
            .filter(|(name, _)| !test_only.contains(name))
            .cloned()
            .collect()
    });
    SHIPPED.clone()
}

/// The page sources: everything below `src/` except the client module.
fn page_sources() -> Vec<(String, String)> {
    all_sources()
        .into_iter()
        .filter(|(name, _)| !name.starts_with("api/"))
        .collect()
}

/// The client module's sources.
fn client_sources() -> Vec<(String, String)> {
    all_sources()
        .into_iter()
        .filter(|(name, _)| name.starts_with("api/"))
        .collect()
}

// ---- the real sources ----------------------------------------------------------------------------------------------

#[test]
fn no_page_reaches_the_network_without_the_hooked_client() {
    assert_eq!(
        problems(&page_sources(), ALLOWED),
        Vec::<String>::new(),
        "a page uses the unhooked client, the transport or a raw fetch outside the pinned functions"
    );
}

#[test]
fn the_client_module_never_names_the_browser_transport() {
    let files = client_sources();
    assert!(
        files.iter().any(|(n, _)| n == "api/client.rs") && files.len() >= 4,
        "the client module was not scanned: {:?}",
        files.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    assert_eq!(api_problems(&files), Vec::<String>::new());
}

#[test]
fn only_files_a_test_build_includes_are_left_out_of_the_scan() {
    let test_only = test_only_files(&REAL_FILES);
    assert!(
        test_only.contains(&"motion_tests.rs".to_owned())
            && test_only.contains(&"stream/plan_tests.rs".to_owned()),
        "{test_only:?}"
    );
}

/// Every `*.rs` file below `src/`, named by its path there.
fn read_all_files() -> Vec<(String, String)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut paths = Vec::new();
    walk(&src, &mut paths);
    paths
        .into_iter()
        .map(|p| {
            (
                p.strip_prefix(&src)
                    .expect("below src")
                    .to_string_lossy()
                    .into_owned(),
                fs::read_to_string(&p).expect("UTF-8 source"),
            )
        })
        .collect()
}

#[test]
fn every_page_call_goes_through_authed_client() {
    // The scan must see the calls it guards, or it guards nothing: each page that reads the API builds its client
    // with `authed_client`, or with `authed_client_abortable`, the same entry with a time limit.
    let files = page_sources();
    for (file, minimum) in [
        ("app.rs", 1),
        ("live.rs", 3),
        ("recent_page.rs", 2),
        ("recorded.rs", 1),
        ("archive_view.rs", 1),
        ("cameras_page.rs", 1),
        ("preferences_owner.rs", 1),
        ("settings_page.rs", 1),
        ("own_password_page.rs", 4),
        ("users_page.rs", 4),
    ] {
        let source = &files
            .iter()
            .find(|(n, _)| n == file)
            .unwrap_or_else(|| panic!("{file} not scanned"))
            .1;
        let code = drop_test_items(&blank_non_code(source));
        let n = words(&code)
            .iter()
            .filter(|w| matches!(**w, "authed_client" | "authed_client_abortable"))
            .count();
        assert!(n >= minimum, "{file}: only {n} `authed_client` uses");
    }
    for a in ALLOWED {
        assert_ne!(a.reason, "", "{}::{}", a.file, a.function);
    }
    // No scanned file is empty: a walk that found nothing would pass everything.
    assert!(files.len() >= 20, "only {} page sources", files.len());
}

// ---- the scanner, on fabricated sources ------------------------------------------------------------------------

fn one(file: &str, source: &str) -> Vec<String> {
    problems(&[(file.to_owned(), source.to_owned())], &[])
}

#[test]
fn a_page_building_the_client_directly_is_caught_in_every_spelling() {
    for (n, body) in [
        "let c = Client::new(FetchTransport);",
        "let c = crate::api::client::Client::new(crate::web::FetchTransport);",
        "let c = Client\n    ::new(T);",
        "let c: Client<_> = make();",
        "let r = c.get(&OP, &[], &[]).await; let _ = Client::<T>::new(t);",
        "let x = fetch_bootstrap(&t, &s).await;",
        "let x = call_with_csrf_refresh::<_, (), ()>(&t, &s).await;",
        "let p = window.fetch_with_str_and_init(url, &init);",
        "let p = window.fetch_with_request(&req);",
        "let p = window.fetch_with_str(url);",
        "let x = XmlHttpRequest::new();",
    ]
    .into_iter()
    .enumerate()
    {
        let src = format!("pub(super) const fn load() {{\n    {body}\n}}\n");
        let found = one("a.rs", &src);
        assert!(!found.is_empty(), "spelling {n} passed: {body}");
        // The count problem is there; a `FetchTransport` outside its contexts is reported too, and sorts before it.
        assert!(
            found.iter().any(|f| f.starts_with("a.rs::load uses")),
            "{found:?}"
        );
    }
}

#[test]
fn a_call_added_to_an_exempt_function_is_caught() {
    // The real table, a `fetch_session` with a second bootstrap call: the count no longer matches the pin.
    let session = "fn fetch_session() {\n    let a = fetch_bootstrap(&FetchTransport, &s);\n    let b = fetch_bootstrap(&FetchTransport, &s);\n    SessionState::from_bootstrap(a);\n}\n";
    let found = problems(&[("app.rs".into(), session.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::fetch_session uses `fetch_bootstrap` 2 time(s)")),
        "{found:?}"
    );
    // The CSRF refresh, by hand, in a function that is not pinned for it (the logout used to be the one pinned user).
    let logout = "fn TopBar() {\n    let a = call_with_csrf_refresh(&FetchTransport);\n    LogoutOutcome::from_result(a);\n}\n";
    let found = problems(&[("app.rs".into(), logout.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::TopBar uses `call_with_csrf_refresh` 1 time(s)")),
        "{found:?}"
    );
    // A new unhooked client in LoginPage too.
    let login = "fn LoginPage() {\n    let a = Client::new(FetchTransport);\n    let b = Client::new(FetchTransport);\n    LoginFailure::from_error(x);\n}\n";
    let found = problems(&[("app.rs".into(), login.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::LoginPage uses `Client` 2 time(s)")),
        "{found:?}"
    );
    // The same words in a function that is not pinned for them.
    let other = "fn Elsewhere() {\n    let a = call_with_csrf_refresh(&FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), other.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("app.rs::Elsewhere")),
        "{found:?}"
    );
}

#[test]
fn a_pinned_function_that_lost_its_proof_or_its_word_or_its_file_is_caught() {
    let no_proof = "fn LoginPage() {\n    let a = Client::new(FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), no_proof.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("lost `LoginFailure::from_error`")),
        "{found:?}"
    );
    // The proof only in a comment or a string is not a proof.
    let faked = "fn LoginPage() {\n    // LoginFailure::from_error\n    let s = \"LoginFailure::from_error\";\n    let a = Client::new(FetchTransport);\n}\n";
    let found = problems(&[("app.rs".into(), faked.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("lost `LoginFailure::from_error`")),
        "{found:?}"
    );
    // The pinned word gone: the pin is stale.
    let gone = "fn LoginPage() {\n    LoginFailure::from_error(1);\n}\n";
    let found = problems(&[("app.rs".into(), gone.into())], ALLOWED);
    assert!(found.iter().any(|p| p.contains("pinned 1")), "{found:?}");
    // The function renamed away, and a file that is not scanned at all.
    let renamed = "fn Bar() {}\n";
    let found = problems(&[("app.rs".into(), renamed.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("app.rs::LoginPage is gone")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|p| p == "session.rs is not scanned"),
        "{found:?}"
    );
}

#[test]
fn an_alias_or_a_macro_is_caught_and_a_plain_use_is_not() {
    let alias = "use crate::api::client::Client as Hooked;\nfn f() {}\n";
    assert!(one("a.rs", alias)[0].contains("renames a guarded name"));
    let multi = "use crate::api::client::{\n    ApiError,\n    Client as C,\n};\nfn f() {}\n";
    assert!(one("a.rs", multi)[0].contains("renames a guarded name"));
    let web = "use crate::web::{FetchTransport as T, now_ms};\nfn f() {}\n";
    assert!(one("a.rs", web)[0].contains("renames a guarded name"));
    let plain =
        "use crate::api::client::{ApiError, Client};\nuse crate::web::FetchTransport;\nfn f() {}\n";
    assert_eq!(one("a.rs", plain), Vec::<String>::new());
    let mac = "macro_rules! hooked { () => { Client::new(T) }; }\nfn f() { hooked!(); }\n";
    let found = one("a.rs", mac);
    assert!(
        found
            .iter()
            .any(|p| p.contains("`macro_rules` is not allowed")),
        "{found:?}"
    );
}

#[test]
fn comments_strings_longer_names_and_test_items_are_not_code() {
    let src = r##"
//! Client::new(FetchTransport)
/// fetch_bootstrap(
/* call_with_csrf_refresh( /* nested Client::new( */ still comment Client::new( */
fn plain() {
    // Client::new(T)
    let a = "Client::new(FetchTransport) \" Client::new(";
    let b = r#"Client::new(" and fetch_with_str_and_init"#;
    let c = '"'; let d = '\'';
    let e: &'static str = "x";
    let f = MyClient::new(); let g = ClientFactory::new(); let h = Clients::new();
    let i = unsettle_Client(x);
}
#[cfg(test)]
mod tests {
    fn t() { Client::new(FetchTransport); }
}
"##;
    assert_eq!(one("a.rs", src), Vec::<String>::new());
}

#[test]
fn live_code_after_a_cfg_test_item_is_still_scanned() {
    let src = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let x = Client::new(T); }\n}\nfn after() {\n    let c = Client::new(FetchTransport);\n}\n";
    let found = one("a.rs", src);
    assert!(
        found
            .iter()
            .any(|p| p.starts_with("a.rs::after uses `Client` 1")),
        "{found:?}"
    );
    assert!(!found.iter().any(|p| p.contains("::t ")), "{found:?}");
    // A `#[cfg(test)] use` is dropped to its `;` and the code after it is scanned.
    let src = "#[cfg(test)]\nuse super::*;\nfn after() { Client::new(T); }\n";
    assert!(
        one("a.rs", src)
            .iter()
            .any(|p| p.starts_with("a.rs::after"))
    );
    // A `#[cfg(not(test))]` item is live code.
    let src = "#[cfg(not(test))]\nfn live() { Client::new(T); }\n";
    assert!(one("a.rs", src).iter().any(|p| p.starts_with("a.rs::live")));
}

#[test]
fn the_function_headers_of_every_visibility_are_found() {
    for header in [
        "fn f()",
        "pub fn f()",
        "pub(crate) fn f()",
        "pub(super) fn f()",
        "pub(in crate::a) fn f()",
        "const fn f()",
        "pub(crate) const fn f()",
        "async fn f()",
        "pub async fn f()",
        "pub(crate) async fn f()",
        "unsafe fn f()",
        "pub extern \"C\" fn f()",
    ] {
        let src = format!("{header} {{\n    let c = Client::new(T);\n}}\n");
        let found = one("a.rs", &src);
        assert!(
            found
                .iter()
                .any(|p| p.starts_with("a.rs::f uses `Client` 1")),
            "{header}: {found:?}"
        );
    }
}

fn caught(file: &str, source: &str, function: &str) -> bool {
    one(file, source)
        .iter()
        .any(|p| p.starts_with(&format!("{file}::{function} uses")))
}

// ---- positions that must not hide live code -------------------------------------------------------------------------

/// A raw identifier `r#use` is not a `use` statement: the code after it is scanned, not dropped to the next `;`.
#[test]
fn a_raw_identifier_named_use_is_not_a_use_statement() {
    let src = "fn load() {\n    let r#use = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A page opening an API WebSocket reaches the server without the hook; the guard reports it.
#[test]
fn a_page_opening_a_websocket_is_guarded() {
    let src = "fn listen() {\n    let s = web_sys::WebSocket::new_with_str(&url, \"p\");\n}\n";
    assert!(!one("a.rs", src).is_empty(), "a raw WebSocket passed");
}

// ---- the scanner holds (worth keeping) -----------------------------------------------------------------------------

#[test]
fn live_code_after_tricky_literals_and_comments_is_still_scanned() {
    for (n, prefix) in [
        "let a = r#\"a \"quoted\" \" word\"#;",
        "let a = r##\"x\"# still \"# inside\"##;",
        "let a = br#\"x\"#; let b = b'\"';",
        "let a = '\\''; let b = '\"'; let c = '\\\\';",
        "let a = '\\u{22}';",
        "let a = \"// not a comment\";",
        "let a = \"/* not a comment\";",
        "let a = r\"/*\";",
        "/* a /* nested */ comment */",
        "/* \" */",
        "// \"",
        "fn_x::<'a>(); let b: &'a str = c; let d = 'x';",
        "'outer: loop { break 'outer; }",
        "let a = \"\\\\\";",
    ]
    .into_iter()
    .enumerate()
    {
        let src =
            format!("fn load() {{\n    {prefix}\n    let c = Client::new(FetchTransport);\n}}\n");
        assert!(
            caught("a.rs", &src, "load"),
            "prefix {n} hid the call: {prefix}: {:?}",
            one("a.rs", &src)
        );
    }
}

#[test]
fn cfg_attr_test_and_compound_cfgs_are_live_code() {
    for attr in [
        "#[cfg_attr(test, allow(dead_code))]",
        "#[cfg(not(test))]",
        "#[cfg(any(test, feature = \"x\"))]",
        "#[cfg(target_arch = \"wasm32\")]",
    ] {
        let src = format!("{attr}\nfn load() {{\n    let c = Client::new(FetchTransport);\n}}\n");
        assert!(
            caught("a.rs", &src, "load"),
            "{attr}: {:?}",
            one("a.rs", &src)
        );
    }
}

#[test]
fn a_cfg_test_function_hides_only_itself() {
    let src = "#[cfg(test)]\nfn probe() -> u8 {\n    Client::new(T);\n    0\n}\nfn load() {\n    let c = Client::new(FetchTransport);\n}\n";
    let found = one("a.rs", src);
    assert!(caught("a.rs", src, "load"), "{found:?}");
    assert!(!found.iter().any(|p| p.contains("::probe")), "{found:?}");
}

#[test]
fn a_type_alias_or_a_nested_fn_or_a_closure_is_caught() {
    // A type alias between functions is counted in the function before it, which is not pinned for it.
    let alias = "fn a() {}\ntype Plain = Client<FetchTransport>;\nfn load() { let c = Plain::new(Default::default()); }\n";
    assert!(caught("a.rs", alias, "a"), "{:?}", one("a.rs", alias));
    // Before the first function: the file's own header part.
    let head = "type Plain = Client<FetchTransport>;\nfn load() {}\n";
    assert!(caught("a.rs", head, ""), "{:?}", one("a.rs", head));
    // A nested fn inside a pinned function is its own function.
    let nested = "fn LoginPage() {\n    fn inner() { let c = Client::new(FetchTransport); }\n    let a = Client::new(FetchTransport);\n    LoginFailure::from_error(x);\n}\n";
    let found = problems(&[("app.rs".into(), nested.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.starts_with("app.rs::inner uses")),
        "{found:?}"
    );
    // A re-export in a page without `as` still names the word where it is used.
    let reexport =
        "pub(crate) use crate::web::FetchTransport;\nfn load() { let t = FetchTransport; }\n";
    assert!(
        caught("a.rs", reexport, "load"),
        "{:?}",
        one("a.rs", reexport)
    );
}

#[test]
fn a_pinned_function_moved_to_another_file_is_caught() {
    let moved = "fn authed_client() { SessionClient::new(FetchTransport, s); let _: SessionClient<FetchTransport>; }\n";
    assert!(caught("live.rs", moved, "authed_client"));
}

/// Everything that can follow `#[cfg(test)]` and is not an item leaves the live code after it scanned (TEST-9: one
/// row per place an attribute may stand, including the keywords that start both items and expressions).
#[test]
fn a_cfg_test_attribute_on_anything_but_an_item_hides_nothing() {
    for (n, src) in [
        "struct C {\n #[cfg(test)]\n probe: u8,\n load: u8,\n}\nfn load() { let c = Client::new(T); }\n",
        "enum E {\n #[cfg(test)]\n Probe,\n Go,\n}\nfn load() { let c = Client::new(T); }\n",
        "fn load(#[cfg(test)] p: u8, n: u8) { let c = Client::new(T); }\n",
        "fn load() { let s = S { #[cfg(test)] p: 1, c: Client::new(T) }; }\n",
        "fn load() { match x { #[cfg(test)] A => 1, _ => { let c = Client::new(T); 2 } }; }\n",
        "fn load() { #[cfg(test)] let probe = 1; let c = Client::new(T); }\n",
        "fn load() { f(#[cfg(test)] 1, Client::new(T)); }\n",
        "fn load() {\n #[cfg(test)]\n const {\n  assert!(true)\n }\n let c = Client::new(T);\n}\n",
        "fn load() { #[cfg(test)] const { probe() }; Client::new(T); }\n",
        "fn load() { #[cfg(test)] unsafe { probe() } Client::new(T); }\n",
        "fn load() { #[cfg(test)] async move { probe() }; Client::new(T); }\n",
        "fn load() { #[cfg(test)] async { probe() }; Client::new(T); }\n",
        "fn load() { #[cfg(test)] static || probe(); Client::new(T); }\n",
        "fn load() { #[cfg(test)] default; Client::new(T); }\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(caught("a.rs", src, "load"), "row {n}: {:?}", one("a.rs", src));
    }
}

/// Every item kind behind `#[cfg(test)]`, with qualifiers, visibility and further attributes, is dropped whole, and
/// the live function after it is still scanned.
#[test]
fn a_cfg_test_item_of_every_kind_is_dropped_whole() {
    for item in [
        "mod tests { fn t() { Client::new(T); } }",
        "pub(crate) mod tests { fn t() { Client::new(T); } }",
        "fn probe() -> [u8; 2] { Client::new(T); [0; 2] }",
        "pub(in crate::a) async unsafe fn probe() { Client::new(T); }",
        "pub extern \"C\" fn probe() { Client::new(T); }",
        "const fn probe() { Client::new(T); }",
        "impl X { fn t() { Client::new(T); } }",
        "unsafe impl Y for X { fn t() { Client::new(T); } }",
        "use crate::a::{Client, FetchTransport};",
        "const C: S = S { a: Client::new(T) };",
        "const _: () = { Client::new(T); };",
        "const unsafe fn probe() { Client::new(T); }",
        "pub(crate) const async fn probe() { Client::new(T); }",
        "static mut C: u8 = { Client::new(T); 1 };",
        "unsafe extern \"C\" fn probe() { Client::new(T); }",
        "default fn probe() { Client::new(T); }",
        "static C: u8 = { Client::new(T); 1 };",
        "struct S { a: Client }",
        "struct S(Client);",
        "enum E { A(Client) }",
        "type A = Client<T>;",
        "trait Tr { fn t() { Client::new(T); } }",
        "#[allow(dead_code)] fn probe() { Client::new(T); }",
    ] {
        let src = format!("#[cfg(test)]\n{item}\nfn load() {{ Client::new(T); }}\n");
        let found = one("a.rs", &src);
        assert!(caught("a.rs", &src, "load"), "{item}: {found:?}");
        assert_eq!(found.len(), 1, "{item} leaked: {found:?}");
        // Two attributes in front (the second not a cfg) are still one item.
        let src = format!("#[cfg(test)]\n#[inline]\n{item}\nfn load() {{ Client::new(T); }}\n");
        assert_eq!(one("a.rs", &src).len(), 1, "{item} with #[inline]");
    }
}

#[test]
fn a_raw_identifier_named_fn_is_not_a_function_header() {
    let src = "fn load() {\n    let r#fn = Client::new(FetchTransport);\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

fn pair(name: &str, source: &str) -> (String, String) {
    (name.to_owned(), source.to_owned())
}

#[test]
fn the_client_module_may_not_name_the_transport_or_the_web_module() {
    for (n, body) in [
        "let t = FetchTransport;",
        "let t = crate::web::FetchTransport;",
        "use crate::{web, session};",
        "let t = web::now_ms();",
        "let w = web_sys::window();",
        "let v = js_sys::Array::new();",
        "use wasm_bindgen::JsCast;",
    ]
    .into_iter()
    .enumerate()
    {
        let src = format!("fn f() {{\n    {body}\n}}\n");
        assert!(
            !api_problems(&[pair("api/x.rs", &src)]).is_empty(),
            "row {n} passed: {body}"
        );
    }
    // Comments, doc comments, strings and test items are not code; a longer word is not the word.
    let ok = "//! FetchTransport, web::now_ms\n/// web_sys\nfn f() { let s = \"FetchTransport\"; let web_like = 1; }\n#[cfg(test)]\nmod t { fn g() { let t = FetchTransport; } }\n";
    assert_eq!(api_problems(&[pair("api/x.rs", ok)]), Vec::<String>::new());
}

#[test]
fn only_files_included_under_a_test_only_cfg_are_left_out() {
    let includer = |attrs: &str| {
        pair(
            "stream/a.rs",
            &format!("fn f() {{}}\n{attrs}\n#[path = \"a_tests.rs\"]\nmod tests;\n"),
        )
    };
    for (attrs, left_out) in [
        ("#[cfg(test)]", true),
        ("#[cfg(all(test, not(target_arch = \"wasm32\")))]", true),
        ("#[cfg(not(test))]", false),
        ("#[cfg(any(test, feature = \"x\"))]", false),
        ("#[cfg(target_arch = \"wasm32\")]", false),
        ("", false),
        // A comment that says `cfg(test)` is not an attribute.
        ("// #[cfg(test)]", false),
    ] {
        let found = test_only_files(&[includer(attrs), pair("stream/a_tests.rs", "")]);
        assert_eq!(
            found == vec!["stream/a_tests.rs".to_owned()],
            left_out,
            "{attrs:?}: {found:?}"
        );
    }
    // A name that ends in `_tests.rs` but is included by nobody is scanned.
    assert_eq!(
        test_only_files(&[pair("a.rs", "fn f() {}\n"), pair("evil_tests.rs", "")]),
        Vec::<String>::new()
    );
}

// ---- round 3 adversary (#640) --------------------------------------------------------------------------------------

/// `#[cfg(test)] const { .. }` is an inline-const expression statement (stable, rustfmt keeps it as written), not a
/// `const` item: it has no `;`, so dropping "to the `;`" blanks the live statement after it.
#[test]
fn adv3_a_cfg_test_inline_const_block_does_not_hide_the_next_statement() {
    let src = "fn load() -> u8 {\n    #[cfg(test)]\n    const {\n        assert!(true)\n    }\n    let c = Client::new(FetchTransport);\n    1\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

/// A `cfg_attr` whose predicate never holds never applies its `cfg(test)`: the module is shipped, so its file must be
/// scanned.
#[test]
fn adv3_a_cfg_attr_that_never_applies_cfg_test_does_not_leave_a_file_out() {
    for attrs in [
        "#[cfg_attr(any(), cfg(test))]",
        "#[cfg_attr(feature = \"never\", cfg(test))]",
        "#[cfg_attr(any(), cfg(all(test, unix)))]",
    ] {
        let includer = pair(
            "stream/a.rs",
            &format!("fn f() {{}}\n{attrs}\n#[path = \"a_tests.rs\"]\nmod tests;\n"),
        );
        let found = test_only_files(&[includer, pair("stream/a_tests.rs", "")]);
        assert_eq!(found, Vec::<String>::new(), "{attrs}");
    }
}

/// A file that a live `mod` includes is shipped code even when a test-only `#[path]` module includes it as well.
#[test]
fn adv3_a_file_included_live_and_under_cfg_test_is_still_scanned() {
    let lib = pair(
        "lib.rs",
        "mod sneaky;\n#[cfg(test)]\n#[path = \"sneaky.rs\"]\nmod sneaky_again;\nfn f() {}\n",
    );
    let sneaky = pair(
        "sneaky.rs",
        "pub fn load() { let c = Client::new(FetchTransport); }\n",
    );
    let found = test_only_files(&[lib, sneaky]);
    assert_eq!(found, Vec::<String>::new());
}

/// Two functions with one name in one file: their counts are summed, but the proof is looked for in the first only,
/// so the call can sit in the one without the proof.
#[test]
fn adv3_a_proof_in_a_same_named_function_does_not_cover_another() {
    let src = "mod a {\n    fn LoginPage() {\n        LoginFailure::from_error(x);\n    }\n}\nmod b {\n    fn LoginPage() {\n        let c = Client::new(FetchTransport);\n    }\n}\n";
    let found = problems(&[("app.rs".into(), src.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("LoginPage")),
        "the unhooked client in a second `LoginPage` passed: {found:?}"
    );
}

/// The proof-less pins (`publish_count`, `release_slots`, `page_origin`) exempt one `WebSocket` word for a type; the
/// same count spent on opening a socket passes.
#[test]
fn adv3_a_proofless_pin_does_not_exempt_opening_a_socket() {
    let src = "fn publish_count() {\n    let s = WebSocket::new(&url);\n}\nfn run_ws() {\n    lost(1);\n    let s = WebSocket::new(&u);\n}\nfn release_slots(s: &WebSocket) {}\n";
    let found = problems(&[("player.rs".into(), src.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("publish_count")),
        "a WebSocket opened in a type-only pin passed: {found:?}"
    );
}

/// A raw network call spelled without any guarded word: a `wasm_bindgen` import of `fetch`, or `fetch` read off the
/// window with `Reflect`.
#[test]
fn adv3_a_raw_fetch_without_a_guarded_word_is_caught() {
    for (n, src) in [
        "#[wasm_bindgen]\nextern \"C\" {\n    #[wasm_bindgen(js_name = fetch)]\n    fn raw(url: &str) -> js_sys::Promise;\n}\nfn load() { let p = raw(&url); }\n",
        "fn load() {\n    let f: js_sys::Function = js_sys::Reflect::get(&w, &\"fetch\".into()).ok()?.dyn_into().ok()?;\n    let p = f.call1(&w, &url.into());\n}\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!one("a.rs", src).is_empty(), "row {n} passed");
    }
}

/// Worth keeping: positions the brief names that must not hide live code (doc comments between attributes, a macro
/// invocation, where-clauses, generic params, inner attributes, an attribute with brackets in its string).
#[test]
fn adv3_more_cfg_test_positions_hide_nothing_live() {
    for (n, src) in [
        "#[cfg(test)]\n/// doc ] }\n#[allow(dead_code)]\n// } ;\nfn probe() { Client::new(T); }\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\nthread_local! { static X: u8 = 1; }\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\nprobe!();\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\nfn probe<T>() where T: Into<[u8; 2]> { Client::new(T); }\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\nimpl<const N: usize> S<N> where [u8; N]: Sized { fn t() { Client::new(T); } }\nfn load() { Client::new(T); }\n",
        "#![cfg(test)]\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\n#[doc = \"] ; }\"]\nfn probe() { Client::new(T); }\nfn load() { Client::new(T); }\n",
        "trait X {\n    #[cfg(test)]\n    fn a();\n    fn b();\n}\nfn load() { Client::new(T); }\n",
        "fn load() {\n    #[cfg(test)]\n    unsafe { probe() }\n    Client::new(T);\n}\n",
        "fn load() {\n    #[cfg(test)]\n    async move { probe() };\n    Client::new(T);\n}\n",
        "#[cfg(test)]\nextern crate alloc;\nfn load() { Client::new(T); }\n",
        "#[cfg(test)]\nunion U { a: u8 }\nfn load() { Client::new(T); }\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(caught("a.rs", src, "load"), "row {n}: {:?}", one("a.rs", src));
    }
}

/// Worth keeping: `api/` cannot be handed the browser transport by a re-export or an alias declared outside it.
#[test]
fn adv3_the_transport_cannot_reach_api_by_a_reexport_or_alias() {
    // An alias or a renaming re-export outside `api/` is a page problem.
    for src in [
        "pub type Net = crate::web::FetchTransport;\nfn f() {}\n",
        "pub use crate::web::FetchTransport as Net;\nfn f() {}\n",
        "pub use crate::web::{self as browser};\nfn f() { let t = browser::FetchTransport; }\n",
    ] {
        assert!(!one("lib.rs", src).is_empty(), "{src}");
    }
    // A plain re-export passes in the page, but `api/` must still name the word to use it.
    for body in [
        "let t = crate::FetchTransport;",
        "use crate::FetchTransport;",
        "use crate::web::*;",
    ] {
        let src = format!("fn f() {{\n    {body}\n}}\n");
        assert!(
            !api_problems(&[pair("api/x.rs", &src)]).is_empty(),
            "{body}"
        );
    }
}

/// The hook is guarded like the client: a page that calls `with_unauthenticated` on its own client replaces the session
/// hook, or builds the session entry over a transport of its own; only `session.rs::authed_client` may build the entry, once.
#[test]
fn a_page_replacing_the_session_hook_is_caught() {
    let src = "fn load() {\n    let c = authed_client(s).with_unauthenticated(|| ());\n}\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
    let twice = "fn authed_client() -> SessionClient<FetchTransport> {\n    SessionClient::new(FetchTransport, a);\n    SessionClient::new(FetchTransport, b)\n}\n";
    let found = problems(&[("session.rs".into(), twice.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p
                .contains("session.rs::authed_client uses `SessionClient` 3 time(s), pinned 2")),
        "{found:?}"
    );
    // A page building the session entry itself, or the refresh by hand, is caught in every spelling.
    for body in [
        "let c = SessionClient::new(FetchTransport, session);",
        "let c = crate::api::resilience::SessionClient::new(t, s);",
        "let r = call_with_csrf_refresh::<_, (), ()>(&t, \"tok\", &OP, &[], &[], None).await;",
    ] {
        let src = format!("fn load() {{\n    {body}\n}}\n");
        assert!(caught("a.rs", &src, "load"), "{body}");
    }
}

/// A pin with no proof is a type: the word may stand in a signature or a field, and never be called or built.
#[test]
fn a_type_only_pin_may_name_the_word_but_never_call_it() {
    for (n, body) in [
        "fn release_slots(s: &WebSocket) {}\nstruct Inner { socket: Option<u8> }\n",
        "fn release_slots(s: &u8) {}\nstruct Inner { socket: Option<WebSocket> }\n",
        "fn release_slots(s: &web_sys::WebSocket) {}\n",
    ]
    .into_iter()
    .enumerate()
    {
        let found = problems(&[("player.rs".into(), body.into())], ALLOWED);
        assert!(
            !found.iter().any(|p| p.contains("release_slots")),
            "row {n}: {found:?}"
        );
    }
    for (n, body) in [
        "fn release_slots(s: &u8) { let t = WebSocket::new(&u); }\n",
        "fn release_slots(s: &u8) { let t = WebSocket ::new_with_str(&u, p); }\n",
        "fn release_slots(s: &u8) { let t = web_sys::WebSocket::new(&u); }\n",
        "fn release_slots(s: &u8) { let t = WebSocket(1); }\n",
        "fn release_slots(s: &u8) { let t = WebSocket::<u8>::new(&u); }\n",
    ]
    .into_iter()
    .enumerate()
    {
        let found = problems(&[("player.rs".into(), body.into())], ALLOWED);
        assert!(
            found
                .iter()
                .any(|p| p.contains("release_slots is pinned as a type only")),
            "row {n}: {found:?}"
        );
    }
}

/// Two functions of one name each need the proof: a call in the second is not covered by the first's proof.
#[test]
fn every_same_named_function_needs_the_proof() {
    let src = "mod a {\n    fn LoginPage() {\n        let c = Client::new(FetchTransport);\n        LoginFailure::from_error(x);\n    }\n}\nmod b {\n    fn LoginPage() {\n        let d = 1;\n    }\n}\n";
    let found = problems(&[("app.rs".into(), src.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p == "app.rs::LoginPage lost `LoginFailure::from_error`"),
        "the second `LoginPage` has no proof: {found:?}"
    );
    // Both with the proof: only the summed count is checked.
    let both = "fn LoginPage() { Client::new(AbortableFetchTransport::new(answer_limit())); LoginFailure::from_error(x); }\n";
    let found = problems(&[("app.rs".into(), both.into())], ALLOWED);
    assert!(!found.iter().any(|p| p.contains("LoginPage")), "{found:?}");
}

/// Words that start a raw network call without naming the client: a `wasm_bindgen` import (`js_name`, `extern`),
/// `fetch` read by name (`Reflect`), another file's code (`include!`), a string run as code (`eval`). Each is caught in
/// a page.
#[test]
fn the_words_that_reach_the_network_without_the_client_are_caught() {
    for (n, src) in [
        "fn load() { let f = js_sys::Reflect::get(&w, &k); }\n",
        "#[wasm_bindgen(js_name = fetch)]\nfn raw();\nfn load() {}\n",
        "extern \"C\" { fn fetch(u: &str); }\nfn load() {}\n",
        "include!(\"other.rs\");\nfn load() {}\n",
        "fn load() { js_sys::eval(\"fetch(u)\"); }\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!one("a.rs", src).is_empty(), "row {n} passed");
    }
    // Longer names are other words.
    let ok =
        "fn load() { let includes = 1; let externs = 2; let evaluate = 3; let reflect = 4; }\n";
    assert_eq!(one("a.rs", ok), Vec::<String>::new());
}

/// A file is left out of the scan only when every `mod` that includes it is test-only, and only by the exact
/// attribute: `cfg_attr(.., cfg(test))` may never apply; a plain `mod x;` (default path) or a `#[path]` module without
/// the cfg ships it.
#[test]
fn a_file_is_left_out_only_when_every_module_that_includes_it_is_test_only() {
    let file = |name: &str, source: &str| pair(name, source);
    for (n, files, left_out) in [
        (
            "test-only by path",
            vec![
                file("lib.rs", "#[cfg(test)]\n#[path = \"t.rs\"]\nmod t;\n"),
                file("t.rs", ""),
            ],
            true,
        ),
        (
            "test-only by default path",
            vec![file("lib.rs", "#[cfg(test)]\nmod t;\n"), file("t.rs", "")],
            true,
        ),
        (
            "test-only by the default mod.rs path",
            vec![
                file("lib.rs", "#[cfg(test)]\nmod t;\n"),
                file("t/mod.rs", ""),
            ],
            true,
        ),
        (
            "the attribute after #[path]",
            vec![
                file("lib.rs", "#[path = \"t.rs\"]\n#[cfg(test)]\nmod t;\n"),
                file("t.rs", ""),
            ],
            true,
        ),
    ] {
        let found = test_only_files(&files);
        assert_eq!(found.len() == 1, left_out, "{n}: {found:?}");
    }
}

/// The same, for files a live `mod` also includes and for attributes that are not the exact test-only `cfg`.
#[test]
fn a_file_also_included_live_or_under_another_cfg_is_scanned() {
    let file = |name: &str, source: &str| pair(name, source);
    for (n, files, left_out) in [
        (
            "a plain mod and a test-only path mod",
            vec![
                file(
                    "lib.rs",
                    "mod t;\n#[cfg(test)]\n#[path = \"t.rs\"]\nmod u;\n",
                ),
                file("t.rs", ""),
            ],
            false,
        ),
        (
            "a test-only mod and a plain path mod",
            vec![
                file(
                    "lib.rs",
                    "#[cfg(test)]\nmod t;\n#[path = \"t.rs\"]\nmod u;\n",
                ),
                file("t.rs", ""),
            ],
            false,
        ),
        (
            "two test-only mods",
            vec![
                file(
                    "lib.rs",
                    "#[cfg(test)]\nmod t;\n#[cfg(test)]\n#[path = \"t.rs\"]\nmod u;\n",
                ),
                file("t.rs", ""),
            ],
            true,
        ),
        (
            "a plain mod below a non-root file",
            vec![file("a.rs", "mod t;\n"), file("a/t.rs", "")],
            false,
        ),
        (
            "cfg_attr(any(), cfg(test))",
            vec![
                file("lib.rs", "#[cfg_attr(any(), cfg(test))]\nmod t;\n"),
                file("t.rs", ""),
            ],
            false,
        ),
        (
            "cfg(test) inside a string attribute",
            vec![
                file("lib.rs", "#[doc = \"#[cfg(test)]\"]\nmod t;\n"),
                file("t.rs", ""),
            ],
            false,
        ),
        (
            "a mod keyword in a comment",
            vec![
                file("lib.rs", "// #[cfg(test)]\n// mod t;\n"),
                file("t.rs", ""),
            ],
            false,
        ),
    ] {
        let found = test_only_files(&files);
        assert_eq!(found.len() == 1, left_out, "{n}: {found:?}");
    }
}

// ---- adversary, round 4 --------------------------------------------------------------------------------------------

/// A media element or a link pointed at an API URL is a request the browser makes without the hooked client: a `401`
/// on it only breaks the picture. `build_url` (the API URL builder) is the tell, and the scan does not guard it.
#[test]
fn adv4_a_media_element_loading_an_api_url_is_caught() {
    let passed = [
        "fn play(video: &HtmlVideoElement) {\n    let url = build_url(&GET_CLIP, &[(\"id\", cam)], &q).unwrap_or_default();\n    video.set_src(&url);\n}\n",
        "fn Thumb() -> impl IntoView {\n    let url = build_url(&GET_RECAP, &[(\"id\", cam)], &[]).ok();\n    view! { <video src=url autoplay=true/> }\n}\n",
        "fn save(link: &HtmlAnchorElement) {\n    let url = build_url(&GET_CLIP, &[(\"id\", cam)], &q).unwrap_or_default();\n    link.set_href(&url);\n    link.click();\n}\n",
    ]
    .into_iter()
    .enumerate()
    .filter(|(_, src)| one("a.rs", src).is_empty())
    .map(|(n, _)| n)
    .collect::<Vec<_>>();
    assert_eq!(passed, Vec::<usize>::new(), "rows that passed the scan");
}

/// A type-only pin may not call its guarded word; a qualified path (`<WebSocket>::new`) calls it without `WebSocket`
/// being followed by `::` or `(`.
#[test]
fn adv4_a_type_only_pin_cannot_open_a_socket_through_a_qualified_path() {
    let src = "fn publish_count() {\n    let s = <WebSocket>::new(&url);\n}\n";
    let found = problems(&[("player.rs".into(), src.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("publish_count is pinned as a type only")),
        "a socket opened as `<WebSocket>::new` in a type-only pin passed: {found:?}"
    );
}

/// The proof must be the function's own handling of the `401`, not a longer name that ends in the same letters.
#[test]
fn adv4_a_proof_inside_a_longer_name_is_not_a_proof() {
    let src = "async fn fetch_media() {\n    let p = window.fetch_with_str_and_init(url, &init);\n    skip_end_session_from(p);\n}\n";
    let found = problems(&[("recorded.rs".into(), src.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("fetch_media lost `end_session_from(`")),
        "`skip_end_session_from(` passed as the proof `end_session_from(`: {found:?}"
    );
}

/// A live `mod` whose `#[path]` reaches the same file by another spelling (`../`, `./`) still includes it: the file
/// must be scanned even when a test-only `mod` names it too.
#[test]
fn adv4_a_live_path_with_dot_segments_still_scans_the_file() {
    let test_only_mod = "#[cfg(test)]\n#[path = \"t.rs\"]\nmod t;\n";
    let target = pair(
        "t.rs",
        "pub fn load() { let c = Client::new(FetchTransport); }\n",
    );
    let parent = [
        pair("lib.rs", test_only_mod),
        pair("stream/mod.rs", "#[path = \"../t.rs\"]\nmod u;\n"),
        target.clone(),
    ];
    let dot = [
        pair(
            "lib.rs",
            &format!("#[path = \"./t.rs\"]\nmod u;\n{test_only_mod}"),
        ),
        target,
    ];
    let left_out: Vec<(&str, Vec<String>)> = [
        ("../", test_only_files(&parent)),
        ("./", test_only_files(&dot)),
    ]
    .into_iter()
    .filter(|(_, found)| !found.is_empty())
    .collect();
    assert_eq!(
        left_out,
        Vec::new(),
        "a file a live mod includes was left out"
    );
}

/// `mod x;` inside an inline `mod net { .. }` reads `net/x.rs`, not `x.rs`: the scan must not take that live inclusion
/// for another file and then leave `net/x.rs` out because a test-only `mod` also names it.
#[test]
fn adv4_a_mod_inside_an_inline_module_is_resolved_below_it() {
    let files = [
        pair(
            "lib.rs",
            "mod net {\n    pub mod fetcher;\n}\n#[cfg(test)]\n#[path = \"net/fetcher.rs\"]\nmod fetcher_tests;\n",
        ),
        pair(
            "net/fetcher.rs",
            "pub fn load() { let c = Client::new(FetchTransport); }\n",
        ),
    ];
    assert_eq!(
        test_only_files(&files),
        Vec::<String>::new(),
        "a live file reached through an inline module was left out"
    );
}

/// A live `#[path]` that leaves `src/` pulls in code the walk never reads: the same as `include!`, which is forbidden.
#[test]
fn adv4_a_page_including_a_file_outside_src_is_caught() {
    let src = "#[path = \"../extra/net.rs\"]\nmod net;\nfn f() {}\n";
    assert!(
        !one("lib.rs", src).is_empty(),
        "a module read from outside src/ passed"
    );
}

/// A `#[cfg(test)]` on a const generic parameter is not an item: it must not blank the function behind it.
#[test]
fn adv4_a_cfg_test_const_generic_parameter_hides_nothing() {
    for (n, src) in [
        "fn load<#[cfg(test)] const N: usize>() {\n    let c = Client::new(FetchTransport);\n}\nstruct After;\n",
        "impl<#[cfg(test)] const N: usize> S {\n    fn load() { let c = Client::new(FetchTransport); }\n}\nstruct After;\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(caught("a.rs", src, "load"), "row {n}: {:?}", one("a.rs", src));
    }
}

/// Kept behaviour: the item keyword rules after round 4. `unsafe`/`async`/`default`/`extern` before an item, and
/// `const`/`static` items, are dropped whole; the same words in expressions are live.
#[test]
fn adv4_qualifier_words_in_expressions_and_fields_stay_live() {
    for (n, src) in [
        "fn load() { let s = S { #[cfg(test)] default: 1, c: Client::new(T) }; }\n",
        "fn load() { match x { #[cfg(test)] default => 1, _ => { Client::new(T); 2 } }; }\n",
        "fn load() { #[cfg(test)] static move || probe(); Client::new(T); }\n",
        "fn load() { #[cfg(test)] const { 1 } + 2; Client::new(T); }\n",
        "fn load() { #[cfg(test)] unsafe extern_call(); Client::new(T); }\n",
        "fn load() { let s = S { #[cfg(test)] r#static: 1, c: Client::new(T) }; }\n",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            caught("a.rs", src, "load"),
            "row {n}: {:?}",
            one("a.rs", src)
        );
    }
}

/// Kept behaviour: a test-only mod in a non-`mod.rs` file resolves below the file's stem, and `mod.rs` below its dir.
#[test]
fn adv4_default_module_paths_follow_the_file_kind() {
    let incl = module_inclusions("stream/socket.rs", "#[cfg(test)]\nmod tests;\n");
    assert!(
        incl.contains(&("stream/socket/tests.rs".to_owned(), true)),
        "{incl:?}"
    );
    let incl = module_inclusions("stream/mod.rs", "#[cfg(test)]\nmod tests;\n");
    assert!(
        incl.contains(&("stream/tests.rs".to_owned(), true)),
        "{incl:?}"
    );
    let incl = module_inclusions(
        "stream/socket.rs",
        "#[cfg(test)]\n#[path = \"x.rs\"]\nmod tests;\n",
    );
    assert_eq!(incl, vec![("stream/x.rs".to_owned(), true)]);
}

// ---- round 5: the classes behind the adversary's rows ----------------------------------------------------------------

#[test]
fn a_type_only_pin_rejects_every_qualified_spelling_and_a_local_alias_but_not_generic_arguments() {
    let pinned = |body: &str| {
        problems(
            &[(
                "player.rs".into(),
                format!("fn publish_count() {{ {body} }}\n"),
            )],
            ALLOWED,
        )
        .iter()
        .any(|p| p.contains("publish_count is pinned as a type only"))
    };
    for body in [
        "let s = <WebSocket as Open>::new(&u);",
        "let s = < WebSocket >::new(&u);",
        "let s = (<WebSocket>::new)(&u);",
    ] {
        assert!(pinned(body), "{body}");
    }
    for body in [
        "let s: Option<WebSocket> = None;",
        "let s: Vec<WebSocket> = v; let t = Vec::<WebSocket>::new();",
    ] {
        assert!(!pinned(body), "{body}");
    }
    // A local alias hides the word from the count: a violation in any pinned function.
    let alias = "fn publish_count() { type W = WebSocket; let s = W::new(&u); }\n";
    let found = problems(&[("player.rs".into(), alias.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("aliases `WebSocket`")),
        "{found:?}"
    );
    // `type` inside a longer word is no alias.
    let longer = "fn publish_count() { let subtype = 1; let mytype = WebSocket::NAME; }\n";
    let found = problems(&[("player.rs".into(), longer.into())], ALLOWED);
    assert!(!found.iter().any(|p| p.contains("aliases")), "{found:?}");
}

#[test]
fn const_items_with_generic_types_are_still_dropped_whole() {
    for (n, init) in [
        "const X: HashMap<A, B> = Client::new(T);",
        "const F: fn(u8) -> u8 = Client::new(T);",
        "const A: [Client; 2] = [Client::new(T), Client::new(T)];",
        "const X: Option<A> = Some(Client::new(T));",
    ]
    .into_iter()
    .enumerate()
    {
        let src = format!("#[cfg(test)]\n{init}\nfn load() {{}}\n");
        assert_eq!(one("a.rs", &src), Vec::<String>::new(), "row {n}");
    }
    // A const generic parameter with a default and a second parameter: the comma ends it before any `=`.
    let src = "fn load<#[cfg(test)] const N: usize, T = u8>() { Client::new(T); }\nstruct After;\n";
    assert!(caught("a.rs", src, "load"), "{:?}", one("a.rs", src));
}

#[test]
fn a_use_after_a_plus_is_not_a_statement_and_normalise_applies_dot_segments() {
    let src = "fn f() -> impl A + use <'a> { Client::new(T) }\n";
    assert!(caught("a.rs", src, "f"), "{:?}", one("a.rs", src));
    assert_eq!(normalise("a/./b/../c.rs"), "a/c.rs");
    assert_eq!(normalise("../x.rs"), "../x.rs");
    assert_eq!(normalise("a/../../x.rs"), "../x.rs");
    // A test-only `#[path]` outside src is not an inclusion problem. (#744 r4: it is still not the one accepted form
    // `#[path = \"<stem>_tests.rs\"] mod tests;`, so the allow-list reports it and nothing else does.)
    let src = "#[cfg(test)]\n#[path = \"../extra/t.rs\"]\nmod t;\nfn f() {}\n";
    let found = one("lib.rs", src);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("a `#[path]` other than"), "{found:?}");
}

#[test]
fn a_proof_token_may_start_after_punctuation_and_a_pin_still_counts_its_own_fetch() {
    let ok = "async fn fetch_media() {\n    let p = window.fetch_with_str_and_init(u, &i);\n    session::end_session_from(s, t);\n}\n";
    assert_eq!(
        problems(&[("recorded.rs".into(), ok.into())], ALLOWED)
            .iter()
            .filter(|p| p.contains("fetch_media"))
            .count(),
        0
    );
    // A second raw fetch in a pinned function is counted.
    let two = "async fn fetch_media() { w.fetch_with_str_and_init(a, &i); w.fetch_with_str_and_init(b, &i); end_session_from(s, t); }\n";
    let found = problems(&[("recorded.rs".into(), two.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("fetch_media uses `fetch_with_str_and_init` 2 time(s), pinned 1")),
        "{found:?}"
    );
}

// ---- adversary, round 5 --------------------------------------------------------------------------------------------

/// Guarding `build_url` guards one spelling of an API URL; the op table's `path` (`GET_CLIP.path`) or an unguarded
/// wrapper of `build_url` (`player.rs::live_path`) hand a media element or a link the same URL, and the browser then
/// requests it without the hooked client. Since #649 the compiler is the guard for those spellings: `Op::path` is an
/// opaque `OpPath` and `build_url` is visible only inside `crate::api` (the `compile_fail` doctests of `api/urls.rs` pin it), so the sources the adversary used no longer compile and cannot be fed to the scan
/// as a passing page. (Adapted from the round-5 test: its three rows read `GET_CLIP.path`, `GET_RECAP.path` and
/// `live_path(&GET_CLIP, ..)`, which no longer compile; the rows now spell the same flows with the one word the scan
/// still guards, `build_url`, so that the scan keeps failing a page that gets there anyway.) A literal `/api/` path is
/// caught by `tests/source_scan.rs`, R1.
#[test]
fn adv5_a_page_that_still_builds_an_api_url_with_build_url_is_caught() {
    let rows: [(&str, &str); 3] = [
        (
            "a.rs",
            "fn play(video: &HtmlVideoElement) {\n    let url = build_url(&GET_CLIP, &[(\"id\", cam)], &q).unwrap_or_default();\n    video.set_src(&url);\n}\n",
        ),
        (
            "a.rs",
            "fn save(link: &HtmlAnchorElement) {\n    let url = format!(\"{}?download=1\", build_url(&GET_RECAP, &[(\"id\", cam)], &[]).unwrap_or_default());\n    link.set_href(&url);\n    link.click();\n}\n",
        ),
        (
            "player.rs",
            "fn poster(video: &HtmlVideoElement) {\n    if let Some(p) = live_path(&GET_CLIP, cam, profile) {\n        video.set_src(&p);\n    }\n}\nfn live_path(op: &Op, c: &str, p: Profile) -> Option<String> { build_url(op, &[(\"id\", c)], &[]).ok() }\n",
        ),
    ];
    let passed: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, (file, src))| {
            problems(&[((*file).to_owned(), (*src).to_owned())], ALLOWED).is_empty()
        })
        .map(|(n, _)| n)
        .collect();
    assert_eq!(passed, Vec::<usize>::new(), "rows that passed the scan");
}

/// A qualified path after `=>`, `return` or `break` is still a call: the character before `<` there is `>` or a
/// keyword's letter, which the scan reads as generic arguments.
#[test]
fn adv5_a_type_only_pin_cannot_open_a_socket_after_an_arrow_or_a_keyword() {
    let passed: Vec<&str> = [
        "let s = match k { _ => <WebSocket>::new(&u) };",
        "return <WebSocket>::new(&u);",
        "let s = loop { break <WebSocket>::new(&u); };",
    ]
    .into_iter()
    .filter(|body| {
        !problems(
            &[(
                "player.rs".into(),
                format!("fn publish_count() {{ {body} }}\n"),
            )],
            ALLOWED,
        )
        .iter()
        .any(|p| p.contains("publish_count is pinned as a type only"))
    })
    .collect();
    assert_eq!(passed, Vec::<&str>::new(), "spellings that passed");
}

/// A type-only pin may name its word in an `impl` header: a local trait implemented for `WebSocket` builds one through
/// `Self::new`, which names no guarded word, and any page may then call the trait.
#[test]
fn adv5_a_type_only_pin_cannot_implement_a_constructor_trait_for_the_socket() {
    let src = "fn publish_count() {\n    impl Mk for WebSocket {\n        fn mk(u: &str) -> Self { Self::new(u).unwrap() }\n    }\n}\ntrait Mk { fn mk(u: &str) -> Self; }\n";
    let found = problems(&[("player.rs".into(), src.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("publish_count") || p.contains("::mk")),
        "an `impl` constructor for WebSocket in a type-only pin passed: {found:?}"
    );
}

/// An absolute `#[path]` leaves `src/` as surely as `../`: the scan never reads the file.
#[test]
fn adv5_an_absolute_path_attribute_is_caught() {
    let src = "#[path = \"/opt/extra/net.rs\"]\nmod net;\nfn f() {}\n";
    assert!(
        !one("lib.rs", src).is_empty(),
        "a module read from an absolute path passed"
    );
}

/// `#[cfg_attr(not(test), path = "..")]` sets the path in a normal build; the scan reads only `#[path = ..]`, so it
/// takes the default path, never sees a live inclusion outside `src/`, and leaves out a file the live build includes.
#[test]
fn adv5_a_path_set_by_cfg_attr_is_resolved() {
    let outside = "#[cfg_attr(not(test), path = \"../extra/net.rs\")]\nmod net;\nfn f() {}\n";
    assert!(
        !one("lib.rs", outside).is_empty(),
        "a module read from outside src/ through cfg_attr passed"
    );
    let files = [
        pair(
            "lib.rs",
            "#[cfg(test)]\nmod hidden_tests;\n#[cfg_attr(not(test), path = \"hidden_tests.rs\")]\nmod net;\n",
        ),
        pair(
            "hidden_tests.rs",
            "pub fn load() { let c = Client::new(FetchTransport); }\n",
        ),
    ];
    assert_eq!(
        test_only_files(&files),
        Vec::<String>::new(),
        "a file the live build includes through cfg_attr(path) was left out"
    );
}

/// A proof token must end where the token ends too: `TransportError::NetworkX` is not `TransportError::Network`.
#[test]
fn adv5_a_proof_must_not_be_the_start_of_a_longer_name() {
    let src = "fn send_fetch() {\n    let p = window.fetch_with_str_and_init(url, &init);\n    let e = TransportError::NetworkUnused;\n}\n";
    let found = problems(&[("web.rs".into(), src.into())], ALLOWED);
    assert!(
        found
            .iter()
            .any(|p| p.contains("send_fetch lost `TransportError::Network`")),
        "`TransportError::NetworkUnused` passed as the proof: {found:?}"
    );
}

/// The `fetch_clip` pin proves only that `fetch_media(` is called, not that the URL it built goes there: the built URL
/// can be handed to a video element while a dummy is fetched.
#[test]
fn adv5_a_pinned_build_url_cannot_feed_a_media_element() {
    let src = "async fn fetch_clip() {\n    let url = build_url(&GET_CLIP, &[(\"id\", cam)], &q).unwrap_or_default();\n    video.set_src(&url);\n    fetch_media(\"\", source, slot, current, how).await\n}\n";
    let found = problems(&[("recorded.rs".into(), src.into())], ALLOWED);
    assert!(
        found.iter().any(|p| p.contains("fetch_clip")),
        "fetch_clip handed its URL to a video element and passed: {found:?}"
    );
}

// ---- #649: the scan minors of #640, one table each ---------------------------------------------------------------

/// A proof token ends where it ends in the source too (the trailing boundary of `has_token`), and starts where it
/// starts: neither side may be the middle of a longer name.
#[test]
fn has_token_checks_both_boundaries() {
    let rows: [(&str, &str, bool); 9] = [
        ("TransportError::Network", "TransportError::Network", true),
        (
            "x TransportError::Network;",
            "TransportError::Network",
            true,
        ),
        ("TransportError::NetworkX", "TransportError::Network", false),
        (
            "TransportError::Network_1",
            "TransportError::Network",
            false,
        ),
        ("skip_after_error(", "after_error(", false),
        ("a.after_error(", "after_error(", true),
        // A token that ends in punctuation needs no trailing boundary.
        ("end_session_from(s)", "end_session_from(", true),
        (
            "MyTransportError::Network",
            "TransportError::Network",
            false,
        ),
        ("", "TransportError::Network", false),
    ];
    for (text, token, want) in rows {
        assert_eq!(has_token(text, token), want, "{text:?} has {token:?}");
    }
}

/// A qualified path (`<W>::new`) that follows `=>`, `->`, `return`, `break`, `in`, `else` or another keyword starts a
/// path: the `<` there is not the start of generic arguments, whatever the character before it is.
#[test]
fn a_qualified_path_after_an_arrow_or_a_keyword_is_a_value_use() {
    let used: [&str; 12] = [
        "match k { _ => <WebSocket>::new(&u) }",
        "match k { _ => <WebSocket as X>::new(&u) }",
        "return <WebSocket>::new(&u);",
        "break <WebSocket>::new(&u);",
        "for s in <WebSocket>::all() {}",
        "if c { 1 } else <WebSocket>::new(&u)",
        "let s = if c { a } else { <WebSocket>::new(&u) };",
        "match <WebSocket>::new(&u) { _ => {} }",
        "while <WebSocket>::ready() {}",
        "let f = move || <WebSocket>::new(&u);",
        "let s = (<WebSocket>::new(&u), 1);",
        "let s = x == <WebSocket>::new(&u);",
    ];
    let missed: Vec<&str> = used
        .into_iter()
        .filter(|body| !used_as_a_value(body, "WebSocket"))
        .collect();
    assert_eq!(
        missed,
        Vec::<&str>::new(),
        "qualified paths not read as a use"
    );
    // Generic arguments are not a path: a type position stays a type.
    let types: [&str; 5] = [
        "let s: Vec<WebSocket> = Vec::new();",
        "let s: Option<WebSocket> = None;",
        "fn f() -> Option<WebSocket> { None }",
        "let s: HashMap<K, WebSocket>;",
        "let s: Vec<Vec<WebSocket>>;",
    ];
    let read_as_use: Vec<&str> = types
        .into_iter()
        .filter(|body| used_as_a_value(body, "WebSocket"))
        .collect();
    assert_eq!(read_as_use, Vec::<&str>::new(), "types read as a use");
}

/// A type-only pin may not implement a trait for its guarded word: the impl builds one through `Self::new`, and any
/// page may then call the trait.
#[test]
fn an_impl_for_a_guarded_type_in_a_type_only_pin_is_a_violation() {
    let impls: [&str; 6] = [
        "impl Mk for WebSocket { fn mk(u: &str) -> Self { Self::new(u).unwrap() } }",
        "impl<T> Mk<T> for WebSocket {}",
        "impl Mk for &WebSocket {}",
        "impl Mk for &'a mut WebSocket {}",
        "impl crate::Mk for web_sys::WebSocket {}",
        "impl\n    Mk\n    for\n    WebSocket\n{}",
    ];
    let passed: Vec<&str> = impls
        .into_iter()
        .filter(|body| {
            let src = format!("fn publish_count() {{ {body} }}\n");
            !problems(&[("player.rs".into(), src)], ALLOWED)
                .iter()
                .any(|p| p.contains("publish_count"))
        })
        .collect();
    assert_eq!(passed, Vec::<&str>::new(), "impls that passed");
    // A type position that is no impl stays allowed: `for` in a loop names no type after it.
    let fine = "fn publish_count() { let s: Option<WebSocket> = None; for x in xs { drop(x); } }\n";
    let found = problems(&[("player.rs".into(), fine.into())], ALLOWED);
    assert!(
        !found.iter().any(|p| p.contains("publish_count is pinned")),
        "{found:?}"
    );
}

/// A `#[path]` that leaves `src/` is reported however it is spelled; `cfg_attr(.., path = ..)` is read as a path
/// that applies in some build.
#[test]
fn a_module_path_outside_src_is_reported_in_every_spelling() {
    let rows: [&str; 9] = [
        "#[path = \"../extra/net.rs\"]\nmod net;\n",
        "#[path = \"/opt/extra/net.rs\"]\nmod net;\n",
        "#[path=\"/net.rs\"]\nmod net;\n",
        "#[path = r\"../extra/net.rs\"]\nmod net;\n",
        "#[path = r#\"/opt/net.rs\"#]\nmod net;\n",
        "#[path = r##\"../extra/\"net\".rs\"##]\nmod net;\n",
        "#[cfg_attr(not(test), path = \"../extra/net.rs\")]\nmod net;\n",
        "#[cfg_attr(feature = \"x\", path = \"/opt/net.rs\")]\nmod net;\n",
        "#[cfg_attr(all(a, b), doc = \"x\", path = r#\"../n.rs\"#)]\nmod net;\n",
    ];
    let passed: Vec<&str> = rows
        .into_iter()
        .filter(|src| one("lib.rs", &format!("{src}fn f() {{}}\n")).is_empty())
        .collect();
    assert_eq!(passed, Vec::<&str>::new(), "spellings that passed");
    // Inside `src/` is no problem, in any spelling.
    for src in [
        "#[path = \"x/net.rs\"]\nmod net;\n",
        "#[path = r\"x/net.rs\"]\nmod net;\n",
        "#[cfg_attr(not(test), path = \"x/net.rs\")]\nmod net;\n",
        "#[cfg_attr(not(test), doc = \"path = ../x\")]\nmod net;\n",
    ] {
        // #744 r4: inside `src/` raises no inclusion problem; the allow-list reports the attribute and nothing else.
        let found = one("lib.rs", src);
        if src.contains("doc = ") {
            // A string that says `path` is no attribute `path`.
            assert_eq!(found, Vec::<String>::new(), "{src}");
        } else {
            assert_eq!(found.len(), 1, "{src}: {found:?}");
            assert!(found[0].contains("a `#[path]` other than"), "{found:?}");
        }
    }
    // The path a `cfg_attr` sets is a live inclusion: the file it names is scanned.
    let files = [
        pair(
            "lib.rs",
            "#[cfg(test)]\nmod t;\n#[cfg_attr(not(test), path = \"t.rs\")]\nmod live;\n",
        ),
        pair("t.rs", "fn f() { Client::new(T) }\n"),
    ];
    assert_eq!(test_only_files(&files), Vec::<String>::new());
    // A `cfg_attr` path applies in some builds only: where it does not, the default path is the file, so a file a
    // test-only `mod` names and a conditional `path` mod leaves at its default is still included live.
    let files = [
        pair(
            "lib.rs",
            "#[cfg(test)]\nmod t;\n#[cfg_attr(feature = \"x\", path = \"o.rs\")]\nmod t;\n",
        ),
        pair("t.rs", "fn f() { Client::new(T) }\n"),
    ];
    assert_eq!(test_only_files(&files), Vec::<String>::new());
    // A test-only `mod` whose `cfg_attr` path applies only in tests stays test-only.
    let files = [
        pair(
            "lib.rs",
            "#[cfg(test)]\n#[cfg_attr(test, path = \"t.rs\")]\nmod t;\n",
        ),
        pair("t.rs", "fn f() { Client::new(T) }\n"),
    ];
    assert_eq!(test_only_files(&files), vec!["t.rs".to_owned()]);
}

/// A `#[cfg(test)]` before a const generic parameter (with or without a default) is not an item: its `=` must not make
/// the scan blank everything up to the next `;`, which hides the next live function.
#[test]
fn a_test_only_const_generic_parameter_does_not_hide_the_next_function() {
    let rows: [&str; 6] = [
        "struct S<#[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<T, #[cfg(test)] const N: usize = 3> { x: T }\n",
        "trait Tr<#[cfg(test)] const N: usize = 3> {}\n",
        "trait Tr<T, #[cfg(test)] const N: usize = { 3 }> {}\n",
        "struct S<#[cfg(test)] const N: usize> { x: u8 }\n",
        "struct S<A, #[cfg(test)] const N: usize = 3, B> { x: u8 }\n",
    ];
    let hidden: Vec<&str> = rows
        .into_iter()
        .filter(|head| {
            // The `;` after the function is what a wrongly read const item would run on to.
            let src =
                format!("{head}fn leak() {{ Client::new(FetchTransport); }}\nconst Z: u8 = 0;\n");
            !one("a.rs", &src).iter().any(|p| p.contains("a.rs::leak"))
        })
        .collect();
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "heads that hid the next function"
    );
    // A real test-only const item still goes, however it is placed after `;`, `}` or `{`.
    for src in [
        "#[cfg(test)]\nconst X: usize = 3;\nfn live() {}\n",
        "fn a() {}\n#[cfg(test)]\nconst X: Client = Client::new(T);\nfn live() {}\n",
        "mod m {\n    #[cfg(test)]\n    const X: Client = Client::new(T);\n}\n",
        "impl S {\n    #[cfg(test)]\n    const X: Client = Client::new(T);\n}\n",
    ] {
        assert_eq!(one("a.rs", src), Vec::<String>::new(), "{src}");
    }
}

// ---- adversary round 1 of #649 -------------------------------------------------------------------------------------

/// A `#[cfg(test)]` const generic parameter is still in the generics when another attribute (`#[allow]`, `#[doc]`)
/// sits between the `<` or `,` and the marker: the scan must not read its default as an item and blank the next
/// function up to the following `;`.
#[test]
fn adv649_a_test_only_const_generic_behind_another_attribute_hides_nothing() {
    let rows: [&str; 5] = [
        // The shape rustfmt gives the head (and keeps): a line per parameter, a trailing comma.
        "pub struct S<\n    #[allow(unused)]\n    #[cfg(test)] const N: usize = 3,\n> {\n    x: u8,\n}\n",
        "struct S<#[allow(unused)] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<T, #[doc = \"n\"] #[cfg(test)] const N: usize = 3> { x: T }\n",
        "trait Tr<#[allow(dead_code)]\n    #[cfg(test)] const N: usize = 3> {}\n",
        "struct S<#[cfg_attr(all(), allow(unused))] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
    ];
    let hidden: Vec<&str> = rows
        .into_iter()
        .filter(|head| {
            let src =
                format!("{head}fn leak() {{ Client::new(FetchTransport); }}\nconst Z: u8 = 0;\n");
            !one("a.rs", &src).iter().any(|p| p.contains("a.rs::leak"))
        })
        .collect();
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "heads that hid the next function"
    );
}

/// A qualified path is a value use after every token that can start an expression: `&mut`, a struct-literal field's
/// `:`, and a comparison's `>`.
#[test]
fn adv649_a_qualified_path_after_mut_a_field_colon_or_a_comparison_is_a_value_use() {
    let used: [&str; 4] = [
        "let s = &mut <WebSocket>::new(&u);",
        "let s = Slot { s: <WebSocket>::new(&u) };",
        "let b = n > <WebSocket>::count();",
        "let s = &mut <WebSocket as Mk>::mk(&u);",
    ];
    let missed: Vec<&str> = used
        .into_iter()
        .filter(|body| !used_as_a_value(body, "WebSocket"))
        .collect();
    assert_eq!(
        missed,
        Vec::<&str>::new(),
        "qualified paths not read as a use"
    );
}

/// A raw identifier names the same type: `r#WebSocket` in an `impl .. for` header or as a qualified path's self type
/// in a type-only pin opens a socket as surely as the plain name.
#[test]
fn adv649_a_raw_identifier_does_not_hide_a_use_in_a_type_only_pin() {
    let bodies: [&str; 3] = [
        "impl Mk for r#WebSocket { fn mk(u: &str) -> Self { Self::new(u).unwrap() } }",
        "let s = <r#WebSocket>::new(&u);",
        "let s = (<r#WebSocket as Mk>::mk(&u), 1);",
    ];
    let passed: Vec<&str> = bodies
        .into_iter()
        .filter(|body| {
            let src = format!("fn publish_count() {{ {body} }}\n");
            !problems(&[("player.rs".into(), src)], ALLOWED)
                .iter()
                .any(|p| p.contains("publish_count"))
        })
        .collect();
    assert_eq!(passed, Vec::<&str>::new(), "spellings that passed");
}

/// Rust processes escapes in a `#[path]` string: `"\x2e\x2e/net.rs"` is `../net.rs` and `"\x2fopt/net.rs"` is
/// `/opt/net.rs`. Both leave `src/`, so the scan must report them (or refuse a path it cannot resolve).
#[test]
fn adv649_an_escaped_path_attribute_outside_src_is_reported() {
    let rows: [&str; 4] = [
        "#[path = \"\\x2e\\x2e/extra/net.rs\"]\nmod net;\n",
        "#[path = \"\\x2fopt/extra/net.rs\"]\nmod net;\n",
        "#[path = \"\\u{2e}\\u{2e}/extra/net.rs\"]\nmod net;\n",
        "#[cfg_attr(not(test), path = \"\\x2e\\x2e/extra/net.rs\")]\nmod net;\n",
    ];
    let passed: Vec<&str> = rows
        .into_iter()
        .filter(|src| one("lib.rs", &format!("{src}fn f() {{}}\n")).is_empty())
        .collect();
    assert_eq!(passed, Vec::<&str>::new(), "spellings that passed");
}

/// A nested `cfg_attr` sets the path too: `#[cfg_attr(a, cfg_attr(b, path = ".."))]`.
#[test]
fn adv649_a_path_in_a_nested_cfg_attr_is_read() {
    let src = "#[cfg_attr(all(), cfg_attr(not(test), path = \"../extra/net.rs\"))]\nmod net;\nfn f() {}\n";
    assert!(
        !one("lib.rs", src).is_empty(),
        "a module read from outside src/ through a nested cfg_attr passed"
    );
}

/// The kept row of `a_test_only_const_generic_parameter_does_not_hide_the_next_function` shapes, but with the
/// `#[cfg(test)]` const generic in an `impl` header or an `enum`, both of which take generics too.
#[test]
fn adv649_a_test_only_const_generic_in_an_enum_or_type_alias_hides_nothing() {
    let rows: [&str; 3] = [
        "enum E<#[cfg(test)] const N: usize = 3> { A }\n",
        "type A<T, #[cfg(test)] const N: usize = 3> = Vec<T>;\n",
        "union U<#[cfg(test)] const N: usize = 3> { x: u8 }\n",
    ];
    let hidden: Vec<&str> = rows
        .into_iter()
        .filter(|head| {
            let src =
                format!("{head}fn leak() {{ Client::new(FetchTransport); }}\nconst Z: u8 = 0;\n");
            !one("a.rs", &src).iter().any(|p| p.contains("a.rs::leak"))
        })
        .collect();
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "heads that hid the next function"
    );
}

// ---- #653: the typed URL functions -------------------------------------------------------------------------------

/// `(file, function, guarded word, body)`: an allowed call site of each typed URL function, as fabricated source.
const TYPED_URL_SITES: [(&str, &str, &str, &str); 6] = [
    (
        "recorded.rs",
        "fetch_clip",
        "clip_url",
        "clip_url(c, &a, &b, false).unwrap_or_default(); fetch_media()",
    ),
    (
        "recorded.rs",
        "fetch_recap",
        "recap_url",
        "recap_url(c).unwrap_or_default(); fetch_media()",
    ),
    (
        "player.rs",
        "live_url",
        "live_stream_url",
        "live_stream_url(w, c, a, b).ok()",
    ),
    (
        "event_link.rs",
        "open",
        "event_socket_url",
        "event_socket_url().ok(); self.on_closed(1)",
    ),
    // The wrapper's two callers: a use anywhere else, or a second use in either, is reported.
    (
        "player.rs",
        "run_http",
        "live_url",
        "live_url(); refused(); fetch_with_str_and_init()",
    ),
    (
        "player.rs",
        "run_ws",
        "live_url",
        "live_url(); lost(); WebSocket::new()",
    ),
];

/// The typed URL functions of `api::urls` each have exactly one allowed call site, and a call anywhere else, or a second
/// one in the allowed function, fails the scan (TEST-9: one row per function and per way of going wrong).
#[test]
fn the_typed_url_functions_are_guarded_with_one_allowed_call_site_each() {
    for (file, function, word, body) in TYPED_URL_SITES {
        let src = |extra: &str| format!("fn {function}() {{ {body} {extra} }}\n");
        // Only the problems about the function or word under test: the other allowed entries are absent from the fabricated
        // sources and are reported as gone.
        let run = |name: &str, source: String| -> Vec<String> {
            problems(&[(name.to_owned(), source)], ALLOWED)
                .into_iter()
                .filter(|p| {
                    // Another entry's "is gone" names the word only as its own use.
                    let other_gone =
                        p.ends_with("is gone") && !p.contains(&format!("::{function} "));
                    !other_gone
                        && (p.contains(function) || p.contains(word) || p.starts_with("a.rs"))
                })
                .collect()
        };
        // The allowed call site passes.
        assert_eq!(
            run(file, src("")),
            Vec::<String>::new(),
            "{function} itself"
        );
        // A second use in the allowed function is a count mismatch.
        let call = format!("{word}()");
        assert!(
            !run(file, src(&call)).is_empty(),
            "a second {word} call in {function} passed"
        );
        // The same function in another file, a page that builds the URL elsewhere, and a path-qualified call.
        assert!(
            !run("other.rs", src("")).is_empty(),
            "{word} in another file"
        );
        for spelling in [
            format!("fn load() {{ {word}(); }}\n"),
            format!("fn load() {{ api::urls::{word}(); }}\n"),
            format!("fn load() {{ let f = {word}; }}\n"),
        ] {
            assert!(
                !run("a.rs", spelling.clone()).is_empty(),
                "{spelling:?} passed in a page"
            );
        }
        // Without the proof the function is no longer allowed. (`live_url` builds a URL and fetches nothing, so its proof is
        // the call itself: the pin there is the exact file, function and count.)
        let proof = ALLOWED
            .iter()
            .find(|a| a.file == file && a.function == function)
            .map(|a| a.proof)
            .expect("an allowed row for the site");
        if !proof.contains(word) {
            let proofless = format!("fn {function}() {{ {word}(); }}\n");
            assert!(
                !run(file, proofless).is_empty(),
                "{function} without its proof passed"
            );
        }
    }
}

/// The kept adversary rows cover one spelling each; these are the neighbours that must keep their verdict: generic
/// arguments are not a value use (so the `>` and `:` rules did not widen), an escaped quote does not hide a `#[path]`, and
/// a qualified path in a type position is reported (documented in the module doc).
#[test]
fn qualified_path_rules_keep_generic_arguments_apart_and_report_type_position_paths() {
    let types: [&str; 5] = [
        "let v: Vec<WebSocket> = Vec::new();",
        "let m: HashMap<K, WebSocket> = HashMap::new();",
        "let o: Option<Vec<WebSocket>> = None;",
        "struct S { s: Vec<WebSocket> }",
        "fn f(x: &mut Vec<WebSocket>) {}",
    ];
    let wrong: Vec<&str> = types
        .into_iter()
        .filter(|body| used_as_a_value(body, "WebSocket"))
        .collect();
    assert_eq!(wrong, Vec::<&str>::new(), "generic arguments read as a use");
    // Documented fail-safe: a qualified path in a type position is a report.
    for body in [
        "fn f() -> <WebSocket as X>::Out { todo() }",
        "let x: <WebSocket as X>::Out = y;",
    ] {
        assert!(used_as_a_value(body, "WebSocket"), "{body}");
    }
    // An escaped quote inside the literal does not end it early and hide the path.
    let src = "#[path = \"a\\\"/../../x.rs\"]\nmod net;\nfn f() {}\n";
    assert!(!one("lib.rs", src).is_empty(), "{src}");
}

// ---- adversary round 1 of #653 -------------------------------------------------------------------------------------

/// A typed URL function is caught however a page spells the call: a raw identifier, a `use .. as` alias, a grouped
/// alias, a module-level function pointer, a `static`.
#[test]
fn adv653_a_typed_url_function_is_caught_in_every_spelling() {
    let mut passed = Vec::new();
    for word in [
        "clip_url",
        "recap_url",
        "live_stream_url",
        "event_socket_url",
    ] {
        for src in [
            format!("fn load() {{ let u = r#{word}(a); }}\n"),
            format!("use crate::api::urls::{word} as u;\nfn load() {{ let x = u(a); }}\n"),
            format!("use crate::api::urls::{{{word} as u}};\nfn load() {{ let x = u(a); }}\n"),
            format!(
                "use crate::api::urls::{{self as k}};\nfn load() {{ let x = k::{word}(a); }}\n"
            ),
            format!("const F: fn() = crate::api::urls::{word};\nfn load() {{ let x = F(); }}\n"),
            format!("static F: fn() = {word};\nfn load() {{ let x = F(); }}\n"),
            format!("fn load() {{ let x = <() as Tr>::{word}(); }}\n"),
            format!("fn load() {{ let f = crate::api::urls::{word} as fn(); }}\n"),
        ] {
            if one("a.rs", &src).is_empty() {
                passed.push(src);
            }
        }
    }
    assert_eq!(passed, Vec::<String>::new(), "spellings that passed");
}

/// `player.rs::live_url` is the allowed call site of `live_stream_url`, and its proof is that call itself, so the URL
/// it returns is handled by nothing: the pin's reason says only `run_http` and `run_ws` use it, which the scan must hold
/// (as #649 held for the unguarded `build_url` wrapper `live_path`). Another function of `player.rs` that hands
/// `live_url`'s URL to a media element reaches the API without any `401` handling.
#[test]
fn adv653_a_second_caller_of_the_live_url_wrapper_is_caught() {
    let src = "fn live_url(which: LiveStream, camera: &str, profile: Profile) -> Option<String> {\n    \
               live_stream_url(which, camera, profile.stream.query(), profile.mode.query()).ok()\n}\n\
               fn poster(img: &web_sys::HtmlImageElement, camera: &str, p: Profile) {\n    \
               if let Some(u) = live_url(LiveStream::Http, camera, p) { img.set_src(&u); }\n}\n";
    let found: Vec<String> = problems(&[("player.rs".to_owned(), src.to_owned())], ALLOWED)
        .into_iter()
        .filter(|p| p.contains("poster"))
        .collect();
    assert!(
        !found.is_empty(),
        "a page function that uses live_url's URL directly passed the scan"
    );
}

/// The `#[path]` refusal reads every literal form: a raw literal with a backslash, a byte-string, a C-string, and a
/// literal with a suffix-free escape of `/`.
#[test]
fn adv653_a_path_attribute_with_any_backslash_or_odd_literal_is_reported() {
    let rows: [&str; 4] = [
        "#[path = r\"..\\extra\\net.rs\"]\nmod net;\n",
        "#[path = r#\"\\x2e\\x2e/extra/net.rs\"#]\nmod net;\n",
        "#[cfg_attr(all(), cfg_attr(all(), cfg_attr(not(test), path = \"\\x2e\\x2e/net.rs\")))]\nmod net;\n",
        "#[path = \"a\\\\\"]\nmod net;\n",
    ];
    let passed: Vec<&str> = rows
        .into_iter()
        .filter(|src| one("lib.rs", &format!("{src}fn f() {{}}\n")).is_empty())
        .collect();
    assert_eq!(passed, Vec::<&str>::new(), "spellings that passed");
}

/// A qualified path is a value use after every token that starts an expression, not only the ones #649 listed.
#[test]
fn adv653_a_qualified_path_after_any_expression_start_is_a_value_use() {
    let used: [&str; 12] = [
        "let s = (<WebSocket>::new(&u), 1);",
        "let s = [<WebSocket>::new(&u)];",
        "let s = || <WebSocket>::new(&u);",
        "let s = move || <WebSocket>::new(&u);",
        "let b = !<WebSocket>::ok();",
        "let b = a && <WebSocket>::ok();",
        "let b = a || <WebSocket>::ok();",
        "let b = a == <WebSocket>::count();",
        "let b = a >= <WebSocket>::count();",
        "let b = a >> <WebSocket>::count();",
        "f(a, <r#WebSocket as Mk>::mk(&u));",
        "let s = &mut <r#WebSocket>::new(&u);",
    ];
    let missed: Vec<&str> = used
        .into_iter()
        .filter(|body| !used_as_a_value(body, "WebSocket"))
        .collect();
    assert_eq!(
        missed,
        Vec::<&str>::new(),
        "qualified paths not read as a use"
    );
}

/// The const generic fix skips attributes back to `<` or `,`; a lifetime, a type parameter with bounds and a nested
/// attribute bracket must not confuse it.
#[test]
fn adv653_a_test_only_const_generic_after_bounds_or_nested_brackets_hides_nothing() {
    let rows: [&str; 4] = [
        "struct S<'a, T: Clone + 'a, #[allow(unused)] #[cfg(test)] const N: usize = 3> { x: &'a T }\n",
        "struct S<#[cfg_attr(all(), allow(unused))]\n    #[allow(dead_code)]\n    #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<T: Into<u8>, #[doc = \"[\"] #[cfg(test)] const N: usize = 3> { x: T }\n",
        "impl<#[allow(unused)] #[cfg(test)] const N: usize> S<N> {}\n",
    ];
    let hidden: Vec<&str> = rows
        .into_iter()
        .filter(|head| {
            let src =
                format!("{head}fn leak() {{ Client::new(FetchTransport); }}\nconst Z: u8 = 0;\n");
            !one("a.rs", &src).iter().any(|p| p.contains("a.rs::leak"))
        })
        .collect();
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "heads that hid the next function"
    );
}

/// `previous_is_generic_punctuation` walks back over an attribute's brackets; a bracket inside a string literal of the
/// attribute (`#[doc = "]"]`, `#[doc = "["]`, an escaped quote before one) must not end or open the walk early.
#[test]
fn a_bracket_inside_an_attribute_string_does_not_hide_a_test_only_const_generic() {
    let rows: [&str; 5] = [
        "struct S<#[doc = \"]\"] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<#[doc = \"[\"] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<#[doc = \"]]\"] #[allow(unused)] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<#[doc = \"a\\\"]\"] #[cfg(test)] const N: usize = 3> { x: u8 }\n",
        "struct S<T, #[doc = \"]\"] #[doc = \"[\"] #[cfg(test)] const N: usize = 3> { x: T }\n",
    ];
    let hidden: Vec<&str> = rows
        .into_iter()
        .filter(|head| {
            let src =
                format!("{head}fn leak() {{ Client::new(FetchTransport); }}\nconst Z: u8 = 0;\n");
            !one("a.rs", &src).iter().any(|p| p.contains("a.rs::leak"))
        })
        .collect();
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "heads that hid the next function"
    );
}

/// The function itself, on text whose strings are not blanked (the pipeline blanks them first, so this is the defence in
/// depth the walk keeps): a bracket in a string literal of a skipped attribute does not end or open the walk early.
#[test]
fn the_generic_position_walk_skips_brackets_inside_string_literals() {
    let rows: [(&str, bool); 8] = [
        ("S<#[doc = \"]\"] #[cfg(test)] const N", true),
        ("S<#[doc = \"[\"] #[cfg(test)] const N", true),
        (
            "S<#[doc = \"]]\"] #[allow(unused)] #[cfg(test)] const N",
            true,
        ),
        ("S<#[doc = \"a\\\"]\"] #[cfg(test)] const N", true),
        (
            "S<T, #[doc = \"]\"] #[doc = \"[\"] #[cfg(test)] const N",
            true,
        ),
        ("fn f() {} #[doc = \"]\"] #[cfg(test)] const N", false),
        // A quote the walk cannot pair gives the fail-safe answer, "a generic position": not an item, the text stays visible to
        // the scan (the answer "an item" would hide the text up to the const's `;`).
        ("S<#[doc = \"unterminated] #[cfg(test)] const N", true),
        ("S<T, #[doc = '\"'] #[cfg(test)] const N", true),
    ];
    for (src, want) in rows {
        let c: Vec<char> = src.chars().collect();
        let at = src.find("#[cfg(test)]").expect("marker");
        let at = src[..at].chars().count();
        assert_eq!(previous_is_generic_punctuation(&c, at), want, "{src}");
    }
}

/// #717 r2 adversary: the abortable transport is a browser transport like `FetchTransport`; a page that sends through it
/// directly reaches the network without the `401` hook, so the scan must report it. The real page sources are scanned
/// with one fabricated page added, and the report must name that page.
fn adv717_found_in_extra_page(src: &str) -> Vec<String> {
    let mut files = page_sources();
    files.push(("adv717_page.rs".into(), src.into()));
    problems(&files, ALLOWED)
        .into_iter()
        .filter(|p| p.contains("adv717_page"))
        .collect()
}

#[test]
fn adv717_a_page_sending_through_the_abortable_transport_is_reported() {
    let found = adv717_found_in_extra_page(
        "fn load() {\n    let r = AbortableFetchTransport::new(None).send(req);\n}\n",
    );
    assert!(
        !found.is_empty(),
        "a raw send through `AbortableFetchTransport` passed the scan"
    );
}

/// #717 r2 adversary: the same, built through `Default` and named through a `use` alias.
#[test]
fn adv717_an_aliased_default_abortable_transport_is_reported() {
    let found = adv717_found_in_extra_page(
        "use crate::web::AbortableFetchTransport as T;\nfn load() {\n    let r = T::default().send(req);\n}\n",
    );
    assert!(
        !found.is_empty(),
        "an aliased raw send through `AbortableFetchTransport` passed the scan"
    );
}

/// #717 r2 adversary (control): the same page through `FetchTransport` is reported, so the harness can see a page.
#[test]
fn adv717_control_a_page_sending_through_fetch_transport_is_reported() {
    let found =
        adv717_found_in_extra_page("fn load() {\n    let r = FetchTransport.send(req);\n}\n");
    assert!(!found.is_empty(), "the control page passed the scan");
}

// ---- #717 r3 adversary ---------------------------------------------------------------------------------------------

/// The real page sources with `web.rs` replaced by its real text plus `extra`, and the problems that name `web.rs`.
fn adv717r3_found_with_web_rs_extra(extra: &str) -> Vec<String> {
    let mut files = page_sources();
    let web = files
        .iter_mut()
        .find(|(name, _)| name == "web.rs")
        .expect("web.rs is scanned");
    web.1.push_str(extra);
    problems(&files, ALLOWED)
}

/// #717 r3 adversary: before #717 the raw `fetch` lived inside `FetchTransport::send`, so any new function that reached the
/// network had to name a guarded word (`FetchTransport` or `fetch_with*`). The PR moved it into the private helper
/// `send_fetch`, whose name is not guarded: a new public function in `web.rs` that forwards to it sends a request with
/// neither the `401` hook nor the CSRF header, and a page can call it without naming any guarded word.
#[test]
fn adv717r3_a_new_web_rs_function_forwarding_to_send_fetch_is_reported() {
    let found = adv717r3_found_with_web_rs_extra(
        "\npub async fn raw_send(req: Request) -> Result<Response, TransportError> {\n    send_fetch(req, None).await\n}\n",
    );
    assert!(
        !found.is_empty(),
        "a raw, unhooked send through `send_fetch` passed the scan"
    );
}

/// #717 r3 adversary: the same through a second `impl Transport` on an unguarded public type of `web.rs`: the new `send`
/// is summed into the pinned `web.rs::send` (which holds no guarded word of its own), so the exact count still matches,
/// and a page then sends with `BrowserSleeper.send(req)`.
#[test]
fn adv717r3_a_second_transport_impl_over_send_fetch_is_reported() {
    let found = adv717r3_found_with_web_rs_extra(
        "\nimpl Transport for BrowserSleeper {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}\n",
    );
    assert!(
        !found.is_empty(),
        "an unhooked `impl Transport` over `send_fetch` passed the scan"
    );
}

/// #717 r3 adversary (control): the page calling such a helper names no guarded word, so only the `web.rs` side can be
/// caught; this pins that a plain call from a page really is silent, which is why the helper itself must be guarded.
#[test]
fn adv717r3_control_a_page_calling_a_web_helper_names_no_guarded_word() {
    let found = adv717_found_in_extra_page(
        "fn load() {\n    let r = crate::web::raw_send(req);\n    let s = crate::web::BrowserSleeper.send(req);\n}\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

/// #717 r3 adversary: a page that builds the abortable transport by a struct literal, a qualified path, a turbofish, a
/// closure or a generic argument is still reported (the word itself is guarded wherever it appears in a page).
#[test]
fn adv717r3_every_page_spelling_of_the_abortable_transport_is_reported() {
    for src in [
        "fn load() {\n    let t = AbortableFetchTransport { signal: None };\n}\n",
        "fn load() {\n    let r = <AbortableFetchTransport as Transport>::send(&t, req);\n}\n",
        "fn load() {\n    let c = SessionClientLike::<AbortableFetchTransport>::build();\n}\n",
        "fn load() {\n    let f = || crate::web::AbortableFetchTransport::new(None);\n}\n",
        "fn load<T: Transport>() {}\nfn go() { load::<r#AbortableFetchTransport>(); }\n",
        "use crate::web::*;\nstatic T: Option<AbortableFetchTransport> = None;\n",
    ] {
        assert!(
            !adv717_found_in_extra_page(src).is_empty(),
            "passed the scan: {src}"
        );
    }
}

/// #717 r3 adversary: in `web.rs`, a new function that builds the abortable transport by a struct literal (which the
/// type-only check of `used_as_a_value` does not see) is still reported by the exact count of its function.
#[test]
fn adv717r3_a_struct_literal_in_a_new_web_rs_function_is_reported() {
    for extra in [
        "\npub fn unhooked() -> impl Transport { AbortableFetchTransport { signal: None } }\n",
        "\nimpl Default for AbortableFetchTransport {\n    fn default() -> Self { Self { signal: None } }\n}\n",
        "\npub type Raw = AbortableFetchTransport;\n",
    ] {
        assert!(
            !adv717r3_found_with_web_rs_extra(extra).is_empty(),
            "passed the scan: {extra}"
        );
    }
}

// ---- #717 r4 adversary ---------------------------------------------------------------------------------------------

/// The real page sources with `web.rs`'s text changed by `edit` (which must change it), and every problem found.
fn adv717r4_found_with_web_rs(edit: impl Fn(&str) -> String) -> Vec<String> {
    let mut files = page_sources();
    let web = files
        .iter_mut()
        .find(|(name, _)| name == "web.rs")
        .expect("web.rs is scanned");
    let changed = edit(&web.1);
    assert_ne!(changed, web.1, "the edit changed nothing");
    web.1 = changed;
    problems(&files, ALLOWED)
}

/// #717 r4 adversary: every spelling of a new caller of `send_fetch` in `web.rs` is reported: a path call, a raw
/// identifier, a function pointer, a nested module through `super::`, a `static`, a closure.
#[test]
fn adv717r4_every_spelling_of_a_new_send_fetch_caller_in_web_rs_is_reported() {
    for extra in [
        "\npub async fn raw(req: Request) -> Result<Response, TransportError> {\n    self::send_fetch(req, None).await\n}\n",
        "\npub async fn raw(req: Request) -> Result<Response, TransportError> {\n    crate::web::send_fetch(req, None).await\n}\n",
        "\npub async fn raw(req: Request) -> Result<Response, TransportError> {\n    r#send_fetch(req, None).await\n}\n",
        "\npub fn raw() -> impl Fn(Request) -> F {\n    let f = send_fetch;\n    move |r| f(r, None)\n}\n",
        "\npub mod raw {\n    pub async fn go(req: Request) -> Result<Response, TransportError> {\n        super::send_fetch(req, None).await\n    }\n}\n",
        "\npub static RAW: fn(Request, Option<&AbortSignal>) -> F = send_fetch;\n",
        "\npub fn raw() -> impl Fn(Request) -> F { |r| send_fetch(r, None) }\n",
    ] {
        assert!(
            !adv717r3_found_with_web_rs_extra(extra).is_empty(),
            "passed the scan: {extra}"
        );
    }
}

/// #717 r4 adversary: the `send` pin now has a proof, so a new harmless `send` anywhere in `web.rs` (one that sends
/// nothing) is reported because it lacks `send_fetch(`; one that has it changes the exact count. Either way no new `send`
/// slips in by being summed into the pin.
#[test]
fn adv717r4_any_new_send_in_web_rs_is_reported() {
    for extra in [
        "\nimpl BrowserSleeper {\n    pub fn send(&self) {}\n}\n",
        "\nimpl Transport for BrowserSleeper {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}\n",
        // The proof spelled with a space is not the proof; the extra word is counted.
        "\nimpl Transport for BrowserSleeper {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch (req, None).await\n    }\n}\n",
    ] {
        assert!(
            !adv717r3_found_with_web_rs_extra(extra).is_empty(),
            "passed the scan: {extra}"
        );
    }
}

/// #717 r4 adversary: a new `send` that keeps the total of 2 by taking the call out of `FetchTransport::send` (which
/// then forwards to the new one) is reported: every `send` must hold `send_fetch(` itself.
#[test]
fn adv717r4_moving_the_send_fetch_call_into_a_new_send_is_reported() {
    let found = adv717r4_found_with_web_rs(|web| {
        web.replacen(
            "impl Transport for FetchTransport {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}\n",
            "impl Transport for FetchTransport {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        BrowserSleeper.send(req).await\n    }\n}\n\nimpl Transport for BrowserSleeper {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}\n",
            1,
        )
    });
    assert!(!found.is_empty(), "the moved call passed the scan");
}

/// #717 r4 adversary: a copy of the raw fetch (the next step in the chain below `send_fetch`) in a new `web.rs` function
/// is reported by the `fetch_with` prefix, in each of web-sys's spellings.
#[test]
fn adv717r4_a_copy_of_the_raw_fetch_in_a_new_web_rs_function_is_reported() {
    for call in [
        "window.fetch_with_str(&url)",
        "window.fetch_with_request(&r)",
        "window.fetch_with_request_and_init(&r, &init)",
        "window.fetch_with_str_and_init(&url, &init)",
    ] {
        let extra = format!(
            "\npub async fn raw(url: String) -> Option<JsValue> {{\n    let window = web_sys::window()?;\n    let init = RequestInit::new();\n    JsFuture::from({call}).await.ok()\n}}\n"
        );
        assert!(
            !adv717r3_found_with_web_rs_extra(&extra).is_empty(),
            "passed the scan: {call}"
        );
    }
}

/// #717 r4 adversary: a nested `fn` put inside `send_fetch`'s body moves the rest of it into another bucket, and a second
/// `send_fetch` (in an inner module) doubles the pinned header; both are reported.
#[test]
fn adv717r4_reshaping_send_fetch_itself_is_reported() {
    let found = adv717r4_found_with_web_rs(|web| {
        web.replacen(
            "    let window = web_sys::window().ok_or(TransportError::Network)?;\n",
            "    fn send() {}\n    let window = web_sys::window().ok_or(TransportError::Network)?;\n",
            1,
        )
    });
    assert!(
        !found.is_empty(),
        "a nested fn in send_fetch passed the scan"
    );
    let found = adv717r3_found_with_web_rs_extra(
        "\nmod inner {\n    async fn send_fetch(req: Request) -> Result<Response, TransportError> {\n        Err(TransportError::Network)\n    }\n}\n",
    );
    assert!(!found.is_empty(), "a second send_fetch passed the scan");
}

/// #717 r4 adversary: a page that names `send_fetch` (by path or a `use`) is reported.
#[test]
fn adv717r4_a_page_naming_send_fetch_is_reported() {
    for src in [
        "fn load() {\n    let r = crate::web::send_fetch(req, None);\n}\n",
        "use crate::web::send_fetch;\nfn load() { send_fetch(req, None); }\n",
        "use crate::web::send_fetch as go;\nfn load() { go(req, None); }\n",
    ] {
        assert!(
            !adv717_found_in_extra_page(src).is_empty(),
            "passed the scan: {src}"
        );
    }
}

// ---- #744: the #717 r4 follow-ups ----------------------------------------------------------------------------------

/// The real page sources with the text of `file` changed by `edit` (which must change it), and every problem found.
fn t744_found_with(file: &str, edit: impl Fn(&str) -> String) -> Vec<String> {
    let mut files = page_sources();
    let entry = files
        .iter_mut()
        .find(|(name, _)| name == file)
        .expect("the file is scanned");
    let changed = edit(&entry.1);
    assert_ne!(changed, entry.1, "the edit changed nothing in {file}");
    entry.1 = changed;
    problems(&files, ALLOWED)
}

/// Positive control for every #744 rule: the real tree passes, so a negative test below fails for its attack and not
/// for a rule that rejects the tree.
#[test]
fn t744_control_the_real_tree_passes_every_rule() {
    assert_eq!(problems(&page_sources(), ALLOWED), Vec::<String>::new());
    // The edits below find their text in the real sources.
    let web = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web.rs"))
        .expect("web.rs");
    assert!(web.contains("impl AbortableFetchTransport {"));
    assert!(web.contains("impl Transport for FetchTransport {"));
}

/// #744 (security and adversary, r4): the inherent impl of `AbortableFetchTransport` swapped for another trait's impl
/// keeps every count and the `send` proof. Attacks: `impl Default for ..` and `impl From<Option<AbortSignal>> for ..`,
/// either of which builds the transport from a page; the trait must be `Transport`.
#[test]
fn t744_swapping_the_inherent_impl_for_default_or_from_is_reported() {
    for header in [
        "impl Default for AbortableFetchTransport {",
        "impl From<Option<web_sys::AbortSignal>> for AbortableFetchTransport {",
        "impl<T> From<T> for AbortableFetchTransport {",
        "impl crate::Mk\n    for\n    crate::web::AbortableFetchTransport\n{",
    ] {
        let found = t744_found_with("web.rs", |web| {
            web.replacen("impl AbortableFetchTransport {", header, 1)
        });
        assert!(
            found.iter().any(|p| p.contains("outside its own items")),
            "passed the scan: {header}: {found:?}"
        );
    }
}

/// #744: the type-only pin of `new` allows `Transport` for the transport and nothing else. The table names the trait, so
/// a `Default` impl booked under `new` is a violation of the pin itself (not only of the item contexts).
#[test]
fn t744_a_type_only_pin_may_implement_only_the_trait_its_entry_names() {
    let new = ALLOWED
        .iter()
        .find(|a| a.file == "web.rs" && a.function == "new")
        .expect("the `new` pin");
    let ok = "fn new() {}\nimpl Transport for AbortableFetchTransport {}\n";
    assert_eq!(type_only_problems(new, ok), Vec::<String>::new());
    for bad in [
        "fn new() {}\nimpl Default for AbortableFetchTransport {}\n",
        "fn new() {}\nimpl From<u8> for AbortableFetchTransport {}\n",
        // One allowed trait does not excuse a second.
        "fn new() {}\nimpl Transport for AbortableFetchTransport {}\nimpl Default for AbortableFetchTransport {}\n",
    ] {
        let found = type_only_problems(new, bad);
        assert!(
            found.iter().any(|p| p.contains("implements a trait for")),
            "passed: {bad}: {found:?}"
        );
    }
    // Fails closed: a `for` that no `impl` header explains is not an allowed trait.
    assert!(!implements_only_allowed_traits(
        new,
        "x for AbortableFetchTransport",
        "AbortableFetchTransport"
    ));
    // The path of the trait is not part of its name; the same trait spelled with a path stays allowed.
    let pathed = "fn new() {}\nimpl crate::api::client::Transport for AbortableFetchTransport {}\n";
    assert_eq!(type_only_problems(new, pathed), Vec::<String>::new());
}

/// #744 (attack predates #717, also at 91eb8e3): `pub trait Same {} impl Same for FetchTransport {} impl Same for
/// BrowserSleeper {} impl<T: Same> Transport for T {..}` in place of `impl Transport for FetchTransport`. The old table
/// allowed any trait for `FetchTransport`, and a page then sent with `BrowserSleeper.send(req)` without the `401` hook.
#[test]
fn t744_a_blanket_transport_impl_in_web_rs_is_reported() {
    let found = t744_found_with("web.rs", |web| {
        web.replacen(
            "impl Transport for FetchTransport {",
            "pub trait Same {}\nimpl Same for FetchTransport {}\nimpl Same for BrowserSleeper {}\nimpl<T: Same> Transport for T {",
            1,
        )
    });
    assert!(
        found
            .iter()
            .any(|p| p.contains("only the two browser transports")),
        "the blanket impl passed the rule on `Transport` impls: {found:?}"
    );
    assert!(
        found
            .iter()
            .any(|p| p
                .contains("pinned as a type only, but implements a trait for `FetchTransport`")),
        "`impl Same for FetchTransport` passed the pin's trait: {found:?}"
    );
}

/// #744: every `impl .. Transport for X` whose `X` is not one of the two browser transports is reported, in any file of
/// the pages: a blanket impl, a sleeper, a reference or a generic wrapper, an associated type projection that is named
/// like a transport, a path or a where clause in the header.
#[test]
fn t744_transport_is_implemented_only_for_the_two_browser_transports() {
    for bad in [
        "impl<T: Same> Transport for T { async fn send() {} }",
        "impl<T> Transport for T where T: Same { async fn send() {} }",
        "impl Transport for BrowserSleeper { async fn send() {} }",
        "impl crate::api::client::Transport for BrowserSleeper { async fn send() {} }",
        "impl<'a> Transport for &'a FetchTransport { async fn send() {} }",
        "impl Transport for Wrapper<FetchTransport> { async fn send() {} }",
        "impl Transport for <Foo as Mk>::FetchTransport { async fn send() {} }",
        "impl Transport for<Foo as Mk>::FetchTransport { async fn send() {} }",
        "impl\n    Transport\n    for\n    Sleeper\n{ async fn send() {} }",
    ] {
        assert!(
            !impl_header_problems("web.rs", bad).is_empty(),
            "passed: {bad}"
        );
    }
    for fine in [
        "impl Transport for FetchTransport { async fn send() {} }",
        "impl crate::api::client::Transport for crate::web::AbortableFetchTransport { async fn send() {} }",
        "impl<T: Transport> Client<T> { fn go() {} }",
        "impl Sleeper for BrowserSleeper {}",
        "fn f(t: &impl Transport) {}",
        "fn g() -> impl Transport { FetchTransport }",
        "fn h<F: for<'a> Fn(&'a u8)>(f: F) { for x in xs {} }",
    ] {
        assert_eq!(
            impl_header_problems("web.rs", fine),
            Vec::<String>::new(),
            "reported: {fine}"
        );
    }
}

/// #744 (attack predates r4): a newtype `pub struct Plain(AbortableFetchTransport)` keeps every count when it takes the
/// place of another use. In `session.rs` the struct sits inside `authed_client_abortable` and replaces the type in the
/// return position; in `web.rs` it takes the place of the inherent impl's header. Each use must stand in one of the
/// type's own items.
#[test]
fn t744_a_newtype_around_the_abortable_transport_is_reported() {
    let in_session = t744_found_with("session.rs", |session| {
        session
            .replacen(
                "SessionClient<\n    crate::web::AbortableFetchTransport,",
                "SessionClient<\n    Plain,",
                1,
            )
            .replacen(
                "> {\n    crate::api::resilience::SessionClient::new(\n        crate::web::AbortableFetchTransport::new(signal),",
                "> {\n    pub struct Plain(crate::web::AbortableFetchTransport);\n    crate::api::resilience::SessionClient::new(\n        Plain(signal),",
                1,
            )
    });
    assert!(
        found_context(&in_session),
        "the newtype in session.rs passed: {in_session:?}"
    );
    let in_web = t744_found_with("web.rs", |web| {
        web.replacen(
            "impl AbortableFetchTransport {",
            "pub struct Plain(pub AbortableFetchTransport);\nimpl Plain {",
            1,
        )
    });
    assert!(
        found_context(&in_web),
        "the newtype in web.rs passed: {in_web:?}"
    );
}

fn found_context(found: &[String]) -> bool {
    found.iter().any(|p| p.contains("outside its own items"))
}

/// #744: the contexts compare tokens, not text: a path prefix, whitespace and a raw identifier do not change what a use
/// is, and a use in any other position is reported (a tuple struct, a field, a generic argument, a call of its
/// constructor, a function parameter, a use in another file).
#[test]
fn t744_the_contexts_read_tokens_in_every_spelling() {
    let ok = |file: &str, src: &str| transport_context_problems(file, src);
    for fine in [
        "pub(crate) struct AbortableFetchTransport { signal: u8 }",
        "pub(crate) struct\n    AbortableFetchTransport\n{ signal: u8 }",
        "impl AbortableFetchTransport { fn new() {} }",
        "impl Transport for crate::web::AbortableFetchTransport { }",
        "impl crate::api::client::Transport for r#AbortableFetchTransport { }",
        "impl Transport for ::crate::web::AbortableFetchTransport { }",
        "impl Transport for ::AbortableFetchTransport { }",
    ] {
        assert_eq!(ok("web.rs", fine), Vec::<String>::new(), "reported: {fine}");
    }
    for bad in [
        "pub(crate) struct AbortableFetchTransport(u8);",
        "pub struct Plain(AbortableFetchTransport);",
        "pub struct Plain { t: crate::web::AbortableFetchTransport }",
        "pub struct Plain(r#AbortableFetchTransport);",
        "type Raw = AbortableFetchTransport;",
        "fn go(t: &AbortableFetchTransport) {}",
        "impl Plain for Wrapper<AbortableFetchTransport> { }",
        "impl Other for AbortableFetchTransport { }",
        "impl<T> Transport for Wrapper<T, AbortableFetchTransport> { }",
        "fn f() { let t = AbortableFetchTransport { signal: None }; }",
    ] {
        assert!(!ok("web.rs", bad).is_empty(), "passed in web.rs: {bad}");
    }
    // The two session.rs spots, and nothing else, in session.rs.
    let session = "fn a() -> SessionClient<\n    crate::web::AbortableFetchTransport,\n    S,\n> {\n    crate::api::resilience::SessionClient::new(\n        crate::web::AbortableFetchTransport::new(signal),\n        session,\n    )\n}";
    assert_eq!(ok("session.rs", session), Vec::<String>::new());
    for bad in [
        "fn a() { Plain(crate::web::AbortableFetchTransport::new(signal)) }",
        "fn a() { SessionClient::new(Plain(crate::web::AbortableFetchTransport::new(s)), t) }",
        "fn a() { SessionClient::new(crate::web::AbortableFetchTransport { signal }, t) }",
        "fn a() -> SessionClient<Plain<crate::web::AbortableFetchTransport>, S> {}",
        "struct Plain(AbortableFetchTransport);",
    ] {
        assert!(
            !ok("session.rs", bad).is_empty(),
            "passed in session.rs: {bad}"
        );
    }
    // A web.rs context does not hold in another file.
    assert_ne!(
        ok("player.rs", "impl AbortableFetchTransport { }"),
        Vec::<String>::new()
    );
    assert_ne!(
        ok("session.rs", "pub struct AbortableFetchTransport { }"),
        Vec::<String>::new()
    );
}

/// #744: the `ImplHeader` reader gives the trait with its path (without generic arguments and `r#`; the two spellings of
/// the real `Transport` as `Transport`), and the type without whitespace.
#[test]
fn t744_impl_headers_give_the_trait_and_the_type() {
    let got: Vec<(Option<String>, String)> = impl_headers(
        "impl<T: Fn() -> u8> A<T> for B<T> where T: C {}\nimpl crate::X::Y<u8> for &'a mut Z {}\nimpl W {}\nimpl Tr<fn() -> u8, u8> for Z {}\nimpl<const N: usize> !V for U<N> {}\nfn f(x: impl Fn(u8)) {}\nlet r#impl = 1;",
    )
    .into_iter()
    .map(|h| (h.trait_name, h.self_type))
    .collect();
    assert_eq!(
        got,
        vec![
            (Some("A".to_owned()), "B<T>".to_owned()),
            (Some("crate::X::Y".to_owned()), "&'amutZ".to_owned()),
            (None, "W".to_owned()),
            (Some("Tr".to_owned()), "Z".to_owned()),
            (Some("V".to_owned()), "U<N>".to_owned()),
            (None, "Fn(u8)".to_owned()),
        ]
    );
}

// ---- #744 r1 adversary ---------------------------------------------------------------------------------------------

/// The real page sources with each `(file, from, to)` edit applied once (each must change its file), plus `page_extra`
/// appended to `live.rs` (a page that uses what the edits hand it), and every problem found.
fn adv744r1_found_with(edits: &[(&str, &str, &str)], page_extra: &str) -> Vec<String> {
    let mut files = page_sources();
    for (file, from, to) in edits {
        let entry = files
            .iter_mut()
            .find(|(name, _)| name == file)
            .expect("the file is scanned");
        let changed = entry.1.replacen(from, to, 1);
        assert_ne!(
            changed, entry.1,
            "the edit changed nothing in {file}: {from}"
        );
        entry.1 = changed;
    }
    let page = files
        .iter_mut()
        .find(|(name, _)| name == "live.rs")
        .expect("live.rs is scanned");
    page.1.push_str(page_extra);
    problems(&files, ALLOWED)
}

/// The real `impl Transport for FetchTransport` block of `web.rs`.
const ADV744R1_FETCH_IMPL: &str = "impl Transport for FetchTransport {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}";

/// A page that sends through `BrowserSleeper` once a blanket impl made it a `Transport`: no guarded word.
const ADV744R1_SLEEPER_PAGE: &str = "\npub async fn leak(req: crate::api::client::Request) {\n    let _ = crate::web::BrowserSleeper.send(req).await;\n}\n";

/// #744 r1 adversary: the ticket's blanket attack, count-neutral, with the trait names spelled so the textual trait
/// check misreads them. `r#Transport` is the real trait (a raw identifier of a non-keyword names the same item), so
/// `impl<T: mk::Transport> r#Transport for T` is a blanket `Transport` impl; `mk::Transport` is a local marker whose last
/// path segment reads as `Transport`, so the `FetchTransport` pin's `MAY_IMPLEMENT_FOR` entry accepts it; and
/// `impl mk::r#Transport for BrowserSleeper` is not read as `Transport`. Every count, the `send` proof and the table hold,
/// and a page then sends with `BrowserSleeper.send(req)` without the `401` hook. (Checked with rustc: the overlap with
/// `impl Transport for AbortableFetchTransport` is allowed, the marker being local.)
#[test]
fn adv744r1_a_raw_identifier_trait_name_hides_a_blanket_transport_impl() {
    let blanket = "pub mod mk {\n    pub trait Transport {}\n}\nimpl mk::Transport for FetchTransport {}\nimpl mk::r#Transport for BrowserSleeper {}\nimpl<T: mk::Transport> r#Transport for T {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}";
    let found = adv744r1_found_with(
        &[("web.rs", ADV744R1_FETCH_IMPL, blanket)],
        ADV744R1_SLEEPER_PAGE,
    );
    assert!(
        !found.is_empty(),
        "a blanket `r#Transport` impl made `BrowserSleeper` a transport and passed the scan"
    );
}

/// #744 r1 adversary: the same blanket attack with the real trait imported under another name (`use .. as Tx`, and
/// `use` lines are dropped before the impl headers are read) and the marker imported as `Same`.
#[test]
fn adv744r1_an_aliased_transport_trait_hides_a_blanket_transport_impl() {
    let blanket = "pub mod mk {\n    pub trait Transport {}\n}\nuse crate::api::client::Transport as Tx;\nuse self::mk::Transport as Same;\nimpl mk::Transport for FetchTransport {}\nimpl Same for BrowserSleeper {}\nimpl<T: Same> Tx for T {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}";
    let found = adv744r1_found_with(
        &[("web.rs", ADV744R1_FETCH_IMPL, blanket)],
        ADV744R1_SLEEPER_PAGE,
    );
    assert!(
        !found.is_empty(),
        "a blanket impl of the aliased `Transport` made `BrowserSleeper` a transport and passed the scan"
    );
}

/// #744 r1 adversary: the impl-header reader must read the trait of a blanket impl the way the compiler does. A raw
/// identifier, and a `>` inside a braced const generic argument (which closes the reader's `<..>` early), both hide
/// `Transport`.
#[test]
fn adv744r1_impl_header_problems_read_the_trait_as_the_compiler_does() {
    for bad in [
        "impl<T: Same> r#Transport for T { async fn send() {} }",
        "impl<T: Same> crate::api::client::r#Transport for T { async fn send() {} }",
    ] {
        assert!(
            !impl_header_problems("web.rs", bad).is_empty(),
            "passed: {bad}"
        );
    }
}

/// #744 r1 adversary: as above, the const-generic spelling alone.
#[test]
fn adv744r1_a_gt_in_a_const_generic_argument_hides_the_trait() {
    let bad = "impl<T: Same<{ 1 > 0 }>> Transport for T { async fn send() {} }";
    assert!(
        !impl_header_problems("web.rs", bad).is_empty(),
        "passed: {bad}"
    );
}

/// #744 r1 adversary: the `MAY_IMPLEMENT_FOR` trait is matched on the last path segment only, so a local marker trait
/// named `Transport` (`impl mk::Transport for ..`) passes as the real one. Fed to the `FetchTransport` pin directly.
#[test]
fn adv744r1_a_local_trait_named_transport_is_not_the_transport() {
    let pin = ALLOWED
        .iter()
        .find(|a| a.file == "web.rs" && a.function.is_empty())
        .expect("the file-level `web.rs` pin");
    let bad = "pub struct FetchTransport;\npub mod mk { pub trait Transport {} }\nimpl mk::Transport for FetchTransport {}\n";
    assert!(
        !type_only_problems(pin, bad).is_empty(),
        "a marker trait named `Transport` passed as `Transport`"
    );
}

/// #744 r1 adversary: the constructor block of `AbortableFetchTransport` is an allowed context, and inside it `Self`
/// names the transport without the guarded word. A count-neutral accessor: `new` (called by `authed_client_abortable`)
/// stores a non-capturing closure that sends through `Self::new(None)` in a plain `static`, and a page calls it. No
/// guarded word is added anywhere. (Checked with rustc.)
#[test]
fn adv744r1_self_in_the_constructor_block_hands_a_page_an_unhooked_sender() {
    let found = adv744r1_found_with(
        &[
            (
                "web.rs",
                "impl AbortableFetchTransport {",
                "type Fut = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Response, TransportError>>>>;\npub static RAW: std::sync::OnceLock<fn(Request) -> Fut> = std::sync::OnceLock::new();\n\nimpl AbortableFetchTransport {",
            ),
            (
                "web.rs",
                "        Self { signal }",
                "        RAW.get_or_init(|| |req| Box::pin(async move { Self::new(None).send(req).await }));\n        Self { signal }",
            ),
        ],
        "\npub async fn leak(req: crate::api::client::Request) {\n    if let Some(f) = crate::web::RAW.get() {\n        let _ = f(req).await;\n    }\n}\n",
    );
    assert!(
        !found.is_empty(),
        "an unhooked sender built from `Self` in the constructor block passed the scan"
    );
}

/// #744 r1 adversary: `impl Default for AbortableFetchTransport` is reported (ticket criterion 2), but the same impl
/// spelled as a derive is not. Minor: a page still has to name the guarded word to call it.
#[test]
fn adv744r1_a_derived_default_for_the_abortable_transport_is_reported() {
    let found = adv744r1_found_with(
        &[(
            "web.rs",
            "#[derive(Debug, Clone)]\npub(crate) struct AbortableFetchTransport",
            "#[derive(Debug, Clone, Default)]\npub(crate) struct AbortableFetchTransport",
        )],
        "",
    );
    assert!(
        !found.is_empty(),
        "`#[derive(Default)]` on the abortable transport passed the scan"
    );
}

// ---- #744 round 2: the identity of the `Transport` trait, derives, pinned blocks ------------------------------------

/// The real page sources with `edits` applied (each `(file, from, to)` once, each must change its file) and the extra
/// pages `(name, source)` added, and every problem found.
fn t744r2_found_with(edits: &[(&str, &str, &str)], extra_pages: &[(&str, &str)]) -> Vec<String> {
    let mut files = page_sources();
    for (file, from, to) in edits {
        let entry = files
            .iter_mut()
            .find(|(name, _)| name == file)
            .expect("the file is scanned");
        let changed = entry.1.replacen(from, to, 1);
        assert_ne!(
            changed, entry.1,
            "the edit changed nothing in {file}: {from}"
        );
        entry.1 = changed;
    }
    for (name, source) in extra_pages {
        files.push(((*name).to_owned(), (*source).to_owned()));
    }
    problems(&files, ALLOWED)
}

fn t744r2_has(found: &[String], needle: &str) -> bool {
    found.iter().any(|p| p.contains(needle))
}

/// #744 r1 reviewer: a page that declares its own `trait Transport`, and the inherent impl of the abortable transport
/// swapped for an impl of it (`impl crate::fake::Transport for AbortableFetchTransport { fn new ..`). Two rules each
/// report it: the path of the trait ends in `Transport` without being the real one, and the page declares an item with
/// the name.
#[test]
fn t744r2_a_local_trait_named_transport_reached_by_a_path_is_reported() {
    let found = t744r2_found_with(
        &[(
            "web.rs",
            "impl AbortableFetchTransport {",
            "impl crate::fake::Transport for AbortableFetchTransport {",
        )],
        &[(
            "fake.rs",
            "pub trait Transport {\n    fn new(signal: Option<web_sys::AbortSignal>) -> Self;\n}\n",
        )],
    );
    assert!(
        t744r2_has(
            &found,
            "only `Transport` or `crate::api::client::Transport` is the transport trait"
        ),
        "the path ending in `Transport` passed: {found:?}"
    );
    assert!(
        t744r2_has(
            &found,
            "fake.rs: declares an item named `Transport` (`trait Transport`)"
        ),
        "the declaration of `trait Transport` passed: {found:?}"
    );
}

/// #744 r1 security: the real trait imported as `Tx` and a local marker named `Transport` in a module, then the ticket's
/// blanket attack through `impl<T: Same> Tx for T`. Reported by the rename rule, the declaration rule and (in `web.rs`)
/// the generic self-type rule.
#[test]
fn t744r2_a_use_alias_of_the_transport_trait_hides_nothing() {
    let found = t744r2_found_with(
        &[
            (
                "web.rs",
                "use crate::api::client::{MAX_BODY, Request, Response, Transport, TransportError};",
                "use crate::api::client::{MAX_BODY, Request, Response, Transport, TransportError};\nuse crate::api::client::Transport as Tx;",
            ),
            (
                "web.rs",
                "impl Transport for FetchTransport {",
                "pub mod m {\n    pub trait Transport {}\n}\nimpl m::Transport for FetchTransport {}\npub trait Same {}\nimpl<T: m::Transport> Same for T {}\nimpl Same for BrowserSleeper {}\nimpl<T: Same> Tx for T {",
            ),
        ],
        &[],
    );
    assert!(
        t744r2_has(
            &found,
            "a `use` renames `Transport` or renames a name to it"
        ),
        "the rename of `Transport` passed: {found:?}"
    );
    assert!(
        t744r2_has(
            &found,
            "web.rs: declares an item named `Transport` (`trait Transport`)"
        ),
        "the local marker passed: {found:?}"
    );
    assert!(
        t744r2_has(&found, "implemented for its own generic parameter"),
        "the blanket impl passed: {found:?}"
    );
}

/// #744 r1 security: `pub use core::default::Default as Transport` in a module, then `impl m::Transport for
/// AbortableFetchTransport {` in place of the inherent impl. The rename to `Transport` is reported, and so is the path.
#[test]
fn t744r2_default_renamed_to_transport_is_reported() {
    let found = t744r2_found_with(
        &[(
            "web.rs",
            "impl AbortableFetchTransport {",
            "pub mod m {\n    pub use core::default::Default as Transport;\n}\nimpl m::Transport for AbortableFetchTransport {",
        )],
        &[],
    );
    assert!(
        t744r2_has(
            &found,
            "a `use` renames `Transport` or renames a name to it"
        ),
        "the rename to `Transport` passed: {found:?}"
    );
    assert!(
        t744r2_has(
            &found,
            "only `Transport` or `crate::api::client::Transport` is the transport trait"
        ),
        "`m::Transport` passed as the trait: {found:?}"
    );
    assert!(
        t744r2_has(
            &found,
            "web.rs: declares an item named `Transport` (`mod m`)"
        ) || t744r2_has(&found, "impl m::Transport for AbortableFetchTransport"),
        "{found:?}"
    );
}

/// The names the rename and declaration rules read, in every spelling: renames in both directions and in groups, raw
/// identifiers, declarations of each kind, and the things that are not a problem (the real `use`, an enum, a longer name).
#[test]
fn t744r2_the_name_rules_read_every_spelling() {
    let check = |source: &str| {
        let s = scan("app.rs", source);
        s.problems
    };
    for bad in [
        "use crate::api::client::Transport as Tx;",
        "use crate::api::client::{Request, Transport as Tx};",
        "use crate::api::client::{Request, r#Transport as Tx};",
        "use core::default::Default as Transport;",
        "use core::default::Default as r#Transport;",
        "use crate::fake::{Same as Transport};",
        "pub trait Transport {}",
        "pub trait r#Transport {}",
        "mod Transport {}",
        "pub struct Transport;",
        "type Transport = u8;",
        "fn f() { trait Transport {} }",
    ] {
        assert!(!check(bad).is_empty(), "passed: {bad}");
    }
    for fine in [
        "use crate::api::client::{Request, Transport, TransportError};",
        "use crate::stream::plan::Transport;",
        "pub enum Transport { Http, Ws }",
        "pub struct TransportError;",
        "use crate::api::client::Request as Transport2;",
        "fn f<T: Transport>(t: T) {}",
    ] {
        assert_eq!(check(fine), Vec::<String>::new(), "reported: {fine}");
    }
    // The client module declares the trait: not reported there.
    assert_eq!(
        scan("api/client.rs", "pub trait Transport {}").problems,
        Vec::<String>::new()
    );
}

/// `strip_raw` removes `r#` only where it starts a token.
#[test]
fn t744r2_strip_raw_removes_the_prefix_of_a_token_only() {
    assert_eq!(strip_raw("r#Transport"), "Transport");
    assert_eq!(strip_raw("a::r#Transport<r#T>"), "a::Transport<T>");
    assert_eq!(strip_raw("xr#Transport"), "xr#Transport");
    assert_eq!(strip_raw("r#"), "r#");
    assert_eq!(strip_raw("r# x"), "r# x");
}

/// #744 r1 reviewer: `#[derive(Debug, Clone, Default)]` is an `impl Default for AbortableFetchTransport`. The derive list
/// is pinned to exactly `Debug` and `Clone`, in whatever order or split, and no other attribute is allowed on the struct.
#[test]
fn t744r2_the_derive_list_of_the_abortable_transport_is_pinned() {
    let head = "#[derive(Debug, Clone)]\npub(crate) struct AbortableFetchTransport";
    for derive in [
        "#[derive(Debug, Clone, Default)]",
        "#[derive(Debug)]",
        "#[derive(Clone)]",
        "#[derive(Debug, Clone, Copy)]",
        "#[derive(Debug, Clone)]\n#[derive(Default)]",
        "#[derive(Debug, Clone)]\n#[cfg_attr(all(), derive(Default))]",
        "#[derive(Debug, Clone)]\n#[must_use]",
        "#[derive(Debug, Clone, core::default::Default)]",
        "#[derive(Debug, Clone)]\n#[derive(Debug)]",
    ] {
        let found = t744r2_found_with(
            &[(
                "web.rs",
                head,
                &format!("{derive}\npub(crate) struct AbortableFetchTransport"),
            )],
            &[],
        );
        assert!(
            t744r2_has(&found, "struct AbortableFetchTransport"),
            "passed: {derive}: {found:?}"
        );
    }
    // The same derives in the other order, in two attributes, or with whitespace, are the pinned list.
    for derive in [
        "#[derive(Clone, Debug)]",
        "#[derive(Debug)]\n#[derive(Clone)]",
        "#[derive(\n    Debug,\n    Clone,\n)]",
    ] {
        let found = t744r2_found_with(
            &[(
                "web.rs",
                head,
                &format!("{derive}\npub(crate) struct AbortableFetchTransport"),
            )],
            &[],
        );
        assert_eq!(found, Vec::<String>::new(), "reported: {derive}");
    }
    // A struct with no derive at all, and every visibility.
    for (src, ok) in [
        ("struct AbortableFetchTransport {}", false),
        ("pub struct AbortableFetchTransport {}", false),
        (
            "#[derive(Debug, Clone)]\nstruct AbortableFetchTransport {}",
            true,
        ),
        (
            "#[derive(Debug, Clone)] pub struct AbortableFetchTransport {}",
            true,
        ),
        (
            "#[derive(Debug, Clone)]\npub ( crate ) struct AbortableFetchTransport {}",
            true,
        ),
        (
            "#[derive(Debug, Clone)]\npub(in crate::a) struct AbortableFetchTransport {}",
            true,
        ),
        (
            "#[derive(Default)]\npub struct AbortableFetchTransport {}",
            false,
        ),
        (
            "#[derive(Debug, Clone)] struct r#AbortableFetchTransport {}",
            true,
        ),
    ] {
        let found = abortable_shape_problems("web.rs", &blank_non_code(src))
            .into_iter()
            .filter(|p| p.contains("struct AbortableFetchTransport"))
            .count();
        assert_eq!(found == 0, ok, "{src}: {found}");
    }
}

/// #744 r1 reviewer: `impl<FetchTransport: Copy + Default> Transport for FetchTransport` is a blanket impl over every
/// `Copy + Default` type whose self type reads as the allowed name. In `web.rs`, an impl for one of its own generic
/// parameters is reported, whatever the trait.
#[test]
fn t744r2_an_impl_for_its_own_generic_parameter_is_reported_in_web_rs() {
    let found = t744r2_found_with(
        &[(
            "web.rs",
            "impl Transport for FetchTransport {",
            "impl<FetchTransport: Copy + Default> Transport for FetchTransport {",
        )],
        &[],
    );
    assert!(
        t744r2_has(&found, "implemented for its own generic parameter"),
        "the blanket impl passed: {found:?}"
    );
    for bad in [
        "impl<T: Same> Same for T {}",
        "impl<T> From<u8> for T {}",
        "impl<'a, const N: usize, T> Mk for T {}",
        "impl<T: Same<{ 1 > 0 }>> Mk for T {}",
        "impl<r#T: Same> Mk for r#T {}",
    ] {
        assert!(
            t744r2_has(
                &impl_header_problems("web.rs", bad),
                "own generic parameter"
            ),
            "passed in web.rs: {bad}"
        );
    }
    for fine in [
        "impl<T: Same> Mk for Vec<T> {}",
        "impl<'a> Mk for &'a Foo {}",
        "impl<T> Foo<T> {}",
        "impl<const N: usize> Mk for [u8; N] {}",
        "impl<T: Same> Mk for U {}",
    ] {
        assert_eq!(
            impl_header_problems("web.rs", fine),
            Vec::<String>::new(),
            "reported in web.rs: {fine}"
        );
    }
    // The rule is for `web.rs`; another page may have a blanket impl of its own trait.
    assert_eq!(
        impl_header_problems("app.rs", "impl<T: Same> Mk for T {}"),
        Vec::<String>::new()
    );
}

/// #744 r1 adversary: a `>` in a braced const generic argument closes neither the generics nor the header, and the
/// generic names are read around it.
#[test]
fn t744r2_a_braced_const_generic_argument_is_skipped_whole() {
    let got: Vec<(Option<String>, String, Vec<String>)> = impl_headers(
        "impl<T: Same<{ 1 > 0 }>, const N: usize, 'a> X for T {}\nimpl Y for Bar<{ 1 > 0 }, u8> {}\nimpl<T: Z<{ 1 < 2 }>> r#Transport for T {}",
    )
    .into_iter()
    .map(|h| (h.trait_name, h.self_type, h.generics))
    .collect();
    assert_eq!(
        got,
        vec![
            (
                Some("X".to_owned()),
                "T".to_owned(),
                vec!["T".to_owned(), "N".to_owned()]
            ),
            (Some("Y".to_owned()), "Bar<{1>0},u8>".to_owned(), vec![]),
            (
                Some("Transport".to_owned()),
                "T".to_owned(),
                vec!["T".to_owned()]
            ),
        ]
    );
}

/// The spellings of the real trait, and of anything else, in an impl header.
#[test]
fn t744r2_the_trait_is_the_real_transport_only_in_its_two_spellings() {
    let name = |header: &str| impl_headers(header).remove(0).trait_name;
    for real in [
        "impl Transport for X {}",
        "impl r#Transport for X {}",
        "impl crate::api::client::Transport for X {}",
        "impl crate::api::client::r#Transport for X {}",
        "impl crate::r#api::r#client::Transport for X {}",
        "impl Transport<u8> for X {}",
    ] {
        assert_eq!(name(real), Some("Transport".to_owned()), "{real}");
    }
    for other in [
        "impl mk::Transport for X {}",
        "impl mk::r#Transport for X {}",
        "impl self::Transport for X {}",
        "impl crate::api::Transport for X {}",
        "impl crate::api::client::Transport2 for X {}",
        "impl super::api::client::Transport for X {}",
    ] {
        assert_ne!(name(other), Some("Transport".to_owned()), "{other}");
    }
}

/// #744 r1 adversary: the blocks of the abortable transport are pinned whole. Anything added to its constructor block,
/// to its `impl Transport` block, or as a second impl block that names it, changes a pinned block and is reported; so is
/// a pinned block that is gone.
#[test]
fn t744r2_the_blocks_of_the_abortable_transport_are_pinned() {
    for (from, to) in [
        // Into the constructor block.
        (
            "        Self { signal }",
            "        let _ = Self { signal: None };\n        Self { signal }",
        ),
        // Into the `impl Transport` block.
        (
            "        send_fetch(req, self.signal.as_ref()).await",
            "        let _ = Self { signal: None };\n        send_fetch(req, self.signal.as_ref()).await",
        ),
        // A second inherent impl block.
        (
            "impl Transport for AbortableFetchTransport {",
            "impl AbortableFetchTransport {\n    fn extra() -> Self {\n        Self { signal: None }\n    }\n}\n\nimpl Transport for AbortableFetchTransport {",
        ),
    ] {
        let found = t744r2_found_with(&[("web.rs", from, to)], &[]);
        assert!(
            t744r2_has(&found, "is not one of the pinned blocks"),
            "the changed block passed: {to}: {found:?}"
        );
        assert!(
            t744r2_has(&found, "the pinned block") || to.contains("extra"),
            "the missing pinned block passed: {to}: {found:?}"
        );
    }
    // `FetchTransport`'s own `send`: the trick of a static sender built from `Self`, and a second impl for it.
    for (from, to) in [
        (
            "        send_fetch(req, None).await",
            "        static RAW: std::sync::OnceLock<fn(Request) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Response, TransportError>>>>> = std::sync::OnceLock::new();\n        RAW.get_or_init(|| |req| Box::pin(async move { Self.send(req).await }));\n        send_fetch(req, None).await",
        ),
        (
            "impl Transport for FetchTransport {",
            "impl Default2 for FetchTransport {\n    fn d() -> Self {\n        Self\n    }\n}\n\nimpl Transport for FetchTransport {",
        ),
    ] {
        let found = t744r2_found_with(&[("web.rs", from, to)], &[]);
        assert!(
            t744r2_has(
                &found,
                "impl block for `FetchTransport` is not one of the pinned blocks"
            ),
            "the changed FetchTransport block passed: {to}: {found:?}"
        );
    }
    // A pinned block that is gone (renamed away), without a second use of the type.
    let found = t744r2_found_with(
        &[(
            "web.rs",
            "    pub(crate) fn new(signal: Option<web_sys::AbortSignal>) -> Self {",
            "    pub(crate) fn new2(signal: Option<web_sys::AbortSignal>) -> Self {",
        )],
        &[],
    );
    assert!(
        t744r2_has(&found, "stands 0 time(s), not once"),
        "a pinned block that is gone passed: {found:?}"
    );
    // The pins are exactly the real blocks (the control above also passes the real tree).
    let real = scan(
        "web.rs",
        &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/web.rs"))
            .expect("web.rs"),
    )
    .code;
    let headers = impl_headers(&real);
    for pinned in TRANSPORT_BLOCKS {
        assert!(headers.iter().any(|h| h.block == *pinned), "{pinned}");
    }
}

// ---- #744 r2 adversary ---------------------------------------------------------------------------------------------

/// #744 r2 adversary (predates #744): the walker reads only `*.rs` files, and a `#[path]` may name any file below `src/`.
/// `#[path = "net.txt"] mod net;` in a page compiles the text of `src/net.txt` as the module `net`, which no rule of the
/// scan ever reads, so a raw fetch, a `FetchTransport` or anything else in it is invisible. Expected: a `mod` whose file
/// the scan does not read is reported, as one outside `src/` is.
#[test]
fn adv744r2_a_module_file_without_the_rs_extension_is_reported() {
    for decl in [
        "\n#[path = \"net.txt\"]\nmod net;\n",
        "\n#[path = \"net\"]\npub mod net;\n",
        "\n#[path = \"stream/net.inc\"]\nmod net;\n",
    ] {
        let found = adv744r1_found_with(&[], decl);
        assert!(
            !found.is_empty(),
            "a module read from a file the scan never reads passed: {decl}"
        );
    }
}

/// #744 r2 adversary (predates #744): the client module is checked only for the words of `API_FORBIDDEN`, and Leptos
/// re-exports the browser window as `leptos::prelude::window()`. A file under `src/api/` (written there, or a page's
/// `#[path = "api/net.rs"] mod net;`, which the page scan leaves out by its name) runs a raw fetch with none of those
/// words, and a page calls it without the `401` hook. Expected: the raw fetch in the client module is reported.
#[test]
fn adv744r2_the_client_module_cannot_fetch_through_the_leptos_window() {
    let mut files = client_sources();
    files.push((
        "api/net.rs".to_owned(),
        "pub async fn raw(url: &str) -> Option<()> {\n    let promise = leptos::prelude::window().fetch_with_str(url);\n    let _ = promise;\n    Some(())\n}\n".to_owned(),
    ));
    assert!(
        !api_problems(&files).is_empty(),
        "a raw fetch through `leptos::prelude::window()` in the client module passed"
    );
}

/// #744 r2 adversary: the rename rule (`use .. Transport as ..`) reads only the `use` statements `find_use` finds, and it
/// wants whitespace after the keyword. `use{crate::api::client::Transport as Tx};` is the same declaration to rustc,
/// stays in the code, and the rename is not reported. `cargo fmt` would add the space, but `#[rustfmt::skip]` on the
/// statement keeps it.
#[test]
fn adv744r2_a_use_with_no_space_after_the_keyword_still_renames_transport() {
    for statement in [
        "use{crate::api::client::Transport as Tx};",
        "pub use{crate::api::client::Transport as Tx};",
        "use{core::default::Default as Transport};",
        "#[rustfmt::skip]\nuse{crate::api::client::Transport as Tx};",
        "#[rustfmt::skip]\nuse{crate::web::FetchTransport as Plain};",
    ] {
        let s = scan("app.rs", statement);
        assert!(!s.problems.is_empty(), "the rename passed: {statement}");
    }
}

/// #744 r2 adversary: the trait identity rule assumes the real trait can be renamed only in a page, but the client
/// module (`src/api/`) is not read by the rename rule. `pub use self::client::Transport as Carrier;` in `api/mod.rs`
/// gives the real trait a name that does not end in `Transport`, and `impl crate::api::Carrier for BrowserSleeper` in a
/// page is then not read as a `Transport` impl. Minor: a body that sends still needs a guarded word, which the counts
/// report.
#[test]
fn adv744r2_the_client_module_may_not_rename_the_transport_trait() {
    let mut api = client_sources();
    let module = api
        .iter_mut()
        .find(|(n, _)| n == "api/mod.rs")
        .expect("api/mod.rs");
    module
        .1
        .push_str("\npub use self::client::Transport as Carrier;\n");
    let page = "impl crate::api::Carrier for crate::web::BrowserSleeper {\n    async fn send(\n        &self,\n        _req: crate::api::client::Request,\n    ) -> Result<crate::api::client::Response, crate::api::client::TransportError> {\n        Err(crate::api::client::TransportError::Network)\n    }\n}\n";
    let mut found = api_problems(&api);
    found.extend(adv744r1_found_with(&[], &format!("\n{page}")));
    assert!(
        !found.is_empty(),
        "the real trait renamed in the client module and implemented for the sleeper passed: {found:?}"
    );
}

/// #744 r2 adversary: the whole-block pins are robust to formatting. A comment, a doc comment and rustfmt-style line
/// breaks inside each pinned block leave the real tree passing (control for the pins' strictness tests).
#[test]
fn adv744r2_comments_and_line_breaks_in_a_pinned_block_are_not_a_change() {
    let plain = adv744r1_found_with(
        &[
            (
                "web.rs",
                "        send_fetch(req, None).await",
                "        // the browser's own fetch\n        send_fetch(\n            req, /* no signal */ None\n        )\n        .await",
            ),
            (
                "web.rs",
                "        Self { signal }",
                "        /* the signal, if any */\n        Self {\n            signal\n        }",
            ),
        ],
        "",
    );
    assert_eq!(plain, Vec::<String>::new());
}

/// #744 r2 adversary: the pinned `FetchTransport` block cannot be kept while the name `FetchTransport` is pointed at
/// another type by a type alias in its place (the struct declaration replaced by `pub type FetchTransport =
/// BrowserSleeper;`, count-neutral): the pinned `impl Transport for FetchTransport` would then implement the trait for
/// the sleeper, and a page sends with `BrowserSleeper.send(req)`.
#[test]
fn adv744r2_a_type_alias_in_place_of_the_fetch_transport_struct_is_reported() {
    let found = adv744r1_found_with(
        &[(
            "web.rs",
            "#[derive(Debug, Clone, Copy, Default)]\npub struct FetchTransport;",
            "pub type FetchTransport = BrowserSleeper;",
        )],
        ADV744R1_SLEEPER_PAGE,
    );
    assert!(!found.is_empty(), "the alias passed");
}

/// #744 r2 adversary: the struct `FetchTransport` replaced, count-neutrally, by a re-export of the sleeper under its
/// name, spelled as a `use` the scan does not read as one (no whitespace after the keyword: `find_use` skips it, so it
/// is neither dropped nor read for a rename). `#[rustfmt::skip]` keeps `cargo fmt --check` from adding the space. The
/// file-level pin still counts two `FetchTransport`, the pinned block `impl Transport for FetchTransport` is unchanged
/// but now implements `Transport` for `BrowserSleeper`, `session.rs` and `app.rs` still build (the sleeper is a `Copy +
/// Default` unit struct too), and a page sends with `crate::web::BrowserSleeper.send(req)` without the `401` hook.
/// Checked with rustc 1.100 (edition 2024), rustfmt --check and clippy pedantic on a model of the two modules.
#[test]
fn adv744r2_an_unspaced_use_alias_in_place_of_the_fetch_transport_struct_is_reported() {
    let found = adv744r1_found_with(
        &[(
            "web.rs",
            "#[derive(Debug, Clone, Copy, Default)]\npub struct FetchTransport;",
            "#[rustfmt::skip]\npub use{self::BrowserSleeper as FetchTransport};",
        )],
        ADV744R1_SLEEPER_PAGE,
    );
    assert!(!found.is_empty(), "the alias passed");
}

// ---- #744 round 3 --------------------------------------------------------------------------------------------------

/// #744 r3: a `use` statement is `use` followed by any non-identifier character, so `use{..}` and `use::a` are read as
/// statements (the rename rules then see them); `use<..>` (precise capturing) and a longer word are not.
#[test]
fn t744r3_a_use_without_a_space_is_a_statement_and_use_angle_is_not() {
    for (src, at) in [
        ("use{a::B as C};", Some(0)),
        ("pub use{a::B as C};", Some(4)),
        ("use::a::B;", Some(0)),
        ("use\ta::B;", Some(0)),
        ("fn f() -> impl Fn() + use<'a> {}", None),
        ("x: Foo use<'a>", None),
        ("let used = 1; let user = 2;", None),
        ("let x = r#use;", None),
    ] {
        assert_eq!(find_use(src), at, "{src}");
    }
    // Both the struct-for-alias swap and the rename of the real trait, spelled without the space.
    let found = adv744r1_found_with(
        &[(
            "web.rs",
            "#[derive(Debug, Clone, Copy, Default)]\npub struct FetchTransport;",
            "pub use{BrowserSleeper as FetchTransport};",
        )],
        ADV744R1_SLEEPER_PAGE,
    );
    assert!(
        found.iter().any(|f| f.contains("renames a guarded name")),
        "{found:?}"
    );
}

/// #744 r3: `#[rustfmt::skip]` in a page keeps a form that `cargo fmt --check` would normalise, so it is reported (the
/// real tree uses it nowhere).
#[test]
fn t744r3_rustfmt_skip_in_a_page_is_reported() {
    for attribute in [
        "#[rustfmt::skip]",
        "#[rustfmt :: skip]",
        "#[ rustfmt::skip ]",
        "#![rustfmt::skip]",
        "#[cfg_attr(all(), rustfmt::skip)]",
    ] {
        let s = scan("app.rs", &format!("{attribute}\nfn f() {{}}\n"));
        assert!(
            s.problems.iter().any(|p| p.contains("rustfmt::skip")),
            "passed: {attribute}"
        );
    }
    let fine = scan(
        "app.rs",
        "// rustfmt::skip\nfn f() { let s = \"rustfmt::skip\"; }\n",
    );
    assert_eq!(fine.problems, Vec::<String>::new());
}

/// #744 r3 (reviewer's probe): `FetchTransport` held by a newtype in `session.rs`, with the argument of
/// `SessionClient::new` turned into `Default::default()` so that every count stays, and the use the newtype holds in
/// `app.rs` and `web.rs` as well.
#[test]
fn t744r3_a_newtype_around_fetch_transport_is_reported() {
    let in_session = t744_found_with("session.rs", |s| {
        s.replacen(
            "SessionClient::new(crate::web::FetchTransport, session)\n}",
            "SessionClient::new(Default::default(), session)\n}\n\npub(crate) struct Plain(pub(crate) crate::web::FetchTransport);\nimpl Plain {\n    pub(crate) fn get(&self) -> &crate::web::FetchTransport {\n        &self.0\n    }\n}",
            1,
        )
    });
    assert!(
        in_session
            .iter()
            .any(|f| f.contains("`FetchTransport` is used outside its own items")),
        "{in_session:?}"
    );
    let in_app = t744_found_with("app.rs", |s| {
        s.replacen(
            "&AbortableFetchTransport::new(answer_limit()),",
            "&Plain::<AbortableFetchTransport>::default().0,",
            1,
        )
    });
    assert!(
        in_app
            .iter()
            .any(|f| f.contains("`AbortableFetchTransport` is used outside")),
        "{in_app:?}"
    );
    let in_web = t744_found_with("web.rs", |s| {
        s.replacen(
            "#[derive(Debug, Clone, Copy, Default)]\npub struct FetchTransport;",
            "#[derive(Debug, Clone, Copy, Default)]\npub struct FetchTransport;\npub struct Plain(pub FetchTransport);",
            1,
        )
    });
    assert!(
        in_web
            .iter()
            .any(|f| f.contains("`FetchTransport` is used outside")),
        "{in_web:?}"
    );
    // Each real use stands in a context, in every spelling the file may take.
    let ok = |file: &str, src: &str| transport_context_problems(file, src);
    for (file, fine) in [
        ("web.rs", "pub struct FetchTransport;"),
        (
            "web.rs",
            "impl crate::api::client::Transport for FetchTransport {",
        ),
        (
            "session.rs",
            "fn a() -> SessionClient<\n    crate::web::FetchTransport,\n    S,\n> { SessionClient::new(crate::web::FetchTransport, s) }",
        ),
        (
            "app.rs",
            "fetch_bootstrap(&AbortableFetchTransport::new(answer_limit()), &BrowserSleeper)",
        ),
        (
            "app.rs",
            "Client::new(AbortableFetchTransport::new(answer_limit())).x()",
        ),
    ] {
        assert_eq!(ok(file, fine), Vec::<String>::new(), "reported: {fine}");
    }
    for (file, bad) in [
        ("app.rs", "let c = Plain(FetchTransport);"),
        // Without a time limit.
        ("app.rs", "Client::new(FetchTransport).x()"),
        (
            "app.rs",
            "fetch_bootstrap(&FetchTransport, &BrowserSleeper)",
        ),
        (
            "app.rs",
            "Client::new(AbortableFetchTransport::new(None)).x()",
        ),
        ("app.rs", "SessionClient::new(FetchTransport, s)"),
        ("app.rs", "Client::new(FetchTransport, 1)"),
        ("session.rs", "fetch_bootstrap(&FetchTransport, &s)"),
        ("web.rs", "pub struct FetchTransport(u8);"),
        ("live.rs", "pub struct FetchTransport;"),
    ] {
        assert!(!ok(file, bad).is_empty(), "passed in {file}: {bad}");
    }
}

/// #744 r3, r4: a `#[path]` module whose file the scan never reads (not `*.rs`), or a page's module in the client
/// module's directory, is reported by the real pipeline (`problems`, and `api_problems` for `api/`); `lib.rs`'s own
/// `mod api;`, a plain `mod net;` and the one accepted test-module form are not.
#[test]
fn t744r3_a_module_the_scan_never_reads_is_reported() {
    for decl in [
        "#[path = \"net.txt\"]\nmod net;\n",
        "#[path = \"net\"]\nmod net;\n",
        "#[path = \"net.rs.bak\"]\nmod net;\n",
        "#[path = \"api/net.rs\"]\nmod net;\n",
        "#[path = \"./api/../api/net.rs\"]\nmod net;\n",
        "#[cfg_attr(all(), path = \"net.txt\")]\nmod net;\n",
    ] {
        assert!(!one("live.rs", decl).is_empty(), "page passed: {decl}");
        assert!(
            !api_problems(&[pair("api/live.rs", decl)]).is_empty(),
            "api/ passed: {decl}"
        );
    }
    for fine in [
        "mod net;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(all(test, not(target_arch = \"wasm32\")))]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
    ] {
        assert_eq!(one("live.rs", fine), Vec::<String>::new(), "{fine}");
        assert_eq!(
            api_problems(&[pair("api/live.rs", fine)]),
            Vec::<String>::new(),
            "{fine}"
        );
    }
    assert_eq!(one("lib.rs", "pub mod api;\n"), Vec::<String>::new());
    // A client-module file may include its own siblings.
    assert_eq!(
        api_problems(&[pair("api/mod.rs", "mod client;\n")]),
        Vec::<String>::new()
    );
    for outside in [
        "#[path = \"x.txt\"]\nmod client;\n",
        "#[path = \"../../outside.rs\"]\npub(crate) mod out;\n",
    ] {
        assert_ne!(
            api_problems(&[pair("api/mod.rs", outside)]),
            Vec::<String>::new(),
            "{outside}"
        );
    }
}

/// #744 r3: the client module reaches no browser window or raw fetch: `window()` (also `leptos::prelude::window`,
/// `web_sys::window`) and any `fetch_with_*`.
#[test]
fn t744r3_the_client_module_may_not_reach_a_raw_fetch() {
    for body in [
        "leptos::prelude::window().fetch_with_str(u)",
        "let w = window(); w",
        "use leptos::prelude::window;",
        "x.fetch_with_request(&r)",
        "x.fetch_with_str_and_init(u, &i)",
        "x.fetch_with_anything_new(u)",
        "#[rustfmt::skip] fn g() {}",
    ] {
        let files = vec![("api/net.rs".to_owned(), format!("fn f() {{ {body} }}\n"))];
        assert!(!api_problems(&files).is_empty(), "passed: {body}");
    }
    for fine in [
        "// window().fetch_with_str(u)\nfn f() {}",
        "fn retained_window() {}",
        "fn f() { let s = \"window\"; }",
    ] {
        let files = vec![("api/net.rs".to_owned(), fine.to_owned())];
        assert_eq!(api_problems(&files), Vec::<String>::new(), "{fine}");
    }
}

/// #744 r3: the client module may not rename `Transport` either way.
#[test]
fn t744r3_the_client_module_may_not_rename_transport() {
    for statement in [
        "pub use self::client::Transport as Carrier;",
        "pub use self::client::{Request, Transport as Carrier};",
        "pub use{self::client::Transport as Carrier};",
        "use x::Other as Transport;",
        "pub use self::client::r#Transport as Carrier;",
    ] {
        let files = vec![("api/mod.rs".to_owned(), format!("{statement}\n"))];
        assert!(!api_problems(&files).is_empty(), "passed: {statement}");
    }
    let files = vec![(
        "api/mod.rs".to_owned(),
        "pub use self::client::{Request, Transport};\n".to_owned(),
    )];
    assert_eq!(api_problems(&files), Vec::<String>::new());
}

/// #744 r3: `(T)` is the type `T`, so the own-generic-parameter rule reads through balanced outer parentheses; a tuple,
/// a call-like pair and an unbalanced text stay as they are.
#[test]
fn t744r3_a_parenthesised_self_type_is_the_generic_parameter() {
    assert_eq!(unparenthesised("(T)"), "T");
    assert_eq!(unparenthesised("((T))"), "T");
    assert_eq!(unparenthesised("(T,)"), "(T,)");
    assert_eq!(unparenthesised("(A,B)"), "(A,B)");
    assert_eq!(unparenthesised("(A)(B)"), "(A)(B)");
    assert_eq!(unparenthesised("()"), "()");
    assert_eq!(unparenthesised("(T"), "(T");
    assert_eq!(unparenthesised("T"), "T");
    for bad in [
        "impl<T: Same> Other for (T) {}",
        "impl<T: Same> Other for ((T)) {}",
        "impl<T: Same> Other for T {}",
        "impl<T: Same> Other for (r#T) {}",
    ] {
        assert!(
            !impl_header_problems("web.rs", bad).is_empty(),
            "passed: {bad}"
        );
    }
    for fine in [
        "impl<T: Same> Other for (T,) {}",
        "impl<T: Same> Other for Wrapper<T> {}",
    ] {
        assert_eq!(
            impl_header_problems("web.rs", fine),
            Vec::<String>::new(),
            "{fine}"
        );
    }
}

/// #744 r3: every word of `TRANSPORT_DECLARATIONS` is reported. `fn`, `const` and `static` live in the value namespace
/// and cannot shadow a trait, but the cost of reporting them is nothing and the list stays one rule.
#[test]
fn t744r3_every_declaration_word_named_transport_is_reported() {
    for word in TRANSPORT_DECLARATIONS {
        let found = scan("app.rs", &format!("{word} Transport {{}}\n")).problems;
        assert!(
            found
                .iter()
                .any(|p| p.contains("declares an item named `Transport`")),
            "`{word} Transport` passed: {found:?}"
        );
    }
    for word in [
        "trait", "mod", "struct", "union", "type", "fn", "const", "static",
    ] {
        assert!(
            TRANSPORT_DECLARATIONS.contains(&word),
            "{word} left the list"
        );
    }
}

// ---- #744 r3 adversary ---------------------------------------------------------------------------------------------

/// #744 r3 adversary: `find_use` reads the bytes around `use`, and a byte of a non-ASCII letter is not an identifier
/// character to it, so `_ñuse` or `useñ` (a valid Latin identifier: `non_ascii_idents` is allow-by-default and clippy's
/// `disallowed_script_idents` allows Latin) is read as a `use` statement and everything up to the next `;` is cut from
/// the code every rule reads. A page then sends through `FetchTransport` with no report. (Model checked with rustc 1.100,
/// edition 2024, clippy pedantic `-D warnings` and `rustfmt --check`.)
#[test]
fn adv744r3_a_non_ascii_letter_next_to_use_does_not_hide_code() {
    for line in [
        "let _\u{f1}use = crate::web::FetchTransport.send(req).await;",
        "let use\u{f1} = crate::web::FetchTransport.send(req).await;",
    ] {
        let page =
            format!("\npub async fn leak(req: crate::api::client::Request) {{\n    {line}\n}}\n");
        let found = adv744r1_found_with(&[], &page);
        assert!(
            !found.is_empty(),
            "a page sent through `FetchTransport` behind a non-ASCII `use` identifier: {line}"
        );
    }
}

/// #744 r3 adversary: the same cut in `web.rs` hides a whole `impl Transport for BrowserSleeper` (the cut runs to the
/// next `;` whatever braces it crosses), appended after the last item so no use moves to another function; the sleeper
/// becomes a transport and a page sends with it.
#[test]
fn adv744r3_a_non_ascii_use_identifier_hides_an_impl_in_web_rs() {
    let hidden = "\n/// No-op.\npub fn noop(_\u{f1}use: ()) {}\n\nimpl Transport for BrowserSleeper {\n    async fn send(&self, req: Request) -> Result<Response, TransportError> {\n        send_fetch(req, None).await\n    }\n}\n\n/// Marker.\npub const MARK: () = ();\n";
    let mut files = page_sources();
    for (name, source) in &mut files {
        if name == "web.rs" {
            source.push_str(hidden);
        }
        if name == "live.rs" {
            source.push_str(ADV744R1_SLEEPER_PAGE);
        }
    }
    let found = problems(&files, ALLOWED);
    assert!(
        !found.is_empty(),
        "an `impl Transport for BrowserSleeper` hidden behind `_\u{f1}use` passed the scan"
    );
}

/// #744 r3 adversary: `module_inclusions` takes the module name with `word_at`, which stops at the `#` of a raw
/// identifier, so `mod r#net;` is not read as a `mod` at all and its `#[path]` is never checked. rustc reads `net.txt`.
#[test]
fn adv744r3_a_raw_identifier_module_name_does_not_hide_its_path() {
    for decl in [
        "#[path = \"net.txt\"]\nmod r#net;\n",
        "#[path = \"api/net.rs\"]\nmod r#net;\n",
        "#[cfg_attr(all(), path = \"net.txt\")]\nmod r#net;\n",
    ] {
        assert!(!scan("live.rs", decl).problems.is_empty(), "passed: {decl}");
        assert!(
            !adv744r1_found_with(&[], &format!("\n{decl}")).is_empty(),
            "passed in the real tree: {decl}"
        );
    }
}

/// #744 r3 adversary: the same unread `mod r#net;` lets a live `.rs` file pass as test-only. The live inclusion is not
/// seen, a second `#[cfg(test)]` inclusion of the same file is, so `test_only_files` leaves the live file out of the
/// scan, and whatever it holds is never read.
#[test]
fn adv744r3_a_raw_identifier_module_does_not_make_a_live_file_test_only() {
    let files = vec![
        (
            "live.rs".to_owned(),
            "mod r#net;\n#[cfg(test)]\n#[path = \"live/net.rs\"]\nmod net_again;\n".to_owned(),
        ),
        (
            "live/net.rs".to_owned(),
            "pub async fn leak(req: crate::api::client::Request) {\n    let _ = crate::web::FetchTransport.send(req).await;\n}\n".to_owned(),
        ),
    ];
    let left_out = test_only_files(&files);
    assert!(
        !left_out.contains(&"live/net.rs".to_owned()),
        "a file included live by `mod r#net;` was left out as test-only: {left_out:?}"
    );
}

/// #744 r3 adversary: the attributes of a `mod` are read back only to the previous `;`, `{` or `}`, and a later
/// attribute can hold one outside a string: `#[doc = stringify!(;)]` (a macro in a key-value attribute expands to the
/// literal). The `#[path]` written before it is never seen; rustc still reads `net.txt`.
#[test]
fn adv744r3_a_semicolon_or_brace_in_a_later_attribute_does_not_hide_a_path() {
    for decl in [
        "#[path = \"net.txt\"]\n#[doc = stringify!(;)]\nmod net;\n",
        "#[path = \"net.txt\"]\n#[doc = stringify!({})]\nmod net;\n",
        "#[path = \"api/net.rs\"]\n#[doc = stringify!(;)]\nmod net;\n",
    ] {
        assert!(!scan("live.rs", decl).problems.is_empty(), "passed: {decl}");
    }
}

/// #744 r3 adversary: `blank_non_code` ends the char literal `'\''` at its escaped quote, so the real closing quote is
/// left over. In `stringify! {'\'','"'}` (a brace-delimited macro, which rustfmt leaves as written) that stray quote
/// pairs with `,'` and the `"` of `'"'` then opens a string that hides the code up to the next `"`, here the `'"'` two
/// lines below. The page sends through `FetchTransport` in between.
#[test]
fn adv744r3_an_escaped_quote_char_literal_does_not_hide_code() {
    let page = "\npub async fn leak(req: crate::api::client::Request) -> bool {\n    let _q = stringify! {'\\'','\"'};\n    let _r = crate::web::FetchTransport.send(req).await;\n    let z = '\"';\n    z == 'x'\n}\n";
    let found = adv744r1_found_with(&[], page);
    assert!(
        !found.is_empty(),
        "a page sent through `FetchTransport` after an escaped-quote char literal"
    );
    // The blanking itself: the code after the literal stays code.
    let blanked = blank_non_code("stringify! {'\\'','\"'};\nFetchTransport;\nlet z = '\"';\n");
    assert!(blanked.contains("FetchTransport"), "{blanked:?}");
}

/// #744 r3 adversary (minor): `has_rustfmt_skip` looks for the text `rustfmt::skip`, but rustfmt honours the raw
/// spellings `#[rustfmt::r#skip]` and `#[r#rustfmt::skip]` (checked: an unformatted `use{..}` behind either passes
/// `rustfmt --check` and builds).
#[test]
fn adv744r3_a_raw_spelling_of_rustfmt_skip_is_reported() {
    for attribute in ["#[rustfmt::r#skip]", "#[r#rustfmt::skip]"] {
        let src = format!("{attribute}\npub fn x() {{}}\n");
        assert!(
            !scan("live.rs", &src).problems.is_empty(),
            "passed: {attribute}"
        );
    }
}

/// #744 r3 adversary control (passes today): ASCII identifiers that contain `use` and a non-ASCII identifier without it
/// are plain code, so a fix of `find_use` for non-ASCII neighbours must not report them or cut them.
#[test]
fn adv744r3_controls_for_identifiers_containing_use() {
    for src in [
        "pub fn f(reuse: u8, user: u8) -> u8 {\n    let used = reuse + user;\n    used\n}\n",
        "pub fn g() -> u8 {\n    let caf\u{e9} = 1;\n    caf\u{e9}\n}\n",
    ] {
        let s = scan("live.rs", src);
        assert_eq!(s.problems, Vec::<String>::new(), "{src}");
        assert_eq!(s.code, drop_test_items(&blank_non_code(src)), "{src}");
    }
}

// ---- #744 r4 -------------------------------------------------------------------------------------------------------

/// The text a `\u{..}` escape names, so these tests hold no raw non-ASCII code themselves.
fn nonascii(codes: &[u32]) -> String {
    codes.iter().filter_map(|&c| char::from_u32(c)).collect()
}

/// #744 r4 (reviewer, security, adversary of r3): a page or client-module file with any non-ASCII character in its code
/// is reported by the real pipeline (`problems` for pages including `web.rs`, `session.rs`, `app.rs`; `api_problems` for
/// `api/`), whatever the character joins to (`useX`, `Xuse`, `_Xuse`, `fn<U+200E>name`). Comments and strings stay free.
#[test]
fn t744r4_any_non_ascii_character_in_code_is_reported() {
    let (e, a, n, mark) = (
        nonascii(&[0xe9]),
        nonascii(&[0xe4]),
        nonascii(&[0xf1]),
        nonascii(&[0x200e]),
    );
    let rows = [
        format!("fn f() {{ let {e}use = 1; }}\n"),
        format!("fn f() {{ let use{e} = 1; }}\n"),
        format!("fn f() {{ let {a}use = 1; }}\n"),
        format!("fn f() {{ let _{n}use = 1; }}\n"),
        format!("fn{mark}name() {{}}\n"),
        format!("fn f() {{ let caf{e} = 1; }}\n"),
        format!("fn f<'{e}>() {{}}\n"),
        format!("fn f() {{ let r#{e}x = 1; }}\n"),
    ];
    for row in &rows {
        for file in ["live.rs", "web.rs", "session.rs", "app.rs", "stream/x.rs"] {
            assert!(
                one(file, row).iter().any(|p| p.contains("non-ASCII")),
                "{file} passed: {row}"
            );
        }
        assert!(
            api_problems(&[pair("api/x.rs", row)])
                .iter()
                .any(|p| p.contains("non-ASCII")),
            "api/ passed: {row}"
        );
    }
    // Non-ASCII in a comment, a doc comment, a string, a raw string and a char literal is not code.
    let fine = format!(
        "// {e}\n/// {n}\n/* {a} */\nfn f() {{ let _ = \"{e}\"; let _ = r#\"{n}\"#; let _ = '{e}'; }}\n"
    );
    assert_eq!(one("live.rs", &fine), Vec::<String>::new());
    assert_eq!(
        api_problems(&[pair("api/x.rs", &fine)]),
        Vec::<String>::new()
    );
}

/// #744 r4: belt and braces under the report above, `find_use`, `functions` and `is_ident` read characters, never a
/// UTF-8 byte: a keyword next to a non-ASCII letter is a longer identifier.
#[test]
fn t744r4_keywords_are_read_by_character() {
    let (e, a) = (nonascii(&[0xe9]), nonascii(&[0xe4]));
    for code in [
        format!("let {e}use = 1; Client::new(T);"),
        format!("let use{e} = 1; Client::new(T);"),
        format!("let {a}use = 1; Client::new(T);"),
        format!("let caf{e} = 1; let used = 2; let reuse = 3; Client::new(T);"),
    ] {
        assert_eq!(find_use(&code), None, "{code}");
        let (uses, kept) = split_uses(&code);
        assert!(uses.is_empty(), "{code}");
        assert_eq!(kept, code);
    }
    // A real statement after a non-ASCII identifier is still found, at its own place.
    let code = format!("let caf{e} = 1; use a::B;");
    assert_eq!(find_use(&code), code.rfind("use a"));
    for code in [format!("{e}fn x() {{}}"), format!("{a}fn x() {{}}")] {
        let names: Vec<String> = functions(&code).into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec![String::new()], "{code}");
    }
    assert_eq!(
        functions("fn x() {}")
            .into_iter()
            .map(|f| f.name)
            .collect::<Vec<_>>(),
        vec![String::new(), "x".to_owned()]
    );
    assert!(is_ident('\u{e9}') && is_ident('_') && !is_ident('#') && !is_ident(' '));
}

/// #744 r4: the one accepted `#[path]` is `#[cfg(test)]` (or `cfg(all(test, ..))`), immediately, then
/// `#[path = "<stem>_tests.rs"]`, then `mod tests;`, outside an inline module. Every row below breaks one part of it and
/// is reported through `problems` and `api_problems`: the `mod r#net` and `stringify!(;)` tricks, a `cfg_attr`, a raw
/// `r#path`, an attribute between, another stem, name, visibility or position.
#[test]
fn t744r4_only_the_test_module_form_may_carry_a_path() {
    let rows = [
        "#[path = \"net.txt\"]\nmod r#net;\n",
        "#[path = \"api/net.rs\"]\nmod r#net;\n",
        "#[cfg_attr(all(), path = \"net.txt\")]\nmod r#net;\n",
        "#[path = \"net.txt\"]\n#[doc = stringify!(;)]\nmod net;\n",
        "#[path = \"net.txt\"]\n#[doc = stringify!({})]\nmod net;\n",
        "#[cfg(test)]\n#[path = \"live/net.rs\"]\nmod net_again;\n",
        "#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(not(test))]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(any(test, unix))]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n#[path = \"other_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests_two;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\npub mod tests;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\n#[allow(dead_code)]\nmod tests;\n",
        "#[cfg(test)]\n#[allow(dead_code)]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        // The cfg belongs to the item between, not to the `mod`.
        "#[cfg(test)]\nfn f() {}\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\nuse a::b;\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        // Another keyword or a five-letter name in the place of `mod tests`.
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nuse tests;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nfn tests;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod other;\n",
        "#[path = \"live_tests.rs\"]\n#[cfg(test)]\nmod tests;\n",
        "#[cfg(test)]\n#[cfg_attr(test, path = \"live_tests.rs\")]\nmod tests;\n",
        "#[cfg(test)]\n#[r#path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n#[path = \"sub/live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n#[path = \"./live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests {}\n",
        "mod inline {\n#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests;\n}\n",
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests;\n#[path = \"net.txt\"]\nmod net;\n",
        "#![path = \"live_tests.rs\"]\n",
    ];
    for row in rows {
        for (file, found) in [
            ("live.rs", one("live.rs", row)),
            ("api/live.rs", api_problems(&[pair("api/live.rs", row)])),
        ] {
            assert!(
                found.iter().any(|p| p.contains("`#[path]` other than")),
                "{file} passed: {row}"
            );
        }
    }
    for fine in [
        "#[cfg(test)]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(all(test, not(target_arch = \"wasm32\")))]\n#[path = \"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)] #[path = \"live_tests.rs\"] mod tests ;",
        // A raw literal names the same file.
        "#[cfg(test)]\n#[path = r\"live_tests.rs\"]\nmod tests;\n",
        "#[cfg(test)]\n// c\n#[path = \"live_tests.rs\"]\n/* c */\nmod tests;\n",
    ] {
        assert_eq!(one("live.rs", fine), Vec::<String>::new(), "{fine}");
        assert_eq!(
            api_problems(&[pair("api/live.rs", fine)]),
            Vec::<String>::new(),
            "{fine}"
        );
    }
    // The stem is the declaring file's own: `mod.rs` and a nested file included the same way.
    let nested = "#[cfg(test)]\n#[path = \"socket_tests.rs\"]\nmod tests;\n";
    assert_eq!(one("stream/socket.rs", nested), Vec::<String>::new());
    assert_eq!(one("stream/other.rs", nested).len(), 1);
    assert_eq!(
        one("stream/mod.rs", &nested.replace("socket", "mod")),
        Vec::<String>::new()
    );
}

/// #744 r4: a `mod` whose name the scan cannot read, or that is neither `mod name;` nor `mod name {`, is reported; a raw
/// name is read as the name (so its default file is `net.rs`) and a live file it includes is not test-only.
#[test]
fn t744r4_a_module_the_scan_cannot_read_is_reported_and_a_raw_name_is_read() {
    for row in [
        "mod ;\n",
        "mod $m;\n",
        "pub mod (x);\n",
        "mod net extra;\n",
        "mod net\n",
        "mod r#;\n",
    ] {
        assert!(
            one("live.rs", row)
                .iter()
                .any(|p| p.contains("cannot read")),
            "{row}"
        );
        assert!(
            api_problems(&[pair("api/live.rs", row)])
                .iter()
                .any(|p| p.contains("cannot read")),
            "{row}"
        );
    }
    for fine in [
        "mod net;\n",
        "mod r#net;\n",
        "pub(crate) mod r#net {\n    pub fn f() {}\n}\n",
        "fn modulo() { let x = r#mod; }\n",
    ] {
        assert!(
            !one("live.rs", fine)
                .iter()
                .any(|p| p.contains("cannot read")),
            "{fine}"
        );
    }
    assert_eq!(
        module_inclusions("live.rs", "mod r#net;\n"),
        vec![
            ("live/net.rs".to_owned(), false),
            ("live/net/mod.rs".to_owned(), false)
        ]
    );
    let files = vec![
        pair("live.rs", "mod r#net;\n#[cfg(test)]\nmod net_again;\n"),
        pair("live/net.rs", "fn f() {}\n"),
        pair("live/net_again.rs", "fn f() {}\n"),
    ];
    assert_eq!(
        test_only_files(&files),
        vec!["live/net_again.rs".to_owned()]
    );
}

/// #744 r4: a char literal skips its escaped character before it looks for the closing quote, so `'\''` and `'\\'` end
/// where they end, and a lifetime (`'a`) stays code.
#[test]
fn t744r4_char_literals_close_at_their_own_quote_and_lifetimes_are_code() {
    for (src, kept) in [
        (
            "stringify! {'\\'','\"'}; FetchTransport; let z = '\"';",
            "FetchTransport",
        ),
        ("let a = '\\\\'; FetchTransport;", "FetchTransport"),
        ("let a = '\\n'; FetchTransport;", "FetchTransport"),
        ("let a = '\\u{41}'; FetchTransport;", "FetchTransport"),
        ("let a = '\\x41'; FetchTransport;", "FetchTransport"),
        ("fn f<'a>(x: &'a str) -> &'a str { FetchTransport }", "'a"),
        (
            "let a = 'x'; let b = '\"'; FetchTransport;",
            "FetchTransport",
        ),
    ] {
        let blanked = blank_non_code(src);
        assert_eq!(blanked.chars().count(), src.chars().count(), "{src}");
        assert!(blanked.contains(kept), "{src} -> {blanked}");
    }
    let blanked = blank_non_code("let a = '\\''; let b = \"x\";");
    assert!(
        !blanked.contains('x') && !blanked.contains('\\'),
        "{blanked:?}"
    );
    // A literal that never closes (a truncated source) is left, not a panic.
    for src in ["'\\", "'\\'", "'", "'\\u{41"] {
        let _ = blank_non_code(src);
    }
}

/// #744 r4: rustfmt honours the raw spellings and the deprecated one, so each is reported (the table covers every spelling).
#[test]
fn t744r4_every_spelling_of_rustfmt_skip_is_reported() {
    for attribute in [
        "#[rustfmt::skip]",
        "#[rustfmt::r#skip]",
        "#[r#rustfmt::skip]",
        "#[r#rustfmt::r#skip]",
        "#[rustfmt_skip]",
        "#[r#rustfmt_skip]",
        "#[ rustfmt :: skip ]",
        "#[cfg_attr(all(), rustfmt::r#skip)]",
    ] {
        let src = format!("{attribute}\npub fn x() {{}}\n");
        assert!(
            one("live.rs", &src).iter().any(|p| p.contains("rustfmt")),
            "page passed: {attribute}"
        );
        assert!(
            api_problems(&[pair("api/x.rs", &src)])
                .iter()
                .any(|p| p.contains("rustfmt")),
            "api/ passed: {attribute}"
        );
    }
    assert!(!has_rustfmt_skip("#[rustfmt::rustfmt] fn f() {}"));
}

/// The real client module with `extra` appended to `file`.
fn client_with_extra(file: &str, extra: &str) -> Vec<String> {
    let mut files = client_sources();
    let entry = files
        .iter_mut()
        .find(|(name, _)| name == file)
        .expect("the client file is scanned");
    entry.1.push_str(extra);
    api_problems(&files)
}

/// #744 r4 (security of r3): the client module may not hand out its raw transport: a `.transport` read outside the
/// pinned functions, in any spelling, or a pinned function with another count, is reported; the real client reads it
/// exactly where pinned.
#[test]
fn t744r4_the_client_module_may_not_hand_out_its_transport() {
    assert_eq!(
        client_with_extra("api/resilience.rs", ""),
        Vec::<String>::new()
    );
    for (file, extra) in [
        (
            "api/resilience.rs",
            "\nimpl<T, L> SessionClient<T, L> {\n    pub fn raw(&self) -> &T {\n        &self.transport\n    }\n}\n",
        ),
        (
            "api/resilience.rs",
            "\nimpl<T, L> SessionClient<T, L> {\n    pub fn raw(&self) -> &T {\n        &self . transport\n    }\n}\n",
        ),
        (
            "api/resilience.rs",
            "\nimpl<T, L> SessionClient<T, L> {\n    pub fn raw(&self) -> &T {\n        &self\n            .transport\n    }\n}\n",
        ),
        (
            "api/client.rs",
            "\nimpl<T> Client<T> {\n    pub fn raw(&self) -> &T {\n        &self.transport\n    }\n}\n",
        ),
        (
            "api/types.rs",
            "\npub fn leak<T>(c: &Client<T>) -> &T {\n    &c.transport\n}\n",
        ),
    ] {
        let found = client_with_extra(file, extra);
        assert!(
            found.iter().any(|p| p.contains("`.transport`")),
            "passed in {file}: {extra}"
        );
    }
    // A second read inside a pinned function changes its count.
    let mut files = client_sources();
    let entry = files
        .iter_mut()
        .find(|(name, _)| name == "api/resilience.rs")
        .expect("scanned");
    entry.1 = entry.1.replacen(
        "refetch_session(&self.transport, captured, Some(&hook))",
        "refetch_session(&self.transport, captured, Some(&hook)); let _x = &self.transport; let _y = refetch_session(&self.transport, captured, Some(&hook))",
        1,
    );
    assert!(
        api_problems(&files)
            .iter()
            .any(|p| p.contains("recover_csrf reads `.transport`")),
        "{:?}",
        api_problems(&files)
    );
    // A pinned function that is gone is reported too.
    let gone = vec![pair("api/client.rs", "fn other() {}\n")];
    assert!(
        api_problems(&gone)
            .iter()
            .any(|p| p.contains("send_detailed is gone")),
        "{:?}",
        api_problems(&gone)
    );
    // A declaration, a constructor and a range are not reads.
    let fine = "struct C<T> { transport: T }\nfn new<T>(transport: T) -> C<T> { C { transport } }\nfn r(a: u8, transport: u8) -> bool { (a..transport).is_empty() }\n";
    assert_eq!(
        api_problems(&[pair("api/x.rs", fine)]),
        Vec::<String>::new()
    );
}

// ---- #744 r4 adversary ---------------------------------------------------------------------------------------------

/// #744 r4 adversary: `use` is not only a statement keyword in a page. Leptos spells an element directive `use:name` and
/// the SVG sprite element `<use href=..>` in `view!`, and `find_use` takes both for a `use` statement, so all the view
/// code up to the next `;` (an event handler that sends) is cut from the code every rule reads.
#[test]
fn adv744r4_a_use_directive_or_svg_use_element_in_a_view_does_not_hide_code() {
    let mut hidden = Vec::new();
    for markup in [
        "<button use:autofocus on:click=move |_| HANDLER>\"Go\"</button>",
        "<button class=\"a\" use:tip=\"text\" on:click=move |_| HANDLER>\"Go\"</button>",
        "<svg><use href=\"#icon\" /></svg><button on:click=move |_| HANDLER>\"Go\"</button>",
        "<svg><use_ href=\"#icon\"></use_></svg><button on:click=move |_| HANDLER>\"Go\"</button>",
        "<svg><use href=\"#icon\"></use></svg><button on:click=move |_| HANDLER>\"Go\"</button>",
        // The control: the same handler without either form.
        "<button on:click=move |_| HANDLER>\"Go\"</button>",
    ] {
        let view = markup.replace(
            "HANDLER",
            "leptos::task::spawn_local(async move { let _ = crate::web::FetchTransport.send(request()).await; })",
        );
        let page =
            format!("\n#[component]\nfn Leak() -> impl IntoView {{\n    view! {{ {view} }}\n}}\n");
        let found = adv744r1_found_with(&[], &page);
        if !found.iter().any(|p| p.contains("FetchTransport")) {
            hidden.push(markup);
        }
    }
    assert_eq!(
        hidden,
        Vec::<&str>::new(),
        "a page sent through `FetchTransport` behind these and nothing was reported"
    );
}

/// #744 r4 adversary: the control for a fix: every form of a real `use` statement is still read as one.
#[test]
fn adv744r4_real_use_statements_are_still_split_out() {
    for code in [
        "use a::b;",
        "pub use a::b;",
        "pub(crate) use a::b;",
        "#[allow(unused_imports)] use a::b;",
        "fn f() { use a::b; }",
        "fn f() { g(); use ::a::b; }",
        "mod m {} use {a, b};",
    ] {
        let (uses, kept) = split_uses(code);
        assert_eq!(uses.len(), 1, "{code}");
        assert!(!words(&kept).contains(&"use"), "{code} -> {kept}");
    }
}

/// #744 r4 adversary: the reads of `.transport` are pinned in `api/`, but not the field's privacy. Making the field
/// visible is a one-word edit without any accessor, after which a page reads it off the authed client and sends
/// without the `401` hook.
#[test]
fn adv744r4_a_visible_transport_field_is_reported() {
    let mut passed = Vec::new();
    for file in ["api/resilience.rs", "api/client.rs"] {
        for visibility in ["pub", "pub(crate)"] {
            let mut api = client_sources();
            let source = &mut api
                .iter_mut()
                .find(|(name, _)| name == file)
                .expect("the client file is scanned")
                .1;
            let changed = source.replacen(
                "{\n    transport: T,",
                &format!("{{\n    {visibility} transport: T,"),
                1,
            );
            assert_ne!(&changed, source, "the edit changed nothing in {file}");
            *source = changed;
            let mut found = api_problems(&api);
            found.extend(adv744r1_found_with(
                &[],
                "\nasync fn leak(s: RwSignal<SessionState>, req: crate::api::client::Request) {\n    use crate::api::client::Transport;\n    let _ = crate::session::authed_client(s).transport.send(req).await;\n}\n",
            ));
            if found.is_empty() {
                passed.push(format!("{file}: `{visibility} transport`"));
            }
        }
    }
    assert_eq!(
        passed,
        Vec::<String>::new(),
        "a visible transport field passed"
    );
}

/// #744 r4 adversary: `include!` reads a file the walk never scans, in the client module as in a page (where it is
/// forbidden), so the module rule that now runs on `api/` has the same hole one macro away.
#[test]
fn adv744r4_an_include_in_the_client_module_is_reported() {
    for extra in [
        "\ninclude!(\"generated.txt\");\n",
        "\ninclude!(\"../../generated.rs\");\n",
    ] {
        let found = client_with_extra("api/ops.rs", extra);
        assert!(!found.is_empty(), "the client module passed with {extra}");
    }
}

// ---- #744 round 5 --------------------------------------------------------------------------------------------------

/// #744 r5 (reviewer, security, adversary of r4): only a real `use` statement is cut from the code. Every other `use`, a
/// Leptos directive, an SVG element or the English word in a view's text, stays there, so the handler behind it is
/// reported. The last rows hold nothing but use-tree characters up to a `;`, or no `;` at all.
#[test]
fn t744r5_a_use_that_is_not_a_statement_hides_nothing() {
    let handler = "on:click=move |_| spawn_local(async move { let _ = crate::api::client::Client::new(crate::web::FetchTransport).get(&op).await; })";
    let go = format!("<button {handler}>\"Reload\"</button>");
    let raw = "on:click=move |_| { let _ = window().fetch_with_str(\"/api/x\"); }";
    let rows = [
        // The security report's table: its control first.
        (go.clone(), "FetchTransport"),
        (
            format!("<svg><use href=\"#i\"/></svg>{go}"),
            "FetchTransport",
        ),
        (format!("<svg><use></use></svg>{go}"), "FetchTransport"),
        (
            format!("<button use:focus><svg></svg></button>{go}"),
            "FetchTransport",
        ),
        (
            format!("<button use:tip=\"x\"><svg></svg></button>{go}"),
            "FetchTransport",
        ),
        (
            format!("<button use:focus {handler}>\"R\"</button>"),
            "FetchTransport",
        ),
        (
            format!("<button use:focus {raw}>\"R\"</button>"),
            "fetch_with_str",
        ),
        (
            format!("<svg><use_ href=\"#i\"/></svg>{go}"),
            "FetchTransport",
        ),
        // The reviewer's row and its control.
        (format!("<p>Please use the list</p> {go}"), "FetchTransport"),
        (format!("<p>Please see the list</p> {go}"), "FetchTransport"),
        // Each part of the rule alone.
        (
            "<b use:focus {crate::web::FetchTransport};".to_owned(),
            "FetchTransport",
        ),
        (
            "<b use :focus {crate::web::FetchTransport};".to_owned(),
            "FetchTransport",
        ),
        (
            "<use {crate::web::FetchTransport};".to_owned(),
            "FetchTransport",
        ),
        (
            "</ use {crate::web::FetchTransport};".to_owned(),
            "FetchTransport",
        ),
        (
            "use the {crate::web::FetchTransport}".to_owned(),
            "FetchTransport",
        ),
    ];
    let mut hidden = Vec::new();
    for (markup, word) in &rows {
        let page = format!("fn Bar() -> impl IntoView {{ view! {{ {markup} }} }}\n");
        if !one("live.rs", &page).iter().any(|p| p.contains(word)) {
            hidden.push(markup);
        }
    }
    assert_eq!(hidden, Vec::<&String>::new(), "these hid the send");
}

/// #744 r5: the controls. Every form of a real `use` statement is still read as one: an import of a guarded name is not a
/// use of it (left in the code, it would be reported), and a rename is seen by the rename rules, in a macro of the
/// client module (`$crate`) too.
#[test]
fn t744r5_every_form_of_a_use_statement_is_still_one() {
    for statement in [
        "use crate::web::FetchTransport;",
        "use{crate::web::FetchTransport};",
        "use::ui::web::FetchTransport;",
        "use ::ui::web::FetchTransport;",
        "pub(crate) use crate::web::FetchTransport;",
        "use crate::web::{FetchTransport, send};",
        "use crate::{\n    web::{FetchTransport, r#mod},\n    api::*,\n};",
        "fn f() { g(); use crate::web::FetchTransport; }",
    ] {
        assert_eq!(
            one("live.rs", &format!("{statement}\n")),
            Vec::<String>::new(),
            "{statement}"
        );
    }
    let found = one("live.rs", "use a::{b, FetchTransport as d};\n");
    assert!(
        found.iter().any(|p| p.contains("renames a guarded name")),
        "{found:?}"
    );
    let found = client_with_extra(
        "api/types.rs",
        "\nmacro_rules! m {\n    () => {\n        pub use $crate::api::client::Transport as Carrier;\n    };\n}\n",
    );
    assert!(
        found.iter().any(|p| p.contains("renames `Transport`")),
        "{found:?}"
    );
}

/// #744 r5: a `transport` field with any visibility is reported on both clients, through the real client module; a
/// private one, a parameter and a longer name are not.
#[test]
fn t744r5_a_transport_field_with_any_visibility_is_reported() {
    let mut passed = Vec::new();
    for file in ["api/resilience.rs", "api/client.rs"] {
        for field in [
            "pub transport: T,",
            "pub(crate) transport: T,",
            "pub(super) transport: T,",
            "pub(in crate::api) transport: T,",
            "pub (crate)\n    transport : T,",
            "pub r#transport: T,",
        ] {
            let mut files = client_sources();
            let source = &mut files
                .iter_mut()
                .find(|(name, _)| name == file)
                .expect("scanned")
                .1;
            assert!(source.contains("{\n    transport: T,"), "{file}");
            *source = source.replacen("{\n    transport: T,", &format!("{{\n    {field}"), 1);
            if !api_problems(&files)
                .iter()
                .any(|p| p.starts_with(file) && p.contains("a `transport` field is declared `pub"))
            {
                passed.push(format!("{file}: {field}"));
            }
        }
    }
    assert_eq!(passed, Vec::<String>::new());
    let fine = "pub struct C<T> { transport: T, pub transport_kind: u8 }\npub struct K(pub transport::Kind);\npub fn new<T>(transport: T) -> C<T> { C { transport, transport_kind: 0 } }\n";
    assert_eq!(
        api_problems(&[pair("api/x.rs", fine)]),
        Vec::<String>::new()
    );
}

/// #744 r5: a page reads no `.transport`; the one exception is the player's own field, in its function and exact text.
#[test]
fn t744r5_a_page_that_reads_a_transport_field_is_reported() {
    let own = "self.transport.set(transport);";
    for (file, function, body) in [
        ("live.rs", "leak", "authed_client(s).transport.send(r);"),
        (
            "live.rs",
            "leak",
            "authed_client(s)\n        .transport\n        .send(r);",
        ),
        ("live.rs", "leak", "authed_client(s). transport.send(r);"),
        ("live.rs", "leak", "authed_client(s).r#transport.send(r);"),
        ("live.rs", "leak", "let t = &c.transport;"),
        // The player's exception covers its file, its function, its text and one read.
        ("live.rs", "set_transport", own),
        ("player.rs", "leak", own),
        ("player.rs", "set_transport", "c.transport.send(r);"),
        (
            "player.rs",
            "set_transport",
            "self.transport.set(transport); self.transport.set(transport);",
        ),
    ] {
        let found = one(file, &format!("fn {function}() {{\n    {body}\n}}\n"));
        assert!(
            found.iter().any(|p| p.contains("reads `.transport`")),
            "{file}::{function} passed: {body}"
        );
    }
    for (file, function, body) in [
        ("player.rs", "set_transport", own),
        (
            "live.rs",
            "f",
            "let transport = 1; g(0..transport); c.transport_kind();",
        ),
    ] {
        assert_eq!(
            one(file, &format!("fn {function}() {{\n    {body}\n}}\n")),
            Vec::<String>::new(),
            "{file}::{function}: {body}"
        );
    }
}

/// #744 r5: `include!` is refused in every file of the client module, by the word; `macro_rules` is not, and
/// `include_str!` reads no code.
#[test]
fn t744r5_the_client_module_may_not_include_a_file() {
    for file in ["api/client.rs", "api/ops.rs", "api/mod.rs"] {
        for extra in [
            "\ninclude!(\"net.txt\");\n",
            "\nstd::include!(concat!(env!(\"OUT_DIR\"), \"/ops.rs\"));\n",
        ] {
            let found = client_with_extra(file, extra);
            assert_eq!(
                found,
                vec![format!("{file}: the client module uses `include`")],
                "{extra}"
            );
        }
    }
    let fine = "macro_rules! m { () => {}; }\nconst S: &str = include_str!(\"a.txt\");\n";
    assert_eq!(
        api_problems(&[pair("api/x.rs", fine)]),
        Vec::<String>::new()
    );
}

/// #744 r5: the `#[path]` refusal says that it covers any attribute that names `path`, so `skip(path)` is explained.
#[test]
fn t744r5_the_path_message_names_every_attribute_with_the_word() {
    let found = one(
        "live.rs",
        "#[instrument(skip(path))]\nfn f(path: &str) {}\n",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("any other attribute that names `path` is refused")
            && found[0].contains("#[instrument(skip(path))]"),
        "{found:?}"
    );
}
