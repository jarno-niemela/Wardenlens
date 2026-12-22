//! A hostile or broken camera: truncation, caps, floods, arbitrary bytes (SEC-2, note 9.5, 10).

use std::sync::atomic::Ordering;
use std::time::Duration;

use proptest::prelude::*;
use wardenlens_baichuan::{
    HeaderError, MAX_BODY_POST_LOGIN, MAX_BODY_PRE_LOGIN, SessionError, Step, Tag,
};
use wardenlens_core::events::{SignalSource as _, SourceItem};

use crate::rig::{long, lost, motion, paused, rig};

#[test]
fn the_end_of_the_stream_is_clean_only_between_frames() {
    paused(async {
        let whole = rig().connect().await.push(&[(0, "MD", "none")]).len();
        for cut in 0..whole {
            let mut r = rig();
            let mut camera = r.connect().await;
            let push = camera.push(&[(0, "MD", "none")]);
            camera.send(&push[..cut]).await;
            drop(camera);
            assert_eq!(r.item().await, lost(r.now()));
            let error = r.src.last_error().unwrap();
            if cut == 0 {
                assert_eq!(error, &SessionError::PeerClosed);
            } else {
                assert!(
                    matches!(
                        error,
                        SessionError::Header(HeaderError::Truncated { have, .. }) if *have == cut
                    ),
                    "{cut}: {error}"
                );
            }
        }
    });
}

#[test]
fn the_body_cap_is_the_small_one_until_the_login_is_accepted() {
    paused(async {
        // Before: one byte over the small cap ends the attempt from the header alone.
        let mut r = rig();
        let both = r.with_camera(|mut c| async move {
            let (login, _) = c.until_login().await;
            let len = usize::try_from(MAX_BODY_PRE_LOGIN + 1).unwrap();
            c.send(&long(145, 200, 0, login.tag, len).to_bytes()).await;
            c.closed().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), both)
                .await
                .is_err()
        );
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Header(HeaderError::BodyTooLarge {
                len: MAX_BODY_PRE_LOGIN + 1,
                max: MAX_BODY_PRE_LOGIN
            }))
        );
        // After: the large cap is exact.
        let mut r = rig();
        let mut camera = r.connect().await;
        let max = usize::try_from(MAX_BODY_POST_LOGIN).unwrap();
        let mut big = long(145, 200, 0, Tag::default(), max).to_bytes();
        big.resize(big.len() + max, 0xaa);
        camera.send(&big).await;
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.src.counters().unknown_messages, 1);
        camera
            .send(&long(145, 200, 0, Tag::default(), max + 1).to_bytes())
            .await;
        assert_eq!(r.item().await, lost(r.now()));
        assert!(matches!(
            r.src.last_error(),
            Some(SessionError::Header(HeaderError::BodyTooLarge { .. }))
        ));
    });
}

#[test]
fn a_bad_magic_ends_the_session() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        // The reversed magic of note 3.6.
        camera.send(&[0xa0, 0xcb, 0xed, 0x0f]).await;
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Header(HeaderError::BadMagic))
        );
    });
}

/// 64 frames a second are handled and the 65th is dropped. A push among the dropped ones ends
/// the session: it may have been a stop.
#[test]
fn frames_over_the_rate_are_dropped_and_counted() {
    paused(async {
        for (noise, dropped) in [(63_usize, 0_u64), (64, 1), (100, 37)] {
            let mut r = rig();
            let mut camera = r.connect().await;
            // Past the window the handshake's frames were counted in.
            tokio::time::advance(Duration::from_secs(1)).await;
            let mut burst = long(145, 200, 0, Tag::default(), 0)
                .to_bytes()
                .repeat(noise);
            burst.extend(camera.push(&[(0, "MD", "none")]));
            let time = r.time.clone();
            camera.send(&burst).await;
            // The push was frame 64 (handled) or a later one (dropped).
            let item = r.item().await;
            if dropped == 0 {
                assert_eq!(item, motion(true, r.now()));
            } else {
                assert_eq!(item, lost(r.now()));
                assert_eq!(r.src.last_error(), Some(&SessionError::PushDropped));
            }
            assert_eq!(time.ms(), 1_000);
            assert_eq!(r.src.counters().dropped_frames, dropped, "{noise}");
            assert_eq!(
                r.src.counters().unknown_messages,
                u64::try_from(noise.min(64)).unwrap()
            );
        }
    });
}

/// Frames that are no push are only counted, and the next second starts over.
#[test]
fn the_rate_window_starts_over_after_a_second() {
    paused(async {
        let mut r = rig();
        let mut camera = r.connect().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        let noise = long(145, 200, 0, Tag::default(), 0).to_bytes();
        // (frames, dropped so far, ms until the next burst)
        for (frames, dropped, wait) in [(100, 36, 999), (1, 37, 1), (65, 38, 1_000)] {
            camera.send(&noise.repeat(frames)).await;
            let quiet = tokio::time::timeout(Duration::from_millis(wait), r.src.next()).await;
            assert!(quiet.is_err());
            assert_eq!(r.src.counters().dropped_frames, dropped);
        }
        // A message 1 is exempt only until the login is accepted.
        let late = long(1, 401, 0, Tag::default(), 0).to_bytes();
        camera.send(&late.repeat(66)).await;
        let quiet = tokio::time::timeout(Duration::from_secs(1), r.src.next()).await;
        assert!(quiet.is_err());
        assert_eq!(r.src.counters().dropped_frames, 40);
        camera.motion(true).await;
        assert_eq!(r.item().await, motion(true, r.now()));
    });
}

/// A push dropped while the subscription is awaited fails the attempt: what was read before it is
/// not the level. Before the login is accepted pushes are skipped anyway, dropped or not.
#[test]
fn a_push_over_the_rate_fails_the_subscription_but_not_the_login() {
    fn burst(c: &crate::rig::Camera) -> Vec<u8> {
        let mut burst = long(145, 200, 0, Tag::default(), 0).to_bytes().repeat(64);
        burst.extend(c.push(&[(0, "MD", "none")]));
        burst
    }
    paused(async {
        let mut r = rig();
        let failing = r.with_camera(|mut c| async move {
            let subscribe = c.until_subscribe().await;
            let bytes = burst(&c);
            c.send(&bytes).await;
            c.reply(subscribe, 200).await;
            c.closed().await;
        });
        let early = tokio::time::timeout(Duration::from_secs(1), failing).await;
        assert!(early.is_err());
        assert_eq!(r.src.last_error(), Some(&SessionError::PushDropped));

        let mut r = rig();
        let (item, ()) = r
            .with_camera(|mut c| async move {
                let (login, _) = c.until_login().await;
                let bytes = burst(&c);
                c.send(&bytes).await;
                c.reply(login, 200).await;
                // The window of the burst is over before the camera answers again.
                let subscribe = c.read(31).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                c.reply(subscribe, 200).await;
            })
            .await;
        assert!(matches!(item, Ok(SourceItem::Connected { .. })), "{item:?}");
        assert!(r.src.counters().dropped_frames >= 1);
    });
}

/// A peer whose data is always ready never lets a timer fire: the deadline is checked anyway.
#[test]
fn a_flood_during_the_login_does_not_extend_its_deadline() {
    paused(async {
        let mut r = rig();
        r.net.tick.store(100, Ordering::SeqCst);
        let both = r.with_camera(|mut c| async move {
            use tokio::io::AsyncWriteExt as _;
            c.until_login().await;
            // 4 MiB is 1,000 reads: 100 s on a clock that moves 100 ms a read.
            let noise = long(145, 200, 0, Tag::default(), 0)
                .to_bytes()
                .repeat(4_096);
            for n in 0..44 {
                if c.wire.write_all(&noise).await.is_err() {
                    return n;
                }
            }
            panic!("the source read the whole flood");
        });
        let _ = tokio::time::timeout(Duration::from_millis(1), both).await;
        assert_eq!(
            r.src.last_error(),
            Some(&SessionError::Timeout(Step::LoginReply))
        );
    });
}

#[derive(Debug, Clone)]
enum Junk {
    Bytes(Vec<u8>),
    Frame(u32, u16, Vec<u8>),
    Push(String, String, u16),
}

fn junk() -> impl Strategy<Value = Junk> {
    prop_oneof![
        1 => proptest::collection::vec(any::<u8>(), 0..64).prop_map(Junk::Bytes),
        4 => (prop_oneof![Just(1_u32), Just(31), Just(93), any::<u32>()], any::<u16>(),
              proptest::collection::vec(any::<u8>(), 0..64))
            .prop_filter("not a push", |(id, _, _)| *id != 33)
            .prop_map(|(id, status, body)| Junk::Frame(id, status, body)),
        4 => ("[^<>&\\r]{0,20}", "[^<>&\\r]{0,20}", 0_u16..3)
            .prop_map(|(status, ai, channel)| Junk::Push(status, ai, channel)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Whatever arrives after the login, the source yields only motion or `Lost`, does not panic
    /// or hang, and connects again afterwards. Pushes are well-formed XML with hostile text.
    #[test]
    fn arbitrary_input_never_panics_or_stops_the_source(
        items in proptest::collection::vec(junk(), 1..12)
    ) {
        paused(async move {
            let mut r = rig();
            let mut camera = r.connect().await;
            for item in &items {
                let bytes = match item {
                    Junk::Bytes(b) => b.clone(),
                    Junk::Frame(id, status, body) => {
                        let mut f = long(*id, *status, 0, Tag::default(), body.len()).to_bytes();
                        f.extend(body);
                        f
                    }
                    Junk::Push(status, ai, channel) => camera.push(&[(*channel, status, ai)]),
                };
                camera.send(&bytes).await;
            }
            drop(camera);
            loop {
                match r.item().await {
                    SourceItem::Signal(_) => {}
                    SourceItem::Lost { .. } => break,
                    other => panic!("{other:?}"),
                }
            }
            r.connect().await;
        });
    }
}
