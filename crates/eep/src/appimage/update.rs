//! Newer versions of installed AppImage apps. For an app of eep's index
//! the index says (the builder asked GitHub once, for everybody); for any
//! other card with a `repo`, that repository's newest release says.

use std::path::PathBuf;

use eep_core::appimage::{self as image, Want};
use eep_core::card::Card;
use eep_core::http::Http;
use eep_core::index::{App, Index, Source};
use serde::{Deserialize, Serialize};

use crate::cards;
use crate::paths::{Paths, write_atomic};

/// A version of an AppImage app, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    pub id: String,
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub size: u64,
    /// The file's sha256, when the place it comes from says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl Latest {
    /// The app `id` as the index has it (`None` for an entry without a
    /// file: unavailable right now).
    pub fn listed(id: &str, app: &App) -> Option<Self> {
        (app.source == Source::Appimage && app.unavailable.is_none()).then_some(())?;
        Some(Self {
            id: id.to_owned(),
            version: app.version.clone(),
            url: app.url.clone()?,
            size: app.download,
            sha256: app.sha256.clone(),
        })
    }

    /// Whether this is another file than the one `card` was installed
    /// from: another address, or the same address with other bytes (a
    /// project that uploads every build under one `latest` tag).
    pub fn is_newer_than(&self, card: &Card) -> bool {
        if card.url.as_deref() != Some(self.url.as_str()) {
            return true;
        }
        matches!((&self.sha256, &card.sha256), (Some(new), Some(have)) if new != have)
    }
}

/// What the last check for newer AppImages found (`eep updates --count`
/// reads it: a badge must not go to the network).
fn updates_file(p: &Paths) -> PathBuf {
    p.cache.join("appimage-updates.json")
}

fn remembered(p: &Paths) -> Vec<Latest> {
    std::fs::read(updates_file(p))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn remember(p: &Paths, found: &[Latest]) {
    if let Ok(text) = serde_json::to_vec(found) {
        let _ = write_atomic(&updates_file(p), &text);
    }
}

/// What the index has for one installed card it lists, when that is newer.
fn listed_update(idx: &Index, c: &Card) -> Option<Latest> {
    let app = idx.app_from(&c.id, Source::Appimage)?;
    Latest::listed(&c.id, app).filter(|l| l.is_newer_than(c))
}

/// Bring what is remembered in line with the index, for the apps it lists
/// — no network, so a badge (`eep updates --count`) and `eep update` are
/// right the moment the index moved, not only after the next full check.
/// What was found for other cards (their own `repo`) stays as it was.
pub fn sync_listed(p: &Paths, idx: &Index) {
    let before = remembered(p);
    let mut now: Vec<Latest> = before
        .iter()
        .filter(|l| idx.app_from(&l.id, Source::Appimage).is_none())
        .cloned()
        .collect();
    now.extend(
        cards::all(p)
            .0
            .iter()
            .filter(|f| super::installed(p, f))
            .filter_map(|f| listed_update(idx, &f.card)),
    );
    if now != before {
        remember(p, &now);
    }
}

/// The newer versions known for installed AppImage apps, from the last
/// check — only those that still apply (the card has not moved since).
pub fn pending(p: &Paths, ids: &[String]) -> Vec<(cards::Found, Latest)> {
    remembered(p)
        .into_iter()
        .filter(|l| ids.is_empty() || ids.contains(&l.id))
        .filter_map(|l| {
            let f = cards::find(p, &l.id)?;
            (super::installed(p, &f) && l.is_newer_than(&f.card)).then_some((f, l))
        })
        .collect()
}

/// Find the newer version of every installed AppImage app and remember
/// the answers: from `idx` for the apps it lists (no network), from each
/// other card's `repo` (its newest release). An app that can't be asked
/// about now keeps what was known about it.
pub fn check_updates(p: &Paths, idx: Option<&Index>) -> Vec<(cards::Found, Latest)> {
    let http = Http::new();
    let before: Vec<Latest> = pending(p, &[]).into_iter().map(|(_, l)| l).collect();
    let mut found = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for f in cards::all(p).0 {
        let c = &f.card;
        // not an AppImage, or not installed yet (the watcher's); one app once
        if !super::installed(p, &f) || !seen.insert(c.id.clone()) {
            continue;
        }
        if let Some(idx) = idx
            && idx.app_from(&c.id, Source::Appimage).is_some()
        {
            found.extend(listed_update(idx, c));
            continue;
        }
        let Some(repo) = c.repo.as_deref() else {
            continue;
        };
        match latest_release(&http, repo, c) {
            Ok(Some(l)) if l.is_newer_than(c) => found.push(l),
            Ok(_) => {}
            Err(e) => {
                eprintln!("eep: {}: updates not checked: {e:#}", c.id);
                found.extend(before.iter().filter(|l| l.id == c.id).cloned());
            }
        }
    }
    remember(p, &found);
    pending(p, &[])
}

/// The AppImage for this computer in the newest release of `repo`: the
/// same flavour as the file installed now.
fn latest_release(http: &Http, repo: &str, c: &Card) -> anyhow::Result<Option<Latest>> {
    let have = c.url.as_deref().and_then(|u| u.rsplit('/').next());
    let want = Want {
        arch: std::env::consts::ARCH,
        have,
        asset: None,
    };
    Ok(image::latest(http, repo, &want, None)?.map(|r| Latest {
        id: c.id.clone(),
        version: r.version,
        url: r.url,
        size: r.size,
        sha256: r.sha256,
    }))
}
