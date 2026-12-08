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
const PORT_IMPLS: [&str; 22] = [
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
    // A `{` inside the header is part of it (angle brackets, brackets, parentheses), never its end.
    "impl<T: Width<{ 2 - 1 }>> TokenStore for X<T> {}",
    "impl<T: Width<{ 2 - 1 }>> SegmentLister for X<T> {}",
    "impl<const N: usize = { 1 }> TokenStore for X<N> {}",
    "impl<T: Width<{ N < 2 }>> ts::TokenStore<{ 1 }> for X<T> {}",
    "impl TokenStore for X where [u8; { 1 }]: Sized {}",
    "impl TokenStore for [u8; { 1 }] {}",
    "impl<T> TokenStore for X<T> where T: Fn({ 1 }) -> u8 {}",
    // After an item that ends in a parenthesis, a comma or a colon of an attribute.
    "#[cfg(test)] impl TokenStore for X {}",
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
        // `impl Trait` in argument position (after `:`, `(`, `,`, `&`, `<`) is a type.
        "fn f(x: impl TokenStore) {}",
        "fn f(x:impl TokenStore<>) {}",
        "fn f(a: u8, x: impl SegmentLister) {}",
        "fn f(x: &impl TokenStore) {}",
        "fn f(x: &mut impl SegmentLister) {}",
        "fn f(x: Vec<impl TokenStore>) {}",
        "fn f(x: (impl TokenStore, u8)) {}",
        "fn f() -> Vec<impl TokenStore> { todo!() }",
        "trait T { fn f(x: impl TokenStore); fn g() -> impl SegmentLister; }",
        "fn implement(x: u8);",
    ] {
        assert_eq!(cli(text), None, "{text:?}");
    }
}

/// A header that cannot be parsed (a `;` or the end of the text before its `{`) and names a port or
/// the handle is refused, not skipped: an impl the scan cannot read is one it cannot vouch for.
#[test]
fn an_impl_header_that_cannot_be_parsed_is_refused() {
    rows(
        cli,
        &[
            ("impl TokenStore for X;", "cannot be parsed"),
            ("impl TokenStore for X", "cannot be parsed"),
            ("impl SegmentLister for X } {", "cannot be parsed"),
            ("impl From<u8> for SharedIndex;", "cannot be parsed"),
        ],
    );
}

/// The header cut is at the matching `{`: the body that follows is the impl's own.
#[test]
fn the_header_is_cut_at_the_brace_that_opens_the_body() {
    let code = code_only("impl<T: Width<{ 2 - 1 }>> TokenStore for X<T> { fn f() {} } fn g() {}");
    let found = port_impls(&code);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, "impl<T:Width<{2-1}>>TokenStoreforX<T>");
    assert_eq!(found[0].2, "{fnf(){}}");
    let code = code_only("impl X for [u8; { 1 }] where [u8; { 2 }]: Sized { }");
    assert_eq!(
        impl_headers(&code).first().map(|(_, h, _)| *h),
        Some("implXfor[u8;{1}]where[u8;{2}]:Sized")
    );
}

#[test]
fn a_shared_index_impl_with_a_braced_header_is_found() {
    for text in [
        "impl<T: Width<{ 2 - 1 }>> From<T> for SharedIndex {}",
        "impl From<[u8; { 1 }]> for SharedIndex {}",
    ] {
        assert!(
            cli(text).is_some_and(|m| m.contains("`SharedIndex`")),
            "{text:?}"
        );
    }
}

#[test]
fn a_file_loaded_by_include_or_a_cfg_attr_path_is_refused_in_every_cli_source() {
    let table: &[(&str, &str)] = &[
        ("include!(\"x.in\");", "`include!` is banned in"),
        (
            "include!(concat!(env!(\"OUT_DIR\"), \"/x.rs\"));",
            "`include!` is banned in",
        ),
        (
            "#[cfg_attr(all(), path = \"x.rs\")]\nmod wiring;",
            "a `cfg_attr` that sets a `path`",
        ),
        (
            "#[cfg_attr(unix, path = \"x.rs\")] mod m;",
            "a `cfg_attr` that sets a `path`",
        ),
        (
            "#[cfg_attr(all(not(x), any(y)), allow(unused), path = \"x.rs\")] mod m;",
            "a `cfg_attr` that sets a `path`",
        ),
    ];
    rows(cli, table);
    rows(wiring, table);
    for text in [
        "#[cfg_attr(test, derive(Debug))] struct S;",
        "#[cfg_attr(test, allow(unused))] fn f() {} #[doc = \"path = x\"] fn g() {}",
    ] {
        assert_eq!(cli(text), None, "{text:?}");
        assert_eq!(wiring(text), None, "{text:?}");
    }
}

/// A router builder of `wardenlens_api` is named outside `wiring/mod.rs` in no way: a call, an
/// import, a group import, a rename of the import or of the crate, a glob.
const ROUTER_USES: [&str; 8] = [
    "fn f() { wardenlens_api::router(a, b); }",
    "fn f() { wardenlens_api::router_with_sessions(s); }",
    "fn f() { ::wardenlens_api::router_with_sessions_unavailable(s); }",
    "use wardenlens_api::router_with_sessions as r;",
    "use wardenlens_api::{ClipSettings, router};",
    "use wardenlens_api::{ClipSettings, router_with_sessions as r, with_clips};",
    "use wardenlens_api as api;",
    "use wardenlens_api::*;",
];

#[test]
fn a_router_builder_is_refused_outside_wiring_mod_whatever_its_spelling() {
    for text in ROUTER_USES {
        let checks: [(&str, Check); 2] = [("cli", cli), ("wiring", wiring)];
        for (place, check) in checks {
            let got = check(text);
            assert!(
                got.as_deref()
                    .is_some_and(|m| m.contains("router builder outside wiring/mod.rs")),
                "{place}: {text:?}: {got:?}"
            );
        }
    }
    let other = |t: &str| message(&code_only(t), |c| check_other_source("wiring/x.rs", c));
    let index = |t: &str| message(&code_only(t), |c| check_no_router("wiring/index.rs", c));
    let cell = |t: &str| {
        message(&code_only(t), |c| {
            check_no_router("wiring/index/cell.rs", c);
        })
    };
    for text in ROUTER_USES {
        assert!(other(text).is_some(), "{text:?}");
        assert!(index(text).is_some(), "{text:?}");
        assert!(cell(text).is_some(), "{text:?}");
    }
    // Other uses of the crate are not routers.
    for text in [
        "use wardenlens_api::{ClipSettings, with_clips, with_event_socket};",
        "fn f() -> wardenlens_api::UiAssets { wardenlens_api::shutdown_channel() }",
        "use wardenlens_api::token::Token;",
    ] {
        assert_eq!(cli(text), None, "{text:?}");
        assert_eq!(wiring(text), None, "{text:?}");
    }
}

/// In `wiring/mod.rs` the two real calls are the whole count: an import, a group import or a
/// rename adds a use, however it is spelled.
#[test]
fn a_router_import_or_rename_in_wiring_mod_is_counted() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/mod.rs"))
        .unwrap();
    let check = |text: &str| message(&code_only(text), |c| check_router_store("wiring/mod.rs", c));
    assert_eq!(check(&src), None);
    for extra in [
        "use wardenlens_api::router_with_sessions as r;",
        "use wardenlens_api::{router_with_sessions as r, with_clips};",
        "use wardenlens_api::{router};",
        "use wardenlens_api as api;",
        "use wardenlens_api::*;",
    ] {
        let got = check(&format!("{src}\n{extra}"));
        assert!(
            got.as_deref()
                .is_some_and(|m| m.contains("a router built outside `build_router`")),
            "{extra:?}: {got:?}"
        );
    }
}

#[test]
fn a_port_impl_or_a_shared_index_impl_in_cell_rs_is_refused_with_its_message() {
    let cell = |extra: &str| {
        let src = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index/cell.rs"),
        )
        .unwrap();
        message(&format!("{src}\n{extra}"), |t| {
            check_cell_source("wiring/index/cell.rs", t);
        })
    };
    assert_eq!(cell(""), None, "the real cell.rs passes");
    for (extra, expected) in [
        ("impl TokenStore for Revalidated {}", "a port impl"),
        (
            "impl<T: Width<{ 2 - 1 }>> SegmentLister for R<T> {}",
            "a port impl",
        ),
        (
            "impl std::ops::Deref for SharedIndex { type Target = u8; }",
            "outside index.rs, auth.rs and events.rs",
        ),
        (
            "fn f() { wardenlens_api::router_with_sessions(s); }",
            "router builder outside wiring/mod.rs",
        ),
        ("use a::TokenStore as S;", "`TokenStoreas` in cell.rs"),
        ("use a::SharedIndex as S;", "`SharedIndexas` in cell.rs"),
    ] {
        let got = cell(extra);
        assert!(
            got.as_deref().is_some_and(|m| m.contains(expected)),
            "{extra:?}: {got:?}"
        );
    }
}

#[test]
fn a_router_builder_in_index_rs_is_refused() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring/index.rs"))
        .unwrap();
    let got = refusal(&format!(
        "{src}\nfn f() {{ wardenlens_api::router(a, b); }}"
    ));
    assert!(
        got.as_deref()
            .is_some_and(|m| m.contains("router builder outside wiring/mod.rs")),
        "{got:?}"
    );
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
    // A second fixture, only for its background handle: the storage loop `open_on` builds is
    // given its own index, never the one under test, so the flood below wedges the request path
    // alone and the loop is built but never ticked.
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

/// The `Sessions` each variant `build_router` takes: the cookie routes unavailable (the key could
/// not be loaded) and ready (`prepare` on a key loaded from a scratch index and a minimal config;
/// nothing is bound, the listener address only derives the allowed origins).
fn sessions(ready: bool, dir: &Path) -> crate::wiring::sessions::Sessions {
    if !ready {
        return crate::wiring::sessions::Sessions::Unavailable;
    }
    let mut raw = open_index(&dir.join("keys"));
    let key = crate::wiring::sessions::load_csrf_key(&mut raw);
    let config = wardenlens_core::config::Config::from_toml_str(
        "[api]\nlisten = \"127.0.0.1:1\"\n\
         [storage]\nhot_root = \"/srv/h\"\narchive_root = \"/srv/a\"\n\
         [database]\npath = \"/srv/s/index.db\"\n[secrets]\nkey_file = \"/srv/k/key\"\n",
    )
    .unwrap();
    let sessions =
        crate::wiring::sessions::prepare(&config, "127.0.0.1:1".parse().unwrap(), false, key);
    assert!(
        matches!(sessions, crate::wiring::sessions::Sessions::Ready(_)),
        "the fixture config prepares the cookie routes"
    );
    sessions
}

/// The router `build_router` builds for the token API, with each `Sessions` variant it takes: 20
/// unauthenticated-then-authenticated requests against a wedged index hold the 12 pre-auth permits
/// and no more, so the 4 reserved ones stay free (#420). A wrapper handed to the router as its
/// token store whose `find` takes the authenticated share (any spelling: a type, a macro, another
/// module) would never touch the pre-auth semaphore and would hold all 16 main permits.
///
/// The wait is on conditions, not time: the pre-auth semaphore reaching 0 available permits means
/// 12 lookups hold a pre-auth permit, so the other 8 are parked on it; nothing moves until the
/// lock is released, so the counts asserted after it are exact, not a sample.
///
/// Mutants and the assertion that kills each: the wrapper whose `find` takes the authenticated
/// share (`Caller::Authenticated`) leaves the pre-auth semaphore at 12, so the wait for 0 panics
/// on its hang guard; a wrapper that takes both shares fails `outstanding == 12` (or the same
/// wait); a router whose token lookups bypass the helper fails `peak >= 1` (nothing counted); a
/// permit leaked after the release fails the final `free_permits == 16`.
#[tokio::test]
async fn a_router_built_by_build_router_takes_the_pre_auth_share_for_token_lookups() {
    for ready in [false, true] {
        flood_router(ready).await;
    }
}

async fn flood_router(ready: bool) {
    let fx = Fixture::new(spin);
    let dir = tempfile::tempdir().unwrap();
    let files = request_files(dir.path(), &fx.index);
    let (_tx, rx) =
        tokio::sync::watch::channel(wardenlens_core::storage::StorageSnapshot::initial());
    let router = crate::wiring::build_router(
        None,
        sessions(ready, dir.path()),
        &fx.index,
        &Directory::new(Vec::new()),
        &Links::default(),
        &crate::wiring::status::Snapshots::new(rx),
        &files,
    );
    let served = Arc::new(serve(router).await);
    let held = fx.background.lock_background();
    let secret = fx.token.expose();
    let preauth = fx.index.cell.preauth_permits();
    let requests: Vec<_> = (0..20)
        .map(|_| {
            let (served, secret) = (Arc::clone(&served), secret.clone());
            tokio::spawn(
                async move { served.get("/api/v1/recordings?camera=cam-a", &secret).await },
            )
        })
        .collect();
    until("the pre-auth lookups wait for the lock", || {
        preauth.available_permits() == 0 && fx.outstanding() >= ADR_PREAUTH_PERMITS
    })
    .await;
    assert_eq!(
        preauth.available_permits(),
        0,
        "ready={ready}: the router's token lookups did not take the pre-auth share"
    );
    assert_eq!(
        fx.outstanding(),
        ADR_PREAUTH_PERMITS,
        "ready={ready}: the router's token lookups took more than the pre-auth share"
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
    assert_eq!(preauth.available_permits(), ADR_PREAUTH_PERMITS);
    let served = Arc::into_inner(served).expect("every request ended");
    served.stop().await;
}
