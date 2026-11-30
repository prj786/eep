//! Installing apps from the index, and removing them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use eep_core::card::{self, Card};
use eep_core::index::{App, Index, Source};
use serde_json::{Value, json};

use super::{Ctx, Fetch, attribute, installed_releases, missing_of, one_or_many};
use crate::activity::{self, Activity};
use crate::appimage::bundle;
use crate::{cards, integrate, journal, nix, pacman, patch, state, system};

pub fn install(ctx: &Ctx, ids: &[String], fetch: Fetch) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let mut act = Activity::new(&ctx.p);
    // Found apps (`sys-…`) only come back: nothing to fetch.
    let (found, ids): (Vec<String>, Vec<String>) = ids
        .iter()
        .cloned()
        .partition(|i| i.starts_with(card::SYSTEM_PREFIX));
    if !found.is_empty() {
        let find = state::config(&ctx.p)?.find_apps;
        let shown = found
            .iter()
            .map(|id| system::show(&ctx.p, id, find))
            .collect::<Result<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok(one_or_many(shown));
        }
    }
    let idx = state::index_or_fetch(&ctx.p)?;
    // Each app the way the index says it comes (see `Source`).
    let (mut nix, mut images, mut arch) = (Vec::new(), Vec::new(), Vec::new());
    for id in &ids {
        let app = idx
            .app(id)
            .with_context(|| format!("no app {id:?} in the index"))?;
        if let Some(why) = &app.unavailable {
            bail!("{id} can't be installed right now: {why}");
        }
        match app.source {
            Source::Nix => nix.push(id.clone()),
            Source::Appimage => images.push((id.as_str(), app)),
            Source::Arch => arch.push((id.as_str(), app)),
        }
    }
    // One app that fails must not hide what the others did: each kind is
    // tried, and what failed is said next to what was installed.
    let mut failed: Vec<(String, anyhow::Error)> = Vec::new();
    let nothing = || {
        json!({
            "ok": true, "release": idx.release, "apps": [], "download": 0, "download_full": 0,
        })
    };
    let mut v = if nix.is_empty() {
        nothing()
    } else {
        install_many(ctx, &idx, &nix, fetch, &mut act, &|| false).unwrap_or_else(|e| {
            failed.push((nix.join(", "), e));
            nothing()
        })
    };
    // Apps that live in /Applications: each its own download and root
    // step (polkit asks once, and keeps the answer a few minutes).
    let mut more = Vec::new();
    let mut bytes = 0;
    for (id, app) in images.into_iter().chain(arch) {
        let icon = app
            .icon
            .as_ref()
            .map(|i| state::icon_cache(&ctx.p, &idx.release, i));
        let one = match app.source {
            Source::Arch => install_arch(ctx, id, app, icon.as_deref(), &mut act),
            _ => bundle::install_listed(ctx, id, app, icon.as_deref(), &mut act),
        };
        match one {
            Ok(one) => {
                bytes += one["download_full"].as_u64().unwrap_or(0);
                more.push(one);
            }
            Err(e) => failed.push((id.to_owned(), e)),
        }
    }
    if let Some(o) = v.as_object_mut() {
        for k in ["download", "download_full"] {
            let sum = o.get(k).and_then(Value::as_u64).unwrap_or(0) + bytes;
            o.insert(k.into(), json!(sum));
        }
        if let Some(apps) = o.get_mut("apps").and_then(Value::as_array_mut) {
            apps.extend(more);
        }
    }
    if !failed.is_empty() {
        // nothing else happened: the failure is the answer, as it is
        if failed.len() == 1 && v["apps"].as_array().is_some_and(Vec::is_empty) {
            return Err(failed.remove(0).1);
        }
        let said: Vec<String> = failed
            .iter()
            .map(|(what, e)| format!("{what}: {e:#}"))
            .collect();
        v["ok"] = json!(false);
        v["error"] = json!(said.join("; "));
        v["failed"] = failed
            .iter()
            .map(|(what, e)| json!({ "id": what, "error": format!("{e:#}") }))
            .collect();
        return Ok(v);
    }
    // One app: its fields at the top level, next to the totals.
    if let Some(apps) = v["apps"].as_array().filter(|a| a.len() == 1).cloned()
        && let (Some(o), Some(app)) = (v.as_object_mut(), apps[0].as_object())
    {
        o.remove("apps");
        for (k, val) in app {
            o.entry(k.clone()).or_insert_with(|| val.clone());
        }
    }
    Ok(v)
}

/// An app from the system's repositories, into its bundle: downloaded by
/// eep, installed by pacman through eep's helper. One that is here already
/// — in its bundle, or installed by pacman itself — is left as it is.
fn install_arch(
    ctx: &Ctx,
    id: &str,
    app: &App,
    icon: Option<&Path>,
    act: &mut Activity,
) -> Result<Value> {
    let p = &ctx.p;
    if let Some(f) = cards::find(p, id).filter(|f| f.bundle) {
        if !f.card.is_arch() {
            bail!(
                "{} is installed from another source already: remove it first",
                f.card.name
            );
        }
        return Ok(json!({
            "id": id, "source": "arch", "package": f.card.package, "version": f.card.version,
            "card": f.file, "bundle": true, "already": "eep",
        }));
    }
    let wanted = pacman::Wanted {
        id,
        name: &app.name,
        package: app
            .package
            .as_deref()
            .with_context(|| format!("{id} names no package"))?,
        entry: app.entry.as_deref(),
        kind: app.kind,
        icon,
        card: None,
    };
    let done = pacman::install(p, &ctx.pm, &wanted, act, &|| false);
    act.done(id);
    done
}

/// Install apps from the index, or move them to the index's version.
///
/// Everything is planned together and fetched in ONE realise: Nix then
/// keeps all its download slots busy across apps, instead of waiting for
/// one app's slowest piece before starting the next app. Patches for all
/// of them are applied first, in one batch.
///
/// `act` says how far the fetch is to whoever shows it; `stop` is asked
/// several times a second and ends the fetch by answering `true` (the
/// cards being installed left `~/Applications`).
pub(super) fn install_many(
    ctx: &Ctx,
    idx: &Index,
    ids: &[String],
    fetch: Fetch,
    act: &mut Activity,
    stop: &dyn Fn() -> bool,
) -> Result<Value> {
    let p = &ctx.p;
    let t0 = Instant::now();
    let recovered = journal::recover(p)?;
    let mut todo: Vec<(&str, &App, Option<cards::Found>)> = Vec::new();
    for id in ids {
        let app = idx
            .app_from(id, Source::Nix)
            .with_context(|| format!("no app {id:?} from the Nix cache in the index"))?;
        if let Some(why) = &app.unavailable {
            bail!("{id} can't be installed from {}: {why}", idx.release);
        }
        if !todo.iter().any(|(i, ..)| i == id) {
            // (a bundle is root's, never rewritten as a Nix app's card)
            todo.push((id.as_str(), app, cards::find(p, id).filter(|f| !f.bundle)));
        }
    }
    let names: Vec<&str> = todo.iter().map(|(id, ..)| *id).collect();
    act.begin(todo.iter().map(|(id, app, existing)| activity::New {
        id,
        name: &app.name,
        card: existing.as_ref().map(|f| f.file.as_path()),
        what: match existing {
            Some(f) if Path::new(&f.card.out).exists() => activity::What::Update,
            _ => activity::What::Install,
        },
    }));

    // Plan: one validity query for all closures together.
    let union: Vec<String> = todo
        .iter()
        .flat_map(|(_, a, _)| &a.closure)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let missing = missing_of(&union)?;
    let apps: Vec<&App> = todo.iter().map(|(_, a, _)| *a).collect();
    let shares = attribute(idx, &apps, &missing);
    let download_full: u64 = shares.iter().map(|s| s.0).sum();

    // Patches for what's missing, then the realise: Nix takes patched
    // pieces from the local cache and the rest from upstream.
    let mut applied = patch::Applied::default();
    if !missing.is_empty() {
        act.state(&names, activity::State::Downloading);
    }
    if fetch.patches && !missing.is_empty() {
        let from = installed_releases(p);
        match patch::candidates(&state::config(p)?, &from, &idx.release, &missing)
            .and_then(|c| patch::apply(p, &c, fetch.verify))
        {
            Ok(a) => applied = a,
            Err(e) => eprintln!("eep: patches not used: {e:#}"),
        }
    }
    let outs: Vec<&str> = apps.iter().map(|a| a.out.as_str()).collect();
    let batch = p.roots.join(format!(".batch-{}", std::process::id()));
    let fetching = journal::begin(p, "install")?;
    let mut fell_back = false;
    let realise = |act: &mut Activity| {
        if outs.is_empty() {
            return Ok(());
        }
        nix::realise_watched(&outs, &batch.join("r"), &mut |progress| {
            act.progress(&names, progress);
            !stop()
        })
    };
    let mut realised = realise(act);
    patch::clean(&applied);
    if let Err(e) = &realised
        && applied.patched > 0
        && !stop()
    {
        // Nix refused something we offered: fetch everything upstream.
        eprintln!("eep: {e:#}; retrying without patches");
        fell_back = true;
        realised = realise(act);
    }
    let per_app = realised.and_then(|()| {
        act.state(&names, activity::State::Finishing);
        todo.into_iter()
            .zip(shares)
            .map(|((id, app, existing), share)| finish_one(ctx, idx, id, app, existing, share))
            .collect::<Result<Vec<_>>>()
    });
    // The batch roots only bridged the realise and the apps' own roots.
    let _ = std::fs::remove_dir_all(&batch);
    drop(fetching); // syncs the store, drops the journal
    let per_app = per_app?;
    for id in &names {
        act.done(id);
    }

    let download = if fell_back {
        download_full
    } else {
        download_full - applied.full_bytes + applied.patch_bytes
    };
    Ok(json!({
        "ok": true,
        "release": idx.release,
        "apps": per_app,
        "download": download,
        "download_full": download_full,
        "pieces_new": missing.len(),
        "patches": applied,
        "fell_back": fell_back,
        "recovered": recovered,
        "seconds": t0.elapsed().as_secs_f64(),
    }))
}

/// After the realise: the app's own GC root (instant, all local now), the
/// previous version kept for rollback, the card, the desktop integration.
fn finish_one(
    ctx: &Ctx,
    idx: &Index,
    id: &str,
    app: &App,
    existing: Option<cards::Found>,
    (download_full, pieces_new): (u64, usize),
) -> Result<Value> {
    let p = &ctx.p;
    // The card was there when this was planned and is gone now: its owner
    // took the app out while it downloaded. Writing the card back would
    // install what they just removed.
    if let Some(f) = &existing
        && !f.file.exists()
    {
        return Ok(json!({ "id": id, "left": true }));
    }
    nix::realise(&app.out, &p.root(id))?;
    let (mut previous, mut previous_version, mut previous_release) =
        existing.as_ref().map_or((None, None, None), |f| {
            let c = &f.card;
            (
                c.previous.clone(),
                c.previous_version.clone(),
                c.previous_release.clone(),
            )
        });
    if let Some(f) = &existing
        && f.card.out != app.out
        && Path::new(&f.card.out).exists()
    {
        nix::realise(&f.card.out, &p.prev_root(id))?;
        previous = Some(f.card.out.clone());
        previous_version = Some(f.card.version.clone());
        previous_release = Some(f.card.release.clone());
    }
    let mut card = Card {
        kind: app.kind,
        channel: idx.channel.clone(),
        release: idx.release.clone(),
        version: app.version.clone(),
        out: app.out.clone(),
        exec: app.exec.clone(),
        desktop: app.desktop.clone(),
        icon: app.icon_path.clone(),
        bin: app.bin.clone(),
        previous,
        previous_version,
        previous_release,
        ..Card::new(id, &app.name)?
    };
    // The index was checked on load; the card's own checks run again here,
    // before anything is written from it.
    Card::parse(&card.to_toml()).with_context(|| format!("{id}: the index gave a bad card"))?;
    let integrated = integrate::integrate(p, &card, &ctx.eep)?;
    // The card carries its icon, so Files shows the app on the card itself.
    if let Some(icon) = &integrated.icon
        && let Ok(bytes) = std::fs::read(icon)
    {
        card.embed_icon(&icon.to_string_lossy(), &bytes);
    }
    let file = cards::save(p, &card, existing.as_ref().map(|f| f.file.as_path()))?;
    Ok(json!({
        "id": id,
        "version": card.version,
        "from": existing.map(|f| f.card.version),
        "out": card.out,
        "card": file,
        "download_full": download_full,
        "pieces_new": pieces_new,
        "integrated": integrated,
    }))
}

/// Remove apps. A found app (`sys-…`) is hidden; an app in its bundle is
/// taken out of `/Applications` by eep's helper (polkit asks first, and
/// when the person says no nothing changes); every other app's card goes
/// and it leaves the launcher at once (its disk is freed by `eep gc`).
pub fn remove(ctx: &Ctx, ids: &[String]) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let p = &ctx.p;
    let listed = cards::all(p).0;
    let bundle_of = |id: &str| listed.iter().find(|f| f.bundle && f.card.id == id);
    // the one root step first, for all of them: a person who says no to it
    // keeps every app as it was
    let bundles: Vec<String> = ids
        .iter()
        .filter(|id| bundle_of(id).is_some())
        .cloned()
        .collect();
    let helper = ctx.pm.remove(&bundles)?;
    let mut results = Vec::new();
    for id in ids {
        if id.starts_with(card::SYSTEM_PREFIX) {
            let find = state::config(p)?.find_apps;
            results.push(system::remove(p, id, find)?);
            continue;
        }
        // every card file for the app (a copy would bring it back otherwise)
        let mine: Vec<PathBuf> = listed
            .iter()
            .filter(|f| !f.bundle && f.card.id == *id)
            .map(|f| f.file.clone())
            .collect();
        for f in &mine {
            std::fs::remove_file(f).with_context(|| format!("removing {}", f.display()))?;
        }
        let mut r = integrate::forget(p, id)?;
        match bundle_of(id) {
            Some(b) => {
                r["card"] = json!(b.file);
                r["bundle"] = json!(true);
                r["removed"] = json!(
                    helper["removed"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == id.as_str()))
                );
                if let Some(why) = helper["kept"]
                    .as_array()
                    .and_then(|a| a.iter().find(|k| k["id"] == id.as_str()))
                {
                    r["kept"] = why["why"].clone();
                }
            }
            None => r["card"] = json!(mine.first()),
        }
        results.push(r);
    }
    Ok(one_or_many(results))
}
