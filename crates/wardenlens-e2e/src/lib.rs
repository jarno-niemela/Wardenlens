//! Dev-only browser and screenshot test harness (ADR 0011).
//!
//! # What is here
//!
//! - **Chrome** ([`Browser`], [`discover`], [`cdp`]): the host's headless Chrome, validated, launched with the
//!   committed argument list over a pipe and driven by an in-crate CDP client; one adopted page ([`Session`]).
//! - **The no-network layers** ([`Layers`], [`Report`], [`Violation`], [`IcePorts`]): the resolver rule and the
//!   scrubbed environment (in the launch), request interception, `webSocketCreated` logging, the CSP binding,
//!   `Page.windowOpen`, the target allow-list and the WebRTC wrapper, enabled by handlers on the CDP dispatcher
//!   task on **every** attached target. There is no switch that turns one off. [`Browser::check_layers`] (or
//!   [`Fixture::finish`]) fails a test whose page broke a rule, listing every entry; a test that wants to show
//!   that a block works registers the expected entry with [`Report::expect`].
//! - **The backend for pages** ([`World`], [`Server`], [`synthetic_bundle`], [`Fixture`]): the real
//!   `wardenlens-api` router over in-memory fakes, one router, listener, world and fake clock per test, at most
//!   [`E2E_BROWSERS`] Chromes at a time, planted pages served through a synthetic UI bundle so they get the
//!   production CSP.
//! - **Determinism** ([`Fixture::advance`], [`Fixture::run`]): the bundled Liberation fonts and the private
//!   fontconfig file that names only them, the page clock frozen at the fake clock's instant (`Date`,
//!   `Intl`, `Temporal.Now`, `performance.timeOrigin`, `File`) with the UTC and `en-US` overrides, the
//!   seeded `Math.random` and `crypto`, and a runner that always tears the browser down and then re-raises
//!   a panic of the test body.
//! - **Waits and the animation freeze** ([`Session::wait_for`], [`Session::set_view`], [`Session::freeze`],
//!   [`Session::capture_static`], [`Fixture::shot`]): conditions and animation frames, never sleeps. The
//!   combined re-wait before every screenshot (the readiness attribute removed before the Emulation calls, `K = 3`
//!   consecutive settled iterations, a step that changes nothing skips the removal), the requests in flight kept
//!   as a set keyed by request id with the long-lived routes excluded, the animations frozen in three layers
//!   with the SMIL and `animationsPaused` assertions at every shot, and the 12-frame stability check.
//! - **Baselines** ([`baseline`], [`compare`], [`dist`], [`Fixture::matrix`]): committed PNGs with one Chrome
//!   version sidecar each, the per-channel tolerance of 2 with no bad pixel, diff images under `<target>/e2e`,
//!   `WARDENLENS_BLESS=1` (refused in CI) and the ten-shot matrix of a page, over the real UI bundle.
//! - **Stand-ins** ([`listeners`]): loopback listeners (`127.0.0.2` is "a foreign host") that count what
//!   reaches them, and a plain-HTTP page server for the planted tests that need a page without a CSP.

#![cfg_attr(
    test,
    expect(
        clippy::arithmetic_side_effects,
        clippy::assert_is_empty,
        clippy::naive_bytecount,
        clippy::unchecked_time_subtraction,
        reason = "unit tests do plain arithmetic on small constants and assert on emptiness and NUL counts directly; the library code is held to all four"
    )
)]

mod args;
mod b64;
pub mod baseline;
mod baseline_audit;
mod baseline_io;
mod browser;
mod bundle;
pub mod cdp;
mod clock;
pub mod compare;
mod diag;
pub mod discover;
pub mod dist;
pub mod error;
mod events;
mod fixture;
mod fonts;
mod freeze;
mod inflight;
mod launch;
mod layers;
mod layout;
pub mod listeners;
mod live;
mod masks;
mod matrix;
mod monitor;
pub mod paths;
pub mod png;
mod policy;
mod procfs;
mod recordings;
mod report;
mod scripts;
mod server;
mod session;
mod targets;
#[cfg(test)]
mod testkit;
mod waits;
mod world;

pub use browser::{Browser, START_GUARD};
pub use bundle::{BundleFile, synthetic_bundle};
pub use events::{EventQuery, EventSeed};
pub use fixture::{BrowserPermit, Fixture};
pub use layers::{IcePorts, Layers};
pub use live::{FIXTURE_MP4, Fixture as VideoFixture, HubSnapshot, LiveHub, LiveRequest};
pub use masks::{NextWrite, SeededMask};
pub use matrix::report_blessed;
pub use recordings::{ClipRequest, Run, SEGMENT_MS, parse_utc_ms};
pub use report::{Report, Violation};
pub use server::{E2E_BROWSERS, Server};
pub use session::Session;
pub use waits::{MAX_WIDTH, Theme};
pub use world::{START_UNIX_MS, World, password, phc};

use std::time::Duration;

/// Pause between the polls of the bounded waits (the starting page, the teardown `/proc` scan).
pub(crate) const POLL: Duration = Duration::from_millis(50);
