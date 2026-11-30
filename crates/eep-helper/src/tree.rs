//! Copying a tree a user made — an unpacked AppImage — into a bundle, as
//! root.
//!
//! Everything in it is taken for hostile: it can change while it is read,
//! hold links to anywhere, pipes that never answer, files that are not the
//! user's. So:
//!
//! - only folders, files and links, and only the caller's own: anything
//!   else refuses the whole tree (an app with a part missing is no app);
//! - every folder is opened once, without following a link, and what is in
//!   it is reached THROUGH that open folder (`/proc/self/fd/N/name`, which
//!   is what `openat` does): a folder swapped for a link meanwhile leads
//!   nowhere;
//! - a file is read from what was opened and checked, never more bytes than
//!   it had when it was opened;
//! - a link is copied as a link: its target is data, never followed;
//! - what lands is root's, with the rwx bits it had — but never setuid,
//!   setgid or sticky, and writable by root alone: every user's eep trusts
//!   a bundle because root alone can change it.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::make_dir;

const MAX_BYTES: u64 = 16 << 30;
const MAX_ENTRIES: u64 = 500_000;
/// Folders in folders (each one open while its own are copied).
const MAX_DEPTH: usize = 64;

#[derive(Debug, Default)]
struct Budget {
    bytes: u64,
    entries: u64,
}

/// Copy the caller's tree `from` to `to` (which must not exist; its parent
/// is root's).
pub(crate) fn copy(from: &Path, to: &Path, caller: u32) -> Result<()> {
    let dir = open_dir(from, caller).with_context(|| format!("{}", from.display()))?;
    let mode = dir.metadata()?.mode();
    make_dir(to, 0o700)?;
    copy_dir(&dir, to, Path::new(""), caller, &mut Budget::default(), 0)?;
    std::fs::set_permissions(to, kept(mode))?;
    Ok(())
}

/// The bits a copy keeps: read, write, run — write for root alone.
fn kept(mode: u32) -> std::fs::Permissions {
    std::fs::Permissions::from_mode(mode & 0o755)
}

fn open_dir(path: &Path, caller: u32) -> Result<File> {
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_dir() || meta.uid() != caller {
        bail!("not a folder of the caller's own");
    }
    Ok(f)
}

/// The open folder `dir` as a path: what is in it is looked up in it, and
/// in nothing that has its name now.
fn through(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn copy_dir(
    dir: &File,
    to: &Path,
    rel: &Path,
    caller: u32,
    budget: &mut Budget,
    depth: usize,
) -> Result<()> {
    if depth > MAX_DEPTH {
        bail!("{}: folders deeper than {MAX_DEPTH}", rel.display());
    }
    let here = through(dir);
    // the names first, so only one folder of each level is open at a time
    // — counted as they come: a folder of a million names is refused before
    // it is all read
    let reading = || format!("reading {}", rel.display());
    let mut names: Vec<OsString> = Vec::new();
    for e in std::fs::read_dir(&here).with_context(reading)? {
        names.push(e.with_context(reading)?.file_name());
        budget.entries += 1;
        if budget.entries > MAX_ENTRIES {
            bail!("more than {MAX_ENTRIES} files: not an app eep takes");
        }
    }
    names.sort();
    for name in names {
        let (src, dst, rel) = (here.join(&name), to.join(&name), rel.join(&name));
        let meta = src
            .symlink_metadata()
            .with_context(|| format!("{}", rel.display()))?;
        if meta.uid() != caller {
            bail!("{} is not the caller's own", rel.display());
        }
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(&src).with_context(|| format!("{}", rel.display()))?;
            std::os::unix::fs::symlink(&target, &dst)
                .with_context(|| format!("copying {}", rel.display()))?;
        } else if kind.is_dir() {
            let sub = open_dir(&src, caller).with_context(|| format!("{}", rel.display()))?;
            let mode = sub.metadata()?.mode();
            make_dir(&dst, 0o700)?;
            copy_dir(&sub, &dst, &rel, caller, budget, depth + 1)?;
            std::fs::set_permissions(&dst, kept(mode))?;
        } else if kind.is_file() {
            copy_file(&src, &dst, &rel, caller, budget)?;
        } else {
            bail!(
                "{} is not a file, a folder or a link (a device, a pipe or a socket): \
                 eep takes no such app",
                rel.display()
            );
        }
    }
    Ok(())
}

fn copy_file(src: &Path, dst: &Path, rel: &Path, caller: u32, budget: &mut Budget) -> Result<()> {
    let changed = || format!("{} changed while it was read", rel.display());
    // not through a link, and not waiting for the other end of a pipe
    let f = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(src)
        .with_context(changed)?;
    // of the open file: what is read is what was checked
    let meta = f.metadata()?;
    if !meta.is_file() || meta.uid() != caller {
        bail!("{}", changed());
    }
    budget.bytes += meta.len();
    if budget.bytes > MAX_BYTES {
        bail!("more than {} GiB: not an app eep takes", MAX_BYTES >> 30);
    }
    let mut out = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
        .with_context(|| format!("copying {}", rel.display()))?;
    // one byte past its size shows a file that grew while it was read
    let n = std::io::copy(&mut (&f).take(meta.len() + 1), &mut out)
        .with_context(|| format!("copying {}", rel.display()))?;
    if n != meta.len() {
        bail!("{}", changed());
    }
    out.set_permissions(kept(meta.mode()))?;
    Ok(())
}
