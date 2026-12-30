//! Files that a test makes and then runs. A child writes them: a descriptor of the test process that is open for writing could be
//! inherited by the fork of a sibling test, and the start of the file then fails with "Text file busy" (#697, #898).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes a script (mode 0755).
pub(crate) fn write_script(path: &Path, text: &str) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 -- "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = writer.stdin.take().unwrap();
    stdin.write_all(text.as_bytes()).unwrap();
    drop(stdin);
    let status = writer.wait().unwrap();
    assert!(status.success(), "cannot write {}", path.display());
}

/// Copies a program (mode 0755).
pub(crate) fn copy_executable(from: &Path, to: &Path) {
    let status = Command::new("/bin/sh")
        .args(["-c", r#"cp -T -- "$1" "$2" && chmod 755 -- "$2""#, "sh"])
        .args([from, to])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "cannot copy {} to {}",
        from.display(),
        to.display()
    );
}
