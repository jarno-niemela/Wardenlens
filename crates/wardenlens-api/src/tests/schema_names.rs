//! #580: two Rust types named alike produce one `OpenAPI` component schema, and the later silently replaces
//! the earlier. The served document is a JSON object, so a collision cannot be seen in it afterwards; the check
//! therefore reads the source of every schema type. The scan walks `src/` (no hand-kept file list), reads each
//! `#[derive(..)]` as a whole attribute, and is cross-checked against the committed `docs/openapi.json` in both
//! directions and against an independent count of `ToSchema` tokens.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod adv;

/// The index just past the attribute that starts at `open` (`#[`), matching brackets and skipping string
/// literals, so a `)]` inside a string does not end it.
fn attr_end(src: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in src.get(open..)?.char_indices() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '[' | '(' | '{' => depth = depth.saturating_add(1),
            ']' | ')' | '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(open.saturating_add(i).saturating_add(1));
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

/// Whether `ToSchema` appears as a whole word (`ToSchemaLike` does not count; `utoipa::ToSchema` does).
fn has_to_schema(derive: &str) -> bool {
    derive
        .split(|c: char| !is_ident(c))
        .any(|w| w == "ToSchema")
}

/// Every whole `#[derive(..)]` attribute of `src`, in order.
fn derives(src: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(rel) = src.get(at..).and_then(|s| s.find("#[derive(")) {
        let open = at.saturating_add(rel);
        let Some(end) = attr_end(src, open) else {
            break;
        };
        out.push((open, end));
        at = end;
    }
    out
}

/// How many `ToSchema` tokens sit inside derive attributes: the count the item scan must agree with.
fn derive_token_count(src: &str) -> usize {
    derives(src)
        .into_iter()
        .filter_map(|(o, e)| src.get(o..e))
        .map(|d| {
            d.split(|c: char| !is_ident(c))
                .filter(|w| *w == "ToSchema")
                .count()
        })
        .sum()
}

/// The utoipa name from the arguments of one `#[schema(..)]` attribute: the value of the `as` key, path
/// segments joined by '.'.
fn schema_rename(attr: &str) -> Option<String> {
    let body = attr.strip_prefix("#[schema(")?.strip_suffix(")]")?;
    let mut args = Vec::new();
    let (mut depth, mut in_str, mut escaped, mut start) = (0usize, false, false, 0usize);
    for (i, c) in body.char_indices() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' | '{' => depth = depth.saturating_add(1),
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                args.push(body.get(start..i)?);
                start = i.saturating_add(1);
            }
            _ => {}
        }
    }
    args.push(body.get(start..)?);
    args.into_iter().find_map(|a| {
        let (key, value) = a.split_once('=')?;
        if key.trim() != "as" {
            return None;
        }
        let path: String = value.chars().filter(|c| !c.is_whitespace()).collect();
        let segs: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
        (!segs.is_empty()).then(|| segs.join("."))
    })
}

/// The component schema names declared in `src`, one entry per `ToSchema` item, with how often each occurs.
/// Any visibility is accepted; `#[schema(as = path::Name)]` renames the item the way utoipa does.
fn schema_names(src: &str) -> BTreeMap<String, usize> {
    let mut names = BTreeMap::new();
    for (open, end) in derives(src) {
        if !src.get(open..end).is_some_and(has_to_schema) {
            continue;
        }
        let mut renamed: Option<String> = None;
        let mut pos = end;
        let ident = loop {
            let Some(rest) = src.get(pos..) else {
                break None;
            };
            let trimmed = rest.trim_start();
            pos = pos.saturating_add(rest.len().saturating_sub(trimmed.len()));
            if trimmed.starts_with("//") {
                pos = pos.saturating_add(trimmed.find('\n').unwrap_or(trimmed.len()));
            } else if trimmed.starts_with("#[") {
                let Some(e) = attr_end(src, pos) else {
                    break None;
                };
                if let Some(r) = src.get(pos..e).and_then(schema_rename) {
                    renamed = Some(r);
                }
                pos = e;
            } else {
                let mut item = trimmed;
                if let Some(r) = item.strip_prefix("pub") {
                    item = r.trim_start();
                    if item.starts_with('(') {
                        let Some(close) = item.find(')') else {
                            break None;
                        };
                        item = item.get(close.saturating_add(1)..).unwrap_or_default();
                    }
                }
                let after = item
                    .trim_start()
                    .strip_prefix("struct ")
                    .or_else(|| item.trim_start().strip_prefix("enum "));
                break after.map(|a| {
                    a.trim_start()
                        .chars()
                        .take_while(|c| is_ident(*c))
                        .collect::<String>()
                });
            }
        };
        if let Some(ident) = ident {
            let n = names
                .entry(renamed.take().unwrap_or(ident))
                .or_insert(0usize);
            *n = n.saturating_add(1);
        }
    }
    names
}

fn duplicates(names: &BTreeMap<String, usize>) -> Vec<&str> {
    names
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(k, _)| k.as_str())
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        let ty = std::fs::symlink_metadata(&path).expect("meta").file_type();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if ty.is_dir() {
            if name != "tests" {
                walk(&path, out);
            }
        } else if ty.is_file() && path.extension().is_some_and(|e| e == "rs") && name != "tests.rs"
        {
            out.push(path);
        }
    }
}

/// Per file (relative to `src/`): the names scanned and the independent `ToSchema` token count.
fn crate_scan() -> BTreeMap<String, (BTreeMap<String, usize>, usize)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files
        .into_iter()
        .map(|f| {
            let src = std::fs::read_to_string(&f).expect("read");
            let rel = f
                .strip_prefix(&root)
                .expect("prefix")
                .to_string_lossy()
                .into_owned();
            (rel, (schema_names(&src), derive_token_count(&src)))
        })
        .collect()
}

fn all_names() -> BTreeMap<String, usize> {
    let mut all = BTreeMap::new();
    for (names, _) in crate_scan().into_values() {
        for (k, n) in names {
            let t = all.entry(k).or_insert(0usize);
            *t = t.saturating_add(n);
        }
    }
    all
}

#[test]
fn the_walk_finds_the_files_that_hold_schemas() {
    let scan = crate_scan();
    for f in [
        "cameras.rs",
        "error.rs",
        "recordings.rs",
        "routes.rs",
        "sessions.rs",
        "sessions/login.rs",
        "sessions/prefs.rs",
        "storage.rs",
    ] {
        let held = scan.get(f).map_or(0, |(n, _)| n.values().sum::<usize>());
        assert!(
            held > 0,
            "{f} not walked or holds no schema: {:?}",
            scan.keys()
        );
    }
    assert!(
        !scan
            .keys()
            .any(|k| k.starts_with("tests/") || k == "tests.rs"),
        "test trees are skipped"
    );
}

#[test]
fn no_two_schema_types_share_a_name() {
    let all = all_names();
    assert!(all.len() >= 20, "the scan found too little: {all:?}");
    assert_eq!(duplicates(&all), Vec::<&str>::new());
}

/// An independent count: every `ToSchema` token in a derive attribute is one scanned item, per file.
#[test]
fn every_to_schema_derive_is_one_scanned_item() {
    for (file, (names, tokens)) in crate_scan() {
        assert_eq!(names.values().sum::<usize>(), tokens, "{file}: {names:?}");
    }
}

/// The scan and the committed document (session routes included) name the same schemas, both directions: a
/// schema the scan missed, and a declared schema the document lacks (which would hide a clash).
#[test]
fn the_scan_matches_the_committed_document() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/openapi.json");
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("spec")).expect("json");
    let committed: BTreeSet<String> = doc["components"]["schemas"]
        .as_object()
        .expect("schemas")
        .keys()
        .cloned()
        .collect();
    let scanned: BTreeSet<String> = all_names().into_keys().collect();
    assert_eq!(
        committed.difference(&scanned).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "in the document, missed by the scan"
    );
    assert_eq!(
        scanned.difference(&committed).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "declared, absent from the document"
    );
    assert!(committed.contains("StorageTierDto") && committed.contains("TierDto"));
}

/// Mutation check of the scan itself, one row per shape.
#[test]
fn the_scan_detects_a_duplicate() {
    let two = |a: &str, b: &str| format!("{a}\n{b}\n");
    let tier = "#[derive(Debug, ToSchema)]\npub(crate) struct TierDto {}";
    let rows: [(&str, String, Vec<&str>); 9] = [
        (
            "plain duplicate with doc and attrs between",
            "#[derive(Debug, ToSchema)]\npub(crate) struct TierDto {}\n/// doc\n#[derive(Debug, Clone, ToSchema)]\n#[serde(rename_all = \"snake_case\")]\npub(crate) enum TierDto { A }\n".into(),
            vec!["TierDto"],
        ),
        (
            "wrapped derive",
            two(tier, "#[derive(\n    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, ToSchema,\n)]\npub(crate) enum TierDto {\n    Hot,\n}"),
            vec!["TierDto"],
        ),
        (
            "pub(super)",
            two(tier, "#[derive(ToSchema)]\npub(super) enum TierDto { A }"),
            vec!["TierDto"],
        ),
        (
            "pub(in crate::x)",
            two(tier, "#[derive(ToSchema)]\npub(in crate::x) struct TierDto {}"),
            vec!["TierDto"],
        ),
        (
            "duplicate across two files (summed)",
            two(tier, "#[derive(ToSchema)]\nstruct TierDto {}"),
            vec!["TierDto"],
        ),
        (
            "as=Foo clashes with Foo",
            "#[derive(ToSchema)]\n#[schema(as=Foo)]\nstruct A {}\n#[derive(ToSchema)]\nstruct Foo {}\n".into(),
            vec!["Foo"],
        ),
        (
            "as  =  Foo clashes with Foo",
            "#[derive(ToSchema)]\n#[schema(as  =  Foo)]\nstruct A {}\n#[derive(ToSchema)]\nstruct Foo {}\n".into(),
            vec!["Foo"],
        ),
        (
            "a dotted rename does not clash with the bare last segment",
            "#[derive(ToSchema)]\n#[schema(as = a::b::Other)]\nstruct A {}\n#[derive(ToSchema)]\nstruct Other {}\n".into(),
            vec![],
        ),
        (
            "text inside another argument is not a rename",
            "#[derive(ToSchema)]\n#[schema(example = \"has = x\")]\nstruct A {}\n#[derive(ToSchema)]\nstruct A2 {}\n#[derive(ToSchema)]\nstruct x {}\n".into(),
            vec![],
        ),
    ];
    for (what, src, want) in rows {
        let names = schema_names(&src);
        assert_eq!(duplicates(&names), want, "{what}: {names:?}");
        assert_eq!(
            names.values().sum::<usize>(),
            derive_token_count(&src),
            "{what}: count"
        );
    }
    let ex = schema_names("#[derive(ToSchema)]\n#[schema(example = \"has = x\")]\nstruct A {}\n");
    assert_eq!(ex.keys().collect::<Vec<_>>(), ["A"]);
    let dotted = schema_names("#[derive(ToSchema)]\n#[schema(as = a::b::Other)]\nstruct A {}\n");
    assert_eq!(dotted.keys().collect::<Vec<_>>(), ["a.b.Other"]);
    let unique = "#[derive(ToSchema)]\nstruct A {}\n#[derive(ToSchema)]\npub enum B { X }\n\
                  #[derive(Debug, ToSchemaLike)]\nstruct NotSchema {}\n";
    let names = schema_names(unique);
    assert_eq!(names.keys().collect::<Vec<_>>(), ["A", "B"]);
}
