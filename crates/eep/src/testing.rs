//! For tests only.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Write a program (a shell script) that a test then runs.
///
/// Another process writes it, never this one: while a thread here holds a
/// file open for writing, a child that another test's thread forks at that
/// moment inherits the open file, and running the script then fails with
/// "Text file busy" until that child has gone on — a failure seen once in
/// a few hundred runs.
pub fn script(path: &Path, text: &str) {
    let mut sh = Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("sh");
    sh.stdin
        .take()
        .expect("stdin")
        .write_all(text.as_bytes())
        .expect("write");
    assert!(sh.wait().expect("sh").success(), "{}", path.display());
}
