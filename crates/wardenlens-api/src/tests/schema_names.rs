//! #580: two Rust types named alike produce one `OpenAPI` component schema, and the later silently replaces
//! the earlier. The served document is a JSON object, so a collision cannot be seen in it afterwards; the check
//! therefore reads the source of the schema types and the served document is used to cross-check the scan.

use std::collections::{BTreeMap, BTreeSet};

/// The component schema names declared in `src`, one entry per `ToSchema` item, with how often each occurs.
/// A `#[schema(as = path::Name)]` attribute renames the item, as utoipa does.
fn schema_names(src: &str) -> BTreeMap<String, usize> {
    let mut names = BTreeMap::new();
    let mut lines = src.lines();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        if !(t.starts_with("#[derive(") && t.contains("ToSchema")) {
            continue;
        }
        let mut renamed: Option<String> = None;
        for next in lines.by_ref() {
            let n = next.trim_start();
            if let Some(rest) = n.strip_prefix("#[schema(") {
                if let Some(at) = rest.find("as =") {
                    let path = rest[at.saturating_add(4)..]
                        .split([',', ')'])
                        .next()
                        .unwrap_or_default()
                        .trim();
                    renamed = path.rsplit("::").next().map(str::to_owned);
                }
                continue;
            }
            let item = n
                .strip_prefix("pub(crate) ")
                .or_else(|| n.strip_prefix("pub "))
                .unwrap_or(n);
            let ident = item
                .strip_prefix("struct ")
                .or_else(|| item.strip_prefix("enum "));
            if let Some(rest) = ident {
                let ident: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                let n = names
                    .entry(renamed.take().unwrap_or(ident))
                    .or_insert(0usize);
                *n = n.saturating_add(1);
                break;
            }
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

/// Every source file of the crate that can declare a schema, read at compile time.
const SOURCES: &[&str] = &[
    include_str!("../cameras.rs"),
    include_str!("../error.rs"),
    include_str!("../recordings.rs"),
    include_str!("../routes.rs"),
    include_str!("../sessions.rs"),
    include_str!("../sessions/login.rs"),
    include_str!("../sessions/prefs.rs"),
    include_str!("../storage.rs"),
];

fn all_names() -> BTreeMap<String, usize> {
    let mut all = BTreeMap::new();
    for src in SOURCES {
        for (k, n) in schema_names(src) {
            let t = all.entry(k).or_insert(0usize);
            *t = t.saturating_add(n);
        }
    }
    all
}

#[test]
fn no_two_schema_types_share_a_name() {
    let all = all_names();
    assert!(all.len() >= 20, "the scan found too little: {all:?}");
    assert_eq!(duplicates(&all), Vec::<&str>::new());
}

/// Mutation check of the scan itself: it must see a duplicate, a renamed duplicate and a plain unique set.
#[test]
fn the_scan_detects_a_duplicate() {
    let dup = "#[derive(Debug, ToSchema)]\npub(crate) struct TierDto {}\n\
               /// doc\n#[derive(Debug, Clone, ToSchema)]\n#[serde(rename_all = \"snake_case\")]\npub(crate) enum TierDto { A }\n";
    assert_eq!(duplicates(&schema_names(dup)), ["TierDto"]);
    let renamed = "#[derive(ToSchema)]\n#[schema(as = a::b::Other)]\nstruct A {}\n\
                   #[derive(ToSchema)]\nstruct Other {}\n";
    assert_eq!(duplicates(&schema_names(renamed)), ["Other"]);
    let unique = "#[derive(ToSchema)]\nstruct A {}\n#[derive(ToSchema)]\npub enum B { X }\n\
                  #[derive(Debug)]\nstruct NotSchema {}\n";
    let names = schema_names(unique);
    assert_eq!(names.keys().collect::<Vec<_>>(), ["A", "B"]);
    assert_eq!(duplicates(&names), Vec::<&str>::new());
}

/// The scan covers the served document: a schema in the document that the scan missed (a new file not in
/// `SOURCES`, an unparsed attribute) fails here. The test router does not mount the session routes, so the
/// scan may name more schemas than this document holds.
#[tokio::test]
async fn the_scan_matches_the_served_document() {
    let e = super::recordings::env();
    let resp = e.get("/api/v1/openapi.json", None).await;
    let doc: serde_json::Value =
        serde_json::from_str(&super::body_string(resp).await).expect("json");
    let served: BTreeSet<String> = doc["components"]["schemas"]
        .as_object()
        .expect("schemas")
        .keys()
        .cloned()
        .collect();
    let scanned: BTreeSet<String> = all_names().into_keys().collect();
    let missed: Vec<_> = served.difference(&scanned).collect();
    assert!(missed.is_empty(), "{missed:?}");
    assert!(served.contains("StorageTierDto"));
}
