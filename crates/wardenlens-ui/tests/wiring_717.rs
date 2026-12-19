//! #717 (TEST-9): the wasm-only glue around the capabilities cache has no native runner, so each link of its chain is pinned
//! by text, as `wiring_647.rs` does for the tile session: (1) the timeout of a fetch **aborts** it, (2) a counted report wakes
//! the watchers of the document, (3) a watcher is called at once when the document is known and kept otherwise, (4) the live
//! grid takes the recap window from a watcher, so a retry that succeeds later reaches it, (5) the fetch goes through the
//! abortable transport. Each pin is a whole function (comments and whitespace aside).

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    clippy::string_slice,
    clippy::arithmetic_side_effects,
    clippy::panic,
    reason = "test code: a missing source file or function must fail the test loudly"
)]

use std::fs;
use std::path::Path;

fn squashed(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    fs::read_to_string(&path)
        .expect("a source file of this crate")
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .flat_map(str::chars)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// The text from `fn name(` to the `}` that closes its body.
fn function(text: &str, name: &str) -> String {
    let start = text
        .find(&format!("fn{name}"))
        .unwrap_or_else(|| panic!("fn {name} exists"));
    let open = start + text[start..].find('{').expect("a body");
    let mut depth = 0_usize;
    for (i, c) in text[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text[start..=open + i].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("fn {name} has no end");
}

#[test]
fn the_timeout_settles_then_aborts_the_fetch() {
    let f = function(&squashed("player.rs"), "start_capabilities_fetch(");
    // The timer's task: settle (so the aborted fetch's own report counts for nothing), then abort.
    assert!(
        f.contains("sleep_ms(CAPABILITIES_TIMEOUT_MS).await;settle(Err(Failure::Transient));ifletSome(controller)=&controller{controller.abort();}"),
        "{f}"
    );
    // The client's requests carry the controller's signal.
    assert!(
        f.contains("authed_client_abortable(session,controller.as_ref().map(web_sys::AbortController::signal),)"),
        "{f}"
    );
}

#[test]
fn a_counted_report_wakes_the_watchers() {
    let f = function(&squashed("player.rs"), "start_capabilities_fetch(");
    assert!(
        f.contains("ifcounted{tell_capabilities_watchers();}"),
        "{f}"
    );
}

#[test]
fn watchers_get_the_document_now_or_when_it_is_known() {
    let text = squashed("player.rs");
    assert_eq!(
        function(&text, "when_capabilities_known("),
        "fnwhen_capabilities_known(on_known:implFnOnce(Capabilities)+'static){ifletSome(known)=CAPABILITIES.with(|c|c.borrow().document()){on_known(known);return;}CAPABILITIES_WATCHERS.with(|w|{push_bounded(&mutw.borrow_mut(),Box::new(on_known),CAPABILITIES_WATCHERS_MAX,);});}"
    );
    assert_eq!(
        function(&text, "tell_capabilities_watchers("),
        "fntell_capabilities_watchers(){letSome(known)=CAPABILITIES.with(|c|c.borrow().document())else{return;};letwatchers=CAPABILITIES_WATCHERS.with(|w|std::mem::take(&mut*w.borrow_mut()));forwatcherinwatchers{watcher(known);}}"
    );
}

#[test]
fn the_live_grid_takes_the_recap_window_from_a_watcher() {
    let live = squashed("live.rs");
    let f = function(&live, "ask_capabilities_for_the_window(");
    // The grid registers for the document before it asks, and the watcher hands the window to the store (#618, #717). Since #724
    // that is one function, called once by the page with the signal that holds the recaps back until the first ask settles.
    let register = f
        .find("when_capabilities_known(move|known|{got.set(true);let_=store.try_update(|s|s.set_recap_window_secs(known.recap_window_secs));});")
        .unwrap_or_else(|| panic!("the watcher must set the window: {f}"));
    let ask = f
        .find("spawn_local(asyncmove{let_=page_capabilities(session).await;")
        .unwrap_or_else(|| panic!("the grid must ask: {f}"));
    assert!(
        register < ask,
        "the grid must register for the document before it asks"
    );
    assert!(
        live.contains("ask_capabilities_for_the_window(session,store,recap_ready);"),
        "the page must call it"
    );
}
