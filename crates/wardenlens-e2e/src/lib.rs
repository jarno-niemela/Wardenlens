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
pub mod cdp;
mod diag;
pub mod discover;
pub mod error;
mod launch;
mod layout;
pub mod paths;
mod procfs;
mod session;
mod targets;

pub use browser::Browser;
pub use session::Session;

use std::time::Duration;

/// Pause between the polls of the bounded waits (the starting page, the teardown `/proc` scan).
pub(crate) const POLL: Duration = Duration::from_millis(50);
