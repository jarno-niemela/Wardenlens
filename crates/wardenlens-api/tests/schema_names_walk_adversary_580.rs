//! Adversary #580 r1: an independent duplicate-schema-name check that does not depend on a hard-coded file
//! list or on one derive per line. It walks every `.rs` file under `src/`, reads each `#[derive(..)]` as a
//! whole attribute (rustfmt wraps long derive lists onto their own line), and names the item the way utoipa
//! does (`#[schema(as = a::B)]` is `a.B`). The committed `docs/openapi.json` (the full document, session routes
//! included) is cross-checked against the scan both ways by count.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::panic,
    reason = "test code"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        let ty = std::fs::symlink_metadata(&path)
            .expect("metadata")
            .file_type();
        if ty.is_dir() {
            rust_files(&path, out);
        } else if ty.is_file() && path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The body of the attribute that starts at `open` (the index of `#[`), up to its matching `]`.
fn attribute_body(src: &str, open: usize) -> Option<(&str, usize)> {
    let mut depth = 0usize;
    for (i, c) in src.get(open..)?.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    let end = open + i + 1;
                    return Some((src.get(open..end)?, end));
                }
            }
            _ => {}
        }
    }
    None
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Schema names declared in `src`, with multiplicity.
fn scan(src: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = 0usize;
    while let Some(rel) = src.get(at..).and_then(|s| s.find("#[derive(")) {
        let open = at + rel;
        let Some((derive, end)) = attribute_body(src, open) else {
            break;
        };
        at = end;
        let has = derive
            .split(|c: char| !is_ident(c))
            .any(|w| w == "ToSchema");
        if !has {
            continue;
        }
        // Walk the remaining attributes and doc comments of this item up to `struct` / `enum`.
        let mut rename: Option<String> = None;
        let mut pos = end;
        loop {
            let rest = src.get(pos..).unwrap();
            let trimmed = rest.trim_start();
            pos += rest.len() - trimmed.len();
            if trimmed.starts_with("///") || trimmed.starts_with("//") {
                pos += trimmed.find('\n').unwrap_or(trimmed.len());
                continue;
            }
            if trimmed.starts_with("#[") {
                let (attr, e) = attribute_body(src, pos).unwrap();
                if let Some(body) = attr.strip_prefix("#[schema(") {
                    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
                    for part in compact.trim_end_matches(")]").split(',') {
                        if let Some(path) = part.strip_prefix("as=") {
                            rename = Some(path.split("::").collect::<Vec<_>>().join("."));
                        }
                    }
                }
                pos = e;
                continue;
            }
            // Visibility, then the keyword.
            let mut item = trimmed;
            if let Some(r) = item.strip_prefix("pub") {
                item = r.trim_start();
                if item.starts_with('(') {
                    item = item
                        .get(item.find(')').unwrap() + 1..)
                        .unwrap()
                        .trim_start();
                }
            }
            let ident = item
                .strip_prefix("struct ")
                .or_else(|| item.strip_prefix("enum "))
                .unwrap_or_else(|| panic!("ToSchema derive not on a struct or enum: {item:.60}"));
            let ident: String = ident
                .trim_start()
                .chars()
                .take_while(|c| is_ident(*c))
                .collect();
            names.push(rename.take().unwrap_or(ident));
            break;
        }
    }
    names
}

fn crate_names() -> BTreeMap<String, Vec<String>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    files.sort();
    let mut all: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in files {
        let src = std::fs::read_to_string(&f).expect("read");
        // The PR's own scan test carries fabricated sources in string literals; skip test-only trees.
        let rel = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if rel.starts_with("tests/")
            || rel.contains("/tests/")
            || rel.ends_with("/tests.rs")
            || rel == "tests.rs"
        {
            continue;
        }
        for n in scan(&src) {
            all.entry(n).or_default().push(rel.clone());
        }
    }
    all
}

#[test]
fn adv580_no_two_schema_types_in_any_source_file_share_a_name() {
    let all = crate_names();
    let dups: Vec<_> = all.iter().filter(|(_, v)| v.len() > 1).collect();
    assert!(dups.is_empty(), "{dups:?}");
}

#[test]
fn adv580_the_walk_and_the_committed_document_name_the_same_schemas() {
    let all = crate_names();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("spec")).expect("json");
    let served: BTreeSet<String> = doc["components"]["schemas"]
        .as_object()
        .expect("schemas")
        .keys()
        .cloned()
        .collect();
    let scanned: BTreeSet<String> = all.keys().cloned().collect();
    // Both directions: a served schema the walk missed, and a declared schema the full document lacks
    // (which would hide a clash the served side cannot show).
    assert_eq!(served, scanned);
    assert!(scanned.contains("StorageTierDto") && scanned.contains("TierDto"));
}

#[test]
fn adv580_the_walk_scanner_sees_wrapped_and_renamed_clashes() {
    let wrapped = "#[derive(Debug, ToSchema)]\npub(crate) struct TierDto {}\n\
                   #[derive(\n    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,\n)]\n\
                   /// doc\n#[serde(rename_all = \"snake_case\")]\npub(super) enum TierDto {\n    Hot,\n}\n";
    assert_eq!(scan(wrapped), ["TierDto", "TierDto"]);
    let renamed = "#[derive(ToSchema)]\n#[schema(as = a::b::Other)]\nstruct A {}\n#[derive(utoipa::ToSchema)]\nstruct Other {}\n";
    assert_eq!(scan(renamed), ["a.b.Other", "Other"]);
    let not_schema = "#[derive(Debug, ToSchemaLike)]\nstruct A {}\n";
    assert_eq!(scan(not_schema), Vec::<String>::new());
}
