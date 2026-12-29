//! The supervisor with a real ffmpeg and a synthetic clip (`fixtures/README.md`).
//!
//! The system's ffmpeg runs here without the sandbox: a distribution build needs more files and system calls than the product allows. The product's
//! own static build is decoded inside the sandbox by `scripts/docker-selftest` (ADR 0017 section 2). Without ffmpeg these tests say so and pass;
//! with `WARDENLENS_REQUIRE_DECODER=1` they fail.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    reason = "test code: helpers outside #[test] fns on synthetic data; panics are failures"
)]

mod common;

use std::process::Command;

use bytes::Bytes;
use common::{Fake, Step, session};
use wardenlens_core::live::LiveEndReason;
use wardenlens_decode::{DECODER_ARGS, DecodeEnd, FRAME_BYTES, LUMA_BYTES};

const CLIP: &[u8] = include_bytes!("fixtures/moving.mp4");

/// A launcher that becomes the system's ffmpeg with the product's arguments, or `None` when there is none.
fn ffmpeg() -> Option<Fake> {
    let found = Command::new("ffmpeg").arg("-version").output();
    if !found.is_ok_and(|o| o.status.success()) {
        assert!(
            std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_none_or(|v| v != "1"),
            "WARDENLENS_REQUIRE_DECODER=1, but ffmpeg cannot be run"
        );
        eprintln!("SKIPPED: ffmpeg cannot be run");
        return None;
    }
    let path = std::env::var("PATH").unwrap();
    let args: Vec<_> = DECODER_ARGS.iter().map(|a| format!("'{a}'")).collect();
    Some(Fake::new(&format!(
        "PATH='{path}' exec ffmpeg {}",
        args.join(" ")
    )))
}

/// The clip as its init segment and one fragment per picture of 9000 ticks.
fn clip() -> (Bytes, Vec<Bytes>) {
    let mut boxes = Vec::new();
    let mut rest = CLIP;
    while let Some((size, _)) = rest.split_first_chunk::<4>() {
        let (one, after) = rest.split_at(usize::try_from(u32::from_be_bytes(*size)).unwrap());
        boxes.push(one);
        rest = after;
    }
    let is = |b: &[u8], kind: &[u8]| b.get(4..8) == Some(kind);
    let first = boxes.iter().position(|b| is(b, b"moof")).unwrap();
    let (init, media) = boxes.split_at(first);
    let fragments = media
        .chunks(2)
        .filter(|pair| pair.len() == 2 && is(pair[0], b"moof") && is(pair[1], b"mdat"))
        .map(|pair| Bytes::from(pair.concat()))
        .collect();
    (Bytes::from(init.concat()), fragments)
}

fn steps(fragments: Vec<Bytes>) -> Vec<Step> {
    let mut steps: Vec<_> = (0..)
        .zip(fragments)
        .map(|(i, bytes)| Step::Fragment {
            tfdt: i * 9000,
            duration: 9000,
            bytes,
        })
        .collect();
    steps.push(Step::End(LiveEndReason::Shutdown));
    steps
}

/// Three seconds give 15 frames; the picture moves, so no two are the same.
#[tokio::test]
async fn a_clip_gives_five_frames_per_second_in_order() {
    let Some(fake) = ffmpeg() else { return };
    let (init, fragments) = clip();
    assert_eq!(fragments.len(), 30);
    let (mut decoder, _work) = common::start_with(&fake, init, steps(fragments));
    let (frames, ended) = session(&mut decoder).await;
    assert!(
        matches!(ended.cause, DecodeEnd::InputEnded(LiveEndReason::Shutdown)),
        "{ended:?}"
    );
    assert_eq!(ended.stderr, "");
    assert_eq!(frames.len(), 15);
    for (frame, media) in frames.iter().zip((0_u128..).step_by(200)) {
        assert_eq!(frame.media.as_millis(), media);
        assert_eq!(frame.luma().len(), LUMA_BYTES);
        assert_eq!(frame.yuv420p().len(), FRAME_BYTES);
    }
    // In order: each picture is nearer to its neighbour than to the one five later.
    let distance = |a: usize, b: usize| -> u64 {
        let pairs = frames[a].luma().iter().zip(frames[b].luma());
        pairs.map(|(x, y)| u64::from(x.abs_diff(*y))).sum()
    };
    for k in 0..10 {
        assert!(distance(k, k + 1) > 0, "frame {k} is repeated");
        assert!(distance(k, k + 1) < distance(k, k + 5), "frame {k}");
    }
    fake.assert_reaped();
}

/// ffmpeg repeats the picture before a jump of the media time, and each repeat says so (review of #814).
#[tokio::test]
async fn the_repeats_over_a_media_jump_are_marked() {
    let Some(fake) = ffmpeg() else { return };
    let (init, fragments) = clip();
    let jump = 5 * 90_000_u32;
    let steps: Vec<_> = steps(fragments)
        .into_iter()
        .map(|step| match step {
            // From the keyframe at 1.0 s on, everything is 5 s later.
            Step::Fragment {
                tfdt,
                duration,
                bytes,
            } if tfdt >= 90_000 => Step::Fragment {
                tfdt: tfdt + u64::from(jump),
                duration,
                bytes: later(&bytes, jump),
            },
            other => other,
        })
        .collect();
    let (mut decoder, _work) = common::start_with(&fake, init, steps);
    let (frames, _) = session(&mut decoder).await;
    assert_eq!(frames.len(), 40, "the decoder does not fill the jump");
    let still: Vec<usize> = (1..40)
        .filter(|&k| frames[k].luma() == frames[k - 1].luma())
        .collect();
    assert!(still.len() >= 24, "{still:?}");
    for k in still {
        assert!(frames[k].after_gap, "repeat {k} looks calm");
    }
    assert!(frames[30].after_gap);
}

/// Adds to the `tfdt` box (version 1) of a fragment.
fn later(fragment: &[u8], ticks: u32) -> Bytes {
    let mut bytes = fragment.to_vec();
    let at = bytes.windows(4).position(|w| w == b"tfdt").unwrap();
    assert_eq!(bytes[at + 4], 1, "tfdt version");
    let low = at + 12..at + 16;
    let old = u32::from_be_bytes(bytes[low.clone()].try_into().unwrap());
    bytes[low].copy_from_slice(&(old + ticks).to_be_bytes());
    Bytes::from(bytes)
}

/// Bytes that are no video. ffmpeg takes them for the start of a large box and waits for more, so the input ends here; without that end the child
/// would run into the 10 s to the first frame.
#[tokio::test]
async fn garbage_is_a_decoder_failure() {
    let Some(fake) = ffmpeg() else { return };
    let noise: Vec<u8> = (0..60_000_u32)
        .map(|i| u8::try_from(i.wrapping_mul(2_654_435_761) >> 24).unwrap())
        .collect();
    let rubbish = Step::Fragment {
        tfdt: 0,
        duration: 9000,
        bytes: Bytes::from(noise.clone()),
    };
    let (mut decoder, _work) = common::start_with(
        &fake,
        Bytes::from(noise),
        vec![rubbish, Step::End(LiveEndReason::SourceLost)],
    );
    let (frames, ended) = session(&mut decoder).await;
    assert_eq!(frames.len(), 0);
    match ended.cause {
        DecodeEnd::Exited(code) => assert_ne!(code, 0),
        other => panic!("{other:?}"),
    }
    assert_ne!(ended.stderr, "");
    fake.assert_reaped();
}
