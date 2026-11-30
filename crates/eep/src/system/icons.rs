//! An app's icon, found the way the launcher finds it.

use std::path::{Path, PathBuf};

use eep_core::card::ICON_MAX;
use eep_core::desktop;

use super::{Dirs, read};

/// Finds an app's icon file the way the launcher does (the freedesktop
/// icon theme spec): the user's theme, the themes it inherits, hicolor,
/// then pixmaps. Each theme's `index.theme` says which folders to look in,
/// so a theme of 200,000 files costs a few `stat`s per icon, not a walk.
/// A card carries SVG or PNG of at most [`ICON_MAX`] bytes; when the best
/// icon is bigger, ImageMagick (an ewe dependency) makes a 256 px PNG.
pub(super) struct IconFinder<'a> {
    dirs: &'a Dirs,
    /// The theme chain with each theme's folders, read once.
    chain: Option<Vec<Theme>>,
}

#[derive(Debug)]
struct Theme {
    /// `<base>/<theme>` for every base that has it.
    roots: Vec<PathBuf>,
    /// (folder, rank): SVG folders first, then bigger sizes, apps first.
    folders: Vec<(String, u32)>,
}

impl<'a> IconFinder<'a> {
    pub(super) fn new(dirs: &'a Dirs) -> Self {
        Self { dirs, chain: None }
    }

    pub(super) fn find(&mut self, icon: &str) -> Option<(String, Vec<u8>)> {
        let found = self.candidates(icon);
        let fits = found.iter().find_map(|f| {
            let ext = f.extension()?.to_str()?.to_ascii_lowercase();
            if ext != "svg" && ext != "png" {
                return None;
            }
            let bytes = std::fs::read(f).ok()?;
            (bytes.len() <= ICON_MAX).then(|| (f.to_string_lossy().into_owned(), bytes))
        });
        fits.or_else(|| found.first().and_then(|f| shrink(f)))
    }

    fn candidates(&mut self, icon: &str) -> Vec<PathBuf> {
        if icon.starts_with('/') {
            return vec![PathBuf::from(icon)];
        }
        let name = icon
            .strip_suffix(".png")
            .or_else(|| icon.strip_suffix(".svg"))
            .or_else(|| icon.strip_suffix(".xpm"))
            .unwrap_or(icon);
        if name.is_empty() || name.contains('/') {
            return Vec::new();
        }
        let chain = self.chain.get_or_insert_with(|| theme_chain(self.dirs));
        for theme in chain.iter() {
            let mut hits: Vec<(u32, PathBuf)> = Vec::new();
            for root in &theme.roots {
                for (folder, rank) in &theme.folders {
                    for ext in ["svg", "png"] {
                        let f = root.join(folder).join(format!("{name}.{ext}"));
                        if f.is_file() {
                            hits.push((*rank, f));
                        }
                    }
                }
            }
            if !hits.is_empty() {
                // the first theme that has the icon wins (the spec)
                hits.sort_by_key(|(r, _)| std::cmp::Reverse(*r));
                return hits.into_iter().map(|(_, f)| f).collect();
            }
        }
        self.dirs
            .pixmaps
            .iter()
            .flat_map(|d| [d.join(format!("{name}.svg")), d.join(format!("{name}.png"))])
            .filter(|f| f.is_file())
            .collect()
    }
}

/// The user's theme, what it inherits (breadth first), then hicolor.
fn theme_chain(dirs: &Dirs) -> Vec<Theme> {
    let mut names: Vec<String> = Vec::new();
    let mut queue: std::collections::VecDeque<String> = dirs.theme.iter().cloned().collect();
    while let Some(t) = queue.pop_front() {
        if names.contains(&t) || names.len() >= 8 || t.contains('/') || t.starts_with('.') {
            continue;
        }
        let index = dirs
            .icons
            .iter()
            .find_map(|b| read(&b.join(&t).join("index.theme")));
        if let Some(text) = &index
            && let Some(inh) = desktop::get(text, "Icon Theme", "Inherits")
        {
            queue.extend(
                inh.split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
            );
        }
        names.push(t);
    }
    names.retain(|n| n != "hicolor");
    names.push("hicolor".into());
    names
        .into_iter()
        .filter_map(|t| {
            let roots: Vec<PathBuf> = dirs
                .icons
                .iter()
                .map(|b| b.join(&t))
                .filter(|r| r.is_dir())
                .collect();
            let index = roots.iter().find_map(|r| read(&r.join("index.theme")));
            let folders = match index {
                Some(text) => theme_folders(&text),
                // hicolor without an index (a bare test tree): its usual app folders
                None if t == "hicolor" => std::iter::once(("scalable/apps".to_owned(), u32::MAX))
                    .chain([512, 256, 128, 64, 48].map(|s| (format!("{s}x{s}/apps"), s * 2)))
                    .collect(),
                None => Vec::new(),
            };
            (!roots.is_empty() && !folders.is_empty()).then_some(Theme { roots, folders })
        })
        .collect()
}

/// `Directories=` of an `index.theme`, ranked: scalable first, then by
/// size; an `Applications` folder above any other of the same kind.
fn theme_folders(index: &str) -> Vec<(String, u32)> {
    let list = desktop::get(index, "Icon Theme", "Directories").unwrap_or_default();
    let scaled = desktop::get(index, "Icon Theme", "ScaledDirectories").unwrap_or_default();
    let mut out: Vec<(String, u32)> = list
        .split(',')
        .chain(scaled.split(','))
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.contains("..") && !d.starts_with('/'))
        .map(|d| {
            let get = |k: &str| desktop::get(index, d, k);
            let size: u32 = get("Size").and_then(|s| s.parse().ok()).unwrap_or(0);
            let scale: u32 = get("Scale")
                .and_then(|s| s.parse().ok())
                .unwrap_or(1)
                .max(1);
            let apps = u32::from(get("Context").as_deref() == Some("Applications"));
            let base = if get("Type").as_deref() == Some("Scalable") {
                1 << 20
            } else {
                size.saturating_mul(scale).min((1 << 19) - 1)
            };
            (d.to_owned(), base * 2 + apps)
        })
        .collect();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// Too big for a card: a 256 px PNG through ImageMagick, if it is there.
pub(crate) fn shrink(f: &Path) -> Option<(String, Vec<u8>)> {
    let o = std::process::Command::new("magick")
        .args(["-background", "none", "-density", "192"])
        .arg(f)
        .args(["-resize", "256x256>", "-strip", "png:-"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    (o.status.success() && !o.stdout.is_empty() && o.stdout.len() <= ICON_MAX)
        .then(|| ("icon.png".to_owned(), o.stdout))
}
