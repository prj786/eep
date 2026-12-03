//! Bringing what eep keeps in line with the apps folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use eep_core::card::Card;
use eep_core::index::{Index, Source};
use serde_json::{Value, json};

use super::gc::clean_stale_roots;
use super::install::install_many;
use super::{Ctx, Fetch, asks, ready};
use crate::activity::{self, Activity};
use crate::appimage::bundle;
use crate::paths::{Paths, write_atomic};
use crate::{appimage, archive, cards, integrate, journal, nix, pacman, state, system};

/// How old the index may be for an install that starts now without asking
/// the server first (a card downloaded a minute ago may be of a newer
/// release than the index held).
const INDEX_FRESH: Duration = Duration::from_secs(10 * 60);

/// Bring everything eep keeps in line with the cards: fetch and root what
/// a card names, (re)build its launcher entry, icon and shims, and drop the
/// leftovers of apps whose card is gone. What a person dropped into the
/// folder to ask for an app (a card, an AppImage file) goes to eep's helper,
/// which puts the app into its bundle. `full` redoes every app (`eep
/// repair`); otherwise only apps that differ are touched (`eep watch`).
///
/// One app failing never stops the others: it is listed under `failed`
/// (and in the activity file while this eep lives), and tried again by the
/// next pass.
pub fn reconcile(ctx: &Ctx, full: bool) -> Result<Value> {
    pass(ctx, full, &mut Activity::new(&ctx.p), true)
}

/// [`reconcile`] for a caller that lives on (`eep watch`): `act` keeps
/// saying which apps could not be fetched until they are tried again.
/// Nobody asked for this pass: what a person said no to (a password
/// dialog) is not asked again here.
pub fn reconcile_with(ctx: &Ctx, full: bool, act: &mut Activity) -> Result<Value> {
    pass(ctx, full, act, false)
}

fn pass(ctx: &Ctx, full: bool, act: &mut Activity, asked: bool) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let p = &ctx.p;
    let find = state::config(p).map_or(true, |c| c.find_apps);
    // Found apps first: it is quick (no download), so the cards of every
    // app on the computer are there before a slow fetch below starts.
    let found = match system::pass(p, find) {
        Ok(r) => json!(r),
        Err(e) => json!({ "error": format!("{e:#}") }),
    };
    let mut touched: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let recovered = journal::recover(p)?;
    clean_stale_roots(p);
    // What a person put into the folder to ask for an app: AppImage files,
    // and cards of apps that live in /Applications. Each becomes its bundle.
    let dropped = bundle::dropped(ctx, act);
    touched.extend(
        dropped
            .made
            .iter()
            .map(|a| json!({ "id": a["id"], "adopted": true, "card": a["card"] })),
    );
    failed.extend(dropped.failed);
    // and archives (`Antigravity.tar.gz`): each becomes an app
    let archives = archive::dropped(ctx, act);
    touched.extend(
        archives
            .made
            .iter()
            .map(|a| json!({ "id": a["id"], "adopted": true, "card": a["card"] })),
    );
    failed.extend(archives.failed);
    let mut asked_for = requests(ctx, act, asked, &mut touched, &mut failed);
    asked_for.held.extend(dropped.held);
    asked_for.held.extend(archives.held);

    let launchers = integrate::launcher_owners(p);
    let cards::Listing {
        good,
        bad,
        kept,
        sure,
    } = cards::listing(p);
    // a card that doesn't parse still keeps its app
    let mut ids: BTreeSet<String> = kept;
    let mut work: Vec<&cards::Found> = Vec::new();
    let mut images: Vec<&cards::Found> = Vec::new();
    for f in &good {
        let c = &f.card;
        // a bundle needs nothing of this user's, and a card that asks for
        // an app was seen to above: neither keeps leftovers of its id here
        // (an old launcher entry would come before the bundle's)
        if f.bundle || c.is_system() || asks(p, f) || !ids.insert(c.id.clone()) {
            continue; // (a second card for the same app: the first one counts)
        }
        if full || !ready(p, f) || !integrated(p, c, &launchers) {
            if c.is_appimage() {
                images.push(f);
            } else {
                work.push(f);
            }
        }
    }
    // Which of them are in the store already (a card back from the Trash,
    // a repair) and which have to be fetched: one Nix call for all. When
    // Nix doesn't answer nothing is known, so nothing is touched: guessing
    // "not here" would move an app that IS here to the index's version.
    let outs: Vec<String> = work.iter().map(|f| f.card.out.clone()).collect();
    let absent: BTreeSet<String> = match nix::invalid(&outs) {
        Ok(absent) => absent,
        Err(e) => {
            for f in work.drain(..) {
                failed.push(json!({
                    "id": f.card.id, "name": f.card.name, "error": format!("{e:#}"),
                }));
            }
            BTreeSet::new()
        }
    };
    let (fetch, here): (Vec<&cards::Found>, Vec<&cards::Found>) =
        work.into_iter().partition(|f| absent.contains(&f.card.out));
    // what was said about an app that is fine now, or gone, no longer holds
    act.keep_only(
        &fetch
            .iter()
            .chain(&images)
            .map(|f| f.card.id.as_str())
            .chain(asked_for.said.iter().map(String::as_str))
            .collect(),
    );

    for f in here {
        match settle(ctx, f) {
            Ok(()) => touched.push(json!({ "id": f.card.id, "fetched": false })),
            Err(e) => failed.push(json!({
                "id": f.card.id, "name": f.card.name, "error": format!("{e:#}"),
            })),
        }
    }
    if !fetch.is_empty() {
        fetch_cards(ctx, &fetch, act, &mut touched, &mut failed);
    }
    // AppImages eep 0.4 unpacked for this user: a card back from the Trash
    // finds its app still there, and nothing is downloaded.
    for f in images {
        match appimage::restore(ctx, f) {
            Ok(_) => {
                act.done(&f.card.id);
                touched.push(json!({ "id": f.card.id, "fetched": false }));
            }
            Err(e) => give_up(act, &mut failed, f, &e),
        }
    }
    // Only a sure listing may forget: a moved or unreadable apps folder, or
    // a card whose id can't be read, must never uninstall anything.
    let mut forgotten = Vec::new();
    if sure {
        for id in integrate::known_ids(p).difference(&ids) {
            forgotten.push(integrate::forget(p, id)?);
        }
    }
    let bad: Vec<Value> = bad
        .into_iter()
        .map(|(f, e)| json!({ "card": f, "error": e }))
        .collect();
    Ok(json!({
        "ok": true, "apps": touched, "failed": failed, "forgotten": forgotten,
        "bad_cards": bad, "recovered": recovered, "found": found, "sure": sure,
        "held": asked_for.held,
    }))
}

/// What became of the cards that ask for an app.
#[derive(Debug, Default)]
struct Asked {
    /// Ids the activity file still says something about (failed, held).
    said: Vec<String>,
    /// Waiting for the person, not tried again by itself: `{id, name, error}`.
    held: Vec<Value>,
}

/// Cards that ask for an app that lives in `/Applications` — one of Arch's
/// repositories, an AppImage — came from another computer, a website, a
/// store, or a person who put them there: the app is installed as the
/// index has that id today (never what the card names when the index lists
/// it; an AppImage it does not list comes from the card's own address),
/// through eep's helper, which asks for an administrator's password. The
/// card goes once the app is in its bundle. An app of Arch's repositories
/// that eep does not offer stays what it was: a card for an app that is
/// not here.
///
/// The person can say no (close the dialog). That card is then held: the
/// watcher does not ask again by itself; `eep add`, `eep open` or a click
/// on the card (`asked`) does.
fn requests(
    ctx: &Ctx,
    act: &mut Activity,
    asked: bool,
    touched: &mut Vec<Value>,
    failed: &mut Vec<Value>,
) -> Asked {
    let p = &ctx.p;
    let mut out = Asked::default();
    let listed = cards::listing(p).good;
    let mut seen = BTreeSet::new();
    let wanted: Vec<&cards::Found> = listed
        .iter()
        .filter(|f| asks(p, f) && seen.insert(f.card.id.clone()))
        .collect();
    let before = pacman::declined(p);
    // a card that left takes its "no" with it; being asked starts over
    let mut declined: BTreeSet<String> = before
        .iter()
        .filter(|id| !asked && wanted.iter().any(|f| f.card.id == **id))
        .cloned()
        .collect();
    let mut index: Option<Option<Index>> = None;
    for f in wanted {
        let c = &f.card;
        // the app is here already (in its bundle, or unpacked for this
        // user by eep 0.4): the card that asked for it has done its part
        if listed
            .iter()
            .any(|o| o.card.id == c.id && !asks(p, o) && o.card.source == c.source)
        {
            cards::remove_request(&f.file);
            continue;
        }
        let hold = |act: &mut Activity, out: &mut Asked, why: &str| {
            let error = format!("{why}: open its card to try again");
            act.begin([activity::New {
                id: &c.id,
                name: &c.name,
                card: Some(&f.file),
                what: activity::What::Install,
            }]);
            act.fail(&c.id, &error);
            out.said.push(c.id.clone());
            out.held
                .push(json!({ "id": c.id, "name": c.name, "error": error }));
        };
        if declined.contains(&c.id) {
            hold(
                act,
                &mut out,
                "it was not installed (a password, or pacman, said no)",
            );
            continue;
        }
        let idx = index.get_or_insert_with(|| current_index(p)).as_ref();
        let stop = || !f.file.exists();
        let done = if c.is_arch() {
            let Some(app) = idx
                .and_then(|i| i.app_from(&c.id, Source::Arch))
                .filter(|a| a.unavailable.is_none())
            else {
                continue; // not offered: only what the catalog has goes to pacman
            };
            let icon = idx.and_then(|i| {
                app.icon
                    .as_ref()
                    .map(|rel| state::icon_cache(p, &i.release, rel))
            });
            let wanted = pacman::Wanted {
                id: &c.id,
                name: &app.name,
                package: app.package.as_deref().unwrap_or_default(),
                entry: app.entry.as_deref(),
                kind: app.kind,
                icon: icon.as_deref(),
                card: Some(&f.file),
            };
            pacman::install(p, &ctx.pm, &wanted, act, &stop)
        } else {
            let listed = idx
                .and_then(|i| i.app_from(&c.id, Source::Appimage))
                .and_then(|a| appimage::Latest::listed(&c.id, a).map(|l| (a, l)));
            let (url, sha256, version, repo, name) = match &listed {
                Some((a, l)) => (
                    Some(l.url.as_str()),
                    l.sha256.as_deref(),
                    &l.version,
                    a.repo.as_deref(),
                    &a.name,
                ),
                None => (
                    c.url.as_deref(),
                    c.sha256.as_deref(),
                    &c.version,
                    c.repo.as_deref(),
                    &c.name,
                ),
            };
            match url {
                Some(url) => {
                    let want = bundle::Want {
                        get: bundle::Get::Url { url, sha256 },
                        id: Some(&c.id),
                        name: Some(name),
                        version: Some(version),
                        repo,
                        icon: None,
                        card: Some(&f.file),
                    };
                    bundle::adopt(ctx, &want, act, &stop)
                        .map(|a| json!({ "id": a.id, "card": a.bundle }))
                }
                None => Err(anyhow::anyhow!(
                    "{} was made from a file on another computer: there is nothing to download",
                    c.name
                )),
            }
        };
        match done {
            Ok(r) => {
                // (the helper may have put the bundle at the card's own name)
                cards::remove_request(&f.file);
                act.done(&c.id);
                touched.push(json!({
                    "id": c.id, "fetched": true, "card": r["card"],
                    "already": r["already"], "version": r["version"],
                }));
            }
            Err(e) if pacman::needs_the_person(&e) => {
                declined.insert(c.id.clone());
                hold(act, &mut out, &format!("{e:#}"));
            }
            Err(e) => {
                give_up(act, failed, f, &e);
                out.said.push(c.id.clone());
            }
        }
    }
    if declined != before {
        pacman::set_declined(p, &declined);
    }
    out
}

/// An app whose store path is here already: keep it (the root, instant),
/// make it part of the desktop, and give a card from before icons
/// travelled inside them its icon.
fn settle(ctx: &Ctx, f: &cards::Found) -> Result<()> {
    let (p, c) = (&ctx.p, &f.card);
    nix::realise(&c.out, &p.root(&c.id))?;
    finish_card(ctx, f)
}

/// After the fetch of a card installed as it is named: the previous
/// version's root, the launcher entry and shims, the card's icon.
fn finish_card(ctx: &Ctx, f: &cards::Found) -> Result<()> {
    let (p, c) = (&ctx.p, &f.card);
    if let Some(prev) = &c.previous
        && Path::new(prev).exists()
        && p.prev_root(&c.id).symlink_metadata().is_err()
    {
        nix::realise(prev, &p.prev_root(&c.id))?;
    }
    let integrated = integrate::integrate(p, c, &ctx.eep)?;
    if c.icon_data.is_none()
        && let Some(icon) = &integrated.icon
        && let Ok(bytes) = std::fs::read(icon)
    {
        let mut with_icon = c.clone();
        with_icon.embed_icon(&icon.to_string_lossy(), &bytes);
        if with_icon.icon_data.is_some() {
            cards::save(p, &with_icon, Some(&f.file))?;
        }
    }
    Ok(())
}

/// Fetch the apps of cards whose store path is not here yet (a card that
/// arrived in `~/Applications`). An app the index knows is installed as
/// the index has it today — the current version, with update patches,
/// never the store paths a card from elsewhere names (as `eep open` does)
/// — and its card is rewritten to say so. An app the index doesn't have
/// (another channel, a retired app) is fetched exactly as its card names
/// it. A card that leaves while its app is fetched stops the fetch.
fn fetch_cards(
    ctx: &Ctx,
    cards: &[&cards::Found],
    act: &mut Activity,
    touched: &mut Vec<Value>,
    failed: &mut Vec<Value>,
) {
    let p = &ctx.p;
    act.begin(cards.iter().map(|f| activity::New {
        id: &f.card.id,
        name: &f.card.name,
        card: Some(&f.file),
        what: activity::What::Install,
    }));
    let idx = current_index(p);
    let (by_index, as_named): (Vec<&cards::Found>, Vec<&cards::Found>) =
        cards.iter().copied().partition(|f| {
            idx.as_ref()
                .and_then(|i| i.app_from(&f.card.id, Source::Nix))
                .is_some_and(|a| a.unavailable.is_none())
        });
    if let Some(idx) = &idx
        && !by_index.is_empty()
    {
        // Together first: Nix keeps every download slot busy across apps.
        let mut groups = vec![by_index];
        while let Some(group) = groups.pop() {
            let ids: Vec<String> = group.iter().map(|f| f.card.id.clone()).collect();
            let left = || group.iter().all(|f| !f.file.exists());
            match install_many(ctx, idx, &ids, Fetch::default(), act, &left) {
                Ok(_) => touched.extend(ids.iter().map(|id| json!({ "id": id, "fetched": true }))),
                // one of several failed: each alone, so the others still land
                Err(_) if group.len() > 1 && !left() => {
                    groups.extend(group.iter().map(|f| vec![*f]));
                }
                Err(e) => group.iter().for_each(|f| give_up(act, failed, f, &e)),
            }
        }
    }
    for f in as_named {
        let c = &f.card;
        let id = [c.id.as_str()];
        act.state(&id, activity::State::Downloading);
        // One crash journal per fetch (install_many keeps its own above: a
        // journal around both would look like a crash to the inner one).
        let fetched = journal::begin(p, "repair").and_then(|fetching| {
            let r = nix::realise_watched(&[&c.out], &p.root(&c.id), &mut |progress| {
                act.progress(&id, progress);
                f.file.exists()
            });
            drop(fetching); // syncs the store, drops the journal
            r
        });
        let fetched = fetched.and_then(|()| {
            // its card left while the last piece came in: not written back
            if !f.file.exists() {
                bail!("stopped");
            }
            act.state(&id, activity::State::Finishing);
            finish_card(ctx, f)
        });
        match fetched {
            Ok(()) => {
                act.done(&c.id);
                touched.push(json!({ "id": c.id, "fetched": true }));
            }
            Err(e) => give_up(act, failed, f, &e),
        }
    }
}

/// The fetch of `f`'s app ended without it: say why — unless its card left
/// meanwhile (that stopped the fetch; nothing failed).
fn give_up(act: &mut Activity, failed: &mut Vec<Value>, f: &cards::Found, e: &anyhow::Error) {
    if !f.file.exists() {
        act.done(&f.card.id);
        return;
    }
    let error = format!("{e:#}");
    act.fail(&f.card.id, &error);
    failed.push(json!({ "id": f.card.id, "name": f.card.name, "error": error }));
}

/// The index for an install that starts now: checked with the server when
/// the last check is a while ago, else as held. `None` when there is none
/// and none can be had (offline on a first run).
fn current_index(p: &Paths) -> Option<Index> {
    if state::index_checked(p).is_none_or(|age| age > INDEX_FRESH)
        && let Err(e) = state::update_index(p)
    {
        eprintln!("eep: the index was not checked: {e:#}");
    }
    state::load_index(p).ok()
}

/// What a file manager's "Install" does: put the card into the apps folder
/// when it is elsewhere — a move, the download is not left behind — and
/// install its app. The app is not started (`eep open` does that). With the
/// card in the folder already it is "try again". An AppImage file goes
/// into its bundle, and the file goes (it became the app).
pub fn add(ctx: &Ctx, file: &Path, program: Option<&str>) -> Result<Value> {
    let p = &ctx.p;
    if file
        .file_name()
        .is_some_and(|n| archive::is_archive_name(&n.to_string_lossy()))
    {
        let _lock = state::lock(p)?;
        return archive::add(ctx, file, program, &mut Activity::new(p));
    }
    if program.is_some() {
        bail!("--program is for an archive (.tar.gz, .zip…)");
    }
    if file
        .file_name()
        .is_some_and(|n| appimage::is_appimage_name(&n.to_string_lossy()))
    {
        let _lock = state::lock(p)?;
        let a = bundle::adopt_file(ctx, file, &mut Activity::new(p))?;
        return Ok(json!({
            "ok": true, "id": a.id, "name": a.name, "version": a.version,
            "card": a.bundle, "bundle": true, "moved": true,
        }));
    }
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let card = Card::parse(&text)?;
    let mut moved = None;
    if !cards::in_apps(p, file) && cards::find(p, &card.id).is_none() {
        std::fs::create_dir_all(&p.apps)?;
        let target = cards::free_name(p, &card)?;
        write_atomic(&target, text.as_bytes()).context("moving the card into Applications")?;
        // best effort: the folder it came from may be read-only
        let _ = std::fs::remove_file(file);
        moved = Some(target);
    }
    let r = reconcile(ctx, false)?;
    let now = cards::find(p, &card.id);
    if let Some(f) = now.as_ref().filter(|f| ready(p, f)) {
        return Ok(json!({
            "ok": true, "id": f.card.id, "name": f.card.name, "version": f.card.version,
            "card": f.file, "bundle": f.bundle, "moved": moved.is_some(),
        }));
    }
    let of = |list: &str| {
        r[list]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["id"] == card.id.as_str()))
            .cloned()
    };
    // pacman had the app itself: its found card stands for it
    if let Some(done) = of("apps").filter(|d| d["already"] == "pacman") {
        return Ok(json!({
            "ok": true, "id": card.id, "name": card.name, "already": "pacman",
            "version": done["version"], "moved": moved.is_some(),
        }));
    }
    // why not: what the pass said about it (it failed, or the person said no)
    let failed = of("failed");
    let held = of("held");
    let said = failed.as_ref().or(held.as_ref());
    let nothing = |why: String| {
        // no dead card
        if let Some(target) = &moved {
            let _ = std::fs::remove_file(target);
        }
        Err(anyhow::anyhow!(why))
    };
    if said.is_none() && card.is_system() {
        // another computer's app that this one doesn't have
        return nothing(format!(
            "{} is not on this computer (it came from another one)",
            card.name
        ));
    }
    if said.is_none() && card.is_arch() && now.as_ref().is_some_and(|f| !f.bundle) {
        return nothing(format!(
            "eep does not offer {} (no app {:?} of Arch's repositories in its index)",
            card.name, card.id
        ));
    }
    let why = said
        .and_then(|x| x["error"].as_str())
        .unwrap_or(if now.is_some() {
            "it could not be installed"
        } else {
            "stopped: its card left the apps folder"
        });
    Ok(json!({
        "ok": false, "error": why, "id": card.id, "name": card.name,
        "card": now.map(|f| f.file),
    }))
}

/// Whether the app's launcher entry and shims are in place.
fn integrated(
    p: &Paths,
    c: &Card,
    launchers: &std::collections::BTreeMap<String, Vec<PathBuf>>,
) -> bool {
    if c.is_appimage() {
        // every AppImage gets a launcher entry (one of eep's when it has none)
        return launchers.contains_key(&c.id);
    }
    (c.desktop.is_none() || launchers.contains_key(&c.id))
        && c.bin
            .iter()
            .all(|b| p.bin().join(b).symlink_metadata().is_ok())
}
