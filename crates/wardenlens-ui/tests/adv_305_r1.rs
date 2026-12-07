//! Adversary round 1 for #305: the pure live-video modules (`stream::{queue, boxes, socket, plan, edge}`), public API
//! only. Synthetic bytes; no network, no clock ordering (the one cost test is an equal-work ratio, TEST-8).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::trivially_copy_pass_by_ref,
    reason = "test code over small synthetic constants; a failing helper must fail the test loudly"
)]

use std::time::Instant;

use wardenlens_ui::stream::boxes::{BoxReader, EndCause};
use wardenlens_ui::stream::edge::decide;
use wardenlens_ui::stream::plan::{
    Answer, Backoff, Escalation, LAG_WINDOW_MS, Profile, answer, ws_url,
};
use wardenlens_ui::stream::queue::{AppendQueue, MAX_QUEUE_BYTES, MAX_QUEUE_UNITS, Pushed};
use wardenlens_ui::stream::socket::{Event, Session};
use wardenlens_ui::stream::{EndReason, MAX_BOX, Mode, Role, Unit, UnitKind};

// ---- helpers -------------------------------------------------------------------------------------------------------

fn mk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

/// A `moof` with per-sample flags (the hub's 0x701 `trun`), sync or not.
fn moof(keyframe: bool) -> Vec<u8> {
    let sample_flags: u32 = if keyframe { 0x0200_0000 } else { 0x0101_0000 };
    let tfhd = vec![0, 0x02, 0, 0, 0, 0, 0, 1];
    let mut trun = 0x0000_0701_u32.to_be_bytes().to_vec();
    for w in [1_u32, 0, 3000, 4, sample_flags] {
        trun.extend_from_slice(&w.to_be_bytes());
    }
    let traf = [mk(b"tfhd", &tfhd), mk(b"trun", &trun)].concat();
    mk(b"moof", &mk(b"traf", &traf))
}

fn frag(keyframe: bool) -> Vec<u8> {
    [moof(keyframe), mk(b"mdat", b"data")].concat()
}

fn init_bytes() -> Vec<u8> {
    [mk(b"ftyp", b"isom"), mk(b"moov", b"moov-body")].concat()
}

fn unit(kind: UnitKind, len: usize) -> Unit {
    Unit {
        kind,
        bytes: vec![0; len],
    }
}

fn init(len: usize) -> Unit {
    unit(UnitKind::Init, len)
}

fn key(len: usize) -> Unit {
    unit(UnitKind::Fragment { keyframe: true }, len)
}

fn delta(len: usize) -> Unit {
    unit(UnitKind::Fragment { keyframe: false }, len)
}

/// A tiny deterministic generator (no clock, no OS randomness).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// ---- the append queue: "bounded in bytes and in units" -------------------------------------------------------------

/// The module docs and criterion 4 say the queue is bounded in units. Init segments bypass `fits` and are never
/// dropped, so a stream of init segments (before `sourceopen`, or while an append is in progress) grows it without
/// limit.
#[test]
fn init_segments_cannot_grow_the_queue_past_its_unit_bound() {
    let mut q = AppendQueue::new();
    for _ in 0..(MAX_QUEUE_UNITS * 4) {
        q.push(init(16));
        assert!(
            q.len() <= MAX_QUEUE_UNITS,
            "{} units queued, the bound is {MAX_QUEUE_UNITS}",
            q.len()
        );
    }
}

/// The same for the byte bound: two init segments of the largest box the reader accepts hold more than
/// `MAX_QUEUE_BYTES`.
#[test]
fn init_segments_cannot_grow_the_queue_past_its_byte_bound() {
    let mut q = AppendQueue::new();
    for _ in 0..4 {
        q.push(init(MAX_BOX));
        assert!(
            q.bytes() <= MAX_QUEUE_BYTES,
            "{} bytes queued, the bound is {MAX_QUEUE_BYTES}",
            q.bytes()
        );
    }
}

/// Reachability of the two above through the real HTTP path: the box reader accepts any number of `ftyp`+`moov`
/// pairs in one body (between complete fragments), and each becomes an `Init` unit the queue keeps. Nothing pops (the
/// `MediaSource` has not opened yet, which is exactly when the player queues without appending).
#[test]
fn a_body_that_repeats_its_init_segment_cannot_grow_the_queue_without_bound() {
    let mut reader = BoxReader::new();
    let mut q = AppendQueue::new();
    let mut body = Vec::new();
    for _ in 0..(MAX_QUEUE_UNITS + 50) {
        body.extend_from_slice(&init_bytes());
        body.extend_from_slice(&frag(true));
    }
    let pushed = reader.push(&body);
    assert_eq!(pushed.ended, None, "the reader accepts the repeated inits");
    for u in pushed.units {
        q.push(u);
    }
    assert!(
        q.len() <= MAX_QUEUE_UNITS,
        "{} units queued from one body, the bound is {MAX_QUEUE_UNITS}",
        q.len()
    );
}

/// The reader accepts an `ftyp` and a `moov` of up to `MAX_BOX` each and joins them into one init unit of about
/// 16 MiB; the queue takes it although it is over `MAX_QUEUE_BYTES` (the doc says the largest unit a stream carries
/// fits in an empty queue).
#[test]
fn the_largest_init_unit_the_reader_emits_fits_the_queue_bound() {
    let mut reader = BoxReader::new();
    let big = MAX_BOX - 8;
    let mut units = Vec::new();
    units.extend(reader.push(&mk(b"ftyp", &vec![0; big])).units);
    let pushed = reader.push(&mk(b"moov", &vec![0; big]));
    assert_eq!(pushed.ended, None);
    units.extend(pushed.units);
    assert_eq!(units.len(), 1);
    let mut q = AppendQueue::new();
    q.push(units.remove(0));
    assert!(
        q.bytes() <= MAX_QUEUE_BYTES,
        "an init unit of {} bytes is queued, the bound is {MAX_QUEUE_BYTES}",
        q.bytes()
    );
}

/// Multi-tick simulation with one init and a random mix of keyframes, deltas, sizes and pops: the byte count equals
/// the sum of the queued units, both bounds hold, and the first fragment queued after any drop is a keyframe.
#[test]
fn a_long_fragment_stream_keeps_both_bounds_and_always_resumes_at_a_keyframe() {
    let mut rng = Lcg(305);
    let mut q = AppendQueue::new();
    q.push(init(1000));
    // Mirror of what the decoder would receive next: after a drop, the next fragment out must be a keyframe.
    let mut must_start_with_key = false;
    let mut popped_init = false;
    for tick in 0..200_000_u32 {
        let r = rng.below(100);
        if r < 70 {
            let len = if rng.below(50) == 0 {
                usize::try_from(rng.below(u64::try_from(MAX_BOX).unwrap())).unwrap()
            } else {
                usize::try_from(rng.below(200_000)).unwrap()
            };
            let u = if rng.below(10) == 0 {
                key(len)
            } else {
                delta(len)
            };
            match q.push(u) {
                Pushed::OverflowSkipping { .. } | Pushed::OverflowResumed { .. } => {
                    must_start_with_key = true;
                }
                Pushed::Queued | Pushed::Skipped => {}
            }
        } else if let Some(u) = q.pop() {
            if u.is_init() {
                popped_init = true;
            } else if must_start_with_key {
                assert!(
                    u.is_entry_point(),
                    "tick {tick}: a delta was appended right after a drop"
                );
                must_start_with_key = false;
            }
        }
        assert!(q.len() <= MAX_QUEUE_UNITS, "tick {tick}");
        assert!(q.bytes() <= MAX_QUEUE_BYTES, "tick {tick}");
    }
    assert!(popped_init);
    let rest: usize = std::iter::from_fn(|| q.pop()).map(|u| u.bytes.len()).sum();
    assert_eq!(q.bytes(), 0);
    let _ = rest;
}

// ---- the box reader ------------------------------------------------------------------------------------------------

/// Splitting a body at every pair of points gives the same units and the same end as one chunk.
#[test]
fn every_three_way_split_of_a_body_reads_the_same() {
    let body = [
        init_bytes(),
        frag(true),
        frag(false),
        mk(b"free", b"xyz"),
        frag(false),
        mk(b"wlnd", &[1]),
    ]
    .concat();
    let whole = {
        let mut r = BoxReader::new();
        let p = r.push(&body);
        assert_eq!(p.ended, None);
        (p.units, r.finish())
    };
    assert_eq!(whole.0.len(), 4);
    assert_eq!(whole.1.reason, EndReason::Restarted);
    assert_eq!(whole.1.cause, EndCause::EndBox);
    for a in 0..=body.len() {
        for b in a..=body.len() {
            let mut r = BoxReader::new();
            let mut units = Vec::new();
            for chunk in [&body[..a], &body[a..b], &body[b..]] {
                let p = r.push(chunk);
                assert_eq!(p.ended, None, "split {a}/{b}");
                units.extend(p.units);
            }
            assert_eq!(units, whole.0, "split {a}/{b}");
            assert_eq!(r.finish(), whole.1, "split {a}/{b}");
        }
    }
}

/// A header above the bound is refused as soon as its 8 bytes are in, before the reader buffers the body.
#[test]
fn an_oversized_box_is_refused_from_its_header_alone_whatever_the_chunking() {
    let size = u32::try_from(MAX_BOX + 1).unwrap();
    let mut head = size.to_be_bytes().to_vec();
    head.extend_from_slice(b"mdat");
    let mut r = BoxReader::new();
    r.push(&init_bytes());
    for (i, byte) in head.iter().enumerate() {
        let p = r.push(&[*byte]);
        if i < 7 {
            assert_eq!(p.ended, None, "byte {i}");
        } else {
            assert!(p.ended.is_some(), "refused at the 8th byte");
        }
    }
    assert_eq!(r.finish().reason, EndReason::SourceLost);
}

/// Equal-work ratio (TEST-8): reading N small boxes must cost about the same whether they arrive as one chunk or as N
/// chunks. `buf.drain(..size)` at the front of the buffer moves the rest of the chunk for every box, so one chunk of N
/// boxes costs O(N^2) bytes moved (1 MiB of 8-byte boxes: about 4 s against 5 ms, release build).
#[test]
fn many_small_boxes_in_one_chunk_cost_about_the_same_as_in_many_chunks() {
    const N: usize = 128 * 1024;
    let one_box = mk(b"free", &[]);
    let body: Vec<u8> = one_box.repeat(N);

    let t = Instant::now();
    let mut r = BoxReader::new();
    for chunk in body.chunks(one_box.len()) {
        assert_eq!(r.push(chunk).ended, None);
    }
    let many = t.elapsed();

    let t = Instant::now();
    let mut r = BoxReader::new();
    assert_eq!(r.push(&body).ended, None);
    let one = t.elapsed();

    let ratio = one.as_secs_f64() / many.as_secs_f64().max(1e-6);
    assert!(
        ratio < 20.0,
        "one chunk took {one:?}, the same boxes one per chunk {many:?} (ratio {ratio:.1})"
    );
}

// ---- the WebSocket messages ----------------------------------------------------------------------------------------

/// The schema says clients ignore unknown `type` values. A `type` written with a JSON escape is still a string; the
/// borrowed `&str` field cannot hold an unescaped copy, so serde fails and the stream ends as `source_lost`.
#[test]
fn an_unknown_type_written_with_a_json_escape_is_ignored() {
    let mut s = Session::new();
    let msg = "{\"v\":1,\"type\":\"stat\\u0073\"}";
    assert_eq!(s.on_text(msg), Event::Nothing);
    assert!(!s.is_over());
}

/// An `end` whose reason is written with a JSON escape (valid JSON, schema-valid) is still that reason.
#[test]
fn an_end_reason_written_with_a_json_escape_is_read() {
    let mut s = Session::new();
    let msg = "{\"v\":1,\"type\":\"end\",\"reason\":\"lagge\\u0064\"}";
    match s.on_text(msg) {
        Event::Ended(e) => assert_eq!(e.reason, EndReason::Lagged, "{e:?}"),
        other => panic!("{other:?}"),
    }
}

/// A later message type that reuses a known field name with another JSON type must be ignored like any unknown type
/// (the schema: clients ignore unknown types and fields), not end the stream.
#[test]
fn an_unknown_type_with_a_differently_typed_known_field_is_ignored() {
    let mut s = Session::new();
    for msg in [
        r#"{"v":1,"type":"stats","width":"wide"}"#,
        r#"{"v":1,"type":"stats","reason":5}"#,
        r#"{"v":1,"type":"stats","mime":{"a":1}}"#,
    ] {
        assert_eq!(s.on_text(msg), Event::Nothing, "{msg}");
        assert!(!s.is_over(), "{msg}");
    }
}

/// The binary bound is exact: `MAX_BOX` is a fragment, `MAX_BOX + 1` ends the stream.
#[test]
fn the_binary_bound_is_exact_in_every_phase_after_init() {
    let init_msg = r#"{"v":1,"type":"init","mime":"video/mp4","width":1,"height":1,"stream":"main","mode":"all"}"#;
    let mut s = Session::new();
    assert!(matches!(s.on_text(init_msg), Event::Info(_)));
    assert!(matches!(s.on_binary(vec![0; MAX_BOX]), Event::Unit(u) if u.is_init()));
    assert!(matches!(s.on_binary(vec![0; MAX_BOX]), Event::Unit(u) if !u.is_init()));
    assert!(
        matches!(s.on_binary(vec![0; MAX_BOX + 1]), Event::Ended(e) if e.reason == EndReason::SourceLost)
    );
    assert_eq!(s.on_binary(vec![0; MAX_BOX + 1]), Event::Nothing);
}

// ---- plan ----------------------------------------------------------------------------------------------------------

#[test]
fn ws_url_stays_on_the_page_origin_for_any_path() {
    for path in [
        "//evil.example/x",
        "/\\evil.example",
        "/@evil.example",
        "/a?b=//c",
    ] {
        let url = ws_url("https:", "nvr.lan:8443", path).unwrap();
        assert!(url.starts_with("wss://nvr.lan:8443/"), "{url}");
    }
    for host in ["a@b", "a/b", "a b", "a\\b", "", "a?b", "a#b", "a%40b"] {
        assert_eq!(ws_url("https:", host, "/x"), None, "{host:?}");
    }
    for proto in ["ws:", "wss:", "file:", "HTTPS:", "https"] {
        assert_eq!(ws_url(proto, "h", "/x"), None, "{proto:?}");
    }
    assert_eq!(ws_url("https:", "h", "x"), None);
}

#[test]
fn backoff_delays_stay_in_half_to_whole_step_and_never_reach_zero() {
    let mut b = Backoff::new();
    let mut step = 500_u32;
    for _ in 0..100 {
        for jitter in [0, 1, 999, 1000, u32::MAX] {
            let mut probe = b;
            let d = probe.next_delay_ms(jitter);
            assert!(d >= step / 2 && d <= step, "{d} for step {step}");
            assert!(d > 0);
        }
        b.next_delay_ms(500);
        step = (step * 2).min(8000);
    }
    b.connection_ended(9_999);
    assert_eq!(b.next_delay_ms(1000), 8000);
    b.connection_ended(10_000);
    assert_eq!(b.next_delay_ms(1000), 500);
}

#[test]
fn lagged_ends_escalate_main_to_sub_to_keyframes_and_stop_there() {
    let mut e = Escalation::new(Profile {
        stream: Role::Main,
        mode: Mode::All,
    });
    let mut t = 0;
    let mut steps = Vec::new();
    for _ in 0..12 {
        t += 1000;
        if let Some(p) = e.on_end(EndReason::Lagged, t) {
            steps.push(p);
        }
    }
    assert_eq!(
        steps,
        [
            Profile {
                stream: Role::Sub,
                mode: Mode::All
            },
            Profile {
                stream: Role::Sub,
                mode: Mode::Keyframes
            }
        ]
    );
    // Spaced wider than the window: never.
    let mut e = Escalation::new(Profile {
        stream: Role::Main,
        mode: Mode::All,
    });
    for i in 1..20_u64 {
        assert_eq!(e.on_end(EndReason::Lagged, i * (LAG_WINDOW_MS + 1)), None);
    }
    // Other reasons never escalate.
    for r in [EndReason::SourceLost, EndReason::Auth, EndReason::Shutdown] {
        for i in 0..10 {
            assert_eq!(e.on_end(r, i), None);
        }
    }
}

#[test]
fn http_answers_follow_the_adr_table() {
    assert_eq!(answer(503, Some("use_ws"), None), Answer::UseWs);
    assert_eq!(
        answer(403, Some("transport_not_allowed"), None),
        Answer::UseWs
    );
    assert_eq!(
        answer(503, Some("connection_busy"), Some(0)),
        Answer::Retry { after_secs: 1 }
    );
    assert_eq!(
        answer(429, None, Some(u32::MAX)),
        Answer::Retry { after_secs: 60 }
    );
    assert_eq!(answer(401, Some("use_ws"), None), Answer::SessionEnded);
    assert_eq!(
        answer(404, Some("use_ws"), None),
        Answer::Refused(wardenlens_ui::stream::plan::Why::NotFound)
    );
}

// ---- the live-edge policy ------------------------------------------------------------------------------------------

/// Idempotence over random buffered ranges: where the policy seeks, it does not seek again.
#[test]
fn a_seek_target_is_never_itself_a_seek() {
    let mut rng = Lcg(8);
    for _ in 0..100_000 {
        let n = usize::try_from(rng.below(4) + 1).unwrap();
        let mut t = f64::from(u32::try_from(rng.below(1000)).unwrap()) / 10.0;
        let mut ranges = Vec::new();
        for _ in 0..n {
            let start = t + f64::from(u32::try_from(rng.below(30)).unwrap()) / 10.0;
            let end = start + f64::from(u32::try_from(rng.below(30)).unwrap()) / 10.0;
            ranges.push((start, end));
            t = end + 0.01;
        }
        let current = f64::from(u32::try_from(rng.below(2000)).unwrap()) / 10.0 - 20.0;
        if let Some(target) = decide(current, &ranges).seek_to {
            assert_eq!(
                decide(target, &ranges).seek_to,
                None,
                "{current} {ranges:?}"
            );
        }
    }
}
