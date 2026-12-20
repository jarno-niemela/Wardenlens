//! Property tests (TEST-3): hostile and truncated input never panics, the buffer cap holds at
//! every step, chunking never changes the result, and well-formed streams with hostile
//! components agree with an independent model.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    reason = "test code: small bounded counters; a failed setup step aborts the test with its message"
)]

use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use wardenlens_dahua::{Action, Boundary, Code, Error, Event, MAX_BUFFERED_BYTES, Parser};

const B: &str = "myboundary";

fn parser() -> Parser {
    Parser::new(&Boundary::new(B).expect("boundary"))
}

fn part(body: &[u8]) -> Vec<u8> {
    let mut s = format!(
        "--{B}\r\nContent-Type: text/plain\r\nContent-Length:{}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    s.extend_from_slice(body);
    s.extend_from_slice(b"\r\n");
    s
}

/// Feed `bytes` in pieces of the given sizes (cycled), checking the cap after every piece.
fn feed_chunked(bytes: &[u8], sizes: &[usize]) -> (Result<(), Error>, Vec<Event>, Parser) {
    let mut p = parser();
    let mut out = Vec::new();
    let mut rest = bytes;
    let mut i = 0;
    let mut result = Ok(());
    while !rest.is_empty() {
        let n = sizes
            .get(i % sizes.len().max(1))
            .copied()
            .unwrap_or(1)
            .clamp(1, rest.len());
        i += 1;
        let (now, later) = rest.split_at(n);
        rest = later;
        result = p.push(now, &mut out);
        assert!(
            p.buffered_len() <= MAX_BUFFERED_BYTES,
            "buffered {}",
            p.buffered_len()
        );
        assert_eq!(p.buffer_capacity(), MAX_BUFFERED_BYTES);
        if result.is_err() {
            assert_eq!(p.buffered_len(), 0);
            break;
        }
    }
    (result, out, p)
}

fn code_of(i: usize) -> (&'static str, Code) {
    match i % 4 {
        0 => ("VideoMotion", Code::VideoMotion),
        1 => ("VideoMotionInfo", Code::VideoMotionInfo),
        2 => ("RtspSessionDisconnect", Code::RtspSessionDisconnect),
        _ => ("Whatever", Code::Other),
    }
}

fn action_of(i: usize) -> (&'static str, Action) {
    match i % 5 {
        0 => ("Start", Action::Start),
        1 => ("Stop", Action::Stop),
        2 => ("State", Action::State),
        3 => ("Pulse", Action::Pulse),
        _ => ("Zap", Action::Other),
    }
}

/// A well-formed part with a hostile (arbitrary, multibyte) `data=` component, plus the event
/// the independent model expects.
fn arb_part() -> impl Strategy<Value = (Vec<u8>, Event)> {
    (
        0usize..4,
        0usize..5,
        prop::option::of(any::<u32>()),
        ".{0,200}",
        prop::collection::vec(any::<u8>(), 0..64),
    )
        .prop_map(|(c, a, idx, text, junk)| {
            let (cs, code) = code_of(c);
            let (as_, action) = action_of(a);
            let mut body = format!("Code={cs};action={as_}").into_bytes();
            if let Some(i) = idx {
                body.extend(format!(";index={i}").into_bytes());
            }
            body.extend(b";data=");
            body.extend(text.as_bytes());
            // Junk after a newline: later lines are never read as events.
            body.push(b'\n');
            body.extend(junk);
            (
                part(&body),
                Event {
                    code,
                    action,
                    index: idx,
                },
            )
        })
}

fn arb_chunks() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(1usize..400, 1..8)
}

proptest! {
    #![proptest_config(Config { cases: 512, ..Config::default() })]

    #[test]
    fn arbitrary_bytes_never_panic_and_never_exceed_the_cap(
        bytes in prop::collection::vec(any::<u8>(), 0..20_000),
        sizes in arb_chunks(),
    ) {
        let _ = feed_chunked(&bytes, &sizes);
    }

    #[test]
    fn well_formed_streams_with_hostile_components_match_the_model(
        parts in prop::collection::vec(arb_part(), 0..12),
        sizes in arb_chunks(),
        echo in prop::bool::ANY,
    ) {
        let mut stream = Vec::new();
        if echo {
            stream.extend(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=myboundary\r\n\r\n");
        }
        let mut want = Vec::new();
        for (bytes, event) in &parts {
            stream.extend(bytes);
            want.push(*event);
        }
        let (r, out, p) = feed_chunked(&stream, &sizes);
        prop_assert_eq!(r, Ok(()));
        prop_assert_eq!(&out, &want);
        prop_assert_eq!(p.stats().events, u64::try_from(want.len()).unwrap());
        prop_assert_eq!(p.stats().malformed_parts, 0);
    }

    #[test]
    fn chunking_never_changes_the_outcome_even_for_hostile_streams(
        parts in prop::collection::vec(arb_part(), 1..6),
        flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..6),
        sizes in arb_chunks(),
    ) {
        let mut stream: Vec<u8> = parts.iter().flat_map(|(b, _)| b.clone()).collect();
        for (at, v) in &flips {
            let i = at.index(stream.len());
            stream[i] = *v;
        }
        let (r1, o1, _) = feed_chunked(&stream, &[stream.len().max(1)]);
        let (r2, o2, _) = feed_chunked(&stream, &sizes);
        let (r3, o3, _) = feed_chunked(&stream, &[1]);
        prop_assert_eq!(&r1, &r2);
        prop_assert_eq!(&r1, &r3);
        prop_assert_eq!(&o1, &o2);
        prop_assert_eq!(&o1, &o3);
    }

    #[test]
    fn every_prefix_of_a_stream_yields_a_prefix_of_its_events(
        parts in prop::collection::vec(arb_part(), 1..5),
        cut in any::<prop::sample::Index>(),
    ) {
        let stream: Vec<u8> = parts.iter().flat_map(|(b, _)| b.clone()).collect();
        let (_, full, _) = feed_chunked(&stream, &[7]);
        let n = cut.index(stream.len() + 1);
        let (r, partial, _) = feed_chunked(&stream[..n], &[5]);
        prop_assert_eq!(r, Ok(()));
        prop_assert!(partial.len() <= full.len());
        prop_assert_eq!(&partial[..], &full[..partial.len()]);
    }
}

#[test]
fn truncation_sweep_over_every_prefix_length() {
    let mut stream = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    for body in [
        "Code=VideoMotion;action=Start;index=0",
        "Code=VideoMotionInfo;action=State;index=0",
    ] {
        stream.extend(part(body.as_bytes()));
    }
    let full = feed_chunked(&stream, &[3]).1;
    assert_eq!(full.len(), 2);
    let mut counts = [0usize; 3];
    for n in 0..=stream.len() {
        let (r, out, p) = feed_chunked(&stream[..n], &[2]);
        assert_eq!(r, Ok(()), "prefix {n}");
        assert_eq!(&out[..], &full[..out.len()], "prefix {n}");
        assert!(p.buffered_len() <= MAX_BUFFERED_BYTES);
        counts[out.len()] += 1;
    }
    // The sweep reaches every outcome, not only the empty one.
    assert!(counts.iter().all(|c| *c > 0), "{counts:?}");
}

/// The mutation generator must reach the deep states: count how often a mutated stream still
/// produced an event, and how often it hit a framing error (a generator that only ever failed
/// at the first byte would prove nothing).
#[test]
fn mutated_streams_reach_both_events_and_errors() {
    let strategy = (
        prop::collection::vec(arb_part(), 1..5),
        prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..4),
        arb_chunks(),
    );
    let (with_events, with_errors) = (std::cell::Cell::new(0u32), std::cell::Cell::new(0u32));
    let mut runner = TestRunner::new(Config {
        cases: 400,
        ..Config::default()
    });
    runner
        .run(&strategy, |(parts, flips, sizes)| {
            let mut stream: Vec<u8> = parts.iter().flat_map(|(b, _)| b.clone()).collect();
            for (at, v) in &flips {
                let i = at.index(stream.len());
                stream[i] = *v;
            }
            let (r, out, _) = feed_chunked(&stream, &sizes);
            with_events.set(with_events.get() + u32::from(!out.is_empty()));
            with_errors.set(with_errors.get() + u32::from(r.is_err()));
            Ok(())
        })
        .expect("properties hold");
    let (with_events, with_errors) = (with_events.get(), with_errors.get());
    assert!(with_events > 50, "events in {with_events} of 400");
    assert!(with_errors > 10, "errors in {with_errors} of 400");
}
