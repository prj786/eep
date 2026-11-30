//! The apps folder, `/Applications`. Two kinds of things are in it, both
//! named `<Name>.eep`:
//!
//! - a card FILE: one small TOML file — a found app's (`source = "system"`),
//!   an app from the Nix cache, an AppImage eep 0.4 unpacked for one user,
//!   or a card a person put there to ask for an app;
//! - a BUNDLE: a folder that holds the app itself (`card.toml` and the app's
//!   own files), made by eep's helper, root's.
//!
//! The folder is every user's, so what counts is what can be trusted: a
//! bundle only when root owns the folder and its card; a card file that
//! names a program only when it is this user's or root's (another user's
//! would make eep run their choice as this one). A found app's card names a
//! launcher entry of this computer and nothing else: anyone's counts.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eep_core::card::{self, Card};

use crate::paths::{Paths, write_atomic};

/// The card inside a bundle.
pub const BUNDLE_CARD: &str = "card.toml";

#[derive(Debug, Clone)]
pub struct Found {
    /// The card file, or the bundle's folder.
    pub file: PathBuf,
    pub card: Card,
    /// The app lives in the apps folder itself: `file` is its folder,
    /// root's. eep writes nothing into it; its helper does.
    pub bundle: bool,
}

/// Every readable card, sorted by file name; unreadable `.eep` files are
/// returned separately with the reason.
pub fn all(p: &Paths) -> (Vec<Found>, Vec<(PathBuf, String)>) {
    let l = listing(p);
    (l.good, l.bad)
}

/// What the apps folder holds, and how sure that is.
#[derive(Debug, Default)]
pub struct Listing {
    pub good: Vec<Found>,
    pub bad: Vec<(PathBuf, String)>,
    /// Ids of cards that don't parse (a typo, a newer format): still the
    /// user's apps, never forgotten or hidden for it.
    pub kept: BTreeSet<String>,
    /// The folder was read and every card's id is known: an app without a
    /// card may go. Not so when the folder is missing or unreadable (moved,
    /// renamed, a transient error) or a card has no readable id.
    pub sure: bool,
}

/// Why a bundle that is not root's is no app.
const NOT_ROOTS: &str = "not root's: not an installed app";
/// Why a folder without its card is no app.
const NO_CARD: &str = "a folder without its card: not an installed app";
/// Why another user's card for a program is no app of this user's.
const THEIRS: &str = "another user's card: not an app of this user";

/// One `<Name>.eep` of the folder, as it was read.
enum Item {
    /// A folder that is root's, with root's card in it.
    Bundle(std::io::Result<String>),
    /// A folder that is someone else's, or has no card of root's: never
    /// run, never taken for installed.
    Foreign(&'static str),
    /// A card file, and who put it there.
    File(std::io::Result<String>, u32),
}

/// Read one entry of the folder. A bundle's card must be a file of its own
/// (not a link that leads out of it) and root's, as its folder is; a card
/// file is whoever put it there's — the owner of the entry itself, so a link
/// someone else made to a card of this user's is still theirs.
fn read(p: &Paths, file: &Path) -> Option<Item> {
    let meta = file.symlink_metadata().ok()?;
    if meta.is_dir() {
        let card = file.join(BUNDLE_CARD);
        let Ok(cm) = card.symlink_metadata() else {
            return Some(Item::Foreign(NO_CARD));
        };
        let roots = meta.uid() == p.owner && cm.is_file() && cm.uid() == p.owner;
        return Some(if roots {
            Item::Bundle(std::fs::read_to_string(&card))
        } else {
            Item::Foreign(NOT_ROOTS)
        });
    }
    file.is_file()
        .then(|| Item::File(std::fs::read_to_string(file), meta.uid()))
}

/// The `<Name>.eep` entries of the folder (not hidden: the helper's and
/// eep's temp files are), sorted by name. `None`: the folder can't be read.
fn entries(p: &Paths) -> Option<Vec<PathBuf>> {
    let rd = std::fs::read_dir(&p.apps).ok()?;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|f| is_card_name(f))
        .collect();
    files.sort();
    Some(files)
}

fn is_card_name(f: &Path) -> bool {
    f.extension().is_some_and(|e| e == card::EXTENSION)
        && f.file_name()
            .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
}

/// Whether a card counts for this user (see the top of this file).
fn trusted(p: &Paths, card: &Card, owner: u32) -> bool {
    card.is_system() || owner == p.me || owner == p.owner
}

pub fn listing(p: &Paths) -> Listing {
    let mut l = Listing::default();
    let Some(files) = entries(p) else {
        return l;
    };
    l.sure = true;
    for file in files {
        let Some(item) = read(p, &file) else {
            continue;
        };
        let (text, owner, bundle) = match item {
            Item::Foreign(why) => {
                l.bad.push((file, why.to_owned()));
                continue;
            }
            Item::Bundle(text) => (text, p.owner, true),
            Item::File(text, owner) => (text, owner, false),
        };
        match text
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
            .and_then(|t| Card::parse(t))
        {
            Ok(card) if bundle && !(card.is_arch() || card.is_appimage()) => {
                l.bad.push((
                    file,
                    "a folder holds an app of Arch's or an AppImage".into(),
                ));
            }
            Ok(card) if !trusted(p, &card, owner) => l.bad.push((file, THEIRS.to_owned())),
            Ok(card) => l.good.push(Found { file, card, bundle }),
            Err(e) => {
                match text.ok().as_deref().and_then(lenient_id) {
                    Some(id) => {
                        l.kept.insert(id);
                    }
                    None => l.sure = false,
                }
                l.bad.push((file, format!("{e:#}")));
            }
        }
    }
    l
}

/// The `id` of a card that doesn't parse as one, if its TOML still says.
fn lenient_id(text: &str) -> Option<String> {
    let t: toml::Table = toml::from_str(text).ok()?;
    let id = t.get("id")?.as_str()?;
    eep_core::valid_id(id).then(|| id.to_owned())
}

/// The launcher entries the bundles in the folder stand for: an app of
/// Arch's repositories names its own (its package's), an AppImage's is the
/// one eep's helper made for it (`<bundle>/share/applications/`). Such an
/// entry is the bundle's app; it never gets a found app's card.
pub fn bundle_entries(good: &[Found]) -> BTreeSet<String> {
    let mut entries = BTreeSet::new();
    for f in good.iter().filter(|f| f.bundle) {
        if f.card.is_arch() {
            entries.extend(f.card.entry.clone());
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(f.file.join("share/applications")) {
            entries.extend(
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| card::valid_entry(n)),
            );
        }
    }
    entries
}

/// `Name.eep`, a file, not hidden (our temp files are `.Name.eep.<pid>.tmp`).
pub fn is_card_file(f: &Path) -> bool {
    is_card_name(f) && f.is_file()
}

/// The card for `id`. The app's bundle when it has one; else, with two
/// cards for one id (a copy), the first by file name wins.
///
/// This is `eep run`'s hot path (every launch, every PATH shim), and a
/// folder holds a card for every app on the computer, icons inside: only
/// the cards whose text names the id are parsed. A hand-written card that
/// quotes its id another way is still found by the full scan after.
pub fn find(p: &Paths, id: &str) -> Option<Found> {
    let needle = format!("\"{id}\"");
    let mut first = None;
    for file in entries(p).unwrap_or_default() {
        let (text, owner, bundle) = match read(p, &file) {
            Some(Item::Bundle(Ok(text))) => (text, p.owner, true),
            Some(Item::File(Ok(text), owner)) if first.is_none() => (text, owner, false),
            _ => continue,
        };
        if text.contains(&needle)
            && let Ok(card) = Card::parse(&text)
            && card.id == id
            && trusted(p, &card, owner)
            && (!bundle || card.is_arch() || card.is_appimage())
        {
            // only an app that can live in a bundle has one to look for:
            // a Nix app's card or a found app's is the answer at once
            let done = bundle || !(card.is_arch() || card.is_appimage());
            let found = Found { file, card, bundle };
            if done {
                return Some(found);
            }
            first = Some(found);
        }
    }
    if first.is_some() {
        return first;
    }
    let mine: Vec<Found> = all(p).0.into_iter().filter(|f| f.card.id == id).collect();
    let bundle = mine.iter().position(|f| f.bundle).unwrap_or(0);
    mine.into_iter().nth(bundle)
}

/// The text of the card `file` names: a card file, or a bundle's folder
/// (a file manager may open the app's folder itself).
pub fn read_text(file: &Path) -> Result<String> {
    let card = if file.is_dir() {
        file.join(BUNDLE_CARD)
    } else {
        file.to_path_buf()
    };
    std::fs::read_to_string(&card).with_context(|| format!("reading {}", card.display()))
}

/// Write `card` to `file`, or to a fresh `<Name>.eep` in the apps folder
/// that doesn't clobber another app's card. Never into a bundle: that is
/// root's, and only eep's helper writes there.
pub fn save(p: &Paths, card: &Card, file: Option<&Path>) -> Result<PathBuf> {
    let path = match file {
        Some(f) => f.to_path_buf(),
        None => free_name(p, card)?,
    };
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        bail!(
            "{} lives in {}: its card is its helper's to write",
            card.name,
            path.display()
        );
    }
    write_atomic(&path, card.to_toml().as_bytes()).context("writing the card")?;
    Ok(path)
}

/// Take out a card that asked for an app, once the app is here. eep's
/// helper may have put the app's bundle at that very name already (the card
/// `GIMP.eep` became the folder `GIMP.eep/`): only a file goes.
pub fn remove_request(file: &Path) {
    if file.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        let _ = std::fs::remove_file(file);
    }
}

/// Whether `file` sits in the apps folder itself (through links too).
pub fn in_apps(p: &Paths, file: &Path) -> bool {
    let Some(dir) = file.parent() else {
        return false;
    };
    same_dir(dir, &p.apps)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A file name in the apps folder for `card` that nothing else has (no
/// card, no bundle): `<Name>.eep`, else `<Name> 2.eep`…
pub fn free_name(p: &Paths, card: &Card) -> Result<PathBuf> {
    free_in(&p.apps, &card.file_name())
}

fn free_in(dir: &Path, name: &str) -> Result<PathBuf> {
    let first = dir.join(name);
    if first.symlink_metadata().is_err() {
        return Ok(first);
    }
    let stem = name.trim_end_matches(".eep").to_owned();
    (2..1000)
        .map(|n| dir.join(format!("{stem} {n}.eep")))
        .find(|f| f.symlink_metadata().is_err())
        .context("no free card name")
}

/// The cards' folder moved twice: `~/Apps` until 2026-11-22, then
/// `~/Applications`, and since eep 0.5 `/Applications`, every user's. The
/// card files move over once, before anything reads a card. Nothing is
/// overwritten. A found app's card the folder holds already (another user
/// found the app first) is that same card: it is not brought twice. Costs a
/// `stat` or two when there is nothing to move.
pub fn migrate_old_folder(p: &Paths) {
    if std::env::var_os("EEP_APPS_DIR").is_some() {
        return;
    }
    move_old_cards(p);
}

pub(crate) fn move_old_cards(p: &Paths) {
    let Some(home) = p.home_apps.parent() else {
        return;
    };
    for old in [home.join("Apps"), p.home_apps.clone()] {
        if !old.is_dir() || same_dir(&old, &p.apps) {
            continue;
        }
        let cards: Vec<PathBuf> = std::fs::read_dir(&old)
            .map(|rd| {
                let mut c: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|f| is_card_file(f))
                    .collect();
                c.sort();
                c
            })
            .unwrap_or_default();
        if cards.is_empty() {
            continue;
        }
        // the whole folder, when there is none yet (`~/Apps` → `~/Applications`)
        if !p.apps.exists() && std::fs::rename(&old, &p.apps).is_ok() {
            continue;
        }
        let _ = std::fs::create_dir_all(&p.apps);
        let found: BTreeSet<String> = listing(p)
            .good
            .into_iter()
            .filter(|f| f.card.is_system())
            .map(|f| f.card.id)
            .collect();
        for c in cards {
            move_card(p, &c, &found);
        }
    }
}

/// Move one card file into the apps folder: copied in under a hidden name,
/// then linked to its own — a link never replaces a file that is there,
/// and the card is whole before it shows. `/Applications` is often on
/// another disk than the home.
fn move_card(p: &Paths, from: &Path, found: &BTreeSet<String>) {
    let Ok(bytes) = std::fs::read(from) else {
        return;
    };
    if let Ok(card) = Card::parse(&String::from_utf8_lossy(&bytes))
        && card.is_system()
        && found.contains(&card.id)
    {
        let _ = std::fs::remove_file(from);
        return;
    }
    let Some(name) = from.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let Ok(to) = free_in(&p.apps, &name) else {
        return;
    };
    let tmp = p.apps.join(format!(".{name}.{}.move", std::process::id()));
    let copied = std::fs::File::create(&tmp).and_then(|mut f| {
        use std::io::Write;
        f.write_all(&bytes).and_then(|()| f.sync_all())
    });
    let placed = copied.is_ok()
        && match std::fs::hard_link(&tmp, &to) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            // a file system without links: a rename, when the name is still free
            Err(_) => to.symlink_metadata().is_err() && std::fs::rename(&tmp, &to).is_ok(),
        };
    let _ = std::fs::remove_file(&tmp);
    if placed {
        let _ = std::fs::remove_file(from);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::appimage::tests::{test_ctx, tmp};

    /// A bundle as eep's helper leaves it: `<Name>.eep/card.toml` and the
    /// app's own files. (In a test it is the test user's: `p.owner`.)
    pub(crate) fn bundle(p: &Paths, card: &Card) -> PathBuf {
        let dir = p.apps.join(card.file_name());
        std::fs::create_dir_all(dir.join("app")).expect("mkdir");
        std::fs::write(dir.join(BUNDLE_CARD), card.to_toml()).expect("card");
        dir
    }

    pub(crate) fn arch(id: &str, name: &str) -> Card {
        Card {
            source: card::Source::Arch,
            package: Some(id.into()),
            entry: Some(format!("{id}.desktop")),
            version: "1.0-1".into(),
            ..Card::new(id, name).expect("card")
        }
    }

    fn nix(id: &str, name: &str) -> Card {
        Card {
            channel: "nixos-unstable".into(),
            release: "r".into(),
            version: "1".into(),
            out: "/nix/store/whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-15.2.0".into(),
            ..Card::new(id, name).expect("card")
        }
    }

    fn found_card(id: &str, name: &str) -> Card {
        Card {
            source: card::Source::System,
            from: Some("pacman".into()),
            entry: Some(format!("{name}.desktop")),
            ..Card::new(id, name).expect("card")
        }
    }

    /// Bundles and card files side by side: each counts as what it is, a
    /// bundle wins over a card file of the same id, and no card is ever
    /// written into a bundle.
    #[test]
    fn bundles_and_card_files_in_one_folder() {
        let root = tmp("cards-mixed");
        let ctx = test_ctx(&root);
        let p = &ctx.p;
        let gimp = bundle(p, &arch("gimp", "GIMP"));
        let image = Card {
            source: card::Source::Appimage,
            ..Card::new("zen", "Zen").expect("card")
        };
        let zen = bundle(p, &image);
        std::fs::create_dir_all(zen.join("share/applications")).expect("mkdir");
        std::fs::write(zen.join("share/applications/zen.desktop"), "").expect("entry");
        save(p, &found_card("sys-kitty", "Kitty"), None).expect("card");
        save(p, &nix("ripgrep", "ripgrep"), None).expect("card");
        // a card that asks for GIMP, sitting next to its bundle
        let asks = save(p, &arch("gimp", "GIMP"), None).expect("card");
        assert_eq!(asks, p.apps.join("GIMP 2.eep"), "the bundle has the name");
        // a folder without a card, and a hidden one (the helper's work)
        std::fs::create_dir_all(p.apps.join("Empty.eep")).expect("mkdir");
        std::fs::create_dir_all(p.apps.join(".new-x.eep")).expect("mkdir");

        let l = listing(p);
        assert!(l.sure);
        let seen: Vec<(&str, bool)> = l
            .good
            .iter()
            .map(|f| (f.card.id.as_str(), f.bundle))
            .collect();
        assert_eq!(
            seen,
            [
                ("gimp", false),
                ("gimp", true),
                ("sys-kitty", false),
                ("zen", true),
                ("ripgrep", false)
            ]
        );
        assert_eq!(l.bad, [(p.apps.join("Empty.eep"), NO_CARD.to_owned())]);
        let f = find(p, "gimp").expect("gimp");
        assert!(f.bundle && f.file == gimp, "{f:?}");
        assert_eq!(find(p, "zen").map(|f| f.file), Some(zen));
        assert!(!find(p, "ripgrep").expect("ripgrep").bundle);
        assert_eq!(
            bundle_entries(&l.good),
            BTreeSet::from(["gimp.desktop".to_owned(), "zen.desktop".to_owned()])
        );
        // eep never writes into a bundle
        assert!(save(p, &f.card, Some(&f.file)).is_err());
        assert!(gimp.join(BUNDLE_CARD).is_file() && !gimp.join("GIMP.eep").exists());
        // the card that asked goes; a card turned into a bundle stays a bundle
        remove_request(&asks);
        remove_request(&gimp);
        assert!(!asks.exists() && gimp.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Who may say what: a bundle counts only when it is root's; a card file
    /// for a program only when it is this user's or root's; a found app's
    /// card is anyone's.
    #[test]
    fn whose_cards_count() {
        let root = tmp("cards-owners");
        let mut ctx = test_ctx(&root);
        bundle(&ctx.p, &arch("gimp", "GIMP"));
        save(&ctx.p, &nix("ripgrep", "ripgrep"), None).expect("card");
        save(&ctx.p, &found_card("sys-kitty", "Kitty"), None).expect("card");
        // the test's files are root's here: all of them count
        assert_eq!(listing(&ctx.p).good.len(), 3);

        // "root" is someone else now: the test user's folder is no bundle,
        // its cards still this user's
        ctx.p.owner = ctx.p.me.wrapping_add(1);
        let l = listing(&ctx.p);
        let ids: Vec<&str> = l.good.iter().map(|f| f.card.id.as_str()).collect();
        assert_eq!(ids, ["sys-kitty", "ripgrep"]);
        assert_eq!(l.bad, [(ctx.p.apps.join("GIMP.eep"), NOT_ROOTS.to_owned())]);
        assert!(l.sure && l.kept.is_empty(), "nothing to keep for it");
        assert!(find(&ctx.p, "gimp").is_none(), "never run");

        // and this user is someone else too: another user's Nix card is no
        // app of this one; a found app's card still is
        ctx.p.me = ctx.p.me.wrapping_add(2);
        let l = listing(&ctx.p);
        let ids: Vec<&str> = l.good.iter().map(|f| f.card.id.as_str()).collect();
        assert_eq!(ids, ["sys-kitty"]);
        assert!(
            l.bad
                .iter()
                .any(|(f, why)| f.ends_with("ripgrep.eep") && why == THEIRS)
        );
        assert!(l.sure && l.kept.is_empty());
        assert!(find(&ctx.p, "ripgrep").is_none());
        assert!(find(&ctx.p, "sys-kitty").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The card files of `~/Applications` move into `/Applications` once:
    /// nothing there is overwritten, a found app's card that is there
    /// already is not brought twice, and a second run has nothing to do.
    #[test]
    fn the_cards_move_into_the_folder_of_the_computer() {
        let root = tmp("cards-move");
        let ctx = test_ctx(&root);
        let p = &ctx.p;
        let home = &p.home_apps;
        std::fs::create_dir_all(home).expect("mkdir");
        let write = |dir: &Path, name: &str, c: &Card| {
            std::fs::write(dir.join(name), c.to_toml()).expect("card");
        };
        write(home, "Firefox.eep", &nix("firefox", "Firefox"));
        write(home, "Kitty.eep", &found_card("sys-kitty", "Kitty"));
        write(home, "Zed.eep", &nix("zed", "Zed"));
        std::fs::write(home.join("notes.txt"), "mine").expect("file");
        // what /Applications holds already: another user's Kitty card, and
        // another app under Zed's file name
        write(&p.apps, "Kitty.eep", &found_card("sys-kitty", "Kitty"));
        write(&p.apps, "Zed.eep", &found_card("sys-zed", "Zed"));
        let theirs = std::fs::read_to_string(p.apps.join("Zed.eep")).expect("card");

        move_old_cards(p);
        let ids = |f: &str| {
            Card::parse(&std::fs::read_to_string(p.apps.join(f)).expect("card"))
                .expect("parses")
                .id
        };
        assert_eq!(ids("Firefox.eep"), "firefox");
        assert_eq!(ids("Zed 2.eep"), "zed");
        assert_eq!(
            std::fs::read_to_string(p.apps.join("Zed.eep")).expect("card"),
            theirs,
            "nothing is overwritten"
        );
        assert!(!p.apps.join("Kitty 2.eep").exists(), "no second Kitty");
        let left: Vec<String> = std::fs::read_dir(home)
            .expect("home")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["notes.txt"]);
        let hidden = std::fs::read_dir(&p.apps)
            .expect("apps")
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with('.'));
        assert!(!hidden, "no temp file is left");
        let before = listing(p).good.len();
        move_old_cards(p);
        assert_eq!(listing(p).good.len(), before);
        let _ = std::fs::remove_dir_all(&root);
    }
}
