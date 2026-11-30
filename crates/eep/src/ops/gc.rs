//! Giving back the disk of apps whose card is gone.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use eep_core::card::{self, Card};
use serde_json::{Value, json};

use super::Ctx;
use crate::paths::Paths;
use crate::{appimage, cards, nix, pacman, state};

/// How long the previous version stays for `eep rollback`.
const KEEP_PREVIOUS: Duration = Duration::from_secs(7 * 24 * 3600);

pub fn gc(ctx: &Ctx, dry_run: bool) -> Result<Value> {
    let _lock = state::lock(&ctx.p)?;
    let t0 = Instant::now();
    if !dry_run {
        clean_stale_roots(&ctx.p);
        // what a stopped install left: package files, an unpacked AppImage
        pacman::tidy(&ctx.p);
        clean_stale_stages(&ctx.p);
    }
    let mut expired = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&ctx.p.roots) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".prev") else {
                continue;
            };
            let age = e
                .path()
                .symlink_metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .unwrap_or_default();
            if age > KEEP_PREVIOUS {
                if !dry_run {
                    std::fs::remove_file(e.path())?;
                    if let Some(f) = cards::find(&ctx.p, id).filter(|f| !f.bundle) {
                        let mut c = f.card;
                        c.previous = None;
                        c.previous_version = None;
                        c.previous_release = None;
                        cards::save(&ctx.p, &c, Some(&f.file))?;
                    }
                }
                expired.push(id.to_owned());
            }
        }
    }
    // An app whose card is in the Trash stays until the Trash is emptied,
    // so a restore never downloads (macOS keeps an .app in the Trash whole).
    let keep = ctx.p.roots.join(format!(".trash-{}", std::process::id()));
    let mut kept = 0;
    // (an app in /Applications is root's, removed by `eep remove`: there is
    // nothing of it here to collect)
    let trash: Vec<Card> = trash_cards(&ctx.p)
        .into_iter()
        .filter(|c| !c.is_system())
        .collect();
    for c in trash.iter().filter(|c| c.is_nix()) {
        if Path::new(&c.out).exists()
            && nix::realise(&c.out, &keep.join(format!("k{kept}"))).is_ok()
        {
            kept += 1;
        }
    }
    // unpacked AppImages nothing keeps (their own folder, not the store)
    let (image_bytes, image_dirs) = appimage::gc(&ctx.p, &trash, dry_run);
    let g = nix::gc(dry_run);
    let _ = std::fs::remove_dir_all(&keep);
    // Nix not answering must not hide what the other two gave back
    let (freed, paths, nix_error) = match g {
        Ok(g) => (g.freed_bytes, g.paths, None),
        Err(e) => (0, 0, Some(format!("{e:#}"))),
    };
    Ok(json!({
        "ok": true, "dry_run": dry_run, "freed": freed, "paths": paths,
        "nix_error": nix_error,
        "expired_previous": expired, "kept_for_trash": kept,
        "appimage": { "freed": image_bytes, "removed": image_dirs },
        "seconds": t0.elapsed().as_secs_f64(),
    }))
}

/// Cards in the user's Trash: what they stand for is kept whole until the
/// Trash is emptied. The home Trash (`$XDG_DATA_HOME/Trash/files`) and,
/// when the apps folder is on another volume, that volume's own
/// (`<top>/.Trash-<uid>/files`, `<top>/.Trash/<uid>/files`).
fn trash_cards(p: &Paths) -> Vec<Card> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let uid = p.me;
    let mut dirs: Vec<PathBuf> = data.iter().map(|d| d.join("Trash/files")).collect();
    for top in p.apps.ancestors().skip(1) {
        dirs.push(top.join(format!(".Trash-{uid}/files")));
        dirs.push(top.join(format!(".Trash/{uid}/files")));
    }
    dirs.iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|rd| rd.flatten().map(|e| e.path()))
        .filter(|f| f.extension().is_some_and(|x| x == card::EXTENSION))
        .filter_map(|f| Card::parse(&std::fs::read_to_string(f).ok()?).ok())
        .collect()
}

/// `.batch-<pid>` / `.trash-<pid>` roots bridge one command; a command
/// killed half way leaves them, and their pieces would never be collected.
pub(super) fn clean_stale_roots(p: &Paths) {
    let Ok(rd) = std::fs::read_dir(&p.roots) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let pid = name
            .strip_prefix(".batch-")
            .or_else(|| name.strip_prefix(".trash-"))
            .and_then(|n| n.parse::<u32>().ok());
        if let Some(pid) = pid
            && gone(pid)
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// `stage/<pid>`: where an eep downloads and unpacks an AppImage; one that
/// was killed half way leaves it.
fn clean_stale_stages(p: &Paths) {
    let Ok(rd) = std::fs::read_dir(p.stage()) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // a folder of one eep's, or the card an install handed the helper
        let pid = name
            .parse::<u32>()
            .ok()
            .or_else(|| name.split('.').nth(1).and_then(|n| n.parse().ok()));
        if pid.is_some_and(gone) {
            let path = e.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        }
    }
}

/// The eep `pid` is not running (and is not this one).
fn gone(pid: u32) -> bool {
    pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appimage::tests::{test_ctx, tmp};

    /// A card in the Trash of the volume the apps folder is on keeps its
    /// app; a killed eep's stage is tidied, a running one's is not.
    #[test]
    fn the_trash_and_what_a_killed_eep_left() {
        let ctx = test_ctx(&tmp("gc-trash"));
        let p = &ctx.p;
        let root = p.apps.parent().expect("root").to_path_buf();
        let bin = root.join(format!(".Trash-{}/files", p.me));
        std::fs::create_dir_all(&bin).expect("trash");
        let card = "eep = 0\nid = \"sys-krita\"\nname = \"Krita\"\nsource = \"system\"\n\
                    entry = \"krita.desktop\"\ninstalled = 2026-11-30T10:00:00Z\n";
        std::fs::write(bin.join("Krita.eep"), card).expect("card");
        std::fs::write(bin.join("Broken.eep"), "not toml [").expect("card");
        assert!(trash_cards(p).iter().any(|c| c.id == "sys-krita"));

        let dead = p.stage().join("4000000000");
        let mine = p.stage().join(std::process::id().to_string());
        let card = p.stage().join("gimp.4000000000.card.toml");
        for d in [&dead, &mine] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(&card, "").expect("card");
        clean_stale_stages(p);
        assert!(!dead.exists() && !card.exists() && mine.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
