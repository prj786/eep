//! Apps from Arch's repositories (`source = "arch"`), for the index: which
//! version the repositories have, the app's launcher entry and its icon.
//!
//! The index names the package and its entry; it never pins a version. A
//! client installs what its own package lists have, so the app always
//! matches the system it lands on. What is read here is for showing the
//! app before it is installed (a store, a downloadable card).
//!
//! The entry and the icon are inside the package file, so each package is
//! downloaded once per version (checked against the repository's sha256)
//! and what was found is kept in the builder's cache.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use eep_core::catalog::{self, Kind, Source};
use eep_core::desktop;
use eep_core::http::Http;
use eep_core::index::App;
use serde::{Deserialize, Serialize};

use crate::index::{log, pick_desktop, shrink_png};
use crate::util::{sha256_hex, write_atomic};

/// One origin for the lists and the files: a mirror picked per request
/// (geo.mirror) can answer the lists from one place and "not found" for a
/// file from another that is a sync behind.
pub const DEFAULT_MIRROR: &str = "https://fastly.mirror.pkgbuild.com";
/// Every file the repositories ever had.
const ARCHIVE: &str = "https://archive.archlinux.org/packages";
const REPOS: [&str; 3] = ["core", "extra", "multilib"];
const ARCH: &str = "x86_64";
/// Launcher entries are small; icons are kept up to this.
const MAX_ENTRY: u64 = 256 * 1024;
const MAX_ICON: u64 = 4 * 1024 * 1024;
/// Which reader of package files this is: part of the cache's key, raised
/// whenever the reader learns to find something it missed before.
const READER: &str = "2";
/// The largest package file read.
const MAX_PACKAGE: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Package {
    pub repo: String,
    pub name: String,
    pub version: String,
    pub file: String,
    pub csize: u64,
    pub isize: u64,
    pub sha256: String,
    pub desc: String,
    pub url: String,
}

/// The package lists of Arch's repositories, as a mirror has them now.
#[derive(Debug)]
pub struct Repos {
    mirror: String,
    packages: BTreeMap<String, Package>,
}

impl Repos {
    pub fn fetch(http: &Http) -> Result<Self> {
        let mirror = std::env::var("EEP_ARCH_MIRROR")
            .unwrap_or_else(|_| DEFAULT_MIRROR.into())
            .trim_end_matches('/')
            .to_owned();
        let mut packages = BTreeMap::new();
        for repo in REPOS {
            let url = format!("{mirror}/{repo}/os/{ARCH}/{repo}.db");
            let bytes = http
                .get_bytes(&url)?
                .with_context(|| format!("{url} not found"))?;
            for p in parse_db(repo, &bytes).with_context(|| format!("reading {url}"))? {
                // core before extra before multilib, as pacman.conf has them
                packages.entry(p.name.clone()).or_insert(p);
            }
        }
        log(&format!(
            "arch: {} packages listed by {mirror}",
            packages.len()
        ));
        Ok(Self { mirror, packages })
    }

    pub fn get(&self, name: &str) -> Option<&Package> {
        self.packages.get(name)
    }

    fn urls(&self, p: &Package) -> Vec<String> {
        let mut urls = vec![format!("{}/{}/os/{ARCH}/{}", self.mirror, p.repo, p.file)];
        if let Some(first) = p.name.chars().next() {
            urls.push(format!("{ARCHIVE}/{first}/{}/{}", p.name, p.file));
        }
        urls
    }
}

/// A repository database: a tar (gzip or zstd) of `<name>-<version>/desc`.
fn parse_db(repo: &str, bytes: &[u8]) -> Result<Vec<Package>> {
    let reader: Box<dyn Read> = if bytes.starts_with(&[0x1f, 0x8b]) {
        Box::new(flate2::read::GzDecoder::new(bytes))
    } else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Box::new(zstd::Decoder::new(bytes)?)
    } else {
        bail!("not a package database (neither gzip nor zstd)");
    };
    let mut out = Vec::new();
    for entry in tar::Archive::new(reader).entries()? {
        let mut entry = entry?;
        if !entry.path()?.ends_with("desc") {
            continue;
        }
        let mut text = String::new();
        entry.read_to_string(&mut text)?;
        if let Some(p) = parse_desc(repo, &text) {
            out.push(p);
        }
    }
    Ok(out)
}

/// `%KEY%` on one line, its value on the next.
fn parse_desc(repo: &str, text: &str) -> Option<Package> {
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if let Some(key) = line.strip_prefix('%').and_then(|l| l.strip_suffix('%')) {
            fields.insert(key, lines.next().unwrap_or_default().trim());
        }
    }
    let get = |k: &str| fields.get(k).copied().unwrap_or_default().to_owned();
    let p = Package {
        repo: repo.to_owned(),
        name: get("NAME"),
        version: get("VERSION"),
        file: get("FILENAME"),
        csize: get("CSIZE").parse().unwrap_or(0),
        isize: get("ISIZE").parse().unwrap_or(0),
        sha256: get("SHA256SUM"),
        desc: get("DESC"),
        url: get("URL"),
    };
    (!p.name.is_empty() && !p.file.is_empty() && !p.file.contains('/')).then_some(p)
}

/// What a package's files say about its app: kept per package file and
/// wanted entry, so a package is downloaded once per version.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Inside {
    /// The launcher entry (a desktop file id).
    entry: Option<String>,
    /// `png` or `svg`; the bytes are in the cache file next to this one.
    icon: Option<String>,
}

/// The index's record of the catalog's arch app `id`. `files`: read the
/// package itself (its launcher entry, its icon); without, only what the
/// lists and the catalog say.
pub fn build_app(
    http: &Http,
    repos: &Repos,
    cache: &Path,
    id: &str,
    e: &catalog::Entry,
    icons_dir: &Path,
    files: bool,
) -> Result<App> {
    let name = e.pkg.clone().unwrap_or_default();
    let mut app = App {
        name: e.name.clone(),
        kind: Kind::Gui,
        source: Source::Arch,
        package: Some(name.clone()),
        ..App::default()
    };
    let Some(pkg) = repos.get(&name) else {
        app.unavailable = Some(format!("{name} is not in Arch's repositories"));
        return Ok(app);
    };
    app.version.clone_from(&pkg.version);
    app.description.clone_from(&pkg.desc);
    app.homepage.clone_from(&pkg.url);
    app.download = pkg.csize;
    app.disk = pkg.isize;

    // (READER: what an older reader found is not what this one would)
    let key = sha256_hex(
        format!(
            "{READER}\n{}\n{}\n{}",
            pkg.sha256,
            pkg.file,
            e.desktop.as_deref().unwrap_or("")
        )
        .as_bytes(),
    );
    let dir = cache.join("arch");
    let (meta, icon_file) = (
        dir.join(format!("{key}.json")),
        dir.join(format!("{key}.icon")),
    );
    let known: Option<Inside> = std::fs::read(&meta)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let inside = match known {
        Some(i) => i,
        // a quick build: the entry the catalog pins, or none is known
        None if !files => {
            if e.desktop.is_none() {
                app.unavailable = Some("its launcher entry was not read (--no-files)".into());
                return Ok(app);
            }
            Inside {
                entry: e.desktop.clone(),
                icon: None,
            }
        }
        None => {
            let (inside, icon) = read_package(http, repos, pkg, id, e, &dir)
                .with_context(|| format!("{id}: reading {}", pkg.file))?;
            if let Some(bytes) = &icon {
                write_atomic(&icon_file, bytes)?;
            }
            write_atomic(&meta, &serde_json::to_vec(&inside)?)?;
            inside
        }
    };
    let Some(entry) = inside.entry else {
        app.unavailable = Some(match &e.desktop {
            Some(d) => format!("{d} is not in the package {name}"),
            None => format!("the package {name} has no launcher entry"),
        });
        return Ok(app);
    };
    app.entry = Some(entry);
    if let Some(ext) = &inside.icon
        && let Ok(bytes) = std::fs::read(&icon_file)
    {
        let file = format!("{id}.{ext}");
        write_atomic(&icons_dir.join(&file), &bytes)?;
        app.icon = Some(format!("icons/{file}"));
    }
    log(&format!(
        "{id}: {} {} (arch)",
        app.version,
        if app.icon.is_some() {
            "with icon"
        } else {
            "no icon"
        }
    ));
    Ok(app)
}

/// Download the package (checked against the lists' sha256) and take its
/// launcher entry and icon out of it. The file goes to the disk, not into
/// memory: an IDE's package is most of a gigabyte.
fn read_package(
    http: &Http,
    repos: &Repos,
    pkg: &Package,
    id: &str,
    e: &catalog::Entry,
    work: &Path,
) -> Result<(Inside, Option<Vec<u8>>)> {
    let file = work.join(format!("{}-{}.pkg", std::process::id(), id));
    let fetched = fetch(http, &repos.urls(pkg), &pkg.sha256, &file);
    let files = fetched.and_then(|()| scan(std::fs::File::open(&file)?));
    let _ = std::fs::remove_file(&file);
    let files = files?;
    // what a launcher would show: an entry that is hidden, or no app at
    // all, gets no card on a computer — unless the catalog names it
    let names: Vec<String> = files
        .entries
        .iter()
        .filter(|(name, text)| e.desktop.as_deref() == Some(name.as_str()) || shown(text))
        .map(|(name, _)| name.clone())
        .collect();
    let Some(entry) = pick_desktop(&names, e.desktop.as_deref(), &[&pkg.name, id]) else {
        return Ok((Inside::default(), None));
    };
    let icon = desktop::get(&files.entries[&entry], "Desktop Entry", "Icon")
        .and_then(|name| pick_icon(&files.images, &name));
    let (ext, icon) = match icon {
        Some((ext, bytes)) => (Some(ext), Some(bytes)),
        None => (None, None),
    };
    Ok((
        Inside {
            entry: Some(entry),
            icon: ext,
        },
        icon,
    ))
}

/// What eep's own search for apps takes for one (`system::look` in the
/// client): an application the launcher shows.
fn shown(entry: &str) -> bool {
    let get = |k: &str| desktop::get(entry, "Desktop Entry", k);
    let yes = |k: &str| get(k).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    get("Type").as_deref() == Some("Application")
        && !yes("NoDisplay")
        && !yes("Hidden")
        && get("Name").is_some_and(|n| !n.is_empty())
}

/// `dest` from the first address that has the file the lists name.
fn fetch(http: &Http, urls: &[String], sha256: &str, dest: &Path) -> Result<()> {
    let mut last = None;
    for url in urls {
        match download(http, url, dest) {
            Ok(sum) if sha256.is_empty() || sum == sha256 => return Ok(()),
            Ok(_) => last = Some(anyhow::anyhow!("{url}: not the file the lists name")),
            Err(err) => last = Some(err),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no address")))
}

/// Stream `url` into `dest`. → its sha256.
fn download(http: &Http, url: &str, dest: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let (mut body, _) = http
        .get_reader(url)?
        .with_context(|| format!("{url}: not found"))?;
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out =
        std::fs::File::create(dest).with_context(|| format!("writing {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = body
            .read(&mut buf)
            .with_context(|| format!("reading {url}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        done += n as u64;
        if done > MAX_PACKAGE {
            bail!("{url}: larger than the builder reads");
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The files of a package that say what its app is.
#[derive(Debug, Default)]
struct Files {
    /// `usr/share/applications/<name>.desktop` → its text, by `<name>.desktop`.
    entries: BTreeMap<String, String>,
    /// Icons, by path inside the package.
    images: BTreeMap<String, Vec<u8>>,
}

/// Walk a `.pkg.tar.zst` once, keeping launcher entries and app icons.
fn scan(package: impl Read) -> Result<Files> {
    let mut files = Files::default();
    // entries that are links (name → the file they point at, as a path in
    // the package), and launcher entries kept outside usr/share/applications
    let mut links: BTreeMap<String, String> = BTreeMap::new();
    let mut elsewhere: BTreeMap<String, String> = BTreeMap::new();
    let reader = zstd::Decoder::new(package).context("not a .pkg.tar.zst")?;
    for entry in tar::Archive::new(reader).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.to_string_lossy().into_owned();
        // LibreOffice's launcher entries are links to files it keeps
        // elsewhere in the package: remembered, and read once the whole
        // package was seen
        if entry.header().entry_type().is_symlink()
            && let Some(name) = entry_name(&path)
            && let Ok(Some(target)) = entry.link_name()
        {
            links.insert(name.to_owned(), within(&path, &target.to_string_lossy()));
            continue;
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let size = entry.size();
        if entry_name(&path).is_none() && path.ends_with(".desktop") && size <= MAX_ENTRY {
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                elsewhere.insert(path, text);
            }
            continue;
        }
        if let Some(name) = path.strip_prefix("usr/share/applications/")
            && name.ends_with(".desktop")
            && !name.contains('/')
            && size <= MAX_ENTRY
        {
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                files.entries.insert(name.to_owned(), text);
            }
        } else if is_app_icon(&path) && size <= MAX_ICON {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            files.images.insert(path, bytes);
        }
    }
    for (name, target) in links {
        if let Some(text) = elsewhere.get(&target) {
            files.entries.entry(name).or_insert_with(|| text.clone());
        }
    }
    Ok(files)
}

/// `<name>.desktop` for a path right under `usr/share/applications/`.
fn entry_name(path: &str) -> Option<&str> {
    path.strip_prefix("usr/share/applications/")
        .filter(|n| n.ends_with(".desktop") && !n.contains('/'))
}

/// Where a link at `path` pointing to `target` leads, as a path in the
/// package (no leading `/`, no `..`).
fn within(path: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        let mut dir: Vec<&str> = path.split('/').collect();
        dir.pop();
        dir
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn is_app_icon(path: &str) -> bool {
    let picture = path.ends_with(".png") || path.ends_with(".svg");
    picture
        && (path.starts_with("usr/share/pixmaps/")
            || (path.starts_with("usr/share/icons/hicolor/") && path.contains("/apps/")))
}

/// The icon `name` (a theme name or a path) among a package's pictures:
/// scalable first, then the largest up to 256 px, then the larger ones,
/// then pixmaps — the order the Nix builder takes them in. → (type, bytes),
/// a PNG too big for a card made smaller.
fn pick_icon(images: &BTreeMap<String, Vec<u8>>, name: &str) -> Option<(String, Vec<u8>)> {
    let found = |path: &str| images.get(path).map(|b| (path.to_owned(), b.clone()));
    let hit = if let Some(abs) = name.strip_prefix('/') {
        found(abs)
    } else {
        let name = name
            .strip_suffix(".png")
            .or_else(|| name.strip_suffix(".svg"))
            .unwrap_or(name);
        let mut sizes: Vec<(u32, String)> = images
            .keys()
            .filter_map(|p| {
                let dir = p
                    .strip_prefix("usr/share/icons/hicolor/")?
                    .split('/')
                    .next()?;
                let (w, h) = dir.split_once('x')?;
                (w == h && p.ends_with(&format!("/apps/{name}.png")))
                    .then(|| w.parse().ok().map(|n| (n, p.clone())))?
            })
            .collect();
        sizes.sort_by_key(|(n, _)| (*n > 256, std::cmp::Reverse(*n)));
        found(&format!("usr/share/icons/hicolor/scalable/apps/{name}.svg"))
            .or_else(|| sizes.first().and_then(|(_, p)| found(p)))
            .or_else(|| found(&format!("usr/share/pixmaps/{name}.svg")))
            .or_else(|| found(&format!("usr/share/pixmaps/{name}.png")))
    };
    let (path, mut bytes) = hit?;
    let ext = if path.ends_with(".svg") { "svg" } else { "png" };
    if ext == "png" && bytes.len() > eep_core::card::ICON_MAX {
        bytes = shrink_png(&bytes).unwrap_or(bytes);
    }
    Some((ext.to_owned(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, path, *data).expect("append");
        }
        b.into_inner().expect("tar")
    }

    #[test]
    fn reads_a_repository_database() {
        let desc = "%FILENAME%\ngimp-3.2.8-1-x86_64.pkg.tar.zst\n\n%NAME%\ngimp\n\n%VERSION%\n3.2.8-1\n\n\
                    %DESC%\nGNU Image Manipulation Program\n\n%CSIZE%\n24000000\n\n%ISIZE%\n110000000\n\n\
                    %SHA256SUM%\nabc\n\n%URL%\nhttps://www.gimp.org/\n\n%DEPENDS%\nbabl\ngegl\n";
        let plain = tar_of(&[
            ("gimp-3.2.8-1/desc", desc.as_bytes()),
            ("broken-1-1/desc", b"%NAME%\nbroken\n"),
        ]);
        let gz = {
            use std::io::Write;
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(&plain).expect("gz");
            e.finish().expect("gz")
        };
        let zst = zstd::encode_all(plain.as_slice(), 1).expect("zstd");
        for db in [gz, zst] {
            let pkgs = parse_db("extra", &db).expect("db");
            assert_eq!(pkgs.len(), 1, "a package without a file is skipped");
            let p = &pkgs[0];
            assert_eq!(
                (p.name.as_str(), p.version.as_str(), p.repo.as_str()),
                ("gimp", "3.2.8-1", "extra")
            );
            assert_eq!((p.csize, p.isize), (24_000_000, 110_000_000));
            assert_eq!(p.desc, "GNU Image Manipulation Program");
        }
        assert!(parse_db("extra", b"plain text").is_err());
    }

    #[test]
    fn finds_the_entry_and_the_icon_in_a_package() {
        let entry = b"[Desktop Entry]\nType=Application\nName=GIMP\nIcon=gimp\nExec=gimp %U\n";
        let tarball = tar_of(&[
            (".PKGINFO", b"pkgname = gimp\n"),
            ("usr/bin/gimp", b"\x7fELF"),
            ("usr/share/applications/gimp.desktop", entry),
            ("usr/share/applications/sub/other.desktop", entry),
            ("usr/share/icons/hicolor/16x16/apps/gimp.png", b"\x89PNG16"),
            (
                "usr/share/icons/hicolor/256x256/apps/gimp.png",
                b"\x89PNG256",
            ),
            (
                "usr/share/icons/hicolor/512x512/apps/gimp.png",
                b"\x89PNG512",
            ),
            (
                "usr/share/icons/hicolor/256x256/apps/other.png",
                b"\x89PNGother",
            ),
            (
                "usr/share/icons/hicolor/256x256/mimetypes/gimp.png",
                b"mime",
            ),
            ("usr/share/pixmaps/gimp.svg", b"<svg/>"),
        ]);
        let pkg = zstd::encode_all(tarball.as_slice(), 1).expect("zstd");
        let files = scan(pkg.as_slice()).expect("scan");
        assert_eq!(
            files.entries.keys().collect::<Vec<_>>(),
            ["gimp.desktop"],
            "entries of subfolders have other ids"
        );
        assert!(
            !files
                .images
                .contains_key("usr/share/icons/hicolor/256x256/mimetypes/gimp.png")
        );
        // the largest up to 256 px wins over the bigger one and the pixmap
        let (ext, bytes) = pick_icon(&files.images, "gimp").expect("icon");
        assert_eq!(
            (ext.as_str(), bytes.as_slice()),
            ("png", &b"\x89PNG256"[..])
        );
        // an icon named by its path, and one the package doesn't ship
        let (ext, _) = pick_icon(&files.images, "/usr/share/pixmaps/gimp.svg").expect("abs");
        assert_eq!(ext, "svg");
        assert!(pick_icon(&files.images, "utilities-terminal").is_none());
        // an entry that is a link to a file elsewhere in the package
        assert_eq!(
            within(
                "usr/share/applications/a.desktop",
                "../../lib/x/share/xdg/a.desktop"
            ),
            "usr/lib/x/share/xdg/a.desktop"
        );
        assert_eq!(
            within("usr/share/applications/a.desktop", "/usr/lib/a.desktop"),
            "usr/lib/a.desktop"
        );
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(entry.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(
            &mut h,
            "usr/lib/office/share/xdg/startcenter.desktop",
            &entry[..],
        )
        .expect("file");
        let mut l = tar::Header::new_gnu();
        l.set_entry_type(tar::EntryType::Symlink);
        l.set_size(0);
        l.set_mode(0o777);
        b.append_link(
            &mut l,
            "usr/share/applications/office-startcenter.desktop",
            "/usr/lib/office/share/xdg/startcenter.desktop",
        )
        .expect("link");
        let linked = zstd::encode_all(b.into_inner().expect("tar").as_slice(), 1).expect("zstd");
        let files = scan(linked.as_slice()).expect("scan");
        assert_eq!(
            files.entries.keys().collect::<Vec<_>>(),
            ["office-startcenter.desktop"]
        );
        assert!(files.entries["office-startcenter.desktop"].contains("Name=GIMP"));
        // only what a launcher shows is an app's entry
        assert!(shown(std::str::from_utf8(entry).expect("utf8")));
        assert!(!shown(
            "[Desktop Entry]\nType=Application\nName=X\nNoDisplay=true\n"
        ));
        assert!(!shown("[Desktop Entry]\nType=Link\nName=X\n"));
        assert!(scan(&b"not a package"[..]).is_err());
    }
}
