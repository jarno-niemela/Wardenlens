//! ffmpeg as the decoder, a clip to feed it, and one session from start to end.

#![allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    reason = "test helpers, not all used by every test file; panics are failures"
)]

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DECODER_ARGS, DecoderEvent, Ended, Frame, supervise};

use crate::common::{Fake, FakeVideo, Step, next};

const CLIP: &[u8] = include_bytes!("../fixtures/moving.mp4");

/// A launcher that becomes ffmpeg with the product's arguments, or `None` where there is none.
///
/// With `WARDENLENS_TEST_LAUNCHER` (the `wardenlens` binary) and `WARDENLENS_TEST_DECODER` (an ffmpeg that the sandbox can run) it is the product's own
/// way: `decode-child` and its sandbox. `scripts/docker-selftest` sets both. Otherwise it is the system's ffmpeg without the sandbox, because a
/// distribution build needs more files and system calls than the product allows.
pub fn ffmpeg() -> Option<Fake> {
    let given = |name| std::env::var(name).ok();
    match (
        given("WARDENLENS_TEST_LAUNCHER"),
        given("WARDENLENS_TEST_DECODER"),
    ) {
        (Some(launcher), Some(decoder)) => return Some(sandboxed(&launcher, &decoder)),
        (None, None) => {}
        half => panic!("set both variables or none: {half:?}"),
    }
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

fn sandboxed(launcher: &str, decoder: &str) -> Fake {
    // The launcher refuses descriptors that the test runner may have left open. Only bash closes those above 9.
    let close = r#"for f in /proc/$$/fd/*; do n=${f##*/}; [ $n -gt 2 ] && [ $n -ne 255 ] && eval "exec $n>&-"; done; exec "$@""#;
    Fake::new(&format!(
        "exec /bin/bash -c '{close}' bash '{launcher}' decode-child '{decoder}'"
    ))
}

/// The init segment and the 30 fragments of the clip, one picture each.
pub fn clip() -> (Bytes, Vec<Vec<u8>>) {
    let first = CLIP.windows(4).position(|w| w == b"moof").unwrap() - 4;
    let (init, mut rest) = CLIP.split_at(first);
    let size = |b: &[u8]| usize::try_from(u32::from_be_bytes(b[..4].try_into().unwrap())).unwrap();
    let mut fragments = Vec::new();
    while rest.get(4..8) == Some(b"moof") {
        let moof = size(rest);
        let both = moof + size(&rest[moof..]);
        fragments.push(rest[..both].to_vec());
        rest = &rest[both..];
    }
    assert_eq!(fragments.len(), 30);
    (Bytes::copy_from_slice(init), fragments)
}

/// Sets the 64-bit `tfdt` of a fragment.
pub fn at(mut bytes: Vec<u8>, tfdt: u64) -> Bytes {
    let i = bytes.windows(4).position(|w| w == b"tfdt").unwrap();
    assert_eq!(bytes[i + 4], 1, "tfdt version");
    bytes[i + 8..i + 16].copy_from_slice(&tfdt.to_be_bytes());
    Bytes::from(bytes)
}

/// Milliseconds that go on by `step` at each look.
pub struct Ticking {
    now: AtomicU64,
    step: u64,
}

impl Ticking {
    pub fn new(step: u64) -> Self {
        Self {
            now: AtomicU64::new(1000),
            step,
        }
    }
}

impl MonotonicClock for Ticking {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.now.fetch_add(self.step, Ordering::SeqCst))
    }
}

/// Runs one session with a clock that goes on by `step` ms per fragment, and tells `count` how many frames came.
pub async fn play(
    fake: &Fake,
    init: &Bytes,
    steps: Vec<Step>,
    step: u64,
    count: tokio::sync::watch::Sender<usize>,
) -> (Vec<Frame>, Ended) {
    let init = init.clone();
    let clock = Ticking::new(step);
    let (mut decoder, work) = supervise(fake.command(), clock, move || {
        let video = FakeVideo::new(init.clone(), steps.clone());
        async move { Ok(video) }
    });
    tokio::spawn(work);
    let mut frames = Vec::new();
    loop {
        match next(&mut decoder).await {
            DecoderEvent::Frame(frame) => frames.push(frame),
            DecoderEvent::Ended(ended) => return (frames, ended),
            other => panic!("unknown event {other:?}"),
        }
        assert!(frames.len() < 200, "frames without end");
        count.send_replace(frames.len());
    }
}

/// Zeroes every NAL unit of a fragment after its first `keep` bytes. Without them the picture is lost; with the slice header ffmpeg gives a picture
/// that it made up from the one before.
pub fn harm(bytes: &[u8], keep: usize) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    let mut from = bytes.windows(4).position(|w| w == b"mdat").unwrap() + 4;
    while from + 4 < bytes.len() {
        let size = u32::from_be_bytes(bytes[from..from + 4].try_into().unwrap()) as usize;
        bytes[from + 4 + keep.min(size)..from + 4 + size].fill(0);
        from += 4 + size;
    }
    bytes
}
