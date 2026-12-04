//! The scripts the harness registers in every document (ADR 0011 section 3 item 8, section 4): the
//! violation reporter and the WebRTC wrapper. They are **separate registrations** from the clock
//! ([`crate::clock`]) and the random shim: only the clock is ever replaced, so a replacement can never
//! drop the reporter.
//!
//! Registered with `Page.addScriptToEvaluateOnNewDocument`, they are not subject to the page's CSP and
//! run in every frame, including a same-origin `about:blank` frame the page script creates (M27).

use std::collections::BTreeSet;

/// The name of the binding the page-side scripts report through (`Runtime.addBinding`).
pub(crate) const BINDING: &str = "__wlReport";

const REPORTER: &str = include_str!("reporter.js");
const RTC_WRAPPER: &str = include_str!("rtc_wrapper.js");

/// The marker pair around the ports list in [`RTC_WRAPPER`].
const PORTS_START: &str = "/*PORTS*/[]/*END*/";

/// The `securitypolicyviolation` reporter.
pub(crate) fn reporter_source() -> &'static str {
    REPORTER
}

/// The WebRTC wrapper with the registered ICE ports (the allow-list is **empty by default**: with no
/// port, every `stun:`/`turn:` URL and every candidate is refused).
pub(crate) fn rtc_wrapper_source(ports: &BTreeSet<u16>) -> String {
    let list: Vec<String> = ports.iter().map(u16::to_string).collect();
    RTC_WRAPPER.replacen(PORTS_START, &format!("[{}]", list.join(", ")), 1)
}

#[cfg(test)]
#[path = "scripts_tests.rs"]
mod tests;
