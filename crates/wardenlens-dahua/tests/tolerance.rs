//! Tolerance tests for the eventManager stream parser (#282, controller ruling on note Q4,
//! amending ADR 0012 5.2). Every stream is synthetic and built from `docs/protocols/dahua-cgi.md`;
//! each test names the note section whose fact it relies on. No camera is contacted.
//!
//! The ruling: the delimiter is authoritative for where a part ends; `Content-Length` is
//! optional and an early-emit hint; the blank line after the headers is optional and the search
//! for its end never crosses the next delimiter; the part cap still holds.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    reason = "test code: small bounded sizes; a failed setup step aborts the test with its message"
)]

use wardenlens_dahua::{
    Action, Boundary, Code, Error, Event, MAX_BUFFERED_BYTES, MAX_PART_BODY_BYTES, Parser,
};

const B: &str = "myboundary";

fn parser_for(boundary: &str) -> Parser {
    Parser::new(&Boundary::new(boundary).expect("boundary"))
}

fn parser() -> Parser {
    parser_for(B)
}

fn feed_all(bytes: &[u8]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let mut p = parser();
    let mut out = Vec::new();
    let r = p.push(bytes, &mut out);
    (r, out, p)
}

fn ev(code: Code, action: Action, index: u32) -> Event {
    Event {
        code,
        action,
        index: Some(index),
    }
}

const START0: &str = "Code=VideoMotion;action=Start;index=0"; // 37 bytes (note 12.1)
const STOP0: &str = "Code=VideoMotion;action=Stop;index=0"; // 36 bytes (note 12.1)
const INFO0: &str = "Code=VideoMotionInfo;action=State;index=0"; // 41 bytes (note 12.1)

fn start0() -> Event {
    ev(Code::VideoMotion, Action::Start, 0)
}
fn stop0() -> Event {
    ev(Code::VideoMotion, Action::Stop, 0)
}

/// One part as a camera writes it: delimiter, headers, optional `Content-Length`, optional blank
/// line, body, then the line end that precedes the next delimiter.
fn build(delim: &str, eol: &str, cl: Option<&str>, blank: bool, body: &str) -> Vec<u8> {
    let cl_line = cl.map_or_else(String::new, |v| format!("Content-Length:{v}{eol}"));
    let blank_line = if blank { eol } else { "" };
    format!("{delim}{eol}Content-Type: text/plain{eol}{cl_line}{blank_line}{body}{eol}")
        .into_bytes()
}

/// The baseline part of note 4.1 to 4.3: exact length, blank line, CRLF.
fn exact(body: &str) -> Vec<u8> {
    build(
        &format!("--{B}"),
        "\r\n",
        Some(&body.len().to_string()),
        true,
        body,
    )
}

fn close() -> Vec<u8> {
    format!("--{B}--\r\n").into_bytes()
}

/// Feed `stream` whole, in every two-piece split and byte by byte; every run must agree.
fn run_all_splits(stream: &[u8]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let whole = feed_all(stream);
    for cut in 0..=stream.len() {
        let mut p = parser();
        let mut out = Vec::new();
        let first = p.push(stream.get(..cut).unwrap_or_default(), &mut out);
        let second = p.push(stream.get(cut..).unwrap_or_default(), &mut out);
        let r = first.and(second);
        assert_eq!(r, whole.0, "cut {cut}");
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
    assert_eq!(r, whole.0, "byte by byte");
    assert_eq!(out, whole.1, "byte by byte");
    assert_eq!(p.stats(), whole.2.stats(), "byte by byte");
    whole
}

// ---- the header/body separator (note 4.3) ---------------------------------------------------

#[test]
fn a_part_with_no_blank_line_after_its_headers_is_accepted() {
    // note 4.3: some firmware omits the blank line; the body starts on the line after the headers.
    let mut s = build(&format!("--{B}"), "\r\n", Some("37"), false, START0);
    s.extend(build(&format!("--{B}"), "\r\n", Some("36"), false, STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    let st = p.stats();
    assert_eq!(
        (st.parts, st.malformed_parts, st.length_mismatches),
        (2, 0, 0)
    );
}

#[test]
fn a_heartbeat_without_a_blank_line_does_not_truncate_the_next_event() {
    // note 4.3 (the #995 truncation): a heartbeat's length 9 must not be applied to the event
    // that follows; the search for the end of the headers stops at the next delimiter.
    let mut s = build(&format!("--{B}"), "\r\n", Some("9"), false, "Heartbeat");
    s.extend(build(&format!("--{B}"), "\r\n", Some("37"), false, START0));
    s.extend(build(
        &format!("--{B}"),
        "\r\n",
        Some("9"),
        false,
        "Heartbeat",
    ));
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    let st = p.stats();
    // Two heartbeats are counted malformed (no `Code=`), nothing is lost, no length disagrees.
    assert_eq!((st.parts, st.events, st.malformed_parts), (4, 2, 2));
    assert_eq!(st.length_mismatches, 0);
}

#[test]
fn a_part_whose_headers_run_into_the_next_delimiter_never_swallows_it() {
    // note 4.3: "the search for the separator must stop at the next delimiter". Headers, then
    // straight to the next delimiter: the first part has no body, the second is intact.
    let mut s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n").into_bytes();
    s.extend(exact(START0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0()]);
    let st = p.stats();
    assert_eq!((st.parts, st.malformed_parts), (2, 1));
    assert_eq!(st.length_mismatches, 1, "length 9 against an empty body");
    // The same with the spaced delimiter variant and a closing delimiter after the headers.
    let mut s = format!("-- {B}\r\nContent-Type: text/plain\r\n").into_bytes();
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out.len(), p.is_closed()), (Ok(()), 0, true));
    assert_eq!(p.stats().malformed_parts, 1);
}

#[test]
fn headers_ending_at_a_delimiter_still_need_text_plain() {
    // The delimiter ends the header block but the type rule of ADR 0012 5.2 still applies.
    let s = format!("--{B}\r\nContent-Type: text/html\r\n--{B}\r\n");
    assert_eq!(feed_all(s.as_bytes()).0, Err(Error::UnexpectedContentType));
    let s = format!("--{B}\r\n--{B}\r\n");
    assert_eq!(feed_all(s.as_bytes()).0, Err(Error::MissingContentType));
}

#[test]
fn a_bare_lf_blank_line_and_lf_only_endings_are_accepted() {
    // note 4.4 / 4.3: one client also accepts LF forms; so do we, for every line.
    let mut s = build(&format!("--{B}"), "\n", Some("37"), true, START0);
    s.extend(build(&format!("--{B}"), "\n", Some("36"), false, STOP0));
    s.extend(format!("--{B}--\n").into_bytes());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    assert!(p.is_closed());
    assert_eq!(p.stats().length_mismatches, 0);
}

// ---- Content-Length is optional and not authoritative (note 4.3) ----------------------------

#[test]
fn a_part_without_content_length_ends_at_the_next_delimiter() {
    // note 4.3: "some devices omit Content-Length entirely". The delimiter ends the part, so the
    // event comes with the next delimiter, not before.
    let first = build(&format!("--{B}"), "\r\n", None, true, START0);
    let (r, out, _) = feed_all(&first);
    assert_eq!(
        (r, out.len()),
        (Ok(()), 0),
        "no delimiter yet, nothing emitted"
    );
    let mut s = first;
    s.extend(build(&format!("--{B}"), "\r\n", None, true, STOP0));
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    let st = p.stats();
    assert_eq!(
        (st.parts, st.length_mismatches),
        (2, 0),
        "nothing declared, nothing disagrees"
    );
}

#[test]
fn neither_blank_line_nor_content_length_is_accepted() {
    // note 4.3 both quirks at once.
    let mut s = build(&format!("--{B}"), "\r\n", None, false, START0);
    s.extend(build(&format!("--{B}"), "\r\n", None, false, STOP0));
    s.extend(close());
    let (r, out, _) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
}

#[test]
fn a_content_length_longer_than_the_body_is_counted_and_the_delimiter_wins() {
    // note 4.3: [D140]'s examples give 39 and 38 for a 37-byte line. Each claimed length reaches
    // past the delimiter; the next part must come out whole and the mismatch is counted.
    for claimed in ["38", "39", "40", "100", "8192"] {
        let mut s = build(&format!("--{B}"), "\r\n", Some(claimed), true, START0);
        s.extend(exact(STOP0));
        s.extend(exact(INFO0));
        let (r, out, p) = run_all_splits(&s);
        assert_eq!(r, Ok(()), "claimed {claimed}");
        assert_eq!(
            out,
            vec![
                start0(),
                stop0(),
                ev(Code::VideoMotionInfo, Action::State, 0)
            ],
            "claimed {claimed}"
        );
        let st = p.stats();
        assert_eq!(
            (st.parts, st.length_mismatches),
            (3, 1),
            "claimed {claimed}"
        );
        assert_eq!(st.malformed_parts, 0, "claimed {claimed}");
    }
}

#[test]
fn a_content_length_that_counts_the_line_end_is_a_mismatch_but_not_an_error() {
    // note 4.3: Content-Length excludes the CRLF before the next delimiter; a value that counts
    // it (39 for 37 bytes) is wrong: the byte after those bytes is not a line end, so no early
    // emit; the part ends at the delimiter and its delimiter-delimited body is used.
    let mut s = build(&format!("--{B}"), "\r\n", Some("39"), true, START0);
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 1);
    // A value of 38 counts only the CR: also a mismatch, and the lone LF still ends the part.
    let mut s = build(&format!("--{B}"), "\r\n", Some("38"), true, START0);
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 1);
}

#[test]
fn a_content_length_shorter_than_the_body_is_counted_and_the_stream_goes_on() {
    // note 4.3 and 4.1. The camera sends nothing after a body until the next part is ready, so
    // the part is emitted when `Content-Length` bytes have arrived; a length that cuts the body
    // short and followed by a line end emits early. A length that cuts the line short is
    // followed by a body byte, not a line end (controller ruling, round 3): no early emit, the
    // delimiter-delimited body is used, the mismatch is counted.
    let body = format!("{START0}\r\ndata={{\r\n   \"Id\" : [ 0 ]\r\n}}");
    // Long enough to hold the whole first line (the only line the parser reads).
    let mut s = build(&format!("--{B}"), "\r\n", Some("37"), true, &body);
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    let st = p.stats();
    assert_eq!(
        (st.parts, st.length_mismatches, st.malformed_parts),
        (2, 1, 0)
    );
    // Shorter than the first line: the byte after the cut is not a line end, so the whole line
    // is the body (not the cut event), the mismatch is counted, nothing is fatal.
    let mut s = build(&format!("--{B}"), "\r\n", Some("20"), true, START0);
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(out, vec![start0(), stop0()]);
    let st = p.stats();
    assert_eq!(
        (st.parts, st.length_mismatches, st.malformed_parts),
        (2, 1, 0)
    );
}

#[test]
fn a_correct_content_length_is_not_a_mismatch_and_the_part_is_emitted_at_once() {
    // note 4.1 / 12 item 7: one complete part and no following delimiter: the event is out already.
    let one = build(&format!("--{B}"), "\r\n", Some("37"), true, START0);
    let (r, out, p) = run_all_splits(&one);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 0);
    // The body alone is not enough: the byte after it must be a line end (ruling, round 3).
    let body_only = one.get(..one.len() - 2).expect("strip the trailing CRLF");
    let (r, out, p) = feed_all(body_only);
    assert_eq!((r, out.len(), p.stats().parts), (Ok(()), 0, 0));
    // And with the CRLF and the next delimiter after it: still exactly one event, no mismatch.
    let mut s = one;
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

#[test]
fn an_overlong_claim_is_still_refused_without_waiting_for_the_body() {
    // note 12.5 "a value beyond the cap": the claim alone closes the stream (SEC-2).
    let claim = (MAX_PART_BODY_BYTES + 1).to_string();
    let s = build(&format!("--{B}"), "\r\n", Some(&claim), true, "");
    let (r, _, p) = feed_all(s.get(..s.len() - 2).expect("no trailing CRLF"));
    assert!(matches!(r, Err(Error::PartTooLarge { .. })), "{r:?}");
    assert_eq!(p.buffered_len(), 0);
}

// ---- delimiter forms (note 4.1) -------------------------------------------------------------

#[test]
fn the_delimiter_variants_are_accepted() {
    // note 4.1: `--myboundary`, and the one-client-observed `-- myboundary`; note 4.2:
    // `Content-Length:9` with no space (build() writes that form).
    for (first, later) in [
        (format!("--{B}"), format!("--{B}")),
        (format!("-- {B}"), format!("-- {B}")),
        (format!("--{B}"), format!("-- {B}")),
        (format!("-- {B}"), format!("--{B}")),
    ] {
        let mut s = build(&first, "\r\n", Some("37"), true, START0);
        s.extend(build(&later, "\r\n", Some("36"), true, STOP0));
        s.extend(build(&later, "\r\n", Some("9"), true, "Heartbeat"));
        s.extend(close());
        let (r, out, p) = run_all_splits(&s);
        assert_eq!(r, Ok(()), "{first:?}/{later:?}");
        assert_eq!(out, vec![start0(), stop0()], "{first:?}/{later:?}");
        assert_eq!(p.stats().parts, 3);
    }
    // The closing delimiter takes both forms too.
    let mut s = exact(START0);
    s.extend(format!("-- {B}--\r\n").into_bytes());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out.len(), p.is_closed()), (Ok(()), 1, true));
}

#[test]
fn delimiter_forms_outside_note_4_1_stay_errors() {
    // Two spaces, a tab, a space before the dashes and trailing junk are none of the recorded
    // forms: the delimiter is found only where one of them matches, and a near miss is refused.
    let after_body = |delim: &str| {
        let mut s = exact(START0);
        s.extend(format!("{delim}\r\n").into_bytes());
        s.extend(exact(STOP0));
        s.extend(close());
        s
    };
    for bad in [format!("--  {B}"), format!("--\t{B}"), format!(" --{B}")] {
        // Not a delimiter: it is text after the body, the part grows, the next real
        // delimiter ends it and nothing is lost but the stray line.
        let (r, out, p) = feed_all(&after_body(&bad));
        assert_eq!(r, Ok(()), "{bad:?}");
        assert_eq!(out, vec![start0(), stop0()], "{bad:?}");
        assert_eq!(p.stats().length_mismatches, 1, "{bad:?}");
    }
    for bad in [format!("--{B}X"), format!("--{B}-"), format!("-- {B} ")] {
        let (r, ..) = feed_all(&after_body(&bad));
        assert_eq!(r, Err(Error::MalformedDelimiter), "{bad:?}");
    }
}

#[test]
fn a_70_byte_boundary_works_in_both_delimiter_forms() {
    // note 12.6 / RFC 2046: 70 bytes is the longest boundary.
    let long = "b".repeat(70);
    for delim in [format!("--{long}"), format!("-- {long}")] {
        let mut s = build(&delim, "\r\n", Some("37"), true, START0);
        s.extend(build(&delim, "\r\n", Some("36"), true, STOP0));
        let mut p = parser_for(&long);
        let mut out = Vec::new();
        p.push(&s, &mut out).expect("parse");
        assert_eq!(out, vec![start0(), stop0()], "{}", &delim[..4]);
    }
}

#[test]
fn a_quoted_boundary_parameter_gives_the_same_stream() {
    // note 4.1 (a quoted parameter) and 3.1 (the Content-Type of the response).
    let b = Boundary::from_content_type("multipart/x-mixed-replace; boundary=\"myboundary\"")
        .expect("boundary");
    let mut p = Parser::new(&b);
    let mut out = Vec::new();
    p.push(&exact(START0), &mut out).expect("parse");
    assert_eq!(out, vec![start0()]);
}

// ---- the data field and multi-line bodies (note 5.2) ----------------------------------------

#[test]
fn the_note_12_2_multi_line_body_is_128_bytes_and_parses() {
    let body = "Code=VideoMotion;action=Start;index=0;data={\r\n   \"Id\" : [ 0 ],\r\n   \"RegionName\" : [ \"Lawn\" ],\r\n   \"SmartMotionEnable\" : false\r\n}";
    assert_eq!(body.len(), 128, "the length the note computed");
    let mut s = exact(body);
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

#[test]
fn json_data_holding_semicolons_and_equals_is_not_split() {
    // note 5.2: a rule name chosen by the user may contain `;` and `=`; the JSON is the last
    // field and is never split. The length is computed here, not hard-coded.
    let body = "Code=CrossLineDetection;action=Pulse;index=2;data={\r\n   \"Name\" : \"Gate; north;action=Stop;index=9\",\r\n   \"Note\" : \"a=b;Code=VideoMotion\"\r\n}";
    let mut s = exact(body);
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    assert_eq!(
        out,
        vec![ev(Code::Other, Action::Pulse, 2), stop0()],
        "the event is the first three fields, not the JSON's lookalikes"
    );
    let st = p.stats();
    assert_eq!((st.parts, st.other_codes, st.malformed_parts), (2, 1, 0));
}

#[test]
fn a_delimiter_lookalike_inside_a_json_body_is_text() {
    // A body line that starts like the delimiter but is not one is body text (note 4.1: a
    // delimiter line is `--` + boundary). Without a `Content-Length` the body runs to the real
    // delimiter.
    let body = format!("{START0};data={{\r\n--myb\r\n---{B}\r\n-\r\n}}");
    let mut s = build(&format!("--{B}"), "\r\n", None, true, &body);
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

// ---- the echoed header (note 3.3) ----------------------------------------------------------

fn echo_block() -> Vec<u8> {
    // The documented block of note 3.1, with the default boundary.
    b"HTTP/1.1 200 OK\r\nCache-Control: no-cache\r\nPragma: no-cache\r\nExpires: Thu, 01 Jan 2099 00:00:00 GMT\r\nConnection: close\r\nContent-Type: multipart/x-mixed-replace; boundary=myboundary\r\n\r\n".to_vec()
}

#[test]
fn the_echoed_header_before_the_first_part_is_skipped() {
    // note 3.3 (a) and the RFC 2046 preamble rule.
    let mut s = echo_block();
    assert_eq!(s.len(), 183, "the length the note computed");
    s.extend(exact(START0));
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

#[test]
fn the_echoed_header_between_two_parts_is_skipped_and_counted() {
    // note 3.3 (b), where a delimiter is expected: the block after a body is absorbed up to the
    // next delimiter (bounded by the part cap), the events on both sides are unchanged.
    let mut s = exact(START0);
    s.extend(echo_block());
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
    assert_eq!(p.stats().length_mismatches, 1);
    // Also when the first part had no Content-Length (the echo is then body text of the part).
    let mut s = build(&format!("--{B}"), "\r\n", None, true, START0);
    s.extend(echo_block());
    s.extend(exact(STOP0));
    let (r, out, _) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
}

// ---- the part cap still holds (ADR 0012 5.2, SEC-2) -----------------------------------------

fn body_of(len: usize) -> String {
    let mut b = String::from("Code=VideoMotion;action=Start;index=0;data=");
    b.push_str(&"d".repeat(len - b.len()));
    b
}

#[test]
fn a_part_over_the_cap_closes_the_stream_with_or_without_content_length() {
    for cl in [None, Some("37"), Some("8192")] {
        for len in [MAX_PART_BODY_BYTES - 1, MAX_PART_BODY_BYTES] {
            let mut s = build(&format!("--{B}"), "\r\n", cl, true, &body_of(len));
            s.extend(close());
            let (r, out, p) = feed_all(&s);
            assert_eq!((r, out.len()), (Ok(()), 1), "cl={cl:?} len={len}");
            assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
        }
        let mut s = build(
            &format!("--{B}"),
            "\r\n",
            cl,
            true,
            &body_of(MAX_PART_BODY_BYTES + 1),
        );
        s.extend(close());
        let (r, _, p) = feed_all(&s);
        assert_eq!(
            r,
            Err(Error::MissingBoundary {
                max: MAX_PART_BODY_BYTES
            }),
            "cl={cl:?}"
        );
        assert_eq!(p.buffered_len(), 0);
        assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
    }
}

#[test]
fn the_cap_is_exact_for_every_line_end_before_the_delimiter() {
    // The body is `len` bytes; the line end that precedes the delimiter is not counted, so
    // cap bytes plus CRLF, LF, or no body line end at all are accepted; cap + 1 is not.
    for eol in ["\r\n", "\n"] {
        for (len, ok) in [
            (MAX_PART_BODY_BYTES - 1, true),
            (MAX_PART_BODY_BYTES, true),
            (MAX_PART_BODY_BYTES + 1, false),
        ] {
            let mut s = build(&format!("--{B}"), eol, None, true, &body_of(len));
            s.extend(close());
            let (r, out, p) = feed_all(&s);
            assert_eq!(r.is_ok(), ok, "eol={eol:?} len={len}");
            assert_eq!(out.len(), usize::from(ok), "eol={eol:?} len={len}");
            assert!(p.buffered_len() <= MAX_BUFFERED_BYTES);
        }
    }
    // A lone CR is not a line end: cap bytes + CR + a text byte is over the cap.
    let mut body = body_of(MAX_PART_BODY_BYTES);
    body.push('\r');
    body.push('x');
    let mut s = build(&format!("--{B}"), "\r\n", None, true, &body);
    s.extend(close());
    assert_eq!(
        feed_all(&s).0,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
}

#[test]
fn a_failed_delimiter_candidate_inside_a_body_counts_against_the_cap() {
    // Lines that begin like the delimiter but fail are body bytes; they must be counted, or a
    // hostile body of such lines would grow past the cap uncounted. The first line is the
    // event; the filler is `--myb\r\n` repeated, then padded with 'p' to the exact length.
    let mut body = String::from(START0);
    body.push_str("\r\n");
    while body.len() + 7 <= MAX_PART_BODY_BYTES {
        body.push_str("--myb\r\n");
    }
    while body.len() < MAX_PART_BODY_BYTES {
        body.push('p');
    }
    assert_eq!(body.len(), MAX_PART_BODY_BYTES);
    let mut s = build(&format!("--{B}"), "\r\n", None, true, &body);
    s.extend(close());
    let (r, out, p) = feed_all(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert!(p.is_closed());
    // One more such line pushes it over.
    body.push_str("\r\n--myb");
    let mut s = build(&format!("--{B}"), "\r\n", None, true, &body);
    s.extend(close());
    assert_eq!(
        feed_all(&s).0,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
}

#[test]
fn junk_after_an_early_emitted_part_is_bounded_by_the_cap_too() {
    // Exact length and its line end, then endless text and no delimiter: the part is out, the
    // junk is counted, not buffered, and it closes the stream at the cap.
    let mut s = build(&format!("--{B}"), "\r\n", Some("37"), true, START0);
    s.extend(vec![b'j'; MAX_PART_BODY_BYTES * 3]);
    let (r, out, p) = feed_all(&s);
    assert_eq!(
        r,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
    assert_eq!(out, vec![start0()]);
    assert_eq!(p.buffered_len(), 0);
}

#[test]
fn no_delimiter_at_all_in_a_body_without_content_length_is_bounded() {
    let mut s = build(&format!("--{B}"), "\r\n", None, true, "");
    s.truncate(s.len() - 2);
    s.extend(vec![b'q'; MAX_PART_BODY_BYTES * 4]);
    let (r, _, p) = feed_all(&s);
    assert_eq!(
        r,
        Err(Error::MissingBoundary {
            max: MAX_PART_BODY_BYTES
        })
    );
    assert_eq!(p.buffered_len(), 0);
    assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
}

// ---- action words and index (note 5.1, 6) ---------------------------------------------------

#[test]
fn lower_case_actions_an_unknown_action_and_other_indexes_parse() {
    // note 12.9.
    let bodies = [
        ("Code=VideoMotion;action=start;index=1", Action::Start, 1),
        ("Code=VideoMotion;action=pulse;index=0", Action::Pulse, 0),
        ("Code=VideoMotion;action=Hangup;index=0", Action::Other, 0),
    ];
    let mut s = Vec::new();
    for (b, ..) in bodies {
        s.extend(exact(b));
    }
    s.extend(exact("Code=VideoMotion;action=Start;index=one"));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!(r, Ok(()));
    let want: Vec<Event> = bodies
        .iter()
        .map(|(_, a, i)| ev(Code::VideoMotion, *a, *i))
        .collect();
    assert_eq!(out, want);
    let st = p.stats();
    assert_eq!((st.other_actions, st.malformed_parts), (1, 1));
}

#[test]
fn a_non_header_line_still_needs_text_plain_before_it_starts_the_body() {
    // The block ended without a blank line (note 4.3): the type rule of ADR 0012 5.2 applies at
    // that point too, for a line that is body text and for a token-only line.
    for first_line in [START0, "Heartbeat"] {
        let s = format!("--{B}\r\nContent-Type: text/html\r\n{first_line}\r\n");
        assert_eq!(
            feed_all(s.as_bytes()).0,
            Err(Error::UnexpectedContentType),
            "{first_line}"
        );
        let s = format!("--{B}\r\nContent-Length: 9\r\n{first_line}\r\n");
        assert_eq!(
            feed_all(s.as_bytes()).0,
            Err(Error::MissingContentType),
            "{first_line}"
        );
    }
}

#[test]
fn a_zero_length_part_running_into_the_next_delimiter_is_not_a_mismatch() {
    // Content-Length: 0 and no body at all agree (note 4.3).
    let mut s = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n").into_bytes();
    s.extend(exact(START0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 0);
    // The same with the blank line: the empty body ends at the delimiter.
    let mut s =
        format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n").into_bytes();
    s.extend(exact(START0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

#[test]
fn a_boundary_that_starts_with_a_space_matches_its_plain_delimiter() {
    // RFC 2046 allows a space inside a boundary, also as its first byte. `--` + " ab" is then
    // the plain form; the `-- ` variant of note 4.1 is not offered for it (it would be ambiguous).
    let boundary = " ab";
    let mut s = Vec::new();
    for body in [START0, STOP0] {
        s.extend(build(
            &format!("--{boundary}"),
            "\r\n",
            Some(&body.len().to_string()),
            true,
            body,
        ));
    }
    let mut p = parser_for(boundary);
    let mut out = Vec::new();
    p.push(&s, &mut out).expect("parse");
    assert_eq!(out, vec![start0(), stop0()]);
}

#[test]
fn a_failed_candidate_in_the_preamble_or_a_body_is_text_not_a_delimiter() {
    // `--myb`, `-- myb`, `--my` then a different byte: each is a prefix that fails (note 4.1 says
    // a delimiter line is the whole `--` + boundary); the prefix bytes stay in the part.
    let body = format!("{START0};data={{\r\n--myb\r\n-- myb\r\n--my\r\n- myboundar\r\n}}");
    let mut s = b"-- myb\r\n--my\r\n".to_vec();
    s.extend(build(&format!("--{B}"), "\r\n", None, true, &body));
    s.extend(exact(STOP0));
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0(), stop0()]));
    assert_eq!(p.stats().length_mismatches, 0);
}

#[test]
fn a_spaced_delimiter_after_headers_ends_them_and_starts_the_next_part() {
    // note 4.3 with the `-- myboundary` variant of note 4.1: the headers-only part is followed by
    // a spaced delimiter, which must be recognised as a delimiter and not read as body text, or
    // the next part is swallowed.
    let mut s = format!("--{B}\r\nContent-Type: text/plain\r\n").into_bytes();
    s.extend(build(&format!("-- {B}"), "\r\n", Some("37"), true, START0));
    s.extend(close());
    let (r, out, p) = run_all_splits(&s);
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().parts, 2);
    assert!(p.is_closed());
}

#[test]
fn a_content_length_that_includes_the_line_end_is_no_early_emit() {
    // note 4.3: the byte after the counted bytes is not a line end (the length counted the line
    // end itself), so the part waits for its delimiter and is counted once it arrives.
    let head = |n: usize| {
        format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: {n}\r\n\r\n{START0}")
    };
    for (name, s) in [
        ("CR", format!("{}\r", head(38))),
        ("CRLF", format!("{}\r\n", head(39))),
        ("LF", format!("{}\n", head(38))),
    ] {
        let (r, out, p) = run_all_splits(s.as_bytes());
        assert_eq!(
            (r, out.len(), p.stats().length_mismatches),
            (Ok(()), 0, 0),
            "{name}"
        );
        let mut with_delimiter = s.into_bytes();
        if name == "CR" {
            // The CR alone is body text; complete the CRLF so the delimiter starts a line.
            with_delimiter.push(b'\n');
        }
        with_delimiter.extend(close());
        let (r, out, p) = run_all_splits(&with_delimiter);
        assert_eq!((r, out), (Ok(()), vec![start0()]), "{name}");
        assert_eq!(p.stats().length_mismatches, 1, "{name}");
    }
}

#[test]
fn a_body_ending_in_a_delimiter_lookalike_is_emitted_once_the_next_byte_rules_it_out() {
    // note 4.1 / 4.3: the last `Content-Length` byte may begin what could be the delimiter. The
    // part waits for the next byte; a line end proves it was text, and the event goes out
    // without any following delimiter. Found by the property tests (a body ending in `-`).
    for tail in ["-", "--", "--myb", "--myboundar"] {
        let body = format!("{START0};data=\n{tail}");
        let s = build(
            &format!("--{B}"),
            "\r\n",
            Some(&body.len().to_string()),
            true,
            &body,
        );
        let (r, out, p) = run_all_splits(&s);
        assert_eq!((r, out), (Ok(()), vec![start0()]), "{tail}");
        assert_eq!(p.stats().length_mismatches, 0, "{tail}");
        // Without the next byte the part is not out yet: it waits, as the Q4 ruling says.
        let (r, out, _) = feed_all(&s[..s.len() - 2]);
        assert_eq!((r, out.len()), (Ok(()), 0), "{tail}");
    }
}

// ---- round 3 controller ruling: early emit needs a line end after the length; one delimiter
// rule in every state --------------------------------------------------------------------------

fn event_with(code: Code, action: Action, index: Option<u32>) -> Event {
    Event {
        code,
        action,
        index,
    }
}

#[test]
fn a_short_content_length_never_cuts_the_event_it_emits() {
    // note 4.3 ("lengths wrong"): the byte after the counted bytes is a body byte, not a line
    // end, so there is no early emit; the delimiter-delimited body decides, and the mismatch is
    // counted. Never `index: Some(1)` for `index=12`, never a valid event for `index=0x`, never
    // `index: None` for `index=3`.
    let cases: [(&str, usize, Option<Event>); 4] = [
        (
            "Code=VideoMotion;action=Start;index=12",
            37,
            Some(event_with(Code::VideoMotion, Action::Start, Some(12))),
        ),
        ("Code=VideoMotion;action=Start;index=0x", 37, None),
        (
            "Code=VideoMotion;action=Start;index=3",
            29,
            Some(event_with(Code::VideoMotion, Action::Start, Some(3))),
        ),
        // `Stop` cut to `Sto`: the whole word is read, not `Action::Other`.
        ("Code=VideoMotion;action=Stop;index=0", 31, Some(stop0())),
    ];
    for (body, cl, want) in cases {
        for eol in ["\r\n", "\n"] {
            let mut s = build(&format!("--{B}"), eol, Some(&cl.to_string()), true, body);
            s.extend(exact(STOP0));
            let (r, out, p) = run_all_splits(&s);
            assert_eq!(r, Ok(()), "{body} {eol:?}");
            let mut expected: Vec<Event> = want.into_iter().collect();
            expected.push(stop0());
            assert_eq!(out, expected, "{body} {eol:?}");
            let st = p.stats();
            assert_eq!(st.length_mismatches, 1, "{body} {eol:?}");
            assert_eq!(st.malformed_parts, u64::from(want.is_none()), "{body}");
        }
    }
}

#[test]
fn the_event_is_emitted_only_once_the_byte_after_the_length_is_a_line_end() {
    // note 4.1 / 12 item 7 with the ruling: after the Content-Length bytes nothing is emitted until a
    // line end is seen; a lone CR waits for one more byte; CRLF and LF both confirm.
    let head = format!("--{B}\r\nContent-Type: text/plain\r\nContent-Length: 37\r\n\r\n{START0}");
    let parts_after = |tail: &str| {
        let mut p = parser();
        let mut out = Vec::new();
        p.push(format!("{head}{tail}").as_bytes(), &mut out)
            .expect("push");
        (out.len(), p.stats().parts)
    };
    assert_eq!(parts_after(""), (0, 0), "no byte after the length");
    assert_eq!(parts_after("\r"), (0, 0), "a lone CR waits");
    assert_eq!(parts_after("\r\n"), (1, 1), "CRLF confirms");
    assert_eq!(parts_after("\n"), (1, 1), "LF confirms");
    assert_eq!(
        parts_after("x"),
        (0, 0),
        "another byte: the length is wrong"
    );
    assert_eq!(
        parts_after("\rx"),
        (0, 0),
        "CR then a byte: the length is wrong"
    );
}

#[test]
fn a_heartbeat_without_a_blank_line_is_counted_when_its_line_end_arrives() {
    // note 4.3, 7.1, 12 item 7: no delimiter is needed to count it.
    for eol in ["\r\n", "\n"] {
        let head = format!("--{B}{eol}Content-Type: text/plain{eol}Content-Length:9{eol}Heartbeat");
        let mut p = parser();
        let mut out = Vec::new();
        p.push(head.as_bytes(), &mut out).expect("push");
        assert_eq!(p.stats().parts, 0, "{eol:?}: before the line end");
        p.push(eol.as_bytes(), &mut out).expect("push");
        let st = p.stats();
        assert_eq!(
            (st.parts, st.malformed_parts, st.length_mismatches),
            (1, 1, 0)
        );
        assert_eq!(out.len(), 0);
        // The delimiter that follows does not count it again.
        p.push(&exact(START0), &mut out).expect("push");
        p.push(&close(), &mut out).expect("push");
        assert_eq!((p.stats().parts, out.len()), (2, 1), "{eol:?}");
    }
}

#[test]
fn a_length_that_ends_in_a_cr_before_a_bare_lf_is_a_counted_mismatch() {
    // The body's last byte is a CR and the line end is a bare LF: the pair reads as a CRLF
    // (note 4.4), so the length (which counted the CR) is wrong by one: counted, event intact.
    let body = format!("{START0}\r");
    let s = format!(
        "--{B}\n{ct}\nContent-Length: {n}\n\n{body}\n--{B}--\n",
        ct = "Content-Type: text/plain",
        n = body.len()
    );
    let (r, out, p) = run_all_splits(s.as_bytes());
    assert_eq!((r, out), (Ok(()), vec![start0()]));
    assert_eq!(p.stats().length_mismatches, 1);
}

/// What one line does as the delimiter rule sees it, observed through a stream.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Class {
    /// The next part starts (the stream goes on, is not closed).
    Delimiter,
    Close,
    Malformed,
    /// Ordinary text.
    Text,
}

/// The continuation after the line under test: the headers and the event (`index=5`) of a part
/// that exists only if the line was a delimiter, then a whole part.
fn continuation(eol: &str) -> Vec<u8> {
    let mut s =
        format!("Content-Type: text/plain{eol}{eol}Code=VideoMotion;action=Stop;index=5{eol}")
            .into_bytes();
    s.extend(exact(START0));
    s
}

/// (result, closed, the `index=5` event came out: the line started a part).
fn observe(stream: &[u8]) -> (Result<(), Error>, bool, bool) {
    let (r, out, p) = run_all_splits(stream);
    let five = out
        .iter()
        .any(|e| e.index == Some(5) && e.action == Action::Stop);
    (r, p.is_closed(), five)
}

#[test]
fn one_delimiter_rule_decides_every_line_in_every_state() {
    // note 4.1 forms and their lookalikes; the same line, in the preamble, where a header is
    // expected, and in a body, with CRLF and with LF line ends, must give the same outcome.
    // The trailing-space form of note 4.1 (`-- myboundary `, [D140], "may be a typing error",
    // 1S weak) is not accepted as a delimiter: it is `MalformedDelimiter` everywhere.
    let table: [(&str, Class); 19] = [
        ("--myboundary", Class::Delimiter),
        ("-- myboundary", Class::Delimiter),
        ("--myboundary--", Class::Close),
        ("-- myboundary--", Class::Close),
        ("--myboundaryX", Class::Malformed),
        ("-- myboundaryX", Class::Malformed),
        ("--myboundary--X", Class::Malformed),
        ("--myboundary---", Class::Malformed),
        ("--myboundary ", Class::Malformed),
        ("-- myboundary ", Class::Malformed),
        ("--myboundary-", Class::Malformed),
        ("--myboundary\rX", Class::Malformed),
        ("--myboundary--\rX", Class::Malformed),
        ("--  myboundary", Class::Text),
        ("--myboundar", Class::Text),
        ("---myboundary", Class::Text),
        ("- -myboundary", Class::Text),
        ("--myboundar-", Class::Text),
        ("-myboundary", Class::Text),
    ];
    for (line, class) in table {
        for eol in ["\r\n", "\n"] {
            let tail = continuation(eol);
            let mut preamble = format!("{line}{eol}").into_bytes();
            preamble.extend(&tail);
            let mut header =
                format!("--{B}{eol}Content-Type: text/plain{eol}{line}{eol}").into_bytes();
            header.extend(&tail);
            let mut body = build(&format!("--{B}"), eol, None, true, STOP0);
            body.extend(format!("{line}{eol}").into_bytes());
            body.extend(&tail);
            let want = match class {
                Class::Malformed => (Err(Error::MalformedDelimiter), false, false),
                Class::Close => (Ok(()), true, false),
                Class::Delimiter => (Ok(()), false, true),
                Class::Text => (Ok(()), false, false),
            };
            for (state, stream) in [("preamble", preamble), ("header", header), ("body", body)] {
                assert_eq!(
                    observe(&stream),
                    want,
                    "{line:?} {eol:?} in {state}: {class:?}"
                );
            }
        }
    }
}
