//! Bounds against a camera that sends too much or nonsense (SEC-2).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns"
)]

use proptest::prelude::*;
use wardenlens_core::events::SourceItem;
use wardenlens_dahua::{MAX_HEAD_BYTES, MAX_HEAD_HEADERS, MAX_PARTS_PER_SECOND, SessionError};

use crate::rig::{OK, advance, event, lost, motion, part, paused, rig, run};

/// A 200 head of exactly `len` bytes.
fn head_of(len: usize) -> String {
    let start = OK.strip_suffix("\r\n").unwrap().to_owned() + "X: ";
    let fill = len - start.len() - 4;
    start + &"y".repeat(fill) + "\r\n\r\n"
}

fn head_with(headers: usize) -> String {
    let have = OK.matches("\r\n").count() - 2;
    let extra = "X: y\r\n".repeat(headers - have);
    OK.strip_suffix("\r\n").unwrap().to_owned() + &extra + "\r\n"
}

#[test]
fn the_response_head_is_bounded_in_bytes_and_headers() {
    let table = [
        (head_of(MAX_HEAD_BYTES), true),
        (head_of(MAX_HEAD_BYTES + 1), false),
        (head_with(MAX_HEAD_HEADERS), true),
        (head_with(MAX_HEAD_HEADERS + 1), false),
        (
            "HTTP/1.1 200 OK\r\n".to_owned() + &"y".repeat(100_000),
            false,
        ),
    ];
    paused(async move {
        for (n, (head, ok)) in table.into_iter().enumerate() {
            let mut r = rig();
            run(&mut r, 1, |mut c| {
                let head = head.clone();
                async move {
                    c.read_plain().await;
                    c.send(&head).await;
                    c.closed().await;
                }
            })
            .await;
            let want = (!ok).then_some(&SessionError::BadResponse);
            assert_eq!(r.src.last_error(), want, "row {n}");
        }
    });
}

/// Interim responses without end do not extend the wait for the head.
#[test]
fn endless_interim_responses_run_into_the_deadline() {
    paused(async {
        let mut r = rig();
        let (at, _) = run(&mut r, 13, |mut c| async move {
            use tokio::io::AsyncWriteExt as _;
            c.read_plain().await;
            while c
                .wire
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .await
                .is_ok()
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await;
        assert_eq!(at, [0, 12_000]);
    });
}

/// The limit is per second and exact. Over it the connection ends, after the signals that came.
#[test]
fn a_flood_of_parts_ends_the_connection() {
    let limit = usize::try_from(MAX_PARTS_PER_SECOND).unwrap();
    paused(async move {
        let mut r = rig();
        let mut camera = r.connect().await;
        for _ in 0..3 {
            advance(1_000).await;
            let bytes =
                part("Heartbeat").repeat(limit - 2) + &event("Start", 0) + &event("Stop", 0);
            camera.send(&bytes).await;
            assert_eq!(r.item().await, motion(true, r.now()));
            assert_eq!(r.item().await, motion(false, r.now()));
        }
        camera.send(&event("Start", 0)).await;
        assert_eq!(r.item().await, motion(true, r.now()));
        assert_eq!(r.item().await, lost(r.now()));
        assert_eq!(r.src.last_error(), Some(&SessionError::TooManyParts));
    });
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Whatever arrives on the stream, the source yields only motion and `Lost`, does not panic
    /// or hang, and connects again afterwards.
    #[test]
    fn arbitrary_streams_never_panic_or_stop_the_source(
        pieces in proptest::collection::vec(
            prop_oneof![
                2 => "[ -~\u{e4}\r\n]{0,60}".prop_map(|text| part(&text)),
                2 => "[ -~\u{e4}]{0,20}".prop_map(|text| event(&text, 0)),
                2 => prop_oneof![Just(event("Start", 0)), Just(event("Stop", 0))],
                1 => "[ -~\u{e4}\r\n-]{0,60}",
            ],
            1..12,
        ),
    ) {
        paused(async move {
            let mut r = rig();
            let mut camera = r.connect().await;
            camera.send(&pieces.concat()).await;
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

    /// Whatever answers the first request, the source survives. What a login is answered with, and
    /// how many there are, is `adversary`'s subject.
    #[test]
    fn arbitrary_responses_never_panic_or_stop_the_source(
        code in 100_u16..600, header in "[ -~]{0,80}", body in "[ -~]{0,40}"
    ) {
        let reply = format!("HTTP/1.1 {code} x\r\nWWW-Authenticate: {header}\r\n\r\n{body}");
        paused(async move {
            let mut r = rig();
            let (_, ended) = run(&mut r, 3, |mut c| {
                let reply = reply.clone();
                async move {
                    c.read_plain().await;
                    c.send(&reply).await;
                }
            })
            .await;
            assert_eq!(ended, None);
        });
    }
}
