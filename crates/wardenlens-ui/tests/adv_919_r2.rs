//! Adversarial test of #919, round 2: a request that is not a `GET` keeps its real `Origin` only through `web.rs`
//! `send_fetch`, which sets the referrer policy. Any other request built in the page sources must be a fixed `GET`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::fs;
use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn every_request_is_a_fixed_get_or_sets_the_referrer_policy() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut found = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            !text.to_ascii_lowercase().contains("beacon("),
            "{}: a beacon takes the policy of the page",
            file.display()
        );
        for (_, rest) in text
            .match_indices("RequestInit::new()")
            .map(|(i, m)| (i, text.get(i + m.len()..).unwrap()))
        {
            let body = rest.split_once("\n}").unwrap().0;
            let policy = body.contains(".set_referrer_policy(ReferrerPolicy::SameOrigin);");
            let get =
                body.contains(".set_method(\"GET\");") && body.matches(".set_method(").count() == 1;
            assert!(policy || get, "{}: {body}", file.display());
            found.push((
                file.file_name().unwrap().to_str().unwrap().to_owned(),
                policy,
            ));
        }
    }
    found.sort();
    assert_eq!(
        found,
        [("player.rs".to_owned(), false), ("web.rs".to_owned(), true)]
    );
}
