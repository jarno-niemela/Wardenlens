//! Loads the UI bundle at start-up (ADR 0010 section 5, task #289).
//!
//! Every file is opened through [`RootDir`] (`openat2` with `RESOLVE_BENEATH` and no symlinks,
//! regular files only, ADR 0005 section 3), and `ui.assets_dir` itself is opened with `O_NOFOLLOW`.
//! The manifest is read with a cap, validated by `UiAssets::plan` (names, counts, per-file and
//! total caps) before any other file is touched, and every file is read through
//! `take(size + 1)` so a file longer than its manifest entry is refused, never truncated.
//! A bundle that cannot be loaded logs exactly one error line carrying a fixed reason code
//! (no path, no name, no byte from the directory, SEC-6) and the service runs without a UI:
//! recording and the API never stop.

use std::future::Future;
use std::io::Read as _;
use std::path::Path;

use axum::body::Bytes;
use wardenlens_api::{MAX_MANIFEST_BYTES, UiAssets, UiAssetsError, UiFile};
use wardenlens_fsutil::RootDir;
use wardenlens_ingest::CancelToken;

/// The manifest file name inside `ui.assets_dir`.
const MANIFEST: &str = "manifest.json";

/// What a loaded bundle holds, for the one info line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Summary {
    /// Manifest entries.
    pub(super) files: usize,
    /// Bytes read, raw plus gzip.
    pub(super) bytes: u64,
}

/// Why the bundle was refused. No variant carries a path, a name or file content.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum UiLoadError {
    /// `ui.assets_dir` could not be opened as a directory (missing, a symlink, not a directory).
    #[error("the assets directory cannot be opened")]
    Dir,
    /// `manifest.json` could not be opened or read (missing, a symlink, not a regular file).
    #[error("the manifest cannot be read")]
    ManifestUnreadable,
    /// A listed file could not be opened or read (missing, a symlink, not a regular file).
    #[error("a listed file cannot be read")]
    FileUnreadable,
    /// The manifest or the files failed validation; the code is fixed per kind of failure.
    #[error("the bundle failed validation: {0}")]
    Invalid(&'static str),
}

impl UiLoadError {
    /// The fixed reason code that is logged.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Dir => "assets_dir_unreadable",
            Self::ManifestUnreadable => "manifest_unreadable",
            Self::FileUnreadable => "file_unreadable",
            Self::Invalid(code) => code,
        }
    }
}

/// A fixed code per validation failure. Exhaustive, so a new [`UiAssetsError`] variant must be
/// given a code here; the error's own text can echo manifest names, so it is never logged.
fn invalid_code(e: &UiAssetsError) -> &'static str {
    match e {
        UiAssetsError::ManifestTooLarge { .. } => "manifest_too_large",
        UiAssetsError::ManifestInvalid(_) => "manifest_invalid",
        UiAssetsError::UnsupportedSchema(_) => "manifest_schema",
        UiAssetsError::BadIndex => "manifest_index",
        UiAssetsError::TooManyFiles { .. } => "too_many_files",
        UiAssetsError::FileTooLarge { .. } => "file_too_large",
        UiAssetsError::TotalTooLarge => "bundle_too_large",
        UiAssetsError::BadName { .. } => "bad_file_name",
        UiAssetsError::UnsupportedExtension { .. } => "bad_file_extension",
        UiAssetsError::NameHashMismatch { .. } => "name_hash_mismatch",
        UiAssetsError::GzipNotAllowed { .. } => "gzip_not_allowed",
        UiAssetsError::BadDigest { .. } => "bad_digest",
        UiAssetsError::DuplicateName { .. } => "duplicate_name",
        UiAssetsError::MissingFile { .. } => "missing_file",
        UiAssetsError::UnlistedFile { .. } => "unlisted_file",
        UiAssetsError::SizeMismatch { .. } => "file_size_mismatch",
        UiAssetsError::HashMismatch { .. } => "file_hash_mismatch",
    }
}

/// Reads at most `size + 1` bytes from `reader`: one byte past `size` is enough for the caller
/// to see that the source is longer than its manifest entry, and nothing more is ever asked of
/// a source that is longer (a huge or endless file).
fn read_capped(reader: impl std::io::Read, size: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(size.saturating_add(1)).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Reads the regular file `name` (one flat component) under `root`. At most `size + 1` bytes are
/// ever read, so a file longer than its entry arrives one byte too long and `UiAssets::new`
/// refuses it (`SizeMismatch`), never truncated.
fn read_exact_size(root: &RootDir, name: &str, size: u64) -> Result<Bytes, UiLoadError> {
    let opened = root
        .open_read(&[name])
        .map_err(|_| UiLoadError::FileUnreadable)?;
    let buf = read_capped(opened.file, size).map_err(|_| UiLoadError::FileUnreadable)?;
    Ok(Bytes::from(buf))
}

/// Loads and verifies the bundle in `dir`. Blocking: run it on the blocking pool.
pub(super) fn load(dir: &Path) -> Result<(UiAssets, Summary), UiLoadError> {
    let root = RootDir::open(dir).map_err(|_| UiLoadError::Dir)?;
    let manifest = {
        let opened = root
            .open_read(&[MANIFEST])
            .map_err(|_| UiLoadError::ManifestUnreadable)?;
        // One byte over the cap is read, so `UiAssets::plan` sees an over-long manifest and
        // refuses it; never more than that is read.
        let cap = u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX);
        read_capped(opened.file, cap).map_err(|_| UiLoadError::ManifestUnreadable)?
    };
    // Caps, names and digests are checked here, from the manifest alone, before any other file
    // is opened. Every size is at most `MAX_FILE_BYTES` and the sum is within the total cap.
    let plan = UiAssets::plan(&manifest).map_err(|e| UiLoadError::Invalid(invalid_code(&e)))?;
    let mut files = Vec::with_capacity(plan.len());
    let mut bytes: u64 = 0;
    for spec in &plan {
        let raw = read_exact_size(&root, &spec.name, spec.size)?;
        let gzip = match spec.gzip_size {
            Some(size) => Some(read_exact_size(&root, &format!("{}.gz", spec.name), size)?),
            None => None,
        };
        let held = raw
            .len()
            .saturating_add(gzip.as_ref().map_or(0, Bytes::len));
        bytes = bytes.saturating_add(u64::try_from(held).unwrap_or(u64::MAX));
        files.push(UiFile {
            name: spec.name.clone(),
            raw,
            gzip,
        });
    }
    let summary = Summary {
        files: files.len(),
        bytes,
    };
    let assets =
        UiAssets::new(&manifest, files).map_err(|e| UiLoadError::Invalid(invalid_code(&e)))?;
    Ok((assets, summary))
}

/// Races `load` against the stop signal, so a load that stalls (a hung mount) can never delay
/// shutdown. When the signal wins the service runs without a UI until it stops.
pub(super) async fn load_unless_stopped(
    stop: &CancelToken,
    load: impl Future<Output = Option<UiAssets>>,
) -> Option<UiAssets> {
    tokio::select! {
        biased;
        () = stop.cancelled() => {
            tracing::info!("stopped during the UI bundle load");
            None
        }
        loaded = load => loaded,
    }
}

/// The bundle for `serve`: `None` when `ui.assets_dir` is unset or the bundle was refused. Logs
/// one line either way and never fails the service.
pub(super) async fn load_for_serve(dir: Option<&Path>) -> Option<UiAssets> {
    let Some(dir) = dir else {
        tracing::info!("ui.assets_dir is not set; serving the API without a UI");
        return None;
    };
    let dir = dir.to_owned();
    let loaded = tokio::task::spawn_blocking(move || load(&dir)).await;
    match loaded {
        Ok(Ok((assets, summary))) => {
            tracing::info!(
                files = summary.files,
                bytes = summary.bytes,
                "UI bundle loaded"
            );
            Some(assets)
        }
        Ok(Err(e)) => {
            tracing::error!(
                reason = e.code(),
                "UI bundle refused; serving the API without a UI"
            );
            None
        }
        Err(_) => {
            tracing::error!(
                reason = "load_task_failed",
                "UI bundle refused; serving the API without a UI"
            );
            None
        }
    }
}

#[cfg(test)]
pub(in crate::wiring) mod tests;
