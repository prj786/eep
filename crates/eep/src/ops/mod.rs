//! The commands that change or report what's installed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use eep_core::index::{App, Index};
use serde_json::{Value, json};

use crate::pacman::Pacman;
use crate::paths::Paths;
use crate::{appimage, cards, nix, system};

mod doctor;
mod gc;
mod install;
mod query;
mod reconcile;
mod update;

pub use doctor::doctor;
pub use gc::gc;
pub use install::{install, remove};
pub use query::{available, card_info, info, list, updates};
pub use reconcile::{add, reconcile, reconcile_with};
pub use update::{rollback, update};

#[derive(Debug)]
pub struct Ctx {
    pub p: Paths,
    /// This eep binary (launcher entries call it by absolute path).
    pub eep: PathBuf,
    /// pacman and eep's helper: what puts an app into `/Applications`.
    pub pm: Pacman,
}

/// How pieces are fetched.
#[derive(Debug, Clone, Copy)]
pub struct Fetch {
    /// Use update patches where possible.
    pub patches: bool,
    /// eep's own hash check of patched pieces (off only for the tamper test).
    pub verify: bool,
}

impl Default for Fetch {
    fn default() -> Self {
        Self {
            patches: true,
            verify: true,
        }
    }
}

pub(super) fn store_paths(names: &[String]) -> Vec<String> {
    names.iter().map(|b| format!("/nix/store/{b}")).collect()
}

/// Bytes and pieces still to download for `app` (without patches).
pub(super) fn plan(idx: &Index, app: &App) -> Result<(u64, usize)> {
    let missing = missing(app)?;
    Ok(idx.download_for(&app.closure, |b| !missing.contains(b)))
}

/// Base names of the app's pieces not in the local store.
pub(super) fn missing(app: &App) -> Result<BTreeSet<String>> {
    missing_of(&app.closure)
}

/// Base names among `names` not in the local store (one Nix call).
pub(super) fn missing_of(names: &[String]) -> Result<BTreeSet<String>> {
    Ok(nix::invalid(&store_paths(names))?
        .into_iter()
        .filter_map(|p| p.strip_prefix("/nix/store/").map(str::to_owned))
        .collect())
}

/// Split the missing pieces of several apps between them: each piece is
/// counted for the first app that needs it. → (bytes, pieces) per app.
pub(super) fn attribute(
    idx: &Index,
    apps: &[&App],
    missing: &BTreeSet<String>,
) -> Vec<(u64, usize)> {
    let mut counted = BTreeSet::new();
    apps.iter()
        .map(|a| {
            a.closure
                .iter()
                .filter(|b| missing.contains(*b) && counted.insert((*b).clone()))
                .fold((0, 0), |(bytes, n), b| {
                    (bytes + idx.pieces.get(b).map_or(0, |x| x.dl), n + 1)
                })
        })
        .collect()
}

/// Releases the installed apps came from: where patches can start.
pub(super) fn installed_releases(p: &Paths) -> BTreeSet<String> {
    cards::all(p)
        .0
        .into_iter()
        .filter(|f| f.card.is_nix())
        .map(|f| f.card.release)
        .collect()
}

pub(super) fn one_or_many(mut results: Vec<Value>) -> Value {
    if results.len() == 1 {
        let mut v = results.remove(0);
        if let Some(o) = v.as_object_mut() {
            o.insert("ok".into(), json!(true));
        }
        return v;
    }
    json!({ "ok": true, "apps": results })
}

/// Whether the app of a card can start right now: an eep app is fetched
/// and kept (its root links to the card's store path), a found app's
/// launcher entry is on this computer, an app in its bundle is there (its
/// launcher entry is in `/usr/share/applications`, or its AppImage is in
/// the folder). This is the contract a file manager reads too (docs/CARD.md,
/// "While an app installs").
pub fn ready(p: &Paths, f: &cards::Found) -> bool {
    let c = &f.card;
    if f.bundle {
        if c.is_arch() {
            return c.entry.as_ref().is_some_and(|e| p.entries.join(e).exists());
        }
        return appimage::runnable(&appimage::bundle::tree(f)).is_some();
    }
    if c.is_system() {
        return system::entry_file(p, c).is_some();
    }
    if c.is_appimage() {
        return appimage::ready(p, c);
    }
    if c.is_arch() {
        return false; // a card that asks for the app: the app is its bundle
    }
    let out = Path::new(&c.out);
    std::fs::read_link(p.root(&c.id)).is_ok_and(|t| t == out) && out.exists()
}

/// A card FILE that asks for an app to come into `/Applications`: one of
/// an app of Arch's repositories (such an app is always its bundle), or of
/// an AppImage that is not unpacked here for this user (as eep 0.4 did).
pub fn asks(p: &Paths, f: &cards::Found) -> bool {
    !f.bundle && (f.card.is_arch() || (f.card.is_appimage() && !appimage::here(p, &f.card)))
}

#[cfg(test)]
mod tests;
