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
    assert!(src.contains("k: 'csp'"));
}

#[test]
fn the_report_kinds_the_wrapper_and_reporter_send_are_the_ones_the_monitor_reads() {
    assert!(rtc_wrapper_source(&ports(&[])).contains("k: 'rtc'"));
    assert!(reporter_source().contains("k: 'csp'"));
}
