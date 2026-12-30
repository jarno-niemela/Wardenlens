//! The command that starts a decoder: the launcher of this service with one argument, and nothing else.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

/// The two programs of a decoder child. Both paths are absolute, so no search path decides what runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderCommand {
    launcher: PathBuf,
    program: PathBuf,
}

/// A path that is not absolute.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the path {} is not absolute", .0.display())]
pub struct RelativePath(PathBuf);

impl DecoderCommand {
    /// `launcher` is the `wardenlens` binary (it becomes the decoder, see [`crate::decode_child`]), `program` the decoder's file.
    ///
    /// # Errors
    /// [`RelativePath`] with the first path that is not absolute.
    pub fn new(
        launcher: impl Into<PathBuf>,
        program: impl Into<PathBuf>,
    ) -> Result<Self, RelativePath> {
        let absolute = |path: PathBuf| {
            if path.is_absolute() {
                Ok(path)
            } else {
                Err(RelativePath(path))
            }
        };
        Ok(Self {
            launcher: absolute(launcher.into())?,
            program: absolute(program.into())?,
        })
    }

    /// The decoder's file.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// No shell, an empty environment, three pipes. The child is killed when its handle is dropped, whatever drops it.
    pub(crate) fn build(&self) -> Command {
        let mut command = Command::new(&self.launcher);
        command
            .arg("decode-child")
            .arg(&self.program)
            .env_clear()
            .current_dir(Path::new("/"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_the_launcher_and_the_program_and_nothing_else() {
        let command = DecoderCommand::new("/bin/launcher", "/bin/decoder")
            .unwrap()
            .build();
        let std = command.as_std();
        assert_eq!(std.get_program(), "/bin/launcher");
        assert_eq!(
            std.get_args().collect::<Vec<_>>(),
            ["decode-child", "/bin/decoder"]
        );
        assert_eq!(std.get_envs().count(), 0);
        assert_eq!(std.get_current_dir(), Some(Path::new("/")));
        assert!(command.get_kill_on_drop());
    }

    #[test]
    fn a_relative_path_is_refused_in_either_place() {
        for (launcher, program, bad) in [("a", "/b", "a"), ("/a", "b", "b"), ("/a", "", "")] {
            assert_eq!(
                DecoderCommand::new(launcher, program),
                Err(RelativePath(bad.into()))
            );
        }
    }
}
