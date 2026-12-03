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
