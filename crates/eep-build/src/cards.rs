//! `eep-build cards --release R`: a ready-to-install card per app
//! (`dist/<R>/cards/<Name>.eep`, icon inside) and `dist/<R>/catalog.json`
//! for Komble and the website. Putting such a card into /Applications —
//! from a download, from Komble — is installing the app, whichever way
//! the app comes (the Nix cache, pacman, an AppImage).

use std::path::Path;

use anyhow::{Context, Result};
use eep_core::card::{self, Card};
use eep_core::catalog::Kind;
use eep_core::index::{App, Index, Source};
use serde_json::{Value, json};

use crate::util::write_atomic;

pub fn run(dist: &Path, release: &str) -> Result<Value> {
    let dir = dist.join(release);
    let idx: Index = serde_json::from_slice(
        &std::fs::read(dir.join("index.json")).context("build the index first")?,
    )?;
    let made = card::datetime(&idx.released)?;
    let cards_dir = dir.join("cards");
    if cards_dir.exists() {
        std::fs::remove_dir_all(&cards_dir)?; // only eep-build's own output
    }
    let mut apps = Vec::new();
    for (id, app) in &idx.apps {
        if app.unavailable.is_some() || matches!(app.kind, Kind::Tool | Kind::System) {
            continue;
        }
        let Some(mut c) = card_of(&idx, id, app, made) else {
            continue;
        };
        if let Some(icon) = &app.icon
            && let Ok(bytes) = std::fs::read(dir.join(icon))
        {
            c.embed_icon(icon, &bytes);
        }
        // what a client would refuse must never be published
        Card::parse(&c.to_toml()).with_context(|| format!("{id}: a bad card"))?;
        let file = c.file_name();
        write_atomic(&cards_dir.join(&file), c.to_toml().as_bytes())?;
        apps.push(json!({
            "id": id, "name": app.name, "kind": app.kind, "version": app.version,
            "source": app.source, "package": app.package,
            "description": app.description, "homepage": app.homepage,
            "download": app.download, "disk": app.disk,
            "icon": app.icon, "card": format!("cards/{file}"),
        }));
    }
    apps.sort_by_key(|a| a["name"].as_str().unwrap_or_default().to_lowercase());
    let catalog = json!({
        "eep_catalog": 0, "channel": idx.channel, "release": idx.release,
        "released": idx.released, "apps": apps,
    });
    write_atomic(
        &dir.join("catalog.json"),
        serde_json::to_string_pretty(&catalog)?.as_bytes(),
    )?;
    Ok(
        json!({ "ok": true, "release": idx.release, "cards": catalog["apps"].as_array().map_or(0, Vec::len), "catalog": dir.join("catalog.json") }),
    )
}

/// The card that installs `app` when it lands in `/Applications`: each
/// source's own kind (docs/CARD.md).
fn card_of(idx: &Index, id: &str, app: &App, made: toml::value::Datetime) -> Option<Card> {
    Some(match app.source {
        Source::Nix => Card {
            kind: app.kind,
            channel: idx.channel.clone(),
            release: idx.release.clone(),
            version: app.version.clone(),
            out: app.out.clone(),
            exec: app.exec.clone(),
            desktop: app.desktop.clone(),
            icon: app.icon_path.clone(),
            bin: app.bin.clone(),
            ..Card::blank(id, &app.name, made)
        },
        // where the file comes from; eep fills in the rest once it is here
        Source::Appimage => Card {
            source: card::Source::Appimage,
            url: Some(app.url.clone()?),
            sha256: app.sha256.clone(),
            size: Some(app.download).filter(|s| *s > 0),
            repo: app.repo.clone(),
            version: app.version.clone(),
            ..Card::blank(id, &app.name, made)
        },
        // the package and its launcher entry: eep installs the app into its
        // folder in /Applications, as the index has it on that day
        Source::Arch => Card {
            kind: app.kind,
            source: card::Source::Arch,
            entry: Some(app.entry.clone()?),
            package: Some(app.package.clone()?),
            version: app.version.clone(),
            ..Card::blank(id, &app.name, made)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_of_the_repositories_gets_a_card_of_its_own_kind() {
        let idx: Index = serde_json::from_value(json!({
            "eep_index": 1, "channel": "nixos-unstable", "release": "r", "rev": "x",
            "released": "2026-11-30T00:00:00Z", "pieces": {},
            "system": { "driver": [], "driver_closure": [] },
            "apps": { "gimp": {
                "name": "GIMP", "kind": "gui", "source": "arch", "package": "gimp",
                "entry": "org.gimp.GIMP.desktop", "version": "3.2.8-1"
            }},
        }))
        .expect("index");
        let made = card::datetime(&idx.released).expect("date");
        let c = card_of(&idx, "gimp", &idx.apps["gimp"], made).expect("a card");
        // the catalog's id, not a found app's `sys-…`
        assert_eq!((c.id.as_str(), c.source), ("gimp", card::Source::Arch));
        assert_eq!(c.package.as_deref(), Some("gimp"));
        assert_eq!(c.entry.as_deref(), Some("org.gimp.GIMP.desktop"));
        assert_eq!(c.version, "3.2.8-1");
        assert!(c.from.is_none());
        // what a client would refuse is never published
        let back = Card::parse(&c.to_toml()).expect("a good card");
        assert!(back.is_arch());
    }
}
