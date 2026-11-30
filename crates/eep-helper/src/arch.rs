//! Apps of the system's repositories, as bundles. pacman installs what the
//! app needs into the system, as always, and fetches and checks the app's
//! own package file; that file is unpacked into `/Applications/<Name>.eep`
//! and its twin links it into `/usr`.
//!
//! ```text
//! install   plan (pacman -Sp) → every repository allowed → copy the
//!           caller's downloads into pacman's cache → pacman -Sw <app>
//!           (fetched, checked) → pacman -S --asdeps <what it needs> →
//!           unpack → card → /Applications/<Name>.eep → the twin
//! refresh   after a system upgrade: every arch bundle whose package moved
//!           on is built again beside it and swapped in; a twin whose
//!           bundle is gone is uninstalled
//! ```

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use toml::Table;

use crate::bundle::{self, Bundle};
use crate::pacman::{self, Row, Twin, behind, installed, plan, seed};
use crate::twin::{self, Links};
use crate::{
    Opts, Sys, Undo, allowed_repos, bsdtar, display_name, folder_name, lock, twin_name,
    valid_package,
};

/// What pacman puts in a package beside the package's own files.
const META: [&str; 5] = [".PKGINFO", ".BUILDINFO", ".MTREE", ".INSTALL", ".CHANGELOG"];
/// What a card from the client adds to an arch bundle's card: how the app
/// looks.
const KEEPS: [&str; 3] = ["kind", "icon_type", "icon_data"];
/// How long `refresh` waits for the upgrade that started it to let go of
/// pacman.
const WAIT_FOR_PACMAN: Duration = Duration::from_secs(600);

pub(crate) fn install(sys: &Sys, caller: u32, args: &[String]) -> Result<Value> {
    let o = Opts::parse(args, &["--id", "--name", "--card", "--cache"])?;
    let id = o.id()?;
    let name = o.name(&id)?;
    let package = match o.names.as_deref() {
        Some([p]) if valid_package(p) => p.clone(),
        Some([p]) => bail!("{p:?} is not a package name"),
        _ => bail!("one package, after --"),
    };
    let cache = o.path("--cache")?;
    let given = match o.path("--card")? {
        Some(f) => bundle::users_card(&f, caller)?,
        None => Table::new(),
    };
    let allowed = allowed_repos(sys)?;
    let _lock = lock(sys)?;

    let apps = bundle::apps_dir(sys)?;
    let dest = apps.join(folder_name(&name, &id));
    bundle::free(&dest, caller)?;
    if let Some(b) = bundle::bundles(sys).iter().find(|b| b.id == id) {
        bail!("{id} is in {} already", b.path.display());
    }
    let one = std::slice::from_ref(&package);
    if !installed(sys, one).is_empty() {
        bail!("{package} is installed by pacman already: it is this computer's own app");
    }
    match pacman::twin(sys, &id)? {
        Twin::No => {}
        Twin::Ours => bail!("{id} is installed already ({})", twin_name(&id)),
        Twin::Other => bail!(
            "{} is a package that is not eep's: no app can be installed as {id}",
            twin_name(&id)
        ),
    }
    let waiting = behind(sys);
    if waiting > 0 {
        bail!(
            "this computer has {waiting} system updates waiting: install them first \
             (an app from the system's repositories has to match the system)"
        );
    }
    let rows = plan(sys, one)?;
    let row = allowed_plan(&rows, &package, &allowed)?;
    let info = pacman::info(sys, &package, Some(&row.repo))?;
    let deps = new_deps(sys, &rows, &package);

    let mut undo = Undo::default();
    if let (Some(from), Some(to)) = (&cache, pacman::cache_dirs(sys).first()) {
        undo.seeded = seed(from, to, &rows, caller)
            .into_iter()
            .map(|f| to.join(f))
            .collect();
    }
    let done = (|| -> Result<()> {
        // the app's own file first: when pacman refuses it, nothing was
        // installed for it
        let file = pacman::fetch(sys, &row, &info.version)?;
        undo.deps.clone_from(&deps);
        install_deps(sys, &deps)?;
        let tmp = bundle::new_folder(apps)?;
        undo.tmp = Some(tmp.clone());
        unpack(sys, &file, &tmp)?;
        let entry = entry_of(&tmp, given.get("entry").and_then(toml::Value::as_str));
        let card = arch_card(
            &given,
            &id,
            &name,
            &package,
            &info.version,
            entry.as_deref(),
        )?;
        bundle::write_card(&tmp, &card)?;
        bundle::seal(&tmp)?;
        let aside = bundle::place(apps, &tmp, &dest, caller)?;
        undo.tmp = None;
        undo.placed = Some((dest.clone(), aside));
        undo.twin = Some(id.clone());
        twin::install(
            sys,
            &twin::Twin {
                id: &id,
                name: &name,
                version: &info.version,
                bundle: &dest,
                depends: &info.depends,
                links: Links::Tree,
            },
        )
    })();
    if let Err(e) = done {
        undo.run(sys);
        return Err(e);
    }
    undo.done();
    Ok(json!({
        "ok": true, "id": id, "bundle": dest, "package": package,
        "version": info.version, "deps_installed": deps,
    }))
}

/// The app's own row of a plan, when the plan may be installed: the app
/// is a package of its own (a group or a "provided by" name would let
/// pacman choose), and it and everything that would come with it are of
/// the repositories that are allowed.
fn allowed_plan(rows: &[Row], package: &str, allowed: &BTreeSet<String>) -> Result<Row> {
    let row = rows.iter().find(|r| r.name == package).with_context(|| {
        format!("{package} is not a package of its own in this computer's package lists")
    })?;
    if let Some(r) = rows.iter().find(|r| !allowed.contains(&r.repo)) {
        bail!(
            "{} comes from the repository {:?}, which eep may not install from \
             (pacman_repos in /etc/eep/config.toml)",
            r.name,
            r.repo
        );
    }
    Ok(row.clone())
}

/// What the plan installs for the app, and only what is not here at all:
/// a package that is here stays as its owner had it.
fn new_deps(sys: &Sys, rows: &[Row], package: &str) -> Vec<String> {
    let names: Vec<String> = rows
        .iter()
        .filter(|r| r.name != package)
        .map(|r| r.name.clone())
        .collect();
    let here = installed(sys, &names);
    names.into_iter().filter(|n| !here.contains(n)).collect()
}

/// pacman installs what the app needs, as dependencies: they go with the
/// app's twin when nothing else needs them.
fn install_deps(sys: &Sys, deps: &[String]) -> Result<()> {
    if deps.is_empty() {
        return Ok(());
    }
    pacman::step(
        sys,
        &[
            "-S",
            "--needed",
            "--asdeps",
            "--noconfirm",
            "--noprogressbar",
        ],
        deps,
    )
    .map_err(|why| anyhow::anyhow!("pacman could not install what the app needs: {why}"))
}

/// Unpack the package file pacman checked into the new bundle `into`. As
/// root, bsdtar keeps the files' owners and permissions as the package has
/// them, and never writes outside `into` (no `..`, no absolute path, no
/// path through a link). pacman's own files of the package are left out.
fn unpack(sys: &Sys, file: &Path, into: &Path) -> Result<()> {
    let o = bsdtar(sys)
        .arg("-xpf")
        .arg(file)
        .arg("-C")
        .arg(into)
        .stdout(Stdio::null())
        .output()
        .context("running bsdtar")?;
    if !o.status.success() {
        bail!(
            "unpacking {}: {}",
            file.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        );
    }
    // after, not with --exclude: a pattern would match the same names deeper
    // down too, in the app's own files
    for meta in META {
        match std::fs::remove_file(into.join(meta)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("unpacking {}", file.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The launcher entry an arch bundle's card names: the one the client
/// asked for when the package has it, else the package's first. (None for
/// a package without one.)
fn entry_of(bundle: &Path, wanted: Option<&str>) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(bundle.join("usr/share/applications"))
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.len() > ".desktop".len() && n.ends_with(".desktop") && !n.starts_with('.'))
        .filter(|n| !n.chars().any(char::is_control))
        .collect();
    names.sort();
    match wanted {
        Some(w) if names.iter().any(|n| n == w) => Some(w.to_owned()),
        _ => names.into_iter().next(),
    }
}

fn arch_card(
    given: &Table,
    id: &str,
    name: &str,
    package: &str,
    version: &str,
    entry: Option<&str>,
) -> Result<Table> {
    let mut fields = vec![
        ("source", "arch"),
        ("package", package),
        ("version", version),
    ];
    if let Some(entry) = entry {
        fields.push(("entry", entry));
    }
    bundle::card(given, &KEEPS, id, name, &fields)
}

// ── refresh ──────────────────────────────────────────────────────────────

pub(crate) fn refresh(sys: &Sys) -> Result<Value> {
    let _lock = lock(sys)?;
    // no /Applications (not mounted yet, say) is not "every app is gone":
    // nothing is tidied away on it
    let apps = bundle::apps_there(sys)?;
    wait_for_pacman(sys);
    let allowed = allowed_repos(sys)?;
    let (mut refreshed, mut failed, mut tidied) = (Vec::new(), Vec::new(), Vec::new());
    // one bundle failing never stops the others
    for b in bundle::bundles(sys) {
        if b.field("source") != Some("arch") {
            continue;
        }
        match refresh_one(sys, apps, &allowed, &b) {
            Ok(true) => refreshed.push(b.id),
            Ok(false) => {}
            Err(e) => failed.push(json!({ "id": b.id, "why": format!("{e:#}") })),
        }
    }
    // a twin whose bundle is gone links to nothing that counts — to a name
    // anybody may take: it goes, and what came with it
    let here: BTreeSet<String> = bundle::bundles(sys).into_iter().map(|b| b.id).collect();
    for id in pacman::twins(sys) {
        if here.contains(&id) {
            continue;
        }
        match pacman::step(
            sys,
            &["-Rns", "--noconfirm", "--noprogressbar"],
            &[twin_name(&id)],
        ) {
            Ok(()) => tidied.push(id),
            Err(why) => failed.push(json!({ "id": id, "why": why })),
        }
    }
    Ok(json!({ "ok": true, "refreshed": refreshed, "failed": failed, "tidied": tidied }))
}

/// pacman's hook starts this while the upgrade that called it still holds
/// pacman's lock: it waits for it to go (and then tries anyway).
fn wait_for_pacman(sys: &Sys) {
    let lock = pacman::db_lock(sys);
    let t0 = std::time::Instant::now();
    while lock.symlink_metadata().is_ok() && t0.elapsed() < WAIT_FOR_PACMAN {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Build the bundle `b` again when its package moved on. → whether it did.
fn refresh_one(sys: &Sys, apps: &Path, allowed: &BTreeSet<String>, b: &Bundle) -> Result<bool> {
    let package = b
        .field("package")
        .filter(|p| valid_package(p))
        .context("its card names no package")?
        .to_owned();
    let now = pacman::info(sys, &package, None)?;
    if b.field("version") == Some(now.version.as_str()) {
        return Ok(false);
    }
    let waiting = behind(sys);
    if waiting > 0 {
        bail!("this computer has {waiting} system updates waiting");
    }
    let rows = plan(sys, std::slice::from_ref(&package))?;
    let row = allowed_plan(&rows, &package, allowed)?;
    let info = pacman::info(sys, &package, Some(&row.repo))?;
    let deps = new_deps(sys, &rows, &package);
    let name = b
        .field("name")
        .map_or_else(|| b.id.clone(), |n| display_name(n, &b.id));

    let mut undo = Undo::default();
    let done = (|| -> Result<()> {
        let file = pacman::fetch(sys, &row, &info.version)?;
        undo.deps.clone_from(&deps);
        install_deps(sys, &deps)?;
        let tmp = bundle::new_folder(apps)?;
        undo.tmp = Some(tmp.clone());
        unpack(sys, &file, &tmp)?;
        let entry = entry_of(&tmp, b.field("entry"));
        // the card it had (root's own) is the base: its icon stays
        let card = arch_card(
            &b.card,
            &b.id,
            &name,
            &package,
            &info.version,
            entry.as_deref(),
        )?;
        bundle::write_card(&tmp, &card)?;
        bundle::seal(&tmp)?;
        // the same folder: the links in /usr keep pointing at it
        let old = bundle::swap(apps, &tmp, &b.path)?;
        undo.tmp = None;
        undo.swapped = Some((b.path.clone(), old));
        twin::install(
            sys,
            &twin::Twin {
                id: &b.id,
                name: &name,
                version: &info.version,
                bundle: &b.path,
                depends: &info.depends,
                links: Links::Tree,
            },
        )
    })();
    if let Err(e) = done {
        undo.run(sys);
        return Err(e);
    }
    undo.done();
    Ok(true)
}
