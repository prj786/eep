//! An AppImage that lives in `/Applications`: a folder of its own there,
//! root's — a bundle (`Zen Browser.eep/`: its card, the app unpacked under
//! `app/`, the launcher entry eep's helper wrote for it).
//!
//! eep downloads the file and unpacks it AS THIS USER, in a folder of its
//! own (`~/.cache/eep/stage/<pid>`): an AppImage that unpacks itself runs
//! its own code, and root never runs a file somebody brought. Only the
//! unpacked tree goes to the helper (`eep-helper adopt`), which copies it
//! into the bundle, every file root's.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eep_core::appimage::{About, about};
use eep_core::card::{Card, Source};
use eep_core::index::App;
use serde_json::{Value, json};

use super::{
    Latest, MAX_BYTES, download, embed_icon, installed, is_appimage_name, make_id,
    name_and_version, refused, remember_refused, settled, unpack,
};
use crate::activity::{self, Activity};
use crate::ops::{Ctx, asks};
use crate::paths::write_atomic;
use crate::{cards, fetch, integrate, pacman};

/// Where an AppImage comes from.
#[derive(Debug, Clone, Copy)]
pub enum Get<'a> {
    /// Downloaded (https), and checked against its sha256 when that is known.
    Url {
        url: &'a str,
        sha256: Option<&'a str>,
    },
    /// A file on this computer: one a person dropped into the apps folder,
    /// or handed to `eep add`.
    File(&'a Path),
}

/// An AppImage to put into its bundle, and what is known of it before it
/// is unpacked.
#[derive(Debug, Clone, Copy)]
pub struct Want<'a> {
    pub get: Get<'a>,
    /// The app's id and name, when the index or a card says them; a file
    /// says its own (from the launcher entry inside).
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub version: Option<&'a str>,
    /// Where newer versions come from (a GitHub repository).
    pub repo: Option<&'a str>,
    /// The index's icon, for an app with none of its own inside.
    pub icon: Option<&'a Path>,
    /// The card that asked for it, for the activity file.
    pub card: Option<&'a Path>,
}

impl<'a> Want<'a> {
    /// A file, nothing else known.
    pub fn file(file: &'a Path) -> Self {
        Self {
            get: Get::File(file),
            id: None,
            name: None,
            version: None,
            repo: None,
            icon: None,
            card: None,
        }
    }
}

/// An AppImage in its bundle.
#[derive(Debug)]
pub struct Adopted {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The bundle's folder.
    pub bundle: PathBuf,
    /// The file's bytes.
    pub size: u64,
}

/// The folder of a bundle's app: what `eep run` starts.
pub fn tree(f: &cards::Found) -> PathBuf {
    f.file.join("app")
}

/// Put an AppImage into its bundle: get the file, unpack it here as this
/// user, write its card, and hand both to eep's helper — with `--replace`
/// when the app has a bundle already (an update: the helper swaps them once
/// the new one is in). `stop` ends a download. Nothing is left in the stage.
pub fn adopt(
    ctx: &Ctx,
    want: &Want<'_>,
    act: &mut Activity,
    stop: &dyn Fn() -> bool,
) -> Result<Adopted> {
    // (before anything is downloaded: nothing could take it in)
    if !ctx.pm.helper.is_file() {
        bail!(
            "an app that lives in {} needs the eep package ({} is missing)",
            ctx.p.apps.display(),
            ctx.pm.helper.display()
        );
    }
    let stage = ctx.p.stage().join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).with_context(|| format!("making {}", stage.display()))?;
    let r = adopt_in(ctx, want, &stage, act, stop);
    let _ = std::fs::remove_dir_all(&stage);
    r
}

fn adopt_in(
    ctx: &Ctx,
    want: &Want<'_>,
    stage: &Path,
    act: &mut Activity,
    stop: &dyn Fn() -> bool,
) -> Result<Adopted> {
    let p = &ctx.p;
    let what = |id: &str| {
        if cards::find(p, id).is_some_and(|f| installed(p, &f)) {
            activity::What::Update
        } else {
            activity::What::Install
        }
    };
    let (file, got, url) = match want.get {
        Get::Url { url, sha256 } => {
            let id = want
                .id
                .context("an AppImage to download needs its app's id")?;
            let name = want.name.unwrap_or(id);
            act.begin([activity::New {
                id,
                name,
                card: want.card,
                what: what(id),
            }]);
            act.state(&[id], activity::State::Downloading);
            let file = stage.join("download.AppImage");
            let got = download(url, &file, &mut |progress| {
                act.progress(&[id], progress);
                !stop()
            })?;
            if sha256.is_some_and(|want| want != got.sha256) {
                bail!(
                    "{name}: the download is not the file its card names (it was changed where it comes from)"
                );
            }
            (file, got, Some(url))
        }
        Get::File(f) => {
            let size = std::fs::metadata(f)
                .with_context(|| format!("reading {}", f.display()))?
                .len();
            if size > MAX_BYTES {
                bail!("{} is larger than eep installs", f.display());
            }
            let staged = stage.join(f.file_name().context("a file without a name")?);
            std::fs::copy(f, &staged).with_context(|| format!("reading {}", f.display()))?;
            // the copy is what is unpacked: its hash is the card's
            let got = fetch::hash_file(&staged)?;
            (staged, got, None)
        }
    };
    let file_name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let app = stage.join("app");
    unpack(&file, &app)?;
    if stop() {
        bail!("stopped");
    }
    let a = about(&app);
    let (guess_name, guess_version) = name_and_version(&file_name);
    let name = want
        .name
        .map(str::to_owned)
        .or_else(|| a.name.clone())
        .unwrap_or_else(|| guess_name.clone());
    let id = match want.id {
        Some(id) => id.to_owned(),
        None => {
            let id = id_of(ctx, &a, &name, &guess_name)?;
            act.begin([activity::New {
                id: &id,
                name: &name,
                card: want.card,
                what: what(&id),
            }]);
            id
        }
    };
    act.state(&[id.as_str()], activity::State::Finishing);
    let have = cards::find(p, &id);
    if let Some(f) = have.as_ref().filter(|f| f.bundle && !f.card.is_appimage()) {
        bail!(
            "{} is installed from another source already: remove it first",
            f.card.name
        );
    }
    let replace = have.as_ref().is_some_and(|f| f.bundle);
    let version = want
        .version
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| a.version.clone().filter(|v| !v.is_empty()))
        .unwrap_or(guess_version);
    let mut card = Card {
        source: Source::Appimage,
        url: url.map(str::to_owned),
        sha256: Some(got.sha256.clone()),
        size: Some(got.size),
        // a newer file of an app eep can update keeps where its updates come from
        repo: want.repo.map(str::to_owned).or_else(|| {
            have.as_ref()
                .filter(|f| f.card.is_appimage())
                .and_then(|f| f.card.repo.clone())
        }),
        version,
        desktop: a.desktop.clone(),
        icon: a.icon.clone(),
        ..Card::new(&id, &name)?
    };
    let icon = card
        .icon
        .as_ref()
        .map(|i| app.join(i))
        .filter(|i| i.is_file())
        .or_else(|| want.icon.map(Path::to_path_buf));
    embed_icon(&mut card, icon.as_deref());
    Card::parse(&card.to_toml()).with_context(|| format!("{id}: a bad card"))?;
    let card_file = stage.join("card.toml");
    write_atomic(&card_file, card.to_toml().as_bytes())?;

    let r = ctx.pm.adopt(&id, &name, &app, &card_file, replace)?;
    let bundle = r["bundle"]
        .as_str()
        .map(PathBuf::from)
        .filter(|b| b.is_dir())
        .or_else(|| cards::find(p, &id).filter(|f| f.bundle).map(|f| f.file))
        .context("eep's helper said yes, and no bundle is there")?;
    leave_old(ctx, &id);
    Ok(Adopted {
        id,
        name,
        version: card.version,
        bundle,
        size: got.size,
    })
}

/// The id of an app that came as a file: from its launcher entry inside
/// (`org.gimp.GIMP.desktop` → `gimp`), else its name. An app of another
/// kind with that id (Firefox from eep's own list, say) is another app:
/// this one gets `-appimage`.
fn id_of(ctx: &Ctx, a: &About, name: &str, guess_name: &str) -> Result<String> {
    let from_entry = a
        .desktop
        .as_deref()
        .map(|d| d.trim_end_matches(".desktop"))
        .and_then(make_id);
    let mut id = from_entry
        .or_else(|| make_id(name))
        .or_else(|| make_id(guess_name))
        .context("this AppImage has no usable name")?;
    if cards::find(&ctx.p, &id).is_some_and(|f| !f.card.is_appimage()) {
        id = format!("{}-appimage", id.chars().take(55).collect::<String>());
    }
    Ok(id)
}

/// The app lives in `/Applications` now: what this user had of it before
/// goes — a card that asked for it, an app eep 0.4 unpacked for this user
/// (its tree is freed by `eep gc`), and that one's launcher entry, which
/// would come first in line.
pub(crate) fn leave_old(ctx: &Ctx, id: &str) {
    let old: Vec<cards::Found> = cards::all(&ctx.p)
        .0
        .into_iter()
        .filter(|f| !f.bundle && f.card.is_appimage() && f.card.id == id)
        .collect();
    for f in &old {
        cards::remove_request(&f.file);
    }
    if !old.is_empty() || integrate::launcher_owners(&ctx.p).contains_key(id) {
        let _ = integrate::forget(&ctx.p, id);
    }
}

/// `eep install <id>` (a store's Install) for an AppImage the index lists:
/// into its bundle — or, for an app that is here, to the index's file when
/// that is another one. An app eep 0.4 unpacked for this user moves into
/// its bundle on the way.
pub fn install_listed(
    ctx: &Ctx,
    id: &str,
    app: &App,
    icon: Option<&Path>,
    act: &mut Activity,
) -> Result<Value> {
    let p = &ctx.p;
    let latest = Latest::listed(id, app)
        .with_context(|| format!("{id} has no file to download right now"))?;
    let mine: Vec<cards::Found> = cards::all(p)
        .0
        .into_iter()
        .filter(|f| f.card.id == id && !asks(p, f))
        .collect();
    let have = mine.iter().find(|f| f.bundle).or(mine.first());
    if let Some(f) = have {
        if !f.card.is_appimage() {
            bail!(
                "{} is installed from another source already: remove it first",
                f.card.name
            );
        }
        if !latest.is_newer_than(&f.card) {
            return Ok(json!({
                "id": id, "source": "appimage", "version": f.card.version, "card": f.file,
                "bundle": f.bundle, "already": "eep",
            }));
        }
    }
    let want = Want {
        get: Get::Url {
            url: &latest.url,
            sha256: latest.sha256.as_deref(),
        },
        id: Some(id),
        name: Some(&app.name),
        version: Some(&latest.version),
        repo: app.repo.as_deref(),
        icon,
        card: None,
    };
    let done = adopt(ctx, &want, act, &|| false);
    act.done(id);
    let a = done?;
    Ok(json!({
        "id": id, "source": "appimage", "version": a.version,
        "from": have.map(|f| &f.card.version), "card": a.bundle, "bundle": true,
        "download_full": a.size,
    }))
}

/// `eep update` of an AppImage: its newer file, into the app's bundle (the
/// one that is there is swapped once the new one is in; a download that
/// fails leaves it as it was). An app eep 0.4 unpacked for this user moves
/// into its bundle on the way.
pub fn update(ctx: &Ctx, f: &cards::Found, l: &Latest, act: &mut Activity) -> Result<Value> {
    let want = Want {
        get: Get::Url {
            url: &l.url,
            sha256: l.sha256.as_deref(),
        },
        id: Some(&f.card.id),
        name: Some(&f.card.name),
        version: Some(&l.version),
        repo: f.card.repo.as_deref(),
        icon: None,
        card: Some(&f.file),
    };
    let done = adopt(ctx, &want, act, &|| false);
    act.done(&f.card.id);
    let a = done?;
    Ok(json!({
        "id": a.id, "version": a.version, "from": f.card.version, "source": "appimage",
        "card": a.bundle, "bundle": true, "download_full": a.size,
    }))
}

/// `eep add <file.AppImage>`, and a file dropped into the apps folder: the
/// app goes into its bundle, and the file goes (it became the app).
pub fn adopt_file(ctx: &Ctx, file: &Path, act: &mut Activity) -> Result<Adopted> {
    let a = adopt(ctx, &Want::file(file), act, &|| false)?;
    act.done(&a.id);
    let _ = std::fs::remove_file(file);
    Ok(a)
}

/// What became of the AppImage files a person dropped into the apps folder.
#[derive(Debug, Default)]
pub struct Dropped {
    pub made: Vec<Value>,
    pub failed: Vec<Value>,
    /// Waiting for the person: the password was not given, or the helper
    /// said no after it was.
    pub held: Vec<Value>,
}

/// The AppImage files a person dropped into the apps folder: each becomes
/// an app in its own bundle, and the file goes. Only this user's own files:
/// the folder is everybody's, and another user's eep takes theirs. One that
/// fails stays where it is and is reported; it is not tried again until it
/// changes — nor is one the person said no to (`eep add <file>` asks again).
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
                .is_some_and(|n| is_appimage_name(&n.to_string_lossy()))
                && f.symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.uid() == p.me)
        })
        .collect();
    files.sort();
    for file in files {
        // still being copied in: the pass its last write wakes takes it
        if refused(p, &file) || !settled(&file) {
            continue;
        }
        match adopt_file(ctx, &file, act) {
            Ok(a) => out
                .made
                .push(json!({ "id": a.id, "name": a.name, "card": a.bundle })),
            Err(e) => {
                remember_refused(p, &file);
                let said = json!({
                    "file": file,
                    "name": file.file_name().map(|n| n.to_string_lossy().into_owned()),
                    "error": format!("{e:#}"),
                });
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
