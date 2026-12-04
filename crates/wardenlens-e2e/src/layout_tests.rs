//! Unit tests of `layout`.

use super::*;
use std::os::unix::fs::symlink;

fn me() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn own_start() -> u64 {
    procfs::start_time(std::process::id()).unwrap()
}

/// Makes `<base>/<name>` with an optional `harness.pid` line.
fn entry(base: &Path, name: &str, pid_line: Option<&str>) -> PathBuf {
    let d = base.join(name);
    fs::create_dir(&d).unwrap();
    if let Some(line) = pid_line {
        fs::write(d.join("harness.pid"), line).unwrap();
    }
    d
}

fn set_age(dir: &Path, age: Duration) {
    let f = File::open(dir).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

// ---- base and socket arithmetic ----

#[test]
fn base_is_the_temp_dir_up_to_34_bytes_and_tmp_beyond() {
    let at_34 = format!("/{}", "a".repeat(33));
    assert_eq!(at_34.len(), 34);
    assert_eq!(choose_base(Path::new(&at_34)), Path::new(&at_34));
    let at_35 = format!("/{}", "a".repeat(34));
    assert_eq!(choose_base(Path::new(&at_35)), Path::new("/tmp"));
    assert_eq!(choose_base(Path::new("/tmp")), Path::new("/tmp"));
    // An empty or relative temp dir is resolved against the working directory, which the socket cap cannot bound.
    for t in ["", ".", "tmp", "./x", "x/y"] {
        assert_eq!(choose_base(Path::new(t)), Path::new("/tmp"), "{t:?}");
    }
}

#[test]
fn base_falls_back_for_a_non_utf8_temp_dir() {
    use std::os::unix::ffi::OsStrExt;
    let p = Path::new(std::ffi::OsStr::from_bytes(b"/t\xffp"));
    assert_eq!(choose_base(p), Path::new("/tmp"));
}

/// Chrome creates `<TMPDIR>/<prefix><XXXXXX>/SingletonSocket`.
fn socket_path_len(tmpdir: &str, prefix_len: usize) -> usize {
    tmpdir.len() + 1 + prefix_len + 6 + 1 + "SingletonSocket".len()
}

#[test]
fn socket_path_fits_sun_path_for_the_longest_base_pid_and_prefix() {
    const SUN_PATH_MAX: usize = 107; // 108 including the NUL
    const CHROMIUM_PREFIX: &str = "org.chromium.Chromium."; // from the source, unmeasured
    assert_eq!(CHROMIUM_PREFIX.len(), 22);
    let base = format!("/{}", "b".repeat(MAX_BASE_LEN - 1));
    let tmpdir = format!("{base}/{DIR_PREFIX}4194304-abcdefgh/tmp");
    assert_eq!(
        socket_path_len(&tmpdir, CHROMIUM_PREFIX.len()),
        SUN_PATH_MAX
    );
    // And the cap is tight: one more byte of base would not fit.
    let longer = format!("/{}", "b".repeat(MAX_BASE_LEN));
    let tmpdir = format!("{longer}/{DIR_PREFIX}4194304-abcdefgh/tmp");
    assert_eq!(
        socket_path_len(&tmpdir, CHROMIUM_PREFIX.len()),
        SUN_PATH_MAX + 1
    );
    // The measured Chrome prefix has 4 bytes to spare at the cap.
    assert_eq!(
        socket_path_len(&format!("{base}/{DIR_PREFIX}4194304-abcdefgh/tmp"), 18),
        103
    );
}

#[test]
fn a_real_directory_name_has_the_pinned_shape_and_length() {
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    let name = d.dir.file_name().unwrap().to_str().unwrap();
    let pid = std::process::id();
    let (head, random) = name.split_at(name.len() - RANDOM_LEN);
    assert_eq!(head, format!("{DIR_PREFIX}{pid}-"));
    assert_eq!(random.len(), RANDOM_LEN);
    assert!(
        random.bytes().all(|b| b.is_ascii_alphanumeric()),
        "{random}"
    );
    assert!(pid.to_string().len() <= 7);
    d.remove().unwrap();
}

// ---- creation ----

#[test]
fn creates_the_pinned_layout_with_mode_0700() {
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    assert_eq!(d.profile, d.dir.join("profile"));
    assert_eq!(d.tmp, d.dir.join("tmp"));
    assert_eq!(d.fonts_conf, d.dir.join("fonts.conf"));
    for p in [&d.dir, &d.profile, &d.tmp] {
        assert!(p.is_dir(), "{p:?}");
        let mode = fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{p:?}");
    }
    assert!(d.fonts_conf.is_file());
    d.remove().unwrap();
}

/// The fontconfig file of a new directory names the bundled fonts and this browser's own cache, and the
/// cache directory exists (0700) inside `tmp/`, so it is deleted with the directory.
#[test]
fn the_fontconfig_file_names_the_bundled_fonts_and_a_cache_inside_the_directory() {
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    assert_eq!(d.font_cache, d.tmp.join("fontconfig"));
    assert_eq!(
        fs::metadata(&d.font_cache).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let conf = fs::read_to_string(&d.fonts_conf).unwrap();
    assert_eq!(
        conf,
        crate::fonts::fonts_conf(
            crate::fonts::font_dir().to_str().unwrap(),
            d.font_cache.to_str().unwrap()
        )
    );
    d.remove().unwrap();
    assert!(!d.font_cache.exists());
}

#[test]
fn creates_harness_pid_atomically() {
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    let (pid, start) =
        parse_pid_file(&fs::read_to_string(d.dir.join("harness.pid")).unwrap()).unwrap();
    assert_eq!(pid, std::process::id());
    assert_eq!(start, own_start());
    assert!(
        !d.dir.join("harness.pid.tmp").exists(),
        "the temporary name was renamed away"
    );
    d.remove().unwrap();
}

#[test]
fn two_directories_never_collide() {
    let base = tempfile::tempdir().unwrap();
    let a = BrowserDir::create(base.path()).unwrap();
    let b = BrowserDir::create(base.path()).unwrap();
    assert_ne!(a.dir, b.dir);
    a.remove().unwrap();
    b.remove().unwrap();
}

#[test]
fn creation_fails_naming_the_base_when_it_is_missing() {
    let err = BrowserDir::create(Path::new("/nonexistent/base")).unwrap_err();
    assert!(matches!(err, Error::Layout { .. }), "{err}");
    assert!(err.to_string().contains("/nonexistent/base"), "{err}");
}

#[test]
fn remove_deletes_the_tree_and_tolerates_a_missing_directory() {
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    fs::write(d.profile.join("leftover"), b"x").unwrap();
    d.remove().unwrap();
    assert!(!d.dir.exists());
    d.remove().unwrap();
}

/// ADR 0011 M34: Chrome's "Preload pages" is off before it starts, so a `<link rel=preconnect>` to another
/// loopback port opens no connection. The file is exactly this preference and the directory is private.
#[test]
fn the_profile_starts_with_network_prediction_off() {
    use std::os::unix::fs::PermissionsExt as _;
    let base = tempfile::tempdir().unwrap();
    let d = BrowserDir::create(base.path()).unwrap();
    let default_dir = d.profile.join("Default");
    assert_eq!(
        fs::metadata(&default_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let text = fs::read_to_string(default_dir.join("Preferences")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"net": {"network_prediction_options": 2}})
    );
    d.remove().unwrap();
}

// ---- pid file ----

#[test]
fn pid_file_parse_accepts_exactly_two_numbers() {
    assert_eq!(parse_pid_file("12 345\n"), Some((12, 345)));
    assert_eq!(parse_pid_file("  12   345  "), Some((12, 345)));
    for bad in [
        "",
        "12",
        "12\n",
        "12 x",
        "x 12",
        "12 345 6",
        "-1 2",
        "12 -3",
        "99999999999 1",
    ] {
        assert_eq!(parse_pid_file(bad), None, "{bad:?}");
    }
}

#[test]
fn liveness_needs_the_same_pid_and_the_same_start_time() {
    let pid = std::process::id();
    assert!(is_live(pid, own_start()));
    assert!(
        !is_live(pid, own_start() + 1),
        "a reused pid has another start time"
    );
    assert!(
        !is_live(u32::MAX, 1),
        "a process that does not exist is dead"
    );
}

// ---- start-up cleanup ----

fn run_cleanup(base: &Path) -> Vec<PathBuf> {
    cleanup_stale(base, me(), SystemTime::now(), STALE_AGE, &is_live)
}

#[test]
fn removes_the_directory_of_a_dead_harness() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(
        base.path(),
        "wl-e2e-1-aaaaaaaa",
        Some(&format!("{} 1\n", u32::MAX)),
    );
    fs::write(d.join("f"), b"x").unwrap();
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&d));
    assert!(!d.exists());
}

#[test]
fn keeps_the_directory_of_a_live_harness() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(
        base.path(),
        "wl-e2e-1-bbbbbbbb",
        Some(&format!("{} {}\n", std::process::id(), own_start())),
    );
    assert!(run_cleanup(base.path()).is_empty());
    assert!(d.exists());
}

#[test]
fn removes_a_directory_whose_pid_was_reused_by_another_process() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(
        base.path(),
        "wl-e2e-1-cccccccc",
        Some(&format!("{} {}\n", std::process::id(), own_start() + 1)),
    );
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&d));
    assert!(!d.exists());
}

#[test]
fn a_young_directory_without_a_pid_file_is_left_alone() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(base.path(), "wl-e2e-1-dddddddd", None);
    assert!(run_cleanup(base.path()).is_empty());
    assert!(d.exists());
}

#[test]
fn an_old_directory_without_a_pid_file_is_removed_and_the_age_boundary_is_exact() {
    let base = tempfile::tempdir().unwrap();
    let old = entry(base.path(), "wl-e2e-1-eeeeeeee", None);
    let edge = entry(base.path(), "wl-e2e-1-ffffffff", None);
    let young = entry(base.path(), "wl-e2e-1-gggggggg", None);
    set_age(&old, STALE_AGE + Duration::from_secs(60));
    set_age(&edge, STALE_AGE - Duration::from_secs(60));
    set_age(&young, Duration::from_secs(1));
    let removed = run_cleanup(base.path());
    assert_eq!(removed, std::slice::from_ref(&old));
    assert!(!old.exists() && edge.exists() && young.exists());
}

#[test]
fn the_age_rule_is_strictly_older_than_the_limit() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(base.path(), "wl-e2e-1-pppppppp", None);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    File::open(&d).unwrap().set_modified(t0).unwrap();
    let max = Duration::from_secs(100);
    let at_limit = cleanup_stale(base.path(), me(), t0 + max, max, &is_live);
    assert_eq!(
        at_limit,
        Vec::<PathBuf>::new(),
        "exactly the limit is not older than it"
    );
    assert!(d.exists());
    let one_over = cleanup_stale(
        base.path(),
        me(),
        t0 + max + Duration::from_secs(1),
        max,
        &is_live,
    );
    assert_eq!(one_over, std::slice::from_ref(&d));
}

#[test]
fn an_old_directory_with_an_unreadable_pid_file_is_removed_a_young_one_kept() {
    let base = tempfile::tempdir().unwrap();
    let old = entry(base.path(), "wl-e2e-1-hhhhhhhh", Some("garbage"));
    let young = entry(base.path(), "wl-e2e-1-iiiiiiii", Some("garbage"));
    set_age(&old, STALE_AGE * 2);
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&old));
    assert!(young.exists());
}

#[test]
fn a_directory_with_a_future_mtime_counts_as_young() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(base.path(), "wl-e2e-1-jjjjjjjj", None);
    File::open(&d)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    assert!(run_cleanup(base.path()).is_empty());
    assert!(d.exists());
}

#[test]
fn a_pid_file_that_is_a_symlink_is_not_followed() {
    let base = tempfile::tempdir().unwrap();
    let secret = base.path().join("elsewhere");
    fs::write(&secret, format!("{} {}\n", std::process::id(), own_start())).unwrap();
    let d = entry(base.path(), "wl-e2e-1-kkkkkkkk", None);
    symlink(&secret, d.join("harness.pid")).unwrap();
    // Unreadable as a pid file, so only the age rule applies: young means kept...
    assert!(run_cleanup(base.path()).is_empty());
    // ...and old means removed (had the link been followed the live pid would have saved it).
    set_age(&d, STALE_AGE * 2);
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&d));
}

#[test]
fn a_pid_file_that_is_a_fifo_does_not_hang_the_cleanup() {
    let base = tempfile::tempdir().unwrap();
    let d = entry(base.path(), "wl-e2e-1-llllllll", None);
    let status = std::process::Command::new("mkfifo")
        .arg(d.join("harness.pid"))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(run_cleanup(base.path()).is_empty());
    set_age(&d, STALE_AGE * 2);
    assert_eq!(run_cleanup(base.path()), [d]);
}

#[test]
fn skips_entries_that_are_not_ours_by_name_type_or_owner() {
    let base = tempfile::tempdir().unwrap();
    let dead = format!("{} 1\n", u32::MAX);
    // Another name: never considered.
    let other = entry(base.path(), "not-ours", Some(&dead));
    // A file named like ours.
    let file = base.path().join("wl-e2e-file");
    fs::write(&file, b"x").unwrap();
    // A symlink named like ours, pointing at a dead-looking directory elsewhere.
    let target = entry(base.path(), "target-dir", Some(&dead));
    let link = base.path().join("wl-e2e-link");
    symlink(&target, &link).unwrap();
    // Our own dead entry, owned by someone else as far as the check is told.
    let foreign = entry(base.path(), "wl-e2e-1-mmmmmmmm", Some(&dead));
    let removed = cleanup_stale(
        base.path(),
        me() + 1,
        SystemTime::now(),
        STALE_AGE,
        &is_live,
    );
    assert!(removed.is_empty(), "{removed:?}");
    for p in [&other, &file, &target, &foreign] {
        assert!(p.exists(), "{p:?}");
    }
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    // The same entries with the right uid: only the owned directory goes; link, file, target stay.
    let removed = run_cleanup(base.path());
    assert_eq!(removed, std::slice::from_ref(&foreign));
    assert!(file.exists() && target.exists() && other.exists());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn a_missing_base_is_not_an_error() {
    assert!(run_cleanup(Path::new("/nonexistent/base")).is_empty());
}

#[test]
fn an_entry_that_cannot_be_removed_is_skipped_and_the_rest_still_go() {
    let base = tempfile::tempdir().unwrap();
    let dead = format!("{} 1\n", u32::MAX);
    let stuck = entry(base.path(), "wl-e2e-1-nnnnnnnn", Some(&dead));
    let inner = stuck.join("inner");
    fs::create_dir(&inner).unwrap();
    fs::write(inner.join("f"), b"x").unwrap();
    let _restore = RestorePerms(inner.clone());
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o500)).unwrap(); // cannot unlink f
    let fine = entry(base.path(), "wl-e2e-1-oooooooo", Some(&dead));
    let removed = run_cleanup(base.path());
    fs::set_permissions(&inner, fs::Permissions::from_mode(0o700)).unwrap();
    // Root can remove anything; for everyone else the stuck entry is skipped, not fatal.
    assert!(removed.contains(&fine));
    assert!(removed.len() == 2 || stuck.exists());
}

// ---- adversary r1 ----

#[test]
fn adv_cleanup_of_a_dead_directory_never_follows_a_symlink_inside_it() {
    let base = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let precious = outside.path().join("precious");
    fs::write(&precious, b"keep").unwrap();
    let d = entry(
        base.path(),
        "wl-e2e-1-symlinkd",
        Some(&format!("{} 1\n", u32::MAX)),
    );
    symlink(outside.path(), d.join("profile")).unwrap();
    symlink(&precious, d.join("fonts.conf")).unwrap();
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&d));
    assert!(!d.exists());
    assert_eq!(fs::read(&precious).unwrap(), b"keep");
}

#[test]
fn adv_a_pid_file_that_is_a_directory_falls_back_to_the_age_rule() {
    let base = tempfile::tempdir().unwrap();
    let as_dir = entry(base.path(), "wl-e2e-1-pidisdir", None);
    fs::create_dir(as_dir.join("harness.pid")).unwrap();
    assert!(run_cleanup(base.path()).is_empty(), "young: kept");
    set_age(&as_dir, STALE_AGE * 2);
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&as_dir));
}

#[test]
fn adv_the_base_is_never_relative_to_the_working_directory() {
    for t in ["", ".", "tmp", "./x"] {
        let b = choose_base(Path::new(t));
        assert!(b.is_absolute(), "temp dir {t:?} gave the base {b:?}");
    }
}

#[test]
fn only_the_two_shapes_the_harness_makes_are_cleanup_candidates() {
    for ok in [
        "wl-e2e-1-abcdefgh",
        "wl-e2e-4194304-aB3dE5gH",
        "wl-e2e-ver-12-abcdefgh",
    ] {
        assert!(is_harness_dir_name(ok), "{ok}");
    }
    for bad in [
        "wl-e2e-",
        "wl-e2e-file",
        "wl-e2e-link",
        "wl-e2e-x",
        "wl-e2e--abc",
        "wl-e2e-1-",
        "wl-e2e-1",
        "wl-e2e-a1-abc",
        "wl-e2e-1-ab-cd",
        "wl-e2e-1-ab cd",
        "wl-e2e-ver--abc",
        "wl-e2e-ver-1",
        "wl-e2e-ver-x-abc",
        "wl-e2e-ver-ver-1-abc",
        "xwl-e2e-1-abc",
        "wl-e2e-1-é",
        "",
    ] {
        assert!(!is_harness_dir_name(bad), "{bad}");
    }
}

#[test]
fn a_dead_directory_with_a_loose_name_is_left_alone() {
    let base = tempfile::tempdir().unwrap();
    let dead = format!("{} 1\n", u32::MAX);
    let loose = entry(base.path(), "wl-e2e-precious-notes", Some(&dead));
    let shaped = entry(base.path(), "wl-e2e-1-abcdefgh", Some(&dead));
    assert_eq!(run_cleanup(base.path()), std::slice::from_ref(&shaped));
    assert!(loose.exists());
}

/// Restores a directory's permissions when dropped, so a failing test never leaves a 0500 directory
/// behind.
struct RestorePerms(PathBuf);

impl Drop for RestorePerms {
    fn drop(&mut self) {
        let _restored = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}

#[test]
fn suffix_length_and_pid_digits_are_part_of_the_shape() {
    for bad in [
        "wl-e2e-1-abcdefg",         // 7-character suffix
        "wl-e2e-1-abcdefghi",       // 9-character suffix
        "wl-e2e-12345678-abcdefgh", // 8-digit pid
        "wl-e2e-ver-12345678-abcdefgh",
        "wl-e2e-ver-1-abcdefg",
        "wl-e2e-ver-1-abcdefghi",
    ] {
        assert!(!is_harness_dir_name(bad), "{bad}");
    }
    for ok in ["wl-e2e-1234567-abcdefgh", "wl-e2e-ver-1234567-abcdefgh"] {
        assert!(is_harness_dir_name(ok), "{ok}");
    }
}

// ---- the bundled font directory ----

/// A font directory that lacks a bundled file is a layout error that names the step and the file.
#[test]
fn a_missing_bundled_font_is_a_layout_error_naming_the_file() {
    let base = tempfile::tempdir().unwrap();
    let fonts = tempfile::tempdir().unwrap();
    // Every face but the last.
    for name in &crate::fonts::FONT_FILES[..3] {
        fs::write(fonts.path().join(name), b"x").unwrap();
    }
    let err = BrowserDir::create_with_fonts(base.path(), fonts.path()).unwrap_err();
    let Error::Layout { what, path, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(*what, "finding the bundled font");
    assert_eq!(path, &fonts.path().join(crate::fonts::FONT_FILES[3]));
    assert_eq!(source.kind(), io::ErrorKind::NotFound);
}

/// A font directory whose path is not text is `NonUtf8Path` **naming that directory** (not the cache).
#[test]
fn a_non_utf8_font_directory_names_the_font_directory() {
    use std::os::unix::ffi::OsStrExt;
    let base = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let fonts = parent
        .path()
        .join(std::ffi::OsStr::from_bytes(b"f\xffonts"));
    fs::create_dir(&fonts).unwrap();
    for name in crate::fonts::FONT_FILES {
        fs::write(fonts.join(name), b"x").unwrap();
    }
    let err = BrowserDir::create_with_fonts(base.path(), &fonts).unwrap_err();
    assert!(
        matches!(&err, Error::NonUtf8Path(p) if *p == fonts),
        "{err:?}"
    );
}

#[test]
fn a_complete_font_directory_is_what_the_fontconfig_names() {
    let base = tempfile::tempdir().unwrap();
    let fonts = tempfile::tempdir().unwrap();
    for name in crate::fonts::FONT_FILES {
        fs::write(fonts.path().join(name), b"x").unwrap();
    }
    let d = BrowserDir::create_with_fonts(base.path(), fonts.path()).unwrap();
    let conf = fs::read_to_string(&d.fonts_conf).unwrap();
    assert!(
        conf.contains(&format!("<dir>{}</dir>", fonts.path().display())),
        "{conf}"
    );
    d.remove().unwrap();
}
