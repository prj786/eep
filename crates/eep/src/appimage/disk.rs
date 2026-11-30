//! The disk unpacked AppImages take, and giving it back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use eep_core::card::Card;

use super::{dir, store};
use crate::cards;
use crate::paths::Paths;

/// Remove unpacked AppImages nothing keeps: no root links to them (the
/// card is gone) and no card — in the apps folder or the Trash — names
/// them. Also what a killed eep left half done. → (bytes freed, folders
/// removed).
pub fn gc(p: &Paths, trash: &[Card], dry_run: bool) -> (u64, usize) {
    let mut keep: BTreeSet<PathBuf> = BTreeSet::new();
    if let Ok(rd) = std::fs::read_dir(&p.roots) {
        keep.extend(
            rd.flatten()
                .filter_map(|e| std::fs::read_link(e.path()).ok()),
        );
    }
    keep.extend(
        trash
            .iter()
            .chain(cards::all(p).0.iter().map(|f| &f.card))
            .filter(|c| c.is_appimage())
            .filter_map(|c| dir(p, c)),
    );
    let gone = |name: &str, prefixes: &[&str]| {
        prefixes.iter().any(|pre| {
            name.strip_prefix(pre)
                .and_then(|n| n.parse::<u32>().ok())
                .is_some_and(|pid| {
                    pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists()
                })
        })
    };
    let (mut freed, mut removed) = (0, 0);
    let mut drop_it = |path: &Path| {
        freed += du(path);
        removed += 1;
        if !dry_run {
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        }
    };
    let Ok(apps) = std::fs::read_dir(store(p)) else {
        return (0, 0);
    };
    for app in apps.flatten() {
        let app = app.path();
        let name = app
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name.starts_with('.') {
            // `.adopt-<pid>`: a staging folder; only of an eep that is gone
            if gone(&name, &[".adopt-"]) {
                drop_it(&app);
            }
            continue;
        }
        let Ok(versions) = std::fs::read_dir(&app) else {
            continue;
        };
        let mut left = 0;
        for v in versions.flatten() {
            let v = v.path();
            let vname = v
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let unused = if vname.starts_with('.') {
                gone(&vname, &[".work-", ".download-"])
            } else {
                !keep.contains(&v)
            };
            if unused {
                drop_it(&v);
            } else {
                left += 1;
            }
        }
        if left == 0 && !dry_run {
            let _ = std::fs::remove_dir(&app);
        }
    }
    (freed, removed)
}

/// Bytes under `path` (links not followed).
fn du(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|rd| rd.flatten().map(|e| du(&e.path())).sum())
        .unwrap_or(0)
}
