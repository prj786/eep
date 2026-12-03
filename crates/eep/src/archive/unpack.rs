//! Unpacking an archive as the user who asked — never as root: bsdtar
//! (libarchive, which eep's package needs anyway), with its safe defaults
//! (no `..`, no absolute paths, nothing written through a link) and
//! nothing of the archive's owners, ACLs, attributes or flags.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::fetch::Fetched;

/// The endings eep takes, longest first (`.tar.gz` before `.gz`).
const ENDINGS: [&str; 10] = [
    ".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2", ".tgz", ".txz", ".tzst", ".tbz2", ".tbz", ".zip",
];
/// The largest archive eep unpacks.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// `Something.tar.gz` (any case, any of [`ENDINGS`]), not hidden: an
/// archive eep can make an app of.
pub fn is_archive_name(name: &str) -> bool {
    !name.starts_with('.') && ending(name).is_some_and(|e| name.len() > e.len())
}

fn ending(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    ENDINGS.into_iter().find(|e| lower.ends_with(e))
}

/// The name without its archive ending: `Antigravity.tar.gz` → `Antigravity`.
pub fn stem(name: &str) -> &str {
    ending(name).map_or(name, |e| &name[..name.len() - e.len()])
}

/// Unpack `file` into the empty folder `dest`, telling `on` how many of the
/// archive's bytes are read (`on` stops it by answering `false`). Returns
/// the archive's sha256 and size, read on the way.
pub fn unpack(file: &Path, dest: &Path, on: &mut dyn FnMut(u64, u64) -> bool) -> Result<Fetched> {
    let size = std::fs::metadata(file)
        .with_context(|| format!("reading {}", file.display()))?
        .len();
    if size > MAX_BYTES {
        bail!("{} is larger than eep unpacks", file.display());
    }
    let zip = ending(&file.to_string_lossy()) == Some(".zip");
    let mut cmd = Command::new("bsdtar");
    cmd.arg("-x").arg("-f");
    // a zip's table of contents is at its end: bsdtar reads it from the
    // file; every other archive streams through eep, which counts it
    if zip {
        cmd.arg(file);
    } else {
        cmd.arg("-");
    }
    cmd.arg("-C")
        .arg(dest)
        .args(["--no-same-owner", "--no-xattrs", "--no-acls", "--no-fflags"])
        .stdin(if zip { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .context("unpacking needs bsdtar (the libarchive package)")?;
    // what bsdtar says, read aside so it never blocks on a full pipe
    let mut err_pipe = child.stderr.take();
    let said = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err_pipe.as_mut() {
            let _ = e.take(64 * 1024).read_to_string(&mut s);
        }
        s
    });
    let mut hasher = Sha256::new();
    let mut stopped = false;
    if let Some(mut input) = child.stdin.take() {
        let mut src =
            std::fs::File::open(file).with_context(|| format!("reading {}", file.display()))?;
        let mut buf = vec![0u8; 1 << 20];
        let mut done = 0u64;
        loop {
            let n = src.read(&mut buf).context("reading the archive")?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            // bsdtar may stop reading early (a broken archive): its answer says why
            if input.write_all(&buf[..n]).is_err() {
                break;
            }
            done += n as u64;
            if !on(done, size) {
                stopped = true;
                break;
            }
        }
    } else {
        on(0, size);
    }
    if stopped {
        let _ = child.kill();
    }
    let status = child.wait().context("waiting for bsdtar")?;
    let said = said.join().unwrap_or_default();
    if stopped {
        bail!("stopped");
    }
    if !status.success() {
        let first = said
            .lines()
            .map(|l| l.trim_start_matches("bsdtar: ").trim())
            .find(|l| !l.is_empty())
            .unwrap_or("it is damaged, or not an archive");
        bail!("{} does not unpack: {first}", file.display());
    }
    if zip {
        on(size, size);
        return crate::fetch::hash_file(file);
    }
    Ok(Fetched {
        sha256: format!("{:x}", hasher.finalize()),
        size,
    })
}
