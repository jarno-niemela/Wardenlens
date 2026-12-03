//! The manifest schema of ADR 0010 section 4 and the in-memory bundle built from it.

use std::collections::HashMap;
use std::collections::HashSet;

use axum::body::Bytes;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Largest accepted `manifest.json`: 64 KiB.
pub const MAX_MANIFEST_BYTES: usize = 65_536;
/// Most entries a manifest may list.
pub const MAX_ENTRIES: usize = 64;
/// Largest single file, raw or gzip: 8 MiB.
pub const MAX_FILE_BYTES: u64 = 8_388_608;
/// Largest sum of every file, raw plus gzip: 32 MiB.
pub const MAX_TOTAL_BYTES: u64 = 33_554_432;
/// Longest accepted file name.
const MAX_NAME_BYTES: usize = 96;
/// The one name the index entry may have.
const INDEX_NAME: &str = "index.html";

/// Why a bundle was refused. Every variant names what was observed; names echoed from the
/// (untrusted) manifest are length-capped and escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UiAssetsError {
    /// The manifest is longer than [`MAX_MANIFEST_BYTES`].
    #[error("manifest is {len} bytes, over the {MAX_MANIFEST_BYTES} byte cap")]
    ManifestTooLarge {
        /// Observed length.
        len: usize,
    },
    /// The manifest is not valid UTF-8 JSON of the documented schema (unknown field, wrong
    /// type, duplicate field).
    #[error("manifest does not match the schema: {0}")]
    ManifestInvalid(String),
    /// `schema` is not `1`.
    #[error("manifest schema is {0}, expected 1")]
    UnsupportedSchema(u32),
    /// `index` is not `index.html` or no entry has that name.
    #[error("manifest index must be \"index.html\" and name one entry")]
    BadIndex,
    /// More entries than [`MAX_ENTRIES`].
    #[error("manifest lists {count} files, over the {MAX_ENTRIES} file cap")]
    TooManyFiles {
        /// Observed count.
        count: usize,
    },
    /// One file (raw or gzip) is over [`MAX_FILE_BYTES`].
    #[error("file {name:?} is {size} bytes, over the {MAX_FILE_BYTES} byte cap")]
    FileTooLarge {
        /// The manifest name.
        name: String,
        /// The size the manifest claims.
        size: u64,
    },
    /// The sum of every file is over [`MAX_TOTAL_BYTES`] (or overflowed).
    #[error("bundle is over the {MAX_TOTAL_BYTES} byte total cap")]
    TotalTooLarge,
    /// A file name breaks the pattern of section 4.
    #[error("file name {name:?} is not an allowed asset name")]
    BadName {
        /// The manifest name.
        name: String,
    },
    /// The extension has no content type in the fixed table.
    #[error("file {name:?} has an extension with no content type")]
    UnsupportedExtension {
        /// The manifest name.
        name: String,
    },
    /// The 16 hex digits in a hashed name differ from the start of its `sha256`.
    #[error("file {name:?}: name hash does not match its sha256")]
    NameHashMismatch {
        /// The manifest name.
        name: String,
    },
    /// A `gzip` object on a type that is not compressible (only html, js, wasm, css, svg).
    #[error("file {name:?} has a gzip variant but its type is not compressible")]
    GzipNotAllowed {
        /// The manifest name.
        name: String,
    },
    /// A digest field is not 64 lowercase hex digits.
    #[error("file {name:?}: digest is not 64 lowercase hex digits")]
    BadDigest {
        /// The manifest name (`openapi_sha256` for that field).
        name: String,
    },
    /// Two entries share a name.
    #[error("file {name:?} is listed twice")]
    DuplicateName {
        /// The manifest name.
        name: String,
    },
    /// The manifest lists a file the caller did not supply, or the gzip variant is missing.
    #[error("file {name:?} was not supplied")]
    MissingFile {
        /// The manifest name.
        name: String,
    },
    /// The caller supplied a file the manifest does not list, or a gzip variant it does not
    /// describe.
    #[error("file {name:?} is not in the manifest")]
    UnlistedFile {
        /// The supplied name.
        name: String,
    },
    /// The supplied bytes differ in length from the manifest.
    #[error("file {name:?} is {actual} bytes, the manifest says {expected}")]
    SizeMismatch {
        /// The manifest name.
        name: String,
        /// The manifest size.
        expected: u64,
        /// The supplied size.
        actual: usize,
    },
    /// The supplied bytes hash to something other than the manifest `sha256`.
    #[error("file {name:?} does not match its sha256")]
    HashMismatch {
        /// The manifest name.
        name: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    index: String,
    openapi_sha256: String,
    files: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    size: u64,
    sha256: String,
    gzip: Option<GzipEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GzipEntry {
    size: u64,
    sha256: String,
}

/// One file the caller read for the manifest entry of the same name.
#[derive(Debug, Clone)]
pub struct UiFile {
    /// The manifest name (a flat file name).
    pub name: String,
    /// The raw file.
    pub raw: Bytes,
    /// The `<name>.gz` file, when the manifest has a `gzip` object for the entry.
    pub gzip: Option<Bytes>,
}

/// One file the loader must read for a validated manifest (see [`UiAssets::plan`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiFileSpec {
    /// The manifest name, a flat asset name.
    pub name: String,
    /// The size the manifest claims for the raw file (at most 8 MiB).
    pub size: u64,
    /// The size of `<name>.gz`, when the manifest has a `gzip` object.
    pub gzip_size: Option<u64>,
}

/// A verified file, ready to serve.
#[derive(Debug, Clone)]
pub(crate) struct Asset {
    pub(crate) content_type: &'static str,
    pub(crate) raw: Bytes,
    pub(crate) gzip: Option<Bytes>,
}

/// The verified, immutable bundle. Built once by [`UiAssets::new`].
#[derive(Debug, Clone)]
pub struct UiAssets {
    index: Asset,
    /// Every entry except the index, by manifest name.
    hashed: HashMap<String, Asset>,
    /// The bundle id of ADR 0010 section 9 (16 lowercase hex digits).
    bundle_id: String,
}

impl UiAssets {
    /// Validates `manifest` (ADR 0010 section 4) against `files` and builds the bundle.
    ///
    /// The caps (entry count, each file against 8 MiB, then the `checked_add` sum against
    /// 32 MiB) are checked from the manifest `size` fields before any file is hashed. A bundle
    /// over a cap, or with any mismatch, is refused whole, never truncated.
    ///
    /// # Errors
    /// [`UiAssetsError`] names the first problem found.
    pub fn new(manifest: &[u8], files: Vec<UiFile>) -> Result<Self, UiAssetsError> {
        let manifest = validate(manifest)?;
        let bundle_id = bundle_id(&manifest.files);
        let mut supplied: HashMap<String, UiFile> = HashMap::new();
        for file in files {
            let name = file.name.clone();
            if supplied.insert(name.clone(), file).is_some() {
                return Err(UiAssetsError::DuplicateName { name: shown(&name) });
            }
        }
        let mut index = None;
        let mut hashed = HashMap::new();
        for entry in manifest.files {
            let file = supplied
                .remove(&entry.name)
                .ok_or_else(|| UiAssetsError::MissingFile {
                    name: shown(&entry.name),
                })?;
            let asset = verify(&entry, file)?;
            if entry.name == INDEX_NAME {
                index = Some(asset);
            } else {
                hashed.insert(entry.name, asset);
            }
        }
        if let Some(name) = supplied.into_keys().next() {
            return Err(UiAssetsError::UnlistedFile { name: shown(&name) });
        }
        let index = index.ok_or(UiAssetsError::BadIndex)?;
        Ok(Self {
            index,
            hashed,
            bundle_id,
        })
    }

    /// Validates `manifest` exactly as [`UiAssets::new`] does, without any file, and lists what
    /// the loader must read: the entry names and the sizes the manifest claims. Every name is a
    /// flat asset name (section 4), every size is within the caps, so the loader can read each
    /// file with `take(size + 1)` and refuse a longer one.
    ///
    /// # Errors
    /// [`UiAssetsError`] names the first problem found.
    pub fn plan(manifest: &[u8]) -> Result<Vec<UiFileSpec>, UiAssetsError> {
        Ok(validate(manifest)?
            .files
            .into_iter()
            .map(|e| UiFileSpec {
                name: e.name,
                size: e.size,
                gzip_size: e.gzip.map(|g| g.size),
            })
            .collect())
    }

    /// The bundle id (ADR 0010 section 9): the first 16 hex digits of the SHA-256 of the lines
    /// `<name> <sha256>\n` of every manifest entry except `index.html`, in manifest order. The
    /// session bootstrap carries it as `ui_bundle`.
    #[must_use]
    pub fn bundle_id(&self) -> &str {
        &self.bundle_id
    }

    /// The entry served for `/` and every client route.
    pub(crate) fn index(&self) -> &Asset {
        &self.index
    }

    /// A hashed asset by manifest name. Never the index: `/assets/index.html` is `404`.
    pub(crate) fn hashed(&self, name: &str) -> Option<&Asset> {
        self.hashed.get(name)
    }
}

/// The bundle id of a validated manifest (ADR 0010 section 9).
fn bundle_id(files: &[Entry]) -> String {
    let mut hasher = Sha256::new();
    for entry in files.iter().filter(|e| e.name != INDEX_NAME) {
        hasher.update(entry.name.as_bytes());
        hasher.update(b" ");
        hasher.update(entry.sha256.as_bytes());
        hasher.update(b"\n");
    }
    hex(&hasher.finalize()).chars().take(16).collect()
}

/// Everything about a manifest that needs no file: size, schema, caps, names, digests.
fn validate(manifest: &[u8]) -> Result<Manifest, UiAssetsError> {
    if manifest.len() > MAX_MANIFEST_BYTES {
        return Err(UiAssetsError::ManifestTooLarge {
            len: manifest.len(),
        });
    }
    let manifest: Manifest = serde_json::from_slice(manifest).map_err(|e| {
        // Only the category and position: serde's text can quote the input.
        UiAssetsError::ManifestInvalid(format!(
            "{:?} error at line {} column {}",
            e.classify(),
            e.line(),
            e.column()
        ))
    })?;
    if manifest.schema != 1 {
        return Err(UiAssetsError::UnsupportedSchema(manifest.schema));
    }
    if manifest.index != INDEX_NAME {
        return Err(UiAssetsError::BadIndex);
    }
    if manifest.files.len() > MAX_ENTRIES {
        return Err(UiAssetsError::TooManyFiles {
            count: manifest.files.len(),
        });
    }
    check_sizes(&manifest.files)?;
    if !is_digest(&manifest.openapi_sha256) {
        return Err(UiAssetsError::BadDigest {
            name: "openapi_sha256".to_owned(),
        });
    }
    let mut seen = HashSet::new();
    for entry in &manifest.files {
        check_entry(entry)?;
        if !seen.insert(entry.name.as_str()) {
            return Err(UiAssetsError::DuplicateName {
                name: shown(&entry.name),
            });
        }
    }
    if !seen.contains(INDEX_NAME) {
        return Err(UiAssetsError::BadIndex);
    }
    Ok(manifest)
}

/// Per-entry caps first, then the checked sum (ADR 0010 section 4).
fn check_sizes(files: &[Entry]) -> Result<(), UiAssetsError> {
    let mut total: u64 = 0;
    for entry in files {
        let sizes = std::iter::once(entry.size).chain(entry.gzip.as_ref().map(|g| g.size));
        for size in sizes {
            if size > MAX_FILE_BYTES {
                return Err(UiAssetsError::FileTooLarge {
                    name: shown(&entry.name),
                    size,
                });
            }
        }
    }
    for entry in files {
        let sizes = std::iter::once(entry.size).chain(entry.gzip.as_ref().map(|g| g.size));
        for size in sizes {
            total = total
                .checked_add(size)
                .filter(|t| *t <= MAX_TOTAL_BYTES)
                .ok_or(UiAssetsError::TotalTooLarge)?;
        }
    }
    Ok(())
}

fn check_entry(entry: &Entry) -> Result<(), UiAssetsError> {
    let bad_digest = || UiAssetsError::BadDigest {
        name: shown(&entry.name),
    };
    if !is_digest(&entry.sha256) || entry.gzip.as_ref().is_some_and(|g| !is_digest(&g.sha256)) {
        return Err(bad_digest());
    }
    let compressible = ["html", "js", "wasm", "css", "svg"];
    let ext = entry.name.rsplit_once('.').map_or("", |(_, e)| e);
    if entry.gzip.is_some() && !compressible.contains(&ext) {
        return Err(UiAssetsError::GzipNotAllowed {
            name: shown(&entry.name),
        });
    }
    if entry.name == INDEX_NAME {
        return Ok(());
    }
    let bad_name = || UiAssetsError::BadName {
        name: shown(&entry.name),
    };
    if entry.name.len() > MAX_NAME_BYTES || entry.name.matches('.').count() != 1 {
        return Err(bad_name());
    }
    let (stem, ext) = entry.name.split_once('.').ok_or_else(bad_name)?;
    let (prefix, hash) = stem.rsplit_once('-').ok_or_else(bad_name)?;
    let prefix_ok = !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !prefix_ok || hash.len() != 16 || !hash.bytes().all(is_lower_hex) {
        return Err(bad_name());
    }
    // `html` is in the content-type table for the index only; the name pattern excludes it.
    if ext == "html" || content_type(ext).is_none() {
        return Err(UiAssetsError::UnsupportedExtension {
            name: shown(&entry.name),
        });
    }
    if entry.sha256.get(..16) != Some(hash) {
        return Err(UiAssetsError::NameHashMismatch {
            name: shown(&entry.name),
        });
    }
    Ok(())
}

fn verify(entry: &Entry, file: UiFile) -> Result<Asset, UiAssetsError> {
    let ext = entry.name.rsplit_once('.').map_or("", |(_, e)| e);
    let content_type = content_type(ext).ok_or_else(|| UiAssetsError::UnsupportedExtension {
        name: shown(&entry.name),
    })?;
    check_bytes(&entry.name, entry.size, &entry.sha256, &file.raw)?;
    let gzip = match (&entry.gzip, file.gzip) {
        (Some(want), Some(bytes)) => {
            check_bytes(&entry.name, want.size, &want.sha256, &bytes)?;
            Some(bytes)
        }
        (Some(_), None) => {
            return Err(UiAssetsError::MissingFile {
                name: shown(&format!("{}.gz", entry.name)),
            });
        }
        (None, Some(_)) => {
            return Err(UiAssetsError::UnlistedFile {
                name: shown(&format!("{}.gz", entry.name)),
            });
        }
        (None, None) => None,
    };
    Ok(Asset {
        content_type,
        raw: file.raw,
        gzip,
    })
}

fn check_bytes(name: &str, size: u64, sha256: &str, bytes: &Bytes) -> Result<(), UiAssetsError> {
    if u64::try_from(bytes.len()) != Ok(size) {
        return Err(UiAssetsError::SizeMismatch {
            name: shown(name),
            expected: size,
            actual: bytes.len(),
        });
    }
    if hex(&Sha256::digest(bytes)) != sha256 {
        return Err(UiAssetsError::HashMismatch { name: shown(name) });
    }
    Ok(())
}

/// The fixed content-type table, keyed by extension (never taken from the manifest).
fn content_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/vnd.microsoft.icon",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(is_lower_hex)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        // Writing to a `String` cannot fail.
        write!(out, "{b:02x}").ok();
    }
    out
}

/// A manifest-supplied name, capped and escaped for an error message.
fn shown(name: &str) -> String {
    name.chars().take(MAX_NAME_BYTES).collect()
}
