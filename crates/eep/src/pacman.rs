//! Apps from Arch's own repositories (`source = "arch"` in the index): the
//! fast way to deliver an app this system already has every library and
//! every driver for. GIMP is 24 MB this way and 367 MB from the Nix cache.
//!
//! The app lives in its own folder in `/Applications`, root's — a bundle
//! (`GIMP.eep/`: its card and its package's own files) — and what it needs
//! is installed into the system the way every package's is. pacman stays
//! the one that installs; eep does what is around the root step, the way it
//! does for a Nix app:
//!
//! ```text
//! pacman -Sp          what the app takes: it and what it needs that is not
//!                     here, from this computer's own package lists (never
//!                     refreshed here: the app must match the system)
//! eep downloads       the package files, several at once, saying how far
//!                     it is, stopping when the card leaves; a mirror that
//!                     no longer has a file is followed by the next one and
//!                     by Arch's archive
//! eep-helper install  the one root step (polkit asks): pacman checks every
//!                     file, installs what the app needs, and the app's own
//!                     package is unpacked into its bundle and linked into
//!                     /usr by a small package of eep's (`eep-<id>`)
//! ```
//!
//! The bytes can come from anywhere; pacman still checks them all — the
//! same idea as a patched piece handed to Nix (`patch.rs`).
//!
//! The helper is also what puts an AppImage into its bundle (`adopt`) and
//! takes a bundle away (`remove`): this file is how eep talks to it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use eep_core::card::{self, Card, valid_package};
use eep_core::catalog::Kind;
use eep_core::http::Http;
use serde_json::{Value, json};

use crate::activity::{self, Activity, Progress};
use crate::fetch::{self, Job};
use crate::paths::{Paths, my_uid, write_atomic};

const HELPER: &str = "/usr/lib/eep/eep-helper";
/// Package files fetched at once (pacman's own default).
const PARALLEL: usize = 5;
/// The largest package file eep downloads.
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Every file Arch's repositories ever had: where a package is when the
/// mirrors have moved on since this computer's last upgrade.
const ARCHIVE: &str = "https://archive.archlinux.org/packages";
const OFFICIAL: [&str; 3] = ["core", "extra", "multilib"];
/// Mirrors tried for one file before the archive.
const MIRRORS: usize = 3;

/// The programs and files this goes through (a test names its own).
#[derive(Debug, Clone)]
pub struct Pacman {
    pub pacman: PathBuf,
    pub conf: PathBuf,
    pub helper: PathBuf,
    /// What starts the helper as root: `pkexec`. `None`: nothing, it is
    /// started as it is (eep runs as root already).
    pub pkexec: Option<PathBuf>,
    /// What the helper packs an app's twin package with.
    pub bsdtar: PathBuf,
}

/// The person did not allow it (closed the password dialog, got it wrong):
/// not something to try again behind their back.
#[derive(Debug)]
pub struct Declined(&'static str);

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Declined {}

/// The person said yes and pacman said no (a conflict, a key it does not
/// trust): trying again by itself would only download and ask again.
#[derive(Debug)]
pub struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Whether an install ended in a way that the person has to look at: it
/// is not tried again behind their back.
pub fn needs_the_person(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Declined>().is_some() || e.downcast_ref::<Refused>().is_some()
}

/// One package pacman would fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub repo: String,
    pub name: String,
    pub version: String,
    pub size: u64,
    pub url: String,
}

impl Planned {
    /// The package file's name.
    pub fn file(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }
}

/// An app to install, as the index has it, and what to call it while it
/// comes.
#[derive(Debug, Clone)]
pub struct Wanted<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub package: &'a str,
    /// Its launcher entry.
    pub entry: Option<&'a str>,
    pub kind: Kind,
    /// The index's icon: the bundle's card carries it.
    pub icon: Option<&'a Path>,
    /// The card in the apps folder that asked for it, if one did.
    pub card: Option<&'a Path>,
}

impl Pacman {
    pub fn from_env() -> Self {
        Self {
            pacman: "pacman".into(),
            conf: "pacman-conf".into(),
            helper: std::env::var_os("EEP_HELPER").map_or_else(|| HELPER.into(), PathBuf::from),
            pkexec: (my_uid() != 0).then(|| "pkexec".into()),
            bsdtar: "/usr/bin/bsdtar".into(),
        }
    }

    fn pacman(&self) -> Command {
        let mut c = Command::new(&self.pacman);
        c.env("LC_ALL", "C").stdin(Stdio::null());
        c
    }

    /// Whether apps can come into `/Applications` here: pacman and eep's
    /// helper are.
    pub fn here(&self) -> bool {
        self.helper.is_file()
            && self
                .pacman()
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    }

    /// [`Pacman::here`], and the helper can be started as root (pkexec)
    /// and pack an app's twin package (bsdtar): `eep doctor`'s answer.
    pub fn ready(&self) -> bool {
        let pkexec = self.pkexec.as_ref().is_none_or(|x| {
            x.is_absolute() && x.is_file()
                || std::env::var_os("PATH")
                    .is_some_and(|v| std::env::split_paths(&v).any(|d| d.join(x).is_file()))
        });
        pkexec && self.bsdtar.is_file() && self.here()
    }

    /// The ones of `packages` that are installed, with their versions.
    pub fn installed(&self, packages: &[String]) -> BTreeMap<String, String> {
        let names: Vec<&String> = packages.iter().filter(|n| valid_package(n)).collect();
        if names.is_empty() {
            return BTreeMap::new();
        }
        let Ok(o) = self
            .pacman()
            .arg("-Q")
            .arg("--")
            .args(&names)
            .stderr(Stdio::null())
            .output()
        else {
            return BTreeMap::new();
        };
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(name, _)| names.iter().any(|n| n == name))
            .map(|(name, version)| (name.to_owned(), version.trim().to_owned()))
            .collect()
    }

    /// Packages this computer's own lists say are newer than what is
    /// installed (ones held back on purpose don't count). More than none:
    /// the lists moved without the system, and a package installed now
    /// would be built for libraries that are not here yet.
    pub fn behind(&self) -> usize {
        self.pacman()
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

    /// What installing `packages` takes: they and what they need that is
    /// not here, as this computer's package lists have them. No root, no
    /// network.
    pub fn plan(&self, packages: &[String]) -> Result<Vec<Planned>> {
        if let Some(bad) = packages.iter().find(|n| !valid_package(n)) {
            bail!("{bad:?} is not a package name");
        }
        let o = self
            .pacman()
            .args(["-Sp", "--needed", "--print-format", "%r|%n|%v|%s|%l", "--"])
            .args(packages)
            .output()
            .context("running pacman (is this an Arch system?)")?;
        if !o.status.success() {
            let text = String::from_utf8_lossy(&o.stderr);
            let said: Vec<&str> = text
                .lines()
                .filter_map(|l| l.trim().strip_prefix("error: "))
                .collect();
            if said.iter().any(|l| l.contains("target not found")) {
                bail!(
                    "{} (not in this computer's package lists: a system update brings newer ones)",
                    said.join("; ")
                );
            }
            bail!("pacman: {}", said.join("; "));
        }
        Ok(parse_plan(&String::from_utf8_lossy(&o.stdout)))
    }

    fn conf(&self, args: &[&str]) -> Vec<String> {
        Command::new(&self.conf)
            .args(args)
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

    /// Where the planned files come from, and which of them are still to
    /// fetch: not the ones pacman's cache (or an earlier try's folder) has.
    /// (pacman says a size of 0 for a file its cache holds: `%s` is what
    /// is left to download.)
    fn jobs(&self, plan: &[Planned], dir: &Path) -> Vec<Job> {
        let caches: Vec<PathBuf> = self
            .conf(&["CacheDir"])
            .into_iter()
            .map(Into::into)
            .collect();
        let whole =
            |f: &Path, size: u64| f.metadata().is_ok_and(|m| m.is_file() && m.len() == size);
        let mut mirrors: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        plan.iter()
            // a repository on this computer's own disk is pacman's to read
            .filter(|r| r.url.starts_with("https://") || r.url.starts_with("http://"))
            .filter(|r| r.size > 0)
            .filter(|r| {
                let file = r.file();
                !whole(&dir.join(file), r.size)
                    && !caches.iter().any(|c| whole(&c.join(file), r.size))
            })
            .map(|r| {
                let file = r.file();
                let mut urls = vec![r.url.clone()];
                let servers = mirrors
                    .entry(r.repo.as_str())
                    .or_insert_with(|| self.conf(&["--repo", &r.repo, "Server"]));
                urls.extend(
                    servers
                        .iter()
                        .map(|s| format!("{}/{file}", s.trim_end_matches('/')))
                        .filter(|u| *u != r.url && u.starts_with("http"))
                        .take(MIRRORS - 1),
                );
                if OFFICIAL.contains(&r.repo.as_str())
                    && let Some(first) = r.name.chars().next()
                {
                    urls.push(format!("{ARCHIVE}/{first}/{}/{file}", r.name));
                }
                Job {
                    urls,
                    dest: dir.join(file),
                    size: r.size,
                }
            })
            .collect()
    }

    /// Start the helper and read its one JSON answer.
    fn helper(&self, args: &[&OsStr]) -> Result<Value> {
        let mut cmd = match &self.pkexec {
            None => Command::new(&self.helper),
            Some(pkexec) => {
                let mut c = Command::new(pkexec);
                c.arg(&self.helper);
                c
            }
        };
        let o = cmd
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| match &self.pkexec {
                None => format!("starting {}", self.helper.display()),
                Some(_) => "starting pkexec (is polkit installed?)".to_owned(),
            })?;
        if self.pkexec.is_some() {
            match o.status.code() {
                Some(126) => {
                    return Err(
                        Declined("it was not allowed (the password dialog was closed)").into(),
                    );
                }
                Some(127) => {
                    return Err(Declined(
                        "it was not allowed (no administrator's password, or nothing here can ask for one)",
                    )
                    .into());
                }
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&o.stdout);
        let line = text.lines().rev().find(|l| !l.trim().is_empty());
        line.and_then(|l| serde_json::from_str(l).ok())
            .with_context(|| format!("eep-helper gave no answer ({})", o.status))
    }

    /// `eep-helper adopt`: the AppImage this user unpacked into `tree`
    /// (root never unpacks one: it runs the file's own code) becomes the
    /// app's bundle, its card `card`. `replace`: the bundle of that app that
    /// is there is swapped for the new one (an update).
    pub fn adopt(
        &self,
        id: &str,
        name: &str,
        tree: &Path,
        card: &Path,
        replace: bool,
    ) -> Result<Value> {
        let mut args: Vec<&OsStr> = vec![
            OsStr::new("adopt"),
            OsStr::new("--id"),
            OsStr::new(id),
            OsStr::new("--name"),
            OsStr::new(name),
            OsStr::new("--tree"),
            tree.as_os_str(),
            OsStr::new("--card"),
            card.as_os_str(),
        ];
        if replace {
            args.push(OsStr::new("--replace"));
        }
        answer(self.helper(&args)?)
    }

    /// `eep-helper remove`: these apps' bundles go, with their twin packages
    /// and what only they needed. → `removed`, and `kept` with why.
    pub fn remove(&self, ids: &[String]) -> Result<Value> {
        if ids.is_empty() {
            return Ok(json!({ "ok": true, "removed": [], "kept": [] }));
        }
        let mut args: Vec<&OsStr> = vec![OsStr::new("remove"), OsStr::new("--")];
        args.extend(ids.iter().map(OsStr::new));
        answer(self.helper(&args)?)
    }
}

/// The helper's answer, when it said yes. A no after the person gave the
/// password is theirs to look at ([`Refused`]), not something to try again.
fn answer(r: Value) -> Result<Value> {
    if r["ok"] != true {
        let why = r["error"].as_str().unwrap_or("eep's helper said no");
        return Err(Refused(why.to_owned()).into());
    }
    Ok(r)
}

fn parse_plan(text: &str) -> Vec<Planned> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.splitn(5, '|');
            let (repo, name, version, size, url) =
                (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
            Some(Planned {
                repo: repo.to_owned(),
                name: name.to_owned(),
                version: version.to_owned(),
                size: size.parse().ok()?,
                url: url.trim().to_owned(),
            })
        })
        .collect()
}

/// Where eep keeps package files between downloading them and handing
/// them to pacman.
fn downloads(p: &Paths) -> PathBuf {
    p.cache.join("pacman")
}

/// Bring the app `w` onto this computer, into its bundle: plan, download
/// (saying how far it is; `stop` ends it), then the one root step. An app
/// whose package pacman has already (installed before, or by another store)
/// is here, and nobody is asked: `"already": "pacman"`.
pub fn install(
    p: &Paths,
    pm: &Pacman,
    w: &Wanted<'_>,
    act: &mut Activity,
    stop: &dyn Fn() -> bool,
) -> Result<Value> {
    let t0 = Instant::now();
    let ids = [w.id];
    let package = w.package.to_owned();
    act.begin([activity::New {
        id: w.id,
        name: w.name,
        card: w.card,
        what: activity::What::Install,
    }]);
    if let Some(version) = pm
        .installed(std::slice::from_ref(&package))
        .remove(&package)
    {
        return Ok(json!({
            "id": w.id, "source": "arch", "package": package, "version": version,
            "already": "pacman",
        }));
    }
    if !pm.helper.is_file() {
        bail!(
            "an app from the system's repositories needs the eep package ({} is missing)",
            pm.helper.display()
        );
    }
    let waiting = pm.behind();
    if waiting > 0 {
        bail!(
            "this computer has {waiting} system updates waiting: install them first \
             (an app from the system's repositories has to match the system)"
        );
    }
    let plan = pm.plan(std::slice::from_ref(&package))?;
    if !plan.iter().any(|r| r.name == package) {
        bail!("{package} is not a package of its own in this computer's package lists");
    }
    let download: u64 = plan.iter().map(|r| r.size).sum();

    act.state(&ids, activity::State::Downloading);
    let dir = downloads(p);
    let jobs = pm.jobs(&plan, &dir);
    fetch::many(
        &Http::new(),
        &jobs,
        PARALLEL,
        MAX_BYTES,
        &mut |done, total| {
            act.progress(
                &ids,
                Progress {
                    done,
                    total,
                    download: total,
                },
            );
            !stop()
        },
    )?;
    signatures(&jobs);
    if stop() {
        bail!("stopped");
    }

    act.state(&ids, activity::State::Finishing);
    let card = card_for(p, w)?;
    let args: Vec<&OsStr> = vec![
        OsStr::new("install"),
        OsStr::new("--id"),
        OsStr::new(w.id),
        OsStr::new("--name"),
        OsStr::new(w.name),
        OsStr::new("--card"),
        card.as_os_str(),
        OsStr::new("--cache"),
        dir.as_os_str(),
        OsStr::new("--"),
        OsStr::new(w.package),
    ];
    let r = pm.helper(&args);
    let _ = std::fs::remove_file(&card);
    // (the person said no: what was downloaded is kept for the next try)
    let r = r?;
    // pacman's cache has them now (or pacman refused them): either way
    // they are of no more use here
    let _ = std::fs::remove_dir_all(&dir);
    let r = answer(r)?;
    Ok(json!({
        "id": w.id, "source": "arch", "package": package, "version": r["version"],
        "card": r["bundle"], "bundle": true, "deps_installed": r["deps_installed"],
        "download_full": download, "fetched": jobs.len(), "pieces": plan.len(),
        "seconds": t0.elapsed().as_secs_f64(),
    }))
}

/// The card the helper puts into the bundle, as eep has it: the app's kind
/// and the index's icon. The helper writes over what it says itself (the
/// id, the name, the package, its version and entry).
fn card_for(p: &Paths, w: &Wanted<'_>) -> Result<PathBuf> {
    let mut c = Card {
        kind: w.kind,
        source: card::Source::Arch,
        package: Some(w.package.to_owned()),
        entry: w.entry.map(str::to_owned),
        ..Card::new(w.id, w.name)?
    };
    if let Some(icon) = w.icon
        && let Ok(bytes) = std::fs::read(icon)
    {
        c.embed_icon(&icon.to_string_lossy(), &bytes);
    }
    Card::parse(&c.to_toml()).with_context(|| format!("{}: a bad card", w.id))?;
    let file = p
        .stage()
        .join(format!("{}.{}.card.toml", w.id, std::process::id()));
    write_atomic(&file, c.to_toml().as_bytes())?;
    Ok(file)
}

/// Each downloaded package's signature, from where the package came or the
/// next place that has it. Best effort: pacman fetches one that is missing
/// (and a repository that signs nothing has none).
fn signatures(jobs: &[Job]) {
    let http = Http::new();
    let rules = fetch::Rules {
        max: 64 * 1024,
        head: None,
    };
    eep_core::par::par_map(jobs, 8, |job| {
        let mut name = job.dest.clone().into_os_string();
        name.push(".sig");
        let dest = PathBuf::from(name);
        for url in &job.urls {
            if fetch::download(&http, &format!("{url}.sig"), &dest, &rules, &mut |_, _| {
                true
            })
            .is_ok()
            {
                return;
            }
        }
    });
}

/// What the person would not allow, kept for this session: a card whose
/// install was turned down is not asked about again by the watcher (only
/// by the person: `eep add`, `eep install`, a click on the card).
fn declined_file(p: &Paths) -> PathBuf {
    p.runtime.join("declined.json")
}

pub fn declined(p: &Paths) -> BTreeSet<String> {
    std::fs::read(declined_file(p))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn set_declined(p: &Paths, ids: &BTreeSet<String>) {
    let file = declined_file(p);
    if ids.is_empty() {
        let _ = std::fs::remove_file(file);
    } else if let Ok(bytes) = serde_json::to_vec(ids) {
        let _ = write_atomic(&file, &bytes);
    }
}

/// Package files a stopped install left (`eep gc`).
pub fn tidy(p: &Paths) {
    let _ = std::fs::remove_dir_all(downloads(p));
}

#[cfg(test)]
pub(crate) mod tests;
