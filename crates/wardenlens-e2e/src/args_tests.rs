//! Unit tests of `args`.

use super::*;

fn committed_file_entries(profile: &str) -> Vec<String> {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("chrome-args.txt"))
            .unwrap();
    text.lines()
        .filter(|l| !l.starts_with("# ") && !l.is_empty())
        .map(|l| l.replace(PROFILE_PLACEHOLDER, profile))
        .collect()
}

#[test]
fn builder_equals_the_committed_list_exactly() {
    let profile = "/tmp/wl-e2e-1-abcdefgh/profile";
    assert_eq!(
        chrome_args(Path::new(profile)).unwrap(),
        committed_file_entries(profile)
    );
}

#[test]
fn committed_list_has_the_expected_length_and_ends_with_the_page() {
    // Independent of the builder: 41 switches and the starting page.
    let entries = committed_file_entries("/p");
    assert_eq!(entries.len(), 42);
    assert_eq!(entries.last().map(String::as_str), Some("about:blank"));
}

#[test]
fn every_entry_is_dashed_except_the_starting_page() {
    for a in chrome_args(Path::new("/p")).unwrap() {
        assert!(
            a.starts_with("--") || a == "about:blank",
            "dash-less entry {a:?}"
        );
        assert!(!a.starts_with("---"), "over-dashed entry {a:?}");
    }
}

#[test]
fn carries_the_safety_switches_once_and_never_the_forbidden_ones() {
    let args = chrome_args(Path::new("/p")).unwrap();
    for s in SAFETY_ARGS {
        assert_eq!(args.iter().filter(|a| *a == s).count(), 1, "{s}");
    }
    for forbidden in [
        "--no-sandbox",
        "--remote-debugging-port",
        "--proxy-server",
        "--proxy-pac-url",
        "--disable-popup-blocking",
        "--enable-features",
    ] {
        assert!(
            !args.iter().any(|a| a.starts_with(forbidden)),
            "forbidden {forbidden}"
        );
    }
    assert_eq!(
        args.iter()
            .filter(|a| a.starts_with("--host-resolver-rules"))
            .count(),
        1
    );
}

#[test]
fn profile_is_substituted_everywhere_and_the_placeholder_never_survives() {
    let args = chrome_args(Path::new("/x y/profile")).unwrap();
    assert!(args.contains(&"--user-data-dir=/x y/profile".to_owned()));
    assert!(!args.iter().any(|a| a.contains(PROFILE_PLACEHOLDER)));
}

#[test]
fn refuses_a_profile_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let p = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
    assert!(matches!(chrome_args(p), Err(Error::NonUtf8Path(_))));
}

#[test]
fn version_run_carries_the_three_safety_switches_then_version() {
    assert_eq!(
        version_args(),
        [
            "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
            "--no-proxy-server",
            "--disable-component-update",
            "--version"
        ]
    );
}

// ---- the runtime check of /proc/<pid>/cmdline ----

use crate::error::Error;

fn expected() -> Vec<String> {
    chrome_args(Path::new("/tmp/wl-e2e-1-abcdefgh/profile")).unwrap()
}

fn cmdline(argv0: &str, args: &[String]) -> Vec<u8> {
    let mut raw = argv0.as_bytes().to_vec();
    raw.push(0);
    for a in args {
        raw.extend_from_slice(a.as_bytes());
        raw.push(0);
    }
    raw
}

#[test]
fn the_exact_command_line_passes() {
    compare_cmdline(
        &cmdline("/opt/google/chrome/chrome", &expected()),
        &expected(),
    )
    .unwrap();
}

#[test]
fn a_duplicate_resolver_rule_is_refused_even_though_the_catch_all_is_still_present() {
    let mut got = expected();
    got.push("--host-resolver-rules=MAP * 127.0.0.2".to_owned());
    let err = compare_cmdline(&cmdline("c", &got), &expected()).unwrap_err();
    assert!(
        matches!(err, Error::CommandLineMismatch { index, expected: None, found: Some(_) } if index == expected().len()),
        "{err}"
    );
}

#[test]
fn an_extra_debugging_port_a_proxy_and_a_missing_switch_are_each_refused() {
    for extra in [
        "--remote-debugging-port=0",
        "--proxy-server=http://x",
        "--proxy-pac-url=http://x",
        "--no-sandbox",
    ] {
        let mut got = expected();
        got.insert(3, extra.to_owned());
        assert!(
            compare_cmdline(&cmdline("c", &got), &expected()).is_err(),
            "{extra}"
        );
    }
    let mut missing = expected();
    missing.remove(4); // --no-proxy-server
    let err = compare_cmdline(&cmdline("c", &missing), &expected()).unwrap_err();
    assert!(
        matches!(err, Error::CommandLineMismatch { index: 4, .. }),
        "{err}"
    );
}

#[test]
fn reordered_altered_and_truncated_command_lines_are_refused() {
    let mut swapped = expected();
    swapped.swap(0, 1);
    assert!(compare_cmdline(&cmdline("c", &swapped), &expected()).is_err());
    let mut altered = expected();
    altered[3] = altered[3].replace("EXCLUDE 127.0.0.1", "EXCLUDE 127.0.0.2");
    assert!(compare_cmdline(&cmdline("c", &altered), &expected()).is_err());
    let short = &expected()[..10];
    let err = compare_cmdline(&cmdline("c", short), &expected()).unwrap_err();
    assert!(
        matches!(
            err,
            Error::CommandLineMismatch {
                index: 10,
                found: None,
                ..
            }
        ),
        "{err}"
    );
    assert!(compare_cmdline(b"", &expected()).is_err());
}

#[test]
fn the_trailing_nul_does_not_count_as_an_argument_and_argv0_is_not_compared() {
    compare_cmdline(&cmdline("anything at all", &expected()), &expected()).unwrap();
    compare_cmdline(b"c\0", &[]).unwrap();
    assert!(
        compare_cmdline(b"c\0\0", &[]).is_err(),
        "an empty extra argument is an argument"
    );
}

#[test]
fn a_wrong_profile_directory_is_a_mismatch() {
    let other = chrome_args(Path::new("/home/real/.config/chrome")).unwrap();
    assert!(compare_cmdline(&cmdline("c", &other), &expected()).is_err());
}

// ---- adversary r1: the /proc comparison at its edges ----

#[test]
fn adv_cmdline_edge_forms_are_each_refused_or_accepted_on_purpose() {
    let exp = expected();
    let good = cmdline("/opt/google/chrome/chrome", &exp);
    // Without the trailing NUL (a process that rewrote its argv area): the same arguments.
    compare_cmdline(good.get(..good.len() - 1).unwrap(), &exp).unwrap();
    // An extra empty argument shows as a second trailing NUL: refused, not dropped with the first.
    let mut extra_empty = good.clone();
    extra_empty.push(0);
    assert!(
        matches!(
            compare_cmdline(&extra_empty, &exp),
            Err(Error::CommandLineMismatch { expected: None, found: Some(f), .. }) if f.is_empty()
        ),
        "an extra empty argument was accepted"
    );
    // Nothing at all, argv[0] only, and argv[0] with its NUL only.
    for raw in [
        &b""[..],
        b"/opt/google/chrome/chrome",
        b"/opt/google/chrome/chrome\0",
    ] {
        assert!(
            matches!(
                compare_cmdline(raw, &exp),
                Err(Error::CommandLineMismatch {
                    index: 0,
                    found: None,
                    ..
                })
            ),
            "{raw:?}"
        );
    }
    // A switch with an invalid UTF-8 byte appended never equals the committed one.
    let mut bad = cmdline("/c", &exp);
    let at = bad.len() - 1;
    bad.insert(at, 0xff);
    assert!(compare_cmdline(&bad, &exp).is_err());
    // A duplicated last entry is an extra argument.
    let mut dup = exp.clone();
    dup.push(exp.last().unwrap().clone());
    assert!(compare_cmdline(&cmdline("/c", &dup), &exp).is_err());
    // A NUL-separated split of one switch into two arguments is refused.
    let mut split = exp.clone();
    let rule = split
        .iter()
        .position(|a| a.starts_with("--host-resolver-rules="))
        .unwrap();
    split[rule] = "--host-resolver-rules=MAP * ~NOTFOUND".to_owned();
    split.insert(rule + 1, ", EXCLUDE 127.0.0.1".to_owned());
    assert!(compare_cmdline(&cmdline("/c", &split), &exp).is_err());
}

/// #480 item 9: the running command line is peer text too. A hostile argument (a terminal escape, a bidi
/// override) must not reach the failure message raw, in either field.
#[test]
fn a_mismatching_argument_with_terminal_controls_is_not_printed_raw() {
    let mut got = expected();
    let last = got.len() - 1;
    got[last] = "--x\u{1b}]0;pwned\u{7}\r\u{202e}y".to_owned();
    let err = compare_cmdline(&cmdline("c", &got), &expected()).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, Error::CommandLineMismatch { .. }), "{msg}");
    assert!(
        !msg.chars().any(char::is_control) && !msg.contains('\u{202e}'),
        "{msg:?}"
    );
    assert!(
        msg.contains("pwned"),
        "the text is escaped, not dropped: {msg}"
    );
}

/// ADR 0011 M35: `WebRtcHideLocalIpsWithMdns` is disabled, so a connection with a candidate pool opens no
/// mDNS (`224.0.0.251:5353`) socket in the browser process; and `MediaRouter` stays disabled.
#[test]
fn the_disabled_features_include_the_mdns_candidate_obfuscation_and_the_media_router() {
    let list = chrome_args(Path::new("/p")).unwrap();
    let features: Vec<&String> = list
        .iter()
        .filter(|a| a.starts_with("--disable-features="))
        .collect();
    assert_eq!(features.len(), 1);
    let names: Vec<&str> = features[0]["--disable-features=".len()..]
        .split(',')
        .collect();
    for want in [
        "TranslateUI",
        "MediaRouter",
        "WebRtcHideLocalIpsWithMdns",
        "IsolateSandboxedIframes",
        "FedCm",
        "WebPayments",
        "ServiceWorkerPaymentApps",
    ] {
        assert!(names.contains(&want), "{want} is not disabled: {names:?}");
    }
}
