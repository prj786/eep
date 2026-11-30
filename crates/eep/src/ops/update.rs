//! Moving installed apps to the index's version, and back.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::install::install_many;
use super::query::pending_updates;
use super::{Ctx, Fetch};
use crate::activity::Activity;
use crate::appimage::bundle;
use crate::{appimage, cards, integrate, nix, state};

pub fn update(ctx: &Ctx, ids: &[String], fetch: Fetch) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let mut act = Activity::new(&ctx.p);
    let idx = state::load_index(&ctx.p)?;
    let asked = ids;
    let ids: Vec<String> = pending_updates(&ctx.p, &idx, ids)
        .into_iter()
        .map(|(c, _)| c.id)
        .collect();
    appimage::sync_listed(&ctx.p, &idx);
    let images = appimage::pending(&ctx.p, asked);
    let mut v = install_many(ctx, &idx, &ids, fetch, &mut act, &|| false)?;
    // AppImages after: each is one download into its bundle (an app eep
    // 0.4 unpacked for this user moves into one); one that fails leaves the
    // app as it was and does not stop the others. An app of Arch's
    // repositories is never here: the system's own upgrade moves it.
    let mut failed = Vec::new();
    let mut moved = Vec::new();
    for (f, l) in images {
        match bundle::update(ctx, &f, &l, &mut act) {
            Ok(one) => moved.push(one),
            Err(e) => failed.push(json!({
                "id": f.card.id, "name": f.card.name, "error": format!("{e:#}"),
            })),
        }
    }
    if let Some(o) = v.as_object_mut()
        && let Some(mut apps) = o.remove("apps")
    {
        if let Some(a) = apps.as_array_mut() {
            a.extend(moved);
        }
        o.insert("updated".into(), apps);
        if !failed.is_empty() {
            o.insert("failed".into(), json!(failed));
        }
    }
    Ok(v)
}

pub fn rollback(ctx: &Ctx, id: &str) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let p = &ctx.p;
    let f = cards::find(p, id).with_context(|| format!("{id} is not installed"))?;
    if f.card.is_arch() {
        bail!(
            "{} is from the system's repositories: the system's own upgrade updates it",
            f.card.name
        );
    }
    if f.card.is_system() {
        bail!(
            "{} is not an eep app: its own package manager updates it",
            f.card.name
        );
    }
    if f.card.is_appimage() {
        bail!(
            "{} is an AppImage: no previous version is kept",
            f.card.name
        );
    }
    let mut card = f.card;
    let prev = card
        .previous
        .clone()
        .with_context(|| format!("{id} has no previous version"))?;
    if !Path::new(&prev).exists() {
        bail!("{id}'s previous version was already collected");
    }
    nix::realise(&prev, &p.root(id))?;
    nix::realise(&card.out, &p.prev_root(id))?;
    // Current ⇄ previous: store path, version and release travel together.
    std::mem::swap(&mut card.out, card.previous.get_or_insert_default());
    // a card from before eep kept these may lack them: keep what it has
    if let Some(v) = card.previous_version.as_mut() {
        std::mem::swap(&mut card.version, v);
    }
    if let Some(r) = card.previous_release.as_mut() {
        std::mem::swap(&mut card.release, r);
    }
    cards::save(p, &card, Some(&f.file))?;
    let integrated = integrate::integrate(p, &card, &ctx.eep)?;
    Ok(json!({
        "ok": true, "id": id, "version": card.version, "release": card.release,
        "out": card.out, "integrated": integrated,
    }))
}
