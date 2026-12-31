//! The supervised decoder child (ADR 0017 section 2).
//!
//! A hostile camera controls the H.264 that is decoded, so the decoder (a small static ffmpeg) runs as a child process that can reach no file, no
//! network and no other process. This crate is that boundary, in two halves:
//!
//! * [`decode_child`], the launcher: the internal subcommand `wardenlens decode-child`, which limits itself and then becomes the decoder.
//! * [`supervise`], the supervisor: starts that child without a shell and with an empty environment, feeds it the fragments of a live subscription,
//!   and yields [`Frame`]s and the cause of every end. [`Intake`] says whether video arrived that no frame shows. Every queue is bounded, every wait has a deadline, and no child outlives its session.
//!
//! # Tests
//! The supervisor is tested with shell scripts as decoders, and with the system's ffmpeg if there is one (`WARDENLENS_REQUIRE_DECODER=1`: a missing
//! ffmpeg is a failure). The sandbox is tested through the real binary in `crates/wardenlens-cli/tests/decode_child_816.rs`. It needs Linux 6.12
//! with Landlock; on an older kernel those tests check that nothing is started and print `SKIPPED` (`WARDENLENS_REQUIRE_SANDBOX=1`: a failure).
//! `scripts/docker-selftest` runs these tests again in the image, with the image's own binary, ffmpeg and sandbox together
//! (`WARDENLENS_TEST_LAUNCHER`, `WARDENLENS_TEST_DECODER`), and measures the delay of ffmpeg (`tests/decoder_delay.rs`).
//!
//! # Limits
//! What this crate must not do: open a network connection, read the configuration, or pass anything about a camera to the child.

mod command;
mod delay;
mod end;
mod frame;
mod intake;
mod launcher;
mod pace;
mod refusal;
mod restart;
mod session;
mod stderr;
mod supervisor;
mod timeline;
mod watchdog;

pub use command::{DecoderCommand, RelativePath};
pub use end::{DecodeEnd, Ended};
pub use frame::{DecoderEvent, FRAME_BYTES, FRAME_HEIGHT, FRAME_WIDTH, Frame, LUMA_BYTES};
pub use intake::Intake;
pub use launcher::decode_child;
pub use supervisor::{Decoder, supervise};

/// The arguments of the decoder, all of them (ADR 0017 Appendix A). The launcher adds them, so nobody can pass others.
pub const DECODER_ARGS: [&str; 32] = [
    "-hide_banner",
    "-loglevel",
    // Not only the first of equal messages: each one marks frames (`stderr.rs`).
    "repeat+error",
    "-nostats",
    "-protocol_whitelist",
    "pipe",
    "-threads",
    "1",
    "-flags",
    "low_delay",
    "-probesize",
    "4096",
    "-analyzeduration",
    "0",
    "-f",
    "mov",
    "-i",
    "pipe:0",
    "-an",
    "-sn",
    "-dn",
    "-filter_threads",
    "1",
    "-vf",
    "fps=5,scale=320:240:flags=area,format=yuv420p",
    "-fps_mode",
    "passthrough",
    "-f",
    "rawvideo",
    "-flush_packets",
    "1",
    "pipe:1",
];
