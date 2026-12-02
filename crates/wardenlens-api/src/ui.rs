//! The web UI as served by the API router (ADR 0010 sections 4 and 5, task #288).
//!
//! [`UiAssets`] is an immutable in-memory bundle built by the caller from the bundle's
//! `manifest.json` and the file bytes. This crate never touches the filesystem (ADR 0004
//! section 8): loading is the composition root's job (#289). UI paths are public; they carry
//! no data. Everything under `/api/` is the existing authenticated API.

mod assets;
mod routing;
mod serve;

pub use assets::{
    MAX_ENTRIES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_TOTAL_BYTES, UiAssets, UiAssetsError,
    UiFile, UiFileSpec,
};
pub(crate) use routing::{Route, route};
pub(crate) use serve::serve;

#[cfg(test)]
mod tests;
