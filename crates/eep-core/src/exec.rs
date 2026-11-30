//! Starting a program that was written a moment ago (an AppImage that was
//! just downloaded or copied).

use std::io::ErrorKind;
use std::process::{Child, Command};
use std::time::Duration;

/// `cmd.spawn()`, waiting out "Text file busy": the kernel refuses to run
/// a file that any process still has open for writing — the copy that put
/// it there, or a child forked by another thread while this process was
/// writing it (it holds the open file until it has started its own
/// program, a moment later). Tried for two seconds; any other failure,
/// and that one after two seconds, is returned as it is.
pub fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy && tries < 40 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}
