//! Apps made from archives (`eep add Antigravity.tar.gz`, a file manager's
//! "Make an app", an archive dropped into /Applications).
//!
//! eep unpacks the archive as the person who asked (never as root),
//! reads what is in it (`shape.rs`), checks that the computer has the
//! libraries its program needs, and gives the folder an AppImage's shape:
//! from there it is an AppImage app like any other (`source = "appimage"`,
//! `archive` naming the file it was made from).
//!
//! ```text
//! /Applications/Antigravity.eep/        root's: the app, sealed (most apps)
//!   card.toml                           archive = "Antigravity.tar.gz"
//!   app/AppRun                          eep's: starts app/antigravity
//!   app/antigravity.desktop, .eep-icon.png, antigravity, resources/ …
//!
//! ~/.local/share/eep/appimage/jetbrains-toolbox/<key>/
//!                                       the user's: an app that updates
//!                                       itself (JetBrains Toolbox) — its
//!                                       card is a file in /Applications
//! ```
//!
//! The archive goes to the Trash once its app is made.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eep_core::card::{self, Card, Source};
use eep_core::desktop;
use serde_json::{Value, json};

use crate::activity::{self, Activity, Progress};
use crate::appimage::{self, bundle};
use crate::ops::Ctx;
use crate::paths::write_atomic;
use crate::{cards, pacman, system};

mod asar;
mod elf;
pub mod shape;
mod unpack;

#[cfg(test)]
mod tests;

pub use unpack::is_archive_name;

use shape::{Found, Shape};

/// `eep add <archive> [--program <path>]`: make an app of it. Answers
/// `ok:false` with `choose` (the programs it could be) when the person has
/// to say which one starts it, and with `missing`/`packages` when the
/// computer lacks libraries it needs.
pub fn add(ctx: &Ctx, file: &Path, program: Option<&str>, act: &mut Activity) -> Result<Value> {
    let meta = std::fs::metadata(file).with_context(|| format!("reading {}", file.display()))?;
    if !meta.is_file() {
        bail!("{} is not a file", file.display());
    }
    let file_name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .context("a file without a name")?;
    if !is_archive_name(&file_name) {
        bail!("{file_name} is not an archive eep knows (.tar.gz, .tar.xz, .tar.zst, .zip…)");
    }
    let (guess, _) = appimage::name_and_version(&format!("{}.x", unpack::stem(&file_name)));
    let first = appimage::make_id(&guess).unwrap_or_else(|| "app".into());
    let shown = shape::nice(&guess);
    act.begin([activity::New {
        id: &first,
        name: &shown,
        card: None,
        what: activity::What::Install,
    }]);
    act.state(&[&first], activity::State::Downloading);
    let stage = ctx
        .p
        .stage()
        .join(format!("archive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    let r = std::fs::create_dir_all(stage.join("x"))
        .with_context(|| format!("making {}", stage.display()))
        .and_then(|()| make(ctx, file, &file_name, program, &stage, &first, act));
    let _ = std::fs::remove_dir_all(&stage);
    act.done(&first);
    r
}

fn make(
    ctx: &Ctx,
    file: &Path,
    file_name: &str,
    program: Option<&str>,
    stage: &Path,
    first: &str,
    act: &mut Activity,
) -> Result<Value> {
    let got = unpack::unpack(file, &stage.join("x"), &mut |done, total| {
        act.progress(
            &[first],
            Progress {
                done,
                total,
                download: total,
            },
        );
        true
    })?;
    let app = stage.join("app");
    std::fs::rename(shape::unwrap(&stage.join("x")), &app).context("placing the unpacked app")?;
    let mut s = match shape::recognise(&app, file_name, program)? {
        Found::App(s) => *s,
        Found::Choose { name, programs } => {
            return Ok(json!({
                "ok": false,
                "error": format!("{name} has more than one program: which one starts it?"),
                "name": name, "choose": programs, "archive": file_name,
            }));
        }
    };
    let missing = shape::missing_libraries(&app, &s);
    if !missing.is_empty() {
        return Ok(no_libraries(&s.name, &missing, file_name));
    }
    let id = id_of(ctx, &s, file_name)?;
    if id != first {
        act.done(first);
        act.begin([activity::New {
            id: &id,
            name: &s.name,
            card: None,
            what: activity::What::Install,
        }]);
    }
    act.state(&[&id], activity::State::Finishing);
    let r = (|| -> Result<Made> {
        shape::write(&app, &mut s, &id)?;
        if s.keeps_itself {
            own(ctx, &id, &s, &app, &got, file_name)
        } else {
            sealed(ctx, &id, &s, &app, &got, file_name, stage)
        }
    })();
    act.done(&id);
    let made = r?;
    let trashed = trash(ctx, file);
    Ok(json!({
        "ok": true, "id": id, "name": s.name, "version": s.version,
        "card": made.card, "bundle": made.bundle, "moved": true,
        "archive": file_name, "trashed": trashed, "how": s.how.as_str(),
    }))
}

/// What became of the app.
struct Made {
    /// Its folder in /Applications, or its card file there.
    card: PathBuf,
    bundle: bool,
}

/// The app's id: from its launcher entry's name (`jetbrains-toolbox`), else
/// its name. An app of another kind with that id is another app: this one
/// gets `-app`.
fn id_of(ctx: &Ctx, s: &Shape, file_name: &str) -> Result<String> {
    let (guess, _) = appimage::name_and_version(&format!("{}.x", unpack::stem(file_name)));
    let mut id = s
        .entry
        .as_deref()
        .map(|d| d.trim_end_matches(".desktop"))
        .and_then(appimage::make_id)
        .or_else(|| appimage::make_id(&s.name))
        .or_else(|| appimage::make_id(&guess))
        .context("this app has no usable name")?;
    if cards::find(&ctx.p, &id).is_some_and(|f| !f.card.is_appimage()) {
        id = format!("{}-app", id.chars().take(59).collect::<String>());
    }
    Ok(id)
}

fn card_for(id: &str, s: &Shape, got: &crate::fetch::Fetched, file_name: &str) -> Result<Card> {
    Ok(Card {
        source: Source::Appimage,
        sha256: Some(got.sha256.clone()),
        size: Some(got.size),
        version: s.version.clone(),
        desktop: s.entry.clone(),
        icon: s.icon.clone(),
        archive: Some(file_name.to_owned()),
        ..Card::new(id, &s.name)?
    })
}

/// Most apps: sealed into their folder in /Applications by eep's helper,
/// as an unpacked AppImage is (a password dialog on the way).
fn sealed(
    ctx: &Ctx,
    id: &str,
    s: &Shape,
    app: &Path,
    got: &crate::fetch::Fetched,
    file_name: &str,
    stage: &Path,
) -> Result<Made> {
    let p = &ctx.p;
    if !ctx.pm.helper.is_file() {
        bail!(
            "an app that lives in {} needs the eep package ({} is missing)",
            p.apps.display(),
            ctx.pm.helper.display()
        );
    }
    let have = cards::find(p, id);
    if let Some(f) = have.as_ref().filter(|f| f.bundle && !f.card.is_appimage()) {
        bail!(
            "{} is installed from another source already: remove it first",
            f.card.name
        );
    }
    let replace = have.as_ref().is_some_and(|f| f.bundle);
    let mut card = card_for(id, s, got, file_name)?;
    let icon = s.icon.as_ref().map(|i| app.join(i)).filter(|i| i.is_file());
    appimage::embed_icon(&mut card, icon.as_deref());
    Card::parse(&card.to_toml()).with_context(|| format!("{id}: a bad card"))?;
    let card_file = stage.join("card.toml");
    write_atomic(&card_file, card.to_toml().as_bytes())?;
    let r = ctx.pm.adopt(id, &s.name, app, &card_file, replace)?;
    let folder = r["bundle"]
        .as_str()
        .map(PathBuf::from)
        .filter(|b| b.is_dir())
        .or_else(|| cards::find(p, id).filter(|f| f.bundle).map(|f| f.file))
        .context("eep's helper said yes, and no folder is there")?;
    bundle::leave_old(ctx, id);
    Ok(Made {
        card: folder,
        bundle: true,
    })
}

/// An app that updates itself where it is (JetBrains Toolbox): unpacked
/// for this user, in a folder it can write; its card is a file in
/// /Applications. No password: nothing of it is root's.
fn own(
    ctx: &Ctx,
    id: &str,
    s: &Shape,
    app: &Path,
    got: &crate::fetch::Fetched,
    file_name: &str,
) -> Result<Made> {
    let p = &ctx.p;
    if let Some(entry) = &s.entry
        && let Some(other) = foreign_entry(ctx, entry)
    {
        bail!(
            "{} is on this computer already ({}): eep leaves it as it is",
            s.name,
            other.display()
        );
    }
    let mut card = card_for(id, s, got, file_name)?;
    card.out = card::appimage_out(id, &got.sha256);
    let dest = p.data.join(&card.out);
    if !dest.is_dir() {
        let parent = dest.parent().context("no folder for the app")?;
        std::fs::create_dir_all(parent)?;
        move_tree(app, &dest)?;
    }
    Card::parse(&card.to_toml()).with_context(|| format!("{id}: a bad card"))?;
    // the card it has (an older version's), else a new one
    let file = match cards::find(p, id).filter(|f| !f.bundle && f.card.is_appimage()) {
        Some(f) => f.file,
        None => cards::free_name(p, &card)?,
    };
    let found = cards::Found {
        file: file.clone(),
        card,
        bundle: false,
    };
    appimage::restore(ctx, &found)?;
    Ok(Made {
        card: file,
        bundle: false,
    })
}

/// A launcher entry of that name that is not eep's: the app is on this
/// computer another way (pacman's `jetbrains-toolbox`, a Toolbox that was
/// unpacked by hand).
fn foreign_entry(ctx: &Ctx, entry: &str) -> Option<PathBuf> {
    let ours = ctx.p.data.join(card::APPIMAGE_DIR);
    system::Dirs::from_env(&ctx.p)
        .apps_dirs()
        .into_iter()
        .map(|d| d.join(entry))
        .find(|f| {
            let Ok(text) = std::fs::read_to_string(f) else {
                return false;
            };
            if desktop::get(&text, "Desktop Entry", "X-Eep-Id").is_some()
                || desktop::get(&text, "Desktop Entry", "X-Eep-Hides").is_some()
            {
                return false;
            }
            !desktop::get(&text, "Desktop Entry", "Exec")
                .and_then(|e| desktop::split_exec(&e))
                .is_some_and(|e| Path::new(&e.program).starts_with(&ours))
        })
}

/// Rename, or copy (keeping links and modes) and remove when the stage and
/// eep's data folder are on different file systems.
fn move_tree(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let ok = std::process::Command::new("cp")
        .arg("-a")
        .arg("--")
        .arg(from)
        .arg(to)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::fs::remove_dir_all(to);
        bail!("could not place the app in {}", to.display());
    }
    let _ = std::fs::remove_dir_all(from);
    Ok(())
}

/// Missing libraries, said plainly, with the packages that bring them.
fn no_libraries(name: &str, missing: &[String], file_name: &str) -> Value {
    let found: Vec<(String, Option<String>)> = missing
        .iter()
        .map(|l| (l.clone(), elf::package_for(l)))
        .collect();
    let mut packages: Vec<String> = found.iter().filter_map(|(_, p)| p.clone()).collect();
    packages.sort();
    packages.dedup();
    let mut error = format!(
        "{name} needs libraries this computer doesn't have ({}).",
        missing.join(", ")
    );
    if !packages.is_empty() {
        error.push_str(&format!(
            " Install {} first (Komble, or: sudo pacman -S {}), then make the app again.",
            packages.join(", "),
            packages.join(" ")
        ));
    } else {
        error.push_str(" No package of Arch's says it has them.");
    }
    json!({
        "ok": false, "error": error, "name": name,
        "missing": missing, "packages": packages, "archive": file_name,
    })
}

/// The archive became an app: it goes to the Trash (it can come back from
/// there). One dropped into /Applications goes in any case.
fn trash(ctx: &Ctx, file: &Path) -> bool {
    let trashed = std::process::Command::new("gio")
        .arg("trash")
        .arg("--")
        .arg(file)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !trashed && cards::in_apps(&ctx.p, file) {
        let _ = std::fs::remove_file(file);
    }
    trashed
}

/// What became of the archives a person dropped into the apps folder.
#[derive(Debug, Default)]
pub struct Dropped {
    pub made: Vec<Value>,
    pub failed: Vec<Value>,
    pub held: Vec<Value>,
}

/// Archives a person dropped into the apps folder (this user's own): each
/// becomes an app. One that fails stays and is not tried again until it
/// changes; one with several programs waits for "Make an app" in Files,
/// where the person can say which.
pub fn dropped(ctx: &Ctx, act: &mut Activity) -> Dropped {
    let p = &ctx.p;
    let mut out = Dropped::default();
    let Ok(rd) = std::fs::read_dir(&p.apps) else {
        return out;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|f| {
            f.file_name()
                .is_some_and(|n| is_archive_name(&n.to_string_lossy()))
                && f.symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.uid() == p.me)
        })
        .collect();
    files.sort();
    for file in files {
        if appimage::refused(p, &file) || !appimage::settled(&file) {
            continue;
        }
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
        match add(ctx, &file, None, act) {
            Ok(v) if v["ok"] == true => out
                .made
                .push(json!({ "id": v["id"], "name": v["name"], "card": v["card"] })),
            Ok(v) => {
                appimage::remember_refused(p, &file);
                let mut error = v["error"].as_str().unwrap_or("it is not an app").to_owned();
                if v.get("choose").is_some() {
                    error.push_str(" Open it with Make an app in Files to say which.");
                }
                out.failed
                    .push(json!({ "file": file, "name": name, "error": error }));
            }
            Err(e) => {
                appimage::remember_refused(p, &file);
                let said = json!({ "file": file, "name": name, "error": format!("{e:#}") });
                if pacman::needs_the_person(&e) {
                    out.held.push(said);
                } else {
                    out.failed.push(said);
                }
            }
        }
    }
    out
}
