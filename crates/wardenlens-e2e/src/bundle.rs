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

/// The asset name of a script: `<stem>-<first 16 hex digits of its sha256>.js` (the pattern of ADR 0010
/// section 4; the stem is lower-case letters, digits and `_`).
pub(crate) fn asset_name(stem: &str, source: &str) -> String {
    let digest = sha256_hex(source.as_bytes());
    let short = digest.get(..16).unwrap_or_default();
    format!("{stem}-{short}.js")
}

/// Builds the bundle: `scripts` are `(stem, source)` pairs served as `/assets/<stem>-<hash>.js`;
/// `index` receives their URL paths, in order, and returns the `index.html` that refers to them.
///
/// # Errors
///
/// [`Error::Router`] naming why the router's own validation refused the bundle (a stem that does not
/// match the asset-name pattern, a duplicate).
pub fn synthetic_bundle(
    index: impl FnOnce(&[String]) -> String,
    scripts: &[(&str, &str)],
) -> Result<UiAssets, Error> {
    let names: Vec<String> = scripts
        .iter()
        .map(|(stem, source)| asset_name(stem, source))
        .collect();
    let paths: Vec<String> = names.iter().map(|n| format!("/assets/{n}")).collect();
    let index_html = index(&paths);

    let mut entries = vec![json!({
        "name": "index.html",
        "size": index_html.len(),
        "sha256": sha256_hex(index_html.as_bytes()),
    })];
    let mut files = vec![UiFile {
        name: "index.html".to_owned(),
        raw: index_html.into_bytes().into(),
        gzip: None,
    }];
    for (name, (_stem, source)) in names.iter().zip(scripts) {
        entries.push(json!({
            "name": name,
            "size": source.len(),
            "sha256": sha256_hex(source.as_bytes()),
        }));
        files.push(UiFile {
            name: name.clone(),
            raw: source.as_bytes().to_vec().into(),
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
    UiAssets::new(&manifest, files)
        .map_err(|e| Error::Router(format!("the synthetic UI bundle: {e}")))
}

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
