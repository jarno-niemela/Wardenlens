//! Typed events and the parse of one part body (`Code=..;action=..;index=..`).

/// The event code. Only the codes ADR 0002 section 3 observed are named; every other code is
/// [`Code::Other`] and is counted, never reflected (SEC-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Code {
    /// `VideoMotion`: motion started or stopped.
    VideoMotion,
    /// `VideoMotionInfo`: the motion state report.
    VideoMotionInfo,
    /// `RtspSessionDisconnect`: another client's RTSP session ended.
    RtspSessionDisconnect,
    /// Any other code.
    Other,
}

/// The event action. An unrecognised action is [`Action::Other`] and is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Action {
    /// `Start`.
    Start,
    /// `Stop`.
    Stop,
    /// `State`.
    State,
    /// `Pulse`.
    Pulse,
    /// Any other action.
    Other,
}

/// One event from the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Event {
    /// What happened.
    pub code: Code,
    /// The transition.
    pub action: Action,
    /// The channel or rule index, when the part carried one.
    pub index: Option<u32>,
}

/// Why a part body gave no event. The part is counted in [`crate::Stats::malformed_parts`]; the
/// stream stays usable because the framing was sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Malformed {
    /// The first non-empty line does not start with a `Code=` field, or the code is empty.
    NoCode,
    /// No `action=` field.
    MissingAction,
    /// The `index=` field is not a decimal `u32`.
    InvalidIndex,
}

/// Split `field` at the first `=` into (key, value).
fn key_value(field: &[u8]) -> Option<(&[u8], &[u8])> {
    let eq = field.iter().position(|b| *b == b'=')?;
    Some((field.get(..eq)?, field.get(eq.checked_add(1)?..)?))
}

fn parse_index(v: &[u8]) -> Option<u32> {
    if v.is_empty() || !v.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n: u32 = 0;
    for d in v {
        n = n
            .checked_mul(10)?
            .checked_add(u32::from(d.checked_sub(b'0')?))?;
    }
    Some(n)
}

/// The action word, compared case-insensitively (note 6: the set is open and the case varies).
fn action_of(v: &[u8]) -> Action {
    if v.eq_ignore_ascii_case(b"start") {
        Action::Start
    } else if v.eq_ignore_ascii_case(b"stop") {
        Action::Stop
    } else if v.eq_ignore_ascii_case(b"state") {
        Action::State
    } else if v.eq_ignore_ascii_case(b"pulse") {
        Action::Pulse
    } else {
        Action::Other
    }
}

/// Parse one part body. Only the first non-empty line is read (later lines carry `data=` blocks
/// the driver does not use); unknown keys are ignored and the first `action` or `index` wins.
/// The scan stops at the first `data=` field: the JSON after it is the last field (note 5.1),
/// is never split on `;` (note 5.2) and is not read, so a `;action=` inside a JSON string
/// cannot change the event.
pub(crate) fn parse_body(body: &[u8]) -> Result<Event, Malformed> {
    let line = body
        .split(|b| *b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .find(|l| !l.is_empty())
        .ok_or(Malformed::NoCode)?;
    let mut fields = line.split(|b| *b == b';');
    let code = match fields.next().and_then(key_value) {
        Some((b"Code", v)) if !v.is_empty() => match v {
            b"VideoMotion" => Code::VideoMotion,
            b"VideoMotionInfo" => Code::VideoMotionInfo,
            b"RtspSessionDisconnect" => Code::RtspSessionDisconnect,
            _ => Code::Other,
        },
        _ => return Err(Malformed::NoCode),
    };
    let mut action = None;
    let mut index: Option<u32> = None;
    let mut index_seen = false;
    for field in fields {
        if field.starts_with(b"data=") {
            break;
        }
        match key_value(field) {
            Some((b"action", v)) if action.is_none() => {
                action = Some(action_of(v));
            }
            Some((b"index", v)) if !index_seen => {
                index_seen = true;
                index = Some(parse_index(v).ok_or(Malformed::InvalidIndex)?);
            }
            _ => {}
        }
    }
    let action = action.ok_or(Malformed::MissingAction)?;
    Ok(Event {
        code,
        action,
        index,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(code: Code, action: Action, index: Option<u32>) -> Event {
        Event {
            code,
            action,
            index,
        }
    }

    #[test]
    fn parses_the_observed_shapes() {
        let rows: [(&[u8], Event); 5] = [
            (
                b"Code=VideoMotion;action=Start;index=0\r\n",
                ev(Code::VideoMotion, Action::Start, Some(0)),
            ),
            (
                b"Code=VideoMotion;action=Stop;index=2",
                ev(Code::VideoMotion, Action::Stop, Some(2)),
            ),
            (
                b"Code=VideoMotionInfo;action=State;index=0\n",
                ev(Code::VideoMotionInfo, Action::State, Some(0)),
            ),
            (
                b"Code=RtspSessionDisconnect;action=Start",
                ev(Code::RtspSessionDisconnect, Action::Start, None),
            ),
            (
                b"Code=NewThing;action=Pulse;index=7",
                ev(Code::Other, Action::Pulse, Some(7)),
            ),
        ];
        for (body, want) in rows {
            assert_eq!(parse_body(body), Ok(want), "{body:?}");
        }
    }

    #[test]
    fn unknown_action_is_other_and_extra_fields_are_ignored() {
        let e = parse_body(b"Code=VideoMotion;action=Wobble;index=1;data={\"a\":1}").unwrap();
        assert_eq!(e, ev(Code::VideoMotion, Action::Other, Some(1)));
    }

    #[test]
    fn action_words_are_case_insensitive_note_6() {
        for (word, want) in [
            ("start", Action::Start),
            ("STOP", Action::Stop),
            ("sTaTe", Action::State),
            ("pulse", Action::Pulse),
            ("Pulsee", Action::Other),
            ("", Action::Other),
        ] {
            let body = format!("Code=VideoMotion;action={word};index=0");
            assert_eq!(parse_body(body.as_bytes()).map(|e| e.action), Ok(want));
        }
    }

    #[test]
    fn the_scan_stops_at_data_so_json_text_cannot_change_the_event_note_5_2() {
        // A rule name holding `;action=Stop;index=9` sits inside the JSON string.
        let one_line = b"Code=CrossLineDetection;action=Pulse;data={\"Name\":\"Gate; north;action=Stop;index=9\"}";
        assert_eq!(
            parse_body(one_line),
            Ok(ev(Code::Other, Action::Pulse, None))
        );
        // Without `index=` before the data, an `index=` inside it must not be adopted.
        let multi =
            b"Code=VideoMotion;action=Start;data={\r\n   \"RegionName\" : [ \"a;index=5\" ]\r\n}";
        assert_eq!(
            parse_body(multi),
            Ok(ev(Code::VideoMotion, Action::Start, None))
        );
        // `data=` before `action=` leaves no action: the part is malformed, never guessed.
        assert_eq!(
            parse_body(b"Code=VideoMotion;data={};action=Start"),
            Err(Malformed::MissingAction)
        );
    }

    #[test]
    fn first_action_and_index_win() {
        let e = parse_body(b"Code=VideoMotion;action=Start;index=1;action=Stop;index=zz").unwrap();
        assert_eq!(e, ev(Code::VideoMotion, Action::Start, Some(1)));
    }

    #[test]
    fn leading_blank_lines_are_skipped_and_only_the_first_line_counts() {
        let e = parse_body(
            b"\r\n\r\nCode=VideoMotion;action=Stop;index=0\r\ndata={\r\nCode=X;action=Start\r\n}",
        )
        .unwrap();
        assert_eq!(e, ev(Code::VideoMotion, Action::Stop, Some(0)));
    }

    #[test]
    fn malformed_bodies_are_classified() {
        let rows: [(&[u8], Malformed); 9] = [
            (b"", Malformed::NoCode),
            (b"\r\n\r\n", Malformed::NoCode),
            (b"Heartbeat", Malformed::NoCode),
            (b"Code=;action=Start", Malformed::NoCode),
            (b"action=Start;Code=VideoMotion", Malformed::NoCode),
            (b"code=VideoMotion;action=Start", Malformed::NoCode),
            (b"Code=VideoMotion;index=0", Malformed::MissingAction),
            (
                b"Code=VideoMotion;action=Start;index=",
                Malformed::InvalidIndex,
            ),
            (
                b"Code=VideoMotion;action=Start;index=4294967296",
                Malformed::InvalidIndex,
            ),
        ];
        for (body, want) in rows {
            assert_eq!(parse_body(body), Err(want), "{body:?}");
        }
        assert_eq!(
            parse_body(b"Code=V;action=Start;index=-1"),
            Err(Malformed::InvalidIndex)
        );
        assert_eq!(
            parse_body(b"Code=V;action=Start;index=4294967295").map(|e| e.index),
            Ok(Some(u32::MAX))
        );
    }
}
