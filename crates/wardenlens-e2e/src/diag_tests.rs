//! Unit tests of `diag`.

use super::*;
use std::io::Cursor;

fn lines(input: &[u8], cap: usize) -> Vec<String> {
    let mut r = BufReader::with_capacity(7, Cursor::new(input.to_vec()));
    let mut out = Vec::new();
    while let Some(l) = read_bounded_line(&mut r, cap).unwrap() {
        out.push(String::from_utf8_lossy(&l).into_owned());
    }
    out
}

#[test]
fn splits_lines_and_keeps_a_final_line_without_newline() {
    assert_eq!(lines(b"a\nbb\nccc", 100), ["a", "bb", "ccc"]);
    assert_eq!(lines(b"a\n\nb\n", 100), ["a", "", "b"]);
    assert!(lines(b"", 100).is_empty());
}

#[test]
fn a_line_at_the_cap_is_whole_and_one_more_byte_is_cut() {
    assert_eq!(lines(b"abcd\nx\n", 4), ["abcd", "x"]);
    assert_eq!(lines(b"abcde\nx\n", 4), ["abcd", "x"]);
    assert_eq!(lines(b"abcdefghijklmnop\nx\n", 4), ["abcd", "x"]);
}

#[test]
fn a_huge_line_without_any_newline_is_bounded_and_the_read_ends() {
    let mut r = BufReader::new(io::repeat(b'x').take(5 * 1024 * 1024));
    let first = read_bounded_line(&mut r, STDERR_LINE_CAP).unwrap().unwrap();
    assert_eq!(first.len(), STDERR_LINE_CAP);
    assert!(
        read_bounded_line(&mut r, STDERR_LINE_CAP)
            .unwrap()
            .is_none()
    );
}

#[test]
fn the_excess_never_leaks_into_the_next_line_even_across_buffer_refills() {
    let mut input = vec![b'a'; 20];
    input.push(b'\n');
    input.extend_from_slice(b"next\n");
    for buf in 1..30 {
        let mut r = BufReader::with_capacity(buf, Cursor::new(input.clone()));
        assert_eq!(
            read_bounded_line(&mut r, 5).unwrap().unwrap(),
            b"aaaaa",
            "buf {buf}"
        );
        assert_eq!(
            read_bounded_line(&mut r, 5).unwrap().unwrap(),
            b"next",
            "buf {buf}"
        );
    }
}

#[test]
fn keeps_only_the_last_fifty_lines() {
    let d = Diagnostics::new();
    for i in 0..(STDERR_KEEP + 5) {
        d.push_line(&format!("line {i}"));
    }
    let text = d.describe();
    assert!(
        !text.contains("line 4\n") && !text.ends_with("line 4"),
        "{text}"
    );
    assert!(text.contains("line 5\n"), "{text}");
    assert!(
        text.ends_with(&format!("line {}", STDERR_KEEP + 4)),
        "{text}"
    );
    assert!(text.contains("stderr tail (50 lines)"), "{text}");
}

#[test]
fn describe_names_the_exit_status_and_the_tail() {
    let d = Diagnostics::new();
    assert_eq!(
        d.describe(),
        "Chrome's exit status is not known; stderr was empty"
    );
    d.push_line("boom");
    d.set_exit("exit status: 1".to_owned());
    assert_eq!(
        d.describe(),
        "Chrome exited (exit status: 1); stderr tail (1 lines):\nboom"
    );
}

#[test]
fn drain_reads_to_the_end_and_decodes_invalid_utf8_lossily() {
    let d = Diagnostics::new();
    drain_stderr(Cursor::new(b"ok\n\xff\xfe bad\nlast".to_vec()), &d);
    let text = d.describe();
    assert!(text.contains("ok\n\u{fffd}\u{fffd} bad\nlast"), "{text}");
}

#[test]
fn wait_exit_returns_at_once_when_already_set_and_times_out_otherwise() {
    let d = Diagnostics::new();
    assert_eq!(d.wait_exit(Duration::from_millis(1)), None);
    d.set_exit("exit status: 0".to_owned());
    assert_eq!(
        d.wait_exit(Duration::from_secs(30)).as_deref(),
        Some("exit status: 0")
    );
}

#[test]
fn wait_exit_wakes_when_another_thread_sets_it() {
    let d = std::sync::Arc::new(Diagnostics::new());
    let d2 = d.clone();
    let t = std::thread::spawn(move || d2.set_exit("signal: 9".to_owned()));
    // A generous hang guard only: the condvar wakes as soon as the other thread sets it.
    assert_eq!(
        d.wait_exit(Duration::from_secs(30)).as_deref(),
        Some("signal: 9")
    );
    t.join().unwrap();
}

#[test]
fn settle_waits_for_the_stderr_end_and_returns_at_once_when_both_are_known() {
    let d = std::sync::Arc::new(Diagnostics::new());
    d.set_exit("exit status: 3".to_owned());
    assert!(
        !d.wait_stderr_done(Duration::from_millis(1)),
        "not drained yet"
    );
    let d2 = d.clone();
    let t = std::thread::spawn(move || drain_stderr(Cursor::new(b"fatal\n".to_vec()), &d2));
    d.settle(Duration::from_secs(30));
    assert!(d.describe().ends_with("fatal"), "{}", d.describe());
    t.join().unwrap();
    d.settle(Duration::from_secs(30)); // both known: no wait
}

#[tokio::test]
async fn the_async_watch_turns_true_on_exit() {
    let d = Diagnostics::new();
    let mut rx = d.exit_watch();
    assert!(!*rx.borrow());
    d.set_exit("x".to_owned());
    rx.wait_for(|v| *v).await.unwrap();
}

#[test]
fn control_characters_in_stderr_lines_are_escaped_in_the_tail() {
    for (raw, want) in [
        ("a\rb", "a\\rb"),
        ("\u{1b}[2K", "\\u{1b}[2K"),
        ("t\u{7}x", "t\\u{7}x"),
        ("c1\u{9b}x", "c1\\u{9b}x"),
        ("del\u{7f}", "del\\u{7f}"),
        ("plain é text", "plain é text"),
    ] {
        assert_eq!(escape_controls(raw), want, "{raw:?}");
    }
    let d = Diagnostics::new();
    d.push_line("real\r\u{1b}]0;pwned\u{7}");
    let text = d.describe();
    assert!(
        !text.contains('\u{1b}') && !text.contains('\r') && !text.contains('\u{7}'),
        "{text:?}"
    );
    // The newline between tail lines is ours and stays.
    d.push_line("second");
    assert!(d.describe().contains("\nsecond"));
}

// ---- adversary r3 ----

/// The rustdoc of `escape_controls` promises that peer text "cannot rewrite what the developer sees".
/// Unicode bidi overrides and isolates (category Cf, not Cc) reorder the visible text in bidi-aware
/// terminals (VTE, the default GNOME terminal, renders them): `abc<RLO>fed` shows as `abcdef`. They must
/// not reach the tail raw either.
#[test]
fn adv3_bidi_overrides_in_stderr_do_not_reach_the_tail_raw() {
    let d = Diagnostics::new();
    d.push_line("exit status: 0 \u{202e}3 :sutats tixe\u{202c} \u{2066}x\u{2069}");
    let tail = d.describe();
    let raw: Vec<char> = tail
        .chars()
        .filter(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}'))
        .collect();
    assert!(
        raw.is_empty(),
        "bidi controls reached the message raw: {tail:?}"
    );
}

/// Every character the escape set names is escaped; the neighbours of each range are left alone (exact,
/// minus one and plus one for every boundary).
#[test]
fn every_invisible_format_character_is_escaped_and_its_neighbours_are_not() {
    let escaped = [
        '\u{00AD}',
        '\u{061C}',
        '\u{200B}',
        '\u{200C}',
        '\u{200D}',
        '\u{200E}',
        '\u{200F}',
        '\u{2028}',
        '\u{2029}',
        '\u{202A}',
        '\u{202B}',
        '\u{202C}',
        '\u{202D}',
        '\u{202E}',
        '\u{2060}',
        '\u{2061}',
        '\u{2062}',
        '\u{2063}',
        '\u{2064}',
        '\u{2066}',
        '\u{2067}',
        '\u{2068}',
        '\u{2069}',
        '\u{206A}',
        '\u{206F}',
        '\u{FEFF}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{034F}',
        '\u{115F}',
        '\u{1160}',
        '\u{17B4}',
        '\u{17B5}',
        '\u{180B}',
        '\u{180E}',
        '\u{180F}',
        '\u{2065}',
        '\u{3164}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{FFA0}',
        '\u{FFF0}',
        '\u{FFF8}',
        '\u{1BCA0}',
        '\u{1BCA3}',
        '\u{1D173}',
        '\u{1D17A}',
        '\u{E0000}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{E0100}',
        '\u{E0FFF}',
    ];
    for c in escaped {
        let got = escape_controls(&format!("a{c}b"));
        assert!(!got.contains(c), "{c:?} reached the text raw: {got:?}");
        assert!(got.starts_with("a\\u{") && got.ends_with("}b"), "{got:?}");
    }
}

/// The neighbours of every escaped range are left alone.
#[test]
fn the_neighbours_of_the_escaped_ranges_are_not_escaped() {
    let kept = [
        '\u{00AC}',
        '\u{00AE}',
        '\u{061B}',
        '\u{061D}',
        '\u{200A}',
        '\u{2010}',
        '\u{2027}',
        '\u{202F}',
        '\u{205F}',
        '\u{2070}',
        '\u{FEFE}',
        '\u{FF00}',
        '\u{FFEF}',
        '\u{FFFC}',
        '\u{034E}',
        '\u{0350}',
        '\u{1161}',
        '\u{180A}',
        '\u{1810}',
        '\u{FDFF}',
        '\u{FE10}',
        '\u{DFFF0}',
        '\u{E1000}',
        '\u{1BC9F}',
        '\u{1BCA4}',
        '\u{1D172}',
        '\u{1D17B}',
        '\u{3163}',
        '\u{3165}',
    ];
    for c in kept {
        assert_eq!(
            escape_controls(&format!("a{c}b")),
            format!("a{c}b"),
            "{c:?}"
        );
    }
}

/// Two mutexes, two condition variables: the exit status and the end of stderr are waited for at the same
/// time by different threads, and each wake-up belongs to its own condition. A shared variable would wake a
/// waiter for the wrong mutex (and std documents that this may panic), and the stderr waiter would then sleep
/// to its full grace: the waiters here have a 60 s grace and are joined under a 20 s hang guard, so a lost
/// wake-up shows as a hang guard, not as a slow pass.
#[test]
fn the_exit_and_the_stderr_end_are_waited_for_concurrently_without_crossing() {
    let d = std::sync::Arc::new(Diagnostics::new());
    let grace = Duration::from_secs(60);
    let (a, b) = (d.clone(), d.clone());
    let (exit_tx, exit_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let exit = std::thread::spawn(move || exit_tx.send(a.wait_exit(grace)));
    let done = std::thread::spawn(move || done_tx.send(b.wait_stderr_done(grace)));
    d.set_stderr_done();
    assert_eq!(
        done_rx.recv_timeout(Duration::from_secs(20)),
        Ok(true),
        "the stderr waiter was not woken by its own signal"
    );
    // The exit waiter is still waiting for its own condition: the stderr signal did not satisfy it.
    assert!(exit_rx.try_recv().is_err());
    d.set_exit("exit status: 0".to_owned());
    assert_eq!(
        exit_rx.recv_timeout(Duration::from_secs(20)),
        Ok(Some("exit status: 0".to_owned())),
        "the exit waiter was not woken by its own signal"
    );
    exit.join().unwrap().unwrap();
    done.join().unwrap().unwrap();
}
