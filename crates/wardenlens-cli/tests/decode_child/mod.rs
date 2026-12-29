//! The launcher and the C programs of these tests: built here by cargo and `cc`, or, in the image of `scripts/docker-selftest`, those of the image.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers; panics are failures in tests"
)]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The `wardenlens` binary: `WARDENLENS_TEST_LAUNCHER`, or the one that cargo built with the test.
pub(crate) fn launcher() -> PathBuf {
    std::env::var_os("WARDENLENS_TEST_LAUNCHER")
        .map_or_else(|| env!("CARGO_BIN_EXE_wardenlens").into(), PathBuf::from)
}

/// Compiles the static program `from` to `to`. The image has no compiler: there `WARDENLENS_TEST_PROGRAMS` is a directory with every program, each
/// named like its source without `.c`.
pub(crate) fn cc(from: &Path, to: &Path) -> io::Result<Output> {
    match std::env::var_os("WARDENLENS_TEST_PROGRAMS") {
        // Copied by a child: see #697.
        Some(built) => Command::new("/bin/cp")
            .arg(Path::new(&built).join(from.file_stem().unwrap()))
            .arg(to)
            .output(),
        None => Command::new("cc")
            .args(["-static", "-O1", "-pthread", "-o"])
            .args([to, from])
            .output(),
    }
}
