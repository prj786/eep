//! What eep and eep-build both need to know about AppImages: which file of
//! a GitHub release is the one for this computer, and what an unpacked
//! AppImage says about itself. The client installs with it; the builder
//! fills the index with it, so a thousand computers ask GitHub nothing.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::card::valid_sha256;
use crate::desktop;
use crate::http::Http;

// ── the newest release ───────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct GhRelease {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
pub struct GhAsset {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// `sha256:<hex>` (GitHub says it for files uploaded since 2025).
    #[serde(default)]
    pub digest: Option<String>,
}

/// Which of a release's AppImages is wanted.
#[derive(Debug, Clone, Copy, Default)]
pub struct Want<'a> {
    /// `x86_64` or `aarch64` (`std::env::consts::ARCH`).
    pub arch: &'a str,
    /// The file installed now (its name): the same flavour stays.
    pub have: Option<&'a str>,
    /// A part of the file's name the catalog asks for.
    pub asset: Option<&'a str>,
}

/// The AppImage of a repository's newest release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub size: u64,
    /// The file's sha256, when GitHub says it.
    pub sha256: Option<String>,
}

/// Ask GitHub for the newest release of `repo` and pick its AppImage.
/// `Ok(None)`: no such repository, no release, or no AppImage in it for
/// this computer. `token` (the builder's) lifts GitHub's limit of 60
/// questions an hour; it goes to GitHub's API only.
pub fn latest(
    http: &Http,
    repo: &str,
    want: &Want<'_>,
    token: Option<&str>,
) -> Result<Option<Release>> {
    let api = std::env::var("EEP_GITHUB_API").unwrap_or_else(|_| "https://api.github.com".into());
    let url = format!("{}/repos/{repo}/releases/latest", api.trim_end_matches('/'));
    let bearer = token.map(|t| format!("Bearer {t}"));
    let mut headers = vec![("Accept", "application/vnd.github+json")];
    if let Some(b) = &bearer {
        headers.push(("Authorization", b));
    }
    let body = match http.get_or_status(&url, &headers)? {
        Ok(body) => body,
        Err(404) => return Ok(None),
        // "ask again later" must never read as "it has no release"
        Err(status) => bail!(
            "GitHub did not answer about {repo} (HTTP {status}: too many questions this hour?)"
        ),
    };
    let rel: GhRelease = serde_json::from_slice(&body).context("GitHub's answer")?;
    Ok(pick_asset(&rel, want).map(|a| Release {
        version: version_of(&rel.tag_name),
        url: a.browser_download_url.clone(),
        size: a.size,
        sha256: a
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|h| valid_sha256(h))
            .map(str::to_owned),
    }))
}

/// The version a release's tag names: `v1.8.4` → `1.8.4`; the tag of a
/// repository that releases several things under one roof
/// (`core@13.5.0`, `@org/desktop@3.2.0`) → what is after the last `@`; a
/// tag that says the app's name first (`ecode-0.9.0`, `gittyup_v2.0.0`) →
/// the numbers. A tag that is no version (`build-abc123`) stays as it is.
pub fn version_of(tag: &str) -> String {
    let tag = tag.rsplit('@').next().unwrap_or(tag);
    fn numbers(s: &str) -> Option<&str> {
        let s = s.trim_start_matches(['v', 'V']);
        (s.starts_with(|c: char| c.is_ascii_digit()) && s.contains('.')).then_some(s)
    }
    if let Some(v) = numbers(tag) {
        return v.to_owned();
    }
    tag.match_indices(['-', '_'])
        .find_map(|(i, _)| {
            let named = !tag[..i].contains(|c: char| c.is_ascii_digit());
            numbers(&tag[i + 1..]).filter(|_| named)
        })
        .unwrap_or_else(|| tag.trim_start_matches(['v', 'V']))
        .to_owned()
}

/// A file name without its numbers: `LiteXL-v2.1.8-x86_64.AppImage` and
/// `LiteXL-v2.1.9-x86_64.AppImage` are the same flavour of the same app,
/// `LiteXL-v2.1.9-addons-x86_64.AppImage` is another.
pub fn flavour(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let mut out = String::new();
    for part in lower.split(['-', '_', '.', ' ']) {
        let versionish = part
            .trim_start_matches('v')
            .trim_start_matches("rc")
            .chars()
            .all(|c| c.is_ascii_digit());
        // "x86_64" splits into "x86" and "64": the 64 stays with it
        if !versionish || out.ends_with("x86-") {
            out.push_str(part);
            out.push('-');
        }
    }
    out
}

/// The `.AppImage` of a release: among the files the catalog asks for
/// (`asset`), the same flavour as the file installed now (`have`) when the
/// release has it, else one that names this architecture, else one that
/// names none (the only kind then).
pub fn pick_asset<'a>(rel: &'a GhRelease, want: &Want<'_>) -> Option<&'a GhAsset> {
    const X86: [&str; 4] = ["x86_64", "x86-64", "amd64", "x64"];
    const ARM: [&str; 2] = ["aarch64", "arm64"];
    const NEITHER: [&str; 4] = ["i386", "i686", "armhf", "armv7"];
    let (mine, other): (&[&str], &[&str]) = if want.arch == "aarch64" {
        (&ARM, &X86)
    } else {
        (&X86, &ARM)
    };
    let asked = want.asset.map(str::to_ascii_lowercase);
    let images: Vec<&GhAsset> = rel
        .assets
        .iter()
        .filter(|a| {
            let name = a.name.to_ascii_lowercase();
            name.ends_with(".appimage")
                && a.browser_download_url.starts_with("https://")
                && asked.as_ref().is_none_or(|part| name.contains(part))
        })
        .collect();
    let has = |a: &GhAsset, words: &[&str]| {
        let n = a.name.to_ascii_lowercase();
        words.iter().any(|w| n.contains(w))
    };
    let same = want.have.map(flavour);
    images
        .iter()
        .find(|a| same.as_deref() == Some(flavour(&a.name).as_str()))
        .or_else(|| images.iter().find(|a| has(a, mine)))
        .or_else(|| images.iter().find(|a| !has(a, other) && !has(a, &NEITHER)))
        .copied()
}

// ── an unpacked AppImage ─────────────────────────────────────────────────

/// What an unpacked AppImage says about itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct About {
    /// Its launcher entry, relative to the tree.
    pub desktop: Option<String>,
    /// Its icon file, relative to the tree.
    pub icon: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    /// `Comment=` of its entry.
    pub comment: Option<String>,
}

/// `rel` under `tree`, when it is a regular file that really is inside the
/// tree (an AppImage may ship links that point anywhere): the real file's
/// path, relative to the tree.
pub fn inside_file(tree: &Path, rel: &Path) -> Option<String> {
    let real = tree.join(rel).canonicalize().ok()?;
    let root = tree.canonicalize().ok()?;
    let inner = real.strip_prefix(&root).ok()?;
    (real.is_file() && !inner.as_os_str().is_empty()).then(|| inner.to_string_lossy().into_owned())
}

pub fn about(tree: &Path) -> About {
    let mut a = About::default();
    let Ok(rd) = std::fs::read_dir(tree) else {
        return a;
    };
    let mut top: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    top.sort();
    let ext = |f: &Path, want: &str| {
        f.extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(want))
    };
    let mut icon_name = None;
    for f in top.iter().filter(|f| ext(f, "desktop")) {
        let Some(name) = f.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        // read through a link, but only one that stays inside the tree
        let Some(real) = inside_file(tree, Path::new(&name)) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(tree.join(&real)) else {
            continue;
        };
        let get = |k: &str| desktop::get(&text, "Desktop Entry", k).filter(|v| !v.is_empty());
        a.name = get("Name");
        a.version = get("X-AppImage-Version");
        a.comment = get("Comment");
        icon_name = get("Icon");
        // the entry keeps the name the app gave it at the top of the tree
        // (windows are matched to their entry by that name)
        a.desktop = Some(name);
        break;
    }
    // the icon: by the entry's name (scalable first, then the largest), the
    // AppImage's own .DirIcon, any picture at the top
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(n) = &icon_name
        && !n.contains('/')
    {
        candidates.push(PathBuf::from(format!("{n}.svg")));
        for size in [
            "scalable", "512x512", "256x256", "128x128", "96x96", "64x64", "48x48",
        ] {
            for e in ["svg", "png"] {
                candidates.push(PathBuf::from(format!(
                    "usr/share/icons/hicolor/{size}/apps/{n}.{e}"
                )));
            }
        }
        candidates.push(PathBuf::from(format!("{n}.png")));
    }
    candidates.push(PathBuf::from(".DirIcon"));
    candidates.extend(
        top.iter()
            .filter(|f| ext(f, "svg") || ext(f, "png"))
            .filter_map(|f| f.file_name().map(PathBuf::from)),
    );
    a.icon = candidates.iter().find_map(|rel| {
        let inner = inside_file(tree, rel)?;
        icon_type(&tree.join(&inner)).map(|_| inner)
    });
    a
}

/// `png` or `svg`, by what the file holds (a `.DirIcon` has no extension).
pub fn icon_type(file: &Path) -> Option<&'static str> {
    let mut head = [0u8; 512];
    let n = std::fs::File::open(file).ok()?.read(&mut head).ok()?;
    icon_type_of(&head[..n])
}

/// [`icon_type`] for bytes already read.
pub fn icon_type_of(head: &[u8]) -> Option<&'static str> {
    let head = &head[..head.len().min(512)];
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if head.windows(4).any(|w| w == b"<svg") || head.starts_with(b"<?xml") {
        Some("svg")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want<'a>(arch: &'a str, have: Option<&'a str>, asset: Option<&'a str>) -> Want<'a> {
        Want { arch, have, asset }
    }

    #[test]
    fn the_file_for_this_computer() {
        let rel: GhRelease = serde_json::from_str(
            r#"{"tag_name":"v2.1.0","assets":[
              {"name":"app-2.1.0-arm64.AppImage","browser_download_url":"https://x/arm","size":1},
              {"name":"app-2.1.0.AppImage.zsync","browser_download_url":"https://x/zsync","size":1},
              {"name":"app-2.1.0-x86_64.AppImage","browser_download_url":"https://x/amd","size":9,
               "digest":"sha256:abababababababababababababababababababababababababababababababab"},
              {"name":"app-2.1.0.deb","browser_download_url":"https://x/deb","size":1}]}"#,
        )
        .expect("json");
        let url = |arch: &str| {
            pick_asset(&rel, &want(arch, None, None)).map(|a| a.browser_download_url.as_str())
        };
        assert_eq!(url("x86_64"), Some("https://x/amd"));
        assert_eq!(url("aarch64"), Some("https://x/arm"));
        let plain: GhRelease = serde_json::from_str(
            r#"{"tag_name":"1","assets":[{"name":"App.AppImage","browser_download_url":"https://x/a","size":1}]}"#,
        )
        .expect("json");
        assert!(
            pick_asset(&plain, &want("x86_64", None, None)).is_some(),
            "no architecture named: the only kind"
        );
    }

    #[test]
    fn two_flavours_for_one_computer() {
        let two: GhRelease = serde_json::from_str(
            r#"{"tag_name":"v2.1.8","assets":[
              {"name":"LiteXL-v2.1.8-addons-x86_64.AppImage","browser_download_url":"https://x/addons","size":1},
              {"name":"LiteXL-v2.1.8-x86_64.AppImage","browser_download_url":"https://x/plain","size":1}]}"#,
        )
        .expect("json");
        let pick = |have: Option<&str>, asset: Option<&str>| {
            pick_asset(&two, &want("x86_64", have, asset)).map(|a| a.browser_download_url.as_str())
        };
        // the one that is installed stays
        assert_eq!(
            pick(Some("LiteXL-v2.1.8-rc3-x86_64.AppImage"), None),
            Some("https://x/plain")
        );
        assert_eq!(
            pick(Some("LiteXL-v2.1.7-addons-x86_64.AppImage"), None),
            Some("https://x/addons")
        );
        // no match: the first one for this computer
        assert_eq!(
            pick(Some("Renamed.AppImage"), None),
            Some("https://x/addons")
        );
        // the catalog asks for one by a part of its name (any case)
        assert_eq!(pick(None, Some("-Addons-")), Some("https://x/addons"));
        assert_eq!(pick(None, Some("nightly")), None);
    }

    #[test]
    fn versions_of_tags() {
        assert_eq!(version_of("v1.8.4"), "1.8.4");
        assert_eq!(version_of("2.1.0"), "2.1.0");
        assert_eq!(version_of("core@13.5.0"), "13.5.0");
        assert_eq!(version_of("@standardnotes/desktop@3.203.0"), "3.203.0");
        assert_eq!(version_of("build-abc123"), "build-abc123");
        assert_eq!(version_of("ecode-0.9.0"), "0.9.0");
        assert_eq!(version_of("gittyup_v2.0.0"), "2.0.0");
        assert_eq!(version_of("release-2026.11"), "2026.11");
        assert_eq!(version_of("v2"), "2");
        assert_eq!(version_of("1.17.4-beta-2"), "1.17.4-beta-2");
        assert_eq!(version_of("latest"), "latest");
    }

    #[test]
    fn icons_by_what_they_hold() {
        assert_eq!(icon_type_of(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(icon_type_of(b"<?xml version=\"1.0\"?><svg/>"), Some("svg"));
        assert_eq!(icon_type_of(b"  <svg xmlns='x'/>"), Some("svg"));
        assert_eq!(icon_type_of(b"GIF89a"), None);
    }
}
