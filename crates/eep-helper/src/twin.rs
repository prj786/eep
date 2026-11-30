//! The twin: a small pacman package `eep-<id>` of links from `/usr/…` into
//! a bundle, built here and installed with `pacman -U`.
//!
//! pacman owning the links is what makes an app in /Applications part of
//! the system: its hooks run for them (icon cache, desktop database,
//! schemas, ldconfig…), the app's libraries are never "orphans", and
//! `pacman -Rns eep-<id>` takes the links and every library nothing else
//! needs. It is built from a folder of root's alone (`/var/lib/eep/twins`),
//! of links this program made: nothing in it comes from a user.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, bail};

use crate::pacman::{self, PACKAGER};
use crate::{Sys, bsdtar, make_dir, now_unix, safe_version, twin_name, twins_dir, write_new};

/// What a twin's `url` says.
const URL: &str = "https://github.com/prj786/eep";
/// The folders of an arch bundle that are linked into the system.
const TOPS: [&str; 3] = ["usr", "opt", "etc"];
/// Every entry of a twin is root's, whoever built it.
const OWNER: [&str; 8] = [
    "--uid", "0", "--gid", "0", "--uname", "root", "--gname", "root",
];
/// Nothing of the building folder's own (flags, attributes, ACLs) goes in.
const PLAIN: [&str; 3] = ["--no-fflags", "--no-xattrs", "--no-acls"];

/// What a twin links.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Links<'a> {
    /// An arch bundle: every file and link under its `usr/`, `opt/` and
    /// `etc/`, at the same path in the system.
    Tree,
    /// An AppImage bundle: its launcher entry, `share/applications/<this>`,
    /// as `/usr/share/applications/<this>`.
    Entry(&'a str),
}

#[derive(Debug)]
pub(crate) struct Twin<'a> {
    pub id: &'a str,
    pub name: &'a str,
    /// The app's version (made safe for pacman here).
    pub version: &'a str,
    /// The bundle, where it is for good: the links' targets.
    pub bundle: &'a Path,
    pub depends: &'a [String],
    pub links: Links<'a>,
}

/// Build the twin and let pacman install it. Its building folder goes
/// either way.
pub(crate) fn install(sys: &Sys, twin: &Twin<'_>) -> Result<()> {
    let dir = twins_dir(sys)?.join(format!("{}.{}", twin_name(twin.id), std::process::id()));
    // root's alone: only an earlier run of this can have left it
    let _ = std::fs::remove_dir_all(&dir);
    make_dir(&dir, 0o700)?;
    let done = (|| -> Result<()> {
        let file = build(sys, twin, &dir)?;
        // pacman -U would fetch a dependency that is not here, from any
        // repository: everything it needs must be installed already
        let missing = pacman::missing(sys, twin.depends)?;
        if !missing.is_empty() {
            bail!(
                "{} needs {}, which is not installed",
                twin.name,
                missing.join(", ")
            );
        }
        pacman::step(
            sys,
            &["-U", "--noconfirm", "--noprogressbar"],
            &[file.as_os_str()],
        )
        .map_err(|why| anyhow::anyhow!("pacman would not install {}: {why}", twin_name(twin.id)))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    done
}

/// The package file, `eep-<id>-<version>-1-any.pkg.tar.zst`, in `dir`.
pub(crate) fn build(sys: &Sys, twin: &Twin<'_>, dir: &Path) -> Result<PathBuf> {
    let root = dir.join("root");
    make_dir(&root, 0o755)?;
    let mut size = 0;
    let mut tops: Vec<&str> = Vec::new();
    match twin.links {
        Links::Tree => {
            for top in TOPS {
                let from = twin.bundle.join(top);
                if from.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    mirror(&from, &root.join(top), &mut size)?;
                    tops.push(top);
                }
            }
        }
        Links::Entry(entry) => {
            for d in ["usr", "usr/share", "usr/share/applications"] {
                make_dir(&root.join(d), 0o755)?;
            }
            let target = twin.bundle.join("share/applications").join(entry);
            std::os::unix::fs::symlink(&target, root.join("usr/share/applications").join(entry))?;
            size += target.as_os_str().len() as u64;
            tops.push("usr");
        }
    }
    write_new(
        &root.join(".PKGINFO"),
        pkginfo(twin, size, now_unix()).as_bytes(),
        0o644,
    )?;
    // what makepkg adds too, so `pacman -Qkk` can check the links later
    tar(
        sys,
        &root,
        &[
            "-c",
            "-z",
            "--format=mtree",
            "--options=!all,use-set,type,uid,gid,mode,time,size,md5,sha256,link",
        ],
        &root.join(".MTREE"),
        std::iter::once(".PKGINFO").chain(tops.iter().copied()),
    )?;
    let file = dir.join(format!(
        "{}-{}-1-any.pkg.tar.zst",
        twin_name(twin.id),
        safe_version(twin.version)
    ));
    // .PKGINFO first: pacman reads a package's facts from its start
    tar(
        sys,
        &root,
        &["-c", "--zstd"],
        &file,
        [".PKGINFO", ".MTREE"]
            .into_iter()
            .chain(tops.iter().copied()),
    )?;
    Ok(file)
}

fn tar<'a>(
    sys: &Sys,
    root: &Path,
    how: &[&str],
    out: &Path,
    names: impl Iterator<Item = &'a str>,
) -> Result<()> {
    let o = bsdtar(sys)
        .current_dir(root)
        .args(how)
        .args(OWNER)
        .args(PLAIN)
        .arg("-f")
        .arg(out)
        .args(names)
        .stdout(Stdio::null())
        .output()
        .context("running bsdtar")?;
    if !o.status.success() {
        bail!(
            "building {}: {}",
            out.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    Ok(())
}

/// The links of an arch bundle's folder `from`, in `to`: a link for every
/// file and link, a real folder for every folder (with the folder's own
/// permissions: pacman compares them with the system's). Anything else a
/// package could hold is not linked.
fn mirror(from: &Path, to: &Path, size: &mut u64) -> Result<()> {
    let mode = from.symlink_metadata()?.mode();
    make_dir(to, 0o700)?;
    let mut names: Vec<OsString> = std::fs::read_dir(from)
        .and_then(|d| d.map(|e| e.map(|e| e.file_name())).collect())
        .with_context(|| format!("reading {}", from.display()))?;
    names.sort();
    for name in names {
        let (src, dst) = (from.join(&name), to.join(&name));
        let meta = src.symlink_metadata()?;
        if meta.is_dir() {
            mirror(&src, &dst, size)?;
        } else if meta.is_file() || meta.file_type().is_symlink() {
            std::os::unix::fs::symlink(&src, &dst)?;
            *size += src.as_os_str().len() as u64;
        }
    }
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode & 0o777))?;
    Ok(())
}

/// The twin's `.PKGINFO`: what pacman knows of it.
pub(crate) fn pkginfo(twin: &Twin<'_>, size: u64, built: u64) -> String {
    let name = twin_name(twin.id);
    let desc: String = format!("{} — an eep app in {}", twin.name, twin.bundle.display())
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut s = format!(
        "# Generated by eep-helper\n\
         pkgname = {name}\n\
         pkgbase = {name}\n\
         pkgver = {}-1\n\
         pkgdesc = {desc}\n\
         url = {URL}\n\
         builddate = {built}\n\
         packager = {PACKAGER}\n\
         size = {size}\n\
         arch = any\n",
        safe_version(twin.version)
    );
    for dep in twin.depends {
        let _ = writeln!(s, "depend = {dep}");
    }
    s
}
