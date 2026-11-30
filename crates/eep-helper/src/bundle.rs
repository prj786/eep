//! `/Applications` and the bundles in it: the folder's rule of trust, a
//! bundle's card, and how a new bundle takes its place.
//!
//! A bundle counts only when root owns its folder and its card, and nobody
//! else may write to either. A folder or card file of another user's that
//! names a program is never taken for an installed app.
//!
//! While a twin is installed, its bundle's folder is there, always: the
//! links in /usr point into it, and a name free in /Applications for an
//! instant could be taken by anybody's folder or link. So a bundle is
//! updated inside its folder ([`swap`]), and it goes only after its twin.

use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use toml::{Table, Value};

use crate::{MAX_CARD, Sys, now_unix, rfc3339, valid_id, write_new};

/// A bundle's card, in its folder.
pub(crate) const CARD: &str = "card.toml";
/// The most base64 a card's icon is (`eep_core::card::ICON_MAX`, 96 KiB).
const MAX_ICON_TEXT: usize = 96 * 1024 * 4 / 3 + 4;

/// `/Applications` — anybody may drop a file there, nobody may move
/// another's: root's, and sticky when others may write to it. Without the
/// sticky bit a user could rename a bundle away and put a folder of their
/// own in its place — where the twin's links in /usr point. The package
/// makes it (1777); made here when missing, the same way.
pub(crate) fn apps_dir(sys: &Sys) -> Result<&Path> {
    let dir = &sys.apps;
    if dir.symlink_metadata().is_err() {
        std::fs::DirBuilder::new()
            .mode(0o1777)
            .create(dir)
            .with_context(|| format!("making {}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777))?;
    }
    apps_there(sys)
}

/// `/Applications` as it is, never made: what `refresh` works in. A
/// missing one is not "every app is gone".
pub(crate) fn apps_there(sys: &Sys) -> Result<&Path> {
    if !trusted(&sys.apps, sys.owner) {
        bail!(
            "{} is missing, not root's, or others can move what is in it (it needs the \
             sticky bit): eep keeps no app there",
            sys.apps.display()
        );
    }
    Ok(&sys.apps)
}

fn trusted(dir: &Path, owner: u32) -> bool {
    dir.symlink_metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == owner && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0)
    })
}

/// A bundle that counts.
#[derive(Debug, Clone)]
pub(crate) struct Bundle {
    pub path: PathBuf,
    pub id: String,
    pub card: Table,
}

impl Bundle {
    pub(crate) fn field(&self, key: &str) -> Option<&str> {
        self.card.get(key).and_then(Value::as_str)
    }
}

/// The bundles in /Applications that count, by folder name.
pub(crate) fn bundles(sys: &Sys) -> Vec<Bundle> {
    if !trusted(&sys.apps, sys.owner) {
        return Vec::new();
    }
    let Ok(dir) = std::fs::read_dir(&sys.apps) else {
        return Vec::new();
    };
    let mut out: Vec<Bundle> = dir
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            if name.starts_with('.') || !name.ends_with(".eep") {
                return None;
            }
            let path = e.path();
            let meta = path.symlink_metadata().ok()?;
            if !meta.is_dir() || meta.uid() != sys.owner || meta.mode() & 0o022 != 0 {
                return None;
            }
            let card = roots_card(&path.join(CARD), sys.owner)?;
            let id = card
                .get("id")?
                .as_str()
                .filter(|id| valid_id(id))?
                .to_owned();
            Some(Bundle { path, id, card })
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// A bundle's card, when it is root's alone.
fn roots_card(file: &Path, owner: u32) -> Option<Table> {
    let f = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(file)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.uid() != owner || meta.mode() & 0o022 != 0 || meta.len() > MAX_CARD {
        return None;
    }
    let mut text = String::new();
    (&f).take(MAX_CARD).read_to_string(&mut text).ok()?;
    toml::from_str(&text).ok()
}

/// A file of the caller's (`--card`), read as hostile: never through a
/// link, never a pipe to wait on, only the caller's own — so root reads
/// nothing for a user that the user could not read — and never more than
/// `limit` bytes, however it grows meanwhile.
pub(crate) fn read_users(file: &Path, caller: u32, limit: u64) -> Result<Vec<u8>> {
    let f = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(file)
        .with_context(|| format!("{}", file.display()))?;
    // of the open file, so nothing can be swapped in between
    let meta = f.metadata()?;
    if !meta.is_file() || meta.uid() != caller {
        bail!("{} is not a file of the caller's own", file.display());
    }
    let mut bytes = Vec::new();
    (&f).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("{} is larger than {limit} bytes", file.display());
    }
    Ok(bytes)
}

/// The card the client prepared (`--card`): a user's file.
pub(crate) fn users_card(file: &Path, caller: u32) -> Result<Table> {
    let bytes = read_users(file, caller, MAX_CARD)?;
    let text = String::from_utf8(bytes).context("the card is not text")?;
    toml::from_str(&text).context("the card is not an eep card (TOML)")
}

/// A bundle's card. Of the card the client sent only `keeps` — how the app
/// looks, where its updates come from: things the client knows better —
/// and over it what only this program may say. Anything else a card from
/// a user holds is dropped: this one is root's, and every user's eep
/// trusts it.
pub(crate) fn card(
    given: &Table,
    keeps: &[&str],
    id: &str,
    name: &str,
    fields: &[(&str, &str)],
) -> Result<Table> {
    let mut card = Table::new();
    for key in keeps {
        if let Some(v) = given.get(*key).filter(|v| plain(key, v)) {
            card.insert((*key).to_owned(), v.clone());
        }
    }
    card.insert("eep".into(), Value::Integer(0));
    card.insert("id".into(), Value::String(id.into()));
    card.insert("name".into(), Value::String(name.into()));
    for (key, v) in fields {
        card.insert((*key).to_owned(), Value::String((*v).to_owned()));
    }
    let now = rfc3339(now_unix());
    card.insert(
        "installed".into(),
        Value::Datetime(now.parse().with_context(|| format!("the date {now}"))?),
    );
    Ok(card)
}

/// A value of the client's card that is worth keeping: a size, an icon of
/// at most what a card may carry, or one line of text — never a table or a
/// list that a reader of the card does not expect.
fn plain(key: &str, v: &Value) -> bool {
    match (key, v) {
        ("size", Value::Integer(n)) => *n >= 0,
        ("icon_data", Value::String(s)) => s.len() <= MAX_ICON_TEXT,
        (_, Value::String(s)) => s.len() <= 4096 && !s.chars().any(char::is_control),
        _ => false,
    }
}

pub(crate) fn write_card(bundle: &Path, card: &Table) -> Result<()> {
    let text = toml::to_string(card).context("writing the card")?;
    write_new(&bundle.join(CARD), text.as_bytes(), 0o644)
}

/// A name in /Applications nobody guesses: a hidden one, which no client
/// takes for an app.
fn hidden(apps: &Path, what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    apps.join(format!(".eep-{what}-{}-{nanos:09}", std::process::id()))
}

/// A new bundle's folder while it is made: hidden, root's alone (a folder
/// somebody made under that name first is never used).
pub(crate) fn new_folder(apps: &Path) -> Result<PathBuf> {
    let dir = hidden(apps, "new");
    crate::make_dir(&dir, 0o700)?;
    Ok(dir)
}

/// The new bundle is whole: everybody may read it and run it, root alone
/// may change it.
pub(crate) fn seal(dir: &Path) -> Result<()> {
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("{}", dir.display()))
}

/// A card FILE a person dropped into /Applications to ask for this very
/// app, under the name its bundle wants: the caller's own, and a file —
/// never a link, a folder or somebody else's.
fn dropped(meta: &std::fs::Metadata, caller: u32) -> bool {
    meta.is_file() && meta.uid() == caller
}

/// Whether a bundle may go at `dest`: nothing is there, or only a card the
/// caller dropped there.
pub(crate) fn free(dest: &Path, caller: u32) -> Result<()> {
    match dest.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(m) if dropped(&m, caller) => Ok(()),
        _ => bail!("{} is there already", dest.display()),
    }
}

/// Put the new bundle `tmp` at `dest`. A card the caller dropped there is
/// moved aside, not deleted, until the app is in: undone, it comes back.
/// Nothing that can fail comes between the two renames. → where the card
/// went.
pub(crate) fn place(apps: &Path, tmp: &Path, dest: &Path, caller: u32) -> Result<Option<PathBuf>> {
    let aside = match dest.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Ok(m) if dropped(&m, caller) => {
            let aside = hidden(apps, "card");
            std::fs::rename(dest, &aside)
                .with_context(|| format!("moving {} aside", dest.display()))?;
            Some(aside)
        }
        _ => bail!("{} is there already", dest.display()),
    };
    // (a rename never follows a link at `dest`, and never replaces a file
    // or a folder with something in it)
    if let Err(e) = std::fs::rename(tmp, dest) {
        if let Some(aside) = &aside {
            let _ = std::fs::rename(aside, dest);
        }
        return Err(e).with_context(|| format!("putting the app at {}", dest.display()));
    }
    Ok(aside)
}

/// Swap the bundle at `dest` for the new one `tmp` — what is IN them, not
/// the folders. `dest` stays where it is all along: the twin's links in
/// /usr point into it, and were its name free for an instant, in a folder
/// anybody may write to, anybody's link put there would be where they lead.
/// Inside it, root alone can touch anything. → a hidden folder with the
/// old contents: they go once the new ones work ([`unswap`] puts them back).
pub(crate) fn swap(apps: &Path, tmp: &Path, dest: &Path) -> Result<PathBuf> {
    let old = hidden(apps, "old");
    crate::make_dir(&old, 0o700)?;
    if let Err(e) = move_all(dest, &old).and_then(|()| move_all(tmp, dest)) {
        unswap(dest, &old);
        return Err(e).with_context(|| format!("putting the app at {}", dest.display()));
    }
    let _ = std::fs::remove_dir(tmp);
    Ok(old)
}

/// Undo [`swap`]: what is in `dest` now goes, the old contents come back.
pub(crate) fn unswap(dest: &Path, old: &Path) {
    for name in names(dest) {
        let _ = remove_any(&dest.join(name));
    }
    for name in names(old) {
        let _ = std::fs::rename(old.join(&name), dest.join(&name));
    }
    let _ = std::fs::remove_dir(old);
}

fn move_all(from: &Path, to: &Path) -> Result<()> {
    for name in names(from) {
        std::fs::rename(from.join(&name), to.join(&name))
            .with_context(|| format!("moving {}", from.join(&name).display()))?;
    }
    Ok(())
}

fn names(dir: &Path) -> Vec<std::ffi::OsString> {
    std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default()
}

/// A file, a link or a whole folder, gone (a link is never followed).
pub(crate) fn remove_any(path: &Path) -> std::io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}
