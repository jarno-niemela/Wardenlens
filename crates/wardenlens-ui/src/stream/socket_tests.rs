//! The WebSocket message state machine: every frame kind in every phase (TEST-9), the bounds, and the close codes.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over small synthetic constants; a failing helper must fail the test loudly"
)]

use super::*;

const INIT: &str = r#"{"v":1,"type":"init","mime":"video/mp4; codecs=\"avc1.42c01e\"","width":320,"height":180,"stream":"sub","mode":"all"}"#;

fn end(reason: &str) -> String {
    format!(r#"{{"v":1,"type":"end","reason":"{reason}"}}"#)
}

/// A binary message the reader sees as a keyframe fragment: a `moof` with a `traf` that has a `trun` of flags 0.
fn fragment_bytes() -> Vec<u8> {
    let trun = [
        &0x0000_0005_u32.to_be_bytes()[..],
        &1_u32.to_be_bytes(),
        &0_u32.to_be_bytes(),
        &0_u32.to_be_bytes(),
    ]
    .concat();
    let mk = |k: &[u8; 4], p: &[u8]| {
        let mut v = u32::try_from(p.len() + 8).unwrap().to_be_bytes().to_vec();
        v.extend_from_slice(k);
        v.extend_from_slice(p);
        v
    };
    let moof = mk(b"moof", &mk(b"traf", &mk(b"trun", &trun)));
    [moof, mk(b"mdat", b"d")].concat()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Start,
    AfterInitText,
    Media,
    Over,
}

fn session_at(at: At) -> Session {
    let mut s = Session::new();
    if at != At::Start {
        assert!(matches!(s.on_text(INIT), Event::Info(_)));
    }
    if matches!(at, At::Media | At::Over) {
        assert!(matches!(s.on_binary(vec![1, 2, 3]), Event::Unit(_)));
    }
    if at == At::Over {
        assert!(matches!(s.on_text(&end("shutdown")), Event::Ended(_)));
    }
    s
}

fn violation(v: Violation) -> Event {
    Event::Ended(Ended {
        reason: EndReason::SourceLost,
        cause: Cause::Violation(v),
    })
}

fn ended(reason: EndReason) -> Event {
    Event::Ended(Ended {
        reason,
        cause: Cause::EndMessage,
    })
}

#[test]
fn the_init_message_describes_the_stream() {
    let mut s = Session::new();
    let Event::Info(info) = s.on_text(INIT) else {
        panic!("not an info");
    };
    assert_eq!(info.mime, "video/mp4; codecs=\"avc1.42c01e\"");
    assert_eq!((info.width, info.height), (320, 180));
    assert_eq!((info.stream, info.mode), (Role::Sub, Mode::All));
    // Every stream and mode value of the schema.
    for (stream, role) in [("main", Role::Main), ("sub", Role::Sub)] {
        for (mode, m) in [("all", Mode::All), ("keyframes", Mode::Keyframes)] {
            let text = format!(
                r#"{{"v":1,"type":"init","mime":"video/mp4","width":1,"height":2,"stream":"{stream}","mode":"{mode}"}}"#
            );
            let Event::Info(info) = Session::new().on_text(&text) else {
                panic!("{text}");
            };
            assert_eq!((info.stream, info.mode), (role, m));
        }
    }
}

#[test]
fn the_frame_kind_table_in_every_phase() {
    // (phase, message, expected) over every frame kind: init text, end text (each reason), unknown type, garbage,
    // oversize text, binary (init segment or fragment), empty binary, oversize binary.
    let big_text = format!(r#"{{"v":1,"type":"x","pad":"{}"}}"#, "a".repeat(MAX_TEXT));
    let phases = [At::Start, At::AfterInitText, At::Media, At::Over];
    for at in phases {
        // end, every reason
        for reason in EndReason::ALL {
            let got = session_at(at).on_text(&end(reason.name()));
            let want = if at == At::Over {
                Event::Nothing
            } else {
                ended(reason)
            };
            assert_eq!(got, want, "{at:?} end {reason:?}");
        }
        // an end with an unknown reason
        let got = session_at(at).on_text(&end("because"));
        let want = if at == At::Over {
            Event::Nothing
        } else {
            violation(Violation::BadEndReason)
        };
        assert_eq!(got, want, "{at:?} end because");
        // an unknown type is ignored
        assert_eq!(
            session_at(at).on_text(r#"{"v":1,"type":"stats","n":1}"#),
            Event::Nothing,
            "{at:?} unknown type"
        );
        // garbage text
        for garbage in [
            "",
            "x",
            "[]",
            "null",
            r#"{"v":1}"#,
            r#"{"type":"init"}"#,
            r#"{"v":"1","type":"end"}"#,
        ] {
            let got = session_at(at).on_text(garbage);
            let want = if at == At::Over {
                Event::Nothing
            } else {
                violation(Violation::BadText)
            };
            assert_eq!(got, want, "{at:?} {garbage:?}");
        }
        // text over the bound
        let got = session_at(at).on_text(&big_text);
        let want = if at == At::Over {
            Event::Nothing
        } else {
            violation(Violation::TextTooLarge(big_text.len()))
        };
        assert_eq!(got, want, "{at:?} big text");
        // a version other than 1
        let got = session_at(at).on_text(r#"{"v":2,"type":"end","reason":"lagged"}"#);
        let want = if at == At::Over {
            Event::Nothing
        } else {
            violation(Violation::BadVersion(2))
        };
        assert_eq!(got, want, "{at:?} v2");
    }
    // init text: the first one is the description; later ones are ignored
    assert!(matches!(
        session_at(At::Start).on_text(INIT),
        Event::Info(_)
    ));
    for at in [At::AfterInitText, At::Media, At::Over] {
        assert_eq!(
            session_at(at).on_text(INIT),
            Event::Nothing,
            "{at:?} init again"
        );
    }
}

#[test]
fn binary_messages_by_phase() {
    // Before the init message: a violation.
    assert_eq!(
        session_at(At::Start).on_binary(vec![1]),
        violation(Violation::BinaryBeforeInit)
    );
    assert_eq!(
        session_at(At::Start).on_binary(Vec::new()),
        violation(Violation::BinaryBeforeInit)
    );
    // The first binary message after it is the init segment, whatever it holds.
    assert_eq!(
        session_at(At::AfterInitText).on_binary(vec![9, 9]),
        Event::Unit(Unit {
            kind: UnitKind::Init,
            bytes: vec![9, 9]
        })
    );
    // Then fragments, with the keyframe flag read from the moof.
    let frag = fragment_bytes();
    assert_eq!(
        session_at(At::Media).on_binary(frag.clone()),
        Event::Unit(Unit {
            kind: UnitKind::Fragment { keyframe: true },
            bytes: frag
        })
    );
    assert_eq!(
        session_at(At::Media).on_binary(vec![1, 2, 3]),
        Event::Unit(Unit {
            kind: UnitKind::Fragment { keyframe: false },
            bytes: vec![1, 2, 3]
        })
    );
    // Empty.
    for at in [At::AfterInitText, At::Media] {
        assert_eq!(
            session_at(at).on_binary(Vec::new()),
            violation(Violation::EmptyBinary),
            "{at:?}"
        );
    }
    // Over the bound: exact at the bound, one over refused; the init segment and a fragment alike.
    for at in [At::AfterInitText, At::Media] {
        let at_bound = session_at(at).on_binary(vec![0; MAX_BOX]);
        assert!(matches!(at_bound, Event::Unit(_)), "{at:?} at the bound");
        assert_eq!(
            session_at(at).on_binary(vec![0; MAX_BOX + 1]),
            violation(Violation::BinaryTooBig(MAX_BOX + 1)),
            "{at:?} over the bound"
        );
    }
    // After the end nothing counts, not even a huge message.
    assert_eq!(
        session_at(At::Over).on_binary(vec![0; MAX_BOX + 1]),
        Event::Nothing
    );
    assert_eq!(session_at(At::Over).on_binary(vec![1]), Event::Nothing);
}

#[test]
fn a_bad_init_names_the_field() {
    let base = |patch: &str| format!(r#"{{"v":1,"type":"init",{patch}}}"#);
    let cases = [
        (
            "mime",
            base(r#""width":1,"height":1,"stream":"sub","mode":"all""#),
        ),
        (
            "mime",
            base(r#""mime":"","width":1,"height":1,"stream":"sub","mode":"all""#),
        ),
        (
            "mime",
            base(&format!(
                r#""mime":"{}","width":1,"height":1,"stream":"sub","mode":"all""#,
                "m".repeat(1025)
            )),
        ),
        (
            "width",
            base(r#""mime":"v","height":1,"stream":"sub","mode":"all""#),
        ),
        (
            "width",
            base(r#""mime":"v","width":65536,"height":1,"stream":"sub","mode":"all""#),
        ),
        (
            "height",
            base(r#""mime":"v","width":1,"height":-1,"stream":"sub","mode":"all""#),
        ),
        (
            "stream",
            base(r#""mime":"v","width":1,"height":1,"stream":"both","mode":"all""#),
        ),
        (
            "mode",
            base(r#""mime":"v","width":1,"height":1,"stream":"sub","mode":"ALL""#),
        ),
    ];
    for (field, text) in cases {
        let got = Session::new().on_text(&text);
        let want = violation(Violation::BadInit(field));
        // A negative or fractional number is not valid JSON for the struct at all.
        let alt = violation(Violation::BadText);
        assert!(got == want || got == alt, "{field}: {got:?} for {text}");
    }
    // 1024 bytes of mime is allowed.
    let ok = base(&format!(
        r#""mime":"{}","width":0,"height":65535,"stream":"sub","mode":"all""#,
        "m".repeat(1024)
    ));
    assert!(matches!(Session::new().on_text(&ok), Event::Info(_)));
}

#[test]
fn unknown_fields_are_ignored() {
    let text = r#"{"v":1,"type":"end","reason":"lagged","extra":{"a":[1,2]},"more":null}"#;
    assert_eq!(
        session_at(At::Media).on_text(text),
        ended(EndReason::Lagged)
    );
}

#[test]
fn the_close_code_table() {
    // (code, reason when no end message came)
    let table = [
        (1000_u16, EndReason::SourceLost),
        (1001, EndReason::Shutdown),
        (1006, EndReason::SourceLost),
        (1008, EndReason::SourceLost),
        (1009, EndReason::SourceLost),
        (1011, EndReason::SourceLost),
        (1013, EndReason::Lagged),
        (4401, EndReason::Auth),
        (4000, EndReason::SourceLost),
        (0, EndReason::SourceLost),
    ];
    for at in [At::Start, At::AfterInitText, At::Media] {
        for (code, reason) in table {
            let got = session_at(at).on_close(code);
            assert_eq!(
                got,
                Ended {
                    reason,
                    cause: Cause::Close(code)
                },
                "{at:?} {code}"
            );
        }
    }
}

#[test]
fn an_end_message_wins_over_the_close_code() {
    // "lagged" then 1013, "shutdown" then 1001 and the 60 s idle case "source_lost" then 1000 all agree; a mismatch
    // follows the message.
    for (reason, code) in [
        (EndReason::Lagged, 1013_u16),
        (EndReason::Shutdown, 1001),
        (EndReason::Auth, 4401),
        (EndReason::SourceLost, 1000),
        (EndReason::Restarted, 1000),
        (EndReason::Lagged, 1000),
    ] {
        let mut s = session_at(At::Media);
        assert_eq!(s.on_text(&end(reason.name())), ended(reason));
        assert_eq!(
            s.on_close(code),
            Ended {
                reason,
                cause: Cause::EndMessage
            },
            "{reason:?} then {code}"
        );
    }
    // A violation's close keeps the violation.
    let mut s = session_at(At::Media);
    s.on_text("not json");
    assert_eq!(
        s.on_close(1000),
        Ended {
            reason: EndReason::SourceLost,
            cause: Cause::Violation(Violation::BadText)
        }
    );
}

#[test]
fn a_session_that_is_over_reports_over() {
    let mut s = session_at(At::Media);
    assert!(!s.is_over());
    s.on_text(&end("lagged"));
    assert!(s.is_over());
}

#[test]
fn a_text_message_of_exactly_the_bound_is_read_and_one_byte_more_is_not() {
    let head = r#"{"v":1,"type":"end","reason":"lagged","pad":""#;
    let tail = r#""}"#;
    let fill = MAX_TEXT - head.len() - tail.len();
    let at_bound = format!("{head}{}{tail}", "a".repeat(fill));
    assert_eq!(at_bound.len(), MAX_TEXT);
    assert_eq!(Session::new().on_text(&at_bound), ended(EndReason::Lagged));
    let over = format!("{head}{}{tail}", "a".repeat(fill + 1));
    assert_eq!(
        Session::new().on_text(&over),
        violation(Violation::TextTooLarge(MAX_TEXT + 1))
    );
}

#[test]
fn a_text_message_the_page_refused_to_copy_ends_the_stream_in_every_phase() {
    // The player checks the JavaScript string's length before copying it into the module (a code unit is at least one
    // UTF-8 byte, so a longer string is over the bound whatever it holds).
    for at in [At::Start, At::AfterInitText, At::Media] {
        let mut s = session_at(at);
        assert_eq!(
            s.on_text_too_large(MAX_TEXT + 1),
            violation(Violation::TextTooLarge(MAX_TEXT + 1)),
            "{at:?}"
        );
        assert!(s.is_over(), "{at:?}");
    }
    // After the end the stream is over already: nothing more to say.
    let mut s = session_at(At::Over);
    assert_eq!(s.on_text_too_large(MAX_TEXT + 1), Event::Nothing);
    assert_eq!(s.on_close(1000).cause, Cause::EndMessage);
}

#[test]
fn json_escapes_are_read_in_every_string_the_player_uses() {
    // Valid JSON may spell any string with escapes; the schema does not forbid it.
    let init = "{\"v\":1,\"type\":\"in\\u0069t\",\"mime\":\"video\\/mp4; codecs=\\\"avc1.42c01e\\\"\",\"width\":320,\"height\":180,\"stream\":\"ma\\u0069n\",\"mode\":\"keyf\\u0072ames\"}";
    match Session::new().on_text(init) {
        Event::Info(info) => {
            assert_eq!(info.mime, "video/mp4; codecs=\"avc1.42c01e\"");
            assert_eq!((info.stream, info.mode), (Role::Main, Mode::Keyframes));
        }
        other => panic!("{other:?}"),
    }
    let mut s = session_at(At::Media);
    assert_eq!(
        s.on_text("{\"v\":1,\"type\":\"\\u0065nd\",\"reason\":\"sourc\\u0065_lost\"}"),
        ended(EndReason::SourceLost)
    );
}

#[test]
fn an_unknown_type_is_ignored_whatever_its_other_fields_hold() {
    // Known field names with other JSON types, nested values, escapes in the type: all ignored, in every phase.
    let messages = [
        r#"{"v":1,"type":"stats","width":"wide"}"#,
        r#"{"v":1,"type":"stats","reason":5}"#,
        r#"{"v":1,"type":"stats","mime":{"a":[1,2]}}"#,
        r#"{"v":1,"type":"stats","stream":null,"mode":true,"height":-1}"#,
        "{\"v\":1,\"type\":\"stat\\u0073\"}",
    ];
    for at in [At::Start, At::AfterInitText, At::Media] {
        for msg in messages {
            let mut s = session_at(at);
            assert_eq!(s.on_text(msg), Event::Nothing, "{at:?} {msg}");
            assert!(!s.is_over(), "{at:?} {msg}");
        }
    }
}

#[test]
fn the_type_decides_which_fields_are_strict() {
    // A known type still has its fields checked.
    assert_eq!(
        Session::new().on_text(r#"{"v":1,"type":"end","reason":5}"#),
        violation(Violation::BadText)
    );
    assert_eq!(
        Session::new().on_text(r#"{"v":1,"type":"end","reason":"later"}"#),
        violation(Violation::BadEndReason)
    );
    assert_eq!(
        Session::new().on_text(r#"{"v":1,"type":"init","width":"x"}"#),
        violation(Violation::BadText)
    );
    // The version and the type are required of every message, known type or not.
    assert_eq!(
        Session::new().on_text(r#"{"v":2,"type":"stats"}"#),
        violation(Violation::BadVersion(2))
    );
    assert_eq!(
        Session::new().on_text(r#"{"v":1}"#),
        violation(Violation::BadText)
    );
    assert_eq!(
        Session::new().on_text(r#"{"v":1,"type":7}"#),
        violation(Violation::BadText)
    );
}

/// The mime bound is 1024 characters (JSON Schema `maxLength`), not bytes: 1024 two-byte characters are accepted, 1025
/// are refused, in the same way as plain ASCII.
#[test]
fn the_mime_bound_counts_characters_at_its_edge() {
    let init = |mime: &str| {
        format!(
            r#"{{"v":1,"type":"init","mime":"{mime}","width":1,"height":1,"stream":"sub","mode":"all"}}"#
        )
    };
    for ch in ["m", "\u{e9}", "\u{4e2d}"] {
        let mut ok = Session::new();
        let text = init(&ch.repeat(1024));
        if text.len() <= MAX_TEXT {
            assert!(matches!(ok.on_text(&text), Event::Info(_)), "{ch:?} x 1024");
        }
        let mut over = Session::new();
        let text = init(&ch.repeat(1025));
        if text.len() <= MAX_TEXT {
            assert!(
                matches!(over.on_text(&text), Event::Ended(_)),
                "{ch:?} x 1025"
            );
        }
    }
    // The three rows above are all within the text bound, so every one of them ran.
    assert!(init(&"\u{4e2d}".repeat(1025)).len() <= MAX_TEXT);
}
