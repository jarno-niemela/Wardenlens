//! The live fMP4 route over the public API only (`router` + `with_live`), driven with `oneshot`
//! on tokio's paused clock (#301, #500; ADR 0008 sections 4, 7 and 8). One test crate, so the
//! shared fakes in `common/live.rs` are used by all of its modules and none of them is dead code.
//! Synthetic data only.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]

#[path = "../common/mod.rs"]
mod common;
#[path = "../common/live.rs"]
mod support;

mod adversary_301;
mod adversary_301_r2;
mod adversary_304;
mod adversary_304_r2;
mod adversary_304_r3;
mod adversary_395;
mod adversary_500;
mod adversary_522;
mod adversary_598;
mod budget_500;
mod c3_304;
mod capabilities_570;
mod capabilities_570_adv;
mod compose_308_r4;
