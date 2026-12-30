//! Every app gets a card, not only eep's own: apps that were on the
//! computer already — pacman packages, Komble's AppImages, Steam games,
//! the user's own launcher entries, ewe's apps — are *found* and get a
//! `source = "system"` card, so the apps folder is the whole app list. (An
//! app in its bundle there has its card already: the launcher entry it
//! names is claimed, and never found.)
//!
//! A found app is its launcher entry (`gimp.desktop`). Nothing is
//! downloaded and nothing is uninstalled:
//!
//! | The card…                         | eep…                                                     |
//! |-----------------------------------|----------------------------------------------------------|
//! | appears (a new app was installed) | — (it wrote the card)                                    |
//! | leaves (Trash, delete)            | hides the app: a copy of its entry with `NoDisplay=true` |
//! | comes back (restored)             | shows it again (the copy goes, the user's file returns)  |
//! | — the app was uninstalled         | deletes the card                                         |
//!
//! Hiding keeps the app's file types working (a `NoDisplay` entry still
//! opens files; `Hidden=true` would make it vanish for GIO too). The copy
//! is marked `X-Eep-Hides=<id>`, and eep only ever deletes or replaces a
//! launcher entry that carries its own mark. A user-level entry (in
//! `~/.local/share/applications`) is first copied byte for byte to
//! `~/.local/share/eep/hidden/` and put back from there. `found.json`
//! remembers which entries eep found, so a hidden app is not found again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eep_core::card::{self, Card, SYSTEM_PREFIX, Source};
use eep_core::desktop;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cards;
use crate::paths::{Paths, write_atomic};

mod icons;
mod toolbox;

use icons::IconFinder;
pub(crate) use icons::shrink;

/// eep's mark on the copy that hides an app: `X-Eep-Hides=<card id>`.
const HIDES: &str = "X-Eep-Hides";

/// Another app's mark on an entry it owns: `X-Eep-Skip=true` — no card.
const SKIP: &str = "X-Eep-Skip";

/// Where launcher entries and icons are looked for.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// `$XDG_DATA_HOME/applications`: first in line; eep's copies go here.
    pub user: PathBuf,
    /// `$XDG_DATA_DIRS/*/applications`, in order.
    pub system: Vec<PathBuf>,
    /// Icon theme bases: `$XDG_DATA_HOME/icons`, `~/.icons`, `$XDG_DATA_DIRS/*/icons`.
    pub icons: Vec<PathBuf>,
    /// `$XDG_DATA_DIRS/*/pixmaps`.
    pub pixmaps: Vec<PathBuf>,
    /// The icon theme (GTK's setting), searched after hicolor and pixmaps.
    pub theme: Option<String>,
    /// JetBrains Toolbox's state file: what it installed (`toolbox.rs`).
    pub toolbox: PathBuf,
    /// Folders of apps eep keeps (AppImages and archives unpacked for this
    /// user, the apps folder): an entry whose program is in one of them is
    /// that app's — JetBrains Toolbox rewrites its own — never a found app.
    pub ours: Vec<PathBuf>,
}

impl Dirs {
    pub fn from_env(p: &Paths) -> Self {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        let data_home = p
            .launchers
            .parent()
            .map_or_else(|| home.join(".local/share"), Path::to_path_buf);
        let mut data: Vec<PathBuf> = Vec::new();
        let list = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        for d in list.split(':') {
            let d = PathBuf::from(d.trim_end_matches('/'));
            // ewe's shell puts LF copies of CRLF entries in a cache dir; the
            // originals are what counts.
            if d.is_absolute()
                && !d.to_string_lossy().contains("/.cache/")
                && d != data_home
                && !data.contains(&d)
            {
                data.push(d);
            }
        }
        Self {
            user: p.launchers.clone(),
            system: data.iter().map(|d| d.join("applications")).collect(),
            icons: [data_home.join("icons"), home.join(".icons")]
                .into_iter()
                .chain(data.iter().map(|d| d.join("icons")))
                .collect(),
            pixmaps: data.iter().map(|d| d.join("pixmaps")).collect(),
            theme: gtk_icon_theme(&home),
            toolbox: data_home.join("JetBrains/Toolbox/state.json"),
            ours: vec![p.data.join(card::APPIMAGE_DIR), p.apps.clone()],
        }
    }

    /// The applications folders, first in line first.
    pub fn apps_dirs(&self) -> Vec<PathBuf> {
        std::iter::once(self.user.clone())
            .chain(self.system.iter().cloned())
            .collect()
    }
}

fn gtk_icon_theme(home: &Path) -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|c| c.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let text = std::fs::read_to_string(config.join("gtk-3.0/settings.ini")).ok()?;
    desktop::get(&text, "Settings", "gtk-icon-theme-name")
        .filter(|t| !t.is_empty() && !t.contains('/') && t != "..")
}

/// Every desktop file id and its files, first in line first.
fn scan(dirs: &Dirs) -> BTreeMap<String, Vec<PathBuf>> {
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for base in dirs.apps_dirs() {
        collect(&base, "", 0, &mut out);
    }
    out
}

/// Desktop file ids of a subfolder are `sub-name.desktop` (the spec).
fn collect(dir: &Path, prefix: &str, depth: usize, out: &mut BTreeMap<String, Vec<PathBuf>>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(String, PathBuf)> = rd
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(n, _)| !n.starts_with('.'))
        .collect();
    items.sort();
    for (name, path) in items {
        if path.is_dir() {
            if depth < 2 {
                collect(&path, &format!("{prefix}{name}-"), depth + 1, out);
            }
            continue;
        }
        if name.ends_with(".desktop") && path.is_file() {
            out.entry(format!("{prefix}{name}")).or_default().push(path);
        }
    }
}

/// What a launcher entry is to eep.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    /// An app the launcher shows.
    App,
    /// eep's copy hiding the app with this card id.
    Ours(String),
    /// The launcher entry of an app eep installed (from the cache, or an
    /// AppImage in its bundle).
    EepApp,
    /// Not shown in the launcher (helper, NoDisplay, another desktop's…).
    NotApp,
}

/// An app is what ewe's launcher shows: `Type=Application`, a name, not
/// `NoDisplay`/`Hidden`, and a `TryExec` that exists (that app could not
/// start anyway). `OnlyShowIn`/`NotShowIn` are NOT checked: the launcher
/// (Quickshell) shows those entries, and every app it shows gets a card,
/// so the user can remove it like any other.
fn look(text: &str, dirs: &Dirs) -> Look {
    let get = |k: &str| desktop::get(text, "Desktop Entry", k);
    if let Some(id) = get(HIDES) {
        return Look::Ours(id);
    }
    if get("X-Eep-Id").is_some() {
        return Look::EepApp;
    }
    // an app eep keeps whose own entry took the place of eep's (JetBrains
    // Toolbox writes its own on its first start): its card is eep's
    if get("Exec")
        .and_then(|e| desktop::split_exec(&e))
        .is_some_and(|e| {
            dirs.ours
                .iter()
                .any(|o| Path::new(&e.program).starts_with(o))
        })
    {
        return Look::NotApp;
    }
    let yes = |k: &str| get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    // Entries another ewe app writes and owns (Mobile's phone apps,
    // `X-Ewe-Mobile-App`): shown in the launcher, but no card — the card's
    // Trash would hide an entry its owner rewrites and deletes by itself.
    if yes(SKIP) {
        return Look::NotApp;
    }
    let app = get("Type").as_deref() == Some("Application")
        && !yes("NoDisplay")
        && !yes("Hidden")
        && get("Name").is_some_and(|n| !n.is_empty())
        && get("TryExec").is_none_or(|t| on_path(&t));
    if app { Look::App } else { Look::NotApp }
}

fn on_path(prog: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let exe = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if prog.starts_with('/') {
        return exe(Path::new(prog));
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin".into());
    std::env::split_paths(&path).any(|d| exe(&d.join(prog)))
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// The name the launcher shows for `entry` (for reports).
fn entry_name(entries: &BTreeMap<String, Vec<PathBuf>>, entry: &str) -> String {
    entries
        .get(entry)
        .and_then(|paths| paths.iter().find_map(|f| read(f)))
        .and_then(|t| desktop::get(&t, "Desktop Entry", "Name"))
        .unwrap_or_else(|| entry.trim_end_matches(".desktop").to_owned())
}

// ── found.json ───────────────────────────────────────────────────────────

#[derive(Debug, Default, Serialize, Deserialize)]
struct Found {
    #[serde(default)]
    apps: BTreeMap<String, Rec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rec {
    /// The desktop file id.
    entry: String,
    /// Its card left the apps folder: eep hides the app.
    #[serde(default)]
    hidden: bool,
}

fn found_file(p: &Paths) -> PathBuf {
    p.state_dir().join("found.json")
}

/// An unreadable file starts empty: eep's marked copies bring the hidden
/// apps back into it (see [`pass_with`]).
fn load(p: &Paths) -> Found {
    std::fs::read(found_file(p))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save(p: &Paths, f: &Found) -> Result<()> {
    write_atomic(&found_file(p), &serde_json::to_vec_pretty(f)?)
}

// ── one pass ─────────────────────────────────────────────────────────────

/// Where a found app stands right now.
#[derive(Debug)]
enum Now {
    /// Its entry is in the launcher.
    Shown(PathBuf),
    /// eep's copy hides it; `source` is what the copy was made from (the
    /// user's own file eep put aside, or the next entry in line), `None`
    /// when that is gone.
    Hidden {
        copy: PathBuf,
        source: Option<PathBuf>,
    },
    /// An app eep installed from the cache took its place.
    Shadowed,
    /// An app in its bundle in the apps folder stands for this entry now.
    Bundled,
    /// Uninstalled, or no longer an app the launcher shows.
    Gone,
}

fn now(
    p: &Paths,
    dirs: &Dirs,
    entries: &BTreeMap<String, Vec<PathBuf>>,
    bundled: &BTreeSet<String>,
    id: &str,
    entry: &str,
) -> Now {
    if bundled.contains(entry) {
        return Now::Bundled;
    }
    let Some(paths) = entries.get(entry) else {
        return Now::Gone;
    };
    let Some(text) = read(&paths[0]) else {
        return Now::Gone;
    };
    match look(&text, dirs) {
        Look::App => Now::Shown(paths[0].clone()),
        Look::Ours(x) if x == id => {
            let stash = p.hidden().join(entry);
            let source = if paths[0] == dirs.user.join(entry) && stash.is_file() {
                Some(stash)
            } else {
                paths.get(1).cloned()
            };
            // the source must still be an app (its owner may have retired it)
            let source = source.filter(|s| read(s).is_some_and(|t| look(&t, dirs) == Look::App));
            Now::Hidden {
                copy: paths[0].clone(),
                source,
            }
        }
        Look::EepApp | Look::Ours(_) => Now::Shadowed,
        Look::NotApp => Now::Gone,
    }
}

/// Names of the apps one pass changed.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub found: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
}

impl Report {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
            && self.hidden.is_empty()
            && self.shown.is_empty()
            && self.gone.is_empty()
    }
}

/// Who owns these files (pacman), as (package, version).
pub type Owners = dyn Fn(&[PathBuf]) -> HashMap<PathBuf, (String, String)>;

/// Bring found apps in line with the cards: hide the apps whose card left,
/// show the ones whose card came back, drop the cards of uninstalled apps,
/// and (with `find`) give every new app a card. Run under eep's lock.
pub fn pass(p: &Paths, find: bool) -> Result<Report> {
    pass_with(p, &Dirs::from_env(p), find, &pacman_owners)
}

pub fn pass_with(p: &Paths, dirs: &Dirs, find: bool, owners: &Owners) -> Result<Report> {
    // No apps folder (moved, renamed, not made yet): change nothing, and
    // don't make it either — the user may be moving it back.
    if !p.apps.is_dir() {
        return Ok(Report::default());
    }
    let listing = cards::listing(p);
    let bundled = cards::bundle_entries(&listing.good);
    let mut st = load(p);
    let entries = scan(dirs);
    let tools = toolbox::tools(&dirs.toolbox);
    let mut cards: BTreeMap<String, cards::Found> = BTreeMap::new();
    for f in listing.good.iter() {
        if f.card.is_system() {
            cards.entry(f.card.id.clone()).or_insert_with(|| f.clone());
        }
    }
    let mut changed = false;
    let mut launchers = false;
    let mut report = Report::default();

    // eep's own copies say which apps it hides, even without found.json
    for (entry, paths) in &entries {
        if let Some(Look::Ours(id)) = read(&paths[0]).map(|t| look(&t, dirs))
            && eep_core::valid_id(&id)
            && id.starts_with(SYSTEM_PREFIX)
            && !st.apps.contains_key(&id)
        {
            let rec = Rec {
                entry: entry.clone(),
                hidden: true,
            };
            st.apps.insert(id, rec);
            changed = true;
        }
    }
    // cards eep has no record of (copied in, or found.json was lost)
    for (id, f) in &cards {
        let Some(entry) = &f.card.entry else { continue };
        if st.apps.contains_key(id) {
            continue;
        }
        let hidden = match now(p, dirs, &entries, &bundled, id, entry) {
            Now::Shown(_) => false,
            Now::Hidden { .. } => true,
            // not on this computer (or the app's bundle stands for it):
            // leave the card alone, never adopt it
            Now::Shadowed | Now::Bundled | Now::Gone => continue,
        };
        st.apps.insert(
            id.clone(),
            Rec {
                entry: entry.clone(),
                hidden,
            },
        );
        changed = true;
    }

    let ids: Vec<String> = st.apps.keys().cloned().collect();
    for id in ids {
        let rec = st.apps[&id].clone();
        let card = cards
            .get(&id)
            .filter(|f| f.card.entry.as_deref() == Some(rec.entry.as_str()));
        // a card that doesn't parse (a typo, a newer format) still keeps its app
        let present = card.is_some() || listing.kept.contains(&id);
        let name = card.map_or_else(|| entry_name(&entries, &rec.entry), |f| f.card.name.clone());
        let now = now(p, dirs, &entries, &bundled, &id, &rec.entry);
        if matches!(now, Now::Bundled) {
            // what hid the app for this user must not hide its bundle's
            unhide(p, dirs, &id, &rec.entry)?;
            launchers = true;
        }
        match now {
            Now::Gone | Now::Shadowed | Now::Bundled => {
                // uninstalled (or an eep app took its place): the card goes too
                if let Some(f) = card {
                    drop_card(&f.file)?;
                }
                st.apps.remove(&id);
                report.gone.push(name);
                changed = true;
            }
            Now::Shown(path) => {
                if present {
                    if rec.hidden {
                        set_hidden(&mut st, &id, false);
                        changed = true;
                    }
                    if let Some(f) = card {
                        follow_toolbox(p, f, &path, &tools)?;
                        follow_ewe(p, dirs, f, &path)?;
                    }
                } else if listing.sure {
                    hide(p, dirs, &id, &rec.entry, &path)?;
                    set_hidden(&mut st, &id, true);
                    report.hidden.push(name);
                    changed = true;
                    launchers = true;
                }
            }
            Now::Hidden { copy, source: None } => {
                // uninstalled while hidden: eep's copy goes, and the card
                remove_ours(&copy, &id)?;
                if let Some(f) = card {
                    drop_card(&f.file)?;
                }
                st.apps.remove(&id);
                report.gone.push(name);
                changed = true;
                launchers = true;
            }
            Now::Hidden {
                copy,
                source: Some(src),
            } => {
                if present {
                    unhide(p, dirs, &id, &rec.entry)?;
                    set_hidden(&mut st, &id, false);
                    report.shown.push(name);
                    changed = true;
                    launchers = true;
                } else {
                    if !rec.hidden {
                        set_hidden(&mut st, &id, true);
                        changed = true;
                    }
                    // a package update changed the entry: hide the new one
                    if src != p.hidden().join(&rec.entry) && newer(&src, &copy) {
                        hide(p, dirs, &id, &rec.entry, &src)?;
                        launchers = true;
                    }
                }
            }
        }
    }

    if find {
        let claimed: BTreeSet<String> = st
            .apps
            .values()
            .map(|r| r.entry.clone())
            .chain(cards.values().filter_map(|f| f.card.entry.clone()))
            .chain(bundled)
            .collect();
        let new: Vec<(String, PathBuf, String)> = entries
            .iter()
            .filter(|(e, _)| !claimed.contains(*e) && card::valid_entry(e))
            .filter_map(|(e, paths)| {
                let text = read(&paths[0])?;
                (look(&text, dirs) == Look::App).then(|| (e.clone(), paths[0].clone(), text))
            })
            .collect();
        if !new.is_empty() {
            let system: Vec<PathBuf> = new
                .iter()
                .filter(|(_, path, _)| !path.starts_with(&dirs.user))
                .map(|(_, path, _)| path.clone())
                .collect();
            let owned = owners(&system);
            let mut icons = IconFinder::new(dirs);
            let mut taken: BTreeSet<String> = st.apps.keys().chain(cards.keys()).cloned().collect();
            let installed = card::datetime(&eep_core::time::now_rfc3339())?;
            for (entry, path, text) in new {
                let id = make_id(&entry, &taken);
                taken.insert(id.clone());
                let c = make_card(
                    &id,
                    &entry,
                    &path,
                    &text,
                    dirs,
                    owned.get(&path),
                    &mut icons,
                    installed,
                    &tools,
                );
                cards::save(p, &c, None)?;
                report.found.push(c.name.clone());
                st.apps.insert(
                    id,
                    Rec {
                        entry,
                        hidden: false,
                    },
                );
                changed = true;
            }
        }
    }

    if changed {
        save(p, &st)?;
    }
    if launchers {
        crate::integrate::refresh_desktop_database(&dirs.user);
    }
    Ok(report)
}

/// A card of an IDE JetBrains Toolbox installed says what Toolbox says:
/// its name without the version (`RustRover`, not `RustRover 2026.2.4`),
/// the version it has now. A new name is a new file, written before the
/// old one goes (a pass between the two must never see the card gone:
/// that hides the app).
fn follow_toolbox(
    p: &Paths,
    f: &cards::Found,
    entry: &Path,
    tools: &[toolbox::Tool],
) -> Result<()> {
    if tools.is_empty() || f.bundle {
        return Ok(());
    }
    let Some(tool) = read(entry).and_then(|t| toolbox::tool_for(&t, tools).cloned()) else {
        return Ok(());
    };
    let c = &f.card;
    if c.from.as_deref() == Some("toolbox") && c.name == tool.name && c.version == tool.version {
        return Ok(());
    }
    let new = Card {
        from: Some("toolbox".into()),
        name: tool.name.clone(),
        version: tool.version.clone(),
        ..c.clone()
    };
    if new.name == c.name {
        cards::save(p, &new, Some(&f.file))?;
    } else {
        let file = cards::free_name(p, &new)?;
        cards::save(p, &new, Some(&file))?;
        if file != f.file {
            drop_card(&f.file)?;
        }
    }
    Ok(())
}

/// ewe's own apps dropped "ewe" from their names on 2026-12-30 (`ewe Files`
/// became `Files`): their cards follow, name, icon and file. Only that
/// change is followed: a card someone gave another name keeps it, and a file
/// someone renamed stays where it is. The new file is written before the old
/// one goes, as above, and only by the card's owner: another user could not
/// take the old one out of the sticky folder, and would write a new one at
/// every pass.
fn follow_ewe(p: &Paths, dirs: &Dirs, f: &cards::Found, entry: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let c = &f.card;
    let Some(plain) = c.name.strip_prefix("ewe ") else {
        return Ok(());
    };
    if f.bundle || c.from.as_deref() != Some("pacman") {
        return Ok(());
    }
    let Some(text) = read(entry) else {
        return Ok(());
    };
    if desktop::get(&text, "Desktop Entry", "Name").as_deref() != Some(plain)
        || std::fs::metadata(&f.file).map_or(true, |m| m.uid() != p.me)
    {
        return Ok(());
    }
    let mut new = Card {
        name: plain.to_owned(),
        ..c.clone()
    };
    if let Some(icon) = desktop::get(&text, "Desktop Entry", "Icon")
        && let Some((file, bytes)) = IconFinder::new(dirs).find(&icon)
    {
        new.embed_icon(&file, &bytes);
    }
    let named_by_eep = f.file.file_name().is_some_and(|n| *n == *c.file_name());
    let file = if named_by_eep {
        cards::free_name(p, &new)?
    } else {
        f.file.clone()
    };
    cards::save(p, &new, Some(&file))?;
    if file != f.file {
        drop_card(&f.file)?;
    }
    Ok(())
}

/// Take a found app's card out of the folder. The folder is every user's:
/// a card another user's eep wrote is theirs to take out (the sticky folder
/// lets only them), and their eep does — no reason to stop this pass.
fn drop_card(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e)
            if !matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
            ) =>
        {
            Err(e).with_context(|| format!("removing {}", file.display()))
        }
        _ => Ok(()),
    }
}

fn set_hidden(st: &mut Found, id: &str, hidden: bool) {
    if let Some(r) = st.apps.get_mut(id) {
        r.hidden = hidden;
    }
}

fn newer(a: &Path, b: &Path) -> bool {
    let m = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
    matches!((m(a), m(b)), (Some(x), Some(y)) if x > y)
}

/// Hide the app whose entry `entry` is now `path`: eep's marked copy with
/// `NoDisplay=true` goes first in line. The user's own entry is copied
/// aside first (byte for byte), and only then replaced, so a crash in
/// between leaves both.
fn hide(p: &Paths, dirs: &Dirs, id: &str, entry: &str, path: &Path) -> Result<()> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let dst = dirs.user.join(entry);
    if path == dst {
        write_atomic(&p.hidden().join(entry), &bytes)?;
    }
    let text = String::from_utf8_lossy(&bytes);
    let copy = desktop::set_keys(&text, &[("NoDisplay", "true"), (HIDES, id)]);
    write_atomic(&dst, copy.as_bytes())
}

/// Show the app again: eep's copy goes; the user's own entry comes back.
fn unhide(p: &Paths, dirs: &Dirs, id: &str, entry: &str) -> Result<()> {
    let dst = dirs.user.join(entry);
    if !is_ours(&dst, id) {
        return Ok(());
    }
    let stash = p.hidden().join(entry);
    if stash.is_file() {
        let bytes = std::fs::read(&stash)?;
        write_atomic(&dst, &bytes)?;
        std::fs::remove_file(&stash)?;
    } else {
        remove_ours(&dst, id)?;
    }
    Ok(())
}

fn is_ours(path: &Path, id: &str) -> bool {
    read(path).is_some_and(|t| desktop::get(&t, "Desktop Entry", HIDES).as_deref() == Some(id))
}

/// Delete a launcher entry, only if it is eep's copy for `id`.
fn remove_ours(path: &Path, id: &str) -> Result<()> {
    if is_ours(path, id) {
        std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
    }
    Ok(())
}

// ── cards for found apps ─────────────────────────────────────────────────

/// The id of the card for the launcher entry `entry` ([`card::system_id`]),
/// made unique among `taken`.
fn make_id(entry: &str, taken: &BTreeSet<String>) -> String {
    let id = card::system_id(entry);
    if !taken.contains(&id) {
        return id;
    }
    let base = id[..id.len().min(58)].trim_end_matches('-').to_owned();
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !taken.contains(c))
        .unwrap_or(id)
}

#[allow(clippy::too_many_arguments)]
fn make_card(
    id: &str,
    entry: &str,
    path: &Path,
    text: &str,
    dirs: &Dirs,
    owner: Option<&(String, String)>,
    icons: &mut IconFinder<'_>,
    installed: toml::value::Datetime,
    tools: &[toolbox::Tool],
) -> Card {
    let get = |k: &str| desktop::get(text, "Desktop Entry", k);
    let exec = get("Exec").unwrap_or_default();
    let tool = toolbox::tool_for(text, tools);
    let (from, package, version) = if let Some(t) = tool {
        ("toolbox", None, t.version.clone())
    } else if path.starts_with(&dirs.user) {
        let from = if entry.to_ascii_lowercase().starts_with("komble-") {
            "appimage"
        } else if exec.contains("steam://rungameid") {
            "steam"
        } else if exec.contains("flatpak run") {
            "flatpak"
        } else {
            "local"
        };
        (from, None, String::new())
    } else if path.to_string_lossy().contains("/flatpak/exports/") {
        ("flatpak", None, String::new())
    } else if let Some((pkg, ver)) = owner {
        ("pacman", Some(pkg.clone()), ver.clone())
    } else {
        ("system", None, String::new())
    };
    let name = tool.map(|t| t.name.clone()).unwrap_or_else(|| {
        get("Name").unwrap_or_else(|| entry.trim_end_matches(".desktop").to_owned())
    });
    let mut c = Card {
        source: Source::System,
        from: Some(from.to_owned()),
        entry: Some(entry.to_owned()),
        package,
        version,
        ..Card::blank(id, &name, installed)
    };
    if let Some(icon) = get("Icon")
        && let Some((file, bytes)) = icons.find(&icon)
    {
        c.embed_icon(&file, &bytes);
    }
    c
}

/// `pacman -Qo` for many files in one call (pacman reads its file lists
/// once). Unowned files and a missing pacman give nothing.
pub fn pacman_owners(files: &[PathBuf]) -> HashMap<PathBuf, (String, String)> {
    let mut out = HashMap::new();
    if files.is_empty() {
        return out;
    }
    let Ok(o) = std::process::Command::new("pacman")
        .arg("-Qo")
        .args(files)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return out;
    };
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        if let Some((path, owner)) = line.split_once(" is owned by ")
            && let Some((pkg, ver)) = owner.trim().split_once(' ')
        {
            out.insert(PathBuf::from(path), (pkg.to_owned(), ver.to_owned()));
        }
    }
    out
}

// ── single apps: eep remove / install / run on a found app ───────────────

/// `eep remove sys-…`: the card goes, the app is hidden.
pub fn remove(p: &Paths, id: &str, find: bool) -> Result<Value> {
    let found = cards::find(p, id).filter(|f| f.card.is_system());
    if let Some(f) = &found {
        std::fs::remove_file(&f.file).with_context(|| format!("removing {}", f.file.display()))?;
    }
    let r = pass(p, find)?;
    Ok(json!({ "id": id, "card": found.map(|f| f.file), "hidden": r.hidden }))
}

/// `eep install sys-…`: a hidden app's card comes back (and the app with it).
pub fn show(p: &Paths, id: &str, find: bool) -> Result<Value> {
    if let Some(f) = cards::find(p, id) {
        let r = pass(p, find)?;
        return Ok(json!({ "id": id, "card": f.file, "shown": r.shown }));
    }
    let dirs = Dirs::from_env(p);
    let st = load(p);
    let Some(rec) = st.apps.get(id) else {
        bail!("no app {id:?} on this computer");
    };
    let entries = scan(&dirs);
    let path = match now(p, &dirs, &entries, &BTreeSet::new(), id, &rec.entry) {
        Now::Shown(path) => path,
        Now::Hidden {
            source: Some(src), ..
        } => src,
        _ => bail!("{} is no longer on this computer", rec.entry),
    };
    let text = std::fs::read_to_string(&path)?;
    let owners = if path.starts_with(&dirs.user) || path.starts_with(p.hidden()) {
        HashMap::new()
    } else {
        pacman_owners(std::slice::from_ref(&path))
    };
    let mut icons = IconFinder::new(&dirs);
    let c = make_card(
        id,
        &rec.entry,
        &path,
        &text,
        &dirs,
        owners.get(&path),
        &mut icons,
        card::datetime(&eep_core::time::now_rfc3339())?,
        &toolbox::tools(&dirs.toolbox),
    );
    let file = cards::save(p, &c, None)?;
    let r = pass(p, find)?;
    Ok(json!({ "id": id, "card": file, "shown": r.shown }))
}

/// The launcher entries on this computer, read once (a listing of every
/// card asks about each one).
#[derive(Debug)]
pub struct Entries {
    files: BTreeMap<String, Vec<PathBuf>>,
    hidden: PathBuf,
}

impl Entries {
    pub fn scan(p: &Paths) -> Self {
        Self {
            files: scan(&Dirs::from_env(p)),
            hidden: p.hidden(),
        }
    }

    /// The launcher entry a found app starts from: the first in line that
    /// is not eep's hiding copy (the user's own file put aside counts).
    pub fn file(&self, card: &Card) -> Option<PathBuf> {
        let entry = card.entry.as_deref()?;
        let mut paths = self.files.get(entry)?.clone();
        let stash = self.hidden.join(entry);
        if stash.is_file() {
            paths.insert(0, stash);
        }
        paths
            .into_iter()
            .find(|f| read(f).is_some_and(|t| desktop::get(&t, "Desktop Entry", HIDES).is_none()))
    }
}

/// [`Entries::file`] for one card.
pub fn entry_file(p: &Paths, card: &Card) -> Option<PathBuf> {
    card.entry.as_ref()?;
    Entries::scan(p).file(card)
}

/// Start a found app (`eep run`, `eep open`): what runs it.
pub fn launch(
    p: &Paths,
    card: &Card,
    args: &[std::ffi::OsString],
) -> Result<std::process::Command> {
    let file = entry_file(p, card).with_context(|| {
        format!(
            "{} is not on this computer (no launcher entry {})",
            card.name,
            card.entry.as_deref().unwrap_or("?")
        )
    })?;
    Ok(gio_launch(&file, args))
}

/// GIO launches a launcher entry: field codes, D-Bus activation and
/// terminal apps included.
pub fn gio_launch(entry: &Path, args: &[std::ffi::OsString]) -> std::process::Command {
    let mut cmd = std::process::Command::new("gio");
    cmd.arg("launch").arg(entry).args(args);
    cmd
}

#[cfg(test)]
mod tests;
