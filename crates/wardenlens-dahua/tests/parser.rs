//! Acceptance tests for the eventManager stream parser (#282). Streams are synthetic, built here
//! from the shapes in ADR 0002 section 3; no camera is contacted.
#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup step should abort the test with its message"
)]

use std::fmt::Write as _;

use wardenlens_dahua::{
    Action, Boundary, BoundaryError, Code, Error, Event, MAX_BUFFERED_BYTES,
    MAX_HEADER_BLOCK_BYTES, MAX_HEADERS, MAX_PART_BODY_BYTES, MAX_PREAMBLE_BYTES, Parser,
};

const B: &str = "myboundary";

/// The response header the camera echoes into the body (ADR 0002 section 3).
fn echo() -> Vec<u8> {
    b"HTTP/1.1 200 OK\r\nServer: Webs\r\nContent-Type: multipart/x-mixed-replace; boundary=myboundary\r\nConnection: close\r\n\r\n".to_vec()
}

fn part(body: &str) -> Vec<u8> {
    format!(
        "--{B}\r\nContent-Type: text/plain\r\nContent-Length:{}\r\n\r\n{body}\r\n",
        body.len()
    )
    .into_bytes()
}

fn parser() -> Parser {
    Parser::new(&Boundary::new(B).expect("boundary"))
}

fn feed_all(bytes: &[u8]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let mut p = parser();
    let mut out = Vec::new();
    let r = p.push(bytes, &mut out);
    (r, out, p)
}

fn ev(code: Code, action: Action, index: Option<u32>) -> Event {
    Event {
        code,
        action,
        index,
    }
}

fn observed_stream() -> (Vec<u8>, Vec<Event>) {
    let mut s = echo();
    for body in [
        "Code=VideoMotion;action=Start;index=0",
        "Code=VideoMotionInfo;action=State;index=0",
        "Code=VideoMotion;action=Stop;index=0",
        "Code=RtspSessionDisconnect;action=Start",
        "Code=RtspSessionDisconnect;action=Stop",
        "Code=SomethingNew;action=Pulse;index=3",
    ] {
        s.extend(part(body));
    }
    let want = vec![
        ev(Code::VideoMotion, Action::Start, Some(0)),
        ev(Code::VideoMotionInfo, Action::State, Some(0)),
        ev(Code::VideoMotion, Action::Stop, Some(0)),
        ev(Code::RtspSessionDisconnect, Action::Start, None),
        ev(Code::RtspSessionDisconnect, Action::Stop, None),
        ev(Code::Other, Action::Pulse, Some(3)),
    ];
    (s, want)
}

#[test]
fn parses_the_adr_0002_shapes_after_the_echoed_header() {
    let (stream, want) = observed_stream();
    let (r, out, p) = feed_all(&stream);
    assert_eq!(r, Ok(()));
    assert_eq!(out, want);
    let s = p.stats();
    assert_eq!(
        (
            s.parts,
            s.events,
            s.other_codes,
            s.other_actions,
            s.malformed_parts
        ),
        (6, 6, 1, 0, 0)
    );
}

#[test]
fn input_split_at_every_byte_boundary_yields_the_same_events() {
    let (stream, want) = observed_stream();
    for cut in 0..=stream.len() {
        let mut p = parser();
        let mut out = Vec::new();
        p.push(&stream[..cut], &mut out).expect("first half");
        p.push(&stream[cut..], &mut out).expect("second half");
        assert_eq!(out, want, "cut at {cut}");
    }
    let mut p = parser();
    let mut out = Vec::new();
    for b in &stream {
        p.push(std::slice::from_ref(b), &mut out).expect("byte");
        assert!(p.buffered_len() <= MAX_BUFFERED_BYTES);
    }
    assert_eq!(out, want);
}

#[test]
fn lf_only_line_endings_and_a_content_type_parameter_are_accepted() {
    let body = "Code=VideoMotion;action=Start;index=1";
    let s = format!(
        "--{B}\nContent-Type: Text/Plain; charset=utf-8\nContent-Length: {}\n\n{body}\n",
        body.len()
    );
    let (r, out, _) = feed_all(s.as_bytes());
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![ev(Code::VideoMotion, Action::Start, Some(1))]);
}

#[test]
fn a_stream_without_a_preamble_parses() {
    let (r, out, _) = feed_all(&part("Code=VideoMotion;action=Stop;index=4"));
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![ev(Code::VideoMotion, Action::Stop, Some(4))]);
}

// ---- the closing delimiter and what follows -------------------------------------------------

#[test]
fn the_closing_delimiter_ends_the_stream_and_later_bytes_are_not_buffered() {
    let mut s = part("Code=VideoMotion;action=Start;index=0");
    s.extend(format!("--{B}--\r\n").into_bytes());
    s.extend(vec![b'x'; 50_000]);
    let (r, out, p) = feed_all(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out.len(), 1);
    assert!(p.is_closed());
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn a_part_stream_is_not_closed_before_the_closing_delimiter() {
    let (_, _, p) = feed_all(&part("Code=VideoMotion;action=Start;index=0"));
    assert!(!p.is_closed());
}

#[test]
fn rejects_a_delimiter_followed_by_an_unexpected_byte() {
    for tail in ["X", "-X", "\rX", "\r\r\n", " \r\n", "-\r\n"] {
        let s = format!("--{B}{tail}");
        let (r, _, _) = feed_all(s.as_bytes());
        assert_eq!(r, Err(Error::MalformedDelimiter), "{tail:?}");
    }
}

// ---- caps, each at -1, exact and +1 ---------------------------------------------------------

#[test]
fn preamble_cap_is_exact() {
    // The delimiter must start a line, so the filler ends with a newline; it counts in the cap.
    let with_preamble = |total: usize| {
        let mut s = vec![b'a'; total - 1];
        s.push(b'\n');
        s.extend(part("Code=VideoMotion;action=Start;index=0"));
        feed_all(&s)
    };
    for total in [MAX_PREAMBLE_BYTES - 1, MAX_PREAMBLE_BYTES] {
        let (r, out, _) = with_preamble(total);
        assert_eq!((r, out.len()), (Ok(()), 1), "total={total}");
    }
    assert_eq!(
        with_preamble(MAX_PREAMBLE_BYTES + 1).0,
        Err(Error::PreambleTooLong {
            max: MAX_PREAMBLE_BYTES
        })
    );
    // A stream that never shows a delimiter is refused without buffering the filler.
    let (r, _, p) = feed_all(&vec![b'a'; MAX_PREAMBLE_BYTES * 4]);
    assert_eq!(
        r,
        Err(Error::PreambleTooLong {
            max: MAX_PREAMBLE_BYTES
        })
    );
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn bytes_between_a_body_and_the_next_delimiter_belong_to_the_part_up_to_the_cap() {
    // Note 4.3 and the #282 tolerance ruling: the delimiter is authoritative, so filler after a
    // body (an echoed header between parts, note 3.3) is absorbed and counted, bounded by the
    // part cap. The old 16-byte gap rule is gone; the cap is the bound.
    let build = |filler: usize| {
        let mut s = part("Code=VideoMotion;action=Start;index=0");
        // `part` ends with CRLF; the filler follows it and ends with a newline.
        s.extend(vec![b'z'; filler.saturating_sub(1)]);
        s.push(b'\n');
        s.extend(part("Code=VideoMotion;action=Stop;index=0"));
        s
    };
    // The part is 37 body bytes + CRLF + filler, minus the last line end (1 byte).
    let room = MAX_PART_BODY_BYTES - 37 - 2 + 1; // filler bytes (incl. its newline) that fit
    for filler in [1, 17, room - 1, room] {
        let (r, out, p) = feed_all(&build(filler));
        assert_eq!((r, out.len()), (Ok(()), 2), "filler={filler}");
        assert_eq!(p.stats().length_mismatches, 1, "filler={filler}");
        assert_eq!(p.buffered_len(), 0);
    }
    // One byte more and the part is larger than the cap: the stream closes, nothing buffered.
    let (r, out, p) = feed_all(&build(room + 1));
    assert_eq!(
        r,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
    assert_eq!(out.len(), 1, "the early-emitted part stays emitted");
    assert_eq!(p.buffered_len(), 0);
}

fn with_headers(headers: &str, body: &str) -> Vec<u8> {
    format!("--{B}\r\n{headers}\r\n{body}").into_bytes()
}

#[test]
fn header_block_cap_is_exact() {
    // "X-Pad: <fill>\r\n" + the two lines below + the blank line add up to exactly the cap.
    let fixed = "Content-Type: text/plain\r\nContent-Length: 0\r\n";
    let build = |total: usize| {
        let overhead = fixed.len() + "X-Pad: ".len() + 2 + 2; // pad line CRLF and the blank line
        let fill = "p".repeat(total - overhead);
        with_headers(&format!("{fixed}X-Pad: {fill}\r\n"), "")
    };
    assert_eq!(feed_all(&build(MAX_HEADER_BLOCK_BYTES)).0, Ok(()));
    assert_eq!(
        feed_all(&build(MAX_HEADER_BLOCK_BYTES + 1)).0,
        Err(Error::HeaderBlockTooLarge {
            max: MAX_HEADER_BLOCK_BYTES
        })
    );
    assert_eq!(feed_all(&build(MAX_HEADER_BLOCK_BYTES - 1)).0, Ok(()));
}

#[test]
fn an_endless_header_line_is_refused_with_bounded_buffering() {
    let mut s = format!("--{B}\r\nX: ").into_bytes();
    s.extend(vec![b'a'; MAX_HEADER_BLOCK_BYTES * 8]);
    let (r, _, p) = feed_all(&s);
    assert_eq!(
        r,
        Err(Error::HeaderBlockTooLarge {
            max: MAX_HEADER_BLOCK_BYTES
        })
    );
    assert_eq!(p.buffered_len(), 0);
    assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
}

#[test]
fn header_count_cap_is_exact() {
    let build = |extra: usize| {
        let mut h = String::from("Content-Type: text/plain\r\nContent-Length: 0\r\n");
        for i in 0..extra {
            let _ = write!(h, "X-{i}: v\r\n");
        }
        with_headers(&h, "")
    };
    assert_eq!(feed_all(&build(MAX_HEADERS - 2)).0, Ok(()));
    assert_eq!(feed_all(&build(MAX_HEADERS - 3)).0, Ok(()));
    assert_eq!(
        feed_all(&build(MAX_HEADERS - 1)).0,
        Err(Error::TooManyHeaders { max: MAX_HEADERS })
    );
}

#[test]
fn part_body_cap_is_exact_and_over_cap_claims_allocate_nothing() {
    let body_of = |n: usize| {
        let mut b = String::from("Code=VideoMotion;action=Start;index=0;data=");
        b.push_str(&"d".repeat(n - b.len()));
        b
    };
    for n in [MAX_PART_BODY_BYTES - 1, MAX_PART_BODY_BYTES] {
        let (r, out, p) = feed_all(&part(&body_of(n)));
        assert_eq!((r, out.len()), (Ok(()), 1), "n={n}");
        assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
    }
    let claims = [
        (MAX_PART_BODY_BYTES + 1).to_string(),
        "4294967296".into(),
        "18446744073709551615".into(),
        "18446744073709551616".into(),
        "9".repeat(1000),
    ];
    for claim in claims {
        let s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: {claim}\r\n\r\n");
        let (r, _, p) = feed_all(s.as_bytes());
        assert!(
            matches!(r, Err(Error::PartTooLarge { max: MAX_PART_BODY_BYTES, claimed }) if claimed > u64::try_from(MAX_PART_BODY_BYTES).unwrap()),
            "{claim}: {r:?}"
        );
        assert_eq!(p.buffered_len(), 0);
        assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
    }
    let s = format!(
        "--{B}\r\nContent-Type: text/plain\r\nContent-Length: 99999999999999999999999\r\n\r\n"
    );
    assert_eq!(
        feed_all(s.as_bytes()).0,
        Err(Error::PartTooLarge {
            claimed: u64::MAX,
            max: MAX_PART_BODY_BYTES
        })
    );
}

// ---- header content -------------------------------------------------------------------------

#[test]
fn rejects_a_non_numeric_content_length() {
    // A missing Content-Length is accepted since #282 (note 4.3, Q4 ruling): see
    // `a_part_without_content_length_ends_at_the_next_delimiter`.
    for bad in [
        "", "abc", "-1", "+5", "0x10", "1 2", "1e3", "\u{ff15}", "5;", "0,5",
    ] {
        let h = format!("Content-Type: text/plain\r\nContent-Length: {bad}\r\n");
        let (r, _, _) = feed_all(&with_headers(&h, ""));
        assert_eq!(r, Err(Error::InvalidContentLength), "{bad:?}");
    }
}

#[test]
fn rejects_missing_or_non_text_plain_content_type() {
    let (r, _, _) = feed_all(&with_headers("Content-Length: 0\r\n", ""));
    assert_eq!(r, Err(Error::MissingContentType));
    for bad in [
        "text/html",
        "application/json",
        "text/plainx",
        "",
        "image/jpeg",
    ] {
        let h = format!("Content-Type: {bad}\r\nContent-Length: 0\r\n");
        let (r, _, _) = feed_all(&with_headers(&h, ""));
        assert_eq!(r, Err(Error::UnexpectedContentType), "{bad:?}");
    }
}

#[test]
fn rejects_duplicated_content_headers() {
    let rows: [(&str, Error); 2] = [
        (
            "Content-Type: text/plain\r\nContent-Length: 0\r\nContent-Length: 0\r\n",
            Error::DuplicateHeader,
        ),
        (
            "Content-Type: text/plain\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n",
            Error::DuplicateHeader,
        ),
    ];
    for (h, want) in rows {
        assert_eq!(feed_all(&with_headers(h, "")).0, Err(want), "{h:?}");
    }
}

#[test]
fn a_line_that_is_not_a_header_ends_the_header_block_and_starts_the_body() {
    // #282 Q4 ruling (a), note 4.3: the block ends at the first line that is not `Name: value`.
    // These lines were MalformedHeader errors before; now they are body text, so the part is
    // counted malformed (no `Code=`), the stream goes on and the next part still parses.
    let junk = [
        "no colon here",
        " folded: x",
        ": empty-name",
        "\tfold",
        "a b: c",
        "-- not: a header",
        "--x y: z",
    ];
    // The first non-header line starts the body, so an event line after it is body text, not an
    // event: the block did not end later. (This separates "not a header" from "ignored".)
    for line in junk {
        let mut s = format!(
            "--{B}\r\nContent-Type: text/plain\r\n{line}\r\nCode=VideoMotion;action=Start;index=0\r\n"
        )
        .into_bytes();
        s.extend(part("Code=VideoMotion;action=Stop;index=0"));
        let (r, out, p) = feed_all(&s);
        assert_eq!(r, Ok(()), "{line:?}");
        assert_eq!(
            out,
            vec![ev(Code::VideoMotion, Action::Stop, Some(0))],
            "{line:?}"
        );
        assert_eq!(p.stats().malformed_parts, 1, "{line:?}");
    }
    for line in junk {
        let mut s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n{line}\r\n")
            .into_bytes();
        s.extend(part("Code=VideoMotion;action=Start;index=0"));
        let (r, out, p) = feed_all(&s);
        assert_eq!(r, Ok(()), "{line:?}");
        assert_eq!(out, vec![ev(Code::VideoMotion, Action::Start, Some(0))]);
        let st = p.stats();
        assert_eq!((st.parts, st.malformed_parts), (2, 1), "{line:?}");
    }
}

#[test]
fn header_names_are_case_insensitive() {
    let body = "Code=VideoMotion;action=Start;index=0";
    let h = format!(
        "content-type: text/plain\r\nCONTENT-LENGTH:{}\r\n",
        body.len()
    );
    // The body's line end follows it (note 4.3), which is what emits the part at its length.
    let (r, out, _) = feed_all(&with_headers(&h, &format!("{body}\r\n")));
    assert_eq!((r, out.len()), (Ok(()), 1));
}

// ---- boundary -------------------------------------------------------------------------------

#[test]
fn a_boundary_longer_than_70_bytes_is_rejected_before_any_parser_exists() {
    assert!(Boundary::new("b".repeat(70)).is_ok());
    assert_eq!(
        Boundary::new("b".repeat(71)),
        Err(BoundaryError::TooLong { len: 71 })
    );
    assert_eq!(
        Boundary::new("b".repeat(1 << 20)),
        Err(BoundaryError::TooLong { len: 1 << 20 })
    );
}

#[test]
fn a_70_byte_boundary_works_end_to_end() {
    let b = "b".repeat(70);
    let body = "Code=VideoMotion;action=Start;index=0";
    let s = format!(
        "--{b}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}\r\n",
        body.len()
    );
    let mut p = Parser::new(&Boundary::new(&b).expect("boundary"));
    let mut out = Vec::new();
    p.push(s.as_bytes(), &mut out).expect("parse");
    assert_eq!(out.len(), 1);
}

#[test]
fn only_a_delimiter_at_the_start_of_a_line_counts() {
    // The echoed Content-Type line names the boundary but is not a delimiter.
    let (r, out, _) = feed_all(&echo());
    assert_eq!((r, out.len()), (Ok(()), 0));
    // A delimiter in the middle of a line is not one.
    let mut s = format!("x--{B}\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello")
        .into_bytes();
    assert_eq!(feed_all(&s).1.len(), 0);
    // A prefix of the delimiter that fails is skipped, not remembered: the mismatching byte
    // `-` does not begin a new delimiter because no newline came before it.
    s = format!("--myb--{B}\r\nContent-Type: text/plain\r\nContent-Length: 37\r\n\r\nCode=VideoMotion;action=Start;index=0").into_bytes();
    let (r, out, _) = feed_all(&s);
    assert_eq!((r, out.len()), (Ok(()), 0));
    // ... but a mismatching newline does start a line.
    s = format!(
        "--myb\n{}",
        String::from_utf8(part("Code=VideoMotion;action=Start;index=0")).unwrap()
    )
    .into_bytes();
    assert_eq!(feed_all(&s).1.len(), 1);
    // A longer token sharing the delimiter as a prefix is a malformed delimiter, not a part.
    let s = format!("--{B}X\r\n");
    assert_eq!(feed_all(s.as_bytes()).0, Err(Error::MalformedDelimiter));
}

// ---- bodies that are not events -------------------------------------------------------------

#[test]
fn a_part_with_no_event_line_is_counted_and_the_stream_goes_on() {
    let mut s = Vec::new();
    s.extend(part("Heartbeat"));
    s.extend(part(""));
    s.extend(part("Code=VideoMotion;index=0"));
    s.extend(part("Code=VideoMotion;action=Start;index=nope"));
    s.extend(part("Code=VideoMotion;action=Start;index=0"));
    let (r, out, p) = feed_all(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![ev(Code::VideoMotion, Action::Start, Some(0))]);
    let st = p.stats();
    assert_eq!((st.parts, st.events, st.malformed_parts), (5, 1, 4));
}

#[test]
fn unknown_codes_and_actions_are_counted() {
    let mut s = Vec::new();
    s.extend(part("Code=A;action=Start"));
    s.extend(part("Code=B;action=Start"));
    s.extend(part("Code=VideoMotion;action=Wobble"));
    let (_, out, p) = feed_all(&s);
    assert_eq!(out.len(), 3);
    let st = p.stats();
    assert_eq!((st.other_codes, st.other_actions), (2, 1));
}

// ---- failure is final -----------------------------------------------------------------------

#[test]
fn after_a_framing_error_the_parser_stays_failed_and_empty() {
    let mut p = parser();
    let mut out = Vec::new();
    let bad = format!("--{B}\r\nContent-Type: text/html\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        p.push(bad.as_bytes(), &mut out),
        Err(Error::UnexpectedContentType)
    );
    assert_eq!(
        p.push(&part("Code=VideoMotion;action=Start;index=0"), &mut out),
        Err(Error::UnexpectedContentType)
    );
    assert_eq!(p.push(b"", &mut out), Err(Error::UnexpectedContentType));
    assert_eq!(out, Vec::<Event>::new());
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn every_error_message_is_nonempty_and_carries_no_stream_bytes() {
    let errors = [
        Error::PreambleTooLong { max: 1 },
        Error::MissingBoundary { max: 1 },
        Error::MalformedDelimiter,
        Error::HeaderBlockTooLarge { max: 1 },
        Error::TooManyHeaders { max: 1 },
        Error::DuplicateHeader,
        Error::InvalidContentLength,
        Error::PartTooLarge { claimed: 2, max: 1 },
        Error::MissingContentType,
        Error::UnexpectedContentType,
    ];
    let mut seen = std::collections::HashSet::new();
    for e in errors {
        let m = e.to_string();
        assert_ne!(m, "");
        assert!(seen.insert(m), "{e:?} shares a message");
    }
}

#[test]
fn a_delimiter_prefix_that_keeps_failing_still_counts_against_the_preamble_cap() {
    // "--myb" then a newline, over and over: every byte is skipped, none may go uncounted.
    let s = "--myb\n".repeat(MAX_PREAMBLE_BYTES * 2 / 6);
    let (r, _, p) = feed_all(s.as_bytes());
    assert_eq!(
        r,
        Err(Error::PreambleTooLong {
            max: MAX_PREAMBLE_BYTES
        })
    );
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn a_zero_length_part_is_counted_as_soon_as_its_line_end_arrives() {
    let h = "Content-Type: text/plain\r\nContent-Length: 0\r\n";
    // Before the line end the length is not confirmed (the next byte may be a body byte).
    let (r, _, p) = feed_all(&with_headers(h, ""));
    assert_eq!((r, p.stats().parts), (Ok(()), 0));
    let (r, out, p) = feed_all(&with_headers(h, "\r\n"));
    assert_eq!((r, out.len()), (Ok(()), 0));
    let st = p.stats();
    assert_eq!((st.parts, st.malformed_parts), (1, 1));
}

#[test]
fn whitespace_around_header_values_is_ignored() {
    let body = "Code=VideoMotion;action=Start;index=0";
    let h = format!(
        "Content-Type:\t text/plain \t;charset=x\r\nContent-Length: \t{} \t\r\n",
        body.len()
    );
    // The body's line end follows it (note 4.3), which is what emits the part at its length.
    let (r, out, _) = feed_all(&with_headers(&h, &format!("{body}\r\n")));
    assert_eq!((r, out.len()), (Ok(()), 1));
}
