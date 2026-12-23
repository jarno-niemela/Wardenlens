//! Pushes to signals (note 7.3, ADR 0007 section 7).

use std::sync::atomic::Ordering;

use wardenlens_baichuan::{BodyError, Encryption, LongClass, SessionError, Tag, Variant};
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{EventSource, SignalSource as _, SourceItem};
use wardenlens_core::time::{MonoMs, UnixMs};

use crate::rig::{Rig, WALL0, advance, cam, long, lost, motion, paused, rig};

#[test]
fn md_and_none_become_start_and_stop_stamped_by_the_injected_clocks_at_every_level() {
    paused(async {
        for level in [0x00, 0x01, 0x02, 0x12] {
            let mut r = rig();
            r.level = level;
            let mut camera = r.connect().await;
            assert_eq!(
                r.src.encryption(),
                Some(Encryption {
                    requested: 0x12,
                    received: level
                })
            );
            assert!(matches!(r.src.state(), ConnectionState::Streaming { .. }));
            for on in [true, false, true] {
                advance(1_234).await;
                camera.motion(on).await;
                let at = r.now();
                assert_eq!(r.item().await, motion(on, at), "level {level:#x}");
            }
            assert_eq!(r.now().mono.as_millis(), 3 * 1_234);
            assert_eq!(r.now().wall.as_i64(), WALL0 + 3 * 1_234);
        }
    });
}

#[test]
fn connected_comes_first_and_carries_camera_channel_and_time() {
    paused(async {
        let mut r = rig();
        advance(77).await;
        let at = r.now();
        let (item, ()) = r
            .with_camera(|mut c| async move { c.accept_all().await })
            .await;
        assert_eq!(
            item,
            Ok(SourceItem::Connected {
                camera: cam(),
                source: EventSource::Baichuan,
                at
            })
        );
    });
}

#[test]
fn a_repeated_level_is_silent_until_a_reconnect_re_emits_it() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        for on in [true, true, true, false] {
            camera.motion(on).await;
        }
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.item().await, motion(false, r.now()));
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        // Motion is open when the connection drops: `Lost`, and no made-up stop.
        drop(camera);
        assert_eq!(r.item().await, lost(r.now()));
        let mut camera = r.connect().await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

#[test]
fn a_first_idle_push_reports_inactive() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        camera.motion(false).await;
        assert_eq!(r.item().await, motion(false, r.now()));
    });
}

#[test]
fn a_level_pushed_before_the_subscribe_reply_follows_connected() {
    paused(async {
        let mut r = rig();
        let (item, _camera) = r
            .with_camera(|mut c| async move {
                let subscribe = c.until_subscribe().await;
                c.motion(false).await;
                c.motion(true).await;
                c.reply(subscribe, 200).await;
                c
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })));
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

/// Orders of levels before the reply: the first motion and the last level are kept.
#[test]
fn a_short_motion_before_the_subscribe_reply_does_not_vanish() {
    paused(async {
        for (levels, want) in [
            (vec![true, false], vec![(true, 0), (false, 1)]),
            (vec![false, true, false], vec![(true, 1), (false, 2)]),
            (vec![true, false, true], vec![(true, 0)]),
            (vec![true, true], vec![(true, 0)]),
            (vec![false, false], vec![(false, 1)]),
            (vec![true, false, true, false], vec![(true, 0), (false, 3)]),
        ] {
            let mut r = rig();
            let mut pushed_at = vec![];
            for n in 0..levels.len() {
                let mut at = r.now();
                let ms = 100 * u64::try_from(n).unwrap();
                at.mono = MonoMs::from_millis(ms);
                at.wall = UnixMs::new(WALL0 + i64::try_from(ms).unwrap()).unwrap();
                pushed_at.push(at);
            }
            let pushes = levels.clone();
            let (item, _camera) = r
                .with_camera(|mut c| async move {
                    let subscribe = c.until_subscribe().await;
                    for on in pushes {
                        c.motion(on).await;
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    c.reply(subscribe, 200).await;
                    c
                })
                .await;
            assert!(matches!(item, Ok(SourceItem::Connected { .. })));
            for (on, n) in want {
                let at = pushed_at[n];
                assert_eq!(r.item().await, motion(on, at), "{levels:?}");
            }
            idle(&mut r).await;
        }
    });
}

enum Want {
    Ends,
    Nothing,
    Level(bool),
}

fn event(channel: &str, status: &str) -> String {
    format!("<AlarmEvent>{channel}{status}</AlarmEvent>")
}

/// A `status` of `n` distinct tokens and then `last`.
fn status(n: usize, last: &str) -> String {
    let mut tokens: Vec<String> = (0..n).map(|k| format!("k{k}")).collect();
    tokens.push(last.to_owned());
    format!("<status>{}</status>", tokens.join(","))
}

/// Unreadable parts of a push, by whether they may hide a stop of channel 0.
fn unreadable() -> Vec<(&'static str, String, Want)> {
    use Want::{Ends, Level, Nothing};
    const OURS: &str = "<channelId>0</channelId>";
    const OTHER: &str = "<channelId>1</channelId>";
    let (stop, md) = (status(0, "none"), status(0, "MD"));
    let too_long = "x".repeat(65);
    let no_status = event(OURS, "");
    let ai = format!(
        "{stop}<AItype>{}z</AItype>",
        "a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,"
    );
    let full = event(OTHER, &stop).repeat(128);
    vec![
        ("ours, no status", no_status.clone(), Ends),
        ("no channel", event("", &stop), Ends),
        (
            "bad channel",
            event("<channelId>+0</channelId>", &stop),
            Ends,
        ),
        ("then a stop", no_status.clone() + &event(OURS, &stop), Ends),
        ("after a stop", event(OURS, &stop) + &no_status, Ends),
        ("beside MD", no_status + &event(OURS, &md), Level(true)),
        ("other, no status", event(OTHER, ""), Nothing),
        (
            "other, then a stop",
            event(OTHER, "") + &event(OURS, &stop),
            Level(false),
        ),
        ("truncated", event(OURS, &status(16, "z")), Ends),
        ("full", event(OURS, &status(15, "z")), Level(false)),
        (
            "MD past the limit",
            event(OURS, &status(40, "MD")),
            Level(true),
        ),
        ("too long", event(OURS, &status(0, &too_long)), Ends),
        (
            "too long, then MD",
            event(OURS, &status(0, &format!("{too_long},MD"))),
            Level(true),
        ),
        ("other truncated", event(OTHER, &status(16, "z")), Nothing),
        ("AItype truncated", event(OURS, &ai), Level(false)),
        ("none, then MD", event(OURS, &format!("{stop}{md}")), Ends),
        ("MD, then none", event(OURS, &format!("{md}{stop}")), Ends),
        ("none twice", event(OURS, &stop.repeat(2)), Ends),
        ("MD three times", event(OURS, &md.repeat(3)), Ends),
        (
            "two statuses beside MD",
            event(OURS, &stop.repeat(2)) + &event(OURS, &md),
            Level(true),
        ),
        (
            "other, two statuses",
            event(OTHER, &stop.repeat(2)),
            Nothing,
        ),
        (
            "ours, then other",
            event(&[OURS, OTHER].concat(), &stop),
            Ends,
        ),
        (
            "other, then ours",
            event(&[OTHER, OURS].concat(), &stop),
            Ends,
        ),
        ("ours twice", event(&OURS.repeat(2), &md), Ends),
        ("other twice", event(&OTHER.repeat(2), &md), Ends),
        (
            "two channels beside MD",
            event(&[OTHER, OURS].concat(), &stop) + &event(OURS, &md),
            Level(true),
        ),
        ("128 events", full.clone(), Nothing),
        ("ours is event 129", full + &event(OURS, &stop), Ends),
    ]
}

#[test]
fn a_push_that_may_hide_a_stop_ends_the_session_and_no_other_does() {
    paused(async move {
        for (name, events, want) in unreadable() {
            for open in [false, true] {
                let mut r = rig();
                let mut camera = r.connect().await;
                camera.motion(open).await;
                assert_eq!(r.item().await, motion(open, r.now()));
                let body = crate::rig::xml(&format!("<AlarmEventList>{events}</AlarmEventList>"));
                let push = camera.frame(long(33, 200, 0, Tag::default(), body.len()), &body);
                camera.send(&push).await;
                match want {
                    Want::Ends => {
                        assert_eq!(r.item().await, lost(r.now()), "{name}");
                        assert_eq!(r.src.last_error(), Some(&SessionError::UnreadableEvent));
                    }
                    Want::Level(on) if on != open => {
                        assert_eq!(r.item().await, motion(on, r.now()), "{name}");
                    }
                    Want::Level(_) | Want::Nothing => idle(&mut r).await,
                }
            }
        }
    });
}

/// The level told before the dropped signal is forgotten, whichever push comes next.
#[test]
fn after_an_unstamped_signal_the_next_push_is_reported_whatever_it_says() {
    paused(async {
        for (before, next) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut r = rig();
            let mut camera = r.connect().await;
            camera.motion(before).await;
            assert_eq!(r.item().await, motion(before, r.now()));
            r.time.wall_base.store(0, Ordering::SeqCst);
            camera.motion(!before).await;
            idle(&mut r).await;
            assert_eq!(r.src.counters().unstamped_signals, 1);
            r.time.wall_base.store(WALL0, Ordering::SeqCst);
            camera.motion(next).await;
            assert_eq!(r.item().await, motion(next, r.now()));
        }
    });
}

#[test]
fn frames_that_arrived_together_share_the_arrival_of_the_read() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let mut both = camera.push(&[(0, "MD", "none")]);
        both.extend(camera.push(&[(0, "none", "none")]));
        camera.send(&both).await;
        let at = r.now();
        assert_eq!(r.item().await, motion(true, at));
        // The caller is slow; the second push did not arrive later for it.
        advance(5_000).await;
        assert_eq!(r.item().await, motion(false, at));
    });
}

/// Every `status` and `AItype` shape: motion is `MD` in `status` and nothing else (#78).
#[test]
fn only_md_on_the_configured_channel_is_motion() {
    paused(async {
        for (events, want) in [
            (vec![(0, "MD", "none")], Some(true)),
            (vec![(0, "MD,visitor", "people")], Some(true)),
            (vec![(0, "none", "none")], Some(false)),
            (vec![(0, "none", "people,vehicle")], Some(false)),
            (vec![(0, "visitor", "other")], Some(false)),
            // Two events of one channel (sub-channels): motion on either.
            (vec![(0, "MD", "none"), (0, "none", "none")], Some(true)),
            (vec![(0, "none", "none"), (0, "MD", "none")], Some(true)),
            (vec![(1, "MD", "none")], None),
            (vec![(1, "MD", "none"), (0, "none", "none")], Some(false)),
            (vec![], None),
        ] {
            let mut r = rig();
            let mut camera = r.connect().await;
            let push = camera.push(&events);
            camera.send(&push).await;
            // A marker that always changes the level tells "no signal" from "not yet".
            let marker = want != Some(true);
            camera.motion(marker).await;
            if let Some(on) = want {
                assert_eq!(r.item().await, motion(on, r.now()), "{events:?}");
            }
            if want != Some(marker) {
                assert_eq!(r.item().await, motion(marker, r.now()), "{events:?}");
            }
            let others = events.iter().filter(|(c, _, _)| *c != 0).count();
            assert_eq!(
                r.src.counters().other_channel_events,
                u64::try_from(others).unwrap()
            );
        }
    });
}

#[test]
fn ignored_parts_of_a_push_are_counted() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let long_token = "x".repeat(65);
        let body = crate::rig::xml(&format!(
            "<AlarmEventList><DayNightEvent/><AlarmEvent><status>MD</status></AlarmEvent>\
             <AlarmEvent><channelId>0</channelId><status>MD,visitor,{long_token}</status></AlarmEvent></AlarmEventList>"
        ));
        let push = camera.frame(long(33, 200, 0, Tag::default(), body.len()), &body);
        camera.send(&push).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let c = r.src.counters();
        assert_eq!(
            (
                c.ignored_elements,
                c.skipped_events,
                c.dropped_tokens,
                c.other_tokens
            ),
            (1, 1, 1, 1)
        );
    });
}

#[test]
fn a_signal_without_a_valid_wall_time_is_dropped_counted_and_not_remembered() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        for bad in [0, 5_000_000_000_000] {
            r.time.wall_base.store(bad, Ordering::SeqCst);
            camera.motion(true).await;
            idle(&mut r).await;
        }
        assert_eq!(r.src.counters().unstamped_signals, 2);
        r.time.wall_base.store(WALL0, Ordering::SeqCst);
        camera.motion(true).await;
        // Still reported: the dropped ones did not count as "already told".
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

#[test]
fn a_wrong_wall_clock_clamps_connected_and_lost_instead_of_dropping_them() {
    paused(async {
        for (base, want) in [(0, UnixMs::MIN), (5_000_000_000_000, UnixMs::MAX)] {
            let mut r = rig();
            r.time.wall_base.store(base, Ordering::SeqCst);
            let (item, camera) = r
                .with_camera(|mut c| async move {
                    c.accept_all().await;
                    c
                })
                .await;
            let Ok(SourceItem::Connected { at, .. }) = item else {
                panic!("{item:?}")
            };
            assert_eq!(at.wall, want);
            drop(camera);
            let SourceItem::Lost { at, .. } = r.item().await else {
                panic!("not lost")
            };
            assert_eq!(at.wall, want);
        }
    });
}

/// Lets the source handle what has arrived; it must yield nothing.
async fn idle(r: &mut Rig) {
    let waited = tokio::time::timeout(std::time::Duration::from_millis(10), r.src.next()).await;
    assert!(waited.is_err(), "{waited:?}");
}

#[test]
fn unknown_and_unasked_messages_are_skipped_and_counted() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        // Unknown ids with bodies that are not XML in any cipher; known ids nobody asked for.
        for id in [0_u32, 3, 145, 252, u32::MAX] {
            let mut bytes = long(id, 200, 0, Tag::default(), 3).to_bytes();
            bytes.extend([0xff, 0x00, 0xff]);
            camera.send(&bytes).await;
        }
        for id in [1_u32, 2, 31, 36, 37, 93] {
            camera
                .send(&long(id, 401, 0, Tag::default(), 0).to_bytes())
                .await;
        }
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        let c = r.src.counters();
        assert_eq!((c.unknown_messages, c.unexpected_messages), (5, 6));
    });
}

#[test]
fn a_binary_announcement_is_counted_and_its_payload_never_read() {
    paused(async {
        let mut r = rig();
        r.level = 0x00;
        let mut camera = r.connect().await;
        let ext = "<Extension version=\"1.1\"><binaryData>1</binaryData></Extension>";
        let payload = crate::rig::alarm(&[(0, "MD", "none")]);
        let mut header = long(33, 200, 0, Tag::default(), ext.len() + payload.len());
        header.variant = Variant::Long {
            class: LongClass::Camera,
            status: 200,
            payload_offset: u32::try_from(ext.len()).unwrap(),
        };
        let mut bytes = header.to_bytes();
        bytes.extend(ext.bytes().chain(payload.bytes()));
        camera.send(&bytes).await;
        // The payload says motion and is not believed: it may be anything, a stop included.
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(r.src.last_error(), Some(&SessionError::UnreadableEvent));
        assert_eq!(r.src.counters().binary_messages, 1);
        camera.closed().await;
        // An extension that announces no binary payload hides nothing.
        let mut camera = r.connect().await;
        let plain = ext.replace(">1<", ">0<");
        let mut bytes = header.to_bytes();
        bytes.extend(plain.bytes().chain(payload.bytes()));
        camera.send(&bytes).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.src.counters().binary_messages, 1);
    });
}

#[test]
fn a_push_that_is_not_xml_ends_the_session_because_a_stop_may_be_lost() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        let junk = "not xml";
        let push = camera.frame(long(33, 200, 0, Tag::default(), junk.len()), junk);
        camera.send(&push).await;
        assert_eq!(r.item().await, lost(r.now()));
        assert!(matches!(
            r.src.last_error(),
            Some(SessionError::Body(BodyError::Xml(_)))
        ));
        camera.closed().await;
    });
}
