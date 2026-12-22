//! Adversary round 2 (#282): attacks on the early emit, the optional blank line and the
//! delimiter tolerance. Every stream is synthetic, built from `docs/protocols/dahua-cgi.md`
//! (note sections named per test). No camera is contacted.
#![expect(
    clippy::expect_used,
    reason = "test code: small bounded sizes; a failed setup step aborts the test with its message"
)]

use wardenlens_dahua::{
    Action, Boundary, Code, Error, Event, MAX_BUFFERED_BYTES, MAX_PART_BODY_BYTES, Parser,
};

const B: &str = "myboundary";

fn parser() -> Parser {
    Parser::new(&Boundary::new(B).expect("boundary"))
}

fn feed_all(bytes: &[u8]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let mut p = parser();
    let mut out = Vec::new();
    let r = p.push(bytes, &mut out);
    (r, out, p)
}

/// Whole, every two-piece split and byte by byte must agree.
fn run_all_splits(stream: &[u8]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let whole = feed_all(stream);
    for cut in 0..=stream.len() {
        let mut p = parser();
        let mut out = Vec::new();
        let first = p.push(stream.get(..cut).unwrap_or_default(), &mut out);
        let second = p.push(stream.get(cut..).unwrap_or_default(), &mut out);
        assert_eq!(first.and(second), whole.0, "cut {cut}");
        assert_eq!(out, whole.1, "cut {cut}");
        assert_eq!(p.stats(), whole.2.stats(), "cut {cut}");
        assert!(p.buffered_len() <= MAX_BUFFERED_BYTES);
    }
    let mut p = parser();
    let mut out = Vec::new();
    let mut r = Ok(());
    for b in stream {
        r = r.and(p.push(std::slice::from_ref(b), &mut out));
    }
    assert_eq!((r, &out), (whole.0, &whole.1), "byte by byte");
    assert_eq!(p.stats(), whole.2.stats(), "byte by byte");
    whole
}

fn part(cl: Option<usize>, blank: bool, body: &str) -> Vec<u8> {
    let cl_line = cl.map_or_else(String::new, |n| format!("Content-Length: {n}\r\n"));
    let blank_line = if blank { "\r\n" } else { "" };
    format!("--{B}\r\nContent-Type: text/plain\r\n{cl_line}{blank_line}{body}\r\n").into_bytes()
}

fn exact(body: &str) -> Vec<u8> {
    part(Some(body.len()), true, body)
}

const STOP0: &str = "Code=VideoMotion;action=Stop;index=0"; // 36 bytes (note 12.1)

fn stop0() -> Event {
    Event {
        code: Code::VideoMotion,
        action: Action::Stop,
        index: Some(0),
    }
}

// ---- early emit vs. the delimiter (ADR 0012 5.2 #282 amendment: "a Content-Length that
// disagrees with the delimiter-delimited body is counted ... and the delimiter-delimited body is
// used") -------------------------------------------------------------------------------------

/// A `Content-Length` shorter than the body (note 4.3: lengths "not always reliable") must never
/// turn the part into a *different valid* event from the one the delimiter-delimited body holds.
/// Emitting nothing (a counted malformed part, the driver doc's residual) or the right event are
/// both acceptable; a wrong channel, a dropped index or an event out of a malformed body is not.
#[test]
fn a_short_content_length_never_emits_an_event_the_delimited_body_does_not_hold() {
    // (full body, Content-Length, what the delimiter-delimited body says)
    let cases: [(&str, usize, Option<Event>); 4] = [
        // index=12 cut to index=1: a different channel.
        (
            "Code=VideoMotion;action=Start;index=12",
            37,
            Some(Event {
                code: Code::VideoMotion,
                action: Action::Start,
                index: Some(12),
            }),
        ),
        // cut before `;index=`: the channel is lost but the event is still emitted.
        (
            "Code=VideoMotion;action=Start;index=3",
            29,
            Some(Event {
                code: Code::VideoMotion,
                action: Action::Start,
                index: Some(3),
            }),
        ),
        // A malformed body (bad index) becomes a valid event when cut.
        ("Code=VideoMotion;action=Start;index=0x", 37, None),
        // `VideoMotionInfo` cut to `VideoMotion`: a different code is out of reach (no action
        // yet), but `Stop` cut to `Sto` is `Other`; check a cut that keeps a valid shape.
        (
            "Code=VideoMotion;action=Start;index=7;data={}",
            36,
            Some(Event {
                code: Code::VideoMotion,
                action: Action::Start,
                index: Some(7),
            }),
        ),
    ];
    let mut failures = Vec::new();
    for (body, cl, delimited) in cases {
        let mut stream = part(Some(cl), true, body);
        stream.extend(exact(STOP0));
        let (r, out, p) = run_all_splits(&stream);
        assert_eq!(r, Ok(()), "{body}");
        assert_eq!(out.last(), Some(&stop0()), "{body}: the next part is whole");
        assert_eq!(p.stats().length_mismatches, 1, "{body}");
        let first: Vec<Event> = out.iter().copied().filter(|e| *e != stop0()).collect();
        let ok = match (first.as_slice(), delimited) {
            ([], _) => true,
            ([e], Some(d)) => *e == d,
            _ => false,
        };
        if !ok {
            failures.push(format!(
                "{body:?} with Content-Length {cl}: emitted {first:?}, delimited body holds {delimited:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// ---- latency of the documented quirk (note 4.3, 7.1, 11.1: 2.640 firmware heartbeats have no
// blank line; note 4.1 INF and 12 item 7: emit at Content-Length, no wait for the next delimiter) ---

#[test]
fn a_heartbeat_without_a_blank_line_is_counted_without_waiting_for_the_next_delimiter() {
    for eol in ["\r\n", "\n"] {
        let s =
            format!("--{B}{eol}Content-Type: text/plain{eol}Content-Length: 9{eol}Heartbeat{eol}");
        let (r, out, p) = feed_all(s.as_bytes());
        assert_eq!((r, out.len()), (Ok(()), 0), "{eol:?}");
        // #318 reads `Stats::parts` as "the connection is alive" (driver doc); the heartbeat
        // must count when its 9 bytes are in, as it does with the blank line.
        assert_eq!(
            p.stats().parts,
            1,
            "{eol:?}: heartbeat held back until the next part"
        );
    }
}

#[test]
fn a_heartbeat_with_a_blank_line_is_counted_at_once_control() {
    // The body's line end follows it (note 4.3; ruling round 3): that is what confirms the length.
    let s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\nHeartbeat\r\n");
    let (r, _, p) = feed_all(s.as_bytes());
    assert_eq!(r, Ok(()));
    assert_eq!(p.stats().parts, 1);
}

#[test]
fn an_event_without_a_blank_line_is_emitted_at_its_content_length() {
    // note 4.3 + 12 item 7: no blank line, exact length, no following delimiter.
    let body = "Code=VideoMotion;action=Stop;index=0";
    let s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 36\r\n{body}\r\n");
    let (r, out, _) = run_all_splits(s.as_bytes());
    assert_eq!((r, out), (Ok(()), vec![stop0()]));
}

// ---- one part, one event: bytes after the early emit cannot forge a second event -----------

#[test]
fn bytes_after_an_early_emitted_part_never_give_a_second_event() {
    // Exact length, then a second event line before the delimiter: one part, one event.
    let body = "Code=VideoMotion;action=Stop;index=0";
    let mut s = part(Some(body.len()), true, body);
    s.extend(b"Code=VideoMotion;action=Start;index=5\r\nCode=VideoMotion;action=Start;index=6\r\n");
    s.extend(format!("--{B}--\r\n").into_bytes());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![stop0()]));
    let st = p.stats();
    assert_eq!((st.parts, st.events, st.length_mismatches), (1, 1, 1));
    assert!(p.is_closed());
}

#[test]
fn content_length_zero_then_a_real_event_gives_one_part_and_one_event() {
    // CL 0 followed by a body byte (not a line end) is a wrong length (controller ruling,
    // round 3): no early emit, the delimiter-delimited body is the part's one event, counted
    // as a mismatch. Round 2 emitted a malformed part and dropped the event; the property that
    // no byte after a part gives a second event is kept (`bytes_after_..._second_event`).
    let mut s = part(Some(0), true, "Code=VideoMotion;action=Start;index=0");
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    let start = Event {
        code: Code::VideoMotion,
        action: Action::Start,
        index: Some(0),
    };
    assert_eq!((r, out), (Ok(()), vec![start, stop0()]));
    let st = p.stats();
    assert_eq!(
        (st.parts, st.malformed_parts, st.length_mismatches),
        (2, 0, 1)
    );
}

// ---- the delimiter rule holds in every state (SEC-10): the driver doc says
// "`--myboundaryX` is a `MalformedDelimiter` error, not text" --------------------------------

#[test]
fn a_boundary_followed_by_text_is_malformed_in_the_preamble_and_in_a_body() {
    let s = format!("--{B}X\r\n");
    assert_eq!(feed_all(s.as_bytes()).0, Err(Error::MalformedDelimiter));
    let mut s = part(None, true, STOP0);
    s.extend(format!("--{B}X\r\n").into_bytes());
    assert_eq!(feed_all(&s).0, Err(Error::MalformedDelimiter));
}

#[test]
fn a_boundary_followed_by_text_is_malformed_after_part_headers_too() {
    // The same line where the next header or the blank line is expected (note 4.3: the headers
    // may run into the next delimiter). In the preamble and in a body it is fatal; here it is
    // silently read as body text.
    let mut failures = Vec::new();
    for line in [
        format!("--{B}X"),
        format!("-- {B}X"),
        format!("--{B} "),
        format!("--{B}--X"),
    ] {
        let s = format!("--{B}\r\nContent-Type: text/plain\r\n{line}\r\n");
        let in_body = {
            let mut b = part(None, true, STOP0);
            b.extend(format!("{line}\r\n").into_bytes());
            let (r, _, p) = feed_all(&b);
            (r, p.is_closed())
        };
        let (r, _, p) = feed_all(s.as_bytes());
        if (r, p.is_closed()) != in_body {
            failures.push(format!(
                "{line:?}: after headers {:?}, in a body {in_body:?}",
                (r, p.is_closed())
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// ---- caps hold with every tolerated form ----------------------------------------------------

#[test]
fn a_no_blank_line_part_without_content_length_is_bounded_by_the_part_cap() {
    let mut s = format!("--{B}\r\nContent-Type: text/plain\r\nCode=").into_bytes();
    s.extend(vec![b'a'; MAX_PART_BODY_BYTES * 2]);
    let (r, out, p) = feed_all(&s);
    assert_eq!(
        r,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
    assert_eq!(out, Vec::<Event>::new());
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn many_near_delimiter_lines_in_one_body_stay_within_the_cap() {
    // Every line is a 1-byte-short delimiter candidate; each failed candidate counts against
    // the 8 KiB cap, so the stream ends with MissingBoundary, buffer never above the cap.
    let mut p = parser();
    let mut out = Vec::new();
    p.push(&part(None, true, ""), &mut out).expect("head");
    let line = format!("--{}\r\n", &B[..B.len() - 1]);
    let mut r = Ok(());
    for _ in 0..(MAX_PART_BODY_BYTES / line.len() + 2) {
        r = p.push(line.as_bytes(), &mut out);
        assert!(p.buffered_len() <= MAX_BUFFERED_BYTES);
        if r.is_err() {
            break;
        }
    }
    assert_eq!(
        r,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
}
