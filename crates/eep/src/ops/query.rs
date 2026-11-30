//! What is installed, what could be, what an update would cost.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use eep_core::card::Card;
use eep_core::index::{App, Index, Source};
use serde_json::{Value, json};

use super::{Ctx, asks, attribute, installed_releases, missing_of, plan, ready};
use crate::paths::{Paths, write_atomic};
use crate::{appimage, cards, patch, state, system};

/// The cards. eep's own apps only, unless `all`: stores list found apps
/// (pacman's, AppImages…) under their own source already. An app that
/// lives in `/Applications` says `"bundle": true`; its `card` is its folder.
pub fn list(ctx: &Ctx, all: bool) -> Result<Value> {
    let (good, bad) = cards::all(&ctx.p);
    // read once for all cards: what is in the launcher
    let entries = all.then(|| system::Entries::scan(&ctx.p));
    let apps: Vec<Value> = good
        .iter()
        .filter(|f| all || !f.card.is_system())
        .map(|f| {
            let c = &f.card;
            if c.is_system() {
                return json!({
                    "id": c.id, "name": c.name, "kind": c.kind, "source": c.source,
                    "from": c.from, "entry": c.entry, "package": c.package,
                    "version": c.version, "card": f.file,
                    "present": entries.as_ref().is_some_and(|e| e.file(c).is_some()),
                });
            }
            if c.is_arch() {
                return json!({
                    "id": c.id, "name": c.name, "kind": c.kind, "source": c.source,
                    "package": c.package, "entry": c.entry, "version": c.version,
                    "present": ready(&ctx.p, f), "card": f.file, "bundle": f.bundle,
                });
            }
            if c.is_appimage() {
                return json!({
                    "id": c.id, "name": c.name, "kind": c.kind, "source": c.source,
                    "version": c.version, "url": c.url, "repo": c.repo, "size": c.size,
                    "out": c.out, "present": ready(&ctx.p, f), "card": f.file,
                    "bundle": f.bundle,
                });
            }
            json!({
                "id": c.id, "name": c.name, "kind": c.kind, "source": c.source,
                "version": c.version, "release": c.release, "out": c.out,
                "present": Path::new(&c.out).exists(), "card": f.file,
                "previous_version": c.previous_version, "bundle": false,
            })
        })
        .collect();
    let bad: Vec<Value> = bad
        .into_iter()
        .map(|(f, e)| json!({ "card": f, "error": e }))
        .collect();
    Ok(json!({ "ok": true, "apps": apps, "bad_cards": bad }))
}

/// The installed apps of eep's own (not the ones a card only asks for),
/// by id: an app's bundle before a card file of the same id.
fn installed_apps(p: &Paths) -> BTreeMap<String, cards::Found> {
    let mut apps: BTreeMap<String, cards::Found> = BTreeMap::new();
    for f in cards::all(p).0 {
        if f.card.is_system() || asks(p, &f) {
            continue;
        }
        let first = apps
            .get(&f.card.id)
            .is_none_or(|have| f.bundle && !have.bundle);
        if first {
            apps.insert(f.card.id.clone(), f);
        }
    }
    apps
}

/// Which of the index's apps are on this computer, each asked the way its
/// source knows: a card or a bundle for eep's, pacman for a package that
/// pacman itself installed.
struct Installed {
    /// eep's own apps, by id.
    cards: BTreeMap<String, cards::Found>,
    /// Packages among the index's that pacman has, with their versions.
    packages: BTreeMap<String, String>,
}

/// What [`Installed::state`] says of one app.
#[derive(Debug, PartialEq, Eq)]
struct Have {
    version: Option<String>,
    update: bool,
    /// `"pacman"`: pacman itself has it, not eep (no bundle).
    by: Option<&'static str>,
}

impl Installed {
    fn of(ctx: &Ctx, idx: &Index) -> Self {
        let wanted: Vec<String> = idx
            .apps
            .values()
            .filter(|a| a.source == Source::Arch)
            .filter_map(|a| a.package.clone())
            .collect();
        let packages = if wanted.is_empty() {
            BTreeMap::new()
        } else {
            ctx.pm.installed(&wanted)
        };
        Self {
            cards: installed_apps(&ctx.p),
            packages,
        }
    }

    /// The installed version of the app, and whether the index has a newer
    /// one. A card of another source with the same id is another app.
    fn state(&self, id: &str, app: &App) -> Have {
        let card = self.cards.get(id).map(|f| &f.card);
        let have = |version: &str, update: bool| Have {
            version: Some(version.to_owned()),
            update,
            by: None,
        };
        let none = Have {
            version: None,
            update: false,
            by: None,
        };
        match app.source {
            Source::Nix => match card.filter(|c| c.is_nix()) {
                Some(c) => have(&c.version, c.out != app.out),
                None => none,
            },
            Source::Appimage => match card.filter(|c| c.is_appimage()) {
                Some(c) => have(
                    &c.version,
                    appimage::Latest::listed(id, app).is_some_and(|l| l.is_newer_than(c)),
                ),
                None => none,
            },
            // the system's own upgrade moves its bundle (and a package
            // pacman installed), never eep
            Source::Arch => match card.filter(|c| c.is_arch()) {
                Some(c) => have(&c.version, false),
                None => match app.package.as_ref().and_then(|p| self.packages.get(p)) {
                    Some(v) => Have {
                        by: Some("pacman"),
                        ..have(v, false)
                    },
                    None => none,
                },
            },
        }
    }
}

pub fn available(ctx: &Ctx) -> Result<Value> {
    let idx = state::index_or_fetch(&ctx.p)?;
    let server = state::config(&ctx.p)?.server;
    let url = |rel: &Option<String>| {
        rel.as_ref()
            .map(|r| format!("{server}/{}/{r}", idx.release))
    };
    let installed = Installed::of(ctx, &idx);
    let apps: Vec<Value> = idx
        .apps
        .iter()
        .filter(|(_, a)| a.kind != eep_core::catalog::Kind::System)
        .map(|(id, a)| {
            let Have {
                version,
                update,
                by,
            } = installed.state(id, a);
            json!({
                "id": id, "name": a.name, "kind": a.kind, "version": a.version,
                "source": a.source, "package": a.package, "repo": a.repo,
                "description": a.description, "homepage": a.homepage,
                "icon": a.icon, "icon_url": url(&a.icon),
                "icon_file": a.icon.as_ref().map(|i| state::icon_cache(&ctx.p, &idx.release, i))
                    .filter(|f| f.exists()),
                "download": a.download,
                "disk": a.disk, "unavailable": a.unavailable,
                "installed": version,
                "by": by,
                "update": update,
            })
        })
        .collect();
    Ok(json!({ "ok": true, "release": idx.release, "released": idx.released, "apps": apps }))
}

pub fn info(ctx: &Ctx, id: &str) -> Result<Value> {
    let idx = state::index_or_fetch(&ctx.p)?;
    let app = idx
        .app(id)
        .with_context(|| format!("no app {id:?} in the index"))?;
    let installed = Installed::of(ctx, &idx);
    let Have {
        version,
        update,
        by,
    } = installed.state(id, app);
    // the card of THIS app: one of another source under the same id is another app
    let card = installed.cards.get(id).filter(|f| match app.source {
        Source::Nix => f.card.is_nix(),
        Source::Appimage => f.card.is_appimage(),
        Source::Arch => f.card.is_arch(),
    });
    // what an install would take off the network right now
    let (download, pieces) = match app.source {
        _ if app.unavailable.is_some() => (0, 0),
        Source::Nix => plan(&idx, app)?,
        Source::Appimage if version.is_some() && !update => (0, 0),
        Source::Appimage => (app.download, 1),
        Source::Arch if version.is_some() => (0, 0),
        // (a package this computer's lists don't have yet: the index's guess)
        Source::Arch => ctx
            .pm
            .plan(&app.package.iter().cloned().collect::<Vec<_>>())
            .map_or((app.download, 0), |rows| {
                (rows.iter().map(|r| r.size).sum(), rows.len())
            }),
    };
    Ok(json!({
        "ok": true, "id": id, "release": idx.release, "app": app,
        "download_now": download, "pieces_now": pieces,
        "installed": version.map(|v| json!({
            "version": v,
            "out": card.map(|f| &f.card.out),
            "card": card.map(|f| &f.file),
            "bundle": card.is_some_and(|f| f.bundle),
            "by": by,
        })),
    }))
}

/// Updates available for installed apps. `count` skips the download sizes
/// (no Nix call): that is what a bar badge polls. Otherwise one Nix query
/// and one manifest fetch cover all apps.
pub fn updates(ctx: &Ctx, count: bool) -> Result<Value> {
    let idx = state::load_index(&ctx.p)?;
    let pending = pending_updates(&ctx.p, &idx, &[]);
    if count {
        // AppImages: what the index says, and what the last full check
        // found for the others (no network for a badge)
        appimage::sync_listed(&ctx.p, &idx);
        let images = appimage::pending(&ctx.p, &[]).len();
        return Ok(json!({ "ok": true, "count": pending.len() + images }));
    }
    let apps: Vec<&App> = pending.iter().map(|(_, a)| *a).collect();
    let union: Vec<String> = apps
        .iter()
        .flat_map(|a| &a.closure)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let missing = missing_of(&union)?;
    let candidates = if missing.is_empty() {
        patch::Candidates::default()
    } else {
        let from = installed_releases(&ctx.p);
        patch::candidates(&state::config(&ctx.p)?, &from, &idx.release, &missing)
            .unwrap_or_default()
    };
    let shares = attribute(&idx, &apps, &missing);
    let mut counted = BTreeSet::new();
    let mut list = Vec::new();
    for ((card, app), (full, pieces)) in pending.iter().zip(shares) {
        let mine: BTreeSet<String> = app
            .closure
            .iter()
            .filter(|b| missing.contains(*b) && counted.insert((*b).clone()))
            .cloned()
            .collect();
        let (patch_bytes, replaced, patched) = candidates.savings(&mine);
        list.push(json!({
            "id": card.id, "name": card.name,
            "from": card.version, "to": app.version,
            "rebuild_only": card.version == app.version,
            "download": full - replaced + patch_bytes,
            "download_full": full,
            "pieces": pieces, "patched": patched,
        }));
    }
    // AppImages come whole: the newest release of each one's `repo`
    for (f, l) in appimage::check_updates(&ctx.p, Some(&idx)) {
        list.push(json!({
            "id": f.card.id, "name": f.card.name, "source": f.card.source,
            "from": f.card.version, "to": l.version, "rebuild_only": false,
            "download": l.size, "download_full": l.size, "pieces": 1, "patched": 0,
        }));
    }
    let total = |k: &str| list.iter().map(|x| x[k].as_u64().unwrap_or(0)).sum::<u64>();
    let v = json!({
        "ok": true, "release": idx.release, "count": list.len(),
        "download": total("download"), "download_full": total("download_full"),
        "updates": list,
        "moved": moved(&ctx.p, &idx),
    });
    write_atomic(&ctx.p.cache.join("updates.json"), v.to_string().as_bytes())?;
    Ok(v)
}

/// Apps installed one way that eep now offers another way (Firefox from
/// the Nix cache, when the catalog has moved it to Arch's package). Such
/// an app keeps working and is never moved behind anybody's back — but it
/// gets no updates any more, which a store has to say: removing its card
/// and installing it again brings the offered one.
fn moved(p: &Paths, idx: &Index) -> Vec<Value> {
    installed_apps(p)
        .values()
        .map(|f| &f.card)
        .filter_map(|c| {
            let app = idx.app(&c.id)?;
            let same = match app.source {
                Source::Nix => c.is_nix(),
                Source::Appimage => c.is_appimage(),
                Source::Arch => c.is_arch(),
            };
            (!same).then(|| {
                json!({
                    "id": c.id, "name": c.name, "version": c.version,
                    "installed_from": c.source, "offered_from": app.source,
                })
            })
        })
        .collect()
}

/// Installed apps whose index entry moved (all, or only `ids`).
pub(super) fn pending_updates<'a>(
    p: &Paths,
    idx: &'a Index,
    ids: &[String],
) -> Vec<(Card, &'a App)> {
    cards::all(p)
        .0
        .into_iter()
        .filter(|f| !f.bundle && f.card.is_nix() && (ids.is_empty() || ids.contains(&f.card.id)))
        .filter_map(|f| {
            let app = idx.app_from(&f.card.id, Source::Nix)?;
            (app.unavailable.is_none() && app.out != f.card.out).then_some((f.card, app))
        })
        .collect()
}

/// What a card file is and what installing it would take: for the dialog a
/// file manager shows before "Install". No network (a dialog must not
/// wait): sizes come from the index held, when it knows the app. A card of
/// an app that lives in `/Applications` says whether eep can bring it here
/// (`installable`: the index has it, or the card names its file, and eep's
/// helper is on this computer).
pub fn card_info(ctx: &Ctx, file: &Path) -> Result<Value> {
    let p = &ctx.p;
    let card = Card::parse(&cards::read_text(file)?)?;
    let have = cards::find(p, &card.id).filter(|f| !asks(p, f));
    let ready = have.as_ref().is_some_and(|f| ready(p, f));
    let mut v = json!({
        "ok": true, "id": card.id, "name": card.name, "kind": card.kind,
        "version": card.version, "source": card.source, "from": card.from,
        // the file itself is in the apps folder
        "inside": cards::in_apps(p, file),
        // what holds this app in the apps folder (its bundle, its card),
        // and whether it can start
        "installed": have.as_ref().map(|f| &f.file),
        "bundle": have.as_ref().is_some_and(|f| f.bundle),
        "ready": ready,
    });
    let idx = state::load_index(p).ok();
    if card.is_system() {
        v["present"] = json!(system::entry_file(p, &card).is_some());
        return Ok(v);
    }
    if card.is_arch() {
        // the package as the index has it today, never the card's
        let app = idx
            .as_ref()
            .and_then(|i| i.app_from(&card.id, Source::Arch))
            .filter(|a| a.unavailable.is_none());
        let package = app.and_then(|a| a.package.clone());
        v["package"] = json!(package.as_ref().or(card.package.as_ref()));
        if let Some(app) = app {
            v["index"] = json!({ "version": app.version, "download_full": app.download });
        }
        let by_pacman = package
            .as_ref()
            .and_then(|pk| ctx.pm.installed(std::slice::from_ref(pk)).remove(pk));
        if let Some(version) = &by_pacman {
            v["by"] = json!("pacman");
            v["installed_version"] = json!(version);
        }
        v["installable"] = json!(package.is_some() && by_pacman.is_none() && ctx.pm.here());
        if !ready
            && by_pacman.is_none()
            && let Some(pk) = &package
            && let Ok(rows) = ctx.pm.plan(std::slice::from_ref(pk))
        {
            v["download"] = json!(rows.iter().map(|r| r.size).sum::<u64>());
            v["pieces"] = json!(rows.len());
        }
        return Ok(v);
    }
    if card.is_appimage() {
        // one file: the one the index has today for an app it lists (as
        // an install would take), else the one the card names
        let listed = idx
            .as_ref()
            .and_then(|i| i.app_from(&card.id, Source::Appimage))
            .and_then(|a| appimage::Latest::listed(&card.id, a));
        let url = listed.as_ref().map(|l| &l.url).or(card.url.as_ref());
        v["url"] = json!(url);
        if let Some(l) = &listed {
            v["index"] = json!({ "version": l.version, "download_full": l.size });
        }
        v["installable"] = json!(url.is_some() && ctx.pm.here());
        if !ready {
            let size = listed.as_ref().map(|l| l.size).or(card.size);
            v["download"] = json!(size.unwrap_or(0));
            v["pieces"] = json!(1);
        }
        return Ok(v);
    }
    if let Some(idx) = &idx
        && let Some(app) = idx.app_from(&card.id, Source::Nix)
    {
        v["index"] = json!({
            "version": app.version, "unavailable": app.unavailable,
            "download_full": app.download, "disk": app.disk,
        });
        if app.unavailable.is_none()
            && !ready
            && let Ok((download, pieces)) = plan(idx, app)
        {
            v["download"] = json!(download);
            v["pieces"] = json!(pieces);
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appimage::tests::{test_ctx, tmp};

    /// An app installed one way that the catalog now offers another way is
    /// another app to eep: not "installed", not updated — and said so.
    #[test]
    fn an_app_whose_source_moved() {
        let ctx = test_ctx(&tmp("moved"));
        let p = &ctx.p;
        let idx: Index = serde_json::from_value(json!({
            "eep_index": 1, "channel": "nixos-unstable", "release": "r", "rev": "x",
            "released": "2026-11-30T00:00:00Z", "pieces": {},
            "system": { "driver": [], "driver_closure": [] },
            "apps": {
                "firefox": {
                    "name": "Firefox", "kind": "gui", "source": "arch",
                    "package": "eep-test-no-such-package", "entry": "firefox.desktop"
                },
                "ripgrep": {
                    "name": "ripgrep", "kind": "cli", "attr": "ripgrep",
                    "out": "/nix/store/whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-16.0.0"
                },
            },
        }))
        .expect("index");
        let nix = |id: &str, out: &str| Card {
            channel: "nixos-unstable".into(),
            release: "r0".into(),
            version: "1".into(),
            out: out.into(),
            ..Card::new(id, id).expect("card")
        };
        // Firefox from the Nix cache (0.4's catalog), ripgrep one release behind
        let old = "/nix/store/lr6rlibz9mi24mag008wxng40ii0q2kb-firefox-160.0.1";
        cards::save(p, &nix("firefox", old), None).expect("card");
        let behind = "/nix/store/yp5wq7w4b8ym5svs1fa8b5qnvn9wa9rk-ripgrep-15.0.0";
        cards::save(p, &nix("ripgrep", behind), None).expect("card");

        let moved = moved(p, &idx);
        assert_eq!(moved.len(), 1, "{moved:?}");
        assert_eq!(moved[0]["id"], "firefox");
        assert_eq!(moved[0]["installed_from"], "nix");
        assert_eq!(moved[0]["offered_from"], "arch");
        // only the Nix app of the index is an update for a Nix card
        let pending = pending_updates(p, &idx, &[]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0.id, "ripgrep");
        // and the store is not told the Arch Firefox is installed
        let state = Installed::of(&ctx, &idx);
        let none = Have {
            version: None,
            update: false,
            by: None,
        };
        assert_eq!(state.state("firefox", &idx.apps["firefox"]), none);
        assert_eq!(
            state.state("ripgrep", &idx.apps["ripgrep"]),
            Have {
                version: Some("1".to_owned()),
                update: true,
                by: None,
            }
        );
        let _ = std::fs::remove_dir_all(p.apps.parent().expect("root"));
    }
}
