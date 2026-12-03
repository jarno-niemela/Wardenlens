//! Dev-only browser and screenshot test harness (ADR 0011).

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
mod browser;
mod bundle;
pub mod cdp;
mod diag;
pub mod discover;
pub mod error;
mod fixture;
mod launch;
mod layers;
mod layout;
pub mod listeners;
mod monitor;
pub mod paths;
mod policy;
mod procfs;
mod report;
mod scripts;
mod server;
mod session;
mod targets;
#[cfg(test)]
mod testkit;
mod world;

pub use browser::Browser;
pub use bundle::{BundleFile, synthetic_bundle};
pub use fixture::{BrowserPermit, Fixture};
pub use layers::{IcePorts, Layers};
pub use report::{Report, Violation};
pub use server::{E2E_BROWSERS, Server};
pub use session::Session;
pub use world::{START_UNIX_MS, World, password, phc};

use std::time::Duration;

/// Pause between the polls of the bounded waits (the starting page, the teardown `/proc` scan).
pub(crate) const POLL: Duration = Duration::from_millis(50);
