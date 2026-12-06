//! #509 round 4: the rows that break each clause added to the scan in this round, each with the
//! message the scan must refuse with (so a variant refused for another reason does not count),
//! and the behavioural test that closes the wrapper class without listing its spellings.

use super::ticket_509::refusal;
use super::*;

/// The panic message of `check` on `arg`, or `None` when it accepts.
fn message<F>(arg: &str, check: F) -> Option<String>
where
    F: FnOnce(&str) + std::panic::UnwindSafe,
{
    let arg = arg.to_owned();
    let err = std::panic::catch_unwind(move || check(&arg)).err()?;
    Some(
        err.downcast_ref::<String>()
            .cloned()
            .or_else(|| err.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default(),
    )
}

type Check = fn(&str) -> Option<String>;

fn cli(text: &str) -> Option<String> {
    message(&code_only(text), |c| check_cli_source("src/x.rs", c))
}

fn wiring(text: &str) -> Option<String> {
    message(&code_only(text), |c| check_other_source("wiring/x.rs", c))
}

fn rows(check: Check, table: &[(&str, &str)]) {
    for (text, expected) in table {
        let got = check(text);
        assert!(
            got.as_deref().is_some_and(|m| m.contains(expected)),
            "{text:?}: expected a refusal with {expected:?}, got {got:?}"
        );
    }
}

/// A port impl is found by the last segment of the trait's path, whatever surrounds it (TEST-9:
/// the table is the enumeration of what may follow or precede the name).
const PORT_IMPLS: [&str; 14] = [
    "impl TokenStore for X {}",
    "impl TokenStore<> for X {}",
    "impl TokenStore<A> for X {}",
    "impl<T> TokenStore for T {}",
    "impl<T: Fn() -> u8> TokenStore<> for T {}",
    "impl<T: Into<Vec<u8>>> TokenStore for T {}",
    "impl wardenlens_core::token_store::TokenStore for X {}",
    "impl ::wardenlens_core::token_store::TokenStore<> for X {}",
    "impl TokenStore for X where X: Send {}",
    "impl TokenStore for crate::wiring::SharedIndex {}",
    "impl SegmentLister for X {}",
    "impl SegmentLister<> for X {}",
    "impl<T> storage::SegmentLister<T> for X where T: Send {}",
    "pub(crate) struct S; impl ts::TokenStore for S {}",
];

#[test]
fn a_port_impl_is_refused_whatever_follows_or_precedes_the_trait_name() {
    let checks: [(&str, Check); 2] = [("cli", cli), ("wiring", wiring)];
    for text in PORT_IMPLS {
        for (place, check) in checks {
            let got = check(text);
            assert!(
                got.as_deref().is_some_and(|m| m.contains("port")),
                "{place}: {text:?} was not refused as a port impl: {got:?}"
            );
        }
    }
}

/// Other traits, the error type, and the port as a type or a bound are not port impls.
#[test]
fn an_impl_that_does_not_implement_a_port_is_not_refused_as_one() {
    for text in [
        "impl From<X> for TokenStoreError {}",
        "impl TokenStoreError for X {}",
        "impl Other for TokenStore {}",
        "impl<T: TokenStore> Other for Wrapper<T> {}",
        "impl X { fn f() -> impl TokenStore { todo!() } }",
        "impl fmt::Display for SegmentListerName {}",
    ] {
        assert_eq!(cli(text), None, "{text:?}");
    }
}

#[test]
fn a_port_trait_renamed_or_a_macro_or_a_raw_identifier_is_refused_in_every_cli_source() {
    rows(
        cli,
        &[
            ("use a::TokenStore as Store;", "`TokenStoreas`"),
            ("use a::{SegmentLister as L};", "`SegmentListeras`"),
            ("use a::SharedIndex as S;", "`SharedIndexas`"),
            (
                "macro_rules! m { () => {}; }",
                "`macro_rules!` is banned in the CLI",
            ),
            ("fn r#try() {}", "`r#` is banned in the CLI"),
            (
                "#[path = \"x.rs\"]\nmod m;",
                "`#[path` is banned in the CLI",
            ),
        ],
    );
    // A macro, a raw identifier and a rename inside a string or a comment are not code.
    assert_eq!(
        cli(
            "// macro_rules! r# TokenStore as\nconst S: &str = \"macro_rules! r#\"; const R: &str = r#\"r#\"#;"
        ),
        None
    );
}

/// Every spelling of a test module needs `#[cfg(test)]`; the rows with it pass.
#[test]
fn every_test_module_in_a_cli_source_needs_cfg_test() {
    rows(
        cli,
        &[
            ("mod tests;", "`modtests;`"),
            ("mod tests { fn f() {} }", "`modtests{`"),
            ("pub(crate) mod tests { mod store; }", "`modtests{`"),
            ("pub(super) mod tests;", "`modtests;`"),
            ("pub(in crate::wiring) mod tests;", "`modtests;`"),
            ("pub mod tests {}", "`modtests{`"),
            ("#[cfg(not(test))] mod tests;", "`modtests;`"),
            ("#[cfg(test)] fn f() {} mod tests {}", "`modtests{`"),
            ("#[cfg(any(test, unix))] mod tests {}", "`modtests{`"),
            ("#[expect(unused)] mod tests {}", "`modtests{`"),
        ],
    );
    let gate = |code: &str| message(&code_only(code), |c| check_test_mods("src/x.rs", c));
    assert!(
        gate("mod r#tests;").is_some_and(|m| m.contains("`modr#tests`")),
        "a raw `mod r#tests;`"
    );
    for text in [
        "#[cfg(test)] mod tests;",
        "#[cfg(test)] mod tests { fn f() {} }",
        "#[cfg(test)] pub(super) mod tests {}",
        "#[cfg(test)] #[expect(unused, reason = \"x\")] mod tests;",
        "#[expect(unused, reason = \"x [y]\")] #[cfg(test)] pub(in crate::wiring) mod tests;",
        "#[cfg(test)]\n#[path_free]\nmod tests;",
        "mod not_tests;",
    ] {
        assert_eq!(gate(text), None, "{text:?}");
    }
}

/// `type` and `mod` items with a visibility prefix are items too (index.rs).
#[test]
fn a_visibility_prefixed_type_or_inline_module_in_index_rs_is_refused() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs"))
        .unwrap();
    for (extra, expected) in [
        ("\ntype A = u8;", "a `type` alias"),
        ("\npub type A = u8;", "a `type` alias"),
        ("\npub(crate) type A = u8;", "a `type` alias"),
        ("\npub(super) type A = SharedIndex;", "a `type` alias"),
        ("\npub(in crate::wiring) type A = u8;", "a `type` alias"),
        ("\nmod m {}", "an inline module"),
        ("\npub mod m {}", "an inline module"),
        (
            "\npub(crate) mod m { pub(crate) mod n; }",
            "an inline module",
        ),
        ("\npub(super) mod m {}", "an inline module"),
    ] {
        let got = refusal(&format!("{src}{extra}"));
        assert!(
            got.as_deref().is_some_and(|m| m.contains(expected)),
            "{extra:?}: {got:?}"
        );
    }
    assert_eq!(refusal(&src), None);
}

#[test]
fn cli_sources_skips_only_the_top_level_wiring_directory_and_test_files() {
    let dir = tempfile::tempdir().unwrap();
    for rel in [
        "wiring/skipped.rs",
        "a.rs",
        "commands/wiring/found.rs",
        "commands/tests.rs",
        "commands/tests/skipped.rs",
        "commands/b.rs",
    ] {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "fn f() {}").unwrap();
    }
    let mut found = Vec::new();
    cli_sources(dir.path(), &mut found);
    let mut names: Vec<_> = found
        .iter()
        .map(|(p, _)| {
            p.strip_prefix(&dir.path().display().to_string())
                .unwrap()
                .to_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["/a.rs", "/commands/b.rs", "/commands/wiring/found.rs"]
    );
}

/// The token-store line of `build_router`: each variant is refused with its own message.
#[test]
fn the_token_store_line_of_build_router_is_pinned() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/mod.rs"))
        .unwrap();
    let check = |text: &str| message(&code_only(text), |c| check_router_store("wiring/mod.rs", c));
    assert_eq!(check(&src), None, "the real source passes");
    let line = "let (store, recordings) = (Arc::new(index.clone()), index.clone());";
    let swap = |from: &str, to: &str| {
        assert!(src.contains(from), "fixture: {from:?}");
        src.replacen(from, to, 1)
    };
    let router = "wardenlens_api::router_with_sessions(";
    rows(
        |t| message(&code_only(t), |c| check_router_store("wiring/mod.rs", c)),
        &[
            (
                &swap(
                    line,
                    "let (store, recordings) = (Arc::new(Revalidated(index.clone())), index.clone());",
                ),
                "not its pinned form",
            ),
            (
                &swap(
                    line,
                    "let (store, recordings) = (Arc::new(index.clone()), index.clone());\n    let store = Arc::new(Revalidated(index.clone()));",
                ),
                "`store` is used only by",
            ),
            (
                &swap(
                    "Arc::clone(&store),\n        directory.clone(),\n        links.clone(),\n        snapshots.clone(),\n        recordings.clone(),\n        files.clone(),\n        ports,",
                    "Arc::new(Revalidated(index.clone())),\n        directory.clone(),\n        links.clone(),\n        snapshots.clone(),\n        recordings.clone(),\n        files.clone(),\n        ports,",
                ),
                "`store` is used only by",
            ),
            (
                &swap(
                    "    index: &SharedIndex,\n    directory",
                    "    index: &Revalidated,\n    directory",
                ),
                "does not take the `SharedIndex`",
            ),
            (
                &format!("{src}\nfn other() {{ {router} }}"),
                "`router_with_sessions(` count",
            ),
            (
                &format!("{src}\nfn other() {{ wardenlens_api::router(a, b); }}"),
                "a router built outside `build_router`",
            ),
            (
                &format!("{src}\nfn build_router() {{}}"),
                "`build_router` is defined once",
            ),
        ],
    );
}

// ---- the behaviour: the built router's pre-auth lookup takes the pre-auth share ----

/// The request-path files `build_router` takes, on two empty directories (loopback and the temp
/// dir only; the storage loop is built but never ticked).
fn request_files(dir: &Path, index: &SharedIndex) -> wardenlens_storage::RequestFiles {
    let (hot, archive) = (dir.join("hot"), dir.join("archive"));
    fs::create_dir_all(&hot).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let cfg = wardenlens_storage::StorageConfig::new(
        hot.clone(),
        archive,
        wardenlens_core::storage::Policy::default(),
    )
    .with_allow_same_filesystem(true);
    let root = wardenlens_fsutil::RootDir::open(&hot).unwrap();
    let background = Fixture::new(spin).background;
    wardenlens_storage::Storage::open_on(
        root,
        cfg,
        background,
        wardenlens_storage::StatvfsUsage,
        Arc::new(index.clone()),
    )
    .unwrap()
    .1
}

/// The router `build_router` builds for the token API: 20 unauthenticated-then-authenticated
/// requests against a wedged index hold the 12 pre-auth permits and no more, so the 4 reserved
/// ones stay free (#420). A wrapper handed to the router as its token store whose `find` takes the
/// authenticated share (any spelling: a type, a macro, another module) would hold all 16.
#[tokio::test]
async fn a_router_built_by_build_router_takes_the_pre_auth_share_for_token_lookups() {
    let fx = Fixture::new(spin);
    let dir = tempfile::tempdir().unwrap();
    let files = request_files(dir.path(), &fx.index);
    let (_tx, rx) =
        tokio::sync::watch::channel(wardenlens_core::storage::StorageSnapshot::initial());
    let router = crate::wiring::build_router(
        None,
        crate::wiring::sessions::Sessions::Unavailable,
        &fx.index,
        &Directory::new(Vec::new()),
        &Links::default(),
        &crate::wiring::status::Snapshots::new(rx),
        &files,
    );
    let served = Arc::new(serve(router).await);
    let held = fx.background.lock_background();
    let secret = fx.token.expose();
    let requests: Vec<_> = (0..20)
        .map(|_| {
            let (served, secret) = (Arc::clone(&served), secret.clone());
            tokio::spawn(
                async move { served.get("/api/v1/recordings?camera=cam-a", &secret).await },
            )
        })
        .collect();
    until("the pre-auth lookups wait for the lock", || {
        fx.outstanding() >= ADR_PREAUTH_PERMITS
    })
    .await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        fx.outstanding(),
        ADR_PREAUTH_PERMITS,
        "the router's token lookups took more than the pre-auth share"
    );
    assert_eq!(fx.peak(), ADR_PREAUTH_PERMITS, "while the lock is held");
    assert_eq!(fx.free_permits(), ADR_AUTH_RESERVE, "4 permits stay free");
    drop(held);
    for r in requests {
        let (status, _) = tokio::time::timeout(HANG, r).await.unwrap().unwrap();
        assert!(status == 200 || status == 503, "{status}");
    }
    until("everything ends", || fx.outstanding() == 0).await;
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    let served = Arc::into_inner(served).expect("every request ended");
    served.stop().await;
}
