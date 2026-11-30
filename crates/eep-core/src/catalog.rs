//! `catalog/apps.toml`: the hand-written list of apps eep offers.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::card::{valid_entry, valid_package, valid_repo};
use crate::valid_id;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Has a launcher entry.
    #[default]
    Gui,
    /// Command-line app: its programs go on PATH.
    Cli,
    /// Helper programs (driver checks and the like): on PATH, no launcher.
    Tool,
    /// Part of the system (the graphics driver); never shown as an app.
    System,
}

impl Kind {
    /// Whether the app's `bin/` programs get PATH shims.
    pub fn on_path(self) -> bool {
        matches!(self, Kind::Cli | Kind::Tool)
    }
}

/// Where eep takes an app from. One card, three ways to deliver it; the
/// catalog names the fastest one that has the app:
///
/// | | comes from | installed by | an update is |
/// |---|---|---|---|
/// | `arch` | the official Arch repositories | pacman (the system's libraries, the system's drivers) | the system's own upgrade |
/// | `appimage` | the app's own GitHub releases | eep, per user | the new file |
/// | `nix` | cache.nixos.org | Nix, per user | a binary patch |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Nix,
    Arch,
    Appimage,
}

impl Source {
    pub fn is_nix(&self) -> bool {
        *self == Source::Nix
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(default, skip_serializing_if = "Source::is_nix")]
    pub source: Source,
    /// nix: the nixpkgs attribute path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attr: String,
    /// arch: the package (official repositories).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pkg: Option<String>,
    /// appimage: GitHub `owner/name`; its newest release carries the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// appimage: a part of the file's name, when a release has several
    /// AppImages for this computer (`-addons`, a second edition).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    pub name: String,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<String>,
    /// Programs that go on PATH (cli and tool apps). Default: the main
    /// program only, so a package of 300 demos doesn't flood PATH and the
    /// launcher's search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<Vec<String>>,
}

pub type Catalog = BTreeMap<String, Entry>;

pub fn parse(text: &str) -> Result<Catalog> {
    let cat: Catalog = toml::from_str(text).context("catalog is not valid TOML")?;
    for (id, e) in &cat {
        if !valid_id(id) {
            bail!("catalog: bad app id {id:?} (a-z, 0-9, '-')");
        }
        if id.starts_with(crate::card::SYSTEM_PREFIX) {
            bail!("catalog: app id {id:?}: `sys-` is for apps found on the computer");
        }
        if e.name.trim().is_empty() {
            bail!("catalog: {id}: no name");
        }
        check_source(e).with_context(|| format!("catalog: {id}"))?;
        if let Some(b) = &e.bin
            && b.iter()
                .any(|x| x.is_empty() || x.contains('/') || x.starts_with('.'))
        {
            bail!("catalog: {id}: bin entries must be plain program names");
        }
        if let Some(d) = &e.desktop
            && !valid_entry(d)
        {
            bail!("catalog: {id}: desktop must be a bare *.desktop file name");
        }
    }
    Ok(cat)
}

/// Each source names its app its own way, and only that way: an entry
/// that says `attr` and `pkg` would be delivered by whichever the reader
/// guessed.
fn check_source(e: &Entry) -> Result<()> {
    let only = |what: &str, others: [bool; 3]| {
        if others.iter().any(|x| *x) {
            bail!("a {what} app takes no other source's fields");
        }
        Ok(())
    };
    match e.source {
        Source::Nix => {
            if e.attr.is_empty() || e.attr.contains(char::is_whitespace) {
                bail!("bad attr {:?}", e.attr);
            }
            only(
                "nix",
                [e.pkg.is_some(), e.repo.is_some(), e.asset.is_some()],
            )
        }
        Source::Arch => {
            if !e.pkg.as_deref().is_some_and(valid_package) {
                bail!("an arch app needs pkg = \"<package>\"");
            }
            if e.kind != Kind::Gui {
                bail!("an arch app is one with a launcher entry (kind gui)");
            }
            only(
                "arch",
                [!e.attr.is_empty(), e.repo.is_some(), e.asset.is_some()],
            )
        }
        Source::Appimage => {
            if !e.repo.as_deref().is_some_and(valid_repo) {
                bail!("an appimage app needs repo = \"owner/name\"");
            }
            if e.kind != Kind::Gui {
                bail!("an AppImage is an app with a window (kind gui)");
            }
            if e.asset
                .as_deref()
                .is_some_and(|a| a.is_empty() || a.contains(['/', ' ']))
            {
                bail!("asset is a part of the file's name");
            }
            only(
                "appimage",
                [!e.attr.is_empty(), e.pkg.is_some(), e.bin.is_some()],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_catalog() {
        let cat = parse(include_str!("../../../catalog/apps.toml")).expect("repo catalog parses");
        assert_eq!(cat["ripgrep"].kind, Kind::Cli);
        assert!(cat.values().any(|e| e.source == Source::Arch));
        assert!(cat.values().any(|e| e.source == Source::Appimage));
        assert!(cat.values().any(|e| e.source == Source::Nix));
    }

    #[test]
    fn rejects_bad() {
        assert!(parse("[Bad]\nattr='x'\nname='x'").is_err());
        assert!(parse("[a]\nattr='x'\nname='x'\nwat=1").is_err());
        assert!(parse("[a]\nattr='x'\nname='x'\ndesktop='../x.desktop'").is_err());
        assert!(parse("[a]\nattr='x'\nname='x'\nbin=['../sh']").is_err());
        assert!(parse("[a]\nname='x'").is_err(), "a nix app without attr");
    }

    #[test]
    fn sources() {
        let ok = "[gimp]\nsource='arch'\npkg='gimp'\nname='GIMP'\n\
                  [zen]\nsource='appimage'\nrepo='zen-browser/desktop'\nname='Zen'\nasset='x86_64'\n\
                  [rg]\nattr='ripgrep'\nname='ripgrep'\nkind='cli'\n";
        let cat = parse(ok).expect("parses");
        assert_eq!(cat["gimp"].source, Source::Arch);
        assert_eq!(cat["zen"].repo.as_deref(), Some("zen-browser/desktop"));
        assert_eq!(cat["rg"].source, Source::Nix);
        for bad in [
            "[a]\nsource='arch'\nname='x'",
            "[a]\nsource='arch'\npkg='--root=/x'\nname='x'",
            "[a]\nsource='arch'\npkg='gimp'\nattr='gimp'\nname='x'",
            "[a]\nsource='arch'\npkg='ripgrep'\nkind='cli'\nname='x'",
            "[a]\nsource='appimage'\nname='x'",
            "[a]\nsource='appimage'\nrepo='../../x'\nname='x'",
            "[a]\nsource='appimage'\nrepo='o/r'\npkg='x'\nname='x'",
            "[a]\nattr='x'\nrepo='o/r'\nname='x'",
            "[a]\nsource='flatpak'\nname='x'",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
