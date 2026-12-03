//! AppImages (`source = "appimage"`): the same life as every eep app — a
//! card in the apps folder installs it, eep says how far the download is —
//! for an app that comes as one file.
//!
//! Since eep 0.5 an AppImage lives in `/Applications` in a folder of its
//! own, root's (a bundle: `bundle.rs`). eep 0.4 unpacked them per user, and
//! such an app keeps working where it is:
//!
//! ```text
//! ~/.local/share/eep/appimage/<id>/<key>/      the unpacked app (AppRun, …);
//!                                               <key> = first 16 hex of the
//!                                               file's sha256 = the card's `out`
//! ~/.local/share/eep/appimage/<id>/<key>/app.AppImage
//!                                               instead, for a file that
//!                                               would not unpack
//! ~/.local/state/eep/roots/<id>  →  that folder (the app is kept, and ready)
//! ```
//!
//! The file is unpacked once (`--appimage-extract`) and run from the tree:
//! an AppImage mounts and decompresses itself on every start otherwise
//! (Chrome: 1.1 s to a window from the file, 0.4 s from the tree — measured
//! for Komble, 2026-11-08). The downloaded file is not kept.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use eep_core::appimage::icon_type;
use eep_core::card::{self, Card};
use eep_core::desktop;
use eep_core::http::Http;

use crate::activity::Progress;
use crate::fetch::{self, Fetched};
use crate::integrate::{self, Integrated};
use crate::ops::Ctx;
use crate::paths::{Paths, write_atomic};
use crate::{cards, system};

pub mod bundle;
mod disk;
mod update;

pub use disk::gc;
pub use update::{Latest, check_updates, pending, sync_listed};

/// The file kept in place of a tree when an AppImage would not unpack.
const WHOLE: &str = "app.AppImage";
/// The largest AppImage eep downloads (the biggest known are ~1.5 GB).
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// `~/.local/share/eep/appimage`.
pub fn store(p: &Paths) -> PathBuf {
    p.data.join(card::APPIMAGE_DIR)
}

/// Where a card's app is unpacked; `None` for a card that is not installed.
pub fn dir(p: &Paths, c: &Card) -> Option<PathBuf> {
    (!c.out.is_empty()).then(|| p.data.join(&c.out))
}

/// `Something.AppImage` (any case), not hidden: a file to turn into a card.
pub fn is_appimage_name(name: &str) -> bool {
    !name.starts_with('.') && name.len() > 9 && name.to_ascii_lowercase().ends_with(".appimage")
}

/// The app of an old card (unpacked for this user) can start: it is
/// unpacked, and kept (its root links to it).
pub fn ready(p: &Paths, c: &Card) -> bool {
    dir(p, c).is_some_and(|d| {
        std::fs::read_link(p.root(&c.id)).is_ok_and(|t| t == d) && runnable(&d).is_some()
    })
}

/// The app of an old card is unpacked for this user (kept or not: a card
/// back from the Trash finds it there).
pub fn here(p: &Paths, c: &Card) -> bool {
    dir(p, c).is_some_and(|d| runnable(&d).is_some())
}

/// The app of an AppImage card is on this computer: in its bundle, or
/// unpacked for this user. A card that is neither asks for the app.
pub fn installed(p: &Paths, f: &cards::Found) -> bool {
    f.card.is_appimage() && (f.bundle || here(p, &f.card))
}

/// What starts the app in `dir`: its `AppRun`, or the whole file.
pub(crate) fn runnable(dir: &Path) -> Option<PathBuf> {
    let executable = |f: &Path| {
        std::fs::metadata(f).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    [dir.join("AppRun"), dir.join(WHOLE)]
        .into_iter()
        .find(|f| executable(f))
}

fn link_root(p: &Paths, id: &str, target: &Path) -> Result<()> {
    std::fs::create_dir_all(&p.roots)?;
    let link = p.root(id);
    let tmp = p.roots.join(format!(".{id}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).with_context(|| format!("link {}", tmp.display()))?;
    std::fs::rename(&tmp, &link).with_context(|| format!("link {}", link.display()))
}

// ── running ──────────────────────────────────────────────────────────────

/// `eep run <id>` for an AppImage app: its `AppRun` (or the whole file),
/// in `dir` — its bundle's `app/`, or where it was unpacked for this user.
pub fn command(
    dir: &Path,
    name: &str,
    extra_env: &[String],
    args: &[std::ffi::OsString],
) -> Result<std::process::Command> {
    let program = runnable(dir).with_context(|| format!("{name} is not installed yet"))?;
    let mut cmd = std::process::Command::new(&program);
    cmd.args(args);
    if program.file_name().is_some_and(|n| n == "AppRun") {
        // what the AppImage's own start-up would have set — without APPIMAGE:
        // an app that finds no file of itself does not try to replace it
        // (eep updates it), and none is kept
        cmd.env("APPDIR", dir);
        if let Ok(cwd) = std::env::current_dir() {
            cmd.env("OWD", cwd);
        }
        cmd.env_remove("APPIMAGE");
    }
    for kv in extra_env {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("--env wants VAR=value, got {kv:?}"))?;
        cmd.env(k, v);
    }
    Ok(cmd)
}

// ── the download ─────────────────────────────────────────────────────────

/// An AppImage is an ELF file with a file system behind it: a web page
/// saying "not found" is refused before it is ever kept, or run.
fn is_elf(head: &[u8]) -> Result<()> {
    if !head.starts_with(b"\x7fELF") {
        bail!("this is not an AppImage (the address answered something else)");
    }
    Ok(())
}

/// Download the AppImage at `url` into `dest`, telling `on` how far it is;
/// `on` stops it by answering `false`.
pub fn download(url: &str, dest: &Path, on: &mut dyn FnMut(Progress) -> bool) -> Result<Fetched> {
    // A card and the index name https only; a test's server on this
    // computer speaks plain http (`fetch::tests::serve`).
    #[cfg(test)]
    let url = &url.replacen("https://127.0.0.1:", "http://127.0.0.1:", 1);
    let rules = fetch::Rules {
        max: MAX_BYTES,
        head: Some(&is_elf),
    };
    fetch::download(&Http::new(), url, dest, &rules, &mut |done, total| {
        on(Progress {
            done,
            total,
            download: total,
        })
    })
}

// ── unpacking ────────────────────────────────────────────────────────────

/// Unpack the AppImage `file` into `dest` (which must not exist), moving
/// the file away: the tree `--appimage-extract` gives, or — for a file that
/// will not unpack or has no `AppRun` — the file itself as `dest/app.AppImage`.
fn unpack(file: &Path, dest: &Path) -> Result<()> {
    let parent = dest.parent().context("no folder for the app")?;
    std::fs::create_dir_all(parent)?;
    let work = parent.join(format!(".work-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let mut perms = std::fs::metadata(file)?.permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(file, perms)?;

    let extracted = eep_core::exec::spawn(
        std::process::Command::new(file)
            .arg("--appimage-extract")
            .current_dir(&work)
            // an AppImage asked to unpack itself needs nothing of the session
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    )
    .and_then(|mut child| child.wait())
    .is_ok_and(|s| s.success());
    let tree = work.join("squashfs-root");
    let placed = if extracted && runnable(&tree).is_some_and(|r| r.ends_with("AppRun")) {
        std::fs::rename(&tree, dest).with_context(|| format!("placing {}", dest.display()))
    } else if is_program(file) {
        // it runs as it is (it mounts itself); slower to start, still the app
        std::fs::create_dir_all(dest)
            .and_then(|()| move_file(file, &dest.join(WHOLE)))
            .with_context(|| format!("placing {}", dest.display()))
    } else {
        // half a copy, a web page saved under the name: never "installed"
        Err(anyhow::anyhow!(
            "this is not an AppImage (it does not unpack and is no program)"
        ))
    };
    let _ = std::fs::remove_dir_all(&work);
    placed?;
    let _ = std::fs::remove_file(file);
    Ok(())
}

/// An ELF file: what every AppImage is.
fn is_program(file: &Path) -> bool {
    let mut head = [0u8; 4];
    std::fs::File::open(file)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && head == *b"\x7fELF"
}

/// Rename, or copy and remove when the two are on different file systems.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    std::fs::remove_file(from)
}

/// An app id from a name: `Obsidian` → `obsidian`, `org.gimp.GIMP` → `gimp`.
pub fn make_id(name: &str) -> Option<String> {
    // a reverse-DNS entry name: its last part says most
    let base = if name.matches('.').count() >= 2 && !name.contains(' ') {
        name.rsplit('.').next().unwrap_or(name)
    } else {
        name
    };
    let mut id = String::new();
    for c in base.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id: String = id.trim_matches('-').chars().take(48).collect();
    let id = id.trim_matches('-').to_owned();
    let id = if id.starts_with(|c: char| c.is_ascii_digit()) {
        format!("app-{id}")
    } else {
        id
    };
    (eep_core::valid_id(&id) && !id.starts_with(card::SYSTEM_PREFIX)).then_some(id)
}

/// `Obsidian-1.8.4-x86_64.AppImage` → (`Obsidian`, `1.8.4`).
pub(crate) fn name_and_version(file_name: &str) -> (String, String) {
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(s, _)| s)
        .to_owned();
    let mut name: Vec<&str> = Vec::new();
    let mut version = String::new();
    for part in stem.split(['-', '_', ' ']) {
        let lower = part.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "x86" | "64" | "x64" | "amd64" | "linux" | "x86_64" | "aarch64" | "arm64" | "appimage"
        ) {
            continue;
        }
        let v = part.trim_start_matches(['v', 'V']);
        if version.is_empty() && v.starts_with(|c: char| c.is_ascii_digit()) && v.contains('.') {
            version = v.to_owned();
        } else if version.is_empty() {
            name.push(part);
        }
    }
    let name = if name.is_empty() {
        stem.clone()
    } else {
        name.join(" ")
    };
    (name, version)
}

// ── the desktop ──────────────────────────────────────────────────────────

/// Make an installed AppImage part of the desktop: its launcher entry
/// (under the name the app gave it, starting it through `eep run`) and its
/// icon — what [`integrate::integrate`] does for an eep app.
pub fn integrate(p: &Paths, c: &Card, eep: &Path) -> Result<Integrated> {
    if !eep_core::valid_id(&c.id) {
        bail!("refusing a bad app id {:?}", c.id);
    }
    let tree = dir(p, c).with_context(|| format!("{} is not installed", c.name))?;
    let mut done = Integrated::default();

    integrate::delete_icons(p, &c.id)?;
    if let Some(rel) = &c.icon {
        let src = tree.join(rel);
        match (icon_type(&src), std::fs::read(&src)) {
            (Some(ext), Ok(bytes)) => {
                let dst = p.icons().join(format!("{}.{ext}", c.id));
                write_atomic(&dst, &bytes)?;
                done.icon = Some(dst);
            }
            _ => eprintln!("eep: {}: no icon at {}", c.id, src.display()),
        }
    }

    integrate::delete_launchers(p, &c.id)?;
    let icon = done.icon.as_ref().map(|i| i.to_string_lossy().into_owned());
    let eep_arg = desktop::quote_arg(&eep.to_string_lossy());
    let exec = |value: &str| {
        // the AppImage decides what runs (its AppRun); the entry's own
        // arguments and field codes come along
        let rest = desktop::split_exec(value).map_or(String::new(), |x| x.rest);
        if rest.is_empty() {
            format!("{eep_arg} run {}", c.id)
        } else {
            format!("{eep_arg} run {} -- {rest}", c.id)
        }
    };
    let (name, text) = match &c.desktop {
        Some(rel) => {
            let file = tree.join(rel);
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let name = Path::new(rel)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{}.desktop", c.id));
            (name, desktop::rewrite(&text, &c.id, icon.as_deref(), exec))
        }
        // an AppImage without an entry of its own still gets a launcher
        None => {
            let icon_line = icon
                .as_ref()
                .map_or(String::new(), |i| format!("Icon={i}\n"));
            (
                format!("{}.desktop", c.id),
                format!(
                    "[Desktop Entry]\nX-Eep-Id={}\n{icon_line}Type=Application\nName={}\nExec={}\nTerminal=false\nCategories=Utility;\n",
                    c.id,
                    c.name.replace('\n', " "),
                    exec("app %U"),
                ),
            )
        }
    };
    let dst = integrate::launcher_path(p, &c.id, &name);
    write_atomic(&dst, text.as_bytes())?;
    done.launchers.push(dst);
    integrate::refresh_desktop_database(&p.launchers);
    Ok(done)
}

// ── an old card back ─────────────────────────────────────────────────────

/// An app eep 0.4 unpacked for this user whose card came back (from the
/// Trash), or a repair: it is all here — kept again, back in the launcher.
pub fn restore(ctx: &Ctx, f: &cards::Found) -> Result<Card> {
    let p = &ctx.p;
    let c = &f.card;
    let d = dir(p, c)
        .filter(|d| runnable(d).is_some())
        .with_context(|| format!("{} is not unpacked here", c.name))?;
    link_root(p, &c.id, &d)?;
    finish(ctx, f, c.clone())?;
    Ok(c.clone())
}

/// The launcher entry, the icon inside the card, the card itself.
fn finish(ctx: &Ctx, f: &cards::Found, mut card: Card) -> Result<()> {
    let p = &ctx.p;
    let integrated = integrate(p, &card, &ctx.eep)?;
    embed_icon(&mut card, integrated.icon.as_deref());
    Card::parse(&card.to_toml()).with_context(|| format!("{}: a bad card", card.id))?;
    if card != f.card || !f.file.exists() {
        cards::save(p, &card, Some(&f.file))?;
    }
    Ok(())
}

pub(crate) fn embed_icon(card: &mut Card, icon: Option<&Path>) {
    let Some(icon) = icon else { return };
    let Ok(bytes) = std::fs::read(icon) else {
        return;
    };
    card.icon_type = None;
    card.icon_data = None;
    card.embed_icon(&icon.to_string_lossy(), &bytes);
    if card.icon_data.is_none()
        && let Some((name, small)) = system::shrink(icon)
    {
        card.embed_icon(&name, &small);
    }
}

/// The file is whole: not written to in the last moments. A copy into the
/// folder is seen when it starts; taking half of it would "install" a
/// broken app and remove the file under the copy.
pub(crate) fn settled(file: &Path) -> bool {
    let look = || {
        let m = std::fs::metadata(file).ok()?;
        Some((m.len(), m.modified().ok()?))
    };
    let Some((len, modified)) = look() else {
        return false;
    };
    if modified
        .elapsed()
        .is_ok_and(|age| age > Duration::from_secs(3))
    {
        return true;
    }
    std::thread::sleep(Duration::from_millis(900));
    look() == Some((len, modified))
}

/// Files that could not be made into apps, by path, size and time: asked
/// once, not on every pass of the watcher.
fn refused_file(p: &Paths) -> PathBuf {
    p.state_dir().join("appimage-refused.json")
}

fn stamp(file: &Path) -> Option<String> {
    let m = std::fs::metadata(file).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{}\n{}\n{t}", file.display(), m.len()))
}

fn refused_list(p: &Paths) -> Vec<String> {
    std::fs::read(refused_file(p))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(crate) fn refused(p: &Paths, file: &Path) -> bool {
    stamp(file).is_some_and(|s| refused_list(p).contains(&s))
}

pub(crate) fn remember_refused(p: &Paths, file: &Path) {
    let Some(s) = stamp(file) else { return };
    let mut known = refused_list(p);
    known.retain(|k| Path::new(k.lines().next().unwrap_or_default()).exists());
    known.push(s);
    if let Ok(text) = serde_json::to_vec(&known) {
        let _ = write_atomic(&refused_file(p), &text);
    }
}

#[cfg(test)]
pub(crate) mod tests;
