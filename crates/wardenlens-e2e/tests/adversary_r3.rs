//! Adversary round 3 (#285).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns (clippy.toml in-tests allowances do not reach them)"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use wardenlens_e2e::{Browser, BrowserPermit, START_GUARD};

/// Every process (any owner) whose command line names `dir`, with the owner of its `/proc/<pid>`.
fn naming_any_owner(dir: &Path) -> Vec<(u32, u32, String)> {
    let needle = dir.to_str().unwrap().as_bytes().to_vec();
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if let Ok(raw) = std::fs::read(entry.path().join("cmdline"))
            && raw.windows(needle.len()).any(|w| w == needle.as_slice())
        {
            let head: String = String::from_utf8_lossy(&raw)
                .replace('\0', " ")
                .chars()
                .take(80)
                .collect();
            out.push((pid, meta.uid(), head));
        }
    }
    out
}

/// The teardown scan counts only processes whose `/proc/<pid>` is owned by our uid. A process that is
/// not dumpable shows as root-owned there although it runs as us. Every Chrome process that names the
/// browser directory must therefore show as ours, or the scan is blind to it.
#[tokio::test]
#[ignore = "needs Chrome"]
async fn adv3_every_chrome_process_naming_the_directory_is_visible_to_the_uid_filtered_scan() {
    tokio::time::timeout(START_GUARD.saturating_add(Duration::from_secs(60)), async {
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        let browser = Browser::launch_with_env(BrowserPermit::acquire().await.unwrap(), env)
            .await
            .unwrap();
        let dir = browser.dir().to_path_buf();
        // Let the page be live (a renderer exists), with a real round trip, not a sleep.
        let _v = browser.page().evaluate("1 + 1").await.unwrap();
        let naming = naming_any_owner(&dir);
        browser.teardown().await.unwrap();
        let after = naming_any_owner(&dir);
        assert!(after.is_empty(), "after teardown: {after:#?}");
        let foreign: Vec<_> = naming.iter().filter(|(_, u, _)| *u != uid).collect();
        assert!(
            foreign.is_empty(),
            "invisible to the scan: {foreign:#?} (all: {naming:#?})"
        );
    })
    .await
    .unwrap();
}

/// `TMPDIR` reached through a symlink: the teardown scan matches the directory path as the harness
/// spelled it. Every Chrome process that names the real directory must also name it in that spelling,
/// or the scan cannot see it.
#[tokio::test]
#[ignore = "needs Chrome"]
async fn adv3_a_symlinked_tmpdir_does_not_hide_chrome_processes_from_the_scan() {
    tokio::time::timeout(START_GUARD.saturating_add(Duration::from_secs(60)), async {
        let real = tempfile::Builder::new()
            .prefix("adv3real")
            .tempdir_in("/tmp")
            .unwrap();
        let link = real.path().with_extension("lnk");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        env.insert("TMPDIR".to_owned(), link.to_str().unwrap().to_owned());
        let browser = Browser::launch_with_env(BrowserPermit::acquire().await.unwrap(), env)
            .await
            .unwrap();
        let spelled = browser.dir().to_path_buf();
        let real_dir = real.path().join(spelled.file_name().unwrap());
        let _v = browser.page().evaluate("1 + 1").await.unwrap();
        let by_spelling: Vec<u32> = naming_any_owner(&spelled).iter().map(|p| p.0).collect();
        let by_real: Vec<u32> = naming_any_owner(&real_dir).iter().map(|p| p.0).collect();
        browser.teardown().await.unwrap();
        std::fs::remove_file(&link).unwrap();
        let hidden: Vec<_> = by_real
            .iter()
            .filter(|p| !by_spelling.contains(p))
            .collect();
        assert!(
            hidden.is_empty(),
            "named only by the real path: {hidden:?} (spelled: {by_spelling:?})"
        );
    })
    .await
    .unwrap();
}
