//! The supervised decoder child (ADR 0017 section 2).
//!
//! A hostile camera controls the H.264 that is decoded, so the decoder (a small static ffmpeg) runs as a child process that can reach no file, no
//! network and no other process. This crate is that boundary, in two halves (the supervisor follows):
//!
//! * [`decode_child`], the launcher: the internal subcommand `wardenlens decode-child`, which limits itself and then becomes the decoder.
//!
//! What this crate must not do: open a network connection, read the configuration, or pass anything about a camera to the child.

mod launcher;
mod refusal;

pub use launcher::decode_child;

/// The arguments of the decoder, all of them (ADR 0017 Appendix A). The launcher adds them, so nobody can pass others.
pub const DECODER_ARGS: [&str; 32] = [
    "-hide_banner",
    "-loglevel",
    "error",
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
