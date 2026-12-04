//! Unit tests of `scripts`. What the JavaScript does is measured in Chrome by the planted tests (g) and
//! (h); these pin its shape: what is registered, what is injected, and the constructs #469 forbids.

use super::*;

fn ports(p: &[u16]) -> BTreeSet<u16> {
    p.iter().copied().collect()
}

#[test]
fn the_ports_marker_is_present_exactly_once() {
    assert_eq!(RTC_WRAPPER.matches(PORTS_START).count(), 1);
}

#[test]
fn no_ports_means_an_empty_allow_list() {
    let src = rtc_wrapper_source(&ports(&[]));
    assert!(
        src.contains("var PORTS = [];"),
        "{}",
        &src[..400.min(src.len())]
    );
}

#[test]
fn registered_ports_are_injected_as_numbers_in_order() {
    let src = rtc_wrapper_source(&ports(&[40000, 3478, 65535]));
    assert!(src.contains("var PORTS = [3478, 40000, 65535];"));
    assert!(!src.contains(PORTS_START), "the marker was not replaced");
}

#[test]
fn the_wrapper_is_a_plain_function_and_never_touches_the_local_description() {
    let src = rtc_wrapper_source(&ports(&[]));
    // #469: a plain function, not `class extends`; no setLocalDescription (mDNS multicast).
    assert!(src.contains("function RTCPeerConnection(config)"));
    assert!(!src.contains("class "), "a class");
    assert!(!src.contains(" extends "), "extends");
    assert!(!src.contains("setLocalDescription"));
}

#[test]
fn the_wrapper_replaces_every_way_to_the_original_constructor() {
    let src = rtc_wrapper_source(&ports(&[]));
    for needle in [
        "put(protoOf, 'constructor', RTCPeerConnection, false)",
        "put(G, 'RTCPeerConnection', RTCPeerConnection, false)",
        "put(G, 'webkitRTCPeerConnection', RTCPeerConnection, false)",
        "put(protoOf, 'setConfiguration', setConfiguration, true)",
        "put(protoOf, 'setRemoteDescription', setRemoteDescription, true)",
        "put(protoOf, 'addIceCandidate', addIceCandidate, true)",
    ] {
        assert!(src.contains(needle), "{needle}");
    }
    // The wrapper must not inherit from the original: that would hand it out through the prototype chain.
    assert!(!src.contains("setPrototypeOf"));
    assert!(!src.contains("__proto__"));
}

/// #469: "copy values once". Every property of an argument is read into a local exactly once; a second
/// read of the same property is what a getter that switches value defeats.
#[test]
fn each_argument_property_is_read_exactly_once() {
    let src = rtc_wrapper_source(&ports(&[]));
    for property in [
        "cfg.iceServers",
        "cfg.iceTransportPolicy",
        "cfg.bundlePolicy",
        "cfg.rtcpMuxPolicy",
        "cfg.iceCandidatePoolSize",
        "s.urls",
        "s.username",
        "s.credential",
        "desc.type",
        "desc.sdp",
        "cand.candidate",
        "cand.sdpMid",
        "cand.sdpMLineIndex",
        "cand.usernameFragment",
        "cand.address",
        "cand.port",
        "servers.length",
        "urls.length",
    ] {
        assert_eq!(
            src.matches(property).count(),
            1,
            "{property} is read more than once"
        );
    }
    assert_eq!(src.matches("servers[i]").count(), 1);
    assert_eq!(src.matches("urls[i]").count(), 1);
}

#[test]
fn the_wrapper_captures_what_it_uses_before_page_script_can_change_it() {
    let src = rtc_wrapper_source(&ports(&[]));
    for needle in [
        "var apply = Reflect.apply;",
        "var construct = Reflect.construct;",
        "var report = G.__wlReport;",
        "var charCodeAt = String.prototype.charCodeAt;",
    ] {
        assert!(src.contains(needle), "{needle}");
    }
    // No method is called on a page-reachable prototype by name inside the checks.
    for forbidden in [
        ".split(",
        ".indexOf(",
        ".slice(",
        ".test(",
        ".match(",
        ".replace(",
        ".trim(",
    ] {
        assert!(!src.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn the_reporter_listens_in_the_capture_phase_and_reports_through_the_binding() {
    let src = reporter_source();
    assert!(src.contains("addEventListener('securitypolicyviolation'"));
    assert!(src.contains("}, true);"), "capture phase");
    assert!(src.contains("__wlReport"));
    assert_eq!(BINDING, "__wlReport");
    assert!(src.contains("emitFields('csp'"));
}

#[test]
fn the_report_kinds_the_wrapper_and_reporter_send_are_the_ones_the_monitor_reads() {
    assert!(rtc_wrapper_source(&ports(&[])).contains("\"k\":\"rtc\""));
    assert!(reporter_source().contains("emitFields('csp'"));
}

/// **A lint guard, not the behavioural proof** (see below; the proof is `tests/adversary_470_r1.rs`).
///
/// Round 2 (adversary): everything the wrapper hands to Chrome is a null-prototype object or an array with
/// its own iterator, filled with `defineProperty`: never an object literal that inherits the page's
/// accessors from `Object.prototype`, never an index assignment or `push` that the page's setters on
/// `Array.prototype` can swallow.
#[test]
fn the_wrapper_builds_what_it_passes_on_without_touching_a_page_reachable_prototype() {
    let src = rtc_wrapper_source(&ports(&[]));
    assert!(src.contains("function obj() { return create(null); }"));
    assert!(src.contains("var iteratorSymbol = Symbol.iterator;"));
    for forbidden in [
        "out[n++]",
        "[n++]",
        ".push(",
        "out[i] =",
        "out[0] =",
        "copied[i] =",
        "entry.",
        "out.",
        "var out = {};",
        "var out = [];",
        "var entry = {",
    ] {
        assert!(!src.contains(forbidden), "{forbidden}");
    }
    for built in [
        "copyConfiguration",
        "copyDescription",
        "copyCandidate",
        "copyUrls",
        "pieces",
    ] {
        assert!(src.contains(&format!("function {built}(")), "{built}");
    }
    // Every object the copies return comes from `obj()`, every array from `arr()`.
    assert!(
        src.matches("= obj();").count() >= 5,
        "{}",
        src.matches("= obj();").count()
    );
    assert!(src.matches("= arr();").count() >= 3);
}

/// **A lint guard, not the behavioural proof**: it pins the shape of the source (what is captured, where
/// the listener is registered) so an edit that drops a defence is noticed without a browser. What the
/// reporter does against a hostile page is measured by `tests/adversary_470_r1.rs` and
/// `tests/adversary_470_r2.rs` in Chrome.
///
/// Round 2 (adversary minor): the CSP listener is on `window`, in the capture phase, and nothing is
/// registered before it; and the link watcher covers every way a link gets into the document.
#[test]
fn the_reporter_listens_on_window_first_and_watches_every_way_a_link_arrives() {
    let src = reporter_source();
    let csp = src
        .find("G.addEventListener('securitypolicyviolation'")
        .unwrap();
    for later in [
        "new MutationObserverCtor",
        "'DOMContentLoaded'",
        "G.addEventListener('load'",
    ] {
        if let Some(at) = src.find(later) {
            assert!(csp < at, "{later} is registered before the CSP listener");
        }
    }
    assert!(!src.contains("document.addEventListener('securitypolicyviolation'"));
    for rel in [
        "preconnect",
        "dns-prefetch",
        "prefetch",
        "preload",
        "modulepreload",
        "prerender",
    ] {
        assert!(src.contains(&format!("'{rel}'")), "{rel}");
    }
    for needle in [
        "new MutationObserverCtor",
        "attributeOldValue: true",
        "attributeFilter: ['rel', 'href']",
        "wrap('rel')",
        "wrap('href')",
        "'DOMContentLoaded'",
        "emitFields('link'",
    ] {
        assert!(src.contains(needle), "{needle}");
    }
}

/// Round 3 (adversary, security): neither script serialises an object (a page's `toJSON` would hide the
/// report) and both fall back to a fixed payload; the reporter reads events and nodes through captured
/// getters, not through properties the page can redefine. Also a lint guard.
#[test]
fn neither_script_serialises_an_object_and_both_have_a_fixed_fallback() {
    for src in [
        reporter_source().to_owned(),
        rtc_wrapper_source(&ports(&[])),
    ] {
        assert!(
            src.contains("{\"k\":\"report-failed\"}"),
            "no fixed fallback payload"
        );
        assert!(
            !src.contains("stringify({"),
            "an object literal is serialised"
        );
        assert!(!src.contains("quote({"), "an object literal is serialised");
    }
    let src = reporter_source();
    for captured in [
        "gViolated",
        "gBlocked",
        "gLocalName",
        "gNodeType",
        "gOrigin",
        "gAdded",
        "gOldValue",
        "lowerCase",
        "pageOrigin",
    ] {
        assert!(src.contains(&format!("var {captured} =")), "{captured}");
    }
    for forbidden in [
        ".violatedDirective",
        ".blockedURI",
        ".localName",
        ".nodeType",
        ".toLowerCase(",
    ] {
        let hits: Vec<&str> = src
            .lines()
            .filter(|l| l.contains(forbidden) && !l.trim_start().starts_with("//"))
            .collect();
        assert!(
            hits.is_empty(),
            "{forbidden} is read through a property the page can replace: {hits:?}"
        );
    }
    assert_eq!(
        src.matches("G.origin").count(),
        1,
        "the page origin is read once, at document start"
    );
}

/// A lint guard (not the behavioural proof, which is `a_page_that_poisons_object_prototype_get_*` in Chrome):
/// no property descriptor in either script is an object literal, which would inherit a page-defined
/// `Object.prototype.get`; they are all built by `desc` / `accessor` on a null-prototype object.
#[test]
fn no_descriptor_in_either_script_is_an_object_literal() {
    for (name, src) in [
        ("reporter", reporter_source().to_owned()),
        ("wrapper", rtc_wrapper_source(&ports(&[]))),
    ] {
        for line in src.lines().filter(|l| !l.trim_start().starts_with("//")) {
            if line.contains("defineProperty(") {
                assert!(
                    !line.contains("{ value:")
                        && !line.contains("{ get:")
                        && !line.contains("{ get ")
                        && !line.contains(", {"),
                    "{name}: a descriptor literal: {line}"
                );
            }
        }
        assert!(
            src.contains("function desc(value, writable, enumerable, configurable) {"),
            "{name}"
        );
        assert!(src.contains("var d = create(null);"), "{name}");
    }
}

/// A lint guard (the proof is `adv470r5_a_worker_of_a_removed_iframe_reaches_nobody` in Chrome): the reporter
/// watches the worker constructors, so a worker created and terminated in one task is still reported, and
/// denies the APIs that open network no layer sees.
#[test]
fn the_reporter_watches_the_worker_constructors_and_denies_the_unseen_network_apis() {
    let src = reporter_source();
    for needle in [
        "watch('Worker');",
        "watch('SharedWorker');",
        "deny('WebTransport');",
        "deny('fetchLater');",
    ] {
        assert!(src.contains(needle), "{needle}");
    }
    assert!(
        src.contains("construct(orig, arguments"),
        "a watched constructor must go through to the original"
    );
}

// ---- the clock and the random shim (#471): hygiene and shape ----

/// The page-reachable ways a script can be fooled: a method call on a page-reachable object by name, a
/// descriptor literal (it inherits a page-defined `Object.prototype.get`), the prototype chain.
const CLOCK_JS: &str = include_str!("clock.js");
const RANDOM_JS: &str = include_str!("random.js");

fn code_lines(src: &str) -> impl Iterator<Item = &str> {
    src.lines().filter(|l| !l.trim_start().starts_with("//"))
}

#[test]
fn neither_shim_calls_a_method_by_name_on_a_page_reachable_object_or_writes_a_descriptor_literal() {
    for (name, src) in [("clock.js", CLOCK_JS), ("random.js", RANDOM_JS)] {
        for line in code_lines(src) {
            for forbidden in [
                ".apply(",
                ".call(",
                ".bind(",
                "{ value:",
                "{ get:",
                "{ set:",
                "{ writable:",
                "{ configurable:",
                "setPrototypeOf",
                "__proto__",
                "Object.prototype",
                "class ",
                " extends ",
                "JSON.stringify",
                ".push(",
                ".join(",
                ".map(",
                ".forEach(",
                "...",
            ] {
                assert!(!line.contains(forbidden), "{name}: {forbidden} in {line:?}");
            }
        }
    }
}

#[test]
fn both_shims_capture_what_they_use_before_page_script_runs() {
    for needle in [
        "var apply = Reflect.apply;",
        "var construct = Reflect.construct;",
        "var defineProperty = Object.defineProperty;",
        "var gopd = Object.getOwnPropertyDescriptor;",
        "var create = Object.create;",
    ] {
        assert!(CLOCK_JS.contains(needle), "clock.js: {needle}");
        assert!(RANDOM_JS.contains(needle), "random.js: {needle}");
    }
    assert!(RANDOM_JS.contains("var imul = Math.imul;"));
}

#[test]
fn the_clock_replaces_every_way_to_the_original_constructors() {
    for needle in [
        "put(RealDate.prototype, 'constructor', Date);",
        "put(G, 'Date', Date);",
        "put(RealFile.prototype, 'constructor', File);",
        "put(G, 'File', File);",
        "Date.prototype = RealDate.prototype;",
        "File.prototype = RealFile.prototype;",
        "put(Date, 'now', now);",
        "put(dtfProto, 'formatToParts', formatToParts);",
        "tryDefine(dtfProto, 'format',",
        "tryDefine(perfProto, 'timeOrigin',",
        "tryDefine(TimingProto, tName,",
        "put(TimingProto, 'toJSON', timingToJSON);",
        "put(perfProto, 'toJSON', perfToJSON);",
        "tryDefine(DocProto, 'lastModified',",
    ] {
        assert!(CLOCK_JS.contains(needle), "{needle}");
    }
    // The replacements do not inherit from the originals: `Object.getPrototypeOf(Date)` must stay
    // `Function.prototype`.
    assert!(!CLOCK_JS.contains("setPrototypeOf"));
    // The original `now` is never called: the frozen one reads the variable.
    assert_eq!(CLOCK_JS.matches("RealDate.now").count(), 0);
}

#[test]
fn the_clock_is_run_again_to_move_it_and_never_installs_twice() {
    assert!(CLOCK_JS.contains("already.value(MS);"));
    assert!(CLOCK_JS.contains("defineProperty(G, SET, desc(set, false, false, false));"));
}

#[test]
fn the_random_shim_keeps_the_native_checks_and_replaces_the_three_sources() {
    for needle in [
        "put(Math, 'random', random, false);",
        "put(CryptoProto, 'getRandomValues', getRandomValues, true);",
        "put(CryptoProto, 'randomUUID', randomUUID, true);",
        "apply(realGetRandomValues, this, [array])",
        "apply(realRandomUUID, this, [])",
    ] {
        assert!(RANDOM_JS.contains(needle), "{needle}");
    }
    // `crypto.subtle` is not a source a page renders; nothing touches it.
    assert!(code_lines(RANDOM_JS).all(|l| !l.contains("subtle")));
}

#[test]
fn the_clock_and_the_shim_are_not_in_the_reporter_or_the_wrapper() {
    assert!(!REPORTER.contains("Symbol.for('wardenlens.clock.set')"));
    assert!(!RTC_WRAPPER.contains("Symbol.for('wardenlens.clock.set')"));
    assert!(!REPORTER.contains("imul"));
}
