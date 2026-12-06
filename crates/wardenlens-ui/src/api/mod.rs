//! The typed API client (ADR 0010 section 7).
//!
//! Requirement R1: the UI uses only the versioned API. Every operation is one row of [`ops::OPS`], whose paths are
//! the only API path strings in the crate; `tests/contract.rs` checks each row and each type against
//! `docs/openapi.json`, so a drift fails `cargo test` rather than review.

pub mod client;
pub mod ops;
pub mod resilience;
pub mod types;
