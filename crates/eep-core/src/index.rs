//! `index.json`: the apps eep offers right now, precomputed by `eep-build
//! index` so the client never evaluates Nix, never asks GitHub about every
//! app, and never guesses a package's launcher entry. Named after the
//! nixpkgs release its Nix apps come from; apps of the other sources (see
//! [`Source`]) ride along and are refreshed with every publish.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::card::{
    SYSTEM_PREFIX, inside, valid_entry, valid_package, valid_repo, valid_sha256, valid_url,
};
use crate::{StorePath, valid_id};

pub use crate::catalog::{Kind, Source};

/// 1 (eep 0.5): apps of three sources. 0 had Nix apps only; a 0 index
/// reads as a 1 index whose apps are all `source = "nix"`.
pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Index {
    /// Format version ([`VERSION`]).
    pub eep_index: u32,
    pub channel: String,
    /// `nixos-26.11pre1125864.2786a2a72088`
    pub release: String,
    /// nixpkgs git revision.
    pub rev: String,
    /// When the release was published (RFC 3339). Also how clients order
    /// indexes: there is no build timestamp, so rebuilding an index for the
    /// same release and catalog gives byte-identical output.
    pub released: String,
    pub apps: BTreeMap<String, App>,
    /// Every piece any app (or the driver) needs, by base name.
    pub pieces: BTreeMap<String, Piece>,
    pub system: System,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct App {
    pub name: String,
    pub kind: Kind,
    /// Where the app comes from; what else is set follows from it.
    #[serde(default, skip_serializing_if = "Source::is_nix")]
    pub source: Source,
    /// nix: the nixpkgs attribute.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    /// Set when the app can't be installed right now (unfree, failed to
    /// evaluate, a piece missing from the cache, no file in the newest
    /// release). Everything below may then be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// nix: `/nix/store/<hash>-firefox-160.0.1`
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub out: String,
    /// nix: main program, relative to `out` (`bin/firefox`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<String>,
    /// nix: programs in `out/bin` that get PATH shims (cli and tool kinds).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bin: Vec<String>,
    /// nix: launcher entry, relative to `out` (`share/applications/firefox.desktop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<String>,
    /// Icon published next to the index (`icons/firefox.png`), for showing
    /// the app before it's installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// nix: the same icon inside the app, relative to `out`; installs copy
    /// it from the local store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// nix: base names of every piece the app needs, itself included, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closure: Vec<String>,
    /// arch: the pacman package. Which version, and which other packages
    /// come with it, is this computer's to say (its own package lists):
    /// an app from the system's repositories always matches the system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// arch: the app's launcher entry, a desktop file id (`gimp.desktop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// appimage: the file (`https://…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// appimage: the file's sha256, when the place it comes from says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// appimage: GitHub `owner/name` whose releases carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Compressed bytes of a first install: the whole closure (nix), the
    /// file (appimage), the package itself without what it depends on (arch).
    #[serde(default)]
    pub download: u64,
    /// Unpacked bytes, counted the same way (0: not known).
    #[serde(default)]
    pub disk: u64,
}

impl App {
    pub fn is_nix(&self) -> bool {
        self.source == Source::Nix
    }

    fn validate(&self) -> Result<()> {
        if let Some(i) = &self.icon
            && !valid_rel(i)
        {
            bail!("strange icon {i:?}");
        }
        match self.source {
            Source::Nix => self.validate_nix(),
            Source::Arch => {
                self.no_store_paths()?;
                if !self.package.as_deref().is_some_and(valid_package) {
                    bail!("an arch app needs a package name");
                }
                if self.entry.as_deref().is_some_and(|e| !valid_entry(e)) {
                    bail!("bad launcher entry {:?}", self.entry);
                }
                if self.entry.is_none() && self.unavailable.is_none() {
                    bail!("an arch app needs its launcher entry");
                }
                if self.url.is_some() || self.sha256.is_some() || self.repo.is_some() {
                    bail!("an arch app names no download");
                }
                Ok(())
            }
            Source::Appimage => {
                self.no_store_paths()?;
                if self.url.as_deref().is_some_and(|u| !valid_url(u)) {
                    bail!("an AppImage's url must be one https:// address");
                }
                if self.url.is_none() && self.unavailable.is_none() {
                    bail!("an AppImage app needs its url");
                }
                if self.sha256.as_deref().is_some_and(|h| !valid_sha256(h)) {
                    bail!("an AppImage's sha256 must be 64 hex digits");
                }
                if self.repo.as_deref().is_some_and(|r| !valid_repo(r)) {
                    bail!("an AppImage's repo must be owner/name");
                }
                if self.package.is_some() || self.entry.is_some() {
                    bail!("an AppImage app names no package");
                }
                Ok(())
            }
        }
    }

    /// Only a Nix app names store paths and paths inside them.
    fn no_store_paths(&self) -> Result<()> {
        if !self.out.is_empty()
            || !self.closure.is_empty()
            || !self.bin.is_empty()
            || self.exec.is_some()
            || self.desktop.is_some()
            || self.icon_path.is_some()
        {
            bail!("only a Nix app names store paths");
        }
        Ok(())
    }

    fn validate_nix(&self) -> Result<()> {
        if self.package.is_some()
            || self.entry.is_some()
            || self.url.is_some()
            || self.sha256.is_some()
            || self.repo.is_some()
        {
            bail!("a Nix app names no package and no download");
        }
        if !self.out.is_empty() {
            StorePath::from_absolute(&self.out).context("out")?;
        }
        for b in &self.closure {
            StorePath::from_base_name(b).context("closure")?;
        }
        for r in [&self.exec, &self.desktop].into_iter().flatten() {
            if !inside(r) {
                bail!("path {r:?} climbs out of the app");
            }
        }
        if let Some(i) = &self.icon_path
            && !inside(i)
            && StorePath::from_absolute(i).is_err()
        {
            bail!("icon path {i:?} is outside the store");
        }
        if self
            .bin
            .iter()
            .any(|b| b.is_empty() || b.contains('/') || b.starts_with('.'))
        {
            bail!("bin entries must be plain program names");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    /// Compressed download size.
    pub dl: u64,
    /// Unpacked (NAR) size.
    pub nar: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct System {
    /// What goes into `/run/opengl-driver` (NixOS's `hardware.graphics`
    /// default: mesa's outputs), absolute store paths.
    #[serde(default)]
    pub driver: Vec<String>,
    #[serde(default)]
    pub driver_closure: Vec<String>,
}

/// The small file a channel URL points at: which index is current.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelPointer {
    pub eep_channel: u32,
    pub channel: String,
    pub release: String,
    pub released: String,
    /// Path of the compressed index, relative to the server root — the
    /// one an eep from before sources reads: format 0, the Nix apps only.
    pub index: String,
    /// sha256 (hex) of that file.
    pub sha256: String,
    /// The whole index (format 1: apps of every source). An eep that knows
    /// it reads this one; an older eep never sees it, and goes on working
    /// with the apps it understands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<IndexFile>,
}

/// An index file on the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexFile {
    /// Path relative to the server root.
    pub index: String,
    /// sha256 (hex) of the compressed file.
    pub sha256: String,
}

/// A release or channel name, `nixos-26.11pre1125864.2786a2a72088`. It
/// names folders (the icon cache) and URLs, so it is one plain name.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-+".contains(&c))
}

/// A server-relative file (`icons/firefox.svg`, `index.json.zst`): plain
/// names joined by `/`, never `..`, never absolute.
pub fn valid_rel(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.split('/').all(|c| {
            !c.is_empty()
                && !c.starts_with('.')
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-+@".contains(&b))
        })
}

impl ChannelPointer {
    /// The pointer comes from the network: its names become paths and URLs.
    pub fn validate(&self) -> Result<()> {
        let (index, _) = self.newest();
        if !valid_name(&self.release)
            || !valid_name(&self.channel)
            || !valid_rel(&self.index)
            || !valid_rel(index)
        {
            bail!(
                "the channel pointer names something strange: release {:?}, index {index:?}",
                self.release,
            );
        }
        Ok(())
    }

    /// The index this eep reads: the whole one when the server has it.
    /// → (path, sha256).
    pub fn newest(&self) -> (&str, &str) {
        match &self.full {
            Some(f) => (&f.index, &f.sha256),
            None => (&self.index, &self.sha256),
        }
    }
}

impl Index {
    /// An index comes from the network, and root's driver timer reads it
    /// too: every field the client turns into a path, a file name or a
    /// program argument must be what it claims to be.
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.release) || !valid_name(&self.channel) {
            bail!("the index names a strange release {:?}", self.release);
        }
        for (id, a) in &self.apps {
            if !valid_id(id) || id.starts_with(SYSTEM_PREFIX) {
                bail!("the index has a bad app id {id:?}");
            }
            a.validate().with_context(|| format!("index app {id}"))?;
        }
        for k in self.pieces.keys() {
            StorePath::from_base_name(k).context("index piece")?;
        }
        for d in &self.system.driver {
            StorePath::from_absolute(d).context("index driver")?;
        }
        for b in &self.system.driver_closure {
            StorePath::from_base_name(b).context("index driver piece")?;
        }
        Ok(())
    }

    pub fn app(&self, id: &str) -> Option<&App> {
        self.apps.get(id)
    }

    /// The app `id` when it comes from `source`. A card and an index entry
    /// that share an id but not a source are two different apps (a Firefox
    /// installed from the Nix cache is not the Firefox of Arch's
    /// repositories): neither updates the other.
    pub fn app_from(&self, id: &str, source: Source) -> Option<&App> {
        self.apps.get(id).filter(|a| a.source == source)
    }

    /// This index as an eep from before sources reads it: format 0, the
    /// apps from the Nix cache only (it knows no others, and would refuse
    /// the whole index for one of them).
    pub fn legacy(&self) -> Self {
        let mut old = self.clone();
        old.eep_index = 0;
        old.apps.retain(|_, a| a.is_nix());
        old
    }

    /// The arch app that is the package `package`, with its id.
    pub fn by_package(&self, package: &str) -> Option<(&str, &App)> {
        self.apps
            .iter()
            .find(|(_, a)| a.source == Source::Arch && a.package.as_deref() == Some(package))
            .map(|(id, a)| (id.as_str(), a))
    }

    /// Bytes to download for `closure`, skipping pieces `have` says are
    /// already in the local store.
    pub fn download_for<'a>(
        &self,
        closure: impl IntoIterator<Item = &'a String>,
        have: impl Fn(&str) -> bool,
    ) -> (u64, usize) {
        closure
            .into_iter()
            .filter(|p| !have(p))
            .fold((0, 0), |(bytes, n), p| {
                (bytes + self.pieces.get(p).map_or(0, |x| x.dl), n + 1)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        serde_json::from_value(serde_json::json!({
            "eep_index": 0, "channel": "nixos-unstable",
            "release": "nixos-26.11pre1125864.2786a2a72088", "rev": "x", "released": "y",
            "apps": { "rg": {
                "name": "ripgrep", "kind": "cli", "attr": "ripgrep",
                "out": "/nix/store/whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-15.2.0",
                "exec": "bin/rg", "bin": ["rg"], "icon": "icons/rg.svg",
                "closure": ["whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-15.2.0"]
            }},
            "pieces": {}, "system": { "driver": [], "driver_closure": [] }
        }))
        .expect("index")
    }

    #[test]
    fn a_good_index_passes() {
        index().validate().expect("valid");
    }

    #[test]
    fn hostile_indexes_are_refused() {
        let mut i = index();
        i.release = "/etc/cron.d".into();
        assert!(i.validate().is_err(), "absolute release");
        let mut i = index();
        i.release = "../../..".into();
        assert!(i.validate().is_err(), "climbing release");
        let mut i = index();
        let app = i.apps.remove("rg").expect("rg");
        i.apps.insert("../../Trash".into(), app.clone());
        assert!(i.validate().is_err(), "bad id");
        let mut i = index();
        i.apps.insert("sys-gimp".into(), app.clone());
        assert!(i.validate().is_err(), "reserved id");
        let mut i = index();
        i.apps.get_mut("rg").expect("rg").bin = vec!["../../../../.ssh/authorized_keys".into()];
        assert!(i.validate().is_err(), "bin path");
        let mut i = index();
        i.apps.get_mut("rg").expect("rg").icon = Some("icons/../../x".into());
        assert!(i.validate().is_err(), "icon path");
        let mut i = index();
        i.apps.get_mut("rg").expect("rg").out = "/usr/bin".into();
        assert!(i.validate().is_err(), "out outside the store");
        let mut i = index();
        i.system.driver = vec!["--option".into()];
        assert!(i.validate().is_err(), "driver as a flag");
    }

    #[test]
    fn apps_of_the_other_sources() {
        let mut i = index();
        let arch: App = serde_json::from_value(serde_json::json!({
            "name": "GIMP", "kind": "gui", "source": "arch", "package": "gimp",
            "entry": "gimp.desktop", "version": "3.2.8-1", "download": 24000000
        }))
        .expect("arch app");
        let image: App = serde_json::from_value(serde_json::json!({
            "name": "Zen", "kind": "gui", "source": "appimage", "repo": "zen-browser/desktop",
            "url": "https://github.com/zen-browser/desktop/releases/download/1/zen-x86_64.AppImage",
            "sha256": "ab".repeat(32), "version": "1", "download": 90000000
        }))
        .expect("appimage app");
        i.apps.insert("gimp".into(), arch.clone());
        i.apps.insert("zen".into(), image.clone());
        i.validate().expect("valid");
        assert!(i.app_from("gimp", Source::Arch).is_some());
        assert!(i.app_from("gimp", Source::Nix).is_none());
        assert_eq!(i.by_package("gimp").map(|(id, _)| id), Some("gimp"));
        // an index from before sources reads as Nix apps
        assert!(i.app_from("rg", Source::Nix).is_some());

        let refused = |app: App| {
            let mut i = index();
            i.apps.insert("x".into(), app);
            i.validate().is_err()
        };
        let mut a = arch.clone();
        a.package = Some("--overwrite=*".into());
        assert!(refused(a), "a package that is an option");
        let mut a = arch.clone();
        a.entry = Some("../../.bashrc.desktop".into());
        assert!(refused(a), "an entry that is a path");
        let mut a = arch.clone();
        a.out = "/nix/store/whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-15.2.0".into();
        assert!(refused(a), "an arch app with a store path");
        let mut a = image.clone();
        a.url = Some("http://example.org/x.AppImage".into());
        assert!(refused(a), "not https");
        let mut a = image.clone();
        a.sha256 = Some("xyz".into());
        assert!(refused(a), "a bad hash");
        let mut a = image;
        a.url = None;
        assert!(refused(a.clone()), "no url");
        a.unavailable = Some("no AppImage in the newest release".into());
        assert!(!refused(a), "…unless it says it can't be installed");
    }

    #[test]
    fn an_older_eep_is_served_what_it_understands() {
        let mut i = index();
        i.eep_index = VERSION;
        i.apps.insert(
            "gimp".into(),
            serde_json::from_value(serde_json::json!({
                "name": "GIMP", "kind": "gui", "source": "arch", "package": "gimp",
                "entry": "gimp.desktop"
            }))
            .expect("app"),
        );
        let old = i.legacy();
        assert_eq!(old.eep_index, 0);
        assert_eq!(old.apps.keys().collect::<Vec<_>>(), ["rg"]);
        // nothing in it that the old format did not have
        let text = serde_json::to_string(&old).expect("json");
        assert!(
            !text.contains("source") && !text.contains("package"),
            "{text}"
        );

        let mut ptr = ChannelPointer {
            eep_channel: 0,
            channel: "nixos-unstable".into(),
            release: "r1".into(),
            released: "x".into(),
            index: "r1/index.v0.json.zst".into(),
            sha256: "old".into(),
            full: None,
        };
        assert_eq!(ptr.newest(), ("r1/index.v0.json.zst", "old"));
        ptr.full = Some(IndexFile {
            index: "r1/index.json.zst".into(),
            sha256: "new".into(),
        });
        assert_eq!(ptr.newest(), ("r1/index.json.zst", "new"));
        ptr.validate().expect("valid");
        // a pointer from before (no `full`) still reads
        let from_before: ChannelPointer = serde_json::from_str(
            r#"{"eep_channel":0,"channel":"c","release":"r","released":"x","index":"r/index.json.zst","sha256":"s"}"#,
        )
        .expect("pointer");
        assert_eq!(from_before.newest().0, "r/index.json.zst");
        ptr.full = Some(IndexFile {
            index: "../../etc/passwd".into(),
            sha256: "x".into(),
        });
        assert!(ptr.validate().is_err());
    }

    #[test]
    fn names() {
        assert!(valid_name("nixos-26.11pre1125864.2786a2a72088"));
        assert!(!valid_name(".."));
        assert!(!valid_name("a/b"));
        assert!(valid_rel("icons/firefox.svg"));
        assert!(!valid_rel("icons/../x"));
        assert!(!valid_rel("/etc/passwd"));
        assert!(!valid_rel("icons//x"));
    }
}
