//! The typed API client (ADR 0010 section 7).
//!
//! Requirement R1: the UI uses only the versioned API. Every operation is one row of [`ops::OPS`], whose paths are
//! the only API path strings in the crate; `tests/contract.rs` checks each row and each type against
//! `docs/openapi.json`, so a drift fails `cargo test` rather than review.
//!
//! The paths stay inside this module (#649): `ops::Op::path` and `client::build_url` are visible only in `crate::api`,
//! and a page gets a URL for the browser to fetch only from [`urls`].

pub mod client;
pub mod ops;
pub mod resilience;
pub mod types;
pub mod urls;

/// The way tests outside `crate::api` read what the module keeps private. The pages exist only on `wasm32`, where
/// this module does not, so a page cannot name an API path even through it.
#[cfg(not(target_arch = "wasm32"))]
pub mod spec {
    use super::client::ApiError;
    use super::ops::{Op, OpPath};

    /// The path template of `op`.
    #[must_use]
    pub const fn path(op: &Op) -> &'static str {
        op.path.as_str()
    }

    /// A path template, for the operations a test fabricates.
    #[must_use]
    pub const fn op_path(template: &'static str) -> OpPath {
        OpPath::new(template)
    }

    /// See `client::build_url`.
    ///
    /// # Errors
    ///
    /// As `client::build_url`.
    pub fn build_url(
        op: &Op,
        path_params: &[(&str, &str)],
        query: &[(&str, &str)],
    ) -> Result<String, ApiError> {
        super::client::build_url(op, path_params, query)
    }
}
