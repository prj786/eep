//! pacman: what is installed, what an install takes, what a package says
//! of itself, and the steps it takes as root for eep.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::{LOCALE, Sys, twin_name, valid_id, valid_package};

/// The largest signature file copied (they are a few hundred bytes).
const MAX_SIG: u64 = 64 * 1024;
/// Who packaged every twin (`.PKGINFO`'s `packager`): how a twin is told
/// from a package of the same name that is somebody else's.
pub(crate) const PACKAGER: &str = "eep";

/// pacman, with nothing of the caller's around it.
pub(crate) fn pacman(sys: &Sys) -> Command {
    let mut c = Command::new(&sys.pacman);
    c.env_clear()
        .env("PATH", "/usr/bin:/usr/sbin")
        .env("LC_ALL", LOCALE)
        .env("HOME", "/root")
        .stdin(Stdio::null());
    c
}

/// pacman does something: `args`, `--`, `names`. Its own words go to the
/// journal (stderr); stdout stays one JSON object. → its `error:` lines
/// when it says no.
pub(crate) fn step<S: AsRef<OsStr>>(
    sys: &Sys,
    args: &[&str],
    names: &[S],
) -> std::result::Result<(), String> {
    let o = pacman(sys)
        .args(args)
        .arg("--")
        .args(names)
        .stdout(Stdio::from(std::io::stderr()))
        .output()
        .map_err(|e| format!("running pacman: {e}"))?;
    let _ = std::io::stderr().write_all(&o.stderr);
    if o.status.success() {
        Ok(())
    } else {
        Err(said(&o.stderr, "pacman said no"))
    }
}

/// The ones of `names` that are installed.
pub(crate) fn installed(sys: &Sys, names: &[String]) -> BTreeSet<String> {
    if names.is_empty() {
        return BTreeSet::new();
    }
    let Ok(o) = pacman(sys)
        .arg("-Qq")
        .arg("--")
        .args(names)
        .stderr(Stdio::null())
        .output()
    else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| names.contains(l))
        .collect()
}

/// Packages the system's own lists say are newer than what is installed
/// (ones the admin holds back don't count).
pub(crate) fn behind(sys: &Sys) -> usize {
    pacman(sys)
        .arg("-Qu")
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.contains("[ignored]"))
                .count()
        })
        .unwrap_or(0)
}

/// One package pacman would fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub repo: String,
    pub name: String,
    pub size: u64,
    /// The package file's name (the last part of its address).
    pub file: String,
}

pub(crate) fn parse_plan(text: &str) -> Vec<Row> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(4, '|');
            let (repo, name, size, url) = (f.next()?, f.next()?, f.next()?, f.next()?);
            Some(Row {
                repo: repo.to_owned(),
                name: name.to_owned(),
                size: size.parse().ok()?,
                file: url.trim().rsplit('/').next()?.to_owned(),
            })
        })
        .collect()
}

/// What installing `names` takes: they and what they need that is not here.
pub(crate) fn plan(sys: &Sys, names: &[String]) -> Result<Vec<Row>> {
    let o = pacman(sys)
        .args(["-Sp", "--needed", "--print-format", "%r|%n|%s|%l", "--"])
        .args(names)
        .output()
        .context("running pacman")?;
    if !o.status.success() {
        bail!("{}", said(&o.stderr, "pacman does not know these packages"));
    }
    Ok(parse_plan(&String::from_utf8_lossy(&o.stdout)))
}

/// pacman's own words for a failure: its `error:` lines, in one.
pub(crate) fn said(stderr: &[u8], otherwise: &str) -> String {
    let text = String::from_utf8_lossy(stderr);
    let errors: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("error: "))
        .collect();
    if errors.is_empty() {
        otherwise.to_owned()
    } else {
        errors.join("; ")
    }
}

/// What pacman's configuration says of `key`, one value a line.
fn conf(sys: &Sys, key: &str) -> Vec<String> {
    Command::new(&sys.pacman_conf)
        .arg(key)
        .env_clear()
        .env("PATH", "/usr/bin")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// pacman's package caches; it downloads into the first.
pub(crate) fn cache_dirs(sys: &Sys) -> Vec<PathBuf> {
    conf(sys, "CacheDir")
        .into_iter()
        .map(PathBuf::from)
        .filter(|d| d.is_absolute() && d.is_dir())
        .collect()
}

/// The file that says pacman is at work.
pub(crate) fn db_lock(sys: &Sys) -> PathBuf {
    db_path(sys).join("db.lck")
}

/// pacman's own folder: its lock, its copies of the package lists.
fn db_path(sys: &Sys) -> PathBuf {
    conf(sys, "DBPath")
        .into_iter()
        .map(PathBuf::from)
        .find(|d| d.is_absolute())
        .unwrap_or_else(|| "/var/lib/pacman".into())
}

// ── what pacman says of a package ────────────────────────────────────────

/// `pacman -Si` / `-Qi` output: one map of field → value per package.
/// (A long value may go on over lines that start with spaces.)
pub(crate) fn records(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut out = Vec::new();
    let mut cur: BTreeMap<String, String> = BTreeMap::new();
    let mut last: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            last = None;
        } else if line.starts_with(char::is_whitespace) {
            if let Some(v) = last.as_ref().and_then(|k| cur.get_mut(k)) {
                v.push(' ');
                v.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_owned();
            cur.insert(k.clone(), v.trim().to_owned());
            last = Some(k);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// What the package lists say of a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Info {
    pub version: String,
    /// Its direct dependencies, as names ([`dep_names`]).
    pub depends: Vec<String>,
}

/// `pacman -Si` of `package`, as `repo` has it (any: the one pacman
/// would install from, the first).
pub(crate) fn info(sys: &Sys, package: &str, repo: Option<&str>) -> Result<Info> {
    let o = pacman(sys)
        .args(["-Si", "--"])
        .arg(package)
        .output()
        .context("running pacman")?;
    if !o.status.success() {
        bail!("{}", said(&o.stderr, "pacman does not know this package"));
    }
    parse_info(&String::from_utf8_lossy(&o.stdout), package, repo)
        .with_context(|| format!("pacman says nothing of {package}'s version"))
}

pub(crate) fn parse_info(text: &str, package: &str, repo: Option<&str>) -> Option<Info> {
    let recs = records(text);
    let r = recs.iter().find(|r| {
        r.get("Name").is_some_and(|n| n == package)
            && repo.is_none_or(|repo| r.get("Repository").is_some_and(|x| x == repo))
    })?;
    Some(Info {
        version: r.get("Version").filter(|v| !v.is_empty())?.clone(),
        depends: dep_names(r.get("Depends On").map_or("", String::as_str)),
    })
}

/// A package's `Depends On` as the twin's `depend =` lines: names only. A
/// shared object (`libfoo.so=1-64`) is dropped — the package that has it is
/// a dependency by name too — and a version constraint is cut off: the
/// system is never behind its lists, so what is installed satisfies it.
pub(crate) fn dep_names(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for dep in list.split_whitespace() {
        if dep == "None" || dep.contains(".so") {
            continue;
        }
        let name = dep.split(['<', '>', '=']).next().unwrap_or_default();
        if valid_package(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// What pacman has under the name of an app's twin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Twin {
    No,
    /// The twin, built by this program.
    Ours,
    /// A package of that name that is not a twin (`eep-git`…): never
    /// replaced, never removed.
    Other,
}

pub(crate) fn twin(sys: &Sys, id: &str) -> Result<Twin> {
    let name = twin_name(id);
    let o = pacman(sys)
        .args(["-Qi", "--"])
        .arg(&name)
        .stderr(Stdio::null())
        .output()
        .context("running pacman")?;
    let recs = records(&String::from_utf8_lossy(&o.stdout));
    Ok(
        match recs
            .iter()
            .find(|r| r.get("Name").is_some_and(|n| *n == name))
        {
            None => Twin::No,
            Some(r) if r.get("Packager").is_some_and(|p| p == PACKAGER) => Twin::Ours,
            Some(_) => Twin::Other,
        },
    )
}

/// The ids of every twin installed.
pub(crate) fn twins(sys: &Sys) -> Vec<String> {
    let Ok(o) = pacman(sys).arg("-Qq").stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    let names: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::trim)
        .filter(|n| n.starts_with("eep-") && valid_package(n))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let Ok(o) = pacman(sys)
        .args(["-Qi", "--"])
        .args(&names)
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    records(&String::from_utf8_lossy(&o.stdout))
        .iter()
        .filter(|r| r.get("Packager").is_some_and(|p| p == PACKAGER))
        .filter_map(|r| r.get("Name")?.strip_prefix("eep-").map(str::to_owned))
        .filter(|id| valid_id(id))
        .collect()
}

/// The ones of `deps` that nothing installed satisfies (`pacman -T`).
pub(crate) fn missing(sys: &Sys, deps: &[String]) -> Result<Vec<String>> {
    if deps.is_empty() {
        return Ok(Vec::new());
    }
    let o = pacman(sys)
        .args(["-T", "--"])
        .args(deps)
        .stderr(Stdio::null())
        .output()
        .context("running pacman")?;
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

// ── the package file ─────────────────────────────────────────────────────

/// pacman fetches the app's own package file and checks its checksum and
/// signature, as for any install, without installing it (`-Sw`; it
/// fetches what it would install with it too, which is installed next). A
/// file that is in its cache already — one eep copied there — is checked
/// the same way: test/sandbox.sh makes sure the real pacman refuses a
/// corrupted one. Unpacked as root, the file is the one thing here a user
/// could have handed over, so it is held against the package lists once
/// more, by this program ([`listed`]). → the checked file, in pacman's
/// cache (root's).
pub(crate) fn fetch(sys: &Sys, row: &Row, version: &str) -> Result<PathBuf> {
    if !valid_file(&row.file) {
        bail!("pacman names {:?} as the file of {}", row.file, row.name);
    }
    step(
        sys,
        &["-Sw", "--noconfirm", "--noprogressbar"],
        &[row.name.as_str()],
    )
    .map_err(|why| anyhow::anyhow!("pacman could not fetch {}: {why}", row.name))?;
    let file = cache_dirs(sys)
        .into_iter()
        .map(|d| d.join(&row.file))
        .find(|f| f.symlink_metadata().is_ok_and(|m| m.is_file()))
        .with_context(|| format!("{} is not in pacman's cache", row.file))?;
    listed(sys, &file, row, version)?;
    Ok(file)
}

/// `file` is the one the package lists name: its sha256 is the
/// `%SHA256SUM%` of `<name>-<version>` in pacman's own copy of the
/// repository's list (`<DBPath>/sync/<repo>.db`, root's).
fn listed(sys: &Sys, file: &Path, row: &Row, version: &str) -> Result<()> {
    if row.repo.is_empty() || row.repo.starts_with('.') || row.repo.contains(['/', '\0']) {
        bail!("pacman names the repository {:?}", row.repo);
    }
    let db = db_path(sys).join("sync").join(format!("{}.db", row.repo));
    let o = crate::bsdtar(sys)
        .arg("-xOf")
        .arg(&db)
        .arg(format!("{}-{version}/desc", row.name))
        .stderr(Stdio::null())
        .output()
        .context("running bsdtar")?;
    let want = desc_sha256(&String::from_utf8_lossy(&o.stdout)).with_context(|| {
        format!(
            "{} names no sha256 for {} {version}",
            db.display(),
            row.name
        )
    })?;
    let o = Command::new(&sys.sha256sum)
        .arg("--")
        .arg(file)
        .env_clear()
        .env("PATH", "/usr/bin")
        .env("LC_ALL", LOCALE)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("running sha256sum")?;
    let got = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !o.status.success() || got != want {
        bail!(
            "{} is not the file the package lists name for {} {version}",
            file.display(),
            row.name
        );
    }
    Ok(())
}

/// The `%SHA256SUM%` of a package's `desc` in a repository's list.
pub(crate) fn desc_sha256(desc: &str) -> Option<String> {
    let mut lines = desc.lines().map(str::trim);
    lines.find(|l| *l == "%SHA256SUM%")?;
    let sum = lines.next()?.to_ascii_lowercase();
    (sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sum)
}

/// A package file's name as a repository gives it: one plain file name.
pub(crate) fn valid_file(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains(['/', '\0'])
        && name.contains(".pkg.tar")
}

/// Copy the package files the caller already downloaded into pacman's
/// cache, so pacman does not fetch them again. → the names copied.
///
/// The folder is a user's: everything in it is taken for hostile. Only
/// names the plan has; only a regular file that is the caller's own —
/// never through a link, so root reads nothing for a user that the user
/// could not read; never a pipe to wait on; never more bytes than the
/// plan says, however the file grows meanwhile; never over a file that is
/// there. What lands in the cache is root's and nobody else's to change:
/// pacman checks every file's checksum and signature before it uses
/// anything, and must then use the bytes it checked. A wrong file costs a
/// download, nothing else.
pub(crate) fn seed(from: &Path, to: &Path, rows: &[Row], caller: u32) -> Vec<String> {
    let mut copied = Vec::new();
    for row in rows.iter().filter(|r| valid_file(&r.file)) {
        if copy_in(from, to, &row.file, Some(row.size), caller) {
            copied.push(row.file.clone());
            // its signature, when the caller has it (pacman fetches it otherwise)
            let sig = format!("{}.sig", row.file);
            if copy_in(from, to, &sig, None, caller) {
                copied.push(sig);
            }
        }
    }
    copied
}

fn copy_in(from: &Path, to: &Path, name: &str, size: Option<u64>, caller: u32) -> bool {
    let dst = to.join(name);
    if dst.symlink_metadata().is_ok() {
        return false;
    }
    // not through a link, and not waiting for the other end of a pipe
    let Ok(src) = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(from.join(name))
    else {
        return false;
    };
    // of the open file, so nothing can be swapped in between
    let Ok(meta) = src.metadata() else {
        return false;
    };
    let limit = size.unwrap_or(MAX_SIG);
    let whole = match size {
        Some(s) => meta.len() == s,
        None => meta.len() <= MAX_SIG,
    };
    if !meta.is_file() || meta.uid() != caller || !whole {
        return false;
    }
    let tmp = to.join(format!(".eep-{}-{name}", std::process::id()));
    let done = (|| -> std::io::Result<()> {
        let mut out = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&tmp)?;
        out.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        // one byte past the limit shows a file that grew while it was read
        let n = std::io::copy(&mut (&src).take(limit + 1), &mut out)?;
        if n > limit || size.is_some_and(|s| s != n) {
            return Err(std::io::Error::other("the file changed while it was read"));
        }
        out.sync_all()?;
        // a link, not a rename: a file that appeared meanwhile is kept
        std::fs::hard_link(&tmp, &dst)
    })();
    let _ = std::fs::remove_file(&tmp);
    done.is_ok()
}
