//! #653 round 4 adversary (host).
//!
//! 1. `Identity` over long random sequences against a naive oracle (TEST-8: an independent model, not the code's own
//!    branches): every `on_revoke`, `moved_since_recheck` and `on_recheck` answer, and the redacted `Debug`, over hundreds
//!    of connects, revokes, re-checks and retries, with tokens that differ only by case, whitespace or a prefix.
//! 2. The set of functions in `event_link.rs` is exactly the reviewed set. `wiring_653_r4.rs::every_function_of_event_link_
//!    has_a_pin` skips a function whose name is not followed at once by `(`: a generic `fn helper<T: Fn()>(..)` added to
//!    `event_link.rs` passes it unpinned (checked by adding one: 4 of 4 passed). This enumeration reads the identifier after
//!    every `fn` keyword instead.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::BTreeSet;
use std::path::Path;

use proptest::prelude::*;
use wardenlens_ui::event_stream::{Identity, Recheck, Recovery, Revoke};

const TOKENS: [&str; 6] = ["tok-a", "tok-b", "tok-A", "tok-a ", "tok-ab", ""];

#[derive(Debug, Clone)]
enum Op {
    Connect(Option<usize>),
    Revoke(Option<usize>),
    BeginRecheck(Option<usize>),
    Moved(Option<usize>),
    Answer(u8),
}

fn token() -> impl Strategy<Value = Option<usize>> {
    prop::option::of(0..TOKENS.len())
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        token().prop_map(Op::Connect),
        token().prop_map(Op::Revoke),
        token().prop_map(Op::BeginRecheck),
        token().prop_map(Op::Moved),
        (0_u8..3).prop_map(Op::Answer),
    ]
}

fn tok(i: Option<usize>) -> Option<&'static str> {
    i.and_then(|i| TOKENS.get(i).copied())
}

/// The oracle: what ADR 0007 section 9 (#653 clause) says, kept as plain fields.
#[derive(Default)]
struct Model {
    opened: Option<&'static str>,
    rechecking: bool,
    rechecked: Option<&'static str>,
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn adv653r4_identity_matches_the_oracle_over_long_sequences(ops in prop::collection::vec(op(), 1..300)) {
        let mut id = Identity::new();
        let mut m = Model::default();
        for op in ops {
            match op {
                Op::Connect(t) => {
                    id.on_connect(tok(t));
                    m.opened = tok(t);
                }
                Op::Revoke(t) => {
                    let now = tok(t);
                    let want = if m.rechecking {
                        Revoke::Wait
                    } else if now.is_none() || now == m.opened {
                        Revoke::EndSession
                    } else {
                        m.rechecking = true;
                        m.rechecked = now;
                        Revoke::Recheck
                    };
                    prop_assert_eq!(id.on_revoke(now), want);
                }
                Op::BeginRecheck(t) => {
                    id.begin_recheck(tok(t));
                    m.rechecking = true;
                    m.rechecked = tok(t);
                }
                Op::Moved(t) => {
                    let now = tok(t);
                    prop_assert_eq!(id.moved_since_recheck(now), now.is_some() && now != m.rechecked);
                }
                Op::Answer(a) => {
                    let (result, want) = match a {
                        0 => (Recheck::Active, Recovery::Reconnect),
                        1 => (Recheck::Unauthenticated, Recovery::Ended),
                        _ => (Recheck::Failed, Recovery::Backoff),
                    };
                    prop_assert_eq!(id.on_recheck(result), want);
                    m.rechecking = false;
                }
            }
            prop_assert_eq!(id.opened_under(), m.opened);
            let shown = format!("{id:?}");
            for t in TOKENS.iter().filter(|t| t.len() > 3) {
                prop_assert!(!shown.contains(t), "Debug shows a token: {}", shown);
            }
        }
    }
}

/// The identifier after each `fn` keyword of `src` (comments dropped; a keyword is `fn` between non-identifier characters).
fn declared_fns(src: &str) -> BTreeSet<String> {
    let code: String = src
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = BTreeSet::new();
    // A leading space stands in for "start of text", so every `fn` has a character before it.
    let chars: Vec<char> = std::iter::once(' ').chain(code.chars()).collect();
    for (at, w) in chars.windows(4).enumerate() {
        if let [before, 'f', 'n', after] = w
            && !ident(*before)
            && after.is_whitespace()
        {
            let name: String = chars
                .iter()
                .skip(at)
                .skip(3)
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| ident(**c))
                .collect();
            out.insert(name);
        }
    }
    out
}

#[test]
fn adv653r4_event_link_declares_exactly_the_reviewed_functions() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/event_link.rs");
    let src = std::fs::read_to_string(path).expect("event_link.rs");
    let want: BTreeSet<String> = [
        "jitter_thousandths",
        "new",
        "open",
        "running",
        "stop",
        "on_closed",
        "on_revoked",
        "run_recheck",
        "end",
        "on_rechecked",
        "recheck_later",
        "next_delay",
        "reconnect_later",
        "on_frame",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(declared_fns(&src), want);
}

#[test]
fn adv653r4_the_enumeration_sees_a_generic_fn() {
    let names = declared_fns(
        "impl X {\n    fn plain(&self) {}\n    pub fn helper<T: Fn()>(f: T) { f() }\n}\n// fn commented(\n",
    );
    let want: BTreeSet<String> = ["plain", "helper"].into_iter().map(str::to_owned).collect();
    assert_eq!(names, want);
}
