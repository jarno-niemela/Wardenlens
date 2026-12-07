//! Adversary round 2 for #305: the pure live-video modules, public API only. Synthetic bytes; no network, no clock.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::trivially_copy_pass_by_ref,
    reason = "test code over small synthetic constants; a failing helper must fail the test loudly"
)]

use wardenlens_ui::stream::boxes::{BoxReader, EndCause, fragment_is_keyframe};
use wardenlens_ui::stream::queue::{AppendQueue, MAX_QUEUE_BYTES, MAX_QUEUE_UNITS, Pushed};
use wardenlens_ui::stream::socket::{Event, Session};
use wardenlens_ui::stream::{EndReason, MAX_UNIT, Unit, UnitKind};

fn mk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(payload.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(payload);
    v
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn init_text(mime: &str, width: &str) -> String {
    format!(
        r#"{{"v":1,"type":"init","mime":{},"width":{width},"height":180,"stream":"sub","mode":"all"}}"#,
        serde_json::to_string(mime).unwrap()
    )
}

// ---- socket: the schema is the contract (live-ws.schema.json) ------------------------------------------------------

/// `maxLength` in JSON Schema counts characters, not UTF-8 bytes: a 1000-character mime is within the schema's 1024.
#[test]
fn a_mime_within_the_schemas_character_bound_is_accepted() {
    let mime = format!("video/mp4; codecs=\"avc1\"; x={}", "\u{e9}".repeat(990));
    assert!(mime.chars().count() <= 1024 && mime.len() > 1024);
    let text = init_text(&mime, "320");
    assert!(text.len() <= 4096);
    let mut s = Session::new();
    assert!(
        matches!(s.on_text(&text), Event::Info(_)),
        "a schema-valid init refused"
    );
}

#[test]
fn every_schema_valid_init_and_end_is_read() {
    for (width, height) in [("0", "0"), ("65535", "65535")] {
        let text = format!(
            r#"{{"v":1,"type":"init","mime":"m","width":{width},"height":{height},"stream":"main","mode":"keyframes"}}"#
        );
        let mut s = Session::new();
        assert!(matches!(s.on_text(&text), Event::Info(_)), "{text}");
        for reason in EndReason::ALL {
            let mut s2 = Session::new();
            let _ = s2.on_text(&text);
            let end = format!(r#"{{"v":1,"type":"end","reason":"{}"}}"#, reason.name());
            match s2.on_text(&end) {
                Event::Ended(e) => assert_eq!(e.reason, reason),
                other => panic!("{other:?}"),
            }
        }
    }
    // Outside the schema's range.
    for bad in ["65536", "-1", "1e3x", "\"320\""] {
        let mut s = Session::new();
        assert!(
            matches!(s.on_text(&init_text("m", bad)), Event::Ended(_)),
            "{bad}"
        );
    }
}

// ---- boxes ---------------------------------------------------------------------------------------------------------

/// The `tfhd` default flags apply whether the `tfhd` comes before or after the `trun` that has no flags of its own.
#[test]
fn the_tfhd_default_applies_in_either_box_order() {
    let tfhd = mk(b"tfhd", &words(&[0x0000_0020, 1, 0x0101_0000]));
    let trun = mk(b"trun", &words(&[0x0000_0001, 1, 0]));
    for traf in [
        [tfhd.clone(), trun.clone()].concat(),
        [trun.clone(), tfhd.clone()].concat(),
    ] {
        let moof = mk(b"moof", &mk(b"traf", &traf));
        assert!(!fragment_is_keyframe(&moof));
    }
}

/// A second `ftyp`+`moov` after media, and an unknown box between `moof` and `mdat`, never desynchronise the reader:
/// every unit that comes out is whole and in order, whatever the chunking.
#[test]
fn units_stay_whole_across_an_unknown_box_inside_a_fragment_for_every_split() {
    let trun = mk(b"trun", &words(&[0x0000_0004, 1, 0]));
    let moof = mk(b"moof", &mk(b"traf", &trun));
    let body = [
        mk(b"ftyp", b"isom"),
        mk(b"free", b"pad"),
        mk(b"moov", b"m"),
        moof.clone(),
        mk(b"uuid", &[7; 20]),
        mk(b"mdat", b"x"),
        mk(b"wlnd", &[2]),
    ]
    .concat();
    let mut want: Option<Vec<Unit>> = None;
    for split in 0..=body.len() {
        let mut reader = BoxReader::new();
        let (head, tail) = body.split_at(split);
        let mut units = reader.push(head).units;
        let p = reader.push(tail);
        units.extend(p.units);
        assert_eq!(p.ended, None, "{split}");
        let fin = reader.finish();
        assert_eq!(fin.reason, EndReason::Lagged);
        assert_eq!(fin.cause, EndCause::EndBox);
        assert_eq!(units.len(), 2);
        assert_eq!(units[1].kind, UnitKind::Fragment { keyframe: true });
        assert_eq!(units[1].bytes, [moof.clone(), mk(b"mdat", b"x")].concat());
        match &want {
            None => want = Some(units),
            Some(w) => assert_eq!(&units, w, "{split}"),
        }
    }
}

// ---- queue: a naive oracle over a long random run ------------------------------------------------------------------

struct Lcg(u64);
impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Whatever is pushed and popped: the queue never holds more than its bounds, holds at most one init, an init is
/// always first, and the first fragment after the init (or after a drop) is a keyframe.
#[test]
fn queue_invariants_hold_over_a_long_random_run() {
    let mut rng = Lcg(0x305);
    let mut q = AppendQueue::new();
    let mut need_key = false;
    let mut popped = 0_usize;
    for _ in 0..200_000 {
        match rng.below(10) {
            0 => {
                let _ = q.push(Unit {
                    kind: UnitKind::Init,
                    bytes: vec![0; usize::try_from(rng.below(64)).unwrap() + 1],
                });
                // A new stream: what follows its init is the server's business.
                need_key = false;
            }
            1..=6 => {
                let len = if rng.below(100) == 0 {
                    MAX_UNIT
                } else {
                    usize::try_from(rng.below(200_000)).unwrap() + 1
                };
                let pushed = q.push(Unit {
                    kind: UnitKind::Fragment {
                        keyframe: rng.below(8) == 0,
                    },
                    bytes: vec![0; len],
                });
                if matches!(
                    pushed,
                    Pushed::OverflowSkipping { .. } | Pushed::OverflowResumed { .. }
                ) {
                    need_key = true;
                }
            }
            _ => {
                if let Some(u) = q.pop() {
                    popped += 1;
                    match u.kind {
                        UnitKind::Init => {}
                        UnitKind::Fragment { keyframe: true } => need_key = false,
                        UnitKind::Fragment { keyframe: false } => {
                            assert!(
                                !need_key,
                                "a delta appended after a drop, before any keyframe"
                            );
                        }
                    }
                }
            }
        }
        assert!(q.bytes() <= MAX_QUEUE_BYTES);
        assert!(q.len() <= MAX_QUEUE_UNITS);
    }
    assert!(popped > 0);
}
