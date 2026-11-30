//! eep-helper — the only part of eep that runs as root on a user's behalf:
//! it puts an app into `/Applications` and takes it out again. polkit
//! decides who may ask (`packaging/io.github.prj786.eep.policy`, one action
//! per verb); this program decides what may be asked for.
//!
//! ```text
//! eep-helper install --id ID --name NAME [--card FILE] [--cache DIR] -- PACKAGE
//! eep-helper adopt   --id ID --name NAME --tree DIR [--card FILE] [--replace]
//! eep-helper remove  -- ID…
//! eep-helper refresh            (root itself: pacman's hook, after an upgrade)
//! ```
//!
//! An app is a BUNDLE: a folder `/Applications/<Name>.eep` that root owns,
//! holding the app's own files and its card (`card.toml`). What makes it a
//! part of the system is its TWIN, a small pacman package `eep-<id>` of
//! links from `/usr/…` into the bundle (`twin.rs`). An installed twin is the
//! record that eep installed the app: there is no other.
//!
//! The rules it keeps:
//!
//! - Names are plain: an app id (`a-z 0-9 -`), a package (`a-z 0-9 @ . _ +
//!   -`) — never an option, never a path — and they come after `--`.
//! - An app of the system's repositories comes only from the repositories
//!   `/etc/eep/config.toml` allows (`pacman_repos`; default: Arch's official
//!   ones and ewe's), and so does everything it brings along. pacman fetches
//!   its package file and checks it; only then is it unpacked.
//! - pacman's `-U` only ever gets a twin this program built itself, of
//!   links: never a file a user handed over.
//! - pacman is never given `-y`: an app is installed from the package lists
//!   the system was last upgraded with, so it always matches the system. A
//!   system that is behind its own lists is upgraded first.
//! - What a user hands over — downloads (`--cache`), an unpacked AppImage
//!   (`--tree`), a card (`--card`) — is read as hostile, and nothing in it is
//!   ever run. Nothing written is left to the caller's umask (pkexec hands
//!   it on).
//!
//! One JSON object on stdout, exit 0 (eep's rule 5); pacman's own output
//! goes to stderr.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

mod adopt;
mod arch;
mod bundle;
mod pacman;
mod tree;
mod twin;

#[cfg(test)]
mod tests;

use pacman::Twin;

/// The most apps one `remove` takes.
const MAX_IDS: usize = 32;
/// The largest card a caller may hand over (its icon is at most 96 KiB,
/// more as base64).
const MAX_CARD: u64 = 512 * 1024;
/// The longest folder name before `.eep` (a file name is at most 255 bytes).
const MAX_STEM: usize = 200;
const DEFAULT_REPOS: [&str; 4] = ["core", "extra", "multilib", "ewe"];
/// What starts an app in /Applications: every launcher entry the helper
/// writes says so.
const EEP: &str = "/usr/bin/eep";
/// Messages in plain English as pacman and bsdtar write them, file names as
/// they are: a package's names are UTF-8, and under plain `C` bsdtar can't
/// unpack one with a name that is not ASCII.
const LOCALE: &str = "C.UTF-8";

const USAGE: &str = "usage: eep-helper install --id ID --name NAME [--card FILE] [--cache DIR] -- PACKAGE \
     | adopt --id ID --name NAME --tree DIR [--card FILE] [--replace] | remove -- ID… | refresh";

/// Where things are. Fixed on a real system: nothing here is taken from
/// the caller's environment.
#[derive(Debug, Clone)]
struct Sys {
    pacman: PathBuf,
    pacman_conf: PathBuf,
    bsdtar: PathBuf,
    sha256sum: PathBuf,
    config: PathBuf,
    /// eep's own state: the lock, the twins being built.
    state: PathBuf,
    /// Where apps live.
    apps: PathBuf,
    /// Who the folders above and every bundle must belong to: root (a
    /// test: itself).
    owner: u32,
}

impl Sys {
    fn real() -> Self {
        Self {
            pacman: "/usr/bin/pacman".into(),
            pacman_conf: "/usr/bin/pacman-conf".into(),
            bsdtar: "/usr/bin/bsdtar".into(),
            sha256sum: "/usr/bin/sha256sum".into(),
            config: "/etc/eep/config.toml".into(),
            state: "/var/lib/eep".into(),
            apps: "/Applications".into(),
            owner: 0,
        }
    }
}

fn main() {
    let out = run().unwrap_or_else(|e| json!({ "ok": false, "error": format!("{e:#}") }));
    println!("{out}");
}

fn run() -> Result<Value> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string())
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow::anyhow!("arguments must be plain text"))?;
    if uid_of_self() != Some(0) {
        bail!("eep-helper runs as root: eep starts it through pkexec");
    }
    let sys = Sys::real();
    match args.split_first() {
        Some((verb, rest)) if verb == "install" => arch::install(&sys, caller_uid()?, rest),
        Some((verb, rest)) if verb == "adopt" => adopt::adopt(&sys, caller_uid()?, rest),
        Some((verb, rest)) if verb == "remove" => remove(&sys, rest),
        Some((verb, [])) if verb == "refresh" => {
            // the system's own step after an upgrade (eep-refresh.service):
            // nobody asks for it through polkit
            if std::env::var_os("PKEXEC_UID").is_some() {
                bail!("refresh is run by the system itself, after an upgrade");
            }
            arch::refresh(&sys)
        }
        _ => bail!("{USAGE}"),
    }
}

fn uid_of_self() -> Option<u32> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// Who asked: pkexec says (`PKEXEC_UID`), sudo says (`SUDO_UID`); a root
/// shell is root itself.
fn caller_uid() -> Result<u32> {
    for var in ["PKEXEC_UID", "SUDO_UID"] {
        if let Ok(v) = std::env::var(var) {
            return v.parse().with_context(|| format!("{var}={v:?}"));
        }
    }
    Ok(0)
}

// ── names ────────────────────────────────────────────────────────────────

/// A pacman package name: it becomes an argument of pacman, so it is a
/// plain name. (The same rule as `eep_core::card::valid_package`; this
/// program links nothing of eep's on purpose.)
fn valid_package(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 96
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"@._+-".contains(c))
}

/// An eep app id (`eep_core::valid_id`: `a-z 0-9 -`, a letter first, at
/// most 64) — never `sys-…`, the ids of apps found on the computer, which
/// eep never installs.
fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && !id.starts_with("sys-")
}

/// The app's twin: `eep-<id>` (a valid package name for every valid id).
fn twin_name(id: &str) -> String {
    format!("eep-{id}")
}

/// The name a person reads, on one line; the id when nothing is left.
fn display_name(name: &str, id: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    match clean.trim() {
        "" => id.to_owned(),
        clean => clean.to_owned(),
    }
}

/// The bundle's folder, `<Name>.eep`: the name without the characters that
/// are awkward in a file name (`Card::file_name`'s rule) or that break a
/// line, never hidden; the id when nothing is left.
fn folder_name(name: &str, id: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    let mut stem = clean.trim().trim_start_matches('.');
    if stem.len() > MAX_STEM {
        let mut end = MAX_STEM;
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        stem = stem[..end].trim_end();
    }
    format!("{}.eep", if stem.is_empty() { id } else { stem })
}

/// A version pacman takes as a `pkgver`: letters, digits, `. + _`; anything
/// else (an epoch's `:`, a release's `-`) becomes `.`. Never empty, and
/// short enough for the twin's file name.
fn safe_version(version: &str) -> String {
    let safe: String = version
        .chars()
        .take(128)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '_') {
                c
            } else {
                '.'
            }
        })
        .collect();
    if safe.is_empty() { "0".into() } else { safe }
}

/// What comes after `--`: one to [`MAX_IDS`] app ids, each once.
fn ids(args: &[String]) -> Result<Vec<String>> {
    let Some((first, ids)) = args.split_first() else {
        bail!("no apps named (their ids come after --)");
    };
    if first != "--" {
        bail!("app ids come after --, got {first:?}");
    }
    if ids.is_empty() || ids.len() > MAX_IDS {
        bail!("between 1 and {MAX_IDS} apps at a time");
    }
    let mut seen = BTreeSet::new();
    for id in ids {
        if !valid_id(id) {
            bail!("{id:?} is not an app id");
        }
        if !seen.insert(id.as_str()) {
            bail!("{id} is named twice");
        }
    }
    Ok(ids.to_vec())
}

/// What a verb was given: each `--flag value` once, `--replace`, and what
/// comes after `--`.
#[derive(Debug, Default)]
struct Opts {
    values: BTreeMap<String, String>,
    replace: bool,
    names: Option<Vec<String>>,
}

impl Opts {
    /// `takes`: the flags the verb knows.
    fn parse(args: &[String], takes: &[&str]) -> Result<Self> {
        let mut o = Self::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--" {
                o.names = Some(it.cloned().collect());
                break;
            }
            if !takes.contains(&a.as_str()) {
                bail!("{a:?} is not an option here ({USAGE})");
            }
            if a == "--replace" {
                o.replace = true;
                continue;
            }
            let v = it.next().with_context(|| format!("{a} takes a value"))?;
            if o.values.insert(a.clone(), v.clone()).is_some() {
                bail!("{a} is given twice");
            }
        }
        Ok(o)
    }

    fn value(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    fn id(&self) -> Result<String> {
        let id = self.value("--id").context("--id ID is missing")?;
        if !valid_id(id) {
            bail!("{id:?} is not an app id");
        }
        Ok(id.to_owned())
    }

    fn name(&self, id: &str) -> Result<String> {
        let name = self.value("--name").context("--name NAME is missing")?;
        Ok(display_name(name, id))
    }

    /// A path the caller names: a whole one, never relative to wherever
    /// pkexec started this.
    fn path(&self, flag: &str) -> Result<Option<PathBuf>> {
        match self.value(flag) {
            None => Ok(None),
            Some(p) if Path::new(p).is_absolute() => Ok(Some(PathBuf::from(p))),
            Some(_) => bail!("{flag} takes a whole path"),
        }
    }
}

// ── the config ───────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
struct Config {
    /// Repositories whose packages eep may install as apps.
    pacman_repos: Option<Vec<String>>,
}

fn allowed_repos(sys: &Sys) -> Result<BTreeSet<String>> {
    let cfg: Config = match std::fs::read_to_string(&sys.config) {
        Ok(text) => {
            toml::from_str(&text).with_context(|| format!("reading {}", sys.config.display()))?
        }
        Err(_) => Config::default(),
    };
    Ok(cfg
        .pacman_repos
        .unwrap_or_else(|| DEFAULT_REPOS.map(String::from).to_vec())
        .into_iter()
        .collect())
}

// ── eep's own folder ─────────────────────────────────────────────────────

/// `/var/lib/eep` — only when it is root's alone. It holds the lock and
/// the twins being built, and a twin is what pacman installs as root, so a
/// folder anybody else could write to (and plant one in) is refused, never
/// trusted. The package makes it (`packaging/eep.tmpfiles`).
fn state_dir(sys: &Sys) -> Result<&Path> {
    closed_dir(&sys.state, 0o755, sys.owner)?;
    Ok(&sys.state)
}

/// Where twins are built: `/var/lib/eep/twins`, root's alone too.
fn twins_dir(sys: &Sys) -> Result<PathBuf> {
    let dir = state_dir(sys)?.join("twins");
    closed_dir(&dir, 0o700, sys.owner)?;
    Ok(dir)
}

/// `dir` when it is `owner`'s alone: a folder (not a link to one) nobody
/// else may write to. Made when it is missing — closed, whatever the
/// caller's umask is.
fn closed_dir(dir: &Path, mode: u32, owner: u32) -> Result<()> {
    if dir.symlink_metadata().is_err() {
        make_dir(dir, mode)?;
    }
    let meta = dir
        .symlink_metadata()
        .with_context(|| format!("{}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != owner || meta.mode() & 0o022 != 0 {
        bail!(
            "{} is not root's alone (its owner or its permissions are wrong): \
             eep keeps nothing there",
            dir.display()
        );
    }
    Ok(())
}

/// One helper at a time: two installs must not both find a name free.
fn lock(sys: &Sys) -> Result<std::fs::File> {
    let dir = state_dir(sys)?;
    let f = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join("helper.lock"))?;
    f.lock().context("waiting for another eep-helper")?;
    Ok(f)
}

// ── files ────────────────────────────────────────────────────────────────

/// A new folder with exactly `mode` (the caller's umask has no say).
fn make_dir(dir: &Path, mode: u32) -> Result<()> {
    std::fs::DirBuilder::new()
        .mode(mode)
        .create(dir)
        .with_context(|| format!("making {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("making {}", dir.display()))
}

/// A new file (never over one that is there) with exactly `mode`, on disk
/// before this returns.
fn write_new(file: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(file)
        .with_context(|| format!("writing {}", file.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// bsdtar (libarchive's), with nothing of the caller's around it.
fn bsdtar(sys: &Sys) -> Command {
    let mut c = Command::new(&sys.bsdtar);
    c.env_clear()
        .env("PATH", "/usr/bin:/usr/sbin")
        .env("LC_ALL", LOCALE)
        .stdin(Stdio::null());
    c
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Unix seconds as RFC 3339, in UTC: when a card says it was installed.
fn rfc3339(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // days since 1970-01-01 → a civil date (Howard Hinnant's algorithm)
    let z = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

// ── undoing ──────────────────────────────────────────────────────────────

/// What a verb has done so far, to take back when a later step fails: the
/// computer is left as it was found.
#[derive(Debug, Default)]
struct Undo {
    /// Package files copied into pacman's cache for it.
    seeded: Vec<PathBuf>,
    /// Dependencies pacman installed for the app.
    deps: Vec<String>,
    /// A new bundle that is not in its place yet.
    tmp: Option<PathBuf>,
    /// The new bundle at a name that was free, and the card the caller had
    /// dropped under it, moved aside.
    placed: Option<(PathBuf, Option<PathBuf>)>,
    /// An old bundle's folder with the new contents swapped in, and where
    /// its old contents wait (`bundle::swap`).
    swapped: Option<(PathBuf, PathBuf)>,
    /// The app's twin, when it had none before.
    twin: Option<String>,
}

impl Undo {
    fn run(self, sys: &Sys) {
        let mut linked = false;
        if let Some(id) = &self.twin
            && matches!(pacman::twin(sys, id), Ok(Twin::Ours))
            && let Err(why) = pacman::step(
                sys,
                &["-R", "--noconfirm", "--noprogressbar"],
                &[twin_name(id)],
            )
        {
            eprintln!("eep-helper: taking {} back: {why}", twin_name(id));
            linked = true;
        }
        // a folder that /usr's links still point into stays: were its name
        // free in /Applications, anybody's folder could take it
        if let Some((dest, aside)) = &self.placed
            && !linked
        {
            let _ = std::fs::remove_dir_all(dest);
            if let Some(aside) = aside {
                let _ = std::fs::rename(aside, dest);
            }
        }
        if let Some((dest, old)) = &self.swapped {
            bundle::unswap(dest, old);
        }
        if let Some(tmp) = &self.tmp {
            let _ = std::fs::remove_dir_all(tmp);
        }
        // they came for this app alone (none was here before): they go
        // with it
        let deps: Vec<String> = pacman::installed(sys, &self.deps).into_iter().collect();
        if !deps.is_empty()
            && let Err(why) = pacman::step(sys, &["-Rns", "--noconfirm", "--noprogressbar"], &deps)
        {
            eprintln!("eep-helper: taking back what came with it: {why}");
        }
        // what was copied in may be why: none of it stays in pacman's cache
        for f in &self.seeded {
            let _ = std::fs::remove_file(f);
        }
    }

    /// It all went in: what was moved aside goes.
    fn done(self) {
        if let Some((_, Some(card))) = &self.placed {
            let _ = std::fs::remove_file(card);
        }
        if let Some((_, old)) = &self.swapped {
            let _ = std::fs::remove_dir_all(old);
        }
    }
}

// ── remove ───────────────────────────────────────────────────────────────

fn remove(sys: &Sys, args: &[String]) -> Result<Value> {
    let ids = ids(args)?;
    let _lock = lock(sys)?;
    let all = bundle::bundles(sys);
    // every one is an app eep installed, or none is touched
    let mut asked = Vec::new();
    for id in &ids {
        let twin = pacman::twin(sys, id)?;
        let folders: Vec<&Path> = all
            .iter()
            .filter(|b| b.id == *id)
            .map(|b| b.path.as_path())
            .collect();
        if twin != Twin::Ours && folders.is_empty() {
            bail!("{id} is not an app in {}", sys.apps.display());
        }
        asked.push((id, twin == Twin::Ours, folders));
    }
    let (mut removed, mut kept) = (Vec::new(), Vec::new());
    // one at a time: one that pacman keeps must not keep the others
    for (id, has_twin, folders) in asked {
        // the links first: a bundle is never gone while /usr points into it
        if has_twin
            && let Err(why) = pacman::step(
                sys,
                &["-Rns", "--noconfirm", "--noprogressbar"],
                &[twin_name(id)],
            )
        {
            kept.push(json!({ "id": id, "why": why }));
            continue;
        }
        match folders
            .iter()
            .find_map(|f| std::fs::remove_dir_all(f).err())
        {
            None => removed.push(id.clone()),
            Some(e) => kept.push(json!({ "id": id, "why": format!("deleting its folder: {e}") })),
        }
    }
    Ok(json!({ "ok": true, "removed": removed, "kept": kept }))
}
