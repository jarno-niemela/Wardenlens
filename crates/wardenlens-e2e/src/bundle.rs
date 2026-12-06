//! A synthetic UI bundle for planted and fixture pages (ADR 0011 section 4): a real
//! [`UiAssets`](wardenlens_api::UiAssets) built per test router from an `index.html` and hashed scripts, so
//! the planted page gets the **same CSP and headers as a real page** (the router adds them), without
//! touching the real bundle. Under the production CSP a page cannot carry an inline script, so the
//! planted behaviour is a script file the index refers to.

use std::fmt::Write as _;

use serde_json::json;
use sha2::{Digest as _, Sha256};
use wardenlens_api::{UiAssets, UiFile};

use crate::error::Error;

/// The lower-case hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(
        String::with_capacity(bytes.len().saturating_mul(2)),
        |mut out, b| {
            // Writing to a String cannot fail.
            let _ok = write!(out, "{b:02x}");
            out
        },
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The asset name of a file: `<stem>-<first 16 hex digits of its sha256>.<ext>` (the pattern of ADR 0010
/// section 4; the stem is lower-case letters, digits and `_`).
pub(crate) fn asset_name(stem: &str, ext: &str, bytes: &[u8]) -> String {
    let digest = sha256_hex(bytes);
    let short = digest.get(..16).unwrap_or_default();
    format!("{stem}-{short}.{ext}")
}

/// One file of a synthetic bundle: `(stem, extension, bytes)`, served as `/assets/<stem>-<hash>.<ext>`.
/// The extension must be one of the router's content-type table (`js`, `wasm`, `css`, `svg`, `png`, ...).
pub type BundleFile<'a> = (&'a str, &'a str, &'a [u8]);

/// Builds the bundle from `files`; `index` receives their URL paths, in order, and returns the
/// `index.html` that refers to them.
///
/// # Errors
///
/// [`Error::Router`] naming why the router's own validation refused the bundle (a stem that does not
/// match the asset-name pattern, a duplicate).
pub fn synthetic_bundle(
    index: impl FnOnce(&[String]) -> String,
    files: &[BundleFile<'_>],
) -> Result<UiAssets, Error> {
    let names: Vec<String> = files
        .iter()
        .map(|(stem, ext, bytes)| asset_name(stem, ext, bytes))
        .collect();
    let paths: Vec<String> = names.iter().map(|n| format!("/assets/{n}")).collect();
    let index_html = index(&paths);

    let mut entries = vec![json!({
        "name": "index.html",
        "size": index_html.len(),
        "sha256": sha256_hex(index_html.as_bytes()),
    })];
    let mut supplied = vec![UiFile {
        name: "index.html".to_owned(),
        raw: index_html.into_bytes().into(),
        gzip: None,
    }];
    for (name, (_stem, _ext, bytes)) in names.iter().zip(files) {
        entries.push(json!({
            "name": name,
            "size": bytes.len(),
            "sha256": sha256_hex(bytes),
        }));
        supplied.push(UiFile {
            name: name.clone(),
            raw: bytes.to_vec().into(),
            gzip: None,
        });
    }
    let manifest = json!({
        "schema": 1,
        "index": "index.html",
        "openapi_sha256": sha256_hex(b"synthetic openapi document"),
        "files": entries,
    });
    let manifest =
        serde_json::to_vec(&manifest).map_err(|e| Error::Router(format!("the manifest: {e}")))?;
    UiAssets::new(&manifest, supplied)
        .map_err(|e| Error::Router(format!("the synthetic UI bundle: {e}")))
}

/// The built UI bundle (`scripts/ui-build` writes it to `target/ui/dist`, see [`crate::paths::ui_dist`]) as the
/// [`UiAssets`] the product serves: the manifest and every file it names, validated by the router's own loader. The page
/// then runs the real wasm application under the production CSP and headers.
///
/// # Errors
///
/// [`Error::Router`] naming what is missing (run `scripts/ui-build` first) or what the loader refused.
pub fn real_bundle(dist: &std::path::Path) -> Result<UiAssets, Error> {
    let fail = |what: String| Error::Router(format!("the UI bundle in {}: {what}", dist.display()));
    let manifest = std::fs::read(dist.join("manifest.json"))
        .map_err(|e| fail(format!("manifest.json: {e} (run scripts/ui-build)")))?;
    let plan = UiAssets::plan(&manifest).map_err(|e| fail(e.to_string()))?;
    let mut files = Vec::with_capacity(plan.len());
    for spec in plan {
        let read =
            |name: &str| std::fs::read(dist.join(name)).map_err(|e| fail(format!("{name}: {e}")));
        let raw = read(&spec.name)?;
        let gzip = match spec.gzip_size {
            Some(_) => Some(read(&format!("{}.gz", spec.name))?),
            None => None,
        };
        files.push(UiFile {
            name: spec.name,
            raw: raw.into(),
            gzip: gzip.map(Into::into),
        });
    }
    UiAssets::new(&manifest, files).map_err(|e| fail(e.to_string()))
}

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
