//! Pushes to signals (note 7.3, ADR 0007 section 7).

use std::sync::atomic::Ordering;

use wardenlens_baichuan::{BodyError, Encryption, LongClass, SessionError, Tag, Variant};
use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{EventSource, SignalSource as _, SourceItem};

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
    use wardenlens_core::time::UnixMs;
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
        camera.motion(false).await;
        assert_eq!(r.item().await, motion(false, r.now()));
        assert_eq!(r.src.counters().binary_messages, 1);
        // An extension that announces no binary payload hides nothing.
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
