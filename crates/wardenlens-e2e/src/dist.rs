//! The real UI bundle (ADR 0010 section 4, ADR 0011 section 1): `<dist>/manifest.json` and the files it names,
//! read as the `wardenlens` binary's loader reads them, bounded by the sizes the manifest claims (which
//! `UiAssets::plan` has checked against the caps) and verified by `UiAssets::new`. `scripts/ui-build` writes
//! the directory; a missing bundle fails with the command that builds it, never a skip.

use std::fs;
use std::io::Read;
use std::path::Path;

use wardenlens_api::{MAX_MANIFEST_BYTES, UiAssets, UiFile};

use crate::error::Error;

fn fail(dist: &Path, what: &str) -> Error {
    Error::Router(format!(
        "the UI bundle in {}: {what}; build it with scripts/ui-build (or point WARDENLENS_UI_DIST at a built bundle)",
        crate::error::escape_controls(&dist.display().to_string())
    ))
}

/// Reads `path`, at most `size` bytes, and exactly `size` of them.
fn read_exact_size(dist: &Path, name: &str, size: u64) -> Result<Vec<u8>, Error> {
    let path = dist.join(name);
    let file = fs::File::open(&path).map_err(|e| {
        fail(
            dist,
            &format!("cannot open {}: {e}", crate::error::escape_controls(name)),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(size.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| {
            fail(
                dist,
                &format!("cannot read {}: {e}", crate::error::escape_controls(name)),
            )
        })?;
    if u64::try_from(bytes.len()) != Ok(size) {
        return Err(fail(
            dist,
            &format!(
                "{} is not the {size} bytes the manifest names",
                crate::error::escape_controls(name)
            ),
        ));
    }
    Ok(bytes)
}

/// Loads and verifies the bundle in `dist`.
///
/// # Errors
///
/// [`Error::Router`] naming the file and the cause.
pub fn load_ui_dist(dist: &Path) -> Result<UiAssets, Error> {
    let manifest_path = dist.join("manifest.json");
    let manifest_file = fs::File::open(&manifest_path)
        .map_err(|e| fail(dist, &format!("cannot open manifest.json: {e}")))?;
    let mut manifest = Vec::new();
    let cap = u64::try_from(MAX_MANIFEST_BYTES).unwrap_or(u64::MAX);
    manifest_file
        .take(cap.saturating_add(1))
        .read_to_end(&mut manifest)
        .map_err(|e| fail(dist, &format!("cannot read manifest.json: {e}")))?;
    let plan = UiAssets::plan(&manifest).map_err(|e| fail(dist, &format!("manifest.json: {e}")))?;
    let mut files = Vec::with_capacity(plan.len());
    for spec in plan {
        let raw = read_exact_size(dist, &spec.name, spec.size)?;
        let gzip = match spec.gzip_size {
            Some(size) => Some(read_exact_size(dist, &format!("{}.gz", spec.name), size)?),
            None => None,
        };
        files.push(UiFile {
            name: spec.name,
            raw: raw.into(),
            gzip: gzip.map(Into::into),
        });
    }
    UiAssets::new(&manifest, files).map_err(|e| fail(dist, &format!("{e}")))
}

/// The bundle at `$WARDENLENS_UI_DIST`, default `<workspace root>/target/ui/dist` (ADR 0011 section 1).
///
/// # Errors
///
/// [`Error::UiDistInGate`] (see `paths::ui_dist`); [`Error::Router`] as [`load_ui_dist`]; the errors of reading a non-UTF-8 `WARDENLENS_CHROME` or `PATH`.
pub fn load_default() -> Result<UiAssets, Error> {
    let env = crate::browser::env_from_os(std::env::vars_os())?;
    load_ui_dist(&crate::paths::ui_dist(&env)?)
}

#[cfg(test)]
#[path = "dist_tests.rs"]
mod tests;
